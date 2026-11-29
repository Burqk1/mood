//! Podcasts: saved shows grid, show page with a virtualised episode list.
//! Web API only (user-library-read + user-read-playback-position).
//! Own state behind one mutex; network on Api::spawn threads.

use crate::webapi::{enc, Api};
use crate::*;
use eframe::egui::{self, Align2, Color32, Pos2, Rect, Sense, Vec2};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const I_CHECK: &str = "\u{E73E}";
const ROW_H: f32 = 112.0;
const SHOWS_TTL: Duration = Duration::from_secs(600);
const PAGE_TTL: Duration = Duration::from_secs(300);

#[derive(Clone, Debug)]
pub enum PodAction {
    OpenShow(String),
    Play(String, Option<String>),
}

#[derive(Clone, Default)]
struct ShowInfo {
    id: String,
    uri: String,
    name: String,
    publisher: String,
    image: String,
    image_large: String,
    total: usize,
}

#[derive(Clone, Default)]
struct Episode {
    uri: String,
    name: String,
    date: String,
    duration_ms: u64,
    desc: String,
    image: String,
    played: bool,
    resume_ms: u64,
}

struct ShowPage {
    show: Option<ShowInfo>,
    eps: Vec<Episode>,
    next: Option<String>,
    loading: bool,
    loading_more: bool,
    err: Option<String>,
    fetched: Instant,
}

#[derive(Default)]
struct St {
    shows: Vec<ShowInfo>,
    shows_loading: bool,
    shows_at: Option<Instant>,
    shows_err: Option<String>,
    pages: HashMap<String, ShowPage>,
    saved: HashMap<String, bool>,
}

pub struct Podcasts {
    api: Arc<Api>,
    ctx: egui::Context,
    st: Arc<Mutex<St>>,
}

// ---------------------------------------------------------------- parsing

fn pick_image(imgs: &Value, want: u64) -> String {
    let Some(a) = imgs.as_array() else { return String::new() };
    let mut best: Option<(u64, &str)> = None;
    for i in a {
        let w = i["width"].as_u64().unwrap_or(640);
        let u = i["url"].as_str().unwrap_or("");
        if u.is_empty() {
            continue;
        }
        let better = match best {
            None => true,
            Some((bw, _)) => (w >= want && (bw < want || w < bw)) || (bw < want && w > bw),
        };
        if better {
            best = Some((w, u));
        }
    }
    best.map(|b| b.1.to_string()).unwrap_or_default()
}

fn decode_entity(e: &str) -> Option<char> {
    Some(match e {
        "amp" => '&',
        "lt" => '<',
        "gt" => '>',
        "quot" => '"',
        "apos" => '\'',
        "nbsp" => ' ',
        "hellip" => '…',
        "rsquo" | "lsquo" => '\'',
        "rdquo" | "ldquo" => '"',
        "ndash" => '–',
        "mdash" => '—',
        _ => {
            let n = e.strip_prefix('#')?;
            let v = match n.strip_prefix('x').or_else(|| n.strip_prefix('X')) {
                Some(h) => u32::from_str_radix(h, 16).ok()?,
                None => n.parse::<u32>().ok()?,
            };
            char::from_u32(v)?
        }
    })
}

/// Tags out, entities decoded, whitespace collapsed, capped length.
fn strip_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len().min(2000));
    let mut chars = s.chars().peekable();
    let mut in_tag = false;
    while let Some(c) = chars.next() {
        if in_tag {
            if c == '>' {
                in_tag = false;
            }
            continue;
        }
        match c {
            '<' => {
                in_tag = true;
                out.push(' ');
            }
            '&' => {
                let mut ent = String::new();
                let mut ok = false;
                while let Some(&n) = chars.peek() {
                    if n == ';' {
                        chars.next();
                        ok = true;
                        break;
                    }
                    if ent.len() > 8 || !(n.is_ascii_alphanumeric() || n == '#') {
                        break;
                    }
                    ent.push(n);
                    chars.next();
                }
                match (ok, decode_entity(&ent)) {
                    (true, Some(ch)) => out.push(ch),
                    _ => {
                        out.push('&');
                        out.push_str(&ent);
                        if ok {
                            out.push(';');
                        }
                    }
                }
            }
            _ => out.push(c),
        }
        if out.len() > 1600 {
            break;
        }
    }
    let joined = out.split_whitespace().collect::<Vec<_>>().join(" ");
    if joined.chars().count() > 360 {
        let mut t: String = joined.chars().take(360).collect();
        t.push('…');
        t
    } else {
        joined
    }
}

