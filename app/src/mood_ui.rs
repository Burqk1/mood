//! UI for Mood's own lists and YouTube likes (storage: local_lists.rs).
//!
//! Lists are addressed as `"mood:<id>"` wherever the existing playlist code
//! passes a playlist id (row "remove", drag reorder, header menu, dialogs),
//! so those paths only need a prefix check. Mood-specific work queued while
//! drawing goes through [`App::mood_intercept`] before the normal acts run.

use crate::local_lists::{self as ll};
use crate::source::Track;
use crate::views::RowCtx;
use crate::webapi::TrackRow;
use crate::*;
use eframe::egui::{self, Align2, Color32, Pos2, Rect, Sense, Vec2};
use std::sync::Mutex;

pub const MOOD_PREFIX: &str = "mood:";
const YT_LINK: &str = "https://www.youtube.com/watch?v=";

pub fn list_key(id: &str) -> String {
    format!("{MOOD_PREFIX}{id}")
}

pub fn mood_id(key: &str) -> Option<&str> {
    key.strip_prefix(MOOD_PREFIX)
}

/// Work queued while the store is locked.
pub enum MoodAct {
    /// add tracks to a Mood list (list id)
    Add(String, Vec<Track>),
    /// play a mixed Spotify/YouTube list through Mood's queue
    Play(Vec<Track>, usize),
    /// put one track (any source) in the queue
    Enqueue(Track),
}

/// Mood list the current playback was started from (for the header's pause state).
static PLAYING: Mutex<String> = Mutex::new(String::new());

pub fn set_playing(id: &str) {
    let mut g = PLAYING.lock().unwrap_or_else(|e| e.into_inner());
    g.clear();
    g.push_str(id);
}

fn playing_is(id: &str) -> bool {
    *PLAYING.lock().unwrap_or_else(|e| e.into_inner()) == id
}

/// "Added" time of a row (unix seconds): the Mood list's own time on a Mood
/// list page, else Spotify's, else when it was liked in Mood.
pub fn row_added(view: &View, uri: &str) -> Option<i64> {
    match view {
        View::Mood(id) => ll::with(|l| l.added_at(id, uri)).map(|ms| ms / 1000),
        _ => crate::webapi::added_at(uri).or_else(|| ll::liked_at(uri).map(|ms| ms / 1000)),
    }
}

fn shuffle<T>(v: &mut [T]) {
    let mut b = [0u8; 8];
    let _ = getrandom::fill(&mut b);
    let mut x = u64::from_le_bytes(b) | 1;
    for i in (1..v.len()).rev() {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        v.swap(i, (x % (i as u64 + 1)) as usize);
    }
}

fn dur_text(ms: u64) -> String {
    let mins = ms / 60_000;
    if mins >= 60 {
        format!("{} sa. {} dk.", mins / 60, mins % 60)
    } else {
        format!("{mins} dk.")
    }
}

/// "Add to list" entries for Mood lists (inside a row's submenu).
pub fn list_menu(ui: &mut egui::Ui, tracks: &[Track], acts: &mut Vec<Act>) {
    let g = kicker(ui, "MOOD LİSTELERİ", 10.0, faint());
    let (r, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 22.0), Sense::hover());
    ui.painter().galley(Pos2::new(r.left() + 6.0, r.center().y - g.size().y / 2.0), g, WHITE);
    if mi(ui, menus::I_ADD, "Yeni Mood listesi…") {
        acts.push(Act::Dialog(menus::Dialog::CreateMood(String::new(), false, tracks.to_vec())));
        ui.close();
    }
    for s in ll::summaries().iter() {
        if mi(ui, I_MUSIC, &s.name) {
            acts.push(Act::Mood(MoodAct::Add(s.id.clone(), tracks.to_vec())));
            ui.close();
        }
    }
}

