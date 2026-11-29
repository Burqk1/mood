//! "Spotify'ın önerileri": Spotify-made playlists (Haftalık Keşif, Daily Mix,
//! Release Radar…) pinned to the home page by their share link.
//!
//! Development Mode apps get 404 for these lists from the Web API, so the
//! name/cover may be unknown (the user can rename the card). Playing works
//! through the normal context path; while one plays, the tracks Soloist
//! reports (current + queue) are cached per pin for the card ("N şarkı",
//! cover collage) and a simple track page.
//!
//! State lives in a module static (not in `App`) so the feature stays
//! self-contained; it is saved to `pinned_spotify.json` in the data dir.

use crate::webapi::{Kind, Page, TrackRow};
use crate::*;
use eframe::egui::{self, Align2, Color32, Pos2, Rect, Sense, Vec2};
use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

const DEFAULT_NAME: &str = "Spotify listesi";
const REFUSED: &str = "Spotify bu listeyi çalmaya izin vermedi";
/// cached rows per pin (a Daily Mix is ~50, Discover Weekly 30)
const MAX_ROWS: usize = 300;

/// Playlist id (22 base62 chars) from a share link or URI:
/// `https://open.spotify.com/playlist/<id>?si=…`, `…/intl-tr/playlist/<id>`,
/// `spotify:playlist:<id>`, legacy `spotify:user:<u>:playlist:<id>` and
/// `open.spotify.com/user/<u>/playlist/<id>`.
pub fn playlist_id(q: &str) -> Option<String> {
    let q = q.trim();
    let rest = if let Some(i) = q.find("spotify:playlist:") {
        &q[i + "spotify:playlist:".len()..]
    } else if q.starts_with("spotify:user:") {
        &q[q.find(":playlist:")? + ":playlist:".len()..]
    } else if q.contains("open.spotify.com/") || q.contains("play.spotify.com/") {
        &q[q.find("/playlist/")? + "/playlist/".len()..]
    } else {
        return None;
    };
    let id: String = rest.chars().take_while(|c| c.is_ascii_alphanumeric()).collect();
    // the id must end the path segment (no junk glued to it)
    let next = rest[id.len()..].chars().next();
    (id.len() == 22 && next.map_or(true, |c| matches!(c, '?' | '/' | '#' | '&' | ' '))).then_some(id)
}

fn ctx_uri(id: &str) -> String {
    format!("spotify:playlist:{id}")
}

/// Is `uri` (Soloist's context) this playlist? (also legacy user-scoped URIs)
fn ctx_is(uri: &str, id: &str) -> bool {
    uri.ends_with(&format!(":playlist:{id}"))
}

#[derive(Clone, Default, Debug)]
pub struct Pin {
    pub id: String,
    pub name: String,
    /// cover from the Web API (empty for lists it hides)
    pub image: String,
    /// the user renamed it: the API name does not override
    pub renamed: bool,
    /// tracks Soloist reported while it played
    pub tracks: Vec<TrackRow>,
}

#[derive(Clone)]
enum Meta {
    Loading,
    Found(String, String),
    Missing,
}

#[derive(Clone)]
struct Pending {
    id: String,
    at: Instant,
    err0: String,
    /// context before the request (a timeout only counts if nothing changed)
    ctx0: String,
}

#[derive(Default)]
struct St {
    pins: Vec<Pin>,
    meta: HashMap<String, Meta>,
    dirty: Option<Instant>,
    pending: Option<Pending>,
    last_rev: u64,
    last_ctx: String,
    /// pins whose cache may be replaced (first snapshot since the list started)
    fresh: HashSet<String>,
    open_req: Option<String>,
    adding: bool,
    /// focus the link field on its first frame
    add_focus: bool,
    add_text: String,
    add_err: String,
    renaming: Option<(String, String)>,
}

fn path() -> std::path::PathBuf {
    crate::soloist::data_dir().join("pinned_spotify.json")
}

fn st() -> MutexGuard<'static, St> {
    static S: OnceLock<Mutex<St>> = OnceLock::new();
    S.get_or_init(|| Mutex::new(St { pins: load(), ..Default::default() })).lock().unwrap_or_else(|e| e.into_inner())
}

fn row_json(r: &TrackRow) -> serde_json::Value {
    serde_json::json!({"uri": r.uri, "name": r.name, "artists": r.artists, "album": r.album, "album_id": r.album_id, "image": r.image, "image_large": r.image_large, "duration_ms": r.duration_ms})
}