fn show_of(v: &Value) -> Option<ShowInfo> {
    let id = v["id"].as_str()?.to_string();
    Some(ShowInfo {
        uri: v["uri"].as_str().map(String::from).unwrap_or_else(|| format!("spotify:show:{id}")),
        name: v["name"].as_str().unwrap_or("").to_string(),
        publisher: v["publisher"].as_str().unwrap_or("").to_string(),
        image: pick_image(&v["images"], 300),
        image_large: pick_image(&v["images"], 640),
        total: v["total_episodes"].as_u64().unwrap_or(0) as usize,
        id,
    })
}

fn episode_of(v: &Value) -> Option<Episode> {
    let uri = v["uri"].as_str()?.to_string();
    let raw = v["html_description"].as_str().or(v["description"].as_str()).unwrap_or("");
    Some(Episode {
        uri,
        name: v["name"].as_str().unwrap_or("").to_string(),
        date: fmt_date(v["release_date"].as_str().unwrap_or("")),
        duration_ms: v["duration_ms"].as_u64().unwrap_or(0),
        desc: strip_html(raw),
        image: pick_image(&v["images"], 160),
        played: v["resume_point"]["fully_played"].as_bool().unwrap_or(false),
        resume_ms: v["resume_point"]["resume_position_ms"].as_u64().unwrap_or(0),
    })
}

/// "2024-05-03" -> "3 MAY 2024" (Turkish month, uppercase for the kicker).
fn fmt_date(d: &str) -> String {
    const M: [&str; 12] = ["OCA", "ŞUB", "MAR", "NİS", "MAY", "HAZ", "TEM", "AĞU", "EYL", "EKİ", "KAS", "ARA"];
    let p: Vec<&str> = d.split('-').collect();
    match p.as_slice() {
        [y, m, dd] => match (m.parse::<usize>(), dd.parse::<u32>()) {
            (Ok(m), Ok(dd)) if (1..=12).contains(&m) => format!("{dd} {} {y}", M[m - 1]),
            _ => d.to_string(),
        },
        [y, m] => match m.parse::<usize>() {
            Ok(m) if (1..=12).contains(&m) => format!("{} {y}", M[m - 1]),
            _ => d.to_string(),
        },
        _ => d.to_string(),
    }
}

fn fmt_min(ms: u64) -> String {
    let m = ((ms as f64) / 60000.0).round().max(1.0) as u64;
    if m >= 60 {
        if m % 60 == 0 {
            format!("{} sa", m / 60)
        } else {
            format!("{} sa {} dk", m / 60, m % 60)
        }
    } else {
        format!("{m} dk")
    }
}

impl Episode {
    fn in_progress(&self) -> bool {
        !self.played && self.resume_ms > 0
    }
    fn meta(&self) -> String {
        if self.played {
            "Dinlendi".into()
        } else if self.in_progress() {
            format!("{} kaldı", fmt_min(self.duration_ms.saturating_sub(self.resume_ms)))
        } else {
            fmt_min(self.duration_ms)
        }
    }
}

// ---------------------------------------------------------------- state + network

impl Podcasts {
    pub fn new(api: Arc<Api>, ctx: egui::Context) -> Podcasts {
        Podcasts { api, ctx, st: Arc::new(Mutex::new(St::default())) }
    }

