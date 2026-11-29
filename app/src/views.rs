//! Library pages: home, library, liked songs, playlist/album/artist, search.
//! The store lock is held while drawing; anything that would lock it again
//! (navigation, playback, API requests) is queued in `self.acts`.

use crate::webapi::{Card, Kind, TrackRow};
use crate::*;
use eframe::egui::{self, Align2, Color32, Pos2, Rect, Sense, Vec2};

const ROW_H: f32 = 56.0;

fn seen_path() -> std::path::PathBuf {
    std::path::PathBuf::from(std::env::var("APPDATA").unwrap_or_default()).join("muzik").join("seen_playlists.json")
}

fn row_json(r: &TrackRow) -> serde_json::Value {
    serde_json::json!({"uri": r.uri, "name": r.name, "artists": r.artists, "album": r.album, "album_id": r.album_id, "image": r.image, "image_large": r.image_large, "duration_ms": r.duration_ms})
}

/// Rows remembered per playlist URI (from Soloist while it plays them).
pub fn load_seen() -> std::collections::HashMap<String, Vec<TrackRow>> {
    let mut out = std::collections::HashMap::new();
    let Ok(text) = std::fs::read_to_string(seen_path()) else { return out };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) else { return out };
    if let Some(o) = v.as_object() {
        for (k, list) in o {
            let rows = list
                .as_array()
                .map(|a| {
                    a.iter()
                        .map(|r| TrackRow {
                            uri: r["uri"].as_str().unwrap_or("").into(),
                            name: r["name"].as_str().unwrap_or("").into(),
                            artists: r["artists"].as_array().map(|x| x.iter().map(|p| (p[0].as_str().unwrap_or("").into(), p[1].as_str().unwrap_or("").into())).collect()).unwrap_or_default(),
                            album: r["album"].as_str().unwrap_or("").into(),
                            album_id: r["album_id"].as_str().unwrap_or("").into(),
                            image: r["image"].as_str().unwrap_or("").into(),
                            image_large: r["image_large"].as_str().unwrap_or("").into(),
                            duration_ms: r["duration_ms"].as_u64().unwrap_or(0),
                        })
                        .collect()
                })
                .unwrap_or_default();
            out.insert(k.clone(), rows);
        }
    }
    out
}

fn local_hour() -> u16 {
    let mut st = unsafe { std::mem::zeroed::<windows_sys::Win32::Foundation::SYSTEMTIME>() };
    unsafe { windows_sys::Win32::System::SystemInformation::GetLocalTime(&mut st) };
    st.wHour
}

fn greeting() -> &'static str {
    match local_hour() {
        5..=11 => "Günaydın",
        12..=17 => "İyi günler",
        18..=22 => "İyi akşamlar",
        _ => "İyi geceler",
    }
}

/// "24 dakika önce", "2 hafta önce", "12 Mar 2025"
pub fn rel_time(ts: i64) -> String {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(ts);
    let d = (now - ts).max(0);
    match d {
        0..=59 => "az önce".into(),
        60..=3599 => format!("{} dakika önce", d / 60),
        3600..=86_399 => format!("{} saat önce", d / 3600),
        86_400..=604_799 => format!("{} gün önce", d / 86_400),
        604_800..=2_591_999 => format!("{} hafta önce", d / 604_800),
        _ => {
            let days = ts.div_euclid(86_400);
            // civil from days (Howard Hinnant)
            let z = days + 719_468;
            let era = z.div_euclid(146_097);
            let doe = z - era * 146_097;
            let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
            let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
            let mp = (5 * doy + 2) / 153;
            let dd = doy - (153 * mp + 2) / 5 + 1;
            let m = if mp < 10 { mp + 3 } else { mp - 9 };
            let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
            const M: [&str; 12] = ["Oca", "Şub", "Mar", "Nis", "May", "Haz", "Tem", "Ağu", "Eyl", "Eki", "Kas", "Ara"];
            format!("{dd} {} {y}", M[(m - 1) as usize])
        }
    }
}

// ------------------------------------------------------------ recent plays

/// YouTube rows carry the watch link as their uri (same key the player uses).
fn is_yt_row(r: &TrackRow) -> bool {
    r.uri.starts_with("https://www.youtube.com/watch?v=")
}

fn row_track(r: &TrackRow) -> crate::source::Track {
    if let Some(id) = r.uri.strip_prefix("https://www.youtube.com/watch?v=") {
        if let Some(e) = crate::history::entries().into_iter().find(|e| e.track.id.id == id) {
            return e.track;
        }
    }
    r.into()
}

/// Spotify's recently played + Mood's own history (YouTube), newest first.
fn merged_recent(spotify: &[TrackRow], at: &[i64]) -> Vec<TrackRow> {
    let mut all: Vec<(i64, TrackRow)> = spotify.iter().enumerate().map(|(i, r)| (at.get(i).copied().unwrap_or(0), r.clone())).collect();
    for e in crate::history::entries() {
        if e.track.id.kind == crate::source::SourceKind::YouTube {
            let mut r = TrackRow::from(&e.track);
            r.uri = crate::yt_ui::yt_link(&e.track.id.id);
            all.push((e.at, r));
        }
    }
    all.sort_by(|a, b| b.0.cmp(&a.0));
    all.into_iter().map(|x| x.1).collect()
}

// ------------------------------------------------------------ recent searches

static RECENT_Q: std::sync::Mutex<Option<Vec<String>>> = std::sync::Mutex::new(None);

fn recent_q_path() -> std::path::PathBuf {
    crate::soloist::data_dir().join("recent_searches.json")
}

/// Recent search texts, newest first (loaded once from disk).
pub(crate) fn recent_searches() -> Vec<String> {
    let mut g = RECENT_Q.lock().unwrap();
    g.get_or_insert_with(|| {
        std::fs::read_to_string(recent_q_path())
            .ok()
            .and_then(|t| serde_json::from_str::<Vec<String>>(&t).ok())
            .unwrap_or_default()
    })
    .clone()
}

fn save_recent(v: &[String]) {
    *RECENT_Q.lock().unwrap() = Some(v.to_vec());
    let _ = std::fs::write(recent_q_path(), serde_json::to_string(v).unwrap_or_default());
}

/// Remember a search (Enter or a played result). Links are not kept.
pub(crate) fn remember_search(q: &str) {
    let q = q.trim();
    if q.chars().count() < 2 || q.contains("://") {
        return;
    }
    let mut v = recent_searches();
    v.retain(|x| !x.eq_ignore_ascii_case(q));
    v.insert(0, q.to_string());
    v.truncate(12);
    save_recent(&v);
}

fn forget_search(q: &str) {
    let mut v = recent_searches();
    v.retain(|x| x != q);
    save_recent(&v);
}

fn section(ui: &mut egui::Ui, text: &str) {
    ui.add_space(26.0);
    ui.label(egui::RichText::new(text).font(f_serif(27.0)).color(WHITE));
    ui.add_space(10.0);
}

/// Right-click menu for playlist / album / artist cards and sidebar rows.
pub fn card_menu(resp: &egui::Response, c: &Card, uid: &str, in_library: bool, own: &[(String, String)], pinned: bool, acts: &mut Vec<Act>) {
    use crate::menus::{Dialog, I_ADD, I_DELETE, I_EDIT, I_HEART_OUT, I_LINK, I_PEOPLE};
    resp.context_menu(|ui| {
        menu_style(ui);
        let liked = c.id == "__liked";
        let ctx = if liked { format!("spotify:user:{uid}:collection") } else { c.uri.clone() };
        let kind = if liked { Kind::Playlist } else { c.kind };
        if mi(ui, I_PLAY, "Çal") {
            acts.push(Act::PlayCtx(ctx.clone(), None));
            ui.close();
        }
        if c.kind != Kind::Artist && mi(ui, I_LIST, "Sıraya ekle") {
            acts.push(Act::QueueAll(kind, c.id.clone()));
            ui.close();
        }
        if mi(ui, I_PEOPLE, "Jam başlat") {
            acts.push(Act::Go(View::Jam));
            ui.close();
        }
        if mi(ui, I_EXPAND, "Aç") {
            acts.push(if liked { Act::Go(View::Liked) } else { Act::Go(View::Open(c.kind, c.id.clone())) });
            ui.close();
        }
        ui.add_space(3.0);
        ui.separator();
        ui.add_space(3.0);
        if c.kind == Kind::Playlist && c.owned && !liked {
            if mi(ui, I_EDIT, "Ayrıntıları düzenle…") {
                acts.push(Act::Dialog(Dialog::Details(c.id.clone(), c.name.clone(), String::new(), false)));
                ui.close();
            }
            if mi(ui, I_DELETE, "Sil…") {
                acts.push(Act::Dialog(Dialog::Delete(c.id.clone(), c.name.clone())));
                ui.close();
            }
        } else if !liked && in_library {
            let label = if c.kind == Kind::Artist { "Takibi bırak" } else { "Kütüphaneden kaldır" };
            if mi(ui, I_HEART_OUT, label) {
                acts.push(Act::Saved(c.uri.clone(), false));
                ui.close();
            }
        } else if !liked {
            let label = if c.kind == Kind::Artist { "Takip et" } else { "Kütüphaneye ekle" };
            if mi(ui, I_HEART, label) {
                acts.push(Act::Saved(c.uri.clone(), true));
                ui.close();
            }
        }
        if mi(ui, I_ADD, "Çalma listesi oluştur") {
            acts.push(Act::Dialog(Dialog::Create(String::new(), false)));
            ui.close();
        }
        if c.kind == Kind::Playlist && c.owned && !liked {
            ui.add_space(3.0);
            ui.separator();
            ui.add_space(3.0);
            let public = c.public.unwrap_or(false);
            if mi(ui, if public { I_HEART_OUT } else { I_PEOPLE }, if public { "Gizli yap" } else { "Profilde herkese açık yap" }) {
                acts.push(Act::SetPublic(c.id.clone(), !public));
                ui.close();
            }
        }
        if c.kind == Kind::Artist {
            if mi(ui, I_SHUFFLE, "Sanatçı karışımı") {
                acts.push(Act::ArtistMix(c.id.clone(), c.name.clone()));
                ui.close();
            }
        } else {
            let targets: Vec<&(String, String)> = own.iter().filter(|(id, _)| *id != c.id).collect();
            if !targets.is_empty() {
                ui.menu_button(mi_text(I_ADD, "Başka bir çalma listesine ekle"), |ui| {
                    menu_style(ui);
                    for (id, name) in targets {
                        if mi(ui, I_MUSIC, name) {
                            acts.push(Act::CopyInto(kind, c.id.clone(), id.clone(), name.clone()));
                            ui.close();
                        }
                    }
                });
            }
        }
        if c.kind == Kind::Playlist && !liked {
            if mi(ui, "\u{E718}", if pinned { "Sabitlemeyi kaldır" } else { "Çalma listesini sabitle" }) {
                acts.push(Act::Pin(c.id.clone()));
                ui.close();
            }
        }
        if !liked {
            ui.menu_button(mi_text(I_LINK, "Paylaş"), |ui| {
                menu_style(ui);
                let web = crate::menus::web_link(&c.uri);
                if mi(ui, I_LINK, "Bağlantıyı kopyala") {
                    acts.push(Act::Copy(web.clone()));
                    ui.close();
                }
                if c.kind != Kind::Artist || true {
                    let embed = web.replacen("open.spotify.com/", "open.spotify.com/embed/", 1);
                    if mi(ui, I_EDIT, "Gömme kodunu kopyala") {
                        acts.push(Act::Copy(format!("<iframe style=\"border-radius:12px\" src=\"{embed}\" width=\"100%\" height=\"352\" frameborder=\"0\" allow=\"autoplay; clipboard-write; encrypted-media; fullscreen; picture-in-picture\" loading=\"lazy\"></iframe>")));
                        ui.close();
                    }
                }
            });
        }
    });
}