fn row_from(r: &serde_json::Value) -> TrackRow {
    let s = |k: &str| r[k].as_str().unwrap_or("").to_string();
    TrackRow {
        uri: s("uri"),
        name: s("name"),
        artists: r["artists"].as_array().map(|x| x.iter().map(|p| (p[0].as_str().unwrap_or("").into(), p[1].as_str().unwrap_or("").into())).collect()).unwrap_or_default(),
        album: s("album"),
        album_id: s("album_id"),
        image: s("image"),
        image_large: s("image_large"),
        duration_ms: r["duration_ms"].as_u64().unwrap_or(0),
    }
}

fn to_json(pins: &[Pin]) -> serde_json::Value {
    serde_json::json!({
        "pins": pins.iter().map(|p| serde_json::json!({
            "id": p.id, "name": p.name, "image": p.image, "renamed": p.renamed,
            "tracks": p.tracks.iter().map(row_json).collect::<Vec<_>>(),
        })).collect::<Vec<_>>()
    })
}

fn from_json(v: &serde_json::Value) -> Vec<Pin> {
    v["pins"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|p| {
            let id = p["id"].as_str()?.to_string();
            (id.len() == 22).then(|| Pin {
                name: p["name"].as_str().filter(|s| !s.trim().is_empty()).unwrap_or(DEFAULT_NAME).to_string(),
                image: p["image"].as_str().unwrap_or("").to_string(),
                renamed: p["renamed"].as_bool().unwrap_or(false),
                tracks: p["tracks"].as_array().map(|a| a.iter().map(row_from).filter(|r| !r.uri.is_empty()).collect()).unwrap_or_default(),
                id,
            })
        })
        .collect()
}

fn load() -> Vec<Pin> {
    std::fs::read_to_string(path()).ok().and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok()).map(|v| from_json(&v)).unwrap_or_default()
}

fn save(pins: &[Pin]) {
    let p = path();
    if let Some(d) = p.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let _ = std::fs::write(p, to_json(pins).to_string());
}

fn mark(s: &mut St) {
    s.dirty.get_or_insert_with(Instant::now);
}

/// Look the name/cover up once per session (404 for Spotify-owned lists).
fn fetch_meta(app: &App, id: &str) {
    {
        let mut s = st();
        if s.meta.contains_key(id) {
            return;
        }
        s.meta.insert(id.to_string(), Meta::Loading);
    }
    let id = id.to_string();
    app.api.spawn(move |api| {
        let m = match api.get(&format!("/playlists/{id}?fields=name,images")) {
            Ok(v) => {
                let name = v["name"].as_str().unwrap_or("").trim().to_string();
                // images come largest first: the smallest that is still card-sized
                let imgs: Vec<(u64, &str)> = v["images"].as_array().into_iter().flatten().filter_map(|i| Some((i["width"].as_u64().unwrap_or(640), i["url"].as_str()?))).collect();
                let img = imgs.iter().filter(|(w, _)| *w >= 240).min_by_key(|(w, _)| *w).or(imgs.first()).map(|(_, u)| u.to_string()).unwrap_or_default();
                if name.is_empty() { Meta::Missing } else { Meta::Found(name, img) }
            }
            Err(_) => Meta::Missing,
        };
        let mut s = st();
        if let Meta::Found(n, img) = &m {
            let mut changed = false;
            for p in s.pins.iter_mut().filter(|p| p.id == id) {
                if !p.renamed && p.name != *n {
                    p.name = n.clone();
                    changed = true;
                }
                if p.image != *img && !img.is_empty() {
                    p.image = img.clone();
                    changed = true;
                }
            }
            if changed {
                mark(&mut s);
            }
        }
        s.meta.insert(id, m);
    });
}

fn toast(app: &mut App, msg: &str) {
    // (not via the store: callers may hold its lock)
    app.toast_at = Some((msg.to_string(), Instant::now()));
}

/// Pin a playlist id; false if it was pinned already.
fn add_pin(app: &App, id: &str) -> bool {
    {
        let mut s = st();
        if s.pins.iter().any(|p| p.id == id) {
            return false;
        }
        let (name, image) = match s.meta.get(id) {
            Some(Meta::Found(n, i)) => (n.clone(), i.clone()),
            _ => (DEFAULT_NAME.to_string(), String::new()),
        };
        s.pins.push(Pin { id: id.to_string(), name, image, ..Default::default() });
        mark(&mut s);
    }
    fetch_meta(app, id);
    true
}

fn play(app: &mut App, id: &str) {
    let (err0, ctx0) = {
        let s = app.engine.state.lock().unwrap();
        (s.error.clone(), s.context_uri.clone())
    };
    st().pending = Some(Pending { id: id.to_string(), at: Instant::now(), err0, ctx0 });
    app.acts.push(Act::PlayCtx(ctx_uri(id), None));
}