    /// Saved shows, all pages. Idempotent; cached for 10 minutes.
    pub fn load_shows(&self) {
        {
            let mut s = self.st.lock().unwrap();
            if s.shows_loading || s.shows_at.is_some_and(|t| t.elapsed() < SHOWS_TTL) {
                return;
            }
            s.shows_loading = true;
        }
        let (st, ctx) = (self.st.clone(), self.ctx.clone());
        self.api.spawn(move |api| {
            let mut out = Vec::new();
            let mut url = Some("/me/shows?limit=50".to_string());
            let mut err = None;
            let mut guard = 0;
            while let Some(u) = url.take() {
                guard += 1;
                match api.get(&u) {
                    Ok(v) => {
                        if let Some(a) = v["items"].as_array() {
                            out.extend(a.iter().filter_map(|it| show_of(&it["show"])));
                        }
                        url = v["next"].as_str().filter(|_| guard < 40).map(String::from);
                    }
                    Err(e) => err = Some(e),
                }
            }
            let mut s = st.lock().unwrap();
            s.shows_loading = false;
            s.shows_at = Some(Instant::now());
            if let Some(e) = err.filter(|_| out.is_empty()) {
                s.shows_err = Some(e);
            } else {
                s.shows_err = None;
                for sh in &out {
                    s.saved.insert(sh.id.clone(), true);
                }
                s.shows = out;
            }
            drop(s);
            ctx.request_repaint();
        });
    }

    fn ensure_show(&self, id: &str) {
        {
            let mut s = self.st.lock().unwrap();
            match s.pages.get_mut(id) {
                Some(p) if p.loading || p.err.is_some() || p.fetched.elapsed() < PAGE_TTL || p.eps.len() > 50 => return,
                Some(p) => p.loading = true, // stale: refresh resume points, keep showing old data
                None => {
                    s.pages.insert(
                        id.to_string(),
                        ShowPage { show: None, eps: Vec::new(), next: None, loading: true, loading_more: false, err: None, fetched: Instant::now() },
                    );
                }
            }
        }
        self.fetch_show(id.to_string());
    }

    fn fetch_show(&self, id: String) {
        let (st, ctx) = (self.st.clone(), self.ctx.clone());
        self.api.spawn(move |api| {
            let res = api.get(&format!("/shows/{id}"));
            let saved = api
                .get(&format!("/me/library/contains?uris={}", enc(&format!("spotify:show:{id}"))))
                .ok()
                .and_then(|v| v.as_array().and_then(|a| a.first()).and_then(|x| x.as_bool()));
            let mut s = st.lock().unwrap();
            if let Some(b) = saved {
                s.saved.insert(id.clone(), b);
            }
            let Some(p) = s.pages.get_mut(&id) else { return };
            p.loading = false;
            p.fetched = Instant::now();
            match res {
                Ok(v) => {
                    p.err = None;
                    p.show = show_of(&v);
                    let e = &v["episodes"];
                    p.eps = e["items"].as_array().map(|a| a.iter().filter_map(episode_of).collect()).unwrap_or_default();
                    p.next = e["next"].as_str().map(String::from);
                    if let Some(sh) = p.show.as_mut() {
                        if let Some(t) = e["total"].as_u64() {
                            sh.total = t as usize;
                        }
                    }
                }
                Err(e) => {
                    if p.show.is_none() {
                        p.err = Some(e);
                    }
                }
            }
            drop(s);
            ctx.request_repaint();
        });
    }