/// Liked songs in the user's local custom order (new likes first).
pub fn order_liked(liked: &[TrackRow], order: &[String]) -> Vec<TrackRow> {
    if order.is_empty() {
        return liked.to_vec();
    }
    let pos: std::collections::HashMap<&str, usize> = order.iter().enumerate().map(|(i, u)| (u.as_str(), i)).collect();
    let mut fresh: Vec<TrackRow> = liked.iter().filter(|t| !pos.contains_key(t.uri.as_str())).cloned().collect();
    let mut known: Vec<TrackRow> = liked.iter().filter(|t| pos.contains_key(t.uri.as_str())).cloned().collect();
    known.sort_by_key(|t| pos[t.uri.as_str()]);
    fresh.extend(known);
    fresh
}

pub fn liked_order_path() -> std::path::PathBuf {
    std::path::PathBuf::from(std::env::var("APPDATA").unwrap_or_default()).join("muzik").join("liked_order.json")
}

pub struct RowCtx<'a> {
    pub liked: &'a std::collections::HashSet<String>,
    pub playlists: &'a [Card],
    /// own playlist the rows belong to (enables "remove from this playlist")
    pub from_pl: Option<&'a str>,
    /// rows can be dragged to reorder (own playlist, no sort/filter)
    pub reorder: bool,
}

enum RowEv {
    None,
    Play,
}

impl App {
    /// Remember the tracks Soloist reports for the playing playlist, so pages
    /// the Web API hides (other people's playlists) still get a track list.
    pub(crate) fn collect_seen(&mut self, st: &soloist::State) {
        if st.context_uri.starts_with("spotify:playlist:") {
            let list = self.seen.entry(st.context_uri.clone()).or_default();
            let mut changed = false;
            let rows = st.current_row.iter().chain(st.upcoming.iter().filter(|q| q.source == "context").filter_map(|q| q.row.as_ref()));
            for r in rows {
                if !list.iter().any(|x| x.uri == r.uri) {
                    list.push(r.clone());
                    changed = true;
                }
            }
            if changed && self.seen_dirty.is_none() {
                self.seen_dirty = Some(Instant::now());
            }
        }
        if self.seen_dirty.is_some_and(|t| t.elapsed() > Duration::from_secs(3)) {
            self.seen_dirty = None;
            let obj: serde_json::Map<String, serde_json::Value> = self.seen.iter().map(|(k, v)| (k.clone(), serde_json::Value::Array(v.iter().map(row_json).collect()))).collect();
            let p = seen_path();
            if let Some(d) = p.parent() {
                let _ = std::fs::create_dir_all(d);
            }
            let _ = std::fs::write(p, serde_json::Value::Object(obj).to_string());
        }
    }

    pub(crate) fn page(&mut self, ui: &mut egui::Ui, st: &soloist::State, main: Rect) {
        // back button
        if !self.back.is_empty() && self.view != View::Home {
            if icon_btn(ui, "page-back", Pos2::new(main.left() + 18.0, main.top() + 26.0), 17.0, I_BACK, 14.0, WHITE) {
                if let Some(v) = self.back.pop() {
                    self.view = v;
                }
            }
        }
        let body = Rect::from_min_max(Pos2::new(main.left(), main.top() + 52.0), main.max);
        let mut ui = ui.new_child(egui::UiBuilder::new().max_rect(body));
        let current = st.track.as_ref().map(|t| t.uri.clone()).unwrap_or_default();
        if !self.soloist_ok || self.view == View::Setup {
            self.setup_page(&mut ui, st);
            return;
        }
        let logged_in = self.api.store.lock().unwrap().logged_in;
        if !logged_in && !matches!(self.view, View::Now | View::Jam | View::Settings) {
            self.welcome(&mut ui, body);
            return;
        }
        match self.view.clone() {
            View::Home => self.home(&mut ui, &current),
            View::Search => self.search_page(&mut ui, &current),
            View::Library(t) => self.library(&mut ui, t),
            View::Liked => self.liked(&mut ui, body, &current, st),
            View::Open(k, id) => self.open_page(&mut ui, body, k, &id, &current, st),
            View::Jam => self.jam_page(&mut ui, st),
            View::Show(id) => {
                let pods = self.podcasts.clone();
                let accent = self.accent;
                let act = pods.draw_show(&mut ui, &id, &current, &mut |ui, url, r, rad| self.img(ui, url, 0, r, rad), accent);
                self.pod_act(act);
            }
            View::Stats => {
                if let Some(mut s) = self.stats.take() {
                    let accent = self.accent;
                    let act = s.draw(&mut ui, accent, &mut |ui, url, r, rad| self.img(ui, url, 0, r, rad));
                    self.stats = Some(s);
                    match act {
                        Some(crate::stats::StatsAction::PlayTrack(u)) => self.acts.push(Act::PlayUris(vec![u], 0)),
                        Some(crate::stats::StatsAction::OpenAlbum(id)) if !id.is_empty() => self.acts.push(Act::Go(View::Open(Kind::Album, id))),
                        Some(crate::stats::StatsAction::OpenArtist(name)) => {
                            self.search_text = name;
                            self.search_due = Some(Instant::now());
                            self.acts.push(Act::Go(View::Search));
                        }
                        _ => {}
                    }
                }
            }
            View::Settings => self.settings_page(&mut ui, st),
            View::Profile => self.profile(&mut ui, &current),
            View::Recent => self.recent_page(&mut ui, &current),
            View::Mood(id) => self.mood_page(&mut ui, &id, &current, st),
            View::Smart(k) => self.smart_page(&mut ui, k, &current, st),
            View::Now | View::Setup => {}
        }
    }

    fn pod_act(&mut self, a: Option<crate::podcasts::PodAction>) {
        match a {
            Some(crate::podcasts::PodAction::OpenShow(id)) => self.acts.push(Act::Go(View::Show(id))),
            Some(crate::podcasts::PodAction::Play(c, ep)) => self.acts.push(Act::PlayCtx(c, ep)),
            None => {}
        }
    }

