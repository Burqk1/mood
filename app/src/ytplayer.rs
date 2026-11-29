//! YouTube playback: the official IFrame Player inside a child WebView2
//! (`wry::WebViewBuilder::build_as_child`) glued to an egui rect.
//! Production version of `spikes/youtube-embed`; see docs/plan-katmanli-mimari.md
//! §2 rule 2 and "Aşama 3".
//!
//! Rules this module enforces (YouTube API Services Terms / Developer Policies):
//! - The player is never smaller than [`MIN_W`]×[`MIN_H`] logical px ([`clamp_rect`]).
//! - Audio never plays without the video being on screen: hiding the player
//!   (or the parent window being minimized / hidden to the tray) pauses it, and
//!   `play`/`load` only start playback while it is visible.
//! - The page draws nothing over the player and does not touch its chrome or
//!   branding; links the player opens go to the system browser.
//!
//! Cost: the WebView2 processes take ~480 MB while alive, so the webview is
//! created lazily by `load`/`cue` and dropped by [`YtPlayer::destroy`].
//! Everything here is UI-thread only (WebView is !Send).
#![allow(dead_code)]

use std::borrow::Cow;
use std::sync::mpsc::{channel, Receiver};

use eframe::egui;
use serde_json::{json, Value};
use wry::dpi::{PhysicalPosition, PhysicalSize};
use wry::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use wry::{NewWindowResponse, WebContext, WebView, WebViewBuilder};

const PAGE: &str = include_str!("../assets/ytplayer.html");
/// Custom protocol `mood://burqk1.app/` is served as `https://mood.burqk1.app/`
/// (with_https_scheme). That origin goes into the IFrame `origin` playerVar;
/// inline HTML has a null origin and YouTube answers with error 153.
const SCHEME: &str = "mood";
const PAGE_URL: &str = "mood://burqk1.app/";
const ORIGIN: &str = "https://mood.burqk1.app";

/// Smallest player the YouTube policies allow (logical px).
pub const MIN_W: f32 = 356.0;
pub const MIN_H: f32 = 200.0;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum PlayerState {
    #[default]
    Unstarted,
    Ended,
    Playing,
    Paused,
    Buffering,
    Cued,
}

impl PlayerState {
    pub fn from_code(c: i64) -> PlayerState {
        match c {
            0 => PlayerState::Ended,
            1 => PlayerState::Playing,
            2 => PlayerState::Paused,
            3 => PlayerState::Buffering,
            5 => PlayerState::Cued,
            _ => PlayerState::Unstarted,
        }
    }
    fn active(self) -> bool {
        matches!(self, PlayerState::Playing | PlayerState::Buffering)
    }
}

#[derive(Clone, PartialEq, Debug)]
pub enum YtError {
    /// 100: removed, private or not found.
    NotFound,
    /// 101 / 150: the owner does not allow embedding.
    EmbedDisabled,
    /// 2: bad video id / parameter.
    InvalidParam,
    /// 5: HTML5 player error.
    Html5,
    /// 153: missing origin/referrer (should not happen with the custom protocol).
    MissingReferrer,
    /// Any other player error code.
    Other(i64),
    /// iframe_api could not be loaded (offline, blocked).
    ApiUnavailable,
    /// WebView2 could not be created (runtime missing or broken).
    WebView(String),
}

impl YtError {
    pub fn from_code(c: i64) -> YtError {
        match c {
            2 => YtError::InvalidParam,
            5 => YtError::Html5,
            100 => YtError::NotFound,
            101 | 150 => YtError::EmbedDisabled,
            153 => YtError::MissingReferrer,
            o => YtError::Other(o),
        }
    }
    /// The video itself can never play here: the router should skip to the next track.
    pub fn skip_track(&self) -> bool {
        matches!(self, YtError::NotFound | YtError::EmbedDisabled | YtError::InvalidParam)
    }
    pub fn message(&self) -> String {
        match self {
            YtError::NotFound => "YouTube videosu kaldırılmış ya da gizli".into(),
            YtError::EmbedDisabled => "Video sahibi dışarıda oynatmaya izin vermiyor".into(),
            YtError::InvalidParam => "Geçersiz YouTube video kimliği".into(),
            YtError::Html5 => "YouTube oynatıcı hatası".into(),
            YtError::MissingReferrer => "YouTube oynatıcısı kaynağı doğrulayamadı".into(),
            YtError::Other(c) => format!("YouTube oynatıcı hatası ({c})"),
            YtError::ApiUnavailable => "YouTube'a bağlanılamadı".into(),
            YtError::WebView(e) => format!("WebView2 açılamadı: {e}"),
        }
    }
}