    fn load_more(&self, id: &str) {
        let url = {
            let mut s = self.st.lock().unwrap();
            let Some(p) = s.pages.get_mut(id) else { return };
            if p.loading || p.loading_more {
                return;
            }
            let Some(u) = p.next.clone() else { return };
            p.loading_more = true;
            u
        };
        let (st, ctx, id) = (self.st.clone(), self.ctx.clone(), id.to_string());
        self.api.spawn(move |api| {
            let res = api.get(&url);
            let mut s = st.lock().unwrap();
            let Some(p) = s.pages.get_mut(&id) else { return };
            p.loading_more = false;
            match res {
                Ok(v) => {
                    if let Some(a) = v["items"].as_array() {
                        p.eps.extend(a.iter().filter_map(episode_of));
                    }
                    p.next = v["next"].as_str().map(String::from);
                }
                Err(e) => {
                    p.next = None; // stop auto-retrying every frame
                    drop(s);
                    api.toast(format!("Bölümler yüklenemedi: {e}"));
                    ctx.request_repaint();
                    return;
                }
            }
            drop(s);
            ctx.request_repaint();
        });
    }

    fn set_saved(&self, id: &str, on: bool) {
        let uri = format!("spotify:show:{id}");
        {
            let mut s = self.st.lock().unwrap();
            s.saved.insert(id.to_string(), on);
            if on {
                let info = s.pages.get(id).and_then(|p| p.show.clone());
                if let Some(info) = info {
                    if !s.shows.iter().any(|x| x.id == id) {
                        s.shows.insert(0, info);
                    }
                }
            } else {
                s.shows.retain(|x| x.id != id);
            }
        }
        if let Ok(mut s) = self.api.store.try_lock() {
            s.saved.insert(uri.clone(), on);
        }
        let (st, ctx, id) = (self.st.clone(), self.ctx.clone(), id.to_string());
        self.api.spawn(move |api| {
            match api.call(if on { "PUT" } else { "DELETE" }, &format!("/me/library?uris={}", enc(&uri)), None) {
                Ok(_) => api.toast(if on { "Podcast kütüphanene eklendi".into() } else { "Podcast kütüphaneden çıkarıldı".into() }),
                Err(e) => {
                    let mut s = st.lock().unwrap();
                    s.saved.insert(id.clone(), !on);
                    s.shows_at = None; // re-sync the grid next time
                    drop(s);
                    api.toast(format!("Kaydedilemedi: {e}"));
                }
            }
            ctx.request_repaint();
        });
    }

    // ------------------------------------------------------------ drawing

