//! Mood: a Liquid Glass Spotify client face. Audio: Spotify Soloist (official,
//! headless) over its local WebSocket API. Library/search/play-context: the
//! user's own Web API app. UI: egui + one GL shader for the glass.

#![windows_subsystem = "windows"]

mod audio;
mod cover;
mod discord;
mod dj;
mod dj_plan;
mod extras;
mod glass;
mod images;
mod lastfm;
mod lyrics;
mod matcher;
mod menus;
mod player;
mod sidebar;
mod sys;
mod theme;
mod widgets;
mod mixes;
mod genre_mix;
mod new_releases;
mod podcasts;
mod router;
mod settings;
mod settings_page;
mod setup;
mod smart_lists;
mod smtc;
mod soloist;
mod spotify_pins;
mod source;
mod stats;
mod tray;
mod views;
mod webapi;
mod youtube;
mod yt_ui;
mod yt_prefer;
mod history;
mod local_lists;
mod mood_ui;
mod ytplayer;

use eframe::egui::{self, Align2, Color32, FontFamily, FontId, Key, Pos2, Rect, Sense, Vec2};
use eframe::egui_glow;
use serde_json::json;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use webapi::{Api, Kind};
pub use sys::*;
pub use theme::*;
pub use widgets::*;

pub const I_PLAY: &str = "\u{E768}";
pub const I_PAUSE: &str = "\u{E769}";
pub const I_PREV: &str = "\u{E892}";
pub const I_NEXT: &str = "\u{E893}";
pub const I_SHUFFLE: &str = "\u{E8B1}";
pub const I_REPEAT: &str = "\u{E8EE}";
pub const I_REPEAT_ONE: &str = "\u{E8ED}";
pub const I_VOLUME: &str = "\u{E767}";
pub const I_MUTE: &str = "\u{E74F}";
pub const I_LIST: &str = "\u{E8FD}";
pub const I_MUSIC: &str = "\u{E8D6}";
pub const I_HOME: &str = "\u{E80F}";
pub const I_SEARCH: &str = "\u{E721}";
pub const I_LIBRARY: &str = "\u{E8F1}";
pub const I_HEART: &str = "\u{EB52}";
pub const I_BACK: &str = "\u{E72B}";
pub const I_DOWN: &str = "\u{E70D}";
pub const I_EXPAND: &str = "\u{E740}";
pub const I_MINI: &str = "\u{E744}";
pub const I_WARN: &str = "\u{E7BA}";

pub static GLASS: Mutex<Option<GlassCtx>> = Mutex::new(None);

/// set when the user really quits (tray "Çıkış"): close is not turned into hide
pub static QUIT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub const WHITE: Color32 = Color32::WHITE;
#[derive(Clone, PartialEq, Debug)]
pub enum View {
    Home,
    Search,
    Library(u8),
    Liked,
    Open(Kind, String),
    Now,
    Jam,
    Setup,
    Show(String),
    Stats,
    Settings,
    Profile,
    Recent,
    /// Mood's own list (local_lists id)
    Mood(String),
    /// "Akıllı listeler" page
    Smart(smart_lists::SmartKind),
}

/// Work collected while drawing (the store lock is held then) and run after.
pub enum Act {
    Go(View),
    PlayCtx(String, Option<String>),
    PlayUris(Vec<String>, usize),
    Queue(String),
    Login,
    Like(webapi::TrackRow, bool),
    AddTo(String, String, String),
    RemoveFrom(String, String),
    Saved(String, bool),
    CheckSaved(String),
    Copy(String),
    Pop(menus::Pop),
    Dialog(menus::Dialog),
    Reorder(String, usize, usize),
    ArtistMix(String, String),
    Mix(mixes::MixKind),
    QueueAll(Kind, String),
    CopyInto(Kind, String, String, String),
    SetPublic(String, bool),
    Pin(String),
    /// look an unplayable Spotify track up on YouTube (needs the store unlocked)
    YtFallback(webapi::TrackRow),
    /// Mood lists / mixed playback (handled in mood_ui.rs)
    Mood(mood_ui::MoodAct),
}

