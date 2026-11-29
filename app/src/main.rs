//! Mood: a Liquid Glass Spotify client face. Audio: Spotify Soloist (official,
//! headless) over its local WebSocket API. Library/search/play-context: the
//! user's own Web API app. UI: egui + one GL shader for the glass.

#![windows_subsystem = "windows"]

mod audio;
mod cover;
mod discord;
mod dj;
mod extras;
mod glass;
mod images;
mod lastfm;
mod lyrics;
mod menus;
mod mixes;
mod podcasts;
mod settings;
mod settings_page;
mod setup;
mod smtc;
mod soloist;
mod stats;
mod tray;
mod views;
mod webapi;

use eframe::egui::{self, Align2, Color32, FontFamily, FontId, Key, Pos2, Rect, Sense, Vec2};
use eframe::egui_glow;
use serde_json::json;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use webapi::{Api, Kind};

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

pub fn f_reg(s: f32) -> FontId {
    FontId::new(s, FontFamily::Proportional)
}
pub fn f_semi(s: f32) -> FontId {
    FontId::new(s, FontFamily::Name("semibold".into()))
}
pub fn f_bold(s: f32) -> FontId {
    FontId::new(s, FontFamily::Name("bold".into()))
}
/// Editorial display serif (Sitka, falls back to Georgia).
pub fn f_serif(s: f32) -> FontId {
    FontId::new(s, FontFamily::Name("serif".into()))
}
/// Metadata: times, counts, kickers.
pub fn f_mono(s: f32) -> FontId {
    FontId::new(s, FontFamily::Name("mono".into()))
}
pub fn f_icon(s: f32) -> FontId {
    FontId::new(s, FontFamily::Name("icons".into()))
}

/// The current scene (shader + frame inputs) so popup layers can draw the
/// same Liquid Glass under themselves.
pub struct GlassCtx {
    pub gl: Arc<Mutex<glass::Gl>>,
    pub frame: glass::Frame,
    pub screen: Rect,
}
pub static GLASS: Mutex<Option<GlassCtx>> = Mutex::new(None);

/// Is the focused top-level window one of ours?
fn own_window_foreground() -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
    unsafe {
        let h = GetForegroundWindow();
        if h.is_null() {
            return false;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(h, &mut pid);
        pid == std::process::id()
    }
}

/// Ask Windows to trim this process's working set (Task Manager "Memory").
fn trim_working_set() {
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, SetProcessWorkingSetSize};
    unsafe {
        SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);
    }
}

/// Artist names drawn as separate links ("A, B"): hover underlines, click opens
/// the artist. Names without an id are plain text. Returns the clicked id.
pub fn artist_links(ui: &egui::Ui, pos: Pos2, artists: &[(String, String)], font: FontId, col: Color32, max_w: f32, salt: &str) -> Option<String> {
    let mut x = pos.x;
    let right = pos.x + max_w;
    let mut clicked = None;
    for (i, (name, id)) in artists.iter().enumerate() {
        if x >= right - 8.0 {
            break;
        }
        let text = if i + 1 < artists.len() { format!("{name},") } else { name.clone() };
        let g = wrapped(ui, &text, font.clone(), col, (right - x).max(20.0), 1);
        let rr = Rect::from_min_size(Pos2::new(x, pos.y), g.size());
        let link = !id.is_empty();
        let hovered = link && ui.rect_contains_pointer(rr);
        ui.painter().galley_with_override_text_color(rr.min, g, if hovered { WHITE } else { col });
        if hovered {
            let name_w = rr.width() - if i + 1 < artists.len() { 4.0 } else { 0.0 };
            ui.painter().line_segment([Pos2::new(rr.left(), rr.bottom() - 1.0), Pos2::new(rr.left() + name_w, rr.bottom() - 1.0)], egui::Stroke::new(1.0, WHITE));
        }
        if link && ui.interact(rr, ui.make_persistent_id(("artist-link", salt, i)), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
            clicked = Some(id.clone());
        }
        x = rr.right() + 5.0;
    }
    clicked
}

/// Paint a Liquid Glass pane for `r` on the layer of `ui` (call before the
/// layer's content).
pub fn glass_under(ui: &egui::Ui, r: Rect, rad: f32) {
    let g = GLASS.lock().unwrap();
    let Some(c) = g.as_ref() else { return };
    let mut f = c.frame.clone();
    f.boxes = vec![[r.center().x, r.center().y, r.width() / 2.0, r.height() / 2.0]];
    f.rads = vec![rad];
    f.glass_only = true;
    f.art_alpha = 1.0;
    f.glass_alpha = 1.0;
    let gl = c.gl.clone();
    let screen = c.screen;
    let cb = egui_glow::CallbackFn::new(move |info, painter| {
        gl.lock().unwrap().paint(painter.gl(), &info, &f, None);
    });
    let mut p = ui.painter().clone();
    p.set_clip_rect(screen);
    p.add(egui::PaintCallback { rect: screen, callback: Arc::new(cb) });
    p.rect_stroke(r, rad, egui::Stroke::new(1.0, Color32::from_white_alpha(30)), egui::StrokeKind::Inside);
}

/// set when the user really quits (tray "Çıkış"): close is not turned into hide
pub static QUIT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub const WHITE: Color32 = Color32::WHITE;
pub fn dim() -> Color32 {
    Color32::from_white_alpha(178)
}
pub fn faint() -> Color32 {
    Color32::from_white_alpha(120)
}