/// "Spotify / Mood" choice under the name field of the new-list dialog.
/// Returns the dialog switched to the other kind when clicked.
pub fn create_toggle(ui: &mut egui::Ui, d: &menus::Dialog, top_left: Pos2) -> Option<menus::Dialog> {
    use menus::Dialog;
    let (mood, text) = match d {
        Dialog::Create(t, _) => (false, t),
        // a list started from a song keeps that song: no switching
        Dialog::CreateMood(t, _, tracks) if tracks.is_empty() => (true, t),
        _ => return None,
    };
    let g = wrapped(ui, "Nerede?", f_reg(13.0), dim(), 80.0, 1);
    ui.painter().galley(Pos2::new(top_left.x, top_left.y + 16.0 - g.size().y / 2.0), g, WHITE);
    let mut x = top_left.x + 72.0;
    let mut out = None;
    for (label, is_mood) in [("Spotify", false), ("Mood · Spotify + YouTube", true)] {
        let g = wrapped(ui, label, f_semi(13.0), WHITE, 260.0, 1);
        let r = Rect::from_min_size(Pos2::new(x, top_left.y), Vec2::new(g.size().x + 28.0, 32.0));
        let resp = ui.interact(r, ui.make_persistent_id(("dlg-kind", is_mood)), Sense::click());
        let sel = is_mood == mood;
        ui.painter().rect_filled(r, 16.0, if sel { WHITE } else { Color32::from_white_alpha(if resp.hovered() { 36 } else { 20 }) });
        let col = if sel { Color32::from_rgb(16, 14, 22) } else { WHITE };
        ui.painter().galley_with_override_text_color(Pos2::new(r.left() + 14.0, r.center().y - g.size().y / 2.0), g, col);
        if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() && !sel {
            out = Some(if is_mood { Dialog::CreateMood(text.clone(), false, Vec::new()) } else { Dialog::Create(text.clone(), false) });
        }
        x = r.right() + 8.0;
    }
    out
}

impl App {
    /// Handles the acts that concern Mood lists/likes or YouTube rows; the
    /// rest are returned for the normal handler.
    pub(crate) fn mood_intercept(&mut self, a: Act) -> Option<Act> {
        match a {
            Act::Mood(MoodAct::Add(id, tracks)) => {
                let name = ll::page(&id).map(|p| p.summary.name.clone()).unwrap_or_default();
                let n = ll::with(|l| l.add(&id, &tracks));
                self.api.toast(match n {
                    0 => format!("Zaten “{name}” listesinde"),
                    1 => format!("“{name}” listesine eklendi"),
                    n => format!("{n} şarkı “{name}” listesine eklendi"),
                });
            }
            Act::Mood(MoodAct::Play(tracks, start)) => {
                self.router.set_shuffle(false);
                self.router.play(tracks, start);
            }
            Act::Mood(MoodAct::Enqueue(t)) => {
                self.api.toast(format!("Sıraya eklendi: {}", t.title));
                self.router.enqueue(t);
            }
            Act::Like(row, on) if row.uri.starts_with(YT_LINK) => {
                if ll::with(|l| l.like(&ll::track_of_row(&row), on)) {
                    self.api.toast(if on { "Beğenilen Şarkılar'a eklendi (Mood)".into() } else { "Beğenilen Şarkılar'dan çıkarıldı".into() });
                }
            }
            Act::Queue(uri) if uri.starts_with(YT_LINK) => {
                // rows only carry the watch link: find the stored track
                let id = ll::id_of_uri(&uri);
                let t = ll::with(|l| l.find(&id)).or_else(|| crate::history::entries().into_iter().find(|e| e.track.id == id).map(|e| e.track));
                match t {
                    Some(t) => return self.mood_intercept(Act::Mood(MoodAct::Enqueue(t))),
                    None => self.api.toast("Bu video sıraya eklenemedi".into()),
                }
            }
            Act::AddTo(_, _, uri) if uri.starts_with(YT_LINK) => {
                self.api.toast("YouTube şarkıları yalnızca Mood listelerine eklenebilir".into());
            }
            Act::RemoveFrom(key, uri) if key.starts_with(MOOD_PREFIX) => {
                if ll::with(|l| l.remove(&key[MOOD_PREFIX.len()..], &ll::id_of_uri(&uri))) {
                    self.api.toast("Listeden çıkarıldı".into());
                }
            }
            Act::Reorder(key, from, to) if key.starts_with(MOOD_PREFIX) => {
                ll::with(|l| l.reorder(&key[MOOD_PREFIX.len()..], from, to));
            }
            Act::Reorder(key, from, to) if key == "__liked" => {
                // with YouTube likes mixed in, the custom order covers both
                let merged = ll::merge_likes(&self.api.store.lock().unwrap().liked);
                let Some(all) = merged else { return Some(Act::Reorder(key, from, to)) };
                let mut rows = crate::views::order_liked(&all, &self.liked_order);
                if from < rows.len() && to <= rows.len() {
                    let t = rows.remove(from);
                    let at = if to > from { to - 1 } else { to };
                    rows.insert(at.min(rows.len()), t);
                }
                let first = self.liked_order.is_empty();
                self.liked_order = rows.into_iter().map(|t| t.uri).collect();
                let _ = std::fs::write(crate::views::liked_order_path(), serde_json::Value::from(self.liked_order.clone()).to_string());
                if first {
                    self.api.toast("Sıra bu uygulamada kaydedildi (Spotify Beğenilenler'de sıralamaya izin vermiyor)".into());
                }
            }
            other => return Some(other),
        }
        None
    }