pub struct App {
    engine: soloist::Engine,
    /// Mood's queue; every play/queue action goes through it
    router: router::Router,
    api: Arc<Api>,
    images: images::Images,
    gl: Arc<Mutex<glass::Gl>>,
    upload: Arc<Mutex<Option<glass::Upload>>>,
    cover_slot: cover::Slot,
    cover_url: String,
    has_cover: bool,
    accent: [f32; 3],
    t0: Instant,
    seek_drag: Option<f32>,
    vol_drag: Option<f32>,
    last_vol_send: Instant,
    view: View,
    back: Vec<View>,
    lib_tab: u8,
    search_text: String,
    search_due: Option<Instant>,
    searched: String,
    toast_at: Option<(String, Instant)>,
    acts: Vec<Act>,
    palette: extras::Palette,
    mini: bool,
    ctx: egui::Context,
    titlebar_done: bool,
    titlebar_tries: u32,
    soloist_days: Arc<Mutex<Option<i64>>>,
    /// tracks seen per playlist context (Web API hides other people's playlists)
    seen: std::collections::HashMap<String, Vec<webapi::TrackRow>>,
    seen_dirty: Option<Instant>,
    pop: Option<menus::Pop>,
    dialog: Option<menus::Dialog>,
    sleep: Option<menus::Sleep>,
    jam_link: String,
    table_filter: String,
    table_sort: u8,
    smtc: smtc::Smtc,
    discord: discord::Discord,
    lyrics: lyrics::Lyrics,
    show_lyrics: bool,
    /// palette crossfade (from, to, start)
    accent_fade: Option<([f32; 3], [f32; 3], Instant)>,
    /// player bar artwork rect (start of the shared-element transition)
    bar_art: Rect,
    np_from: Option<(Rect, Instant)>,
    /// window focused and visible: animations (VU) run only then
    live: bool,
    soloist_ok: bool,
    soloist_checked: Instant,
    setup_key: String,
    setup_client: String,
    setup_msg: String,
    settings: settings::Settings,
    fade: Option<menus::FadeSt>,
    /// playlist row being dragged and where it would land
    drag_row: Option<usize>,
    drag_to: Option<usize>,
    lyrics_full: bool,
    started_hidden: bool,
    analyzer: Arc<audio::Analyzer>,
    dj: dj::Dj,
    analyzer_on: bool,
    levels: audio::Levels,
    out_devices: Vec<audio::Device>,
    sys_vol: f32,
    sys_vol_at: Instant,
    podcasts: Arc<podcasts::Podcasts>,
    lastfm: lastfm::LastFm,
    lfm_key: String,
    lfm_secret: String,
    stats: Option<stats::Stats>,
    /// accent the menu style was last tinted with
    menu_accent: [f32; 3],
    out_loaded: bool,
    out_open: bool,
    setup_tick: Instant,
    setup_zip: Option<std::path::PathBuf>,
    setup_clip: Option<String>,
    np_leave: Option<Instant>,
    np_alpha: f32,
    /// 0 = cover view, 1 = full-screen lyrics (animated)
    lyr_t: f32,
    logo_tex: Option<egui::TextureHandle>,
    /// own playlists (id, name) for menus drawn while the store is locked
    own_pls: Vec<(String, String)>,
    /// scroll-area salt of the table under the next page header (collapse on scroll)
    hdr_salt: Option<String>,
    mini_anim: Option<extras::MiniAnim>,
    /// "this computer" was picked while Soloist was logged out: transfer once it is back
    here_pending: Option<Instant>,
    /// Soloist connected but not logged in since…
    sol_bad_since: Option<Instant>,
    sol_auto_restarted: bool,
    /// window size to return to when leaving the mini player
    mini_restore: Option<Vec2>,
    /// distinct colours of the current cover (colour picker)
    cover_palette: Vec<[f32; 3]>,
    /// local custom order of Liked Songs (uris)
    liked_order: Vec<String>,
    /// middle-click autoscroll: (anchor, started, dragged while held)
    autoscroll: Option<(Pos2, Instant, bool)>,
    np_layout_art: Rect,
    mixes: Arc<mixes::Mixes>,
    genre: genre_mix::GenreMix,
    /// "Yeni çıkanlar" from followed artists
    new_rel: new_releases::NewReleases,
    mixes_started: bool,
    /// liked page: show the "added" column; mood chip filter
    show_added: bool,
    liked_chip: u8,
    feats: (Instant, std::collections::HashMap<String, dj::Feat>),
    /// official YouTube IFrame player (WebView2 only while a video is loaded)
    yt: ytplayer::YtPlayer,
    ytd: yt_ui::YtDrive,
    /// rect of the open popup menu (the YouTube player must not be under it)
    pop_rect: Rect,
}