#[derive(Clone, PartialEq, Debug)]
pub enum YtEvent {
    /// The IFrame player is ready (queued load/volume commands have been sent).
    Ready,
    State(PlayerState),
    /// ~4 Hz while playing/buffering, plus one on every state change and seek.
    Time { pos_ms: u64, dur_ms: u64 },
    /// A `fade_to` finished at this volume.
    FadeDone(u8),
    /// The browser refused autoplay (should not happen: autoplay is allowed).
    AutoplayBlocked,
    Error(YtError),
}

/// Parse one IPC message from the page. Unknown / malformed messages give None.
pub fn parse_event(body: &str) -> Option<YtEvent> {
    let v: Value = serde_json::from_str(body).ok()?;
    let num = |k: &str| v.get(k).and_then(Value::as_f64);
    Some(match v.get("ev")?.as_str()? {
        "ready" => YtEvent::Ready,
        "state" => YtEvent::State(PlayerState::from_code(v.get("v")?.as_i64()?)),
        "time" => YtEvent::Time { pos_ms: secs_to_ms(num("t")?), dur_ms: secs_to_ms(num("d").unwrap_or(0.0)) },
        "fade_done" => YtEvent::FadeDone(num("v").unwrap_or(0.0).clamp(0.0, 100.0).round() as u8),
        "autoplay_blocked" => YtEvent::AutoplayBlocked,
        "error" => YtEvent::Error(YtError::from_code(v.get("v")?.as_i64()?)),
        "apifail" => YtEvent::Error(YtError::ApiUnavailable),
        "jserror" => {
            eprintln!("ytplayer js: {}", v.get("msg").and_then(Value::as_str).unwrap_or("?"));
            return None;
        }
        _ => return None,
    })
}

pub fn secs_to_ms(s: f64) -> u64 {
    if s.is_finite() && s > 0.0 {
        (s * 1000.0).round() as u64
    } else {
        0
    }
}