    /// Play rows (Spotify and YouTube mixed) through Mood's queue from `start`.
    /// Queued as an act: callers usually hold the store lock.
    pub(crate) fn play_mixed(&mut self, rows: &[TrackRow], start: usize, shuffled: bool) {
        const MAX: usize = 500;
        let (from, to) = if rows.len() <= MAX { (0, rows.len()) } else { (start.min(rows.len()), (start + MAX).min(rows.len())) };
        let mut at = None;
        let mut tracks = Vec::with_capacity(to - from);
        for (i, r) in rows[from..to].iter().enumerate() {
            if crate::webapi::is_unplayable(&r.uri) {
                continue;
            }
            if at.is_none() && from + i >= start {
                at = Some(tracks.len());
            }
            tracks.push(ll::track_of_row(r));
        }
        if tracks.is_empty() {
            return;
        }
        let mut start = at.unwrap_or(0);
        if shuffled {
            shuffle(&mut tracks);
            start = 0;
        }
        self.acts.push(Act::Mood(MoodAct::Play(tracks, start)));
    }

    pub(crate) fn mood_create(&mut self, name: &str, tracks: Vec<Track>) {
        let id = ll::with(|l| {
            let id = l.create(name, "");
            l.add(&id, &tracks);
            id
        });
        if tracks.is_empty() {
            self.api.toast(format!("“{name}” oluşturuldu"));
            self.go(View::Mood(id));
        } else {
            self.api.toast(format!("“{name}” oluşturuldu, şarkı eklendi"));
        }
    }

    pub(crate) fn mood_details(&mut self, id: &str, name: &str, desc: Option<&str>) {
        if ll::with(|l| l.set_details(id, name, desc)) {
            self.api.toast("Liste kaydedildi".into());
        }
    }

    pub(crate) fn mood_delete(&mut self, id: &str) {
        if self.view == View::Mood(id.to_string()) {
            self.view = self.back.pop().unwrap_or(View::Home);
        }
        if ll::with(|l| l.delete(id)) {
            self.api.toast("Liste silindi".into());
        }
    }

    /// Heart for the current YouTube track (player bar, Now Playing).
    pub(crate) fn yt_heart(&mut self, ui: &mut egui::Ui, id: &str, c: Pos2, size: f32, off: Color32) {
        let Some(t) = self.yt_now() else { return };
        let liked = ll::is_liked(&t.id);
        if icon_btn(ui, id, c, size, if liked { I_HEART } else { menus::I_HEART_OUT }, size, if liked { rgb(self.accent) } else { off }) {
            self.acts.push(Act::Like(ll::row_of(&t), !liked));
        }
    }