impl App {
    fn new(cc: &eframe::CreationContext<'_>) -> App {
        install_fonts(&cc.egui_ctx);
        let gl = cc.gl.as_ref().expect("glow");
        let g = glass::Gl::new(gl).unwrap_or_else(|e| panic!("shader: {e}"));
        let engine = soloist::start(cc.egui_ctx.clone());
        let api_for_pods = Api::new(cc.egui_ctx.clone());
        let analyzer = {
            let a = audio::Analyzer::start();
            a.set_device(settings::Settings::load().audio_device);
            Arc::new(a)
        };
        let router = router::Router::new(api_for_pods.clone(), engine.clone());
        let dj = dj::Dj::start(engine.clone(), analyzer.clone());
        router.attach(dj.clone(), cc.egui_ctx.clone());
        {
            let eng = engine.clone();
            let rt = router.clone();
            let ctx = cc.egui_ctx.clone();
            std::thread::spawn(move || {
                let tray = tray::Tray::start(ctx.clone());
                let mut last_tip = String::new();
                let mut bg_since: Option<Instant> = None;
                let mut last_trim: Option<Instant> = None;
                loop {
                    std::thread::sleep(Duration::from_millis(120));
                    // Most of the RAM is the GPU driver's one-off load. While the
                    // window is not in front, hand unused pages back to Windows
                    // (they page back in quickly when needed).
                    if !own_window_foreground() {
                        let since = *bg_since.get_or_insert_with(Instant::now);
                        if since.elapsed() > Duration::from_secs(5) && last_trim.is_none_or(|t| t.elapsed() > Duration::from_secs(60)) {
                            trim_working_set();
                            last_trim = Some(Instant::now());
                        }
                    } else {
                        bg_since = None;
                        last_trim = None;
                    }
                    if QUIT.load(std::sync::atomic::Ordering::Relaxed) {
                        break;
                    }
                    let (playing, tip) = {
                        let s = eng.state.lock().unwrap();
                        (s.playing(), s.track.as_ref().map(|t| format!("{} — {}", t.name, t.artists)).unwrap_or_default())
                    };
                    if tip != last_tip {
                        tray.set_tooltip(&tip);
                        last_tip = tip;
                    }
                    tray.set_playing(playing);
                    for e in tray.poll() {
                        match e {
                            tray::TrayEvent::Toggle => rt.toggle(playing),
                            tray::TrayEvent::Next => rt.next(),
                            tray::TrayEvent::Prev => rt.prev(),
                            tray::TrayEvent::Show => {
                                tray::show_window();
                                ctx.request_repaint();
                            }
                            tray::TrayEvent::Quit => {
                                QUIT.store(true, std::sync::atomic::Ordering::Relaxed);
                                tray::show_window();
                                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                                ctx.request_repaint();
                            }
                        }
                    }
                }
                drop(tray);
            });
        }
        App {
            engine: engine.clone(),
            router: router.clone(),
            api: api_for_pods.clone(),
            images: images::Images::new(cc.egui_ctx.clone()),
            gl: Arc::new(Mutex::new(g)),
            upload: Arc::new(Mutex::new(None)),
            cover_slot: Arc::new(Mutex::new(None)),
            cover_url: String::new(),
            has_cover: false,
            accent: settings::Settings::load().accent.unwrap_or([0.75, 0.35, 0.65]),
            t0: Instant::now(),
            seek_drag: None,
            vol_drag: None,
            last_vol_send: Instant::now(),
            view: View::Home,
            back: Vec::new(),
            lib_tab: 0,
            search_text: String::new(),
            search_due: None,
            searched: String::new(),
            toast_at: None,
            acts: Vec::new(),
            palette: extras::Palette::default(),
            mini: false,
            ctx: cc.egui_ctx.clone(),
            titlebar_done: false,
            titlebar_tries: 0,
            seen: views::load_seen(),
            seen_dirty: None,
            pop: None,
            dialog: None,
            sleep: None,
            jam_link: String::new(),
            table_filter: String::new(),
            table_sort: 0,
            smtc: smtc::Smtc::start(cc.egui_ctx.clone()),
            discord: discord::Discord::start(),
            lyrics: lyrics::Lyrics::new(cc.egui_ctx.clone()),
            show_lyrics: false,
            accent_fade: None,
            bar_art: Rect::NOTHING,
            np_from: None,
            live: true,
            soloist_ok: soloist::installed(),
            soloist_checked: Instant::now(),
            setup_key: String::new(),
            setup_client: String::new(),
            setup_msg: String::new(),
            settings: settings::Settings::load(),
            fade: None,
            drag_row: None,
            drag_to: None,
            lyrics_full: false,
            started_hidden: false,
            analyzer: analyzer.clone(),
            dj,
            analyzer_on: false,
            levels: audio::Levels::default(),
            out_devices: Vec::new(),
            sys_vol: 0.5,
            sys_vol_at: Instant::now() - Duration::from_secs(10),
            podcasts: Arc::new(podcasts::Podcasts::new(api_for_pods.clone(), cc.egui_ctx.clone())),
            lastfm: lastfm::LastFm::start(),
            lfm_key: String::new(),
            lfm_secret: String::new(),
            stats: Some(stats::Stats::new(cc.egui_ctx.clone())),
            menu_accent: [-1.0; 3],
            out_loaded: false,
            out_open: false,
            setup_tick: Instant::now(),
            setup_zip: None,
            setup_clip: None,
            np_leave: None,
            np_alpha: 1.0,
            lyr_t: 0.0,
            logo_tex: None,
            own_pls: Vec::new(),
            hdr_salt: None,
            mini_anim: None,
            here_pending: None,
            sol_bad_since: None,
            sol_auto_restarted: false,
            mini_restore: None,
            cover_palette: Vec::new(),
            liked_order: std::fs::read_to_string(views::liked_order_path()).ok().and_then(|s| serde_json::from_str::<Vec<String>>(&s).ok()).unwrap_or_default(),
            autoscroll: None,
            np_layout_art: Rect::NOTHING,
            mixes: Arc::new(mixes::Mixes::new(api_for_pods.clone(), router, cc.egui_ctx.clone())),
            mixes_started: false,
            genre: genre_mix::GenreMix::new(api_for_pods.clone(), cc.egui_ctx.clone()),
            new_rel: new_releases::NewReleases::new(api_for_pods.clone(), cc.egui_ctx.clone()),
            show_added: false,
            liked_chip: 0,
            feats: (Instant::now() - Duration::from_secs(3600), std::collections::HashMap::new()),
            yt: ytplayer::YtPlayer::new(),
            ytd: yt_ui::YtDrive::default(),
            pop_rect: Rect::NOTHING,
            soloist_days: {
                let slot = Arc::new(Mutex::new(None));
                let s2 = slot.clone();
                std::thread::spawn(move || *s2.lock().unwrap() = extras::soloist_days_left());
                slot
            },
        }
    }

    fn go(&mut self, v: View) {
        if v == View::Now && self.view != View::Now && self.bar_art.is_positive() {
            self.np_from = Some((self.bar_art, Instant::now()));
        }
        if v != self.view {
            self.table_filter.clear();
            self.table_sort = 0;
            if let View::Open(k, id) = &v {
                self.api.open(*k, id);
            }
            let old = std::mem::replace(&mut self.view, v);
            if old != View::Now {
                self.back.push(old);
                if self.back.len() > 50 {
                    self.back.remove(0);
                }
            }
        }
    }

    fn run_acts(&mut self) {
        for a in std::mem::take(&mut self.acts) {
            let Some(a) = self.mood_intercept(a) else { continue };
            match a {
                Act::Go(v) => self.go(v),
                Act::PlayCtx(c, o) => self.router.play_context(c, o),
                Act::PlayUris(u, i) => self.router.play_uris(u, i),
                Act::Queue(u) => self.router.enqueue_uri(u),
                Act::Login => self.api.login(),
                Act::Like(row, on) => self.api.set_liked(row, on),
                Act::AddTo(id, name, uri) => self.api.add_to_playlist(id, name, uri),
                Act::RemoveFrom(id, uri) => self.api.remove_from_playlist(id, uri),
                Act::Saved(uri, on) => self.api.set_saved(uri, on),
                Act::CheckSaved(uri) => self.api.check_saved(uri),
                Act::Copy(s) => {
                    self.ctx.copy_text(s);
                    self.api.toast("Bağlantı kopyalandı".into());
                }
                Act::Pop(p) => self.open_pop(p),
                Act::Dialog(d) => self.dialog = Some(d),
                Act::Reorder(id, from, to) if id == "__liked" => {
                    let mut rows = views::order_liked(&self.api.store.lock().unwrap().liked, &self.liked_order);
                    if from < rows.len() && to <= rows.len() {
                        let t = rows.remove(from);
                        let at = if to > from { to - 1 } else { to };
                        rows.insert(at.min(rows.len()), t);
                    }
                    let first = self.liked_order.is_empty();
                    self.liked_order = rows.into_iter().map(|t| t.uri).collect();
                    let _ = std::fs::write(views::liked_order_path(), serde_json::Value::from(self.liked_order.clone()).to_string());
                    if first {
                        self.api.toast("Sıra bu uygulamada kaydedildi (Spotify Beğenilenler'de sıralamaya izin vermiyor)".into());
                    }
                }
                Act::Reorder(id, from, to) => self.api.reorder(id, from, to),
                Act::ArtistMix(id, name) => self.api.artist_mix(id, name),
                Act::Mix(k) => self.mixes.play(k),
                Act::QueueAll(kind, id) => {
                    let (api, router) = (self.api.clone(), self.router.clone());
                    std::thread::spawn(move || match api.track_uris(kind, &id) {
                        Ok(uris) => {
                            let n = uris.len().min(80);
                            for u in uris.into_iter().take(80) {
                                router.enqueue_uri(u);
                            }
                            api.toast(format!("{n} şarkı sıraya eklendi"));
                        }
                        Err(e) => api.toast(format!("Sıraya eklenemedi: {e}")),
                    });
                }
                Act::CopyInto(kind, src, dst, name) => self.api.copy_into(kind, src, dst, name),
                Act::YtFallback(row) => self.yt_fallback(&row),
                Act::Mood(_) => {}
                Act::SetPublic(id, on) => self.api.set_public(id, on),
                Act::Pin(id) => {
                    if let Some(i) = self.settings.pinned.iter().position(|p| *p == id) {
                        self.settings.pinned.remove(i);
                        self.api.toast("Sabitleme kaldırıldı".into());
                    } else {
                        self.settings.pinned.insert(0, id);
                        self.api.toast("Liste en üste sabitlendi".into());
                    }
                    self.settings.save();
                }
            }
        }
    }