/// Every frame (store unlocked): play result, queue capture, saving, page requests.
pub(crate) fn tick(app: &mut App, real: &crate::soloist::State) {
    // 1. did the requested list start?
    let pending = st().pending.clone();
    if let Some(p) = pending {
        let refused = if ctx_is(&real.context_uri, &p.id) {
            st().pending = None;
            false
        } else {
            // the Web API refused the context ("Çalınamadı: …" toast from webapi.rs)
            let mut by_api = false;
            {
                let mut store = app.api.store.lock().unwrap();
                if store.toast.starts_with("Çalınamadı") {
                    store.toast.clear();
                    by_api = true;
                }
            }
            if let Some((m, t)) = &app.toast_at {
                by_api |= m.starts_with("Çalınamadı") && *t >= p.at;
            }
            let by_soloist = !real.error.is_empty() && real.error != p.err0;
            // nothing at all happened for a while: also a refusal (another
            // context starting means it played under a different URI form)
            let timeout = p.at.elapsed() > Duration::from_secs(15);
            if timeout && !by_api && !by_soloist && real.context_uri != p.ctx0 {
                st().pending = None;
            }
            by_api || by_soloist || (timeout && real.context_uri == p.ctx0)
        };
        if refused {
            st().pending = None;
            toast(app, REFUSED);
        } else if st().pending.is_some() {
            app.ctx.request_repaint_after(Duration::from_millis(400));
        }
    }

    // 2. capture what Soloist reports for a pinned list that is playing
    let mut s = st();
    if real.context_uri != s.last_ctx {
        s.last_ctx = real.context_uri.clone();
        if let Some(id) = s.pins.iter().find(|p| ctx_is(&real.context_uri, &p.id)).map(|p| p.id.clone()) {
            s.fresh.insert(id);
        }
        s.last_rev = 0;
    }
    if real.rev != s.last_rev {
        s.last_rev = real.rev;
        let snap: Vec<TrackRow> = real.current_row.iter().chain(real.upcoming.iter().filter(|q| q.source == "context").filter_map(|q| q.row.as_ref())).cloned().collect();
        if let Some(i) = s.pins.iter().position(|p| ctx_is(&real.context_uri, &p.id)) {
            if !snap.is_empty() {
                let id = s.pins[i].id.clone();
                let fresh = s.fresh.remove(&id);
                if merge(&mut s.pins[i].tracks, snap, fresh) {
                    mark(&mut s);
                }
            }
        }
    }

    // 3. save (debounced)
    if s.dirty.is_some_and(|t| t.elapsed() > Duration::from_secs(2)) {
        s.dirty = None;
        save(&s.pins);
    } else if s.dirty.is_some() {
        app.ctx.request_repaint_after(Duration::from_millis(600));
    }

    // 4. "Şarkıları göster": a page built from the cache (the Web API has none)
    if let Some(id) = s.open_req.take() {
        if let Some(p) = s.pins.iter().find(|p| p.id == id).cloned() {
            drop(s);
            let image = if p.image.is_empty() { p.tracks.iter().map(cover_of).find(|u| !u.is_empty()).unwrap_or_default() } else { p.image.clone() };
            let page = Page { kind: Kind::Playlist, title: p.name.clone(), sub: "Spotify".into(), image, uri: ctx_uri(&p.id), tracks: p.tracks.clone(), ..Default::default() };
            app.api.store.lock().unwrap().pages.insert(format!("{:?}:{}", Kind::Playlist, p.id), page);
            app.acts.push(Act::Go(View::Open(Kind::Playlist, p.id)));
        }
    }
}

/// Fold a queue snapshot into the cache. A first snapshot that shares no
/// track with the cache (a new week's Discover Weekly) replaces it.
fn merge(cache: &mut Vec<TrackRow>, snap: Vec<TrackRow>, fresh: bool) -> bool {
    let overlap = snap.iter().any(|r| cache.iter().any(|c| c.uri == r.uri));
    if fresh && !overlap && !cache.is_empty() {
        *cache = Vec::new();
    }
    let mut changed = false;
    for r in snap {
        if cache.len() >= MAX_ROWS {
            break;
        }
        if !cache.iter().any(|c| c.uri == r.uri) {
            cache.push(r);
            changed = true;
        }
    }
    changed || (fresh && !overlap)
}

fn cover_of(r: &TrackRow) -> String {
    if r.image_large.is_empty() { r.image.clone() } else { r.image_large.clone() }
}