    /// "Listeye ekle" pill and right-click menu of a YouTube search result.
    /// The track is only built while a menu is open.
    pub(crate) fn yt_result_menus(&mut self, ui: &mut egui::Ui, resp: &egui::Response, salt: &str, pill: Rect, v: &crate::youtube::YtVideo) {
        let mut acts = Vec::new();
        let b = ui.interact(pill, ui.make_persistent_id(("yt-list", salt)), Sense::click());
        let r = pill.height() / 2.0;
        ui.painter().rect_filled(pill, r, Color32::from_white_alpha(if b.hovered() { 30 } else { 14 }));
        ui.painter().rect_stroke(pill, r, egui::Stroke::new(1.0, Color32::from_white_alpha(46)), egui::StrokeKind::Inside);
        let g = wrapped(ui, "Listeye ekle", f_semi(14.5), WHITE, pill.width(), 1);
        let x = pill.center().x - (24.0 + g.size().x) / 2.0;
        ui.painter().text(Pos2::new(x + 8.0, pill.center().y), Align2::CENTER_CENTER, I_LIST, f_icon(13.0), WHITE);
        ui.painter().galley(Pos2::new(x + 24.0, pill.center().y - g.size().y / 2.0), g, WHITE);
        let b = b.on_hover_cursor(egui::CursorIcon::PointingHand);
        egui::Popup::menu(&b).show(|ui| {
            menu_style(ui);
            list_menu(ui, &[v.to_track()], &mut acts);
        });
        resp.context_menu(|ui| {
            menu_style(ui);
            let t = v.to_track();
            if mi(ui, I_LIST, "Sıraya ekle") {
                acts.push(Act::Mood(MoodAct::Enqueue(t.clone())));
                ui.close();
            }
            let liked = ll::is_liked(&t.id);
            if mi(ui, if liked { I_HEART } else { menus::I_HEART_OUT }, if liked { "Beğenilenlerden çıkar" } else { "Beğenilenlere ekle" }) {
                acts.push(Act::Like(ll::row_of(&t), !liked));
                ui.close();
            }
            ui.menu_button(mi_text(menus::I_ADD, "Listeye ekle"), |ui| {
                menu_style(ui);
                list_menu(ui, std::slice::from_ref(&t), &mut acts);
            });
            if mi(ui, menus::I_LINK, "Bağlantıyı kopyala") {
                acts.push(Act::Copy(ll::uri_of(&t)));
                ui.close();
            }
        });
        self.acts.extend(acts);
    }

    /// Mood lists in the sidebar, under Liked Songs.
    pub(crate) fn sidebar_mood_lists(&mut self, ui: &mut egui::Ui, w: f32) {
        let lists = ll::summaries();
        for s in lists.iter() {
            let (r, resp) = ui.allocate_exact_size(Vec2::new(w, 54.0), Sense::click());
            if !ui.is_rect_visible(r) {
                continue;
            }
            let sel = matches!(&self.view, View::Mood(v) if *v == s.id);
            if sel || resp.hovered() {
                ui.painter().rect_filled(r, 10.0, Color32::from_white_alpha(if sel { 30 } else { 14 }));
            }
            let a = Rect::from_min_size(r.min + Vec2::new(8.0, 7.0), Vec2::splat(40.0));
            self.mood_art(ui, &s.image, a, 8.0);
            // Mood mark: the app logo on the artwork's corner
            let m = Rect::from_center_size(a.right_bottom() - Vec2::splat(4.0), Vec2::splat(16.0));
            ui.painter().circle_filled(m.center(), 9.0, Color32::from_rgb(22, 20, 26));
            self.logo(ui, m.shrink(1.5));
            let tw = w - 72.0;
            let g = wrapped(ui, &s.name, f_semi(14.0), WHITE, tw, 1);
            ui.painter().galley(Pos2::new(a.right() + 12.0, r.top() + 9.0), g, WHITE);
            let g = wrapped(ui, &s.sub, f_reg(12.0), faint(), tw, 1);
            ui.painter().galley(Pos2::new(a.right() + 12.0, r.top() + 29.0), g, WHITE);
            let mut pick: Option<u8> = None;
            resp.context_menu(|ui| {
                menu_style(ui);
                for (k, icon, label) in [(0u8, I_PLAY, "Çal"), (1, I_SHUFFLE, "Karıştır"), (2, I_EXPAND, "Aç"), (3, menus::I_EDIT, "Ayrıntıları düzenle…"), (4, menus::I_DELETE, "Sil…")] {
                    if k == 3 {
                        ui.add_space(3.0);
                        ui.separator();
                        ui.add_space(3.0);
                    }
                    if mi(ui, icon, label) {
                        pick = Some(k);
                        ui.close();
                    }
                }
            });
            let clicked = resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked();
            match pick {
                Some(k @ (0 | 1)) => {
                    if let Some(p) = ll::page(&s.id) {
                        set_playing(&s.id);
                        self.play_mixed(&p.rows, 0, k == 1);
                    }
                }
                Some(2) => self.acts.push(Act::Go(View::Mood(s.id.clone()))),
                Some(3) => self.acts.push(Act::Dialog(menus::Dialog::Details(list_key(&s.id), s.name.clone(), s.desc.clone(), false))),
                Some(_) => self.acts.push(Act::Dialog(menus::Dialog::Delete(list_key(&s.id), s.name.clone()))),
                None if clicked => self.acts.push(Act::Go(View::Mood(s.id.clone()))),
                None => {}
            }
        }
    }