fn install_fonts(ctx: &egui::Context) {
    let mut defs = egui::FontDefinitions::default();
    let dir = std::path::Path::new(r"C:\Windows\Fonts");
    let mut load = |key: &str, file: &str| -> bool {
        match std::fs::read(dir.join(file)) {
            Ok(b) => {
                defs.font_data.insert(key.into(), Arc::new(egui::FontData::from_owned(b)));
                true
            }
            Err(_) => false,
        }
    };
    let has_segoe = load("segoe", "segoeui.ttf");
    let has_semi = load("semibold", "seguisb.ttf");
    let has_bold = load("bold", "segoeuib.ttf");
    let has_icons = load("icons", "SegoeIcons.ttf") || load("icons", "segmdl2.ttf");
    let has_serif = load("serif", "georgia.ttf");
    let has_mono = load("mono", "CascadiaMono.ttf") || load("mono", "consola.ttf");
    // fallbacks for emoji, symbols and other scripts in titles (drawn monochrome)
    let mut extra: Vec<String> = Vec::new();
    for (k, f) in [("emoji", "seguiemj.ttf"), ("symbol", "seguisym.ttf")] {
        if load(k, f) {
            extra.push(k.into());
        }
    }
    if let Some(prop) = defs.families.get_mut(&FontFamily::Proportional) {
        prop.extend(extra.iter().cloned());
    }
    let base = defs.families.get(&FontFamily::Proportional).cloned().unwrap_or_default();
    if has_segoe {
        defs.families.get_mut(&FontFamily::Proportional).unwrap().insert(0, "segoe".into());
    }
    let with = |first: Option<&str>| -> Vec<String> {
        let mut v: Vec<String> = first.into_iter().map(String::from).collect();
        if has_segoe {
            v.push("segoe".into());
        }
        v.extend(base.iter().cloned());
        v
    };
    defs.families.insert(FontFamily::Name("semibold".into()), with(has_semi.then_some("semibold")));
    defs.families.insert(FontFamily::Name("bold".into()), with(has_bold.then_some("bold")));
    defs.families.insert(FontFamily::Name("icons".into()), with(has_icons.then_some("icons")));
    defs.families.insert(FontFamily::Name("serif".into()), with(has_serif.then_some("serif")));
    defs.families.insert(FontFamily::Name("mono".into()), with(has_mono.then_some("mono")));
    ctx.set_fonts(defs);
    ctx.all_styles_mut(|s| {
        s.visuals.dark_mode = true;
        s.visuals.override_text_color = Some(WHITE);
        s.visuals.extreme_bg_color = Color32::from_black_alpha(90);
        s.visuals.selection.bg_fill = Color32::from_rgb(90, 70, 160);
        s.visuals.window_fill = Color32::from_rgb(30, 28, 38);
        s.visuals.panel_fill = Color32::TRANSPARENT;
        s.spacing.scroll.bar_width = 6.0;
        s.spacing.scroll.floating = true;
        // no visible scroll bars (wheel, touchpad and middle-click autoscroll still work)
        s.spacing.scroll.floating_allocated_width = 0.0;
        s.spacing.scroll.dormant_background_opacity = 0.0;
        s.spacing.scroll.active_background_opacity = 0.0;
        s.spacing.scroll.interact_background_opacity = 0.0;
        s.spacing.scroll.dormant_handle_opacity = 0.0;
        s.spacing.scroll.active_handle_opacity = 0.0;
        s.spacing.scroll.interact_handle_opacity = 0.0;
        // context menus / popups: dark glass panel, soft shadow, roomy rows
        s.visuals.window_fill = Color32::from_rgb(29, 28, 34);
        s.visuals.window_stroke = egui::Stroke::new(1.0, Color32::from_white_alpha(34));
        s.visuals.menu_corner_radius = egui::CornerRadius::same(14);
        s.visuals.popup_shadow = egui::epaint::Shadow { offset: [0, 10], blur: 30, spread: 0, color: Color32::from_black_alpha(130) };
        s.spacing.menu_margin = egui::Margin::same(9);
        s.spacing.button_padding = Vec2::new(12.0, 8.0);
        s.spacing.menu_width = 230.0;
        s.spacing.item_spacing.y = 1.0;
        s.visuals.widgets.noninteractive.bg_stroke = egui::Stroke::new(1.0, Color32::from_white_alpha(22));
        for w in [&mut s.visuals.widgets.inactive, &mut s.visuals.widgets.hovered, &mut s.visuals.widgets.active, &mut s.visuals.widgets.open] {
            w.corner_radius = egui::CornerRadius::same(9);
            w.bg_stroke = egui::Stroke::NONE;
            w.expansion = 0.0;
        }
        s.visuals.widgets.inactive.weak_bg_fill = Color32::TRANSPARENT;
        s.visuals.widgets.hovered.weak_bg_fill = Color32::from_white_alpha(22);
        s.visuals.widgets.active.weak_bg_fill = Color32::from_white_alpha(34);
        s.visuals.widgets.open.weak_bg_fill = Color32::from_white_alpha(22);
        s.text_styles.insert(egui::TextStyle::Button, f_semi(13.5));
    });
}

pub fn fmt_ms(ms: f64) -> String {
    let s = (ms / 1000.0).max(0.0) as u64;
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, (s / 60) % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

pub fn rgb(c: [f32; 3]) -> Color32 {
    Color32::from_rgb((c[0] * 255.0) as u8, (c[1] * 255.0) as u8, (c[2] * 255.0) as u8)
}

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
}