/// Up to four different album covers from the cached tracks.
fn collage(p: &Pin) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for r in &p.tracks {
        let u = cover_of(r);
        if !u.is_empty() && !out.contains(&u) {
            out.push(u);
            if out.len() == 4 {
                break;
            }
        }
    }
    out
}

fn hash(s: &str) -> u32 {
    s.bytes().fold(2166136261u32, |h, b| (h ^ b as u32).wrapping_mul(16777619))
}

fn lerp(a: Color32, b: Color32, t: f32) -> Color32 {
    let m = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgb(m(a.r(), b.r()), m(a.g(), b.g()), m(a.b(), b.b()))
}

/// Rounded rectangle with a diagonal two-colour gradient (fan mesh: convex).
fn gradient(p: &egui::Painter, r: Rect, rad: f32, a: Color32, b: Color32) {
    let rad = rad.min(r.width() / 2.0).min(r.height() / 2.0);
    let corners = [(r.right() - rad, r.bottom() - rad, 0.0f32), (r.left() + rad, r.bottom() - rad, 90.0), (r.left() + rad, r.top() + rad, 180.0), (r.right() - rad, r.top() + rad, 270.0)];
    let mut pts = Vec::with_capacity(40);
    for (cx, cy, start) in corners {
        for k in 0..=8 {
            let ang = (start + 90.0 * k as f32 / 8.0).to_radians();
            pts.push(Pos2::new(cx + rad * ang.cos(), cy + rad * ang.sin()));
        }
    }
    let col = |q: Pos2| lerp(a, b, (((q.x - r.left()) / r.width() + (q.y - r.top()) / r.height()) / 2.0).clamp(0.0, 1.0));
    let mut mesh = egui::Mesh::default();
    mesh.colored_vertex(r.center(), col(r.center()));
    for q in &pts {
        mesh.colored_vertex(*q, col(*q));
    }
    let n = pts.len() as u32;
    for i in 0..n {
        mesh.add_triangle(0, 1 + i, 1 + (i + 1) % n);
    }
    p.add(egui::Shape::mesh(mesh));
}

fn placeholder_colors(id: &str) -> (Color32, Color32) {
    let h = (hash(id) % 360) as f32 / 360.0;
    let a: Color32 = egui::ecolor::Hsva::new(h, 0.62, 0.78, 1.0).into();
    let b: Color32 = egui::ecolor::Hsva::new((h + 0.13) % 1.0, 0.75, 0.32, 1.0).into();
    (a, b)
}

/// Cover: API image, else a 2×2 collage of cached album art, else one album
/// cover, else a gradient with the name.
fn draw_cover(app: &mut App, ui: &egui::Ui, p: &Pin, art: Rect, rad: f32, lift: f32, with_name: bool) {
    if !p.image.is_empty() {
        app.img_lift(ui, &p.image, art, rad, 0.35 + 0.65 * lift);
        return;
    }
    let urls = collage(p);
    if urls.len() == 4 {
        let (a, _) = placeholder_colors(&p.id);
        tinted_shadow(ui.painter(), art, rad, a, 0.35 + 0.65 * lift);
        let half = art.size() / 2.0;
        let need = (half.x * ui.ctx().pixels_per_point()).ceil() as u32;
        let px = [64u32, 96, 128, 192, 256, 384, 512, 640].into_iter().find(|b| *b >= need).unwrap_or(640);
        let r8 = rad.round().clamp(0.0, 255.0) as u8;
        for (k, url) in urls.iter().enumerate() {
            let q = Rect::from_min_size(art.min + Vec2::new((k % 2) as f32 * half.x, (k / 2) as f32 * half.y), half);
            let cr = match k {
                0 => egui::CornerRadius { nw: r8, ..Default::default() },
                1 => egui::CornerRadius { ne: r8, ..Default::default() },
                2 => egui::CornerRadius { sw: r8, ..Default::default() },
                _ => egui::CornerRadius { se: r8, ..Default::default() },
            };
            match app.images.get(url, px) {
                Some(tex) => {
                    egui::Image::new((tex, q.size())).corner_radius(cr).paint_at(ui, q);
                }
                None => {
                    ui.painter().rect_filled(q, cr, Color32::from_white_alpha(16));
                }
            }
        }
        return;
    }
    if let Some(u) = urls.first() {
        app.img_lift(ui, u, art, rad, 0.35 + 0.65 * lift);
        return;
    }
    let (a, b) = placeholder_colors(&p.id);
    tinted_shadow(ui.painter(), art, rad, a, 0.35 + 0.65 * lift);
    gradient(ui.painter(), art, rad, a, b);
    if with_name {
        let pad = (art.width() * 0.09).max(6.0);
        let g = wrapped(ui, &p.name, f_serif((art.width() * 0.14).clamp(12.0, 30.0)), WHITE, art.width() - pad * 2.0, 3);
        ui.painter().galley(Pos2::new(art.left() + pad, art.bottom() - pad - g.size().y), g, WHITE);
        ui.painter().text(art.left_top() + Vec2::splat(pad + 6.0), Align2::CENTER_CENTER, I_MUSIC, f_icon((art.width() * 0.09).clamp(9.0, 18.0)), Color32::from_white_alpha(200));
    }
}

