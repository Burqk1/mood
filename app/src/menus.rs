//! Popups (devices, more, playlist menu), modal dialogs (create / rename /
//! delete playlist), the sleep timer and the Jam page. Popups and dialogs
//! live on egui's Foreground layer so page content never paints over them.

use crate::*;
use eframe::egui::{self, Align2, Color32, Key, Pos2, Rect, Sense, Vec2};

pub const I_HEART_OUT: &str = "\u{EB51}";
pub const I_MORE: &str = "\u{E712}";
pub const I_DEVICES: &str = "\u{E772}";
pub const I_TIMER: &str = "\u{E916}";
pub const I_LINK: &str = "\u{E71B}";
pub const I_ADD: &str = "\u{E710}";
pub const I_PEOPLE: &str = "\u{E716}";
pub const I_EDIT: &str = "\u{E70F}";
pub const I_DELETE: &str = "\u{E74D}";
pub const I_REFRESH: &str = "\u{E72C}";
pub const I_CHECK: &str = "\u{E73E}";
pub const I_SETTINGS: &str = "\u{E713}";

#[derive(Clone, PartialEq)]
pub enum Pop {
    /// anchor = bottom centre of the button that opened it (menu opens upward)
    Devices(Pos2),
    More(Pos2),
    /// opens downward from the anchor
    Playlist(Pos2, String, String),
    Account(Pos2),
    /// mix choices for a song / artist; opens downward from the anchor
    Mix(Pos2, crate::genre_mix::Seed),
}

#[derive(Clone)]
pub enum Dialog {
    Create(String, bool),
    /// new Mood list (name, focused, songs to put in it)
    CreateMood(String, bool, Vec<crate::source::Track>),
    Rename(String, String, bool),
    /// (id, name, description, focused)
    Details(String, String, String, bool),
    Delete(String, String),
    Discord(String, bool),
    /// (chosen, colour before the dialog opened)
    Color([f32; 3], [f32; 3], String),
}

#[derive(Clone)]
pub enum Sleep {
    At(Instant),
    EndOfTrack,
}

pub struct FadeSt {
    base: u8,
    uri: String,
    fade_in: Option<Instant>,
    last: u8,
}

#[derive(Clone)]
pub(crate) enum PA {
    TransferHere,
    Transfer(String),
    Refresh,
    Sleep(u32),
    SleepOff,
    CopyCurrent,
    Go(View),
    Mini,
    Rename(String, String),
    Delete(String, String),
    Copy(String),
    Discord,
    Fade,
    Mix(String, String),
    Genre(crate::genre_mix::Req),
    TrayClose,
    Autostart,
    Out(Option<String>),
    BitPerfect,
    Visualizer,
    Level,
    Analyze,
    Endless,
    Url(String),
    Logout,
    AccentAuto,
    AccentPin,
    AccentPick,
    Profile([f32; 3]),
}

struct Item {
    icon: &'static str,
    label: String,
    act: Option<PA>,
    on: bool,
    dot: Option<[f32; 3]>,
}

fn item(icon: &'static str, label: impl Into<String>, act: PA) -> Item {
    Item { icon, label: label.into(), act: Some(act), on: false, dot: None }
}

fn head(label: impl Into<String>) -> Item {
    Item { icon: "", label: label.into(), act: None, on: false, dot: None }
}

/// spotify:track:abc → https://open.spotify.com/track/abc
pub fn web_link(uri: &str) -> String {
    let parts: Vec<&str> = uri.split(':').collect();
    match parts.as_slice() {
        ["spotify", kind, id] => format!("https://open.spotify.com/{kind}/{id}"),
        ["spotify", "user", _, "collection"] => "https://open.spotify.com/collection/tracks".into(),
        _ => uri.to_string(),
    }
}

/// Open a spotify: URI in the desktop app (if installed).
pub fn open_uri(uri: &str) {
    use std::os::windows::process::CommandExt;
    let _ = std::process::Command::new("cmd").args(["/c", "start", "", uri]).creation_flags(0x0800_0000).spawn();
}

fn glass_panel(ui: &egui::Ui, panel: Rect, _accent: [f32; 3]) {
    crate::glass_under(ui, panel, 18.0);
}

#[allow(dead_code)]
fn flat_panel(ui: &egui::Ui, panel: Rect, accent: [f32; 3]) {
    let a = accent;
    let tint = crate::panel_tint(a, 250);
    for k in 1..=5 {
        let k = k as f32;
        ui.painter().rect_filled(panel.expand(k * 3.0).translate(Vec2::new(0.0, 6.0)), 18.0 + k * 3.0, Color32::from_black_alpha((24.0 - k * 4.0).max(2.0) as u8));
    }
    ui.painter().rect_filled(panel, 18.0, tint);
    ui.painter().rect_stroke(panel, 18.0, egui::Stroke::new(1.0, Color32::from_white_alpha(36)), egui::StrokeKind::Inside);
}

impl App {
    pub(crate) fn open_pop(&mut self, p: Pop) {
        if matches!(p, Pop::Devices(_)) {
            self.api.load_devices();
            self.out_devices = crate::audio::devices();
        }
        if let Pop::Mix(_, seed) = &p {
            self.genre.prepare(seed, self.lastfm.api_key());
        }
        self.pop = if self.pop.as_ref() == Some(&p) { None } else { Some(p) };
    }