    fn toggle_play(&mut self, st: &soloist::State) {
        if self.yt_now().is_some() {
            self.yt_toggle();
        } else if st.playing() {
            self.engine.cmd("pause");
        } else if st.is_active {
            self.engine.cmd("play");
        } else if self.api.store.lock().unwrap().logged_in {
            // Web API transfer: lands on Soloist and keeps playing
            self.api.transfer_here();
        } else {
            self.engine.play_here();
        }
    }

    /// Windows-style middle-click autoscroll: feeds scroll delta every frame
    /// proportional to the distance from the anchor.
    fn tick_autoscroll(&mut self, ctx: &egui::Context) {
        let (mid_pressed, mid_down, mid_released, any_click, pos, dt) = ctx.input(|i| {
            (
                i.pointer.button_pressed(egui::PointerButton::Middle),
                i.pointer.button_down(egui::PointerButton::Middle),
                i.pointer.button_released(egui::PointerButton::Middle),
                i.pointer.button_pressed(egui::PointerButton::Primary) || i.pointer.button_pressed(egui::PointerButton::Secondary) || i.key_pressed(Key::Escape),
                i.pointer.hover_pos(),
                i.stable_dt.clamp(0.001, 0.05),
            )
        });
        match self.autoscroll {
            None => {
                if mid_pressed {
                    if let Some(p) = pos {
                        self.autoscroll = Some((p, Instant::now(), false));
                    }
                }
            }
            Some((anchor, t0, dragged)) => {
                let p = pos.unwrap_or(anchor);
                let dy = p.y - anchor.y;
                let moved = dragged || (mid_down && dy.abs() > 14.0);
                self.autoscroll = Some((anchor, t0, moved));
                let stop = any_click || (mid_pressed && t0.elapsed() > Duration::from_millis(150)) || (mid_released && moved && t0.elapsed() > Duration::from_millis(250));
                if stop {
                    self.autoscroll = None;
                    return;
                }
                let dead = 12.0;
                if dy.abs() > dead {
                    let v = (dy.abs() - dead) * 7.0 * dt; // points per frame, grows with distance
                    ctx.input_mut(|i| i.smooth_scroll_delta.y -= v * dy.signum());
                }
                // anchor marker
                let painter = ctx.layer_painter(egui::LayerId::new(egui::Order::Tooltip, egui::Id::new("autoscroll")));
                painter.circle_filled(anchor, 15.0, Color32::from_black_alpha(150));
                painter.circle_stroke(anchor, 15.0, egui::Stroke::new(1.5, Color32::from_white_alpha(200)));
                painter.circle_filled(anchor, 2.5, WHITE);
                painter.text(anchor - Vec2::new(0.0, 8.0), Align2::CENTER_CENTER, "▲", f_reg(8.0), WHITE);
                painter.text(anchor + Vec2::new(0.0, 8.0), Align2::CENTER_CENTER, "▼", f_reg(8.0), WHITE);
                ctx.set_cursor_icon(if dy < -dead { egui::CursorIcon::ResizeNorth } else if dy > dead { egui::CursorIcon::ResizeSouth } else { egui::CursorIcon::AllScroll });
                ctx.request_repaint();
            }
        }
    }

    /// The app logo (embedded 128×128 RGBA).
    pub fn logo(&mut self, ui: &egui::Ui, r: Rect) {
        let tex = self.logo_tex.get_or_insert_with(|| {
            let img = egui::ColorImage::from_rgba_unmultiplied([128, 128], include_bytes!("../logo128.rgba"));
            ui.ctx().load_texture("app-logo", img, egui::TextureOptions::LINEAR)
        });
        egui::Image::new((tex.id(), r.size())).paint_at(ui, r);
    }

    /// Artwork that floats: a shadow tinted with its own colours, then the image.
    pub fn img_lift(&mut self, ui: &egui::Ui, url: &str, rect: Rect, r: f32, strength: f32) {
        let need = (rect.width().max(rect.height()) * ui.ctx().pixels_per_point()).ceil() as u32;
        let px = [64u32, 96, 128, 192, 256, 384, 512, 640].into_iter().find(|b| *b >= need).unwrap_or(640);
        if let Some(t) = self.images.tint(url, px) {
            tinted_shadow(ui.painter(), rect, r, t, strength);
        }
        self.img(ui, url, px, rect, r);
    }