fn sub_of(p: &Pin) -> String {
    match p.tracks.len() {
        0 => "Henüz çalınmadı".to_string(),
        n => format!("{n} şarkı"),
    }
}

/// Home section "Spotify'ın önerileri" (called inside the home scroll area,
/// with the store locked: nothing here may lock it).
pub(crate) fn home_section(app: &mut App, ui: &mut egui::Ui) {
    ui.add_space(26.0);
    let w = ui.available_width();
    let (hr, _) = ui.allocate_exact_size(Vec2::new(w, 40.0), Sense::hover());
    let g = wrapped(ui, "Spotify'ın önerileri", f_serif(27.0), WHITE, w - 160.0, 1);
    let tw = g.size().x;
    ui.painter().galley(Pos2::new(hr.left(), hr.center().y - g.size().y / 2.0), g, WHITE);
    let br = Rect::from_min_size(Pos2::new(hr.left() + tw + 18.0, hr.center().y - 15.0), Vec2::new(122.0, 30.0));
    let adding = st().adding;
    if pill_btn(ui, "sp-pin-add", br, crate::menus::I_ADD, "Link ekle", None) {
        let mut s = st();
        s.adding = !adding;
        s.add_focus = !adding;
        s.add_err.clear();
    }
    ui.add_space(8.0);

    if st().adding {
        add_field(app, ui);
    }

    let pins = st().pins.clone();
    if pins.is_empty() {
        let g = wrapped(ui, "Spotify'da Haftalık Keşif, Daily Mix ya da Release Radar gibi bir listenin bağlantısını kopyala (Paylaş → Bağlantıyı kopyala), sonra “Link ekle”ye ya da arama kutusuna yapıştır.", f_reg(14.0), dim(), w.min(720.0), 3);
        let (r, _) = ui.allocate_exact_size(g.size() + Vec2::new(0.0, 6.0), Sense::hover());
        ui.painter().galley(r.min, g, WHITE);
        return;
    }
    cards(app, ui, &pins);
}

fn add_field(app: &mut App, ui: &mut egui::Ui) {
    let w = ui.available_width().min(620.0);
    let (r, _) = ui.allocate_exact_size(Vec2::new(w, 44.0), Sense::hover());
    let field = Rect::from_min_max(r.min, Pos2::new(r.right() - 196.0, r.bottom()));
    ui.painter().rect_filled(field, 22.0, Color32::from_white_alpha(30));
    let mut text = st().add_text.clone();
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(Rect::from_min_max(field.min + Vec2::new(18.0, 12.0), field.max - Vec2::new(14.0, 8.0))));
    let resp = child.add(egui::TextEdit::singleline(&mut text).id_salt("sp-pin-link").hint_text("https://open.spotify.com/playlist/…").font(f_reg(14.5)).frame(egui::Frame::NONE).desired_width(f32::INFINITY));
    if std::mem::take(&mut st().add_focus) {
        resp.request_focus();
    }
    if resp.changed() {
        let mut s = st();
        s.add_text = text.clone();
        s.add_err.clear();
    }
    let enter = resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
    let esc = ui.input(|i| i.key_pressed(egui::Key::Escape));
    let ok_r = Rect::from_min_size(Pos2::new(field.right() + 10.0, r.top()), Vec2::new(86.0, 44.0));
    let no_r = Rect::from_min_size(Pos2::new(ok_r.right() + 8.0, r.top()), Vec2::new(92.0, 44.0));
    let ok = pill_btn(ui, "sp-pin-ok", ok_r, crate::menus::I_CHECK, "Ekle", Some(rgb(app.accent)));
    let cancel = pill_btn(ui, "sp-pin-no", no_r, crate::extras::I_CLOSE, "İptal", None);
    if cancel || (esc && (resp.has_focus() || resp.lost_focus())) {
        let mut s = st();
        s.adding = false;
        s.add_text.clear();
        s.add_err.clear();
        return;
    }
    if ok || enter {
        match playlist_id(&text) {
            Some(id) => {
                if add_pin(app, &id) {
                    let mut s = st();
                    s.adding = false;
                    s.add_text.clear();
                    drop(s);
                    toast(app, "Liste ana sayfaya sabitlendi");
                } else {
                    st().add_err = "Bu liste zaten sabitli".into();
                }
            }
            None if text.trim().is_empty() => {}
            None => st().add_err = "Bu bir Spotify çalma listesi bağlantısı değil".into(),
        }
    }
    let err = st().add_err.clone();
    if !err.is_empty() {
        ui.add_space(4.0);
        ui.label(egui::RichText::new(err).font(f_reg(13.0)).color(Color32::from_rgb(255, 150, 150)));
    }
    ui.add_space(10.0);
}