    fn pop_items(&self, p: &Pop, st: &soloist::State) -> Vec<Item> {
        let mut v = Vec::new();
        match p {
            Pop::Devices(_) => {
                v.push(head("ÇALMA CİHAZI"));
                if st.connected && !st.logged_in {
                    v.push(item(I_REFRESH, format!("Bu bilgisayar · bağlı değil · yeniden bağlan"), PA::TransferHere));
                } else {
                    v.push(Item { on: st.is_active, ..item(I_DEVICES, format!("Bu bilgisayar · {}", soloist::device_name()), PA::TransferHere) });
                }
                let devs = self.api.store.lock().unwrap().devices.clone();
                for (id, name, kind, active) in devs {
                    if name == soloist::device_name() {
                        continue;
                    }
                    let kind = match kind.as_str() {
                        "Smartphone" => "Telefon",
                        "Computer" => "Bilgisayar",
                        "Speaker" => "Hoparlör",
                        "TV" => "TV",
                        "CastAudio" | "CastVideo" => "Cast",
                        k => k,
                    }
                    .to_string();
                    v.push(Item { on: active, ..item(I_DEVICES, format!("{name} · {kind}"), PA::Transfer(id)) });
                }
                v.push(item(I_REFRESH, "Listeyi yenile", PA::Refresh));
                v.push(head("SES ÇIKIŞI (BU BİLGİSAYAR)"));
                let cur = self.settings.audio_device.clone();
                v.push(Item { on: cur.is_none(), ..item(I_VOLUME, "Windows varsayılanı", PA::Out(None)) });
                for d in &self.out_devices {
                    v.push(Item { on: cur.as_deref() == Some(d.id.as_str()), ..item(I_VOLUME, d.name.clone(), PA::Out(Some(d.id.clone()))) });
                }
            }
            Pop::More(_) => {
                v.push(head("UYKU ZAMANLAYICISI"));
                match &self.sleep {
                    Some(Sleep::At(t)) => {
                        let left = t.saturating_duration_since(Instant::now()).as_secs();
                        v.push(Item { on: true, ..item(I_TIMER, format!("{} dk {} sn sonra duracak · kapat", left / 60, left % 60), PA::SleepOff) });
                    }
                    Some(Sleep::EndOfTrack) => v.push(Item { on: true, ..item(I_TIMER, "Şarkı bitince duracak · kapat", PA::SleepOff) }),
                    None => {}
                }
                for m in [15u32, 30, 45, 60] {
                    v.push(item(I_TIMER, format!("{m} dakika"), PA::Sleep(m)));
                }
                v.push(item(I_TIMER, "Şarkı bitince", PA::Sleep(0)));
                if let Some((an, aid)) = st.current_row.as_ref().and_then(|r| r.artists.first().cloned()).filter(|a| !a.1.is_empty()) {
                    v.push(head("ÇALMA"));
                    v.push(item(crate::I_SHUFFLE, format!("{an} karışımı"), PA::Mix(aid, an)));
                }
                v.push(head("DİĞER"));
                if st.track.is_some() {
                    v.push(item(I_LINK, "Şarkı bağlantısını kopyala", PA::CopyCurrent));
                }
                v.push(item(I_PEOPLE, "Jam · birlikte dinle", PA::Go(View::Jam)));
                v.push(item(I_MINI, "Mini oynatıcı", PA::Mini));
                v.push(item(I_SETTINGS, "Ayarlar", PA::Go(View::Settings)));
            }
            Pop::Account(_) => {
                v.push(item(I_LINK, "Hesap  ↗", PA::Url("https://www.spotify.com/account/overview/".into())));
                v.push(item(I_PEOPLE, "Profil", PA::Go(View::Profile)));
                v.push(item(I_TIMER, "Son çalınanlar", PA::Go(View::Recent)));
                v.push(item(I_LINK, "Destek  ↗", PA::Url("https://support.spotify.com/tr/".into())));
                v.push(item(I_SETTINGS, "Ayarlar", PA::Go(View::Settings)));
                v.push(item(I_DELETE, "Oturumu kapat", PA::Logout));
            }
            Pop::Mix(_, seed) => {
                use crate::genre_mix::Req;
                v.push(head("KARIŞIM"));
                let similar = if seed.name.is_empty() { "Bu sanatçıya benzer" } else { "Bu şarkıya benzer" };
                v.push(item(crate::I_SHUFFLE, similar, PA::Genre(Req::Similar(seed.clone()))));
                if self.lastfm.api_key().is_some() {
                    match self.genre.chips(seed) {
                        None => v.push(head("TÜRLER YÜKLENİYOR…")),
                        Some(chips) if !chips.is_empty() => {
                            v.push(head("TÜRE GÖRE"));
                            for (tag, label) in chips {
                                v.push(item(crate::I_SHUFFLE, format!("{label} karışımı"), PA::Genre(Req::Tag(seed.clone(), tag))));
                            }
                        }
                        Some(_) => {}
                    }
                }
                if !seed.artist_id.is_empty() {
                    v.push(head("SANATÇI"));
                    v.push(item(crate::I_SHUFFLE, "Sanatçı karışımı", PA::Genre(Req::Artist(seed.clone()))));
                }
            }
            Pop::Playlist(_, id, name) if id.starts_with(crate::mood_ui::MOOD_PREFIX) => {
                v.push(item(I_EDIT, "Yeniden adlandır", PA::Rename(id.clone(), name.clone())));
                v.push(item(I_DELETE, "Listeyi sil", PA::Delete(id.clone(), name.clone())));
            }
            Pop::Playlist(_, id, name) => {
                v.push(item(I_EDIT, "Yeniden adlandır", PA::Rename(id.clone(), name.clone())));
                v.push(item(I_LINK, "Bağlantıyı kopyala", PA::Copy(format!("https://open.spotify.com/playlist/{id}"))));
                v.push(item(I_DELETE, "Kütüphaneden sil", PA::Delete(id.clone(), name.clone())));
            }
        }
        v
    }