    /// Image painted into `rect` with rounded corners, placeholder until loaded.
    pub fn img(&mut self, ui: &egui::Ui, url: &str, _px: u32, rect: Rect, r: f32) {
        // decode at the real on-screen pixel size (DPI aware), bucketed so
        // the cache is shared between similar sizes
        let need = (rect.width().max(rect.height()) * ui.ctx().pixels_per_point()).ceil() as u32;
        let px = [64u32, 96, 128, 192, 256, 384, 512, 640].into_iter().find(|b| *b >= need).unwrap_or(640);
        match self.images.get(url, px) {
            Some(id) => {
                egui::Image::new((id, rect.size())).corner_radius(r).paint_at(ui, rect);
            }
            None => {
                ui.painter().rect_filled(rect, r, Color32::from_white_alpha(16));
                ui.painter().text(rect.center(), Align2::CENTER_CENTER, I_MUSIC, f_icon(rect.width() * 0.3), Color32::from_white_alpha(70));
            }
        }
    }
}

impl eframe::App for App {
    /// Ctrl+V: eframe is built without clipboard support, so turn the key
    /// press into a paste event from the Win32 clipboard.
    fn raw_input_hook(&mut self, _ctx: &egui::Context, raw: &mut egui::RawInput) {
        let ctrl_v = raw.events.iter().any(|e| matches!(e, egui::Event::Key { key: Key::V, pressed: true, modifiers, .. } if modifiers.command));
        let has_paste = raw.events.iter().any(|e| matches!(e, egui::Event::Paste(_)));
        if ctrl_v && !has_paste {
            if let Some(t) = settings_page::clipboard_text().filter(|t| !t.is_empty()) {
                raw.events.push(egui::Event::Paste(t.replace(['\r', '\n'], " ")));
            }
        }
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        QUIT.store(true, std::sync::atomic::Ordering::Relaxed);
        self.yt.destroy();
        if let Some(s) = self.stats.as_mut() {
            s.flush();
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        unsafe {
            windows_sys::Win32::Graphics::Dwm::DwmFlush();
        }
        self.images.poll(&ctx);
        self.own_pls = self.api.store.lock().unwrap().playlists.iter().filter(|c| c.owned).map(|c| (c.id.clone(), c.name.clone())).collect();
        self.tick_autoscroll(&ctx);
        let (focused, minimized) = ctx.input(|i| (i.viewport().focused.unwrap_or(true), i.viewport().minimized.unwrap_or(false)));
        self.live = focused && !minimized;
        if self.soloist_checked.elapsed() > Duration::from_secs(3) {
            self.soloist_checked = Instant::now();
            self.soloist_ok = soloist::installed();
        }
        let real = self.engine.state.lock().unwrap().clone();
        // follow Soloist (phone skips, shuffle, Next up); no-op unless it reported something
        self.router.sync(&real);
        // YouTube engine: commands, events, hand-overs (idle without a video)
        self.yt_frame(&ctx, frame, &real);
        // what the UI shows: Soloist's state, or the YouTube track while it is current
        let yt_now = self.yt_now();
        let disp = self.display_state(&real, yt_now.as_ref());
        let st: &soloist::State = disp.as_ref().unwrap_or(&real);

        // album art → ambient background + accent
        let want = st.track.as_ref().map(|t| t.cover_large.clone()).unwrap_or_default();
        if !want.is_empty() && want != self.cover_url {
            self.cover_url = want.clone();
            cover::load(want, self.cover_slot.clone(), ctx.clone());
        }
        if let Some(c) = self.cover_slot.lock().unwrap().take() {
            if c.url == self.cover_url {
                self.cover_palette = c.palette.clone();
                let target = self.settings.accent.unwrap_or(c.accent);
                if target != self.accent {
                    self.accent_fade = Some((self.accent, target, Instant::now()));
                }
                self.has_cover = true;
                *self.upload.lock().unwrap() = Some(glass::Upload { w: c.w, h: c.h, rgba: c.rgba });
            }
        }

        if let Some((a, b, t0)) = self.accent_fade {
            let k = (t0.elapsed().as_secs_f32() / 1.2).min(1.0);
            let e = k * k * (3.0 - 2.0 * k);
            self.accent = [a[0] + (b[0] - a[0]) * e, a[1] + (b[1] - a[1]) * e, a[2] + (b[2] - a[2]) * e];
            if k >= 1.0 {
                self.accent_fade = None;
            } else {
                ctx.request_repaint();
            }
        }

        if ctx.input(|i| i.viewport().close_requested()) && self.settings.close_to_tray && !QUIT.load(std::sync::atomic::Ordering::Relaxed) {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.yt_window_hidden();
            tray::hide_window();
        }
        if !self.started_hidden && self.titlebar_done {
            self.started_hidden = true;
            if tray::started_with_tray_flag() {
                self.yt_window_hidden();
                tray::hide_window();
            }
        }

        // context menus follow the album tint, like the glass popups
        if (0..3).any(|i| (self.accent[i] - self.menu_accent[i]).abs() > 0.02) {
            self.menu_accent = self.accent;
            let a = self.accent;
            let fill = panel_tint(a, 70);
            let hover = Color32::from_rgba_unmultiplied((a[0] * 255.0) as u8, (a[1] * 255.0) as u8, (a[2] * 255.0) as u8, 70);
            ctx.all_styles_mut(|s| {
                s.visuals.window_fill = fill;
                s.visuals.window_stroke = egui::Stroke::new(1.0, Color32::from_white_alpha(52));
                s.visuals.popup_shadow = egui::epaint::Shadow::NONE;
                s.visuals.widgets.hovered.weak_bg_fill = hover;
                s.visuals.widgets.open.weak_bg_fill = hover;
                s.visuals.widgets.active.weak_bg_fill = hover.gamma_multiply(1.4);
                s.visuals.widgets.noninteractive.bg_stroke = egui::Stroke::new(1.0, Color32::from_white_alpha(30));
            });
        }

        // a few attempts only: the window may not exist on the first frames
        if !self.titlebar_done && self.titlebar_tries < 120 {
            self.titlebar_tries += 1;
            self.titlebar_done = extras::dark_titlebar();
        }
        // command palette: Ctrl+K toggles, Esc closes (even while typing in it)
        if ctx.input(|i| i.modifiers.ctrl && i.key_pressed(Key::K)) && !self.mini {
            let open = !self.palette.open;
            self.palette = extras::Palette { open, ..Default::default() };
        }
        let palette_esc = self.palette.open && ctx.input(|i| i.key_pressed(Key::Escape));
        if palette_esc {
            self.palette = extras::Palette::default();
        }
        self.collect_seen(&real);
        spotify_pins::tick(self, &real);

        // Windows media overlay / media keys and Discord presence
        match &st.track {
            Some(t) => {
                self.smtc.update(&t.name, &t.artists, &t.album, &t.cover_large, st.playing(), true);
                self.discord.update(&t.uri, &t.name, &t.artists, &t.album, &t.cover_large, st.playing(), st.position_ms(), t.duration_ms);
            }
            None => {
                self.smtc.update("", "", "", "", false, false);
                self.discord.update("", "", "", "", "", false, 0.0, 0.0);
            }
        }
        for c in self.smtc.poll() {
            match c {
                smtc::MediaCmd::Play if !st.playing() => self.toggle_play(st),
                smtc::MediaCmd::Pause if st.playing() => self.pause_current(),
                smtc::MediaCmd::Toggle => self.toggle_play(st),
                smtc::MediaCmd::Next => self.router.next(),
                smtc::MediaCmd::Prev => self.router.prev(),
                _ => {}
            }
        }

        // keyboard (only when no text field has focus)
        // Soloist recovery: a session lost at start-up (bad network) is not retried by
        // Soloist itself; restart it once, and finish a pending "play here"
        if st.connected && !st.logged_in {
            let since = *self.sol_bad_since.get_or_insert_with(Instant::now);
            if !self.sol_auto_restarted && since.elapsed() > Duration::from_secs(20) {
                self.sol_auto_restarted = true;
                self.sol_bad_since = None;
                soloist::restart();
            }
            ctx.request_repaint_after(Duration::from_secs(2));
        } else if st.logged_in {
            self.sol_bad_since = None;
            self.sol_auto_restarted = false;
        }
        if let Some(t) = self.here_pending {
            if st.logged_in && t.elapsed() > Duration::from_secs(2) {
                self.here_pending = None;
                self.api.transfer_here();
            } else if t.elapsed() > Duration::from_secs(30) {
                self.here_pending = None;
                self.api.toast("Soloist Spotify'a bağlanamadı: internet bağlantını kontrol et ya da telefondan bu bilgisayarı seç".into());
            } else {
                ctx.request_repaint_after(Duration::from_millis(500));
            }
        }
        self.tick_sleep(st);
        // what stats and Last.fm record: a video as its parsed artist/title
        let yt_listen = yt_now.as_ref().zip(disp.as_ref()).map(|(t, d)| App::yt_listen(d, t));
        let listen = yt_listen.as_ref().unwrap_or(&real);
        if let Some(s) = self.stats.as_mut() {
            s.tick(listen);
        }
        if !self.mixes_started && self.api.store.lock().unwrap().logged_in {
            self.mixes_started = true;
            self.mixes.prefetch();
        }
        self.mixes.tick_endless(&real, &self.router);
        self.new_rel.tick();
        let viz = self.settings.visualizer && self.live && !self.mini;
        self.dj.set_options(self.settings.fade, self.settings.level, self.settings.analyze, viz);
        dj::set_crossfade(self.settings.xfade);
        // (Soloist only: YouTube's audio is not analysed)
        self.analyzer_on = viz && real.playing() && yt_now.is_none();
        self.levels = if self.analyzer_on { self.analyzer.levels() } else { audio::Levels::default() };
        if self.settings.bitperfect && self.live && self.vol_drag.is_none() && self.sys_vol_at.elapsed() > Duration::from_secs(1) {
            self.sys_vol_at = Instant::now();
            if let Some(v) = audio::get_volume(self.settings.audio_device.as_deref()) {
                self.sys_vol = v;
            }
        }
        match &listen.track {
            Some(t) => self.lastfm.update(&t.uri, &t.name, &t.artists, &t.album, t.duration_ms, listen.playing(), listen.position_ms()),
            None => self.lastfm.update("", "", "", "", 0.0, false, 0.0),
        }
        let modal = self.pop.is_some() || self.dialog.is_some();
        if ctx.input(|i| i.modifiers.alt && i.modifiers.shift && i.key_pressed(Key::B)) {
            if let Some(row) = st.current_row.clone() {
                let liked = self.api.store.lock().unwrap().liked_set.contains(&row.uri);
                self.acts.push(Act::Like(row, !liked));
            } else if let Some(t) = self.yt_now() {
                let liked = local_lists::is_liked(&t.id);
                self.acts.push(Act::Like(local_lists::row_of(&t), !liked));
            }
        }
        if !ctx.egui_wants_keyboard_input() && !palette_esc && !self.palette.open && !modal {
            if ctx.input(|i| i.key_pressed(Key::Space)) {
                self.toggle_play(st);
            }
            if ctx.input(|i| i.modifiers.ctrl && i.key_pressed(Key::ArrowRight)) {
                self.router.next();
            }
            if ctx.input(|i| i.modifiers.ctrl && i.key_pressed(Key::ArrowLeft)) {
                self.router.prev();
            }
            if ctx.input(|i| i.key_pressed(Key::Escape) || (i.modifiers.alt && i.key_pressed(Key::ArrowLeft))) {
                if self.view == View::Now {
                    if self.np_leave.is_none() {
                        self.np_leave = Some(Instant::now());
                    }
                } else if let Some(v) = self.back.pop() {
                    self.view = v;
                }
            }
        }

        let mini_alpha = self.tick_mini_anim();
        if mini_alpha < 1.0 {
            ui.set_opacity(mini_alpha);
        }
        let rect = ui.max_rect();
        let m = 12.0;
        let np = self.view == View::Now;

        // ---- layout + glass shapes
        let mini_rects = self.mini.then(|| if yt_now.is_some() { App::mini_layout_yt(rect) } else { App::mini_layout(rect) });
        let (boxes, rads, art, queue, bar, side, main) = if let Some((art, card)) = mini_rects {
            (vec![[card.center().x, card.center().y, card.width() / 2.0, card.height() / 2.0]], vec![18.0], art, None, card, Rect::NOTHING, Rect::NOTHING)
        } else if np {
            let queue = (rect.width() >= 1080.0).then(|| Rect::from_min_max(Pos2::new(rect.right() - 24.0 - 330.0, rect.top() + 52.0), Pos2::new(rect.right() - 24.0, rect.bottom() - 24.0)));
            let ca = Rect::from_min_max(rect.min, Pos2::new(queue.map_or(rect.right(), |q| q.left()), rect.bottom()));
            let bar = Rect::from_center_size(Pos2::new(ca.center().x, ca.bottom() - 28.0 - 54.0), Vec2::new((ca.width() - 96.0).min(780.0), 108.0));
            let avail_h = bar.top() - ca.top() - 110.0;
            let size = avail_h.min(ca.width() * 0.44).max(140.0);
            let mut art = Rect::from_min_size(Pos2::new(ca.left() + 64.0, ca.top() + 72.0 + (avail_h - size) / 2.0), Vec2::splat(size));
            let smooth = |a: f32, b: f32, x: f32| {
                let t = ((x - a) / (b - a)).clamp(0.0, 1.0);
                t * t * (3.0 - 2.0 * t)
            };
            // cover ↔ full-screen lyrics morph
            let lt = ctx.animate_bool_with_time(egui::Id::new("lyrics-full-anim"), self.lyrics_full, 0.38);
            self.lyr_t = lt;
            let small = Rect::from_min_size(Pos2::new(ca.left() + 64.0, ca.top() + 66.0), Vec2::splat(112.0));
            let big = art;
            if lt > 0.0 {
                let e = smooth(0.0, 1.0, lt);
                art = Rect::from_min_max(big.min.lerp(small.min, e), big.max.lerp(small.max, e));
            }
            // text and buttons are laid out from the resting cover of the side we fade into
            self.np_layout_art = if lt >= 0.5 { small } else { big };
            // away = 0 at rest, 1 fully gone (content faded, glass off-screen, cover in the bar)
            let mut away = 0.0f32;
            let mut cover_k = 0.0f32;
            if let Some(t0) = self.np_leave {
                let k = (t0.elapsed().as_secs_f32() / 0.46).min(1.0);
                away = smooth(0.0, 0.55, k);
                cover_k = smooth(0.1, 1.0, k);
                if k >= 1.0 {
                    self.np_leave = None;
                    self.view = self.back.pop().unwrap_or(View::Home);
                }
                ctx.request_repaint();
            }
            if let Some((_, t0)) = self.np_from {
                let k = (t0.elapsed().as_secs_f32() / 0.5).min(1.0);
                away = 1.0 - smooth(0.4, 1.0, k);
                cover_k = 1.0 - smooth(0.0, 0.85, k);
                if k >= 1.0 {
                    self.np_from = None;
                } else {
                    ctx.request_repaint();
                }
            }
            let from = self.np_from.map(|f| f.0).unwrap_or(self.bar_art);
            if cover_k > 0.0 && from.is_positive() {
                art = Rect::from_min_max(art.min.lerp(from.min, cover_k), art.max.lerp(from.max, cover_k));
            }
            self.np_alpha = 1.0 - away;
            let bar = bar.translate(Vec2::new(0.0, away * (bar.height() + 60.0)));
            let queue = queue.map(|q| q.translate(Vec2::new(away * (q.width() + 40.0), 0.0)));
            let mut b = vec![[bar.center().x, bar.center().y, bar.width() / 2.0, bar.height() / 2.0]];
            let mut r = vec![22.0];
            if let Some(q) = queue {
                b.push([q.center().x, q.center().y, q.width() / 2.0, q.height() / 2.0]);
                r.push(20.0);
            }
            (b, r, art, queue, bar, Rect::NOTHING, Rect::NOTHING)
        } else {
            let bar = Rect::from_min_max(Pos2::new(rect.left() + m, rect.bottom() - m - 92.0), Pos2::new(rect.right() - m, rect.bottom() - m));
            let side = Rect::from_min_max(Pos2::new(rect.left() + m, rect.top() + m), Pos2::new(rect.left() + m + 276.0, bar.top() - m));
            let main = Rect::from_min_max(Pos2::new(side.right() + 28.0, rect.top() + m), Pos2::new(rect.right() - 28.0, bar.top() - m));
            let b = vec![[bar.center().x, bar.center().y, bar.width() / 2.0, bar.height() / 2.0]];
            (b, vec![18.0], Rect::from_min_size(Pos2::ZERO, Vec2::ZERO), None, bar, side, main)
        };
        let pal_items = if self.palette.open && !self.mini { self.palette_items() } else { Vec::new() };
        let pal_rect = self.palette_rect(rect, pal_items.len());
        // the large video replaces the cover: no cover under it
        let glass_art = if np && yt_now.is_some() && self.settings.yt_video_large { Rect::from_min_size(Pos2::ZERO, Vec2::ZERO) } else { art };
        let frame = glass::Frame {
            boxes,
            rads,
            art: [glass_art.left(), glass_art.top(), glass_art.width(), glass_art.height()],
            art_r: 18.0,
            accent: self.accent,
            base: [0.07, 0.07, 0.075],
            mouse: ctx.input(|i| i.pointer.hover_pos()),
            time: self.t0.elapsed().as_secs_f32(),
            glass_only: false,
            fixed_tint: self.settings.accent.is_some(),
            art_alpha: mini_alpha,
            glass_alpha: mini_alpha,
        };
        *GLASS.lock().unwrap() = Some(GlassCtx { gl: self.gl.clone(), frame: frame.clone(), screen: rect });
        let gl = self.gl.clone();
        let upload = self.upload.clone();
        let cb = egui_glow::CallbackFn::new(move |info, painter| {
            let up = upload.lock().unwrap().take();
            gl.lock().unwrap().paint(painter.gl(), &info, &frame, up);
        });
        ui.painter().add(egui::PaintCallback { rect, callback: Arc::new(cb) });
        self.chrome_drag(ui, rect);

        if self.mini {
            if let Some((art, card)) = mini_rects {
                self.mini_view(ui, &st, art, card);
            }
        } else if np {
            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
            child.multiply_opacity(self.np_alpha);
            let la = if self.np_layout_art.is_positive() { self.np_layout_art } else { art };
            self.now_playing(&mut child, &st, rect, bar, queue, la);
        } else {
            self.sidebar(ui, side);
            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(main));
            child.set_clip_rect(main);
            self.page(&mut child, &st, main);
            self.player_bar(ui, &st, bar);
        }

        self.chrome_controls(ui, rect);
        if self.palette.open && !self.mini {
            self.draw_palette(ui, pal_rect, &pal_items);
        }
        if !self.mini {
            self.draw_pop(ui, &st);
            self.draw_dialog(ui);
        }

        // toast (playback errors)
        let msg = std::mem::take(&mut self.api.store.lock().unwrap().toast);
        if !msg.is_empty() {
            self.toast_at = Some((msg, Instant::now()));
        }
        if let Some((m, t)) = self.toast_at.clone() {
            const LIFE: f32 = 4.0;
            let e = t.elapsed().as_secs_f32();
            if e < LIFE {
                // glass pill: slides up in, slides down out
                let k_in = (e / 0.28).min(1.0);
                let k_out = ((LIFE - e) / 0.35).min(1.0);
                let ease = |k: f32| 1.0 - (1.0 - k).powi(3);
                let vis = ease(k_in).min(ease(k_out));
                let bad = ["edilemedi", "lamadı", "lemedi", "namadı", "alınamadı", "bulunamadı", "vermedi", "Geçersiz", "hata", "Hata"].iter().any(|w| m.contains(w));
                let accent = rgb(self.accent);
                let g = wrapped(ui, &m, f_semi(13.5), WHITE, 520.0, 2);
                let size = Vec2::new(g.size().x + 64.0, (g.size().y + 22.0).max(44.0));
                let base_y = if self.mini { rect.bottom() - 40.0 } else { bar.top() - 36.0 };
                let c = Pos2::new(rect.center().x, base_y + (1.0 - vis) * 24.0);
                let mut r = Rect::from_center_size(c, size);
                if self.yt.occludes(r) {
                    // never over the YouTube player: show it at the top instead
                    r = Rect::from_center_size(Pos2::new(rect.center().x, rect.top() + 64.0 - (1.0 - vis) * 24.0), size);
                }
                let rad = (size.y / 2.0).min(22.0);
                egui::Area::new(egui::Id::new("toast-layer")).order(egui::Order::Tooltip).fixed_pos(rect.min).interactable(false).show(&ctx, |ui| {
                    ui.set_min_size(rect.size());
                    glass_under(ui, r, rad);
                    let p = ui.painter();
                    let ic = Pos2::new(r.left() + 24.0, r.center().y);
                    if bad {
                        p.circle_filled(ic, 11.0, Color32::from_rgb(220, 70, 80));
                        p.text(ic, Align2::CENTER_CENTER, "!", f_bold(13.0), WHITE);
                    } else {
                        p.circle_filled(ic, 11.0, accent);
                        let l = 0.2126 * accent.r() as f32 + 0.7152 * accent.g() as f32 + 0.0722 * accent.b() as f32;
                        p.text(ic, Align2::CENTER_CENTER, menus::I_CHECK, f_icon(10.0), if l > 150.0 { Color32::from_rgb(16, 14, 20) } else { WHITE });
                    }
                    p.galley(Pos2::new(r.left() + 44.0, r.center().y - g.size().y / 2.0), g, WHITE.gamma_multiply(vis.max(0.2)));
                });
                ctx.request_repaint_after(if k_in < 1.0 || k_out < 1.0 { Duration::from_millis(16) } else { Duration::from_secs_f32((LIFE - 0.35 - e).max(0.016)) });
            } else {
                self.toast_at = None;
            }
        }

        if !self.mini {
            self.yt_pip(ui, rect, bar);
            self.draw_yt_offer(ui, rect, bar);
        }
        self.run_acts();
        self.yt_search_poll(&ctx);
        // after everything is drawn: place the player (or pause + hide it)
        self.yt_place(&ctx);
        if let Some(due) = self.search_due {
            if Instant::now() >= due {
                self.search_due = None;
                if self.search_text.trim() != self.searched {
                    self.searched = self.search_text.trim().to_string();
                    self.api.search(self.searched.clone());
                }
            } else {
                ctx.request_repaint_after(due - Instant::now());
            }
        }
        // repaint budget: animated only when focused; minimised = event driven only
        if minimized {
        } else if self.analyzer_on {
            ctx.request_repaint_after(Duration::from_millis(33));
        } else if st.playing() && !self.mini && self.live {
            // decorative VU + progress only: 4 fps is enough
            ctx.request_repaint_after(Duration::from_millis(250));
        } else if self.seek_drag.is_some() || self.vol_drag.is_some() {
            ctx.request_repaint_after(Duration::from_millis(250));
        } else if st.playing() {
            ctx.request_repaint_after(Duration::from_millis(if self.live { 250 } else { 1000 }));
        }
    }
}

fn main() -> eframe::Result {
    if let Some(video) = ytplayer::debug_from_env() {
        return ytplayer::run_debug(video);
    }
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Mood")
            .with_decorations(false)
            .with_inner_size([1380.0, 860.0])
            .with_min_inner_size([1040.0, 660.0])
            .with_icon(egui::IconData { rgba: extras::icon_rgba(), width: 64, height: 64 }),
        renderer: eframe::Renderer::Glow,
        ..Default::default()
    };
    eframe::run_native("Mood", options, Box::new(|cc| Ok(Box::new(App::new(cc)))))
}