    /// Grid of saved shows ("Podcast'lerin"). Draws inline: the caller provides scrolling.
    pub fn draw_library(&self, ui: &mut egui::Ui, img: &mut dyn FnMut(&egui::Ui, &str, egui::Rect, f32), accent: [f32; 3]) -> Option<PodAction> {
        self.load_shows();
        let accent = rgb(accent);
        ui.add_space(26.0);
        ui.label(egui::RichText::new("Podcast'lerin").font(f_serif(27.0)).color(WHITE));
        ui.add_space(10.0);
        let mut retry = false;
        let mut act = None;
        {
            let s = self.st.lock().unwrap();
            if s.shows.is_empty() {
                if s.shows_loading {
                    ui.label(egui::RichText::new("Yükleniyor…").font(f_reg(15.0)).color(dim()));
                } else if let Some(e) = &s.shows_err {
                    ui.label(egui::RichText::new(format!("Podcast'ler alınamadı: {e}")).font(f_reg(14.0)).color(Color32::from_rgb(255, 190, 150)));
                    retry = ui.add(egui::Button::new(egui::RichText::new("Tekrar dene").font(f_semi(13.5)))).clicked();
                } else {
                    ui.label(egui::RichText::new("Henüz kaydettiğin bir podcast yok.").font(f_reg(15.0)).color(dim()));
                }
            } else {
                let w = ui.available_width();
                let gap = 18.0;
                let cols = ((w + gap) / (190.0 + gap)).floor().max(1.0) as usize;
                let cw = (w - gap * (cols as f32 - 1.0)) / cols as f32;
                let ch = cw + 62.0;
                let rows = s.shows.len().div_ceil(cols);
                let (grid, _) = ui.allocate_exact_size(Vec2::new(w, rows as f32 * (ch + gap)), Sense::hover());
                for (i, c) in s.shows.iter().enumerate() {
                    let r = Rect::from_min_size(grid.min + Vec2::new((i % cols) as f32 * (cw + gap), (i / cols) as f32 * (ch + gap)), Vec2::new(cw, ch));
                    if !ui.is_rect_visible(r) {
                        continue;
                    }
                    let resp = ui.interact(r, ui.make_persistent_id(("pod-card", &c.id)), Sense::click());
                    let lift = ui.ctx().animate_bool_with_time(ui.make_persistent_id(("pod-card-lift", &c.id)), resp.contains_pointer(), 0.18);
                    let art = Rect::from_min_size(r.min - Vec2::new(0.0, 4.0 * lift), Vec2::splat(cw));
                    if lift > 0.01 {
                        tinted_shadow(ui.painter(), art, 12.0, accent, 0.35 * lift);
                    }
                    img(ui, &c.image, art, 12.0);
                    let base = Rect::from_min_size(r.min, Vec2::splat(cw));
                    let g = wrapped(ui, &c.name, f_semi(15.0), WHITE, cw, 1);
                    ui.painter().galley(Pos2::new(r.left(), base.bottom() + 10.0), g, WHITE);
                    let g = wrapped(ui, &c.publisher, f_reg(13.0), dim(), cw, 1);
                    ui.painter().galley(Pos2::new(r.left(), base.bottom() + 32.0), g, WHITE);
                    let mut played = false;
                    if resp.contains_pointer() {
                        let pc = base.right_bottom() - Vec2::new(30.0, 30.0);
                        if play_btn(ui, &format!("pod-p-{}", c.id), pc, 22.0, accent, false) {
                            played = true;
                            act = Some(PodAction::Play(c.uri.clone(), None));
                        }
                    }
                    if !played && resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                        act = Some(PodAction::OpenShow(c.id.clone()));
                    }
                }
            }
        }
        if retry {
            let mut s = self.st.lock().unwrap();
            s.shows_err = None;
            s.shows_at = None;
            drop(s);
            self.load_shows();
        }
        act
    }

    /// Show page: header, then a virtualised episode list.
    pub fn draw_show(&self, ui: &mut egui::Ui, id: &str, current_uri: &str, img: &mut dyn FnMut(&egui::Ui, &str, egui::Rect, f32), accent: [f32; 3]) -> Option<PodAction> {
        self.ensure_show(id);
        let accent_c = rgb(accent);
        let mut act = None;
        let mut want_more = false;
        let mut retry = false;
        let mut toggle: Option<bool> = None;
        {
            let s = self.st.lock().unwrap();
            let p = s.pages.get(id)?;
            if let Some(e) = &p.err {
                ui.label(egui::RichText::new(format!("Podcast açılamadı: {e}")).font(f_reg(15.0)).color(Color32::from_rgb(255, 190, 150)));
                retry = ui.add(egui::Button::new(egui::RichText::new("Tekrar dene").font(f_semi(13.5)))).clicked();
            } else if let Some(sh) = &p.show {
                // ---- header
                let w = ui.available_width();
                let (r, _) = ui.allocate_exact_size(Vec2::new(w, 220.0), Sense::hover());
                let art = Rect::from_min_size(r.min, Vec2::splat(200.0));
                tinted_shadow(ui.painter(), art, 14.0, accent_c, 0.8);
                img(ui, if sh.image_large.is_empty() { &sh.image } else { &sh.image_large }, art, 14.0);
                let x = art.right() + 34.0;
                let tw = r.right() - x - 10.0;
                let g = kicker(ui, "PODCAST", 11.0, dim());
                ui.painter().galley(Pos2::new(x, art.top() + 18.0), g, WHITE);
                let g = wrapped(ui, &sh.name, f_serif(if sh.name.chars().count() > 24 { 44.0 } else { 60.0 }), WHITE, tw, 2);
                let th = g.size().y;
                ui.painter().galley(Pos2::new(x - 2.0, art.top() + 34.0), g, WHITE);
                let sub = if sh.total > 0 { format!("{} · {} bölüm", sh.publisher, sh.total) } else { sh.publisher.clone() };
                let g = wrapped(ui, &sub, f_reg(15.0), dim(), tw, 1);
                ui.painter().galley(Pos2::new(x, art.top() + 44.0 + th), g, WHITE);
                let cy = art.bottom() - 24.0;
                let in_prog = p.eps.iter().find(|e| e.in_progress());
                let resume = in_prog.or_else(|| p.eps.first());
                let (label, pw) = if in_prog.is_some() { ("Devam et", 150.0) } else { ("Çal", 124.0) };
                let pr = Rect::from_min_size(Pos2::new(x, cy - 22.0), Vec2::new(pw, 44.0));
                if pill_btn(ui, &format!("pod-hdr-{id}"), pr, I_PLAY, label, Some(accent_c.gamma_multiply(1.1))) {
                    act = Some(PodAction::Play(sh.uri.clone(), resume.map(|e| e.uri.clone())));
                }
                let ex = Pos2::new(pr.right() + 32.0, cy);
                if let Some(&on) = s.saved.get(id) {
                    if icon_btn(ui, &format!("pod-save-{id}"), ex, 20.0, if on { I_HEART } else { crate::menus::I_HEART_OUT }, 18.0, if on { accent_c } else { dim() }) {
                        toggle = Some(!on);
                    }
                    ui.painter().text(ex + Vec2::new(28.0, 0.0), Align2::LEFT_CENTER, if on { "Kütüphanende" } else { "Kütüphaneye ekle" }, f_semi(13.0), dim());
                }
                ui.add_space(10.0);
                let y = ui.cursor().top();
                ui.painter().line_segment([Pos2::new(r.left(), y), Pos2::new(r.right(), y)], egui::Stroke::new(1.0, Color32::from_white_alpha(26)));
                ui.add_space(4.0);

                // ---- episodes
                let n = p.eps.len();
                let has_more = p.next.is_some();
                let extra = usize::from(has_more || p.loading_more);
                if n == 0 && !p.loading {
                    ui.label(egui::RichText::new("Bu podcast'te bölüm yok.").font(f_reg(14.0)).color(dim()));
                }
                egui::ScrollArea::vertical().id_salt(("pod-eps", id)).auto_shrink([false, false]).show_rows(ui, ROW_H, n + extra, |ui, range| {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    for i in range.clone() {
                        if i >= n {
                            let w = ui.available_width();
                            let (r, _) = ui.allocate_exact_size(Vec2::new(w, ROW_H), Sense::hover());
                            if p.loading_more {
                                ui.painter().text(r.center(), Align2::CENTER_CENTER, "Yükleniyor…", f_reg(14.0), dim());
                            } else {
                                let br = Rect::from_center_size(r.center(), Vec2::new(150.0, 40.0));
                                if pill_btn(ui, &format!("pod-more-{id}"), br, I_DOWN, "Daha fazla", None) {
                                    want_more = true;
                                }
                            }
                            continue;
                        }
                        if let Some(a) = episode_row(ui, &p.eps[i], current_uri, accent_c, img) {
                            act = Some(PodAction::Play(sh.uri.clone(), Some(a)));
                        }
                    }
                    // auto-load when the end comes into view
                    if has_more && range.end + 4 >= n {
                        want_more = true;
                    }
                    ui.add_space(24.0);
                });
            } else {
                ui.label(egui::RichText::new("Yükleniyor…").font(f_reg(16.0)).color(dim()));
            }
        }
        if want_more {
            self.load_more(id);
        }
        if let Some(on) = toggle {
            self.set_saved(id, on);
        }
        if retry {
            self.st.lock().unwrap().pages.remove(id);
            self.ensure_show(id);
        }
        act
    }
}