    pub(crate) fn draw_pop(&mut self, ui: &mut egui::Ui, st: &soloist::State) {
        let Some(p) = self.pop.clone() else {
            self.pop_rect = Rect::NOTHING;
            return;
        };
        let items = self.pop_items(&p, st);
        let screen = ui.max_rect();
        let ctx = ui.ctx().clone();
        let w = 300.0;
        let (row_h, head_h) = (36.0, 28.0);
        let h: f32 = items.iter().map(|i| if i.act.is_some() { row_h } else { head_h }).sum::<f32>() + 16.0;
        // keep the panel inside the window; scroll when it does not fit
        let (top, ph) = match &p {
            Pop::Devices(a) | Pop::More(a) => {
                let room = (a.y - 14.0 - (screen.top() + 8.0)).max(160.0);
                let ph = h.min(room);
                (a.y - 14.0 - ph, ph)
            }
            Pop::Playlist(a, ..) | Pop::Account(a) | Pop::Mix(a, _) => {
                let room = (screen.bottom() - 8.0 - (a.y + 8.0)).max(160.0);
                (a.y + 8.0, h.min(room))
            }
        };
        let x = match &p {
            Pop::Devices(a) | Pop::More(a) => a.x - w / 2.0,
            Pop::Playlist(a, ..) | Pop::Account(a) | Pop::Mix(a, _) => a.x,
        }
        .clamp(screen.left() + 8.0, (screen.right() - w - 8.0).max(screen.left() + 8.0));
        let panel = Rect::from_min_size(Pos2::new(x, top.max(screen.top() + 8.0)), Vec2::new(w, ph));
        self.pop_rect = panel;
        let accent = self.accent;
        let mut chosen: Option<PA> = None;
        let mut close = false;
        egui::Area::new(egui::Id::new("pop-layer")).order(egui::Order::Foreground).fixed_pos(screen.min).interactable(true).show(&ctx, |ui| {
            ui.set_min_size(screen.size());
            let bg = ui.interact(screen, egui::Id::new("pop-bg"), Sense::click());
            if bg.clicked() || bg.secondary_clicked() {
                close = true;
            }
            glass_panel(ui, panel, accent);
            let inner = panel.shrink2(Vec2::new(6.0, 8.0));
            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(inner));
            child.set_clip_rect(inner);
            egui::ScrollArea::vertical().id_salt("pop-scroll").max_height(inner.height()).auto_shrink([false, true]).show(&mut child, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                let iw = ui.available_width();
                for (i, it) in items.iter().enumerate() {
                    if it.act.is_none() {
                        let (r, _) = ui.allocate_exact_size(Vec2::new(iw, head_h), Sense::hover());
                        let g = kicker(ui, &it.label, 10.0, faint());
                        ui.painter().galley(Pos2::new(r.left() + 12.0, r.center().y + 3.0 - g.size().y / 2.0), g, WHITE);
                        continue;
                    }
                    let (r, resp) = ui.allocate_exact_size(Vec2::new(iw, row_h), Sense::click());
                    let _ = i;
                    if resp.hovered() {
                        ui.painter().rect_filled(r, 10.0, Color32::from_white_alpha(22));
                    }
                    let col = if it.on { rgb(accent) } else { WHITE };
                    match it.dot {
                        Some(c) => {
                            ui.painter().circle_filled(Pos2::new(r.left() + 20.0, r.center().y), 7.0, rgb(c));
                            ui.painter().circle_stroke(Pos2::new(r.left() + 20.0, r.center().y), 7.5, egui::Stroke::new(1.0, Color32::from_white_alpha(60)));
                        }
                        None => {
                            ui.painter().text(Pos2::new(r.left() + 20.0, r.center().y), Align2::CENTER_CENTER, it.icon, f_icon(14.0), col);
                        }
                    }
                    let g = wrapped(ui, &it.label, f_semi(13.5), col, iw - 74.0, 1);
                    ui.painter().galley(Pos2::new(r.left() + 42.0, r.center().y - g.size().y / 2.0), g, WHITE);
                    if it.on {
                        ui.painter().text(Pos2::new(r.right() - 16.0, r.center().y), Align2::CENTER_CENTER, I_CHECK, f_icon(12.0), col);
                    }
                    if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                        chosen = it.act.clone();
                    }
                }
            });
        });
        if ctx.input(|i| i.key_pressed(Key::Escape)) {
            close = true;
        }
        if let Some(a) = chosen {
            let keep_open = matches!(a, PA::Refresh);
            self.run_pa(a, st);
            if !keep_open {
                self.pop = None;
            }
        } else if close {
            self.pop = None;
        }
    }

    pub(crate) fn run_pa(&mut self, a: PA, st: &soloist::State) {
        match a {
            PA::TransferHere => {
                if st.logged_in {
                    self.api.transfer_here();
                } else {
                    // Soloist lost its Spotify session: restart it, then move playback here
                    soloist::restart();
                    self.here_pending = Some(Instant::now());
                    self.api.toast("Yeniden bağlanıyor…".into());
                }
            }
            PA::Transfer(id) => self.api.transfer_to(id),
            PA::Refresh => self.api.load_devices(),
            PA::Sleep(0) => {
                self.sleep = Some(Sleep::EndOfTrack);
                self.api.toast("Uyku zamanlayıcısı: şarkı bitince duracak".into());
            }
            PA::Sleep(m) => {
                self.sleep = Some(Sleep::At(Instant::now() + Duration::from_secs(m as u64 * 60)));
                self.api.toast(format!("Uyku zamanlayıcısı: {m} dakika"));
            }
            PA::SleepOff => {
                self.sleep = None;
                self.api.toast("Uyku zamanlayıcısı kapatıldı".into());
            }
            PA::CopyCurrent => {
                if let Some(t) = &st.track {
                    self.ctx.copy_text(web_link(&t.uri));
                    self.api.toast("Bağlantı kopyalandı".into());
                }
            }
            PA::Copy(s) => {
                self.ctx.copy_text(s);
                self.api.toast("Bağlantı kopyalandı".into());
            }
            PA::Go(v) => self.go(v),
            PA::Mini => self.set_mini(true),
            PA::Discord => self.dialog = Some(Dialog::Discord(String::new(), false)),
            PA::Fade => {
                self.settings.fade = !self.settings.fade;
                self.settings.save();
                self.api.toast(if self.settings.fade { "Akıllı geçiş açık".into() } else { "Akıllı geçiş kapalı".into() });
            }
            PA::Mix(id, name) => self.api.artist_mix(id, name),
            PA::Genre(r) => self.genre.play(r, self.lastfm.api_key(), self.mixes.clone()),
            PA::Out(id) => {
                self.settings.audio_device = id.clone();
                self.settings.save();
                self.analyzer.set_device(id);
                soloist::restart();
                self.api.toast("Ses çıkışı değişti · Soloist yeniden başlıyor, gerekirse çal'a bas".into());
            }
            PA::BitPerfect => {
                let dev = self.settings.audio_device.clone();
                if !self.settings.bitperfect {
                    // move the level from Soloist (digital attenuation) to Windows
                    let v = self.dj.user_volume() as f32 / 100.0;
                    let cur = crate::audio::get_volume(dev.as_deref()).unwrap_or(1.0);
                    let target = (v * cur).clamp(0.0, 1.0);
                    crate::audio::set_volume(dev.as_deref(), target);
                    self.sys_vol = target;
                    self.dj.set_user_volume(100);
                    self.settings.bitperfect = true;
                    self.api.toast("Soloist %100: ses seviyesi artık Windows'tan ayarlanıyor".into());
                } else {
                    self.settings.bitperfect = false;
                    self.api.toast("Ses seviyesi yeniden Soloist'ten ayarlanıyor".into());
                }
                self.settings.save();
            }
            PA::Visualizer => {
                self.settings.visualizer = !self.settings.visualizer;
                self.settings.save();
            }
            PA::Url(u) => crate::webapi::open_browser(&u),
            PA::Logout => {
                self.api.logout();
                self.view = View::Home;
                self.back.clear();
                self.api.toast("Spotify oturumu kapatıldı".into());
            }
            PA::Level => {
                self.settings.level = !self.settings.level;
                self.settings.save();
            }
            PA::Analyze => {
                self.settings.analyze = !self.settings.analyze;
                self.settings.save();
            }
            PA::Endless => {
                let on = !self.mixes.endless();
                self.mixes.set_endless(on);
            }
            PA::AccentAuto => {
                self.settings.accent = None;
                self.settings.save();
                self.cover_url.clear(); // reload the cover → its colour fades back in
                self.api.toast("Renk yeniden kapağa göre değişecek".into());
            }
            PA::AccentPin => {
                self.settings.accent = Some(self.accent);
                self.settings.save();
                self.api.toast("Bu renk sabitlendi".into());
            }
            PA::AccentPick => self.dialog = Some(Dialog::Color(self.accent, self.accent, String::new())),
            PA::Profile(c) => {
                self.settings.accent = Some(c);
                self.settings.save();
                self.accent_fade = Some((self.accent, c, Instant::now()));
            }
            PA::TrayClose => {
                self.settings.close_to_tray = !self.settings.close_to_tray;
                self.settings.save();
            }
            PA::Autostart => {
                let on = !crate::tray::autostart_enabled();
                crate::tray::set_autostart(on);
                self.api.toast(if on { "Windows açılınca tepside başlayacak".into() } else { "Otomatik başlatma kapalı".into() });
            }
            PA::Rename(id, name) => self.dialog = Some(Dialog::Rename(id, name, false)),
            PA::Delete(id, name) => self.dialog = Some(Dialog::Delete(id, name)),
        }
    }

    /// Soft transitions: Soloist cannot overlap two tracks, so the last 4 s are
    /// faded down and the next track fades back up over 1.5 s.
    pub(crate) fn tick_fade(&mut self, st: &soloist::State) {
        if !self.settings.fade {
            if let Some(f) = self.fade.take() {
                self.engine.cmd_with("set_volume", json!({"volume": f.base}));
            }
            return;
        }
        let uri = st.track.as_ref().map(|t| t.uri.clone()).unwrap_or_default();
        let dur = st.track.as_ref().map_or(0.0, |t| t.duration_ms);
        let left = dur - st.position_ms();
        const OUT: f64 = 4000.0;
        if self.fade.is_none() {
            if st.playing() && dur > 30_000.0 && left < OUT && left > 300.0 && self.vol_drag.is_none() {
                self.fade = Some(FadeSt { base: st.volume.max(1), uri: uri.clone(), fade_in: None, last: st.volume });
            } else {
                return;
            }
        }
        let f = self.fade.as_mut().unwrap();
        let target: f32;
        let mut done = false;
        if f.fade_in.is_none() && uri != f.uri {
            f.fade_in = Some(Instant::now());
        }
        match f.fade_in {
            None => {
                if !st.playing() || left > OUT + 800.0 {
                    target = f.base as f32;
                    done = true;
                } else {
                    target = f.base as f32 * ((left / OUT) as f32).clamp(0.12, 1.0);
                }
            }
            Some(t0) => {
                let k = t0.elapsed().as_secs_f32() / 1.5;
                if k >= 1.0 {
                    target = f.base as f32;
                    done = true;
                } else {
                    target = f.base as f32 * (0.12 + 0.88 * k);
                }
            }
        }
        let v = target.round().clamp(0.0, 100.0) as u8;
        if v.abs_diff(f.last) >= 2 || (done && v != f.last) {
            f.last = v;
            self.engine.cmd_with("set_volume", json!({"volume": v}));
        }
        if done {
            self.fade = None;
        } else {
            self.ctx.request_repaint_after(Duration::from_millis(60));
        }
    }

    /// Full-screen lyrics on the now-playing page.
    pub(crate) fn full_lyrics(&mut self, ui: &mut egui::Ui, st: &soloist::State, art: Rect, right: f32, bar: Rect) {
        let x = art.right() + 24.0;
        if let Some(t) = &st.track {
            let g = wrapped(ui, &t.name, f_serif(30.0), WHITE, right - x - 200.0, 1);
            ui.painter().galley(Pos2::new(x, art.top() + 18.0), g, WHITE);
            let g = wrapped(ui, &t.artists, f_reg(16.0), dim(), right - x - 200.0, 1);
            ui.painter().galley(Pos2::new(x, art.top() + 60.0), g, WHITE);
        }
        let back = Rect::from_min_size(Pos2::new(right - 64.0 - 150.0, art.top() + 30.0), Vec2::new(150.0, 38.0));
        if pill_btn(ui, "lyr-close", back, crate::I_DOWN, "Kapağa dön", None) {
            self.lyrics_full = false;
        }
        let Some(t) = &st.track else { return };
        self.lyrics.want(&t.uri, &t.name, &t.artists, &t.album, t.duration_ms);
        let state = self.lyrics.state(&t.uri).unwrap_or(crate::lyrics::LyricsState::Loading);
        let lr = Rect::from_min_max(Pos2::new(art.left() - 24.0, art.bottom() + 20.0), Pos2::new(right - 40.0, bar.top() - 18.0));
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(lr));
        child.set_clip_rect(lr);
        if let Some(ms) = crate::lyrics::draw_sized(&mut child, lr, &state, st.position_ms(), self.accent, 40.0) {
            self.engine.cmd_with("seek", json!({"position_ms": ms.round()}));
            let mut s = self.engine.state.lock().unwrap();
            s.pos_ms = ms.round();
            s.pos_ts = soloist::now_ms();
        }
    }

    /// Sleep timer: pause when the time is up / the track is about to end.
    pub(crate) fn tick_sleep(&mut self, st: &soloist::State) {
        let fire = match &self.sleep {
            Some(Sleep::At(t)) => {
                let now = Instant::now();
                if now >= *t {
                    true
                } else {
                    self.ctx.request_repaint_after((*t - now).min(Duration::from_secs(30)));
                    false
                }
            }
            Some(Sleep::EndOfTrack) => {
                let dur = st.track.as_ref().map_or(0.0, |t| t.duration_ms);
                st.playing() && dur > 0.0 && dur - st.position_ms() < 900.0
            }
            None => false,
        };
        if fire {
            self.sleep = None;
            if st.playing() {
                self.pause_current();
            }
            self.api.toast("Uyku zamanlayıcısı: müzik durduruldu".into());
        }
    }

    // ------------------------------------------------------------ dialogs

    pub(crate) fn draw_dialog(&mut self, ui: &mut egui::Ui) {
        let Some(mut d) = self.dialog.take() else { return };
        let screen = ui.max_rect();
        let ctx = ui.ctx().clone();
        let height = match d {
            Dialog::Color(..) => 440.0,
            Dialog::Discord(..) | Dialog::Details(..) => 250.0,
            Dialog::Create(..) | Dialog::CreateMood(..) => 240.0,
            _ => 196.0,
        };
        let panel = Rect::from_center_size(screen.center() - Vec2::new(0.0, 30.0), Vec2::new(460.0, height));
        let profiles = self.settings.profiles.clone();
        let cover_pal = self.cover_palette.clone();
        let mut prof_save: Option<(String, [f32; 3])> = None;
        let mut prof_del: Option<usize> = None;
        let accent = self.accent;
        let mut done: Option<bool> = None; // Some(true) = confirm
        let mut preview: Option<[f32; 3]> = None;
        egui::Area::new(egui::Id::new("dialog-layer")).order(egui::Order::Foreground).fixed_pos(screen.min).interactable(true).show(&ctx, |ui| {
            ui.set_min_size(screen.size());
            ui.painter().rect_filled(screen, 0.0, Color32::from_black_alpha(130));
            let bg = ui.interact(screen, egui::Id::new("dialog-bg"), Sense::click());
            if bg.clicked() {
                done = Some(false);
            }
            glass_panel(ui, panel, accent);
            let (title, primary, danger) = match &d {
                Dialog::Create(..) => ("Yeni çalma listesi", "Oluştur", false),
                Dialog::CreateMood(..) => ("Yeni Mood listesi", "Oluştur", false),
                Dialog::Rename(..) => ("Listeyi yeniden adlandır", "Kaydet", false),
                Dialog::Details(..) => ("Ayrıntıları düzenle", "Kaydet", false),
                Dialog::Delete(..) => ("Liste silinsin mi?", "Sil", true),
                Dialog::Discord(..) => ("Discord'da “Dinliyor” göster", "Kaydet", false),
                Dialog::Color(..) => ("Tema rengi", "Sabitle", false),
            };
            ui.painter().text(panel.min + Vec2::new(26.0, 34.0), Align2::LEFT_CENTER, title, f_serif(24.0), WHITE);
            let field = Rect::from_min_size(panel.min + Vec2::new(26.0, 64.0), Vec2::new(panel.width() - 52.0, 44.0));
            match &mut d {
                Dialog::Color(c, _, pname) => {
                    const PRESETS: [[f32; 3]; 10] = [
                        [0.93, 0.66, 0.20], [0.95, 0.45, 0.35], [0.92, 0.36, 0.55], [0.75, 0.35, 0.65], [0.55, 0.42, 0.90],
                        [0.30, 0.55, 0.95], [0.20, 0.72, 0.80], [0.35, 0.78, 0.50], [0.80, 0.80, 0.82], [0.62, 0.56, 0.48],
                    ];
                    let n = PRESETS.len() as f32;
                    let step = (field.width() / n).min(38.0);
                    for (i, p) in PRESETS.iter().enumerate() {
                        let cpos = Pos2::new(field.left() + step * (i as f32 + 0.5), field.top() + 16.0);
                        let resp = ui.interact(Rect::from_center_size(cpos, Vec2::splat(30.0)), egui::Id::new(("swatch", i)), Sense::click());
                        let sel = (0..3).all(|k| (p[k] - c[k]).abs() < 0.01);
                        if sel || resp.hovered() {
                            ui.painter().circle_stroke(cpos, 15.0, egui::Stroke::new(2.0, WHITE));
                        }
                        ui.painter().circle_filled(cpos, 12.0, rgb(*p));
                        if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                            *c = *p;
                            preview = Some(*p);
                        }
                    }
                    // this song's colours
                    let g = kicker(ui, "BU ŞARKININ RENKLERİ", 10.0, faint());
                    ui.painter().galley(Pos2::new(field.left(), field.top() + 40.0), g, WHITE);
                    if cover_pal.is_empty() {
                        ui.painter().text(Pos2::new(field.left(), field.top() + 70.0), Align2::LEFT_CENTER, "Çalan şarkı yok", f_reg(13.0), faint());
                    }
                    for (i, p) in cover_pal.iter().enumerate() {
                        let cpos = Pos2::new(field.left() + 16.0 + i as f32 * 44.0, field.top() + 72.0);
                        let resp = ui.interact(Rect::from_center_size(cpos, Vec2::splat(34.0)), egui::Id::new(("cover-sw", i)), Sense::click());
                        let sel = (0..3).all(|k| (p[k] - c[k]).abs() < 0.01);
                        if sel || resp.hovered() {
                            ui.painter().circle_stroke(cpos, 17.0, egui::Stroke::new(2.0, WHITE));
                        }
                        ui.painter().circle_filled(cpos, 14.0, rgb(*p));
                        if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                            *c = *p;
                            preview = Some(*p);
                        }
                    }
                    let field = field.translate(Vec2::new(0.0, 60.0));
                    let row = Rect::from_min_size(Pos2::new(field.left(), field.top() + 42.0), Vec2::new(field.width(), 36.0));
                    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(row));
                    child.horizontal(|ui| {
                        ui.label(egui::RichText::new("Özel renk").font(f_semi(13.5)).color(dim()));
                        ui.add_space(8.0);
                        if ui.color_edit_button_rgb(c).changed() {
                            preview = Some(*c);
                        }
                    });
                    // saved profiles
                    let mut y = field.top() + 92.0;
                    let g = kicker(ui, "PROFİLLERİM", 10.0, faint());
                    ui.painter().galley(Pos2::new(field.left(), y), g, WHITE);
                    y += 22.0;
                    if profiles.is_empty() {
                        ui.painter().text(Pos2::new(field.left(), y + 12.0), Align2::LEFT_CENTER, "Henüz kayıtlı renk yok", f_reg(13.0), faint());
                        y += 30.0;
                    } else {
                        let mut x = field.left();
                        for (i, (name, pc)) in profiles.iter().enumerate() {
                            let g = wrapped(ui, name, f_semi(13.0), WHITE, 120.0, 1);
                            let chip_w = 14.0 + 16.0 + 8.0 + g.size().x + 26.0;
                            if x + chip_w > field.right() {
                                x = field.left();
                                y += 38.0;
                            }
                            if y > field.top() + 170.0 {
                                break;
                            }
                            let chip = Rect::from_min_size(Pos2::new(x, y), Vec2::new(chip_w, 32.0));
                            let resp = ui.interact(chip, egui::Id::new(("prof", i)), Sense::click());
                            let sel = (0..3).all(|k| (pc[k] - c[k]).abs() < 0.01);
                            ui.painter().rect_filled(chip, 16.0, Color32::from_white_alpha(if sel { 40 } else if resp.hovered() { 28 } else { 16 }));
                            if sel {
                                ui.painter().rect_stroke(chip, 16.0, egui::Stroke::new(1.0, Color32::from_white_alpha(120)), egui::StrokeKind::Inside);
                            }
                            ui.painter().circle_filled(Pos2::new(chip.left() + 18.0, chip.center().y), 7.0, rgb(*pc));
                            ui.painter().galley(Pos2::new(chip.left() + 32.0, chip.center().y - g.size().y / 2.0), g, WHITE);
                            let xr = Rect::from_center_size(Pos2::new(chip.right() - 14.0, chip.center().y), Vec2::splat(18.0));
                            let xresp = ui.interact(xr, egui::Id::new(("prof-x", i)), Sense::click());
                            ui.painter().text(xr.center(), Align2::CENTER_CENTER, crate::extras::I_CLOSE, f_icon(8.0), if xresp.hovered() { WHITE } else { faint() });
                            if xresp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                                prof_del = Some(i);
                            } else if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                                *c = *pc;
                                preview = Some(*pc);
                            }
                            x += chip_w + 8.0;
                        }
                        y += 44.0;
                    }
                    // save current colour as a profile
                    let f2 = Rect::from_min_size(Pos2::new(field.left(), y), Vec2::new(field.width() - 130.0, 38.0));
                    ui.painter().rect_filled(f2, 19.0, Color32::from_white_alpha(24));
                    ui.painter().circle_filled(Pos2::new(f2.left() + 19.0, f2.center().y), 7.0, rgb(*c));
                    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(Rect::from_min_max(f2.min + Vec2::new(34.0, 10.0), f2.max - Vec2::new(14.0, 6.0))));
                    let resp = child.add(egui::TextEdit::singleline(pname).hint_text("Profil adı (ör. Gece mavisi)").font(f_reg(14.0)).frame(egui::Frame::NONE).desired_width(f32::INFINITY));
                    let sb = Rect::from_min_size(Pos2::new(f2.right() + 10.0, y), Vec2::new(120.0, 38.0));
                    let sresp = ui.interact(sb, egui::Id::new("prof-save"), Sense::click());
                    let ok = !pname.trim().is_empty();
                    ui.painter().rect_filled(sb, 19.0, Color32::from_white_alpha(if !ok { 12 } else if sresp.hovered() { 46 } else { 30 }));
                    ui.painter().text(sb.center(), Align2::CENTER_CENTER, "Profil kaydet", f_semi(13.0), if ok { WHITE } else { faint() });
                    if ok && (sresp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() || (resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)))) {
                        prof_save = Some((pname.trim().to_string(), *c));
                        pname.clear();
                    }
                }
                Dialog::Details(_, name, desc, focused) => {
                    ui.painter().rect_filled(field, 12.0, Color32::from_white_alpha(24));
                    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(field.shrink2(Vec2::new(14.0, 11.0))));
                    let resp = child.add(egui::TextEdit::singleline(name).hint_text("Liste adı").font(f_reg(16.0)).frame(egui::Frame::NONE).desired_width(f32::INFINITY));
                    if !*focused {
                        resp.request_focus();
                        *focused = true;
                    }
                    let f2 = field.translate(Vec2::new(0.0, 54.0));
                    ui.painter().rect_filled(f2, 12.0, Color32::from_white_alpha(18));
                    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(f2.shrink2(Vec2::new(14.0, 11.0))));
                    child.add(egui::TextEdit::singleline(desc).hint_text("Açıklama ekle (isteğe bağlı)").font(f_reg(14.5)).frame(egui::Frame::NONE).desired_width(f32::INFINITY));
                }
                Dialog::Discord(text, focused) => {
                    let g = wrapped(ui, "discord.com/developers/applications → New Application (adı “Mood” olsun) → Application ID'yi kopyala ve buraya yapıştır.", f_reg(13.0), dim(), field.width(), 2);
                    ui.painter().galley(field.min - Vec2::new(0.0, 4.0), g, WHITE);
                    let f2 = field.translate(Vec2::new(0.0, 38.0)).with_max_y(field.bottom() + 30.0);
                    ui.painter().rect_filled(f2, 12.0, Color32::from_white_alpha(24));
                    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(f2.shrink2(Vec2::new(14.0, 9.0))));
                    let resp = child.add(egui::TextEdit::singleline(text).hint_text("Application ID").font(f_reg(15.0)).frame(egui::Frame::NONE).desired_width(f32::INFINITY));
                    if !*focused {
                        resp.request_focus();
                        *focused = true;
                    }
                    if resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                        done = Some(true);
                    }
                }
                Dialog::Create(text, focused) | Dialog::CreateMood(text, focused, _) | Dialog::Rename(_, text, focused) => {
                    ui.painter().rect_filled(field, 12.0, Color32::from_white_alpha(24));
                    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(field.shrink2(Vec2::new(14.0, 11.0))));
                    let resp = child.add(egui::TextEdit::singleline(text).hint_text("Liste adı").font(f_reg(16.0)).frame(egui::Frame::NONE).desired_width(f32::INFINITY));
                    if !*focused {
                        resp.request_focus();
                        *focused = true;
                    }
                    if resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                        done = Some(true);
                    }
                }
                Dialog::Delete(did, name) => {
                    let msg = if did.starts_with(crate::mood_ui::MOOD_PREFIX) {
                        format!("“{name}” Mood'dan silinecek. Bu geri alınamaz; şarkıların kendisi Spotify'da ve YouTube'da kalır.")
                    } else {
                        format!("“{name}” kütüphanenden kaldırılacak. Spotify'da listeyi geri yüklemek için hesap ayarlarındaki “Çalma listelerini kurtar” kullanılabilir.")
                    };
                    let g = wrapped(ui, &msg, f_reg(14.0), dim(), field.width(), 3);
                    ui.painter().galley(field.min, g, WHITE);
                    if ui.input(|i| i.key_pressed(Key::Enter)) {
                        done = Some(true);
                    }
                }
            }
            // new list: on Spotify or in Mood?
            if let Some(sw) = crate::mood_ui::create_toggle(ui, &d, Pos2::new(field.left(), field.bottom() + 14.0)) {
                d = sw;
            }
            let by = panel.bottom() - 46.0;
            let ok = Rect::from_min_size(Pos2::new(panel.right() - 26.0 - 120.0, by - 20.0), Vec2::new(120.0, 40.0));
            let cancel = Rect::from_min_size(Pos2::new(ok.left() - 12.0 - 110.0, by - 20.0), Vec2::new(110.0, 40.0));
            let r_ok = ui.interact(ok, egui::Id::new("dlg-ok"), Sense::click());
            let r_cancel = ui.interact(cancel, egui::Id::new("dlg-cancel"), Sense::click());
            let ok_col = if danger { Color32::from_rgb(230, 80, 90) } else { WHITE };
            ui.painter().rect_filled(ok, 20.0, if r_ok.hovered() { ok_col } else { ok_col.gamma_multiply(0.9) });
            ui.painter().text(ok.center(), Align2::CENTER_CENTER, primary, f_semi(14.0), if danger { WHITE } else { Color32::from_rgb(16, 14, 22) });
            ui.painter().rect_filled(cancel, 20.0, Color32::from_white_alpha(if r_cancel.hovered() { 40 } else { 24 }));
            ui.painter().text(cancel.center(), Align2::CENTER_CENTER, "Vazgeç", f_semi(14.0), WHITE);
            if r_ok.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                done = Some(true);
            }
            if r_cancel.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                done = Some(false);
            }
        });
        if ctx.input(|i| i.key_pressed(Key::Escape)) {
            done = Some(false);
        }
        if let Some(c) = preview {
            self.accent = c;
            self.accent_fade = None;
        }
        if let Some((name, c)) = prof_save {
            match self.settings.profiles.iter_mut().find(|p| p.0.eq_ignore_ascii_case(&name)) {
                Some(p) => p.1 = c,
                None => self.settings.profiles.push((name.clone(), c)),
            }
            self.settings.save();
            self.api.toast(format!("“{name}” profili kaydedildi"));
        }
        if let Some(i) = prof_del {
            if i < self.settings.profiles.len() {
                self.settings.profiles.remove(i);
                self.settings.save();
            }
        }
        match done {
            None => self.dialog = Some(d),
            Some(false) => {
                if let Dialog::Color(_, prev, _) = d {
                    self.accent = prev;
                }
            }
            Some(true) => match d {
                Dialog::Create(t, _) if !t.trim().is_empty() => self.api.create_playlist(t.trim().to_string()),
                Dialog::CreateMood(t, _, tracks) if !t.trim().is_empty() => self.mood_create(t.trim(), tracks),
                Dialog::Rename(id, t, _) if id.starts_with(crate::mood_ui::MOOD_PREFIX) && !t.trim().is_empty() => self.mood_details(&id[crate::mood_ui::MOOD_PREFIX.len()..], &t, None),
                Dialog::Details(id, t, desc, _) if id.starts_with(crate::mood_ui::MOOD_PREFIX) && !t.trim().is_empty() => self.mood_details(&id[crate::mood_ui::MOOD_PREFIX.len()..], &t, Some(&desc)),
                Dialog::Delete(id, _) if id.starts_with(crate::mood_ui::MOOD_PREFIX) => self.mood_delete(&id[crate::mood_ui::MOOD_PREFIX.len()..]),
                Dialog::Rename(id, t, _) if !t.trim().is_empty() => self.api.rename_playlist(id, t.trim().to_string()),
                Dialog::Details(id, t, desc, _) if !t.trim().is_empty() => self.api.update_details(id, t.trim().to_string(), desc),
                Dialog::Delete(id, _) => {
                    if self.view == View::Open(Kind::Playlist, id.clone()) {
                        self.view = self.back.pop().unwrap_or(View::Home);
                    }
                    self.api.delete_playlist(id);
                }
                Dialog::Color(c, _, _) => {
                    self.accent = c;
                    self.settings.accent = Some(c);
                    self.settings.save();
                    self.api.toast("Tema rengi sabitlendi".into());
                }
                Dialog::Discord(t, _) => {
                    if self.discord.set_client_id(t.trim()) {
                        self.api.toast("Discord durumu açıldı".into());
                    } else {
                        self.api.toast("Geçersiz Application ID (yalnızca rakam)".into());
                        self.dialog = Some(Dialog::Discord(t, true));
                    }
                }
                other => self.dialog = Some(other),
            },
        }
    }

    // ------------------------------------------------------------ Jam

    pub(crate) fn jam_page(&mut self, ui: &mut egui::Ui, st: &soloist::State) {
        let accent = rgb(self.accent);
        let w = ui.available_width();
        egui::ScrollArea::vertical().id_salt("jam").auto_shrink([false, false]).show(ui, |ui| {
            ui.label(egui::RichText::new("JAM").font(f_mono(11.5)).color(dim()));
            ui.label(egui::RichText::new("Arkadaşlarınla birlikte dinle").font(f_serif(46.0)).color(WHITE));
            ui.add_space(6.0);
            let g = wrapped(ui, "Spotify, Jam'i yalnızca kendi uygulamalarından başlatmaya izin veriyor. Jam'i telefonundan başlatıp çıkışı bu bilgisayara verince ses burada çalar; ortak sıra burada görünür ve buradan eklediğin şarkılar herkesin sırasına girer.", f_reg(15.0), dim(), (w - 20.0).min(760.0), 4);
            let (r, _) = ui.allocate_exact_size(g.size() + Vec2::new(0.0, 16.0), Sense::hover());
            ui.painter().galley(r.min, g, WHITE);

            // steps
            let steps = [
                ("1", "Telefonda Spotify'ı aç, çalan şarkıda ⋯ → “Jam başlat”."),
                ("2", &format!("Cihaz seçicide “{}” seç: ses bu bilgisayardan çıkar.", soloist::device_name()) as &str),
                ("3", "“Davet et” ile bağlantıyı ya da QR kodu arkadaşlarına gönder."),
                ("4", "Ortak sıra aşağıda. Her yerde sağ tık → “Sıraya ekle” Jam sırasına ekler."),
            ];
            for (n, s) in steps {
                let (r, _) = ui.allocate_exact_size(Vec2::new(w.min(760.0), 40.0), Sense::hover());
                ui.painter().circle_filled(Pos2::new(r.left() + 14.0, r.center().y), 13.0, accent);
                ui.painter().text(Pos2::new(r.left() + 14.0, r.center().y), Align2::CENTER_CENTER, n, f_bold(13.0), Color32::from_rgb(16, 14, 22));
                let g = wrapped(ui, s, f_reg(14.5), WHITE, r.width() - 44.0, 1);
                ui.painter().galley(Pos2::new(r.left() + 38.0, r.center().y - g.size().y / 2.0), g, WHITE);
            }
            ui.add_space(10.0);

            // status + buttons
            let (r, _) = ui.allocate_exact_size(Vec2::new(w.min(760.0), 44.0), Sense::hover());
            let dot = if st.is_active { Color32::from_rgb(80, 220, 120) } else { Color32::from_rgb(255, 170, 60) };
            ui.painter().circle_filled(Pos2::new(r.left() + 8.0, r.center().y), 5.0, dot);
            let msg = if st.is_active { format!("{} şu an çalma cihazı", soloist::device_name()) } else { format!("{} henüz çalma cihazı değil", soloist::device_name()) };
            ui.painter().text(Pos2::new(r.left() + 22.0, r.center().y), Align2::LEFT_CENTER, msg, f_semi(14.0), WHITE);
            let b1 = Rect::from_min_size(Pos2::new(r.right() - 170.0, r.top() + 2.0), Vec2::new(170.0, 40.0));
            let resp = ui.interact(b1, ui.make_persistent_id("jam-open"), Sense::click());
            ui.painter().rect_filled(b1, 20.0, if resp.hovered() { WHITE } else { Color32::from_white_alpha(228) });
            ui.painter().text(b1.center(), Align2::CENTER_CENTER, "Spotify'ı aç", f_semi(14.0), Color32::from_rgb(16, 14, 22));
            if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                open_uri("spotify:");
            }

            // jam link (to share again later)
            ui.add_space(10.0);
            let (r, _) = ui.allocate_exact_size(Vec2::new(w.min(760.0), 44.0), Sense::hover());
            let field = Rect::from_min_max(r.min, Pos2::new(r.right() - 230.0, r.bottom()));
            ui.painter().rect_filled(field, 22.0, Color32::from_white_alpha(26));
            ui.painter().text(Pos2::new(field.left() + 22.0, field.center().y), Align2::CENTER_CENTER, I_LINK, f_icon(14.0), dim());
            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(Rect::from_min_max(field.min + Vec2::new(42.0, 12.0), field.max - Vec2::new(16.0, 8.0))));
            child.add(egui::TextEdit::singleline(&mut self.jam_link).hint_text("Jam davet bağlantısını yapıştır (open.spotify.com/socialsession/…)").font(f_reg(14.0)).frame(egui::Frame::NONE).desired_width(f32::INFINITY));
            let valid = self.jam_link.contains("spotify");
            let copy = Rect::from_min_size(Pos2::new(field.right() + 10.0, r.top() + 2.0), Vec2::new(105.0, 40.0));
            let open = Rect::from_min_size(Pos2::new(copy.right() + 10.0, r.top() + 2.0), Vec2::new(105.0, 40.0));
            for (rect, label, id) in [(copy, "Kopyala", "jam-copy"), (open, "Aç", "jam-link-open")] {
                let resp = ui.interact(rect, ui.make_persistent_id(id), Sense::click());
                ui.painter().rect_filled(rect, 20.0, Color32::from_white_alpha(if !valid { 12 } else if resp.hovered() { 44 } else { 28 }));
                ui.painter().text(rect.center(), Align2::CENTER_CENTER, label, f_semi(13.5), if valid { WHITE } else { faint() });
                if valid && resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                    if id == "jam-copy" {
                        self.ctx.copy_text(self.jam_link.trim().to_string());
                        self.api.toast("Jam bağlantısı kopyalandı".into());
                    } else {
                        crate::webapi::open_browser(self.jam_link.trim());
                    }
                }
            }

            // shared queue
            ui.add_space(26.0);
            ui.label(egui::RichText::new("Ortak sıra").font(f_serif(27.0)).color(WHITE));
            if !st.context.is_empty() {
                ui.label(egui::RichText::new(format!("Çalınan yer: {}", st.context)).font(f_reg(13.0)).color(dim()));
            }
            ui.add_space(8.0);
            let mut rows: Vec<(String, String, String, bool)> = Vec::new();
            if let Some(t) = &st.track {
                rows.push((t.name.clone(), t.artists.clone(), if t.cover_small.is_empty() { t.cover_large.clone() } else { t.cover_small.clone() }, true));
            }
            let up = self.router.upcoming();
            for q in up.iter() {
                rows.push((q.track.title.clone(), q.artists.clone(), q.track.image.clone(), false));
            }
            if rows.is_empty() {
                ui.label(egui::RichText::new("Sırada bir şey yok. Jam başlayınca şarkılar burada görünür.").font(f_reg(14.0)).color(dim()));
            }
            let added: Vec<bool> = std::iter::once(false).take(st.track.is_some() as usize).chain(up.iter().map(|q| q.user)).collect();
            for (i, (name, artists, img, now)) in rows.iter().enumerate() {
                let (r, _) = ui.allocate_exact_size(Vec2::new(w.min(760.0), 54.0), Sense::hover());
                if *now {
                    ui.painter().rect_filled(r, 10.0, Color32::from_white_alpha(16));
                }
                let a = Rect::from_min_size(r.min + Vec2::new(8.0, 7.0), Vec2::splat(40.0));
                if img.is_empty() {
                    ui.painter().rect_filled(a, 6.0, Color32::from_white_alpha(16));
                } else {
                    let u = img.clone();
                    self.img(ui, &u, 96, a, 6.0);
                }
                let col = if *now { accent } else { WHITE };
                let g = wrapped(ui, name, f_semi(14.5), col, r.width() - 200.0, 1);
                ui.painter().galley(Pos2::new(a.right() + 12.0, r.top() + 9.0), g, WHITE);
                let g = wrapped(ui, artists, f_reg(12.5), dim(), r.width() - 200.0, 1);
                ui.painter().galley(Pos2::new(a.right() + 12.0, r.top() + 29.0), g, WHITE);
                let tag = if *now { "ŞİMDİ" } else if added.get(i).copied().unwrap_or(false) { "EKLENDİ" } else { "" };
                if !tag.is_empty() {
                    ui.painter().text(Pos2::new(r.right() - 14.0, r.center().y), Align2::RIGHT_CENTER, tag, f_semi(11.0), if *now { accent } else { dim() });
                }
            }
            ui.add_space(30.0);
        });
    }
}