fn cards(app: &mut App, ui: &mut egui::Ui, pins: &[Pin]) {
    let w = ui.available_width();
    let gap = 18.0;
    let cols = ((w + gap) / (190.0 + gap)).floor().max(1.0) as usize;
    let cw = (w - gap * (cols as f32 - 1.0)) / cols as f32;
    let ch = cw + 62.0;
    let rows = pins.len().div_ceil(cols);
    let (grid, _) = ui.allocate_exact_size(Vec2::new(w, rows as f32 * (ch + gap) + 8.0), Sense::hover());
    let grid = Rect::from_min_max(grid.min + Vec2::new(0.0, 8.0), grid.max);
    let accent = rgb(app.accent);
    let renaming = st().renaming.clone();
    for (i, p) in pins.iter().enumerate() {
        let r = Rect::from_min_size(grid.min + Vec2::new((i % cols) as f32 * (cw + gap), (i / cols) as f32 * (ch + gap)), Vec2::new(cw, ch));
        if !ui.is_rect_visible(r) {
            continue;
        }
        let resp = ui.interact(r, ui.make_persistent_id(("sp-pin", &p.id)), Sense::click());
        let lift = ui.ctx().animate_bool_with_time(ui.make_persistent_id(("sp-pin-lift", &p.id)), resp.contains_pointer(), 0.18);
        let art = Rect::from_min_size(r.min - Vec2::new(0.0, 4.0 * lift), Vec2::splat(cw));
        draw_cover(app, ui, p, art, 8.0, lift, true);
        let art = Rect::from_min_size(r.min, Vec2::splat(cw));
        let playing_here = ctx_is(&app.engine.state.lock().unwrap().context_uri, &p.id);
        match renaming.as_ref().filter(|(id, _)| *id == p.id) {
            Some((_, name)) => rename_field(ui, &p.id, name, Rect::from_min_size(Pos2::new(r.left(), art.bottom() + 6.0), Vec2::new(cw, 26.0))),
            None => {
                let g = wrapped(ui, &p.name, f_semi(15.0), if playing_here { accent } else { WHITE }, cw, 1);
                ui.painter().galley(Pos2::new(r.left(), art.bottom() + 10.0), g, WHITE);
            }
        }
        let g = wrapped(ui, &sub_of(p), f_reg(13.0), dim(), cw, 1);
        ui.painter().galley(Pos2::new(r.left(), art.bottom() + 32.0), g, WHITE);

        let mut menu: Option<u8> = None;
        resp.context_menu(|ui| {
            menu_style(ui);
            for (k, icon, label) in [(0u8, I_PLAY, "Çal"), (1, I_LIST, "Şarkıları göster"), (2, crate::menus::I_EDIT, "Yeniden adlandır"), (3, crate::menus::I_LINK, "Bağlantıyı kopyala"), (4, I_EXPAND, "Spotify'da aç"), (5, crate::menus::I_DELETE, "Kaldır")] {
                if k == 5 {
                    ui.add_space(3.0);
                    ui.separator();
                    ui.add_space(3.0);
                }
                if mi(ui, icon, label) {
                    menu = Some(k);
                    ui.close();
                }
            }
        });
        let link = format!("https://open.spotify.com/playlist/{}", p.id);
        match menu {
            Some(0) => play(app, &p.id),
            Some(1) => st().open_req = Some(p.id.clone()),
            Some(2) => st().renaming = Some((p.id.clone(), p.name.clone())),
            Some(3) => app.acts.push(Act::Copy(link)),
            Some(4) => crate::webapi::open_browser(&link),
            Some(5) => {
                let mut s = st();
                s.pins.retain(|x| x.id != p.id);
                mark(&mut s);
                drop(s);
                toast(app, "Liste ana sayfadan kaldırıldı");
            }
            _ => {}
        }

        let mut played = false;
        if resp.contains_pointer() {
            let pc = art.right_bottom() - Vec2::new(30.0, 30.0);
            if play_btn(ui, &format!("sp-pin-p{i}"), pc, 22.0, accent, false) {
                played = true;
                play(app, &p.id);
            }
        }
        if !played && resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
            play(app, &p.id);
        }
    }
}