/// YouTube video ids: 11 chars of [A-Za-z0-9_-].
pub fn valid_video_id(id: &str) -> bool {
    id.len() == 11 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Grow `r` (keeping its top-left corner) to at least MIN_W×MIN_H. Returns
/// the rect to use and whether it had to be enlarged.
pub fn clamp_rect(r: egui::Rect) -> (egui::Rect, bool) {
    let w = r.width().max(MIN_W);
    let h = r.height().max(MIN_H);
    let grown = w > r.width() || h > r.height();
    (egui::Rect::from_min_size(r.min, egui::vec2(w, h)), grown)
}

/// Page commands for a visibility change: (play, pause). Hiding always
/// pauses (no audio without the video); showing resumes only what the user
/// wants playing.
pub fn visibility_cmds(visible: bool, wish: bool) -> (bool, bool) {
    if visible {
        (wish, false)
    } else {
        (false, true)
    }
}

/// Does this state event mean the user (or the video) stopped playback, so a
/// later `show` must not resume it? `ours`: we paused it by hiding just now.
pub fn user_stopped(s: PlayerState, shown: bool, ours: bool) -> bool {
    match s {
        PlayerState::Ended => true,
        PlayerState::Paused => shown && !ours,
        _ => false,
    }
}

/// Logical egui rect -> physical (x, y, w, h) in the parent's client area.
pub fn to_physical(r: egui::Rect, ppp: f32) -> (i32, i32, u32, u32) {
    let x0 = (r.min.x * ppp).round();
    let y0 = (r.min.y * ppp).round();
    let x1 = (r.max.x * ppp).round();
    let y1 = (r.max.y * ppp).round();
    (x0 as i32, y0 as i32, (x1 - x0).max(1.0) as u32, (y1 - y0).max(1.0) as u32)
}

fn wry_rect(b: (i32, i32, u32, u32)) -> wry::Rect {
    wry::Rect { position: PhysicalPosition::new(b.0, b.1).into(), size: PhysicalSize::new(b.2, b.3).into() }
}

/// Only our own page may load in the top frame (the player iframe is not affected).
fn own_page(url: &str) -> bool {
    url.starts_with(ORIGIN) || url.starts_with("mood://") || url == "about:blank"
}

fn open_external(url: &str) {
    if url.starts_with("https://") || url.starts_with("http://") {
        use std::os::windows::process::CommandExt;
        let _ = std::process::Command::new("rundll32").args(["url.dll,FileProtocolHandler", url]).creation_flags(0x0800_0000).spawn();
    }
}

/// wry's own defaults (they are replaced, not extended, by custom args).
const WRY_ARGS: &str = "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection --autoplay-policy=no-user-gesture-required";

/// WebView2 browser arguments. `MOOD_YT_ARGS` (debug builds) replaces them
/// for measurements.
///
/// Measured 2026-11-29 (test window, video playing, private bytes of all
/// msedgewebview2 processes; ~360 MB with these defaults, the GPU process
/// is ~185 MB of it): `--renderer-process-limit=1` (+ site isolation off)
/// -10..15 MB (noise level), `--enable-low-end-device-mode`,
/// `--disable-gpu-rasterization`, `--force-gpu-mem-available-mb`,
/// SpareRenderer/BackForwardCache/Translate off, in-process audio: no gain.
/// `--disable-gpu` saves ~135 MB but software decoding doubles the CPU of
/// a large player (16 -> 35 % of a core at 960×540), so it is not used.
/// Nothing beyond wry's defaults is kept.
fn browser_args() -> String {
    if cfg!(debug_assertions) {
        if let Ok(a) = std::env::var("MOOD_YT_ARGS") {
            return a;
        }
    }
    WRY_ARGS.to_string()
}

fn webview_dir() -> std::path::PathBuf {
    let base = std::env::var("LOCALAPPDATA").or_else(|_| std::env::var("APPDATA")).unwrap_or_default();
    std::path::PathBuf::from(base).join("muzik").join("WebView2")
}

struct PendingLoad {
    id: String,
    start_ms: u64,
    volume: u8,
    play: bool,
}

/// The YouTube player. Cheap until the first `load`/`cue`.
#[derive(Default)]
pub struct YtPlayer {
    wv: Option<WebView>,
    web_ctx: Option<WebContext>,
    rx: Option<Receiver<YtEvent>>,
    hwnd: isize,
    ready: bool,
    /// Commands for after Ready (the page cannot take them earlier).
    pending_load: Option<PendingLoad>,
    pending: Vec<Value>,
    state: PlayerState,
    video: String,
    volume: u8,
    /// show()/hide() wish of the UI.
    want_visible: bool,
    /// set_rect has been called at least once since creation.
    placed: bool,
    /// actual webview visibility last applied
    shown: bool,
    /// The user wants it playing (load/play set it, pause/end clear it). A
    /// hide pauses the page but keeps this, so `show` resumes. It never
    /// depends on the page's (lagging) state events: a quick hide/show/hide
    /// used to read "paused" from the first hide and forget to resume.
    wish: bool,
    /// when the page was last paused by a hide (its Paused event is ours)
    hidden_at: Option<std::time::Instant>,
    rect: Option<egui::Rect>,
    bounds: Option<(i32, i32, u32, u32)>,
    clamp_warned: bool,
}

impl YtPlayer {
    pub fn new() -> YtPlayer {
        YtPlayer { volume: 100, want_visible: true, ..Default::default() }
    }

    /// Is the WebView alive (≈480 MB)?
    pub fn alive(&self) -> bool {
        self.wv.is_some()
    }
    pub fn state(&self) -> PlayerState {
        self.state
    }
    pub fn video_id(&self) -> &str {
        &self.video
    }
    /// The (clamped) logical rect the player covers. egui must not draw
    /// anything there: the native child window is always on top of it.
    pub fn rect(&self) -> Option<egui::Rect> {
        if self.shown {
            self.rect
        } else {
            None
        }
    }
    /// Would an egui popup at `r` be hidden under the player?
    pub fn occludes(&self, r: egui::Rect) -> bool {
        self.rect().is_some_and(|p| p.intersects(r))
    }

    /// Load `video_id` and play it from `start_ms` (only once the player is
    /// visible; otherwise it is cued and starts on `show`). Creates the
    /// WebView on first use. `window` is the eframe `Frame` (or CreationContext).
    pub fn load(&mut self, ctx: &egui::Context, window: &impl HasWindowHandle, video_id: &str, start_ms: u64, volume: u8) -> Result<(), YtError> {
        self.open(ctx, window, video_id, start_ms, volume, true)
    }

    /// Like `load` but never starts playback.
    pub fn cue(&mut self, ctx: &egui::Context, window: &impl HasWindowHandle, video_id: &str, start_ms: u64, volume: u8) -> Result<(), YtError> {
        self.open(ctx, window, video_id, start_ms, volume, false)
    }

    fn open(&mut self, ctx: &egui::Context, window: &impl HasWindowHandle, video_id: &str, start_ms: u64, volume: u8, play: bool) -> Result<(), YtError> {
        if !valid_video_id(video_id) {
            return Err(YtError::InvalidParam);
        }
        self.video = video_id.to_string();
        self.volume = volume.min(100);
        self.state = PlayerState::Unstarted;
        self.wish = play;
        let load = PendingLoad { id: video_id.to_string(), start_ms, volume: self.volume, play };
        if self.wv.is_none() {
            self.create(ctx, window)?;
        }
        if self.ready {
            self.send_load(load);
        } else {
            self.pending.clear();
            self.pending_load = Some(load);
        }
        Ok(())
    }

    fn create(&mut self, ctx: &egui::Context, window: &impl HasWindowHandle) -> Result<(), YtError> {
        if let Ok(h) = window.window_handle() {
            if let RawWindowHandle::Win32(w) = h.as_raw() {
                self.hwnd = w.hwnd.get();
            }
        }
        let (tx, rx) = channel::<YtEvent>();
        let ctx = ctx.clone();
        let mut web_ctx = WebContext::new(Some(webview_dir()));
        let start = self.bounds.unwrap_or((0, 0, 1, 1));
        let builder = {
            use wry::WebViewBuilderExtWindows;
            WebViewBuilder::new_with_web_context(&mut web_ctx)
                .with_https_scheme(true)
                .with_custom_protocol(SCHEME.into(), |_id, req| {
                    let path = req.uri().path();
                    if path == "/" || path == "/index.html" {
                        wry::http::Response::builder()
                            .header("Content-Type", "text/html; charset=utf-8")
                            .body(Cow::Borrowed(PAGE.as_bytes()))
                            .unwrap()
                    } else {
                        wry::http::Response::builder().status(404).body(Cow::Borrowed(&b""[..])).unwrap()
                    }
                })
                .with_url(PAGE_URL)
                .with_additional_browser_args(browser_args())
                .with_bounds(wry_rect(start))
                // hidden until the first set_rect places it
                .with_visible(false)
                .with_focused(false)
                // transparent so the page's rounded corners show Mood behind them
                .with_transparent(true)
                .with_background_color((0, 0, 0, 0))
                // playback is started by our own commands (only while visible)
                .with_autoplay(true)
                .with_devtools(cfg!(debug_assertions))
                .with_hotkeys_zoom(false)
                .with_navigation_handler(|url| {
                    if own_page(&url) {
                        true
                    } else {
                        open_external(&url);
                        false
                    }
                })
                .with_new_window_req_handler(|url, _| {
                    open_external(&url);
                    NewWindowResponse::Deny
                })
                .with_ipc_handler(move |req: wry::http::Request<String>| {
                    if let Some(ev) = parse_event(req.body()) {
                        let _ = tx.send(ev);
                        ctx.request_repaint();
                    }
                })
        };
        let wv = builder.build_as_child(window).map_err(|e| YtError::WebView(e.to_string()))?;
        self.wv = Some(wv);
        self.web_ctx = Some(web_ctx);
        self.rx = Some(rx);
        self.ready = false;
        self.placed = false;
        self.shown = false;
        self.bounds = None;
        Ok(())
    }

    /// Drop the WebView and its browser processes (frees the ~480 MB).
    /// Call when the queue moves to a non-YouTube track or the view closes.
    pub fn destroy(&mut self) {
        self.wv = None;
        self.web_ctx = None;
        self.rx = None;
        self.ready = false;
        self.pending_load = None;
        self.pending.clear();
        self.state = PlayerState::Unstarted;
        self.video.clear();
        self.placed = false;
        self.shown = false;
        self.wish = false;
        self.hidden_at = None;
        self.bounds = None;
        self.rect = None;
    }

    fn js(&mut self, cmd: Value) {
        if self.wv.is_none() {
            return;
        }
        if !self.ready {
            self.pending.push(cmd);
            return;
        }
        if let Some(wv) = &self.wv {
            let _ = wv.evaluate_script(&format!("window.moodCmd && window.moodCmd({cmd})"));
        }
    }

    fn send_load(&mut self, l: PendingLoad) {
        // (cued while hidden: `show` starts it, the wish is kept)
        let play = self.wish && self.visible_now();
        self.js(json!({"op":"load", "id": l.id, "start": l.start_ms as f64 / 1000.0, "vol": l.volume, "play": play}));
    }

    fn visible_now(&self) -> bool {
        self.want_visible && self.placed && !self.parent_hidden()
    }

    /// Start/resume playback. While the player is not visible nothing plays
    /// (returns false); it starts as soon as `show` makes it visible.
    pub fn play(&mut self) -> bool {
        if self.wv.is_none() {
            return false;
        }
        self.wish = true;
        if !self.visible_now() {
            return false;
        }
        if let Some(l) = self.pending_load.as_mut() {
            l.play = true;
            return true;
        }
        self.js(json!({"op":"play"}));
        true
    }

    pub fn pause(&mut self) {
        self.wish = false;
        if let Some(l) = self.pending_load.as_mut() {
            l.play = false;
        }
        self.js(json!({"op":"pause"}));
    }

    /// Does the user want it playing (also while hidden)?
    pub fn wants_play(&self) -> bool {
        self.wv.is_some() && self.wish
    }

    pub fn seek(&mut self, pos_ms: u64) {
        self.js(json!({"op":"seek", "t": pos_ms as f64 / 1000.0}));
    }

    pub fn set_volume(&mut self, volume: u8) {
        self.volume = volume.min(100);
        if let Some(l) = self.pending_load.as_mut() {
            l.volume = self.volume;
            return;
        }
        self.js(json!({"op":"vol", "v": self.volume}));
    }

    /// Smoothstep ramp to `volume` over `ms`, done in the page. Emits `FadeDone`.
    pub fn fade_to(&mut self, volume: u8, ms: u32) {
        self.volume = volume.min(100);
        self.js(json!({"op":"fade", "v": self.volume, "ms": ms}));
    }

    /// Place the player. Call every frame while the player should be on
    /// screen, with the egui rect reserved for it (nothing else drawn there).
    /// Rects below 356×200 are enlarged.
    pub fn set_rect(&mut self, rect: egui::Rect, pixels_per_point: f32) {
        if !rect.is_positive() {
            return;
        }
        let (r, grown) = clamp_rect(rect);
        if grown && !self.clamp_warned {
            eprintln!("ytplayer: rect {:?} below {MIN_W}x{MIN_H}, enlarged", rect.size());
        }
        self.clamp_warned = grown;
        self.rect = Some(r);
        let b = to_physical(r, pixels_per_point);
        if self.bounds != Some(b) {
            if let Some(wv) = &self.wv {
                let _ = wv.set_bounds(wry_rect(b));
            }
            self.bounds = Some(b);
        }
        if self.wv.is_some() && !self.placed {
            self.placed = true;
            self.apply_visibility();
        }
    }

    /// Give keyboard focus back to the egui window (a click into the player
    /// moves it to the webview, so app shortcuts stop working until then).
    pub fn focus_parent(&self) {
        if let Some(wv) = &self.wv {
            let _ = wv.focus_parent();
        }
    }

    /// Show the player again; resumes playback if a hide paused it.
    pub fn show(&mut self) {
        self.want_visible = true;
        self.apply_visibility();
    }

    /// Hide the player. Always pauses first (no audio without video);
    /// `show` resumes it.
    pub fn hide(&mut self) {
        self.pause_and_hide();
    }

    /// For minimize / tray / leaving the view: pause, hide, resume on `show`.
    pub fn pause_and_hide(&mut self) {
        self.want_visible = false;
        self.apply_visibility();
    }

    fn parent_hidden(&self) -> bool {
        if self.hwnd == 0 {
            return false;
        }
        use windows_sys::Win32::UI::WindowsAndMessaging::{IsIconic, IsWindowVisible};
        let h = self.hwnd as windows_sys::Win32::Foundation::HWND;
        unsafe { IsIconic(h) != 0 || IsWindowVisible(h) == 0 }
    }

    fn apply_visibility(&mut self) {
        if self.wv.is_none() {
            return;
        }
        let vis = self.visible_now();
        if vis == self.shown {
            return;
        }
        self.shown = vis;
        let (play, pause) = visibility_cmds(vis, self.wish);
        if vis {
            if let Some(wv) = &self.wv {
                let _ = wv.set_visible(true);
            }
        } else {
            self.hidden_at = Some(std::time::Instant::now());
        }
        if play || pause {
            if let Some(l) = self.pending_load.as_mut() {
                l.play = play;
            } else {
                self.js(json!({"op": if play { "play" } else { "pause" }}));
            }
        }
        if !vis {
            if let Some(wv) = &self.wv {
                let _ = wv.set_visible(false);
            }
        }
    }

    /// Drain player events. Call once per frame (cheap when idle). Also
    /// pauses + hides the player when the main window is minimized or
    /// hidden to the tray, and restores it afterwards.
    pub fn poll(&mut self) -> Vec<YtEvent> {
        let mut out = Vec::new();
        let Some(rx) = &self.rx else { return out };
        let mut got: Vec<YtEvent> = rx.try_iter().collect();
        // keep only the newest Time in a batch
        if let Some(last) = got.iter().rposition(|e| matches!(e, YtEvent::Time { .. })) {
            let mut i = 0;
            got.retain(|e| {
                let keep = !matches!(e, YtEvent::Time { .. }) || i == last;
                i += 1;
                keep
            });
        }
        for ev in got {
            match &ev {
                YtEvent::Ready => {
                    self.ready = true;
                    let queued = std::mem::take(&mut self.pending);
                    if let Some(l) = self.pending_load.take() {
                        self.send_load(l);
                    }
                    for c in queued {
                        self.js(c);
                    }
                }
                YtEvent::State(s) => {
                    self.state = *s;
                    let ours = self.hidden_at.is_some_and(|t| t.elapsed() < std::time::Duration::from_millis(1500));
                    if user_stopped(*s, self.shown, ours) {
                        // ended, or paused inside the player (a click on the video)
                        self.wish = false;
                    }
                }
                YtEvent::FadeDone(v) => self.volume = *v,
                _ => {}
            }
            out.push(ev);
        }
        // minimize / tray guard
        if self.wv.is_some() {
            self.apply_visibility();
        }
        out
    }
}

// ---------------------------------------------------------------- debug entry

/// `MOOD_YT_TEST=<videoId>` opens a small standalone test window instead of
/// the app (no Soloist, no Spotify). `MOOD_YT_VOL` (default 20) sets the volume,
/// `MOOD_YT_SECS` closes it after that many seconds.
pub fn debug_from_env() -> Option<String> {
    std::env::var("MOOD_YT_TEST").ok().filter(|v| valid_video_id(v.trim())).map(|v| v.trim().to_string())
}

fn player_size() -> (f32, f32) {
    std::env::var("MOOD_YT_SIZE").ok().and_then(|s| { let (w, h) = s.split_once('x')?; Some((w.parse().ok()?, h.parse().ok()?)) }).map_or((MIN_W, MIN_H), |(w, h): (f32, f32)| (w.max(MIN_W), h.max(MIN_H)))
}

pub fn run_debug(video: String) -> eframe::Result {
    // MOOD_YT_SIZE=WxH: player size (default the smallest allowed)
    let size = player_size();
    let opts = eframe::NativeOptions {
        // (does not take the focus from whatever the user is doing)
        viewport: egui::ViewportBuilder::default().with_title("Mood YouTube test").with_inner_size([(size.0 + 40.0).max(560.0), (size.1 + 220.0).max(420.0)]).with_min_inner_size([420.0, 360.0]).with_active(false),
        renderer: eframe::Renderer::Glow,
        ..Default::default()
    };
    let vol = std::env::var("MOOD_YT_VOL").ok().and_then(|v| v.parse::<u8>().ok()).unwrap_or(20).min(100);
    let secs = std::env::var("MOOD_YT_SECS").ok().and_then(|v| v.parse::<f32>().ok());
    // MOOD_YT_SCRIPT=move: big player, then a move/resize like Now Playing ->
    // floating player, then quick hide/show flickers (logs every state change)
    let script = std::env::var("MOOD_YT_SCRIPT").is_ok_and(|s| s == "move");
    let opts = if script {
        eframe::NativeOptions {
            viewport: egui::ViewportBuilder::default().with_title("Mood YouTube test").with_inner_size([760.0, 560.0]).with_active(false),
            renderer: eframe::Renderer::Glow,
            ..Default::default()
        }
    } else {
        opts
    };
    eframe::run_native(
        "Mood YouTube test",
        opts,
        Box::new(move |_cc| {
            Ok(Box::new(Debug {
                player: YtPlayer::new(),
                video,
                vol,
                secs,
                script,
                step: 0,
                t0: std::time::Instant::now(),
                started: false,
                pos: 0,
                dur: 0,
                log: Vec::new(),
            }))
        }),
    )
}

struct Debug {
    player: YtPlayer,
    video: String,
    vol: u8,
    secs: Option<f32>,
    script: bool,
    step: u32,
    t0: std::time::Instant,
    started: bool,
    pos: u64,
    dur: u64,
    log: Vec<String>,
}

impl Debug {
    fn note(&mut self, s: String) {
        println!("[{:6.2}] {s}", self.t0.elapsed().as_secs_f32());
        self.log.push(s);
        if self.log.len() > 6 {
            self.log.remove(0);
        }
    }
}

impl eframe::App for Debug {
    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        if !self.started {
            self.started = true;
            let r = self.player.load(&ctx, &*frame, &self.video.clone(), 0, self.vol);
            self.note(format!("load {} vol {} -> {r:?}", self.video, self.vol));
        }
        for ev in self.player.poll() {
            match ev {
                YtEvent::Time { pos_ms, dur_ms } => {
                    self.pos = pos_ms;
                    self.dur = dur_ms;
                }
                YtEvent::State(s) if self.script => self.note(format!("state {s:?} at {:.1}s", self.pos as f32 / 1000.0)),
                YtEvent::Error(e) => {
                    let skip = e.skip_track();
                    self.note(format!("error {e:?} skip={skip}: {}", e.message()));
                }
                e => self.note(format!("{e:?}")),
            }
        }
        if let Some(s) = self.secs {
            if self.t0.elapsed().as_secs_f32() > s && self.player.alive() {
                self.note(format!("end: {:?} at {:.1}s", self.player.state(), self.pos as f32 / 1000.0));
                self.player.destroy();
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            ctx.request_repaint_after(std::time::Duration::from_millis(500));
        }
        if self.script {
            ctx.request_repaint_after(std::time::Duration::from_millis(16));
            let t = self.t0.elapsed().as_secs_f32();
            let a = egui::Rect::from_min_size(egui::pos2(10.0, 10.0), egui::vec2(640.0, 360.0));
            let b = egui::Rect::from_min_size(egui::pos2(380.0, 330.0), egui::vec2(MIN_W, MIN_H));
            let k = ((t - 6.0) / 0.5).clamp(0.0, 1.0);
            let r = egui::Rect::from_min_max(a.min.lerp(b.min, k), a.max.lerp(b.max, k));
            // steps: 9 s one-frame hide; 11 s hide/show/hide/show on consecutive frames
            let hide = match self.step {
                0 if t > 9.0 => true,
                1 => false,
                2 if t > 11.0 => true,
                3 => false,
                4 => true,
                5 => false,
                _ => {
                    self.player.set_rect(r, ctx.pixels_per_point());
                    self.player.show();
                    egui::CentralPanel::default().show(ui, |ui| ui.label(format!("{:?} {:.1}s", self.player.state(), self.pos as f32 / 1000.0)));
                    return;
                }
            };
            self.step += 1;
            if hide {
                self.note(format!("script hide (state {:?})", self.player.state()));
                self.player.pause_and_hide();
            } else {
                self.note(format!("script show (state {:?})", self.player.state()));
                self.player.set_rect(r, ctx.pixels_per_point());
                self.player.show();
            }
            return;
        }
        egui::CentralPanel::default().show(ui, |ui| {
            let (rect, _) = ui.allocate_exact_size(egui::vec2(player_size().0, player_size().1), egui::Sense::hover());
            self.player.set_rect(rect, ctx.pixels_per_point());
            ui.label(format!("{:?}  {:.1} / {:.1} s  vol {}", self.player.state(), self.pos as f32 / 1000.0, self.dur as f32 / 1000.0, self.vol));
            ui.horizontal(|ui| {
                if ui.button("Play").clicked() {
                    self.player.play();
                }
                if ui.button("Pause").clicked() {
                    self.player.pause();
                }
                if ui.button("+30 s").clicked() {
                    self.player.seek(self.pos + 30_000);
                }
                if ui.button("Fade out").clicked() {
                    self.player.fade_to(0, 3000);
                }
                if ui.button("Fade in").clicked() {
                    self.player.fade_to(self.vol, 3000);
                }
                if ui.button("Hide").clicked() {
                    self.player.pause_and_hide();
                }
                if ui.button("Show").clicked() {
                    self.player.show();
                }
                if ui.button("Destroy").clicked() {
                    self.player.destroy();
                }
            });
            for l in &self.log {
                ui.small(l);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamp_small_rect() {
        let (r, grown) = clamp_rect(egui::Rect::from_min_size(egui::pos2(10.0, 20.0), egui::vec2(200.0, 100.0)));
        assert!(grown);
        assert_eq!(r.min, egui::pos2(10.0, 20.0));
        assert_eq!(r.size(), egui::vec2(MIN_W, MIN_H));
        let (r, grown) = clamp_rect(egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(640.0, 360.0)));
        assert!(!grown);
        assert_eq!(r.size(), egui::vec2(640.0, 360.0));
        let (r, grown) = clamp_rect(egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(800.0, 150.0)));
        assert!(grown);
        assert_eq!(r.size(), egui::vec2(800.0, MIN_H));
    }

    #[test]
    fn physical_bounds() {
        let r = egui::Rect::from_min_size(egui::pos2(10.3, 20.0), egui::vec2(356.0, 200.0));
        assert_eq!(to_physical(r, 1.0), (10, 20, 356, 200));
        assert_eq!(to_physical(r, 1.5), (15, 30, 534, 300));
        assert_eq!(to_physical(r, 1.25), (13, 25, 445, 250));
    }

    #[test]
    fn events() {
        assert_eq!(parse_event(r#"{"ev":"ready"}"#), Some(YtEvent::Ready));
        assert_eq!(parse_event(r#"{"ev":"state","v":1}"#), Some(YtEvent::State(PlayerState::Playing)));
        assert_eq!(parse_event(r#"{"ev":"state","v":-1}"#), Some(YtEvent::State(PlayerState::Unstarted)));
        assert_eq!(parse_event(r#"{"ev":"state","v":0}"#), Some(YtEvent::State(PlayerState::Ended)));
        assert_eq!(parse_event(r#"{"ev":"time","t":12.3456,"d":208}"#), Some(YtEvent::Time { pos_ms: 12346, dur_ms: 208000 }));
        assert_eq!(parse_event(r#"{"ev":"time","t":-1,"d":null}"#), Some(YtEvent::Time { pos_ms: 0, dur_ms: 0 }));
        assert_eq!(parse_event(r#"{"ev":"fade_done","v":20}"#), Some(YtEvent::FadeDone(20)));
        assert_eq!(parse_event(r#"{"ev":"error","v":150}"#), Some(YtEvent::Error(YtError::EmbedDisabled)));
        assert_eq!(parse_event(r#"{"ev":"apifail"}"#), Some(YtEvent::Error(YtError::ApiUnavailable)));
        assert_eq!(parse_event("garbage"), None);
        assert_eq!(parse_event(r#"{"ev":"nope"}"#), None);
    }

    #[test]
    fn errors_that_skip() {
        for c in [100, 101, 150, 2] {
            assert!(YtError::from_code(c).skip_track(), "{c}");
        }
        assert_eq!(YtError::from_code(101), YtError::EmbedDisabled);
        assert_eq!(YtError::from_code(100), YtError::NotFound);
        assert!(!YtError::from_code(5).skip_track());
        assert!(!YtError::ApiUnavailable.skip_track());
    }

    #[test]
    fn hide_pauses_show_resumes_only_a_wish() {
        // hiding always pauses
        assert_eq!(visibility_cmds(false, true), (false, true));
        assert_eq!(visibility_cmds(false, false), (false, true));
        // showing resumes only what the user wants playing
        assert_eq!(visibility_cmds(true, true), (true, false));
        assert_eq!(visibility_cmds(true, false), (false, false));
        // a hide/show/hide/show flicker keeps resuming: the wish does not
        // come from the page's state events (which lag behind)
        let mut wish = true;
        for vis in [false, true, false, true] {
            let (play, _) = visibility_cmds(vis, wish);
            // the Paused event of our own hide arrives late and is ignored
            if user_stopped(PlayerState::Paused, vis, true) {
                wish = false;
            }
            if vis {
                assert!(play);
            }
        }
        assert!(wish);
    }

    #[test]
    fn who_stopped_playback() {
        assert!(user_stopped(PlayerState::Ended, false, true));
        // paused inside the visible player by a click
        assert!(user_stopped(PlayerState::Paused, true, false));
        // our own pause from hiding
        assert!(!user_stopped(PlayerState::Paused, false, false));
        assert!(!user_stopped(PlayerState::Paused, true, true));
        assert!(!user_stopped(PlayerState::Buffering, true, false));
    }

    #[test]
    fn video_ids() {
        assert!(valid_video_id("K4DyBUG242c"));
        assert!(valid_video_id("a-b_c123456"));
        assert!(!valid_video_id("short"));
        assert!(!valid_video_id("K4DyBUG242c\"); x(\""));
        assert!(!valid_video_id("K4DyBUG242!"));
    }

    #[test]
    fn page_uses_own_origin() {
        assert!(PAGE.contains("origin: location.origin"));
        assert!(own_page("https://mood.burqk1.app/"));
        assert!(!own_page("https://www.youtube.com/watch?v=x"));
    }
}