pub struct App {
    engine: soloist::Engine,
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
    mixes_started: bool,
    /// liked page: show the "added" column; mood chip filter
    show_added: bool,
    liked_chip: u8,
    feats: (Instant, std::collections::HashMap<String, dj::Feat>),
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
        {
            let eng = engine.clone();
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
                            tray::TrayEvent::Toggle => eng.cmd(if playing { "pause" } else { "play" }),
                            tray::TrayEvent::Next => eng.cmd("skip_next"),
                            tray::TrayEvent::Prev => eng.cmd("skip_prev"),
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
            dj: dj::Dj::start(engine.clone(), analyzer.clone()),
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
            mixes: Arc::new(mixes::Mixes::new(api_for_pods.clone(), cc.egui_ctx.clone())),
            mixes_started: false,
            show_added: false,
            liked_chip: 0,
            feats: (Instant::now() - Duration::from_secs(3600), std::collections::HashMap::new()),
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
            match a {
                Act::Go(v) => self.go(v),
                Act::PlayCtx(c, o) => self.api.play_context(c, o),
                Act::PlayUris(u, i) => self.api.play_uris(u, i),
                Act::Queue(u) => self.engine.cmd_with("add_to_queue", json!({"uri": u})),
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
                    let (api, eng) = (self.api.clone(), self.engine.clone());
                    std::thread::spawn(move || match api.track_uris(kind, &id) {
                        Ok(uris) => {
                            let n = uris.len().min(80);
                            for u in uris.into_iter().take(80) {
                                eng.cmd_with("add_to_queue", json!({"uri": u}));
                            }
                            api.toast(format!("{n} şarkı sıraya eklendi"));
                        }
                        Err(e) => api.toast(format!("Sıraya eklenemedi: {e}")),
                    });
                }
                Act::CopyInto(kind, src, dst, name) => self.api.copy_into(kind, src, dst, name),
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

    fn toggle_play(&self, st: &soloist::State) {
        if st.playing() {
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

pub fn icon_btn(ui: &mut egui::Ui, id: &str, c: Pos2, r: f32, glyph: &str, size: f32, col: Color32) -> bool {
    let rect = Rect::from_center_size(c, Vec2::splat(r * 2.0));
    let resp = ui.interact(rect, ui.make_persistent_id(("ib", id)), Sense::click());
    if resp.hovered() {
        ui.painter().circle_filled(c, r, Color32::from_white_alpha(24));
    }
    ui.painter().text(c, Align2::CENTER_CENTER, glyph, f_icon(size), col);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked()
}

/// One neutral surface colour for every floating panel (menus, popups,
/// dialogs, palette): grey for monochrome covers, a light album tint otherwise.
pub fn panel_tint(a: [f32; 3], alpha: u8) -> Color32 {
    let l = 0.2126 * a[0] + 0.7152 * a[1] + 0.0722 * a[2];
    let ch = |c: f32| (30.0 + (c - l) * 34.0 + l * 14.0).clamp(18.0, 70.0) as u8;
    Color32::from_rgba_unmultiplied(ch(a[0]), ch(a[1]), ch(a[2]), alpha)
}

/// Menu row text: icon glyph + label.
pub fn mi_text(icon: &str, label: &str) -> egui::text::LayoutJob {
    let mut j = egui::text::LayoutJob::default();
    j.append(icon, 2.0, egui::TextFormat { font_id: f_icon(14.0), color: dim(), valign: egui::Align::Center, ..Default::default() });
    j.append(label, 16.0, egui::TextFormat { font_id: f_semi(14.0), color: WHITE, valign: egui::Align::Center, ..Default::default() });
    j
}

/// Context-menu row with an icon.
pub fn mi(ui: &mut egui::Ui, icon: &str, label: &str) -> bool {
    ui.add(egui::Button::new(mi_text(icon, label)).min_size(Vec2::new(236.0, 38.0))).clicked()
}

/// Roomy rows inside a context menu / submenu.
pub fn menu_style(ui: &mut egui::Ui) {
    let s = ui.spacing_mut();
    s.interact_size.y = 38.0;
    s.button_padding = Vec2::new(14.0, 10.0);
    s.item_spacing.y = 3.0;
    ui.set_min_width(250.0);
    // egui draws the menu frame transparent; the glass goes under the items
    let id = ui.layer_id().id;
    if let Some(r) = ui.ctx().memory(|m| m.area_rect(id)) {
        glass_under(ui, r, 14.0);
    }
}

/// Small frosted play disc shown on hovered cards/tiles.
pub fn play_btn(ui: &mut egui::Ui, id: &str, c: Pos2, r: f32, _accent: Color32, playing: bool) -> bool {
    let rect = Rect::from_center_size(c, Vec2::splat(r * 2.0));
    let resp = ui.interact(rect, ui.make_persistent_id(("pb", id)), Sense::click());
    ui.painter().circle_filled(c + Vec2::new(0.0, 3.0), r + 2.0, Color32::from_black_alpha(60));
    ui.painter().circle_filled(c, if resp.hovered() { r + 1.0 } else { r }, Color32::from_white_alpha(if resp.hovered() { 250 } else { 230 }));
    ui.painter().text(c + Vec2::new(if playing { 0.0 } else { r * 0.06 }, 0.0), Align2::CENTER_CENTER, if playing { I_PAUSE } else { I_PLAY }, f_icon(r * 0.7), Color32::from_rgb(14, 12, 18));
    resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked()
}

/// Rounded pill button with icon + label (page headers).
pub fn pill_btn(ui: &mut egui::Ui, id: &str, rect: Rect, icon: &str, label: &str, fill: Option<Color32>) -> bool {
    let resp = ui.interact(rect, ui.make_persistent_id(("pill", id)), Sense::click());
    let h = resp.hovered();
    let r = rect.height() / 2.0;
    let fg = match fill {
        Some(c) => {
            ui.painter().rect_filled(rect, r, if h { c } else { c.gamma_multiply(0.92) });
            let l = 0.2126 * c.r() as f32 + 0.7152 * c.g() as f32 + 0.0722 * c.b() as f32;
            if l > 150.0 { Color32::from_rgb(14, 12, 18) } else { WHITE }
        }
        None => {
            ui.painter().rect_filled(rect, r, Color32::from_white_alpha(if h { 30 } else { 14 }));
            ui.painter().rect_stroke(rect, r, egui::Stroke::new(1.0, Color32::from_white_alpha(46)), egui::StrokeKind::Inside);
            WHITE
        }
    };
    let g = wrapped(ui, label, f_semi(14.5), fg, rect.width(), 1);
    let total = 16.0 + 8.0 + g.size().x;
    let x = rect.center().x - total / 2.0;
    ui.painter().text(Pos2::new(x + 8.0, rect.center().y), Align2::CENTER_CENTER, icon, f_icon(13.0), fg);
    ui.painter().galley(Pos2::new(x + 24.0, rect.center().y - g.size().y / 2.0), g, fg);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked()
}

/// Soft shadow under artwork, tinted with the artwork's own colour.
pub fn tinted_shadow(p: &egui::Painter, r: Rect, rad: f32, tint: Color32, strength: f32) {
    // let the soft edge spill sideways past the page clip (no hard cut at the left)
    let mut p = p.clone();
    let c = p.clip_rect();
    p.set_clip_rect(Rect::from_min_max(Pos2::new(c.left() - 24.0, c.top()), Pos2::new(c.right() + 24.0, c.bottom())));
    for k in 1..=7 {
        let k = k as f32;
        let a = ((8.0 - k) * 4.2 * strength).clamp(0.0, 255.0) as u8;
        let c = Color32::from_rgba_unmultiplied(tint.r() / 2, tint.g() / 2, tint.b() / 2, a);
        p.rect_filled(r.expand(k * 2.6).translate(Vec2::new(0.0, 5.0 + k * 1.6)), rad + k * 2.6, c);
    }
}

/// Uppercase monospaced label with tracking.
pub fn kicker(ui: &egui::Ui, text: &str, size: f32, col: Color32) -> Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::default();
    job.append(text, 0.0, egui::TextFormat { font_id: f_mono(size), color: col, extra_letter_spacing: size * 0.14, ..Default::default() });
    ui.fonts_mut(|f| f.layout_job(job))
}

/// Dot-matrix meter driven by the loopback spectrum (6 columns × 4 rows).
pub fn vu_bands(p: &egui::Painter, origin: Pos2, bands: &[f32; 32], col: Color32) {
    let (cols, rows, step) = (6usize, 4, 4.5);
    for c in 0..cols {
        let a = c * 32 / cols;
        let b = ((c + 1) * 32 / cols).max(a + 1);
        let v = bands[a..b].iter().cloned().fold(0.0f32, f32::max);
        let lvl = (v.clamp(0.0, 1.0) * rows as f32).round() as i32;
        for r in 0..rows {
            let pos = origin + Vec2::new(c as f32 * step, -(r as f32) * step);
            p.circle_filled(pos, 1.25, if r < lvl { col } else { Color32::from_white_alpha(34) });
        }
    }
}

/// Thin spectrum bars (now playing).
pub fn spectrum(p: &egui::Painter, rect: Rect, bands: &[f32; 32], col: Color32) {
    let n = bands.len() as f32;
    let gap = 3.0;
    let w = ((rect.width() - gap * (n - 1.0)) / n).max(1.0);
    for (i, b) in bands.iter().enumerate() {
        let h = (b.clamp(0.0, 1.0) * rect.height()).max(2.0);
        let x = rect.left() + i as f32 * (w + gap);
        let r = Rect::from_min_max(Pos2::new(x, rect.bottom() - h), Pos2::new(x + w, rect.bottom()));
        p.rect_filled(r, w / 2.0, col.gamma_multiply(0.55 + 0.45 * b.clamp(0.0, 1.0)));
    }
}

/// Dot-matrix level meter (idle state / fallback without loopback).
pub fn vu(p: &egui::Painter, origin: Pos2, t: f32, playing: bool, col: Color32) {
    let (cols, rows, step) = (6, 4, 4.5);
    for c in 0..cols {
        let cf = c as f32;
        let lvl = if playing {
            let v = 0.55 + 0.25 * (t * (3.1 + cf * 0.9)).sin() + 0.2 * (t * (7.3 - cf * 0.7) + cf * 1.7).sin();
            (v.clamp(0.05, 1.0) * rows as f32).round() as i32
        } else {
            1
        };
        for r in 0..rows {
            let on = r < lvl;
            let pos = origin + Vec2::new(cf * step, -(r as f32) * step);
            p.circle_filled(pos, 1.25, if on { col } else { Color32::from_white_alpha(34) });
        }
    }
}

/// Horizontal slider drawn on glass. Returns (value while dragging, released).
pub fn glass_slider(ui: &mut egui::Ui, id: &str, track: Rect, value: f32) -> (Option<f32>, bool) {
    let hit = track.expand2(Vec2::new(6.0, 10.0));
    let resp = ui.interact(hit, ui.make_persistent_id(("sl", id)), Sense::click_and_drag());
    let mut live = None;
    if resp.is_pointer_button_down_on() || resp.dragged() {
        if let Some(p) = resp.interact_pointer_pos() {
            live = Some(((p.x - track.left()) / track.width()).clamp(0.0, 1.0));
        }
    }
    let released = resp.drag_stopped() || resp.clicked();
    let v = live.unwrap_or(value).clamp(0.0, 1.0);
    let p = ui.painter();
    let h = if resp.hovered() || live.is_some() { 4.0 } else { 2.0 };
    let bar = Rect::from_center_size(track.center(), Vec2::new(track.width(), h));
    p.rect_filled(bar, h / 2.0, Color32::from_white_alpha(44));
    p.rect_filled(Rect::from_min_size(bar.min, Vec2::new(bar.width() * v, h)), h / 2.0, Color32::from_white_alpha(225));
    if resp.hovered() || live.is_some() {
        p.circle_filled(Pos2::new(bar.left() + bar.width() * v, bar.center().y), 5.0, WHITE);
    }
    if released {
        if let Some(p) = resp.interact_pointer_pos() {
            return (Some(((p.x - track.left()) / track.width()).clamp(0.0, 1.0)), true);
        }
    }
    (live, false)
}

pub fn wrapped(ui: &egui::Ui, text: &str, font: FontId, col: Color32, width: f32, rows: usize) -> Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::simple(text.to_owned(), font, col, width.max(30.0));
    job.wrap.max_rows = rows;
    job.wrap.break_anywhere = rows == 1;
    ui.fonts_mut(|f| f.layout_job(job))
}

impl App {
    fn seek_and_volume(&mut self, ui: &mut egui::Ui, st: &soloist::State, track_r: Rect, vol_track: Rect) {
        let dur = st.track.as_ref().map_or(0.0, |t| t.duration_ms);
        let pos = st.position_ms();
        let frac = if dur > 0.0 { (pos / dur) as f32 } else { 0.0 };
        let (live, released) = glass_slider(ui, "seek", track_r, self.seek_drag.unwrap_or(frac));
        if let Some(v) = live {
            self.seek_drag = Some(v);
        }
        if released {
            if let (Some(v), true) = (self.seek_drag.or(live), dur > 0.0) {
                let ms = (v as f64 * dur).round();
                self.engine.cmd_with("seek", json!({"position_ms": ms}));
                let mut s = self.engine.state.lock().unwrap();
                s.pos_ms = ms;
                s.pos_ts = soloist::now_ms();
            }
            self.seek_drag = None;
        }
        let shown = self.seek_drag.map_or(pos, |v| v as f64 * dur);
        ui.painter().text(Pos2::new(track_r.left() - 10.0, track_r.center().y), Align2::RIGHT_CENTER, fmt_ms(shown), f_mono(11.0), dim());
        ui.painter().text(Pos2::new(track_r.right() + 10.0, track_r.center().y), Align2::LEFT_CENTER, fmt_ms(dur), f_mono(11.0), dim());

        let bp = self.settings.bitperfect;
        let dev = self.settings.audio_device.clone();
        let vol = self.vol_drag.unwrap_or(if bp { self.sys_vol } else { self.dj.user_volume() as f32 / 100.0 });
        if icon_btn(ui, "mute", Pos2::new(vol_track.left() - 22.0, vol_track.center().y), 15.0, if vol <= 0.001 { I_MUTE } else { I_VOLUME }, 15.0, if bp { rgb(self.accent) } else { dim() }) {
            if bp {
                self.sys_vol = if self.sys_vol <= 0.001 { 0.4 } else { 0.0 };
                audio::set_volume(dev.as_deref(), self.sys_vol);
            } else {
                let uv = self.dj.user_volume();
                self.dj.set_user_volume(if uv == 0 { 40 } else { 0 });
            }
        }
        let (vlive, vrel) = glass_slider(ui, "vol", vol_track, vol);
        if bp {
            if let Some(v) = vlive {
                self.vol_drag = Some(v);
                self.sys_vol = v;
                audio::set_volume(dev.as_deref(), v);
            }
            if vrel {
                if let Some(v) = self.vol_drag.or(vlive) {
                    self.sys_vol = v;
                    audio::set_volume(dev.as_deref(), v);
                }
                self.vol_drag = None;
            }
            return;
        }
        if let Some(v) = vlive {
            self.vol_drag = Some(v);
            self.dj.set_user_volume((v * 100.0).round() as u8);
        }
        if vrel {
            if let Some(v) = self.vol_drag.or(vlive) {
                self.dj.set_user_volume((v * 100.0).round() as u8);
            }
            self.vol_drag = None;
        }
    }

    fn transport(&mut self, ui: &mut egui::Ui, st: &soloist::State, c: Pos2, big: bool) {
        let accent = rgb(self.accent);
        let pr = if big { 26.0 } else { 19.0 };
        let gap = if big { 76.0 } else { 52.0 };
        let rect = Rect::from_center_size(c, Vec2::splat(pr * 2.0));
        let resp = ui.interact(rect, ui.make_persistent_id(("transport-play", big)), Sense::click());
        ui.painter().circle_filled(c, if resp.hovered() { pr + 1.0 } else { pr }, WHITE);
        ui.painter().text(c + Vec2::new(if st.playing() { 0.0 } else { 1.5 }, 0.0), Align2::CENTER_CENTER, if st.playing() { I_PAUSE } else { I_PLAY }, f_icon(pr * 0.75), Color32::from_rgb(18, 16, 24));
        if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
            self.toggle_play(st);
        }
        let s = if big { 22.0 } else { 17.0 };
        if icon_btn(ui, "prev", c - Vec2::new(gap, 0.0), s, I_PREV, s, WHITE) {
            self.engine.cmd("skip_prev");
        }
        if icon_btn(ui, "next", c + Vec2::new(gap, 0.0), s, I_NEXT, s, WHITE) {
            self.engine.cmd("skip_next");
        }
        if icon_btn(ui, "shuffle", c - Vec2::new(gap * 1.95, 0.0), 16.0, I_SHUFFLE, 15.0, if st.shuffle { accent } else { dim() }) {
            self.engine.cmd_with("set_shuffle", json!({"enabled": !st.shuffle}));
        }
        let (g, col) = match st.repeat.as_str() {
            "track" => (I_REPEAT_ONE, accent),
            "context" => (I_REPEAT, accent),
            _ => (I_REPEAT, dim()),
        };
        if icon_btn(ui, "repeat", c + Vec2::new(gap * 1.95, 0.0), 16.0, g, 15.0, col) {
            self.engine.set_repeat(match st.repeat.as_str() {
                "off" => "context",
                "context" => "track",
                _ => "off",
            });
        }
    }

    /// The glass player bar shown on every library page.
    fn player_bar(&mut self, ui: &mut egui::Ui, st: &soloist::State, bar: Rect) {
        // now playing (left)
        let art = Rect::from_min_size(Pos2::new(bar.left() + 16.0, bar.center().y - 30.0), Vec2::splat(60.0));
        self.bar_art = art;
        if let Some(t) = &st.track {
            let url = if t.cover_large.is_empty() { t.cover_small.clone() } else { t.cover_large.clone() };
            self.img(ui, &url, 160, art, 10.0);
            let t_now = self.t0.elapsed().as_secs_f32();
            if self.levels.active {
                vu_bands(ui.painter(), Pos2::new(art.right() + 15.0, art.bottom() - 4.0), &self.levels.bands, rgb(self.accent).gamma_multiply(1.2));
            } else {
                vu(ui.painter(), Pos2::new(art.right() + 15.0, art.bottom() - 4.0), t_now, false, rgb(self.accent).gamma_multiply(1.2));
            }
            let tw = bar.width() * 0.28 - 110.0;
            let g = wrapped(ui, &t.name, f_semi(15.0), WHITE, tw, 1);
            let title_w = g.size().x;
            ui.painter().galley(Pos2::new(art.right() + 14.0, art.top() + 4.0), g, WHITE);
            match st.current_row.as_ref().filter(|r| r.artists.iter().any(|a| !a.1.is_empty())) {
                Some(row) => {
                    if let Some(id) = artist_links(ui, Pos2::new(art.right() + 14.0, art.top() + 25.0), &row.artists, f_reg(13.0), dim(), tw, "bar") {
                        self.acts.push(Act::Go(View::Open(Kind::Artist, id)));
                    }
                }
                None => {
                    let g = wrapped(ui, &t.artists, f_reg(13.0), dim(), tw, 1);
                    ui.painter().galley(Pos2::new(art.right() + 14.0, art.top() + 25.0), g, WHITE);
                }
            }
            let hit = Rect::from_min_max(art.min, Pos2::new(art.right() + 14.0 + tw, art.bottom()));
            if ui.interact(hit, ui.make_persistent_id("bar-now"), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                self.acts.push(Act::Go(View::Now));
            }
            if let Some(row) = st.current_row.clone() {
                let liked = self.api.store.lock().unwrap().liked_set.contains(&row.uri);
                let hp = Pos2::new(art.right() + 14.0 + title_w + 20.0, art.top() + 14.0);
                if icon_btn(ui, "bar-heart", hp, 15.0, if liked { I_HEART } else { menus::I_HEART_OUT }, 15.0, if liked { rgb(self.accent) } else { dim() }) {
                    self.acts.push(Act::Like(row, !liked));
                }
            }
        } else {
            ui.painter().rect_filled(art, 10.0, Color32::from_white_alpha(14));
            ui.painter().text(art.center(), Align2::CENTER_CENTER, I_MUSIC, f_icon(22.0), faint());
            let msg = if !st.connected { "Soloist'e bağlanılıyor…" } else { "Çalan bir şey yok" };
            ui.painter().text(Pos2::new(art.right() + 14.0, art.center().y), Align2::LEFT_CENTER, msg, f_reg(14.0), dim());
        }
        // transport + seek (centre)
        let cx = bar.center().x;
        self.transport(ui, st, Pos2::new(cx, bar.top() + 32.0), false);
        let tw = (bar.width() * 0.36).clamp(260.0, 560.0);
        let track_r = Rect::from_center_size(Pos2::new(cx, bar.bottom() - 22.0), Vec2::new(tw, 6.0));
        // right: device, now playing, volume
        let vol_track = Rect::from_min_size(Pos2::new(bar.right() - 140.0, bar.center().y - 3.0), Vec2::new(110.0, 6.0));
        self.seek_and_volume(ui, st, track_r, vol_track);
        if icon_btn(ui, "to-now", Pos2::new(vol_track.left() - 62.0, bar.center().y), 16.0, I_EXPAND, 14.0, dim()) {
            self.acts.push(Act::Go(View::Now));
        }
        if icon_btn(ui, "to-mini", Pos2::new(vol_track.left() - 96.0, bar.center().y), 16.0, I_MINI, 14.0, dim()) {
            self.set_mini(true);
        }
        let mp = Pos2::new(vol_track.left() - 130.0, bar.center().y);
        if icon_btn(ui, "bar-more", mp, 16.0, menus::I_MORE, 15.0, if self.sleep.is_some() { rgb(self.accent) } else { dim() }) {
            self.acts.push(Act::Pop(menus::Pop::More(Pos2::new(mp.x, bar.top()))));
        }
        let dvp = Pos2::new(vol_track.left() - 164.0, bar.center().y);
        if icon_btn(ui, "bar-dev", dvp, 16.0, menus::I_DEVICES, 15.0, if st.is_active { dim() } else { rgb(self.accent) }) {
            self.acts.push(Act::Pop(menus::Pop::Devices(Pos2::new(dvp.x, bar.top()))));
        }
        let dot = if st.is_active { Color32::from_rgb(80, 220, 120) } else { faint() };
        let dp = Pos2::new(vol_track.left() - 290.0, bar.center().y);
        // device name lives in the devices menu; keep only a status dot on its icon
        let _ = dp;
        ui.painter().circle_filled(dvp + Vec2::new(9.0, -8.0), 3.0, dot);
    }

    fn sidebar(&mut self, ui: &mut egui::Ui, side: Rect) {
        let accent = rgb(self.accent);
        let p = ui.painter().clone();

        let on = self.view == View::Settings;
        if icon_btn(ui, "nav-settings", Pos2::new(side.right() - 30.0, side.top() + 34.0), 16.0, menus::I_SETTINGS, 15.0, if on { WHITE } else { dim() }) {
            self.acts.push(Act::Go(View::Settings));
        }
        // account avatar → account menu
        let (img_url, uname) = {
            let s = self.api.store.lock().unwrap();
            (s.user_image.clone(), s.user_name.clone())
        };
        let av = Rect::from_center_size(Pos2::new(side.left() + 32.0, side.top() + 34.0), Vec2::splat(32.0));
        let aresp = ui.interact(av.expand(3.0), ui.make_persistent_id("nav-avatar"), Sense::click());
        if img_url.is_empty() {
            ui.painter().circle_filled(av.center(), 16.0, Color32::from_white_alpha(40));
            ui.painter().text(av.center(), Align2::CENTER_CENTER, uname.chars().next().map(|c| c.to_uppercase().to_string()).unwrap_or_default(), f_semi(13.0), WHITE);
        } else {
            self.img(ui, &img_url, 64, av, 16.0);
        }
        if aresp.hovered() || self.view == View::Profile {
            ui.painter().circle_stroke(av.center(), 17.5, egui::Stroke::new(1.5, Color32::from_white_alpha(160)));
        }
        if aresp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
            self.acts.push(Act::Pop(menus::Pop::Account(Pos2::new(av.left(), av.bottom()))));
        }
        if !uname.is_empty() {
            ui.painter().text(Pos2::new(av.right() + 10.0, av.center().y), Align2::LEFT_CENTER, &uname, f_semi(14.5), WHITE);
        }
        p.line_segment([Pos2::new(side.right() + 2.0, side.top() + 16.0), Pos2::new(side.right() + 2.0, side.bottom() - 8.0)], egui::Stroke::new(1.0, Color32::from_white_alpha(22)));

        let items: [(&str, &str, View); 5] = [(I_HOME, "Ana Sayfa", View::Home), (I_SEARCH, "Ara", View::Search), (I_LIBRARY, "Kütüphane", View::Library(self.lib_tab)), (menus::I_PEOPLE, "Jam", View::Jam), (I_LIST, "İstatistik", View::Stats)];
        let mut y = side.top() + 68.0;
        for (i, (g, label, v)) in items.into_iter().enumerate() {
            let r = Rect::from_min_size(Pos2::new(side.left() + 10.0, y), Vec2::new(side.width() - 20.0, 40.0));
            let sel = std::mem::discriminant(&self.view) == std::mem::discriminant(&v);
            let resp = ui.interact(r, ui.make_persistent_id(("nav", i)), Sense::click());
            if sel || resp.hovered() {
                p.rect_filled(r, 11.0, Color32::from_white_alpha(if sel { 34 } else { 16 }));
            }
            p.text(Pos2::new(r.left() + 18.0, r.center().y), Align2::CENTER_CENTER, g, f_icon(17.0), if sel { WHITE } else { dim() });
            p.text(Pos2::new(r.left() + 40.0, r.center().y), Align2::LEFT_CENTER, label, f_semi(15.0), if sel { WHITE } else { dim() });
            if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                self.acts.push(Act::Go(v));
            }
            y += 44.0;
        }
        y += 10.0;
        p.line_segment([Pos2::new(side.left() + 20.0, y), Pos2::new(side.right() - 20.0, y)], egui::Stroke::new(1.0, Color32::from_white_alpha(28)));
        y += 14.0;
        let g = kicker(ui, "ÇALMA LİSTELERİ", 10.5, faint());
        p.galley(Pos2::new(side.left() + 22.0, y + 8.0 - g.size().y / 2.0), g, WHITE);
        if icon_btn(ui, "new-pl", Pos2::new(side.right() - 30.0, y + 8.0), 13.0, menus::I_ADD, 12.0, dim()) {
            self.dialog = Some(menus::Dialog::Create(String::new(), false));
        }
        y += 24.0;