fn rename_field(ui: &mut egui::Ui, id: &str, name: &str, r: Rect) {
    ui.painter().rect_filled(r, 6.0, Color32::from_white_alpha(30));
    let mut text = name.to_string();
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(r.shrink2(Vec2::new(8.0, 4.0))));
    let resp = child.add(egui::TextEdit::singleline(&mut text).id_salt(("sp-pin-rename", id)).font(f_semi(14.5)).frame(egui::Frame::NONE).desired_width(f32::INFINITY));
    let fid = resp.id;
    let first = ui.ctx().data(|d| d.get_temp::<bool>(fid.with("init"))).is_none();
    if first {
        ui.ctx().data_mut(|d| d.insert_temp(fid.with("init"), true));
        resp.request_focus();
    }
    let mut s = st();
    if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
        s.renaming = None;
        ui.ctx().data_mut(|d| d.remove::<bool>(fid.with("init")));
        return;
    }
    if resp.changed() {
        s.renaming = Some((id.to_string(), text.clone()));
    }
    if resp.lost_focus() && !first {
        s.renaming = None;
        ui.ctx().data_mut(|d| d.remove::<bool>(fid.with("init")));
        let t = text.trim();
        if !t.is_empty() {
            if let Some(p) = s.pins.iter_mut().find(|p| p.id == id) {
                if p.name != t {
                    p.name = t.to_string();
                    p.renamed = true;
                    mark(&mut s);
                }
            }
        }
    }
}