    fn mood_art(&mut self, ui: &egui::Ui, url: &str, r: Rect, radius: f32) {
        if url.is_empty() {
            ui.painter().rect_filled(r, radius, Color32::from_rgb(40, 39, 45));
            ui.painter().rect_stroke(r, radius, egui::Stroke::new(1.0, Color32::from_white_alpha(26)), egui::StrokeKind::Inside);
            ui.painter().text(r.center(), Align2::CENTER_CENTER, I_MUSIC, f_icon(r.width() * 0.36), Color32::from_white_alpha(140));
        } else {
            self.img(ui, url, 96, r, radius);
        }
    }

    /// A Mood list's page: header, play/shuffle, mixed rows (drag to reorder).
    pub(crate) fn mood_page(&mut self, ui: &mut egui::Ui, id: &str, current: &str, st: &soloist::State) {
        let Some(page) = ll::page(id) else {
            ui.label(egui::RichText::new("Bu liste artık yok").font(f_reg(16.0)).color(dim()));
            return;
        };
        let s = &page.summary;
        let mut sub = format!("{} şarkı, {}", s.count, dur_text(s.duration_ms));
        if s.youtube > 0 && s.youtube < s.count {
            sub.push_str(" · Spotify ve YouTube");
        }
        if !s.desc.is_empty() {
            sub = format!("{} · {sub}", s.desc);
        }
        let ctx_playing = st.playing() && playing_is(id) && page.rows.iter().any(|r| r.uri == current);
        let salt = format!("mood-{id}");
        self.hdr_salt = Some(salt.clone());
        let (play, shuf, pc) = self.header(ui, Some(&s.image_large), false, "MOOD LİSTESİ", &s.name, &sub, ctx_playing);
        let ex = pc + Vec2::new(116.0, 0.0);
        if icon_btn(ui, &format!("hdr-more-mood-{id}"), ex, 20.0, menus::I_MORE, 18.0, dim()) {
            self.acts.push(Act::Pop(menus::Pop::Playlist(ex + Vec2::new(-20.0, 16.0), list_key(id), s.name.clone())));
        }
        if play {
            if ctx_playing {
                self.toggle_play(st);
            } else {
                set_playing(id);
                self.play_mixed(&page.rows, 0, false);
            }
        }
        if shuf {
            set_playing(id);
            self.play_mixed(&page.rows, 0, true);
        }
        if page.rows.is_empty() {
            ui.add_space(12.0);
            let g = wrapped(ui, "Liste boş. Bir şarkıya sağ tıkla, “Çalma listesine ekle” altından bu listeyi seç. YouTube sonuçlarında “Listeye ekle” düğmesi de var.", f_reg(14.0), dim(), ui.available_width().min(620.0), 3);
            let (r, _) = ui.allocate_exact_size(g.size(), Sense::hover());
            ui.painter().galley(r.min, g, WHITE);
            return;
        }
        let api = self.api.clone();
        let store = api.store.lock().unwrap();
        let key = list_key(id);
        let rc = RowCtx { liked: &store.liked_set, playlists: &store.playlists, from_pl: Some(&key), reorder: false };
        self.show_added = true;
        self.track_table(ui, &salt, &page.rows, Some(&key), current, &rc);
        self.show_added = false;
    }
}