    fn welcome(&mut self, ui: &mut egui::Ui, body: Rect) {
        let c = body.center() - Vec2::new(0.0, 60.0);
        self.logo(ui, Rect::from_center_size(c - Vec2::new(0.0, 74.0), Vec2::splat(96.0)));
        ui.painter().text(c, Align2::CENTER_CENTER, "Spotify kütüphanene bağlan", f_serif(36.0), WHITE);
        let g = wrapped(ui, "Beğendiğin şarkılar, çalma listelerin, albümlerin ve arama için Spotify hesabınla bir kez giriş yap. Giriş, tarayıcıda Spotify'ın kendi sayfasında olur.", f_reg(15.0), dim(), 460.0, 4);
        let gs = g.size();
        ui.painter().galley(Pos2::new(c.x - gs.x / 2.0, c.y + 30.0), g, WHITE);
        let r = Rect::from_center_size(Pos2::new(c.x, c.y + 60.0 + gs.y + 24.0), Vec2::new(220.0, 46.0));
        let resp = ui.interact(r, ui.make_persistent_id("login-main"), Sense::click());
        let logging = self.api.store.lock().unwrap().logging_in;
        ui.painter().rect_filled(r, 23.0, if resp.hovered() { WHITE } else { Color32::from_white_alpha(232) });
        ui.painter().text(r.center(), Align2::CENTER_CENTER, if logging { "Tarayıcıda bekleniyor…" } else { "Spotify ile bağlan" }, f_semi(15.0), Color32::from_rgb(16, 14, 22));
        if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
            self.acts.push(Act::Login);
        }
        if let Some(e) = self.api.store.lock().unwrap().errors.get("login") {
            ui.painter().text(Pos2::new(c.x, r.bottom() + 26.0), Align2::CENTER_CENTER, e, f_reg(13.0), Color32::from_rgb(255, 140, 140));
        }
    }

    // ------------------------------------------------------------ shared widgets

    fn liked_art(&self, ui: &egui::Ui, r: Rect, radius: f32) {
        let p = ui.painter();
        p.rect_filled(r, radius, Color32::from_rgb(34, 33, 38));
        let top = Rect::from_min_max(r.min, Pos2::new(r.right(), r.center().y));
        p.rect_filled(top, egui::CornerRadius { nw: radius as u8, ne: radius as u8, sw: 0, se: 0 }, Color32::from_rgb(44, 43, 49));
        p.rect_stroke(r, radius, egui::Stroke::new(1.0, Color32::from_white_alpha(26)), egui::StrokeKind::Inside);
        p.text(r.center(), Align2::CENTER_CENTER, I_HEART, f_icon(r.width() * 0.3), rgb(self.accent).gamma_multiply(1.15));
    }

    /// One track row. Returns Play on double click / click on the number.
    fn track_row(&mut self, ui: &mut egui::Ui, i: usize, t: &TrackRow, current: &str, rc: &RowCtx) -> RowEv {
        self.track_row_ex(ui, i, t, current, rc, 0.0)
    }

    /// [`Self::track_row`] leaving `reserve` px free left of the heart (search's "YouTube" chip).
    fn track_row_ex(&mut self, ui: &mut egui::Ui, i: usize, t: &TrackRow, current: &str, rc: &RowCtx, reserve: f32) -> RowEv {
        let w = ui.available_width();
        let (r, resp) = ui.allocate_exact_size(Vec2::new(w, ROW_H), if rc.reorder { Sense::click_and_drag() } else { Sense::click() });
        if !ui.is_rect_visible(r) {
            return RowEv::None;
        }
        if rc.reorder {
            if resp.drag_started() {
                self.drag_row = Some(i);
            }
            if let (Some(from), Some(p)) = (self.drag_row, ui.ctx().pointer_hover_pos()) {
                if r.contains(p) {
                    let to = if p.y < r.center().y { i } else { i + 1 };
                    self.drag_to = Some(to);
                    if to != from && to != from + 1 {
                        let y = if to == i { r.top() } else { r.bottom() };
                        ui.painter().line_segment([Pos2::new(r.left() + 40.0, y), Pos2::new(r.right(), y)], egui::Stroke::new(2.0, rgb(self.accent)));
                    }
                }
                if from == i {
                    ui.painter().rect_filled(r, 10.0, Color32::from_white_alpha(10));
                }
                ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
            }
        }
        let playing = !current.is_empty() && t.uri == current;
        let accent = rgb(self.accent);
        let yt = is_yt_row(t);
        let liked = rc.liked.contains(&t.uri) || (yt && crate::local_lists::is_liked_uri(&t.uri));
        let gone = crate::webapi::is_unplayable(&t.uri);
        let heart_r = Rect::from_center_size(Pos2::new(r.right() - 82.0, r.center().y), Vec2::splat(30.0));
        let heart = ui.interact(heart_r, ui.make_persistent_id(("row-heart", &t.uri, i)), Sense::click());
        let hovered = resp.hovered() || heart.hovered();
        if hovered || playing {
            ui.painter().rect_filled(r, 10.0, Color32::from_white_alpha(if hovered { 20 } else { 12 }));
        }
        let num = Rect::from_min_size(r.min, Vec2::new(44.0, ROW_H));
        let over_num = hovered && ui.ctx().pointer_hover_pos().is_some_and(|p| num.contains(p));
        if gone {
            ui.painter().text(num.center(), Align2::CENTER_CENTER, format!("{}", i + 1), f_mono(12.5), Color32::from_white_alpha(60));
        } else if hovered {
            ui.painter().text(num.center(), Align2::CENTER_CENTER, I_PLAY, f_icon(13.0), WHITE);
        } else if playing {
            ui.painter().text(num.center(), Align2::CENTER_CENTER, I_VOLUME, f_icon(14.0), accent);
        } else {
            ui.painter().text(num.center(), Align2::CENTER_CENTER, format!("{}", i + 1), f_mono(12.5), faint());
        }
        let art = Rect::from_min_size(Pos2::new(r.left() + 52.0, r.top() + 8.0), Vec2::splat(40.0));
        let url = t.image.clone();
        self.img(ui, &url, 96, art, 6.0);
        let x0 = art.right() + 14.0;
        let usable = w - (x0 - r.left()) - 110.0 - reserve;
        let tw = (w - (x0 - r.left()) - 110.0) * 0.56;
        if gone {
            ui.painter().rect_filled(art, 6.0, Color32::from_black_alpha(150));
        }
        let (c_title, c_sub) = if gone { (Color32::from_white_alpha(90), Color32::from_white_alpha(60)) } else { (if playing { accent } else { WHITE }, dim()) };
        let g = wrapped(ui, &t.name, f_semi(15.0), c_title, tw - 12.0, 1);
        ui.painter().galley(Pos2::new(x0, r.top() + 9.0), g, WHITE);
        let mut ax = x0;
        if crate::webapi::is_explicit(&t.uri) {
            let b = Rect::from_min_size(Pos2::new(x0, r.top() + 31.0), Vec2::new(14.0, 14.0));
            ui.painter().rect_filled(b, 3.0, Color32::from_white_alpha(if gone { 50 } else { 150 }));
            ui.painter().text(b.center(), Align2::CENTER_CENTER, "E", f_bold(9.5), Color32::from_rgb(18, 16, 22));
            ax += 20.0;
        }
        if yt {
            ax += crate::yt_ui::yt_badge(ui, Pos2::new(ax, r.top() + 38.0), 9.0) + 6.0;
        }
        if let Some(id) = artist_links(ui, Pos2::new(ax, r.top() + 30.0), &t.artists, f_reg(13.0), c_sub, tw - 12.0 - (ax - x0), &format!("row{i}-{}", t.uri)) {
            self.acts.push(Act::Go(View::Open(Kind::Artist, id)));
        }
        let album_txt = if gone { "Bu bölgede kullanılamıyor".to_string() } else { t.album.clone() };
        let album_w = if self.show_added { (usable - tw) * 0.58 } else { usable - tw };
        let g = wrapped(ui, &album_txt, f_reg(13.5), c_sub, album_w - 12.0, 1);
        ui.painter().galley(Pos2::new(x0 + tw, r.center().y - 9.0), g, WHITE);
        if self.show_added {
            if let Some(ts) = crate::mood_ui::row_added(&self.view, &t.uri) {
                ui.painter().text(Pos2::new(x0 + tw + album_w, r.center().y), Align2::LEFT_CENTER, rel_time(ts), f_reg(13.0), c_sub);
            }
        }
        ui.painter().text(Pos2::new(r.right() - 18.0, r.center().y), Align2::RIGHT_CENTER, fmt_ms(t.duration_ms as f64), f_mono(12.0), dim());
        if liked || hovered {
            let col = if liked { accent } else if heart.hovered() { WHITE } else { dim() };
            ui.painter().text(heart_r.center(), Align2::CENTER_CENTER, if liked { I_HEART } else { menus::I_HEART_OUT }, f_icon(14.0), col);
        }
        let mut acts = Vec::new();
        if heart.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
            acts.push(Act::Like(t.clone(), !liked));
        }
        let mut ev = RowEv::None;
        if !gone && (resp.double_clicked() || (resp.clicked() && over_num)) {
            ev = RowEv::Play;
        }
        // greyed out: a click looks for it on YouTube (when that is set up)
        let yt_alt = gone && self.yt_ready();
        if yt_alt && resp.clicked() {
            ev = RowEv::Play;
        }
        let resp = if yt_alt {
            resp.on_hover_text("Spotify bu şarkıyı kaldırmış ya da burada çalınamıyor · tıkla: YouTube'da ara")
        } else if gone {
            resp.on_hover_text("Spotify bu şarkıyı kaldırmış ya da burada çalınamıyor")
        } else {
            resp
        };
        let artists = t.artists.clone();
        let (uri, album_id, album) = (t.uri.clone(), t.album_id.clone(), t.album.clone());
        resp.context_menu(|ui| {
            menu_style(ui);
            if mi(ui, I_LIST, "Sıraya ekle") {
                acts.push(if yt { Act::Mood(crate::mood_ui::MoodAct::Enqueue(crate::local_lists::track_of_row(t))) } else { Act::Queue(uri.clone()) });
                ui.close();
            }
            if mi(ui, if liked { I_HEART } else { crate::menus::I_HEART_OUT }, if liked { "Beğenilenlerden çıkar" } else { "Beğenilenlere ekle" }) {
                acts.push(Act::Like(t.clone(), !liked));
                ui.close();
            }
            ui.menu_button(mi_text(crate::menus::I_ADD, "Çalma listesine ekle"), |ui| {
                menu_style(ui);
                // YouTube songs can only go to Mood lists
                if !yt {
                    if mi(ui, crate::menus::I_ADD, "Yeni çalma listesi…") {
                        acts.push(Act::Dialog(menus::Dialog::Create(String::new(), false)));
                        ui.close();
                    }
                    ui.add_space(3.0);
                    ui.separator();
                    ui.add_space(3.0);
                    let mut any = false;
                    for pl in rc.playlists.iter().filter(|c| c.owned) {
                        any = true;
                        if mi(ui, I_MUSIC, &pl.name) {
                            acts.push(Act::AddTo(pl.id.clone(), pl.name.clone(), uri.clone()));
                            ui.close();
                        }
                    }
                    if !any {
                        ui.label(egui::RichText::new("Kendi listen yok").color(faint()));
                    }
                    ui.add_space(3.0);
                    ui.separator();
                    ui.add_space(3.0);
                }
                crate::mood_ui::list_menu(ui, &[crate::local_lists::track_of_row(t)], &mut acts);
            });
            if let Some(pid) = rc.from_pl.filter(|p| *p != "__liked") {
                if mi(ui, crate::menus::I_DELETE, "Bu listeden çıkar") {
                    acts.push(Act::RemoveFrom(pid.to_string(), uri.clone()));
                    ui.close();
                }
            }
            ui.add_space(3.0);
            ui.separator();
            ui.add_space(3.0);
            for (name, id) in &artists {
                if !yt && !id.is_empty() && mi(ui, crate::menus::I_PEOPLE, &format!("Sanatçıya git: {name}")) {
                    acts.push(Act::Go(View::Open(Kind::Artist, id.clone())));
                    ui.close();
                }
            }
            if !album_id.is_empty() && mi(ui, I_MUSIC, &format!("Albüme git: {album}")) {
                acts.push(Act::Go(View::Open(Kind::Album, album_id.clone())));
                ui.close();
            }
            if mi(ui, crate::menus::I_LINK, "Bağlantıyı kopyala") {
                acts.push(Act::Copy(menus::web_link(&uri)));
                ui.close();
            }
        });
        self.acts.extend(acts);
        ev
    }

    /// Column headers; clicking one sorts by it (click again to go back).
    fn table_head(&mut self, ui: &mut egui::Ui) {
        let w = ui.available_width();
        let (r, _) = ui.allocate_exact_size(Vec2::new(w, 30.0), Sense::hover());
        let x0 = r.left() + 106.0;
        let usable = w - 106.0 - 110.0;
        let tw = usable * 0.56;
        let mut cols: Vec<(&str, u8, Pos2, Align2)> = vec![
            ("#", 0, Pos2::new(r.left() + 22.0, r.center().y), Align2::CENTER_CENTER),
            ("BAŞLIK", 1, Pos2::new(x0, r.center().y), Align2::LEFT_CENTER),
            ("ALBÜM", 3, Pos2::new(x0 + tw, r.center().y), Align2::LEFT_CENTER),
            ("SÜRE", 4, Pos2::new(r.right() - 18.0, r.center().y), Align2::RIGHT_CENTER),
        ];
        if self.show_added {
            cols.push(("EKLENME TARİHİ", 5, Pos2::new(x0 + tw + (usable - tw) * 0.58, r.center().y), Align2::LEFT_CENTER));
        }
        for (label, key, pos, align) in cols {
            let on = self.table_sort == key && key != 0;
            let text = if on { format!("{label} ▾") } else { label.to_string() };
            let rect = align.anchor_size(pos, Vec2::new(if key == 5 { 120.0 } else { 70.0 }, 26.0));
            let resp = ui.interact(rect, ui.make_persistent_id(("th", label)), Sense::click());
            let g = kicker(ui, &text, 10.5, if on || resp.hovered() { WHITE } else { faint() });
            ui.painter().galley(align.anchor_size(pos, g.size()).min, g, WHITE);
            if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                self.table_sort = if self.table_sort == key { 0 } else { key };
            }
        }
        ui.painter().line_segment([r.left_bottom(), r.right_bottom()], egui::Stroke::new(1.0, Color32::from_white_alpha(26)));
    }

    /// Virtualised table (thousands of rows stay smooth), with filter + sort.
    pub(crate) fn track_table(&mut self, ui: &mut egui::Ui, salt: &str, rows: &[TrackRow], ctx_uri: Option<&str>, current: &str, rc: &RowCtx) {
        if rows.len() > 8 {
            let (bar, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 40.0), Sense::hover());
            let field = Rect::from_min_size(Pos2::new(bar.right() - 260.0, bar.top() + 2.0), Vec2::new(260.0, 34.0));
            ui.painter().rect_filled(field, 17.0, Color32::from_white_alpha(if self.table_filter.is_empty() { 18 } else { 30 }));
            ui.painter().text(Pos2::new(field.left() + 18.0, field.center().y), Align2::CENTER_CENTER, I_SEARCH, f_icon(12.0), dim());
            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(Rect::from_min_max(field.min + Vec2::new(34.0, 9.0), field.max - Vec2::new(12.0, 6.0))));
            child.add(egui::TextEdit::singleline(&mut self.table_filter).hint_text("Bu listede ara").font(f_reg(13.5)).frame(egui::Frame::NONE).desired_width(f32::INFINITY));
        }
        self.table_head(ui);
        ui.add_space(6.0);
        let q = self.table_filter.trim().to_lowercase();
        let sort = self.table_sort;
        let shaped: Option<Vec<TrackRow>> = (!q.is_empty() || sort != 0).then(|| {
            let mut v: Vec<TrackRow> = rows
                .iter()
                .filter(|t| q.is_empty() || t.name.to_lowercase().contains(&q) || t.artist_names().to_lowercase().contains(&q) || t.album.to_lowercase().contains(&q))
                .cloned()
                .collect();
            match sort {
                1 => v.sort_by_key(|t| t.name.to_lowercase()),
                3 => v.sort_by_key(|t| t.album.to_lowercase()),
                4 => v.sort_by_key(|t| std::cmp::Reverse(t.duration_ms)),
                5 => v.sort_by_key(|t| crate::mood_ui::row_added(&self.view, &t.uri).unwrap_or(0)),
                _ => {}
            }
            v
        });
        // sorted lists play as a plain track list (the context order differs)
        let ctx_uri = if sort != 0 { None } else { ctx_uri };
        let rows: &[TrackRow] = shaped.as_deref().unwrap_or(rows);
        let rc = &RowCtx { liked: rc.liked, playlists: rc.playlists, from_pl: rc.from_pl, reorder: rc.from_pl.is_some() && shaped.is_none() };
        if rows.is_empty() && !q.is_empty() {
            ui.label(egui::RichText::new("Eşleşen şarkı yok").font(f_reg(14.0)).color(dim()));
        }
        let mut play: Option<usize> = None;
        egui::ScrollArea::vertical().id_salt(salt).auto_shrink([false, false]).show_rows(ui, ROW_H, rows.len(), |ui, range| {
            ui.spacing_mut().item_spacing.y = 0.0;
            for i in range {
                if let RowEv::Play = self.track_row(ui, i, &rows[i], current, rc) {
                    play = Some(i);
                }
            }
            ui.add_space(24.0);
        });
        if let Some(i) = play {
            self.play_row(rows, i, ctx_uri);
        }
        if self.drag_row.is_some() && !ui.ctx().input(|i| i.pointer.any_down()) {
            if let (Some(from), Some(to), Some(pl)) = (self.drag_row, self.drag_to, rc.from_pl) {
                if to != from && to != from + 1 {
                    self.acts.push(Act::Reorder(pl.to_string(), from, to));
                }
            }
            self.drag_row = None;
            self.drag_to = None;
        }
    }

    fn play_row(&mut self, rows: &[TrackRow], i: usize, ctx_uri: Option<&str>) {
        if crate::webapi::is_unplayable(&rows[i].uri) {
            // greyed out on Spotify: offer a YouTube version (plays only on "Çal")
            self.acts.push(Act::YtFallback(rows[i].clone()));
            return;
        }
        // Mood lists and lists with YouTube rows play through Mood's own queue
        let mood = ctx_uri.and_then(crate::mood_ui::mood_id);
        if mood.is_some() || rows.iter().any(is_yt_row) {
            if let Some(id) = mood {
                crate::mood_ui::set_playing(id);
            }
            self.play_mixed(rows, i, false);
            return;
        }
        // starting a specific song plays the list in order from there
        self.router.set_shuffle(false);
        match ctx_uri {
            Some(c) if !c.is_empty() => self.acts.push(Act::PlayCtx(c.to_string(), Some(rows[i].uri.clone()))),
            _ => {
                let end = (i + 100).min(rows.len());
                self.acts.push(Act::PlayUris(rows[i..end].iter().filter(|r| !crate::webapi::is_unplayable(&r.uri)).map(|r| r.uri.clone()).collect(), 0));
            }
        }
    }

    /// Grid of playlist/album/artist cards.
    /// `uid` is passed in: callers often hold the store lock (re-locking deadlocks).
    pub(crate) fn card_grid(&mut self, ui: &mut egui::Ui, salt: &str, cards: &[Card], max: usize, uid: &str) {
        let w = ui.available_width();
        let gap = 18.0;
        let cols = ((w + gap) / (190.0 + gap)).floor().max(1.0) as usize;
        let cw = (w - gap * (cols as f32 - 1.0)) / cols as f32;
        let ch = cw + 62.0;
        let n = cards.len().min(max);
        if n == 0 {
            return;
        }
        let rows = n.div_ceil(cols);
        let (grid, _) = ui.allocate_exact_size(Vec2::new(w, rows as f32 * (ch + gap) + 8.0), Sense::hover());
        let grid = Rect::from_min_max(grid.min + Vec2::new(0.0, 8.0), grid.max);
        let accent = rgb(self.accent);
        for (i, c) in cards.iter().take(n).enumerate() {
            let r = Rect::from_min_size(grid.min + Vec2::new((i % cols) as f32 * (cw + gap), (i / cols) as f32 * (ch + gap)), Vec2::new(cw, ch));
            if !ui.is_rect_visible(r) {
                continue;
            }
            let resp = ui.interact(r, ui.make_persistent_id((salt, i)), Sense::click());
            let round = c.kind == Kind::Artist;
            let lift = ui.ctx().animate_bool_with_time(ui.make_persistent_id((salt, i, "lift")), resp.contains_pointer(), 0.18);
            let art = Rect::from_min_size(r.min - Vec2::new(0.0, 4.0 * lift), Vec2::splat(cw));
            let radius = if round { cw / 2.0 } else { 8.0 };
            if c.id == "__liked" {
                self.liked_art(ui, art, radius);
            } else {
                let url = c.image.clone();
                self.img_lift(ui, &url, art, radius, 0.35 + 0.65 * lift);
            }
            let art = Rect::from_min_size(r.min, Vec2::splat(cw));
            let g = wrapped(ui, &c.name, f_semi(15.0), WHITE, cw, 1);
            ui.painter().galley(Pos2::new(r.left() + if round { (cw - g.size().x) / 2.0 } else { 0.0 }, art.bottom() + 10.0), g, WHITE);
            let g = wrapped(ui, &c.sub, f_reg(13.0), dim(), cw, 1);
            ui.painter().galley(Pos2::new(r.left() + if round { (cw - g.size().x) / 2.0 } else { 0.0 }, art.bottom() + 32.0), g, WHITE);
            let mut menu_acts = Vec::new();
            let own = self.own_pls.clone();
            card_menu(&resp, c, uid, salt.starts_with("lib"), &own, self.settings.pinned.contains(&c.id), &mut menu_acts);
            self.acts.extend(menu_acts);
            let mut played = false;
            if resp.contains_pointer() {
                let pc = art.right_bottom() - Vec2::new(30.0, 30.0);
                if play_btn(ui, &format!("{salt}-p{i}"), pc, 22.0, accent, false) {
                    played = true;
                    let ctx = if c.id == "__liked" { format!("spotify:user:{uid}:collection") } else { c.uri.clone() };
                    self.acts.push(Act::PlayCtx(ctx, None));
                }
            }
            if !played && resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                if c.id == "__liked" {
                    self.acts.push(Act::Go(View::Liked));
                } else {
                    self.acts.push(Act::Go(View::Open(c.kind, c.id.clone())));
                }
            }
        }
    }

    /// Big page header: artwork, type, title, subtitle, play + shuffle.
    /// Returns (play clicked, shuffle clicked, play button centre).
    pub(crate) fn header(&mut self, ui: &mut egui::Ui, image: Option<&str>, round: bool, kind: &str, title: &str, sub: &str, is_ctx_playing: bool) -> (bool, bool, Pos2) {
        // scrolled down → compact sticky bar so more rows fit (animated like Spotify)
        let mut t = 0.0f32;
        if let Some(salt) = self.hdr_salt.take() {
            let sid = ui.make_persistent_id(egui::IdSalt::new(salt.as_str()));
            let off = egui::scroll_area::State::load(ui.ctx(), sid).map(|s| s.offset().y).unwrap_or(0.0);
            let key = ui.make_persistent_id(("hdr-collapsed", salt.as_str()));
            let mut col = ui.ctx().data(|d| d.get_temp::<bool>(key)).unwrap_or(false);
            if !col && off > 40.0 {
                col = true;
            } else if col && off < 4.0 {
                col = false;
            }
            ui.ctx().data_mut(|d| d.insert_temp(key, col));
            t = ui.ctx().animate_bool_with_time(key.with("anim"), col, 0.24);
        }
        if t <= 0.001 {
            return self.header_full(ui, image, round, kind, title, sub, is_ctx_playing);
        }
        if t >= 0.999 {
            return self.header_compact(ui, image, round, title, is_ctx_playing);
        }
        let e = t * t * (3.0 - 2.0 * t);
        let w = ui.available_width();
        let h = 220.0 + (64.0 - 220.0) * e;
        let (r, _) = ui.allocate_exact_size(Vec2::new(w, h), Sense::hover());
        let clip = r.intersect(ui.clip_rect());
        let mut full = ui.new_child(egui::UiBuilder::new().max_rect(Rect::from_min_size(r.min - Vec2::new(0.0, 40.0 * e), Vec2::new(w, 220.0))));
        full.set_clip_rect(clip);
        full.multiply_opacity((1.0 - e * 1.7).max(0.0));
        let a = self.header_full(&mut full, image, round, kind, title, sub, is_ctx_playing);
        let mut comp = ui.new_child(egui::UiBuilder::new().max_rect(Rect::from_min_size(Pos2::new(r.left(), r.bottom() - 64.0), Vec2::new(w, 64.0))));
        comp.set_clip_rect(clip);
        comp.multiply_opacity(((e - 0.35) / 0.65).clamp(0.0, 1.0));
        let b = self.header_compact(&mut comp, image, round, title, is_ctx_playing);
        if e < 0.5 { (a.0 || b.0, a.1, a.2) } else { (a.0 || b.0, a.1, b.2) }
    }

    fn header_compact(&mut self, ui: &mut egui::Ui, image: Option<&str>, round: bool, title: &str, is_ctx_playing: bool) -> (bool, bool, Pos2) {
        let w = ui.available_width();
        let (r, _) = ui.allocate_exact_size(Vec2::new(w, 64.0), Sense::hover());
        let cy = r.center().y;
        let play = play_btn(ui, &format!("hdr-c-{title}"), Pos2::new(r.left() + 24.0, cy), 22.0, rgb(self.accent), is_ctx_playing);
        let art = Rect::from_min_size(Pos2::new(r.left() + 60.0, cy - 22.0), Vec2::splat(44.0));
        match image {
            Some(url) => {
                let url = url.to_string();
                self.img(ui, &url, 96, art, if round { 22.0 } else { 6.0 });
            }
            None => self.liked_art(ui, art, 6.0),
        }
        let g = wrapped(ui, title, f_serif(28.0), WHITE, (r.right() - 430.0 - art.right()).max(120.0), 1);
        ui.painter().galley(Pos2::new(art.right() + 14.0, cy - g.size().y / 2.0), g, WHITE);
        ui.painter().line_segment([r.left_bottom(), r.right_bottom()], egui::Stroke::new(1.0, Color32::from_white_alpha(18)));
        (play, false, Pos2::new(r.right() - 416.0, cy))
    }

    fn header_full(&mut self, ui: &mut egui::Ui, image: Option<&str>, round: bool, kind: &str, title: &str, sub: &str, is_ctx_playing: bool) -> (bool, bool, Pos2) {
        let w = ui.available_width();
        let (r, _) = ui.allocate_exact_size(Vec2::new(w, 220.0), Sense::hover());
        let art = Rect::from_min_size(r.min, Vec2::splat(200.0));
        let radius = if round { 100.0 } else { 8.0 };
        match image {
            Some(url) => {
                let url = url.to_string();
                self.img_lift(ui, &url, art, radius, 1.0);
            }
            None => {
                tinted_shadow(ui.painter(), art, radius, rgb(self.accent), 0.8);
                self.liked_art(ui, art, radius);
            }
        }
        let x = art.right() + 34.0;
        let tw = r.right() - x - 10.0;
        let g = kicker(ui, kind, 11.0, dim());
        ui.painter().galley(Pos2::new(x, art.top() + 18.0), g, WHITE);
        let g = wrapped(ui, title, f_serif(if title.chars().count() > 24 { 44.0 } else { 60.0 }), WHITE, tw, 2);
        let th = g.size().y;
        ui.painter().galley(Pos2::new(x - 2.0, art.top() + 34.0), g, WHITE);
        let g = wrapped(ui, sub, f_reg(15.0), dim(), tw, 1);
        ui.painter().galley(Pos2::new(x, art.top() + 44.0 + th), g, WHITE);
        let accent = rgb(self.accent);
        let cy = art.bottom() - 24.0;
        let pr = Rect::from_min_size(Pos2::new(x, cy - 22.0), Vec2::new(124.0, 44.0));
        let play = pill_btn(ui, &format!("hdr-{title}"), pr, if is_ctx_playing { I_PAUSE } else { I_PLAY }, if is_ctx_playing { "Duraklat" } else { "Çal" }, Some(accent.gamma_multiply(1.1)));
        let sr = Rect::from_min_size(Pos2::new(pr.right() + 12.0, cy - 22.0), Vec2::new(134.0, 44.0));
        let shuffle = pill_btn(ui, &format!("hdr-sh-{title}"), sr, I_SHUFFLE, "Karıştır", None);
        // extras (save / ⋯) are placed at pc + 116
        (play, shuffle, Pos2::new(sr.right() + 12.0 + 20.0 - 116.0, cy))
    }

    // ------------------------------------------------------------ pages

    fn home(&mut self, ui: &mut egui::Ui, current: &str) {
        let api = self.api.clone();
        let store = api.store.lock().unwrap();
        let mixes = self.mixes.clone();
        egui::ScrollArea::vertical().id_salt("home").auto_shrink([false, false]).show(ui, |ui| {
            let name = store.user_name.split_whitespace().next().unwrap_or("").to_string();
            let hello = if name.is_empty() { greeting().to_string() } else { format!("{}, {name}", greeting()) };
            ui.label(egui::RichText::new(hello).font(f_serif(42.0)).color(WHITE));
            ui.add_space(18.0);

            // quick tiles: liked + first playlists
            let w = ui.available_width();
            let cols = if w > 1100.0 { 4 } else { 2 };
            let gap = 14.0;
            let tw = (w - gap * (cols as f32 - 1.0)) / cols as f32;
            let mut tiles: Vec<Card> = vec![Card { id: "__liked".into(), name: "Beğenilen Şarkılar".into(), ..Default::default() }];
            tiles.extend(store.playlists.iter().take(cols * 2 - 1).cloned());
            let rows = tiles.len().div_ceil(cols);
            let (grid, _) = ui.allocate_exact_size(Vec2::new(w, rows as f32 * (64.0 + gap)), Sense::hover());
            let accent = rgb(self.accent);
            let uid = store.user_id.clone();
            for (i, c) in tiles.iter().enumerate() {
                let r = Rect::from_min_size(grid.min + Vec2::new((i % cols) as f32 * (tw + gap), (i / cols) as f32 * (64.0 + gap)), Vec2::new(tw, 64.0));
                let resp = ui.interact(r, ui.make_persistent_id(("tile", i)), Sense::click());
                ui.painter().rect_filled(r, 8.0, Color32::from_white_alpha(if resp.contains_pointer() { 26 } else { 12 }));
                ui.painter().rect_stroke(r, 8.0, egui::Stroke::new(1.0, Color32::from_white_alpha(if resp.contains_pointer() { 40 } else { 18 })), egui::StrokeKind::Inside);
                let art = Rect::from_min_size(r.min, Vec2::splat(64.0));
                if c.id == "__liked" {
                    self.liked_art(ui, art, 8.0);
                } else {
                    let url = c.image.clone();
                    self.img(ui, &url, 160, art, 8.0);
                }
                let g = wrapped(ui, &c.name, f_semi(15.0), WHITE, tw - 130.0, 2);
                let gh = g.size().y;
                ui.painter().galley(Pos2::new(art.right() + 14.0, r.center().y - gh / 2.0), g, WHITE);
                let mut menu_acts = Vec::new();
                let own = self.own_pls.clone();
                card_menu(&resp, c, &uid, true, &own, self.settings.pinned.contains(&c.id), &mut menu_acts);
                self.acts.extend(menu_acts);
                let mut played = false;
                if resp.contains_pointer() && play_btn(ui, &format!("tile-p{i}"), Pos2::new(r.right() - 30.0, r.center().y), 18.0, accent, false) {
                    played = true;
                    let ctx = if c.id == "__liked" { format!("spotify:user:{uid}:collection") } else { c.uri.clone() };
                    self.acts.push(Act::PlayCtx(ctx, None));
                }
                if !played && resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                    self.acts.push(if c.id == "__liked" { Act::Go(View::Liked) } else { Act::Go(View::Open(Kind::Playlist, c.id.clone())) });
                }
            }

            crate::spotify_pins::home_section(self, ui);
            if !store.recent.is_empty() {
                section(ui, "Senin için karışımlar");
                let mix_accent = self.accent;
                if let Some(k) = mixes.draw_home(ui, &mut |ui, url, r, rad| self.img(ui, url, 0, r, rad), mix_accent) {
                    self.acts.push(Act::Mix(k));
                }
                self.smart_home(ui, &store);
                section(ui, "Son çalınanlar");
                // track cards: one row
                let w = ui.available_width();
                let gap = 18.0;
                let cols = ((w + gap) / (170.0 + gap)).floor().max(1.0) as usize;
                let cw = (w - gap * (cols as f32 - 1.0)) / cols as f32;
                let (row, _) = ui.allocate_exact_size(Vec2::new(w, cw + 68.0), Sense::hover());
                let recent = store.recent.clone();
                for (i, t) in recent.iter().take(cols).enumerate() {
                    let r = Rect::from_min_size(row.min + Vec2::new(i as f32 * (cw + gap), 8.0), Vec2::new(cw, cw + 60.0));
                    let resp = ui.interact(r, ui.make_persistent_id(("recent", i)), Sense::click());
                    // same hover as the other cards: the cover lifts with a tinted shadow
                    let lift = ui.ctx().animate_bool_with_time(ui.make_persistent_id(("recent-lift", i)), resp.contains_pointer(), 0.18);
                    let art = Rect::from_min_size(r.min - Vec2::new(0.0, 4.0 * lift), Vec2::splat(cw));
                    let url = if t.image_large.is_empty() { t.image.clone() } else { t.image_large.clone() };
                    self.img_lift(ui, &url, art, 8.0, 0.35 + 0.65 * lift);
                    let art = Rect::from_min_size(r.min, Vec2::splat(cw));
                    let playing = t.uri == current;
                    let g = wrapped(ui, &t.name, f_semi(15.0), if playing { accent } else { WHITE }, cw, 1);
                    ui.painter().galley(Pos2::new(r.left(), art.bottom() + 10.0), g, WHITE);
                    let g = wrapped(ui, &t.artist_names(), f_reg(13.0), dim(), cw, 1);
                    ui.painter().galley(Pos2::new(r.left(), art.bottom() + 32.0), g, WHITE);
                    if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                        self.play_row(&recent, i, None);
                    }
                }
            }
            self.new_releases_section(ui, &uid);
            if !store.top_artists.is_empty() {
                section(ui, "En çok dinlediğin sanatçılar");
                let a = store.top_artists.clone();
                let cols = ((ui.available_width() + 18.0) / 208.0).floor().max(1.0) as usize;
                self.card_grid(ui, "top", &a, cols, &uid);
            }
            if !store.playlists.is_empty() {
                section(ui, "Çalma listelerin");
                let p = store.playlists.clone();
                self.card_grid(ui, "home-pl", &p, 24, &uid);
            }
            ui.add_space(30.0);
        });
    }

    fn library(&mut self, ui: &mut egui::Ui, tab: u8) {
        let api = self.api.clone();
        let store = api.store.lock().unwrap();
        ui.label(egui::RichText::new("Kütüphane").font(f_serif(42.0)).color(WHITE));
        ui.add_space(12.0);
        ui.horizontal(|ui| {
            for (i, t) in ["Çalma listeleri", "Albümler", "Sanatçılar", "Podcast'ler"].iter().enumerate() {
                let sel = tab as usize == i;
                let g = wrapped(ui, t, f_semi(14.0), if sel { Color32::from_rgb(16, 14, 22) } else { WHITE }, 300.0, 1);
                let (r, resp) = ui.allocate_exact_size(g.size() + Vec2::new(30.0, 16.0), Sense::click());
                ui.painter().rect_filled(r, r.height() / 2.0, if sel { WHITE } else { Color32::from_white_alpha(if resp.hovered() { 40 } else { 24 }) });
                ui.painter().galley(r.min + Vec2::new(15.0, 8.0), g, WHITE);
                if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                    self.lib_tab = i as u8;
                    self.acts.push(Act::Go(View::Library(i as u8)));
                }
                ui.add_space(4.0);
            }
        });
        ui.add_space(18.0);
        if tab == 3 {
            drop(store);
            let pods = self.podcasts.clone();
            let accent = self.accent;
            let mut act = None;
            egui::ScrollArea::vertical().id_salt("lib-pods").auto_shrink([false, false]).show(ui, |ui| {
                act = pods.draw_library(ui, &mut |ui, url, r, rad| self.img(ui, url, 0, r, rad), accent);
                ui.add_space(30.0);
            });
            self.pod_act(act);
            return;
        }
        let (cards, err_key, empty) = match tab {
            0 => {
                let mut v = vec![Card { id: "__liked".into(), name: "Beğenilen Şarkılar".into(), sub: format!("{} şarkı", store.liked_total), ..Default::default() }];
                v.extend(store.playlists.iter().cloned());
                (v, "playlists", "Çalma listesi yok")
            }
            1 => (store.albums.clone(), "albums", "Kaydedilmiş albüm yok"),
            _ => (store.artists.clone(), "artists", "Takip edilen sanatçı yok"),
        };
        let err = store.errors.get(err_key).cloned();
        let uid = store.user_id.clone();
        drop(store);
        egui::ScrollArea::vertical().id_salt(("lib", tab)).auto_shrink([false, false]).show(ui, |ui| {
            if let Some(e) = err {
                ui.label(egui::RichText::new(e).font(f_reg(14.0)).color(Color32::from_rgb(255, 150, 150)));
            } else if cards.is_empty() {
                ui.label(egui::RichText::new(empty).font(f_reg(15.0)).color(dim()));
            }
            self.card_grid(ui, &format!("lib{tab}"), &cards, usize::MAX, &uid);
            ui.add_space(30.0);
        });
    }

    fn liked(&mut self, ui: &mut egui::Ui, _body: Rect, current: &str, st: &soloist::State) {
        let api = self.api.clone();
        let store = api.store.lock().unwrap();
        let ctx = format!("spotify:user:{}:collection", store.user_id);
        // Mood's YouTube likes mixed in by date (None: there are none)
        let merged = crate::local_lists::merge_likes(&store.liked);
        let all: &[TrackRow] = merged.as_deref().unwrap_or(&store.liked);
        let yt_n = all.len() - store.liked.len();
        let total_ms: u64 = all.iter().map(|t| t.duration_ms).sum();
        let mins = total_ms / 60_000;
        let dur = if mins >= 60 { format!("{} sa. {} dk.", mins / 60, mins % 60) } else { format!("{mins} dk.") };
        let sub = format!("{} · {} şarkı, {}{}", store.user_name, store.liked_total + yt_n, dur, if store.liked_loading { " · yükleniyor…" } else { "" });
        let ctx_playing = st.playing() && st.context.eq_ignore_ascii_case("Liked Songs");
        self.hdr_salt = Some(if self.liked_chip == 0 { "liked".to_string() } else { format!("liked-{}", self.liked_chip) });
        let (play, shuffle, _) = self.header(ui, None, false, "ÇALMA LİSTESİ", "Beğenilen Şarkılar", &sub, ctx_playing);
        if play {
            if ctx_playing {
                self.engine.cmd("pause");
            } else {
                self.router.set_shuffle(false);
                if yt_n > 0 {
                    let o = order_liked(all, &self.liked_order);
                    self.play_mixed(&o, 0, false);
                } else if self.liked_order.is_empty() {
                    self.acts.push(Act::PlayCtx(ctx.clone(), None));
                } else {
                    let o = order_liked(&store.liked, &self.liked_order);
                    self.acts.push(Act::PlayUris(o.iter().filter(|t| !crate::webapi::is_unplayable(&t.uri)).take(100).map(|t| t.uri.clone()).collect(), 0));
                }
            }
        }
        if shuffle && yt_n > 0 {
            self.play_mixed(all, 0, true);
        } else if shuffle {
            self.router.set_shuffle(true);
            self.acts.push(Act::PlayCtx(ctx.clone(), None));
        }
        if let Some(e) = store.errors.get("liked") {
            ui.label(egui::RichText::new(e).font(f_reg(14.0)).color(Color32::from_rgb(255, 150, 150)));
        }
        // mood chips from what the DJ engine has learnt about each track
        if self.feats.0.elapsed() > Duration::from_secs(30) {
            self.feats = (Instant::now(), crate::dj::load_features());
        }
        let chips: [(&str, u8); 5] = [("Tümü", 0), ("Enerjik", 1), ("Sakin", 2), ("Hızlı", 3), ("Yavaş", 4)];
        let known = store.liked.iter().filter(|t| self.feats.1.contains_key(&t.uri)).count();
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            for (label, k) in chips {
                let sel = self.liked_chip == k;
                let g = wrapped(ui, label, f_semi(13.0), if sel { Color32::from_rgb(16, 14, 22) } else { WHITE }, 200.0, 1);
                let (r, resp) = ui.allocate_exact_size(g.size() + Vec2::new(26.0, 14.0), Sense::click());
                ui.painter().rect_filled(r, r.height() / 2.0, if sel { WHITE } else { Color32::from_white_alpha(if resp.hovered() { 36 } else { 20 }) });
                ui.painter().galley(r.min + Vec2::new(13.0, 7.0), g, WHITE);
                if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                    self.liked_chip = if sel { 0 } else { k };
                }
                ui.add_space(4.0);
            }
            if !self.liked_order.is_empty() {
                ui.add_space(8.0);
                let g = wrapped(ui, "Sırayı sıfırla", f_semi(13.0), WHITE, 200.0, 1);
                let (r, resp) = ui.allocate_exact_size(g.size() + Vec2::new(26.0, 14.0), Sense::click());
                ui.painter().rect_stroke(r, r.height() / 2.0, egui::Stroke::new(1.0, Color32::from_white_alpha(if resp.hovered() { 120 } else { 60 })), egui::StrokeKind::Inside);
                ui.painter().galley(r.min + Vec2::new(13.0, 7.0), g, WHITE);
                if resp.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text("Eklenme tarihine göre sırala").clicked() {
                    self.liked_order.clear();
                    let _ = std::fs::remove_file(liked_order_path());
                }
            }
            if self.liked_chip != 0 {
                ui.add_space(8.0);
                ui.label(egui::RichText::new(format!("{known} şarkı ölçüldü — dinledikçe artar")).font(f_reg(12.0)).color(faint()));
            }
        });
        ui.add_space(6.0);
        let chip = self.liked_chip;
        let feats = &self.feats.1;
        let rows: Vec<TrackRow> = if chip == 0 {
            Vec::new()
        } else {
            store
                .liked
                .iter()
                .filter(|t| {
                    feats.get(&t.uri).is_some_and(|f| match chip {
                        1 => f.energy >= 0.6,
                        2 => f.energy <= 0.4,
                        3 => f.bpm >= 125.0,
                        _ => f.bpm > 0.0 && f.bpm <= 95.0,
                    })
                })
                .cloned()
                .collect()
        };
        // custom order (local: Spotify does not allow reordering Liked Songs)
        let ordered = crate::views::order_liked(all, &self.liked_order);
        let custom = !self.liked_order.is_empty();
        let rc = RowCtx { liked: &store.liked_set, playlists: &store.playlists, from_pl: (chip == 0).then_some("__liked"), reorder: false };
        self.show_added = true;
        if chip == 0 {
            // with a custom order play our order, not Spotify's
            let ctx_opt = if custom { None } else { Some(ctx.as_str()) };
            self.track_table(ui, "liked", &ordered, ctx_opt, current, &rc);
        } else {
            self.track_table(ui, &format!("liked-{chip}"), &rows, Some(&ctx), current, &rc);
        }
        self.show_added = false;
    }

    /// Profile: picture, counts, this month's top artists and tracks, playlists.
    fn profile(&mut self, ui: &mut egui::Ui, current: &str) {
        self.api.load_profile();
        let api = self.api.clone();
        let store = api.store.lock().unwrap();
        let owned: Vec<Card> = store.playlists.iter().filter(|c| c.owned).cloned().collect();
        let public_n = owned.iter().filter(|c| c.public == Some(true)).count();
        let sub = format!("Herkese açık {} çalma listesi · {} takipçi · {} sanatçı takip ediliyor", public_n, store.followers, store.following_total);
        let (followers, following) = (store.followers, store.following_total);
        let (name, img) = (store.user_name.clone(), store.user_image.clone());
        let artists = store.top_artists_month.clone();
        let tracks = store.top_tracks_month.clone();
        let loading = store.profile_loading;
        let liked_set = store.liked_set.clone();
        let pls = store.playlists.clone();
        let uid = store.user_id.clone();
        drop(store);
        egui::ScrollArea::vertical().id_salt("profile").auto_shrink([false, false]).show(ui, |ui| {
            let w = ui.available_width();
            let (r, _) = ui.allocate_exact_size(Vec2::new(w, 220.0), Sense::hover());
            let art = Rect::from_min_size(r.min + Vec2::new(0.0, 8.0), Vec2::splat(200.0));
            if img.is_empty() {
                ui.painter().circle_filled(art.center(), 100.0, Color32::from_white_alpha(30));
                ui.painter().text(art.center(), Align2::CENTER_CENTER, name.chars().next().map(|c| c.to_uppercase().to_string()).unwrap_or_default(), f_serif(80.0), WHITE);
            } else {
                self.img_lift(ui, &img, art, 100.0, 1.0);
            }
            let x = art.right() + 34.0;
            let g = kicker(ui, "PROFİL", 11.0, dim());
            ui.painter().galley(Pos2::new(x, art.top() + 40.0), g, WHITE);
            let g = wrapped(ui, &name, f_serif(64.0), WHITE, r.right() - x, 1);
            let th = g.size().y;
            ui.painter().galley(Pos2::new(x - 2.0, art.top() + 58.0), g, WHITE);
            // counts: followers / following open Spotify's own lists (no API for them)
            let y = art.top() + 66.0 + th;
            let mut cx = x;
            let parts: [(String, Option<String>); 3] = [
                (format!("Herkese açık {public_n} çalma listesi"), None),
                (format!("{} takipçi", followers), Some(format!("https://open.spotify.com/user/{uid}/followers"))),
                (format!("{following} sanatçı takip ediliyor"), Some(format!("https://open.spotify.com/user/{uid}/following"))),
            ];
            for (i, (text, link)) in parts.iter().enumerate() {
                if i > 0 {
                    let g = wrapped(ui, " · ", f_reg(15.0), dim(), 40.0, 1);
                    let wdt = g.size().x;
                    ui.painter().galley(Pos2::new(cx, y), g, WHITE);
                    cx += wdt;
                }
                let g = wrapped(ui, text, f_reg(15.0), dim(), 300.0, 1);
                let rr = Rect::from_min_size(Pos2::new(cx, y), g.size());
                let hovered = link.is_some() && ui.rect_contains_pointer(rr);
                ui.painter().galley_with_override_text_color(rr.min, g, if hovered { WHITE } else { dim() });
                if hovered {
                    ui.painter().line_segment([rr.left_bottom(), rr.right_bottom()], egui::Stroke::new(1.0, WHITE));
                }
                if let Some(l) = link {
                    if ui.interact(rr, ui.make_persistent_id(("prof-link", i)), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text("Spotify'da aç").clicked() {
                        crate::webapi::open_browser(l);
                    }
                }
                cx = rr.right();
            }
            let _ = &sub;

            section(ui, "Bu ayın en çok dinlenen sanatçıları");
            ui.label(egui::RichText::new("Yalnızca sana görünür").font(f_reg(13.0)).color(faint()));
            ui.add_space(8.0);
            if artists.is_empty() {
                ui.label(egui::RichText::new(if loading { "Yükleniyor…" } else { "Bu ay için yeterli dinleme yok" }).font(f_reg(14.0)).color(dim()));
            }
            self.card_grid(ui, "prof-art", &artists, 6, &uid);

            section(ui, "Bu ayın en çok dinlenen parçaları");
            ui.label(egui::RichText::new("Yalnızca sana görünür").font(f_reg(13.0)).color(faint()));
            ui.add_space(8.0);
            let rc = RowCtx { liked: &liked_set, playlists: &pls, from_pl: None, reorder: false };
            ui.spacing_mut().item_spacing.y = 0.0;
            let mut play = None;
            for (i, t) in tracks.iter().enumerate() {
                if let RowEv::Play = self.track_row(ui, i, t, current, &rc) {
                    play = Some(i);
                }
            }
            if let Some(i) = play {
                self.play_row(&tracks, i, None);
            }
            ui.spacing_mut().item_spacing.y = 8.0;

            if !owned.is_empty() {
                section(ui, "Çalma listelerin");
                self.card_grid(ui, "prof-pl", &owned, usize::MAX, &uid);
            }
            ui.add_space(30.0);
        });
    }

    fn recent_page(&mut self, ui: &mut egui::Ui, current: &str) {
        let api = self.api.clone();
        let store = api.store.lock().unwrap();
        ui.label(egui::RichText::new("Son çalınanlar").font(f_serif(42.0)).color(WHITE));
        ui.add_space(12.0);
        let rows = store.recent.clone();
        let rc = RowCtx { liked: &store.liked_set, playlists: &store.playlists, from_pl: None, reorder: false };
        self.track_table(ui, "recent", &rows, None, current, &rc);
    }

    fn open_page(&mut self, ui: &mut egui::Ui, _body: Rect, kind: Kind, id: &str, current: &str, st: &soloist::State) {
        let api = self.api.clone();
        let key = format!("{kind:?}:{id}");
        let store = api.store.lock().unwrap();
        let Some(page) = store.pages.get(&key) else {
            drop(store);
            self.api.open(kind, id);
            return;
        };
        if page.loading {
            ui.label(egui::RichText::new("Yükleniyor…").font(f_reg(16.0)).color(dim()));
            return;
        }
        let label = match kind {
            Kind::Playlist => "ÇALMA LİSTESİ",
            Kind::Album => "ALBÜM",
            Kind::Artist => "SANATÇI",
        };
        let sub = match kind {
            Kind::Playlist if !page.tracks.is_empty() => format!("{} · {} şarkı", page.sub, page.tracks.len()),
            _ => page.sub.clone(),
        };
        let ctx_playing = st.playing() && !page.title.is_empty() && st.context == page.title;
        let image = page.image.clone();
        if kind != Kind::Artist {
            self.hdr_salt = Some(key.clone());
        }
        let (play, shuffle, pc) = self.header(ui, Some(&image), kind == Kind::Artist, label, &page.title.clone(), &sub, ctx_playing);
        let owned = kind == Kind::Playlist && store.playlists.iter().any(|c| c.id == id && c.owned);
        let ex = pc + Vec2::new(116.0, 0.0);
        if owned {
            if icon_btn(ui, &format!("hdr-more-{id}"), ex, 20.0, menus::I_MORE, 18.0, dim()) {
                self.acts.push(Act::Pop(menus::Pop::Playlist(ex + Vec2::new(-20.0, 16.0), id.to_string(), page.title.clone())));
            }
        } else if !page.uri.is_empty() {
            match store.saved.get(&page.uri) {
                None => self.acts.push(Act::CheckSaved(page.uri.clone())),
                Some(&on) => {
                    let accent = rgb(self.accent);
                    if icon_btn(ui, &format!("hdr-save-{id}"), ex, 20.0, if on { I_HEART } else { menus::I_HEART_OUT }, 18.0, if on { accent } else { dim() }) {
                        self.acts.push(Act::Saved(page.uri.clone(), !on));
                    }
                    let hint = match (kind, on) {
                        (Kind::Artist, true) => "Takip ediliyor",
                        (Kind::Artist, false) => "Takip et",
                        (_, true) => "Kütüphanende",
                        (_, false) => "Kütüphaneye ekle",
                    };
                    ui.painter().text(ex + Vec2::new(28.0, 0.0), Align2::LEFT_CENTER, hint, f_semi(13.0), dim());
                }
            }
        }
        if kind == Kind::Artist {
            let mr = Rect::from_min_size(Pos2::new(ex.x + 160.0, ex.y - 22.0), Vec2::new(132.0, 44.0));
            if pill_btn(ui, &format!("mix-{id}"), mr, I_SHUFFLE, "Karışım", None) {
                self.acts.push(Act::Pop(menus::Pop::Mix(mr.left_bottom(), crate::genre_mix::Seed::artist(id, &page.title))));
            }
        }
        let from_pl = owned.then_some(id);
        if play {
            if ctx_playing {
                self.engine.cmd("pause");
            } else {
                self.router.set_shuffle(false);
                self.acts.push(Act::PlayCtx(page.uri.clone(), None));
            }
        }
        if shuffle {
            self.router.set_shuffle(true);
            self.acts.push(Act::PlayCtx(page.uri.clone(), None));
        }
        if !page.note.is_empty() && !(kind == Kind::Playlist && page.tracks.is_empty()) {
            let g = wrapped(ui, &page.note, f_reg(14.0), Color32::from_rgb(255, 190, 150), ui.available_width(), 3);
            let (r, _) = ui.allocate_exact_size(g.size() + Vec2::new(0.0, 12.0), Sense::hover());
            ui.painter().galley(r.min, g, WHITE);
        }
        match kind {
            Kind::Artist => {
                let cards = page.cards.clone();
                let popular = page.tracks.clone();
                let liked_set = store.liked_set.clone();
                let pls = store.playlists.clone();
                drop(store);
                egui::ScrollArea::vertical().id_salt(("artist", id)).auto_shrink([false, false]).show(ui, |ui| {
                    if !popular.is_empty() {
                        section(ui, "Popüler");
                        let rc = RowCtx { liked: &liked_set, playlists: &pls, from_pl: None, reorder: false };
                        ui.spacing_mut().item_spacing.y = 0.0;
                        let mut play = None;
                        for (i, t) in popular.iter().enumerate() {
                            if let RowEv::Play = self.track_row(ui, i, t, current, &rc) {
                                play = Some(i);
                            }
                        }
                        if let Some(i) = play {
                            self.play_row(&popular, i, None);
                        }
                        ui.spacing_mut().item_spacing.y = 8.0;
                    }
                    section(ui, "Diskografi");
                    self.card_grid(ui, &format!("disc-{id}"), &cards, usize::MAX, "");
                    ui.add_space(30.0);
                });
            }
            _ => {
                let uri = page.uri.clone();
                if page.tracks.is_empty() && kind == Kind::Playlist {
                    // hidden by the Web API: show what Soloist has reported while it played
                    let seen = self.seen.get(&uri).cloned().unwrap_or_default();
                    let msg = if seen.is_empty() {
                        "Bu listeyi çaldığında şarkıları burada görünmeye başlar. Tamamı için: liste sahibi seni ortak çalışan yapabilir ya da Spotify'da şarkıları kendi listene kopyalayabilirsin.".to_string()
                    } else {
                        format!("Çalınırken görülen {} şarkı (liste dinlendikçe tamamlanır)", seen.len())
                    };
                    let g = wrapped(ui, &msg, f_reg(13.0), dim(), ui.available_width(), 3);
                    let (r, _) = ui.allocate_exact_size(g.size() + Vec2::new(0.0, 10.0), Sense::hover());
                    ui.painter().galley(r.min, g, WHITE);
                    let rc = RowCtx { liked: &store.liked_set, playlists: &store.playlists, from_pl: None, reorder: false };
                    self.track_table(ui, &key, &seen, Some(&uri), current, &rc);
                } else {
                    let rc = RowCtx { liked: &store.liked_set, playlists: &store.playlists, from_pl, reorder: false };
                    self.track_table(ui, &key, &page.tracks, Some(&uri), current, &rc);
                }
            }
        }
    }

    fn search_page(&mut self, ui: &mut egui::Ui, current: &str) {
        let w = ui.available_width().min(560.0);
        let (r, _) = ui.allocate_exact_size(Vec2::new(w, 46.0), Sense::hover());
        ui.painter().rect_filled(r, 23.0, Color32::from_white_alpha(30));
        ui.painter().text(Pos2::new(r.left() + 22.0, r.center().y), Align2::CENTER_CENTER, I_SEARCH, f_icon(15.0), dim());
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(Rect::from_min_max(Pos2::new(r.left() + 42.0, r.top() + 11.0), Pos2::new(r.right() - 16.0, r.bottom() - 8.0))));
        let resp = child.add(egui::TextEdit::singleline(&mut self.search_text).hint_text("Ne dinlemek istiyorsun?").font(f_reg(16.0)).frame(egui::Frame::NONE).desired_width(f32::INFINITY));
        if !resp.has_focus() && self.search_text.is_empty() {
            resp.request_focus();
        }
        // a pasted YouTube link goes straight to YouTube (no Spotify search)
        let yt_link = crate::youtube::video_id_from_url(&self.search_text).is_some();
        // a pasted Spotify playlist link: pin/play card instead of a search
        let sp_link = crate::spotify_pins::playlist_id(&self.search_text);
        if resp.changed() && sp_link.is_none() {
            if !yt_link {
                self.search_due = Some(Instant::now() + Duration::from_millis(350));
            }
            self.yt_search_typed(yt_link);
        }
        if resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) && sp_link.is_none() {
            remember_search(&self.search_text);
            if !yt_link {
                self.search_due = Some(Instant::now());
            }
            self.yt_search_typed(true);
        }
        ui.add_space(14.0);

        let api = self.api.clone();
        let store = api.store.lock().unwrap();
        if let Some(e) = store.errors.get("search") {
            ui.label(egui::RichText::new(e).font(f_reg(14.0)).color(Color32::from_rgb(255, 150, 150)));
        }
        if store.search_loading {
            ui.label(egui::RichText::new("Aranıyor…").font(f_reg(14.0)).color(dim()));
        }
        // a pasted profile link: Spotify does not let apps read other users' profiles
        let qt = self.search_text.trim().to_string();
        if let Some(uid) = qt.split("open.spotify.com/user/").nth(1).map(|r| r.split(['?', '/']).next().unwrap_or("").to_string()).filter(|u| !u.is_empty()) {
            ui.add_space(4.0);
            let (r, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width().min(560.0), 64.0), Sense::click());
            ui.painter().rect_filled(r, 14.0, Color32::from_white_alpha(if resp.hovered() { 26 } else { 16 }));
            ui.painter().text(Pos2::new(r.left() + 30.0, r.center().y), Align2::CENTER_CENTER, crate::menus::I_PEOPLE, f_icon(18.0), WHITE);
            ui.painter().text(Pos2::new(r.left() + 56.0, r.top() + 22.0), Align2::LEFT_CENTER, format!("Kullanıcı profili: {uid}"), f_semi(15.0), WHITE);
            ui.painter().text(Pos2::new(r.left() + 56.0, r.top() + 43.0), Align2::LEFT_CENTER, "Spotify başka kullanıcıların profillerini uygulamalara açmıyor · Spotify'da aç ↗", f_reg(12.5), dim());
            if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                crate::webapi::open_browser(&format!("https://open.spotify.com/user/{uid}"));
            }
            ui.add_space(10.0);
        }
        if let Some(id) = sp_link {
            drop(store);
            crate::spotify_pins::search_card(self, ui, &id);
            return;
        }
        if yt_link {
            drop(store);
            if !self.yt_ready() {
                ui.label(egui::RichText::new("YouTube bağlantısını açmak için Ayarlar → Kaynaklar'dan YouTube'u aç ve anahtarı kaydet.").font(f_reg(15.0)).color(dim()));
            }
            if self.yt_search_section(ui, current, "YouTube") {
                remember_search(&qt);
            }
            return;
        }
        if qt.is_empty() {
            let recent = merged_recent(&store.recent, &store.recent_at);
            let liked_s: std::collections::HashSet<String> = recent.iter().filter(|t| store.liked_set.contains(&t.uri)).map(|t| t.uri.clone()).collect();
            let pls = store.playlists.clone();
            drop(store);
            self.search_home(ui, &recent, &liked_s, &pls, current);
            return;
        }
        let Some((q, res)) = store.search.clone() else {
            drop(store);
            if !self.yt_ready() {
                ui.label(egui::RichText::new("Şarkı, sanatçı, albüm veya çalma listesi ara.").font(f_reg(15.0)).color(dim()));
            } else if self.yt_search_section(ui, current, "Şarkılar") {
                remember_search(&qt);
            }
            return;
        };
        let liked_s: std::collections::HashSet<String> = res.tracks.iter().filter(|t| store.liked_set.contains(&t.uri)).map(|t| t.uri.clone()).collect();
        let pls = store.playlists.clone();
        drop(store);
        let rc = RowCtx { liked: &liked_s, playlists: &pls, from_pl: None, reorder: false };
        // YouTube joins the songs: same song = a "YouTube" chip on the Spotify
        // row, other videos follow as their own rows
        let yts = self.yt_songs(&q, &res.tracks);
        let yt_extra = yts.as_ref().map_or(0, |s| s.extra.len());
        egui::ScrollArea::vertical().id_salt(("search", q.clone())).auto_shrink([false, false]).show(ui, |ui| {
            let yt_busy = yts.as_ref().is_some_and(|s| s.loading || !s.err.is_empty());
            if !res.tracks.is_empty() || yt_extra > 0 || yt_busy {
                section(ui, "Şarkılar");
                ui.spacing_mut().item_spacing.y = 0.0;
                let reserve = if yts.as_ref().is_some_and(|s| s.any_alt()) { crate::yt_ui::YT_CHIP_W } else { 0.0 };
                let mut play = None;
                let mut yt_played = false;
                for (i, t) in res.tracks.iter().enumerate() {
                    let row = Rect::from_min_size(ui.cursor().min, Vec2::new(ui.available_width(), ROW_H));
                    if let RowEv::Play = self.track_row_ex(ui, i, t, current, &rc, reserve) {
                        play = Some(i);
                    }
                    if let Some(v) = yts.as_ref().and_then(|s| s.alt.get(i)).and_then(Option::as_ref) {
                        if ui.is_rect_visible(row) {
                            yt_played |= self.yt_alt_chip(ui, row, i, v, current);
                        }
                    }
                }
                if let Some(s) = &yts {
                    for (k, v) in s.extra.iter().enumerate() {
                        yt_played |= self.yt_song_row(ui, res.tracks.len() + k, v, current);
                    }
                    ui.spacing_mut().item_spacing.y = 8.0;
                    self.yt_songs_status(ui, s);
                }
                if let Some(i) = play {
                    remember_search(&q);
                    self.play_row(&res.tracks, i, None);
                } else if yt_played {
                    remember_search(&q);
                }
            }
            if !res.artists.is_empty() {
                section(ui, "Sanatçılar");
                self.card_grid(ui, "s-art", &res.artists, 10, "");
            }
            if !res.albums.is_empty() {
                section(ui, "Albümler");
                self.card_grid(ui, "s-alb", &res.albums, 10, "");
            }
            if !res.playlists.is_empty() {
                section(ui, "Çalma listeleri");
                self.card_grid(ui, "s-pl", &res.playlists, 10, "");
            }
            if res.tracks.is_empty() && yt_extra == 0 && res.artists.is_empty() && res.albums.is_empty() && res.playlists.is_empty() {
                ui.label(egui::RichText::new(format!("“{q}” için sonuç yok")).font(f_reg(15.0)).color(dim()));
            }
            ui.add_space(30.0);
        });
    }
    /// Empty search box: recent searches as chips, then recently played songs.
    fn search_home(&mut self, ui: &mut egui::Ui, recent: &[TrackRow], liked: &std::collections::HashSet<String>, pls: &[Card], current: &str) {
        self.api.refresh_recent();
        egui::ScrollArea::vertical().id_salt("search-home").auto_shrink([false, false]).show(ui, |ui| {
            let qs = recent_searches();
            if !qs.is_empty() {
                section(ui, "Son aramalar");
                let mut pick = None;
                let mut drop_q = None;
                let maxw = ui.available_width();
                let (mut x, mut y) = (0.0f32, 0.0f32);
                let origin = ui.cursor().min;
                let mut bottom = 0.0f32;
                for (i, q) in qs.iter().enumerate() {
                    let g = wrapped(ui, q, f_reg(14.0), WHITE, 260.0, 1);
                    let w = g.size().x + 24.0 + 26.0;
                    if x > 0.0 && x + w > maxw {
                        x = 0.0;
                        y += 44.0;
                    }
                    let r = Rect::from_min_size(origin + Vec2::new(x, y), Vec2::new(w, 36.0));
                    let xr = Rect::from_center_size(Pos2::new(r.right() - 18.0, r.center().y), Vec2::splat(22.0));
                    let resp = ui.interact(r, ui.make_persistent_id(("rq", i)), Sense::click());
                    let xresp = ui.interact(xr, ui.make_persistent_id(("rq-x", i)), Sense::click());
                    let hov = resp.hovered() || xresp.hovered();
                    ui.painter().rect_filled(r, 18.0, Color32::from_white_alpha(if hov { 34 } else { 22 }));
                    ui.painter().galley(Pos2::new(r.left() + 14.0, r.center().y - g.size().y / 2.0), g, WHITE);
                    ui.painter().text(xr.center(), Align2::CENTER_CENTER, crate::extras::I_CLOSE, f_icon(8.0), if xresp.hovered() { WHITE } else { faint() });
                    if xresp.clicked() {
                        drop_q = Some(q.clone());
                    } else if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                        pick = Some(q.clone());
                    }
                    x += w + 8.0;
                    bottom = r.bottom();
                }
                ui.allocate_space(Vec2::new(maxw, (bottom - origin.y).max(0.0)));
                if let Some(q) = drop_q {
                    forget_search(&q);
                }
                if let Some(q) = pick {
                    remember_search(&q);
                    self.search_text = q;
                    self.search_due = Some(Instant::now());
                    // repeated searches come from the YouTube cache (no quota)
                    self.yt_search_typed(true);
                }
            }
            if !recent.is_empty() {
                section(ui, "Son dinlenenler");
                let rc = RowCtx { liked, playlists: pls, from_pl: None, reorder: false };
                ui.spacing_mut().item_spacing.y = 0.0;
                let rows: Vec<TrackRow> = recent.iter().take(20).cloned().collect();
                let mut play = None;
                for (i, t) in rows.iter().enumerate() {
                    if let RowEv::Play = self.track_row(ui, i, t, current, &rc) {
                        play = Some(i);
                    }
                }
                if let Some(i) = play {
                    // history is not a playlist: play just that song, then similar new ones
                    let r = &rows[i];
                    if crate::webapi::is_unplayable(&r.uri) {
                        self.acts.push(Act::YtFallback(r.clone()));
                    } else {
                        self.router.set_shuffle(false);
                        self.router.play(vec![row_track(r)], 0);
                        if !is_yt_row(r) {
                            // (a video asks for its continuation itself once it plays)
                            self.genre.continue_after(crate::genre_mix::Seed::from_row(r), self.lastfm.api_key(), self.router.clone());
                        }
                    }
                }
            } else if qs.is_empty() {
                ui.label(egui::RichText::new("Şarkı, sanatçı, albüm veya çalma listesi ara.").font(f_reg(15.0)).color(dim()));
            }
            ui.add_space(30.0);
        });
    }
}