/// Search page: the query is a Spotify playlist link.
pub(crate) fn search_card(app: &mut App, ui: &mut egui::Ui, id: &str) {
    fetch_meta(app, id);
    let meta = st().meta.get(id).cloned();
    let pin = st().pins.iter().find(|p| p.id == id).cloned();
    let pinned = pin.is_some();
    let shown = pin.unwrap_or_else(|| {
        let (name, image) = match &meta {
            Some(Meta::Found(n, i)) => (n.clone(), i.clone()),
            _ => (DEFAULT_NAME.to_string(), String::new()),
        };
        Pin { id: id.to_string(), name, image, ..Default::default() }
    });
    let w = ui.available_width().min(620.0);
    ui.add_space(4.0);
    let (r, resp) = ui.allocate_exact_size(Vec2::new(w, 148.0), Sense::hover());
    ui.painter().rect_filled(r, 14.0, Color32::from_white_alpha(if resp.contains_pointer() { 24 } else { 16 }));
    let art = Rect::from_min_size(r.min + Vec2::splat(14.0), Vec2::splat(120.0));
    draw_cover(app, ui, &shown, art, 8.0, 0.0, false);
    let x = art.right() + 18.0;
    let tw = r.right() - x - 14.0;
    let g = kicker(ui, "SPOTIFY ÇALMA LİSTESİ BAĞLANTISI", 10.5, dim());
    ui.painter().galley(Pos2::new(x, art.top() + 2.0), g, WHITE);
    let g = wrapped(ui, &shown.name, f_serif(26.0), WHITE, tw, 1);
    ui.painter().galley(Pos2::new(x, art.top() + 18.0), g, WHITE);
    let note = match &meta {
        Some(Meta::Loading) | None => "Bilgileri alınıyor…".to_string(),
        Some(Meta::Found(..)) => if shown.tracks.is_empty() { "Spotify çalma listesi".to_string() } else { sub_of(&shown) },
        Some(Meta::Missing) => "Spotify'ın kendi listesi: adı ve kapağı uygulamalara verilmiyor, ama çalmayı deneyebilirsin.".to_string(),
    };
    let g = wrapped(ui, &note, f_reg(13.0), dim(), tw, 2);
    ui.painter().galley(Pos2::new(x, art.top() + 54.0), g, WHITE);
    let by = art.bottom() - 36.0;
    let pin_r = Rect::from_min_size(Pos2::new(x, by), Vec2::new(250.0, 36.0));
    let play_r = Rect::from_min_size(Pos2::new(pin_r.right() + 10.0, by), Vec2::new(92.0, 36.0));
    let accent = rgb(app.accent);
    let (icon, label) = if pinned { (crate::menus::I_CHECK, "Ana sayfada sabitli") } else { (crate::menus::I_ADD, "Bu listeyi ana sayfaya sabitle") };
    if pill_btn(ui, "sp-search-pin", pin_r, icon, label, None) {
        if pinned {
            toast(app, "Bu liste zaten ana sayfada");
        } else if add_pin(app, id) {
            crate::views::remember_search(&app.search_text);
            toast(app, "Liste ana sayfaya sabitlendi");
        }
    }
    if pill_btn(ui, "sp-search-play", play_r, I_PLAY, "Çal", Some(accent)) {
        play(app, id);
    }
    ui.add_space(10.0);
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "37i9dQZEVXcJZyENOWUFo7";

    #[test]
    fn parses_share_links() {
        for q in [
            "https://open.spotify.com/playlist/37i9dQZEVXcJZyENOWUFo7",
            "https://open.spotify.com/playlist/37i9dQZEVXcJZyENOWUFo7?si=abc123def456",
            "  https://open.spotify.com/intl-tr/playlist/37i9dQZEVXcJZyENOWUFo7?si=x&pi=y \n",
            "open.spotify.com/playlist/37i9dQZEVXcJZyENOWUFo7",
            "https://open.spotify.com/user/spotify/playlist/37i9dQZEVXcJZyENOWUFo7",
            "https://open.spotify.com/playlist/37i9dQZEVXcJZyENOWUFo7/",
            "spotify:playlist:37i9dQZEVXcJZyENOWUFo7",
            "spotify:user:spotify:playlist:37i9dQZEVXcJZyENOWUFo7",
        ] {
            assert_eq!(playlist_id(q).as_deref(), Some(ID), "{q}");
        }
    }

    #[test]
    fn rejects_non_playlists() {
        for q in [
            "",
            "haftalık keşif",
            "https://open.spotify.com/album/37i9dQZEVXcJZyENOWUFo7",
            "https://open.spotify.com/track/37i9dQZEVXcJZyENOWUFo7",
            "spotify:album:37i9dQZEVXcJZyENOWUFo7",
            "https://open.spotify.com/playlist/37i9dQZEVX",
            "https://open.spotify.com/playlist/37i9dQZEVXcJZyENOWUFo7xx",
            "https://open.spotify.com/playlist/37i9dQZEVXcJZyENOWUFo7-x",
            "https://example.com/playlist/37i9dQZEVXcJZyENOWUFo7",
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
        ] {
            assert_eq!(playlist_id(q), None, "{q}");
        }
    }

    #[test]
    fn context_match() {
        assert!(ctx_is("spotify:playlist:37i9dQZEVXcJZyENOWUFo7", ID));
        assert!(ctx_is("spotify:user:spotify:playlist:37i9dQZEVXcJZyENOWUFo7", ID));
        assert!(!ctx_is("spotify:album:37i9dQZEVXcJZyENOWUFo7", ID));
        assert!(!ctx_is("", ID));
    }

    fn row(u: &str) -> TrackRow {
        TrackRow { uri: format!("spotify:track:{u}"), name: u.into(), artists: vec![("A".into(), "a1".into())], image: format!("img{u}"), ..Default::default() }
    }

    #[test]
    fn merge_appends_and_replaces_new_week() {
        let mut c = vec![row("1"), row("2")];
        assert!(merge(&mut c, vec![row("2"), row("3")], true));
        assert_eq!(c.len(), 3);
        assert!(!merge(&mut c, vec![row("3")], false));
        // a fresh start with none of the old tracks: a new list replaces the cache
        assert!(merge(&mut c, vec![row("9")], true));
        assert_eq!(c.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(), ["9"]);
    }

    #[test]
    fn json_round_trip() {
        let pins = vec![Pin { id: ID.into(), name: "Haftalık Keşif".into(), image: String::new(), renamed: true, tracks: vec![row("1"), row("2")] }];
        let back = from_json(&serde_json::from_str(&to_json(&pins).to_string()).unwrap());
        assert_eq!(back.len(), 1);
        assert_eq!((back[0].id.as_str(), back[0].name.as_str(), back[0].renamed), (ID, "Haftalık Keşif", true));
        assert_eq!(back[0].tracks.iter().map(|r| r.uri.as_str()).collect::<Vec<_>>(), ["spotify:track:1", "spotify:track:2"]);
        assert_eq!(back[0].tracks[0].artists, pins[0].tracks[0].artists);
        // bad ids are dropped, empty names get the default
        let v = serde_json::json!({"pins": [{"id": "short"}, {"id": ID, "name": " "}]});
        let p = from_json(&v);
        assert_eq!(p.len(), 1);
        assert_eq!(p[0].name, DEFAULT_NAME);
    }
}