        let api = self.api.clone();
        let store = api.store.lock().unwrap();
        if !store.logged_in {
            let r = Rect::from_min_size(Pos2::new(side.left() + 16.0, y + 6.0), Vec2::new(side.width() - 32.0, 40.0));
            let resp = ui.interact(r, ui.make_persistent_id("login-side"), Sense::click());
            p.rect_filled(r, 20.0, if resp.hovered() { WHITE } else { Color32::from_white_alpha(230) });
            p.text(r.center(), Align2::CENTER_CENTER, if store.logging_in { "Tarayıcıda giriş bekleniyor…" } else { "Spotify ile bağlan" }, f_semi(14.0), Color32::from_rgb(16, 14, 22));
            if resp.clicked() {
                self.acts.push(Act::Login);
            }
            if let Some(e) = store.errors.get("login") {
                let g = wrapped(ui, e, f_reg(12.0), Color32::from_rgb(255, 140, 140), side.width() - 32.0, 4);
                p.galley(Pos2::new(side.left() + 16.0, y + 56.0), g, WHITE);
            }
            return;
        }
        let days = *self.soloist_days.lock().unwrap();
        let warn = days.filter(|d| *d <= 14);
        let mut list_bottom = if warn.is_some() { side.bottom() - 70.0 } else { side.bottom() - 10.0 };
        if store.need_reauth {
            let r = Rect::from_min_max(Pos2::new(side.left() + 12.0, list_bottom - 52.0), Pos2::new(side.right() - 12.0, list_bottom - 4.0));
            let resp = ui.interact(r, ui.make_persistent_id("reauth"), Sense::click());
            p.rect_filled(r, 12.0, accent.gamma_multiply(if resp.hovered() { 0.75 } else { 0.55 }));
            p.text(Pos2::new(r.left() + 14.0, r.top() + 15.0), Align2::LEFT_CENTER, "Yeni özellikler için bir kez", f_semi(12.5), WHITE);
            p.text(Pos2::new(r.left() + 14.0, r.top() + 33.0), Align2::LEFT_CENTER, "yeniden bağlan →", f_semi(12.5), WHITE);
            if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                self.acts.push(Act::Login);
            }
            list_bottom -= 58.0;
        }
        if let Some(d) = warn {
            let r = Rect::from_min_max(Pos2::new(side.left() + 12.0, side.bottom() - 62.0), Pos2::new(side.right() - 12.0, side.bottom() - 12.0));
            let resp = ui.interact(r, ui.make_persistent_id("soloist-exp"), Sense::click());
            p.rect_filled(r, 12.0, Color32::from_rgba_unmultiplied(200, 120, 40, if resp.hovered() { 120 } else { 80 }));
            p.text(Pos2::new(r.left() + 20.0, r.center().y), Align2::CENTER_CENTER, I_WARN, f_icon(15.0), WHITE);
            let msg = if d > 0 { format!("Soloist {d} gün sonra sona eriyor") } else { "Soloist süresi doldu".to_string() };
            p.text(Pos2::new(r.left() + 38.0, r.top() + 16.0), Align2::LEFT_CENTER, msg, f_semi(13.0), WHITE);
            p.text(Pos2::new(r.left() + 38.0, r.top() + 34.0), Align2::LEFT_CENTER, "Yeni sürümü indir →", f_reg(12.0), WHITE);
            if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                webapi::open_browser(extras::SOLOIST_DOWNLOADS);
            }
        }
        let list = Rect::from_min_max(Pos2::new(side.left() + 8.0, y), Pos2::new(side.right() - 8.0, list_bottom));
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(list));
        let liked_n = store.liked_total;
        let uid = store.user_id.clone();
        let mut playlists = store.playlists.clone();
        drop(store);
        let pinned = self.settings.pinned.clone();
        playlists.sort_by_key(|c| pinned.iter().position(|p| *p == c.id).unwrap_or(usize::MAX));
        let own = self.own_pls.clone();
        egui::ScrollArea::vertical().id_salt("side-list").auto_shrink([false, false]).show(&mut child, |ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            let w = ui.available_width();
            // Liked Songs first
            let (r, resp) = ui.allocate_exact_size(Vec2::new(w, 54.0), Sense::click());
            let sel = self.view == View::Liked;
            if sel || resp.hovered() {
                ui.painter().rect_filled(r, 10.0, Color32::from_white_alpha(if sel { 30 } else { 14 }));
            }
            let a = Rect::from_min_size(r.min + Vec2::new(8.0, 7.0), Vec2::splat(40.0));
            ui.painter().rect_filled(a, 8.0, Color32::from_rgb(40, 39, 45));
            ui.painter().rect_stroke(a, 8.0, egui::Stroke::new(1.0, Color32::from_white_alpha(26)), egui::StrokeKind::Inside);
            ui.painter().text(a.center(), Align2::CENTER_CENTER, I_HEART, f_icon(16.0), accent.gamma_multiply(1.15));
            ui.painter().text(Pos2::new(a.right() + 12.0, r.top() + 18.0), Align2::LEFT_CENTER, "Beğenilen Şarkılar", f_semi(14.0), WHITE);
            ui.painter().text(Pos2::new(a.right() + 12.0, r.top() + 37.0), Align2::LEFT_CENTER, format!("Çalma listesi · {liked_n} şarkı"), f_reg(12.0), faint());
            if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                self.acts.push(Act::Go(View::Liked));
            }
            for pl in &playlists {
                let (r, resp) = ui.allocate_exact_size(Vec2::new(w, 54.0), Sense::click());
                if !ui.is_rect_visible(r) {
                    continue;
                }
                let sel = self.view == View::Open(Kind::Playlist, pl.id.clone());
                if sel || resp.hovered() {
                    ui.painter().rect_filled(r, 10.0, Color32::from_white_alpha(if sel { 30 } else { 14 }));
                }
                let a = Rect::from_min_size(r.min + Vec2::new(8.0, 7.0), Vec2::splat(40.0));
                let url = pl.image.clone();
                self.img(ui, &url, 96, a, 8.0);
                let tw = w - 72.0;
                let g = wrapped(ui, &pl.name, f_semi(14.0), WHITE, tw, 1);
                ui.painter().galley(Pos2::new(a.right() + 12.0, r.top() + 9.0), g, WHITE);
                let g = wrapped(ui, &pl.sub, f_reg(12.0), faint(), tw, 1);
                ui.painter().galley(Pos2::new(a.right() + 12.0, r.top() + 29.0), g, WHITE);
                let mut menu_acts = Vec::new();
                let is_pinned = pinned.contains(&pl.id);
                if is_pinned {
                    ui.painter().text(Pos2::new(r.right() - 14.0, r.top() + 14.0), Align2::CENTER_CENTER, "\u{E718}", f_icon(10.0), rgb(self.accent));
                }
                views::card_menu(&resp, pl, &uid, true, &own, is_pinned, &mut menu_acts);
                self.acts.extend(menu_acts);
                if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                    self.acts.push(Act::Go(View::Open(Kind::Playlist, pl.id.clone())));
                }
            }
        });
    }

    fn now_playing(&mut self, ui: &mut egui::Ui, st: &soloist::State, rect: Rect, bar: Rect, queue: Option<Rect>, art: Rect) {
        let ca_right = queue.map_or(rect.right(), |q| q.left());
        if icon_btn(ui, "np-back", Pos2::new(rect.left() + 40.0, rect.top() + 36.0), 18.0, I_DOWN, 16.0, WHITE) && self.np_leave.is_none() {
            self.np_leave = Some(Instant::now());
        }
        if icon_btn(ui, "np-mini", Pos2::new(ca_right - 40.0, rect.top() + 36.0), 18.0, I_MINI, 15.0, WHITE) {
            self.set_mini(true);
        }
        let (dot, status) = if !st.connected {
            (Color32::from_rgb(255, 170, 60), if st.note.is_empty() { "Soloist'e bağlanılıyor…".to_string() } else { st.note.clone() })
        } else {
            let s = match st.status.as_str() {
                "playing" => "Çalıyor",
                "paused" => "Duraklatıldı",
                "buffering" => "Yükleniyor…",
                _ => "Hazır",
            };
            (if st.is_active { Color32::from_rgb(80, 220, 120) } else { dim() }, format!("{} · {}", soloist::device_name(), s))
        };
        let sp = Pos2::new(rect.left() + 70.0, rect.top() + 36.0);
        ui.painter().circle_filled(sp + Vec2::new(4.0, 0.0), 4.0, dot);
        ui.painter().text(sp + Vec2::new(16.0, 0.0), Align2::LEFT_CENTER, status, f_mono(12.0), dim());

        if st.track.is_none() || !self.has_cover {
            ui.painter().rect_filled(art, 18.0, Color32::from_white_alpha(14));
            ui.painter().text(art.center(), Align2::CENTER_CENTER, I_MUSIC, f_icon(art.width() * 0.22), Color32::from_white_alpha(90));
        }
        let tx = art.right() + 48.0;
        let tw = ca_right - 48.0 - tx;
        let mut y = art.top() + art.height() * 0.30;
        let op0 = ui.opacity();
        let lt = self.lyr_t;
        let fade = if lt >= 0.5 { ((lt - 0.5) * 2.0).min(1.0) } else { 1.0 - lt * 2.0 };
        ui.set_opacity(op0 * fade);
        if lt >= 0.5 {
            self.full_lyrics(ui, st, art, ca_right, bar);
        } else if let Some(t) = &st.track {
            if !st.context.is_empty() {
                let mut g = kicker(ui, &st.context.to_uppercase(), 11.0, Color32::from_white_alpha(160));
                if g.size().x > tw {
                    g = wrapped(ui, &st.context.to_uppercase(), f_mono(11.0), Color32::from_white_alpha(160), tw, 1);
                }
                ui.painter().galley(Pos2::new(tx, y), g, WHITE);
                y += 26.0;
            }
            let g = wrapped(ui, &t.name, f_serif(46.0), WHITE, tw, 2);
            let h = g.size().y;
            ui.painter().galley(Pos2::new(tx, y), g, WHITE);
            y += h + 8.0;
            let g = wrapped(ui, &t.artists, f_reg(21.0), Color32::from_white_alpha(215), tw, 1);
            let h = g.size().y;
            match st.current_row.as_ref().filter(|r| r.artists.iter().any(|a| !a.1.is_empty())) {
                Some(row) => {
                    if let Some(id) = artist_links(ui, Pos2::new(tx, y), &row.artists, f_reg(21.0), Color32::from_white_alpha(215), tw, "np") {
                        self.acts.push(Act::Go(View::Open(Kind::Artist, id)));
                    }
                }
                None => {
                    ui.painter().galley(Pos2::new(tx, y), g, WHITE);
                }
            }
            y += h + 4.0;
            let g = wrapped(ui, &t.album, f_reg(16.0), Color32::from_white_alpha(150), tw, 1);
            ui.painter().galley(Pos2::new(tx, y), g, WHITE);
            if let Some(row) = st.current_row.clone() {
                let liked = self.api.store.lock().unwrap().liked_set.contains(&row.uri);
                if icon_btn(ui, "np-heart", Pos2::new(tx + 18.0, y + 48.0), 18.0, if liked { I_HEART } else { menus::I_HEART_OUT }, 18.0, if liked { rgb(self.accent) } else { WHITE }) {
                    self.acts.push(Act::Like(row.clone(), !liked));
                }
                let lr = Rect::from_min_size(Pos2::new(tx + 92.0, y + 30.0), Vec2::new(108.0, 36.0));
                if pill_btn(ui, "np-lyr", lr, I_EXPAND, "Sözler", None) {
                    self.lyrics_full = true;
                }
                if let Some((an, aid)) = row.artists.first().cloned().filter(|a| !a.1.is_empty()) {
                    let mr = Rect::from_min_size(Pos2::new(lr.right() + 10.0, y + 30.0), Vec2::new(120.0, 36.0));
                    if pill_btn(ui, "np-mix", mr, I_SHUFFLE, "Karışım", None) {
                        self.acts.push(Act::ArtistMix(aid, an));
                    }
                }
                if self.levels.active {
                    let sr = Rect::from_min_size(Pos2::new(tx, y + 92.0), Vec2::new(tw.min(420.0), 46.0));
                    spectrum(ui.painter(), sr, &self.levels.bands, rgb(self.accent).gamma_multiply(1.25));
                }
                let mp = Pos2::new(tx + 62.0, y + 48.0);
                if icon_btn(ui, "np-more", mp, 18.0, menus::I_MORE, 17.0, if self.sleep.is_some() { rgb(self.accent) } else { WHITE }) {
                    self.acts.push(Act::Pop(menus::Pop::More(Pos2::new(bar.center().x, bar.top()))));
                }
            }
        } else {
            let g = wrapped(ui, "Henüz bir şey çalmıyor", f_serif(40.0), WHITE, tw, 2);
            ui.painter().galley(Pos2::new(tx, y), g, WHITE);
        }
        ui.set_opacity(op0);

        // big glass control capsule
        let track_r = Rect::from_min_size(Pos2::new(bar.left() + 70.0, bar.top() + 28.0), Vec2::new(bar.width() - 140.0, 6.0));
        let vol_track = Rect::from_min_size(Pos2::new(bar.right() - 150.0, bar.top() + 69.0), Vec2::new(110.0, 6.0));
        self.seek_and_volume(ui, st, track_r, vol_track);
        self.transport(ui, st, Pos2::new(bar.center().x, bar.top() + 72.0), true);

        if let Some(q) = queue {
            // tabs: queue | lyrics
            let tabs = [("Sıradakiler", false), ("Sözler", true)];
            let mut x = q.left() + 26.0;
            for (label, lyr) in tabs {
                let on = self.show_lyrics == lyr;
                let g = wrapped(ui, label, f_serif(22.0), if on { WHITE } else { faint() }, 200.0, 1);
                let r = Rect::from_min_size(Pos2::new(x, q.top() + 34.0 - g.size().y / 2.0), g.size());
                let resp = ui.interact(r.expand(4.0), ui.make_persistent_id(("np-tab", label)), Sense::click());
                ui.painter().galley(r.min, g, WHITE);
                if on {
                    ui.painter().rect_filled(Rect::from_min_size(Pos2::new(r.left(), r.bottom() + 4.0), Vec2::new(r.width(), 2.0)), 1.0, rgb(self.accent));
                }
                if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                    self.show_lyrics = lyr;
                }
                x = r.right() + 22.0;
            }
            if self.show_lyrics {
                if let Some(t) = &st.track {
                    self.lyrics.want(&t.uri, &t.name, &t.artists, &t.album, t.duration_ms);
                    let state = self.lyrics.state(&t.uri).unwrap_or(lyrics::LyricsState::Loading);
                    let lr = Rect::from_min_max(Pos2::new(q.left() + 18.0, q.top() + 64.0), Pos2::new(q.right() - 18.0, q.bottom() - 18.0));
                    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(lr));
                    child.set_clip_rect(lr);
                    if let Some(ms) = lyrics::draw(&mut child, lr, &state, st.position_ms(), self.accent) {
                        self.engine.cmd_with("seek", json!({"position_ms": ms.round()}));
                        let mut s = self.engine.state.lock().unwrap();
                        s.pos_ms = ms.round();
                        s.pos_ts = soloist::now_ms();
                    }
                } else {
                    ui.painter().text(q.center(), Align2::CENTER_CENTER, "Çalan şarkı yok", f_reg(14.0), dim());
                }
                return;
            }
            let p = ui.painter();
            if !st.context.is_empty() {
                let g = wrapped(ui, &format!("Çalınan yer: {}", st.context), f_reg(13.0), dim(), q.width() - 52.0, 1);
                ui.painter().galley(Pos2::new(q.left() + 26.0, q.top() + 52.0), g, WHITE);
            }
            let mut yy = q.top() + 90.0;
            if st.upcoming.is_empty() {
                ui.painter().text(Pos2::new(q.left() + 26.0, yy), Align2::LEFT_TOP, "Sırada şarkı yok", f_reg(14.0), dim());
            }
            let mut jump: Option<usize> = None;
            for (qi, it) in st.upcoming.iter().enumerate() {
                if yy + 48.0 > q.bottom() - 16.0 {
                    break;
                }
                let hit = Rect::from_min_max(Pos2::new(q.left() + 10.0, yy - 4.0), Pos2::new(q.right() - 10.0, yy + 50.0));
                let hresp = ui.interact(hit, ui.make_persistent_id(("q-row", qi)), Sense::click());
                if hresp.hovered() {
                    ui.painter().rect_filled(hit, 10.0, Color32::from_white_alpha(18));
                }
                if hresp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                    jump = Some(qi);
                }
                let art = Rect::from_min_size(Pos2::new(q.left() + 22.0, yy), Vec2::splat(44.0));
                // undecorated queue entries: fill in from the Web API
                let meta = if it.name.is_empty() || it.row.as_ref().is_none_or(|r| r.image.is_empty()) {
                    let u = if it.uri.is_empty() { it.row.as_ref().map(|r| r.uri.clone()).unwrap_or_default() } else { it.uri.clone() };
                    self.api.track_meta(&u)
                } else {
                    None
                };
                let (name, artists) = match &meta {
                    Some(m) if it.name.is_empty() => (m.name.clone(), m.artist_names()),
                    _ => (it.name.clone(), it.artists.clone()),
                };
                match it.row.as_ref().map(|r| r.image.clone()).filter(|u| !u.is_empty()).or_else(|| meta.as_ref().map(|m| m.image.clone()).filter(|u| !u.is_empty())) {
                    Some(u) => self.img(ui, &u, 96, art, 7.0),
                    None => {
                        ui.painter().rect_filled(art, 7.0, Color32::from_white_alpha(16));
                        ui.painter().text(art.center(), Align2::CENTER_CENTER, I_MUSIC, f_icon(14.0), faint());
                    }
                }
                let tx = art.right() + 12.0;
                let tw = q.right() - 22.0 - tx;
                let g = wrapped(ui, if name.is_empty() { "Yükleniyor…" } else { &name }, f_semi(14.5), if name.is_empty() { faint() } else { WHITE }, tw, 1);
                ui.painter().galley(Pos2::new(tx, yy + 3.0), g, WHITE);
                let g = wrapped(ui, &artists, f_reg(12.5), dim(), tw, 1);
                ui.painter().galley(Pos2::new(tx, yy + 24.0), g, WHITE);
                if it.source == "queue" {
                    ui.painter().circle_filled(Pos2::new(q.left() + 13.0, art.center().y), 3.0, rgb(self.accent));
                }
                yy += 56.0;
            }
            if let Some(qi) = jump {
                // context items: start the context at that track (keeps the rest of the list);
                // queue items: skip forward to it
                let it = &st.upcoming[qi];
                let uri = it.row.as_ref().map(|r| r.uri.clone()).filter(|u| !u.is_empty()).unwrap_or_else(|| it.uri.clone());
                if it.source != "queue" && !st.context_uri.is_empty() && !uri.is_empty() {
                    self.acts.push(Act::PlayCtx(st.context_uri.clone(), Some(uri)));
                } else {
                    for _ in 0..=qi {
                        self.engine.cmd("skip_next");
                    }
                }
            }
        }
    }
}