/// One episode row; returns the episode uri when it should play.
fn episode_row(ui: &mut egui::Ui, e: &Episode, current: &str, accent: Color32, img: &mut dyn FnMut(&egui::Ui, &str, egui::Rect, f32)) -> Option<String> {
    let w = ui.available_width();
    let (r, resp) = ui.allocate_exact_size(Vec2::new(w, ROW_H), Sense::click());
    if !ui.is_rect_visible(r) {
        return None;
    }
    let playing = !current.is_empty() && e.uri == current;
    let hovered = resp.contains_pointer();
    if hovered || playing {
        ui.painter().rect_filled(r.shrink2(Vec2::new(0.0, 4.0)), 12.0, Color32::from_white_alpha(if hovered { 18 } else { 10 }));
    }
    ui.painter().line_segment([r.left_bottom() + Vec2::new(10.0, 0.0), r.right_bottom() - Vec2::new(10.0, 0.0)], egui::Stroke::new(1.0, Color32::from_white_alpha(16)));
    let art = Rect::from_min_size(Pos2::new(r.left() + 10.0, r.center().y - 40.0), Vec2::splat(80.0));
    img(ui, &e.image, art, 8.0);
    if e.played && !hovered {
        ui.painter().rect_filled(art, 8.0, Color32::from_black_alpha(70));
    }
    let mut play = false;
    if hovered {
        if play_btn(ui, &format!("pod-ep-{}", e.uri), art.center(), 20.0, accent, false) {
            play = true;
        }
    } else if playing {
        let c = art.right_bottom() - Vec2::new(14.0, 14.0);
        ui.painter().circle_filled(c, 11.0, Color32::from_black_alpha(140));
        ui.painter().text(c, Align2::CENTER_CENTER, I_VOLUME, f_icon(11.0), accent);
    }
    let x0 = art.right() + 18.0;
    let right_w = 130.0;
    let tw = (r.right() - x0 - right_w - 16.0).max(60.0);
    let g = kicker(ui, &e.date, 10.5, faint());
    ui.painter().galley(Pos2::new(x0, r.top() + 14.0), g, WHITE);
    let g = wrapped(ui, &e.name, f_semi(15.5), if playing { accent } else { WHITE }, tw, 1);
    ui.painter().galley(Pos2::new(x0, r.top() + 32.0), g, WHITE);
    if !e.desc.is_empty() {
        let g = wrapped(ui, &e.desc, f_reg(13.0), dim(), tw, 2);
        ui.painter().galley(Pos2::new(x0, r.top() + 56.0), g, WHITE);
    }
    // right column: time / remaining / played
    let rx = r.right() - 18.0;
    let ty = r.top() + 40.0;
    if e.played {
        let g = wrapped(ui, &e.meta(), f_mono(12.0), dim(), right_w, 1);
        let gw = g.size().x;
        let gh = g.size().y;
        ui.painter().galley(Pos2::new(rx - gw, ty - gh / 2.0), g, WHITE);
        ui.painter().text(Pos2::new(rx - gw - 8.0, ty), Align2::RIGHT_CENTER, I_CHECK, f_icon(12.0), accent);
    } else {
        ui.painter().text(Pos2::new(rx, ty), Align2::RIGHT_CENTER, e.meta(), f_mono(12.0), if e.in_progress() { WHITE } else { dim() });
    }
    if e.in_progress() && e.duration_ms > 0 {
        let frac = (e.resume_ms as f32 / e.duration_ms as f32).clamp(0.0, 1.0);
        let bar = Rect::from_min_size(Pos2::new(rx - 96.0, ty + 14.0), Vec2::new(96.0, 2.0));
        ui.painter().rect_filled(bar, 1.0, Color32::from_white_alpha(40));
        ui.painter().rect_filled(Rect::from_min_size(bar.min, Vec2::new(bar.width() * frac, 2.0)), 1.0, accent);
    }
    if !play && resp.on_hover_cursor(egui::CursorIcon::PointingHand).double_clicked() {
        play = true;
    }
    play.then(|| e.uri.clone())
}