impl eframe::App for App {
    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        QUIT.store(true, std::sync::atomic::Ordering::Relaxed);
        if let Some(s) = self.stats.as_mut() {
            s.flush();
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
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
        let st = self.engine.state.lock().unwrap().clone();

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
            tray::hide_window();
        }
        if !self.started_hidden && self.titlebar_done {
            self.started_hidden = true;
            if tray::started_with_tray_flag() {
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
        self.collect_seen(&st);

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
                smtc::MediaCmd::Play if !st.playing() => self.toggle_play(&st),
                smtc::MediaCmd::Pause if st.playing() => self.engine.cmd("pause"),
                smtc::MediaCmd::Toggle => self.toggle_play(&st),
                smtc::MediaCmd::Next => self.engine.cmd("skip_next"),
                smtc::MediaCmd::Prev => self.engine.cmd("skip_prev"),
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
        self.tick_sleep(&st);
        if let Some(s) = self.stats.as_mut() {
            s.tick(&st);
        }
        if !self.mixes_started && self.api.store.lock().unwrap().logged_in {
            self.mixes_started = true;
            self.mixes.prefetch();
        }
        self.mixes.tick_endless(&st, &self.engine);
        let viz = self.settings.visualizer && self.live && !self.mini;
        self.dj.set_options(self.settings.fade, self.settings.level, self.settings.analyze, viz);
        dj::set_crossfade(self.settings.xfade);
        self.analyzer_on = viz && st.playing();
        self.levels = if self.analyzer_on { self.analyzer.levels() } else { audio::Levels::default() };
        if self.settings.bitperfect && self.live && self.vol_drag.is_none() && self.sys_vol_at.elapsed() > Duration::from_secs(1) {
            self.sys_vol_at = Instant::now();
            if let Some(v) = audio::get_volume(self.settings.audio_device.as_deref()) {
                self.sys_vol = v;
            }
        }
        match &st.track {
            Some(t) => self.lastfm.update(&t.uri, &t.name, &t.artists, &t.album, t.duration_ms, st.playing(), st.position_ms()),
            None => self.lastfm.update("", "", "", "", 0.0, false, 0.0),
        }
        let modal = self.pop.is_some() || self.dialog.is_some();
        if ctx.input(|i| i.modifiers.alt && i.modifiers.shift && i.key_pressed(Key::B)) {
            if let Some(row) = st.current_row.clone() {
                let liked = self.api.store.lock().unwrap().liked_set.contains(&row.uri);
                self.acts.push(Act::Like(row, !liked));
            }
        }
        if !ctx.egui_wants_keyboard_input() && !palette_esc && !self.palette.open && !modal {
            if ctx.input(|i| i.key_pressed(Key::Space)) {
                self.toggle_play(&st);
            }
            if ctx.input(|i| i.modifiers.ctrl && i.key_pressed(Key::ArrowRight)) {
                self.engine.cmd("skip_next");
            }
            if ctx.input(|i| i.modifiers.ctrl && i.key_pressed(Key::ArrowLeft)) {
                self.engine.cmd("skip_prev");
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
        let mini_rects = self.mini.then(|| App::mini_layout(rect));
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
        let frame = glass::Frame {
            boxes,
            rads,
            art: [art.left(), art.top(), art.width(), art.height()],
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
                let bad = ["edilemedi", "lamadı", "lemedi", "namadı", "alınamadı", "bulunamadı", "Geçersiz", "hata", "Hata"].iter().any(|w| m.contains(w));
                let accent = rgb(self.accent);
                let g = wrapped(ui, &m, f_semi(13.5), WHITE, 520.0, 2);
                let size = Vec2::new(g.size().x + 64.0, (g.size().y + 22.0).max(44.0));
                let base_y = if self.mini { rect.bottom() - 40.0 } else { bar.top() - 36.0 };
                let c = Pos2::new(rect.center().x, base_y + (1.0 - vis) * 24.0);
                let r = Rect::from_center_size(c, size);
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

        self.run_acts();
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
