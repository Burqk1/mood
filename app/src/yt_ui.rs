//! App side of the YouTube engine: applies the router's [`YtCmd`]s to the
//! UI-thread `YtPlayer`, feeds its events back, places the player in Now
//! Playing / the mini player, and the YouTube parts of search (results
//! section, smart fallback for greyed-out Spotify tracks).
//!
//! Rules (docs/plan-katmanli-mimari.md §2, "Aşama 3"): the player is always
//! visible while it plays (≥ 356×200, nothing drawn over it), pauses when
//! the view leaves, the window is minimized or hidden to the tray, and
//! never plays at the same time as Soloist. With no YouTube track involved
//! all of this costs two uncontended locks per frame and no allocation.

use crate::router::{yt_start_mode, yt_tick, YtCmd, YtStart, YtTick};
use crate::source::{SourceKind, Track};
use crate::youtube::{YouTubeSource, YtVideo};
use crate::ytplayer::{PlayerState, YtEvent, MIN_H, MIN_W};
use crate::*;
use eframe::egui::{self, Align2, Color32, Pos2, Rect, Sense, Vec2};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const YT_NEEDS_VISIBLE: &str = "YouTube parçası için oynatıcı görünür olmalı";

/// Public watch link; used as the display uri of a YouTube track.
/// Seed for "similar songs" from a video: "Artist - Title" titles give both;
/// otherwise the channel (without " - Topic") stands in for the artist.
pub fn yt_seed(t: &Track) -> crate::genre_mix::Seed {
    let chan = t.artists.first().map(|a| a.0.trim_end_matches(" - Topic").to_string()).unwrap_or_default();
    let (artist, title) = match t.title.split_once(" - ") {
        Some((a, b)) if !a.trim().is_empty() && !b.trim().is_empty() => (a.trim().to_string(), b.trim().to_string()),
        _ => (chan, t.title.clone()),
    };
    // drop "(Official Video)", "[Lyrics]" and the like
    let title = title.split(['(', '[', '|']).next().unwrap_or(&title).trim().to_string();
    crate::genre_mix::Seed { uri: String::new(), name: title, artists: vec![artist], artist_id: String::new() }
}

pub fn yt_link(id: &str) -> String {
    format!("https://www.youtube.com/watch?v={id}")
}

#[derive(Default, Clone)]
pub struct YtSearch {
    pub q: String,
    pub loading: bool,
    pub res: Vec<YtVideo>,
    pub err: String,
}

#[derive(Default)]
pub struct Fallback {
    /// uri of the Spotify track being looked up
    pub busy: String,
    /// (YouTube track, Spotify title it stands in for, when offered)
    pub offer: Option<(Track, String, Instant)>,
}

/// Playback state of the YouTube engine as App drives it.
pub struct YtDrive {
    /// video id a continuation was already requested for
    pub continued: String,
    /// video id last written to the listening history
    pub recorded: String,
    /// the floating player was closed by the user (until Now Playing shows it again)
    pub pip_closed: bool,
    /// a load waiting for Soloist to stop: (track, auto hand-over, since)
    pending: Option<(Arc<Track>, bool, Instant)>,
    /// quick fade before a stop ends at
    stopping: Option<Instant>,
    pos_ms: u64,
    dur_ms: u64,
    /// soloist::now_ms() of the last position report
    pos_ts: f64,
    state: PlayerState,
    /// the end-of-track fade (DJ plan) has started
    faded: bool,
    /// already told the router this track is over
    advanced: bool,
    /// rise to the user volume over this many ms once it plays
    fade_in: Option<u32>,
    fading: bool,
    vol_sent: Option<u8>,
    paused_soloist: bool,
    /// the rect reserved for the player this frame (None = not on screen)
    pub slot: Option<Rect>,
    pub search: Arc<Mutex<YtSearch>>,
    pub search_due: Option<Instant>,
    pub searched: String,
    pub fallback: Arc<Mutex<Fallback>>,
}

impl Default for YtDrive {
    fn default() -> Self {
        YtDrive {
            pending: None,
            stopping: None,
            pos_ms: 0,
            dur_ms: 0,
            pos_ts: 0.0,
            state: PlayerState::Unstarted,
            faded: false,
            advanced: false,
            fade_in: None,
            fading: false,
            vol_sent: None,
            paused_soloist: false,
            slot: None,
            continued: String::new(),
            recorded: String::new(),
            pip_closed: false,
            search: Arc::default(),
            search_due: None,
            searched: String::new(),
            fallback: Arc::default(),
        }
    }
}

impl YtDrive {
    fn reset(&mut self, dur_ms: u64) {
        self.pos_ms = 0;
        self.dur_ms = dur_ms;
        self.pos_ts = soloist::now_ms();
        self.state = PlayerState::Unstarted;
        self.faded = false;
        self.advanced = false;
        self.fade_in = None;
        self.fading = false;
        self.vol_sent = None;
    }

    fn pos_now(&self) -> f64 {
        let p = self.pos_ms as f64;
        if self.state == PlayerState::Playing {
            p + (soloist::now_ms() - self.pos_ts).max(0.0)
        } else {
            p
        }
    }
}

fn dj_settings(s: &settings::Settings) -> dj_plan::Settings {
    dj_plan::Settings { crossfade_ms: s.xfade as f64 * 1000.0, smart: s.fade }
}

/// Small neutral "YouTube" source badge; returns its width.
pub fn yt_badge(ui: &egui::Ui, left_center: Pos2, size: f32) -> f32 {
    let g = ui.painter().layout_no_wrap("YouTube".into(), f_semi(size), WHITE);
    let r = Rect::from_min_size(Pos2::new(left_center.x, left_center.y - (size + 8.0) / 2.0), Vec2::new(g.size().x + 14.0, size + 8.0));
    ui.painter().rect_filled(r, r.height() / 2.0, Color32::from_white_alpha(30));
    ui.painter().rect_stroke(r, r.height() / 2.0, egui::Stroke::new(1.0, Color32::from_white_alpha(50)), egui::StrokeKind::Inside);
    ui.painter().galley(Pos2::new(r.left() + 7.0, r.center().y - g.size().y / 2.0), g, WHITE);
    r.width()
}

/// Centre square of a 16:9 thumbnail (uv).
const SQUARE_UV: Rect = Rect { min: Pos2 { x: 0.21875, y: 0.0 }, max: Pos2 { x: 0.78125, y: 1.0 } };

impl App {
    /// The YouTube track that is current, if any (cheap: None for Spotify).
    pub(crate) fn yt_now(&self) -> Option<Arc<Track>> {
        self.router.yt_track()
    }

    fn yt_volume(&self) -> u8 {
        if self.settings.bitperfect {
            100
        } else {
            self.dj.user_volume()
        }
    }

    /// Will the player be on screen this frame (Now Playing or mini, window shown)?
    fn yt_will_show(&self, ctx: &egui::Context) -> bool {
        let minimized = ctx.input(|i| i.viewport().minimized.unwrap_or(false));
        (self.view == View::Now || self.mini || !self.ytd.pip_closed) && !minimized && tray::window_shown()
    }

    fn yt_plan(&self) -> dj_plan::TransitionPlan {
        let side = dj_plan::Side::new(SourceKind::YouTube, self.ytd.dur_ms as f64);
        dj_plan::plan(&side, None, &dj_settings(&self.settings))
    }

    /// Soloist state as the UI should show it while a YouTube track is current.
    pub(crate) fn yt_display(&self, real: &soloist::State, t: &Track) -> soloist::State {
        let d = &self.ytd;
        let dur = if d.dur_ms > 0 { d.dur_ms } else { t.duration_ms } as f64;
        let mut s = real.clone();
        s.track = Some(soloist::Track {
            uri: yt_link(&t.id.id),
            name: t.title.clone(),
            artists: t.artist_names(),
            album: "YouTube".into(),
            cover_small: t.image.clone(),
            cover_large: if t.image_large.is_empty() { t.image.clone() } else { t.image_large.clone() },
            duration_ms: dur,
        });
        let busy = d.pending.is_some() || d.state == PlayerState::Buffering;
        s.status = match d.state {
            PlayerState::Playing => "playing",
            _ if busy => "buffering",
            _ => "paused",
        }
        .into();
        s.pos_ms = d.pos_ms as f64;
        s.pos_ts = d.pos_ts;
        s.speed = if d.state == PlayerState::Playing { 1.0 } else { 0.0 };
        s.context.clear();
        s.context_uri.clear();
        s.current_row = None;
        s.upcoming.clear();
        s.connected = true;
        s.is_active = true;
        s.error.clear();
        s.note.clear();
        s
    }

    /// Once per frame, before drawing: player events, router commands,
    /// queued loads, stops and the volume.
    pub(crate) fn yt_frame(&mut self, ctx: &egui::Context, frame: &eframe::Frame, real: &soloist::State) {
        // Spotify keeps its own history; YouTube plays go to Mood's
        if let Some(t) = self.yt_now() {
            if self.ytd.recorded != t.id.id {
                self.ytd.recorded = t.id.id.clone();
                crate::history::record(&t);
            }
            // a lone video: keep the music going with similar songs afterwards
            if self.ytd.continued != t.id.id && self.router.remaining() == 0 {
                self.ytd.continued = t.id.id.clone();
                self.genre.continue_after(yt_seed(&t), self.lastfm.api_key(), self.router.clone());
            }
        }
        if self.yt.alive() {
            for ev in self.yt.poll() {
                self.yt_event(ev);
            }
        }
        for c in self.router.take_yt_cmds() {
            match c {
                YtCmd::Load { track, auto, reveal } => {
                    self.ytd.stopping = None;
                    if reveal && !self.mini && self.view != View::Now {
                        self.go(View::Now);
                    }
                    self.ytd.reset(track.duration_ms);
                    self.ytd.paused_soloist = false;
                    self.ytd.pending = Some((track, auto, Instant::now()));
                }
                YtCmd::Stop { fade } => self.yt_stop(fade),
                YtCmd::Toggle => self.yt_toggle(),
                YtCmd::Prev => {
                    if self.ytd.pos_now() > 3000.0 || !self.router.yt_prev() {
                        self.yt_seek(0.0);
                    }
                }
            }
        }
        if let Some(t) = self.ytd.stopping {
            let now = Instant::now();
            if now >= t {
                self.yt_stop_now();
            } else {
                ctx.request_repaint_after(t - now);
            }
        }
        if let Some((track, auto, since)) = self.ytd.pending.clone() {
            // "playing" on another device is not heard here
            let busy = real.playing() && real.is_active;
            match yt_start_mode(auto, self.yt_will_show(ctx), busy, since.elapsed()) {
                YtStart::Wait => {
                    if !self.ytd.paused_soloist && since.elapsed() > Duration::from_millis(800) {
                        self.ytd.paused_soloist = true;
                        self.engine.cmd("pause");
                    }
                    ctx.request_repaint_after(Duration::from_millis(100));
                }
                YtStart::Play => self.yt_open(ctx, frame, &track, auto, true),
                YtStart::Cue => {
                    self.yt_open(ctx, frame, &track, false, false);
                    self.api.toast(if busy { "Spotify durdurulamadı; YouTube parçası beklemede".into() } else { YT_NEEDS_VISIBLE.into() });
                }
            }
        }
        if self.yt.alive() && self.ytd.stopping.is_none() && !self.ytd.fading && !self.ytd.faded && self.ytd.fade_in.is_none() {
            let v = self.yt_volume();
            if self.ytd.vol_sent != Some(v) {
                self.ytd.vol_sent = Some(v);
                self.yt.set_volume(v);
            }
        }
    }

    fn yt_open(&mut self, ctx: &egui::Context, frame: &eframe::Frame, t: &Track, auto: bool, play: bool) {
        self.ytd.pending = None;
        self.ytd.reset(t.duration_ms);
        let vol = self.yt_volume();
        // an automatic hand-over rises from low like the DJ does for Spotify
        let rise = (auto && play && self.settings.fade).then(|| self.yt_plan().fade_in_ms.round() as u32).filter(|ms| *ms > 0);
        let start_vol = if rise.is_some() { (vol as f32 * dj_plan::amp(dj_plan::IN_DEPTH_DB)).round() as u8 } else { vol };
        let r = if play { self.yt.load(ctx, frame, &t.id.id, 0, start_vol) } else { self.yt.cue(ctx, frame, &t.id.id, 0, start_vol) };
        match r {
            Ok(()) => {
                self.ytd.fade_in = rise;
                self.ytd.vol_sent = Some(start_vol);
                self.ytd.state = PlayerState::Buffering;
                if !play {
                    self.ytd.state = PlayerState::Unstarted;
                }
            }
            Err(e) => {
                self.api.toast(e.message());
                if e.skip_track() {
                    self.ytd.advanced = true;
                    self.router.yt_next(false);
                }
            }
        }
    }

    fn yt_event(&mut self, ev: YtEvent) {
        match ev {
            YtEvent::Time { pos_ms, dur_ms } => {
                self.ytd.pos_ms = pos_ms;
                self.ytd.pos_ts = soloist::now_ms();
                if dur_ms > 0 {
                    self.ytd.dur_ms = dur_ms;
                }
                if self.ytd.state == PlayerState::Playing && !self.ytd.advanced {
                    match yt_tick(&self.yt_plan(), pos_ms as f64, self.ytd.faded) {
                        YtTick::FadeOut(ms) => {
                            self.ytd.faded = true;
                            self.ytd.fading = true;
                            self.ytd.fade_in = None;
                            self.yt.fade_to(0, ms);
                        }
                        YtTick::Advance => {
                            self.ytd.advanced = true;
                            self.router.yt_next(false);
                        }
                        YtTick::None => {}
                    }
                }
            }
            YtEvent::State(s) => {
                self.ytd.state = s;
                self.ytd.pos_ts = soloist::now_ms();
                if s == PlayerState::Playing {
                    if let Some(ms) = self.ytd.fade_in.take() {
                        let v = self.yt_volume();
                        self.ytd.fading = true;
                        self.ytd.vol_sent = Some(v);
                        self.yt.fade_to(v, ms);
                    }
                }
                if s == PlayerState::Ended && !self.ytd.advanced {
                    self.ytd.advanced = true;
                    self.router.yt_next(false);
                }
            }
            YtEvent::FadeDone(v) => {
                self.ytd.fading = false;
                self.ytd.vol_sent = Some(v);
            }
            YtEvent::Error(e) => {
                self.api.toast(e.message());
                if e.skip_track() && !self.ytd.advanced {
                    self.ytd.advanced = true;
                    self.router.yt_next(false);
                }
            }
            YtEvent::AutoplayBlocked => self.api.toast("YouTube otomatik başlatılamadı; oynat düğmesine bas".into()),
            YtEvent::Ready => {}
        }
    }

    /// Router asked YouTube to go quiet: quick fade if it is audible, then stop.
    fn yt_stop(&mut self, fade: bool) {
        self.ytd.pending = None;
        let audible = self.yt.alive() && matches!(self.yt.state(), PlayerState::Playing | PlayerState::Buffering) && !self.ytd.faded;
        if fade && audible {
            let ms = if self.settings.fade { self.yt_plan().quick_fade_ms.max(250.0) as u32 } else { 250 };
            self.ytd.fading = true;
            self.yt.fade_to(0, ms);
            self.ytd.stopping = Some(Instant::now() + Duration::from_millis(ms as u64 + 60));
        } else {
            self.yt_stop_now();
        }
    }

    fn yt_stop_now(&mut self) {
        self.ytd.stopping = None;
        if self.yt.alive() {
            self.yt.pause();
            // no YouTube track is current or next: free the WebView (~480 MB)
            self.yt.destroy();
        }
        self.ytd.reset(0);
        self.router.yt_stopped();
    }

    /// Play/pause of the YouTube track (transport, Space, media keys, tray).
    pub(crate) fn yt_toggle(&mut self) {
        // play/pause brings a closed floating player back
        self.ytd.pip_closed = false;
        let Some(t) = self.yt_now() else { return };
        if self.ytd.pending.is_some() {
            return;
        }
        if !self.yt.alive() || self.yt.video_id() != t.id.id {
            // ended or freed: load it again (a click)
            self.ytd.reset(t.duration_ms);
            self.ytd.pending = Some((t, false, Instant::now()));
            return;
        }
        match self.yt.state() {
            PlayerState::Playing | PlayerState::Buffering => self.yt.pause(),
            _ => {
                if self.ytd.faded {
                    // paused during the end fade: come back at full volume
                    self.ytd.faded = false;
                }
                if !self.yt.play() {
                    self.api.toast(YT_NEEDS_VISIBLE.into());
                }
            }
        }
    }

    /// Seek in whichever engine has the current track.
    pub(crate) fn seek_to(&mut self, ms: f64) {
        if self.yt_now().is_some() {
            self.yt_seek(ms);
            return;
        }
        self.engine.cmd_with("seek", serde_json::json!({"position_ms": ms}));
        let mut s = self.engine.state.lock().unwrap();
        s.pos_ms = ms;
        s.pos_ts = soloist::now_ms();
    }

    fn yt_seek(&mut self, ms: f64) {
        self.yt.seek(ms.max(0.0) as u64);
        self.ytd.pos_ms = ms.max(0.0) as u64;
        self.ytd.pos_ts = soloist::now_ms();
        let p = self.yt_plan();
        if self.ytd.faded && ms < p.fade_out_start_ms {
            // seeked back out of the end fade
            self.ytd.faded = false;
            self.ytd.fading = false;
        }
        self.ytd.advanced = false;
    }

    /// Pause whichever engine plays (sleep timer, media keys).
    pub(crate) fn pause_current(&mut self) {
        if self.yt_now().is_some() {
            self.ytd.pending = None;
            self.yt.pause();
        } else {
            self.engine.cmd("pause");
        }
    }

    /// Floating player (bottom right, above the bar) while a video plays and
    /// neither Now Playing nor the mini player shows it. YouTube may only play
    /// while its player is visible, so this keeps the music going on other pages.
    pub(crate) fn yt_pip(&mut self, ui: &mut egui::Ui, win: Rect, bar: Rect) {
        if self.ytd.slot.is_some() {
            // Now Playing / mini player placed it this frame
            self.ytd.pip_closed = false;
            return;
        }
        if self.ytd.pip_closed || !self.yt.alive() {
            return;
        }
        let Some(t) = self.yt_now() else { return };
        let (w, h, head) = (356.0, 200.0, 34.0);
        let video = Rect::from_min_size(Pos2::new(win.right() - 24.0 - w, bar.top() - 14.0 - h), Vec2::new(w, h));
        let card = Rect::from_min_max(video.min - Vec2::new(0.0, head), video.max);
        let p = ui.painter().clone();
        tinted_shadow(&p, card, 16.0, Color32::BLACK, 1.0);
        p.rect_filled(card, 16.0, Color32::from_rgb(26, 26, 29));
        // header: title, open Now Playing, close (pauses)
        let close_c = Pos2::new(card.right() - 18.0, card.top() + head / 2.0);
        let open_c = Pos2::new(close_c.x - 30.0, close_c.y);
        let g = wrapped(ui, &t.title, f_semi(12.5), WHITE, w - 90.0, 1);
        p.galley(Pos2::new(card.left() + 12.0, card.top() + (head - g.size().y) / 2.0), g, WHITE);
        if icon_btn(ui, "yt-pip-open", open_c, 13.0, I_EXPAND, 12.0, dim()) {
            self.acts.push(Act::Go(View::Now));
        }
        if icon_btn(ui, "yt-pip-close", close_c, 13.0, "\u{E711}", 11.0, dim()) {
            self.ytd.pip_closed = true;
            return;
        }
        self.ytd.slot = Some(video);
    }

    /// End of frame: put the player where the view reserved room for it, or
    /// pause + hide it. Popups and dialogs cannot be drawn over it, so it
    /// steps aside (paused) while one would be covered.
    pub(crate) fn yt_place(&mut self, ctx: &egui::Context) {
        let slot = self.ytd.slot.take();
        if !self.yt.alive() {
            return;
        }
        let (minimized, pressed) = ctx.input(|i| (i.viewport().minimized.unwrap_or(false), i.pointer.any_pressed()));
        if pressed {
            // a click into the player took keyboard focus; a click in Mood gives it back
            self.yt.focus_parent();
        }
        let covered = |r: Rect| self.dialog.is_some() || self.palette.open || (self.pop.is_some() && self.pop_rect.intersects(r));
        match slot {
            Some(r) if !minimized && !covered(r) => {
                self.yt.set_rect(r, ctx.pixels_per_point());
                self.yt.show();
            }
            _ => self.yt.pause_and_hide(),
        }
    }

    /// Before the window goes to the tray or is minimized.
    pub(crate) fn yt_window_hidden(&mut self) {
        if self.yt.alive() {
            self.yt.pause_and_hide();
        }
    }

    /// Image with a crop (uv), placeholder until loaded.
    pub(crate) fn img_uv(&mut self, ui: &egui::Ui, url: &str, rect: Rect, r: f32, uv: Rect) {
        let need = (rect.width().max(rect.height()) * ui.ctx().pixels_per_point()).ceil() as u32;
        let px = [64u32, 96, 128, 192, 256, 384, 512, 640].into_iter().find(|b| *b >= need * 2).unwrap_or(640);
        match self.images.get(url, px) {
            Some(id) => {
                egui::Image::new((id, rect.size())).uv(uv).corner_radius(r).paint_at(ui, rect);
            }
            None => {
                ui.painter().rect_filled(rect, r, Color32::from_white_alpha(16));
            }
        }
    }

    /// Square artwork of a video (centre of its 16:9 thumbnail).
    pub(crate) fn yt_art(&mut self, ui: &egui::Ui, url: &str, rect: Rect, r: f32) {
        self.img_uv(ui, url, rect, r, SQUARE_UV);
    }

    // ------------------------------------------------------------ Now Playing

    /// Now Playing body for a YouTube track: "Kapak" (cover big, the live
    /// player in the corner at 356×200) or "Video" (player instead of the cover).
    pub(crate) fn np_youtube(&mut self, ui: &mut egui::Ui, st: &soloist::State, rect: Rect, art: Rect, ca_right: f32, bar: Rect) {
        self.lyrics_full = false;
        let large = self.settings.yt_video_large;
        let pr = Rect::from_min_size(Pos2::new(ca_right - 40.0 - 22.0 - 14.0 - 100.0, rect.top() + 18.0), Vec2::new(100.0, 36.0));
        if pill_btn(ui, "np-video", pr, I_PLAY, "Video", large.then(|| rgb(self.accent))) {
            self.settings.yt_video_large = !large;
            self.settings.save();
        }
        let Some(t) = st.track.as_ref() else { return };
        let (player, text_top, text_bottom, tx, tw) = if large {
            let w = (ca_right - 48.0 - art.left()).min(art.height() * 16.0 / 9.0).max(MIN_W);
            let h = (w * 9.0 / 16.0).max(MIN_H);
            let p = Rect::from_min_size(art.min, Vec2::new(w, h));
            (p, p.bottom() + 16.0, bar.top() - 10.0, art.left(), w)
        } else {
            let tx = art.right() + 48.0;
            let tw = (ca_right - 48.0 - tx).max(160.0);
            // the text column, or over the cover's corner when the column is too narrow
            let px = if tw >= MIN_W { tx } else { (ca_right - 24.0 - MIN_W).max(art.left()) };
            let p = Rect::from_min_size(Pos2::new(px, art.bottom() - MIN_H), Vec2::new(MIN_W, MIN_H));
            (p, art.top() + 4.0, p.top() - 14.0, tx, tw)
        };
        // reserve the rect (the native player covers it; nothing else goes there)
        ui.allocate_rect(player, Sense::hover());
        // backdrop under the native player (seen only while it is hidden)
        ui.painter().rect_filled(player, 12.0, Color32::from_black_alpha(160));
        ui.painter().text(player.center(), Align2::CENTER_CENTER, I_PLAY, f_icon(28.0), Color32::from_white_alpha(70));

        let mut y = text_top;
        if text_bottom - y >= 44.0 {
            let bw = yt_badge(ui, Pos2::new(tx, y + 10.0), 11.0);
            self.yt_heart(ui, "np-heart-yt", Pos2::new(tx + bw + 22.0, y + 10.0), 15.0, WHITE);
            y += 30.0;
            let room = text_bottom - y;
            let (size, rows) = if large { (26.0, 1) } else if room > 180.0 { (46.0, 2) } else if room > 120.0 { (34.0, 2) } else { (28.0, 1) };
            let g = wrapped(ui, &t.name, f_serif(size), WHITE, tw, rows);
            let h = g.size().y;
            if y + h <= text_bottom {
                ui.painter().galley(Pos2::new(tx, y), g, WHITE);
                y += h + 6.0;
                let g = wrapped(ui, &t.artists, f_reg(if large { 16.0 } else { 20.0 }), Color32::from_white_alpha(215), tw, 1);
                if y + g.size().y <= text_bottom {
                    ui.painter().galley(Pos2::new(tx, y), g, WHITE);
                }
            }
        }
        let settled = self.np_from.is_none() && self.np_leave.is_none() && self.np_alpha >= 0.99 && self.lyr_t <= 0.0;
        if settled {
            self.ytd.slot = Some(player);
        }
    }

    // ------------------------------------------------------------ mini player

    /// Mini player layout with a video: (player, glass card). The window is
    /// widened so the player is at least 356×200.
    pub(crate) fn mini_layout_yt(rect: Rect) -> (Rect, Rect) {
        let pad = 12.0;
        let w = (rect.width() - 2.0 * pad).max(MIN_W);
        let h = (w * 9.0 / 16.0).max(MIN_H);
        let video = Rect::from_min_size(Pos2::new(rect.center().x - w / 2.0, rect.top() + 44.0), Vec2::new(w, h));
        let card = Rect::from_min_max(Pos2::new(rect.left() + pad, video.bottom() + 10.0), Pos2::new(rect.right() - pad, (video.bottom() + 160.0).max(rect.bottom() - pad)));
        (video, card)
    }

    /// Width of the mini window (wider while a video is current).
    pub(crate) fn mini_width(&self) -> f32 {
        if self.yt_now().is_some() {
            MIN_W + 28.0
        } else {
            360.0
        }
    }

    pub(crate) fn mini_video(&mut self, ui: &mut egui::Ui, rect: Rect, video: Rect) {
        if rect.width() < MIN_W + 24.0 && self.mini_anim.is_none() {
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::InnerSize(Vec2::new(MIN_W + 28.0, rect.height().max(520.0))));
        }
        ui.allocate_rect(video, Sense::hover());
        ui.painter().rect_filled(video, 12.0, Color32::from_black_alpha(160));
        ui.painter().text(video.center(), Align2::CENTER_CENTER, I_PLAY, f_icon(24.0), Color32::from_white_alpha(70));
        if self.mini_anim.is_none() {
            self.ytd.slot = Some(video);
        }
    }

    // ------------------------------------------------------------ search

    pub(crate) fn yt_ready(&self) -> bool {
        self.settings.youtube_enabled && !self.settings.youtube_key.is_empty()
    }

    /// The search text changed (`now` = Enter): YouTube searches after a
    /// longer pause than Spotify (each search costs 100 of 10,000 daily units).
    pub(crate) fn yt_search_typed(&mut self, now: bool) {
        if !self.yt_ready() {
            return;
        }
        self.ytd.search_due = Some(Instant::now() + if now { Duration::ZERO } else { Duration::from_millis(1200) });
    }

    /// Called every frame (cheap unless a search is due).
    pub(crate) fn yt_search_poll(&mut self, ctx: &egui::Context) {
        let Some(due) = self.ytd.search_due else { return };
        let now = Instant::now();
        if now < due {
            ctx.request_repaint_after(due - now);
            return;
        }
        self.ytd.search_due = None;
        let q = self.search_text.trim().to_string();
        if q == self.ytd.searched || !self.yt_ready() {
            return;
        }
        self.ytd.searched = q.clone();
        let slot = self.ytd.search.clone();
        if q.chars().count() < 2 {
            *slot.lock().unwrap() = YtSearch::default();
            return;
        }
        {
            let mut s = slot.lock().unwrap();
            s.q = q.clone();
            s.loading = true;
            s.err.clear();
        }
        let src = YouTubeSource::from_settings(&self.settings);
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            // a pasted link costs 1 unit (videos.list) instead of a 100-unit search
            let r = match crate::youtube::video_id_from_url(&q) {
                Some(id) => src.videos(&[id]).and_then(|v| if v.is_empty() { Err("Bu YouTube videosu bulunamadı (silinmiş ya da gizli olabilir).".into()) } else { Ok(v) }),
                None => src.search_videos(&q, 10, false),
            };
            let mut s = slot.lock().unwrap();
            if s.q != q {
                return;
            }
            s.loading = false;
            match r {
                Ok(v) => s.res = v,
                Err(e) => {
                    s.res.clear();
                    s.err = e;
                }
            }
            ctx.request_repaint();
        });
    }

    /// "YouTube" section under the Spotify results.
    pub(crate) fn yt_search_section(&mut self, ui: &mut egui::Ui, current: &str) {
        if !self.yt_ready() {
            return;
        }
        let s = self.ytd.search.lock().unwrap().clone();
        if s.q.is_empty() {
            return;
        }
        ui.add_space(26.0);
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new("YouTube").font(f_serif(27.0)).color(WHITE));
        });
        ui.add_space(10.0);
        if s.loading {
            ui.label(egui::RichText::new("YouTube'da aranıyor…").font(f_reg(14.0)).color(dim()));
        }
        if !s.err.is_empty() {
            let g = wrapped(ui, &s.err, f_reg(13.5), Color32::from_rgb(255, 170, 150), ui.available_width().min(620.0), 3);
            let (r, _) = ui.allocate_exact_size(g.size() + Vec2::new(0.0, 8.0), Sense::hover());
            ui.painter().galley(r.min, g, WHITE);
        }
        if !s.loading && s.err.is_empty() && s.res.is_empty() {
            ui.label(egui::RichText::new(format!("“{}” için YouTube'da sonuç yok", s.q)).font(f_reg(14.0)).color(dim()));
        }
        ui.spacing_mut().item_spacing.y = 0.0;
        let accent = rgb(self.accent);
        for (i, v) in s.res.iter().enumerate() {
            let w = ui.available_width();
            let (r, resp) = ui.allocate_exact_size(Vec2::new(w, 64.0), Sense::click());
            if !ui.is_rect_visible(r) {
                continue;
            }
            let add_r = Rect::from_center_size(Pos2::new(r.right() - 70.0, r.center().y), Vec2::new(122.0, 32.0));
            // "Listeye ekle" sits left of "Sıraya ekle"
            let list_r = add_r.translate(Vec2::new(-132.0, 0.0));
            let hovered = resp.hovered() || ui.ctx().pointer_hover_pos().is_some_and(|p| add_r.contains(p) || list_r.contains(p));
            let playing = current == yt_link(&v.id);
            if hovered || playing {
                ui.painter().rect_filled(r, 10.0, Color32::from_white_alpha(if hovered { 20 } else { 12 }));
            }
            let th = Rect::from_min_size(Pos2::new(r.left() + 12.0, r.top() + 8.0), Vec2::new(85.0, 48.0));
            self.img(ui, &v.thumb, 0, th, 6.0);
            if !v.embeddable {
                ui.painter().rect_filled(th, 6.0, Color32::from_black_alpha(150));
            }
            if hovered && v.embeddable {
                ui.painter().circle_filled(th.center(), 14.0, Color32::from_black_alpha(140));
                ui.painter().text(th.center() + Vec2::new(1.0, 0.0), Align2::CENTER_CENTER, I_PLAY, f_icon(12.0), WHITE);
            }
            let x0 = th.right() + 14.0;
            let tw = (list_r.left() - 70.0 - x0).max(80.0);
            let (c1, c2) = if v.embeddable { (if playing { accent } else { WHITE }, dim()) } else { (Color32::from_white_alpha(90), Color32::from_white_alpha(60)) };
            let g = wrapped(ui, &v.title, f_semi(15.0), c1, tw, 1);
            ui.painter().galley(Pos2::new(x0, r.top() + 13.0), g, WHITE);
            let sub = if v.embeddable { v.channel.clone() } else { format!("{} · dışarıda oynatmaya kapalı", v.channel) };
            let g = wrapped(ui, &sub, f_reg(13.0), c2, tw, 1);
            ui.painter().galley(Pos2::new(x0, r.top() + 35.0), g, WHITE);
            if v.duration_ms > 0 {
                ui.painter().text(Pos2::new(list_r.left() - 16.0, r.center().y), Align2::RIGHT_CENTER, fmt_ms(v.duration_ms as f64), f_mono(12.5), faint());
            }
            if !v.embeddable {
                continue;
            }
            self.yt_result_menus(ui, &resp, &v.id, list_r, v);
            if pill_btn(ui, &format!("yt-add-{i}"), add_r, menus::I_ADD, "Sıraya ekle", None) {
                self.router.enqueue(v.to_track());
                self.api.toast(format!("Sıraya eklendi: {}", v.title));
            } else if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                self.router.play(vec![v.to_track()], 0);
            }
        }
        ui.spacing_mut().item_spacing.y = 8.0;
    }

    // ------------------------------------------------------------ smart fallback

    /// A greyed-out (unplayable) Spotify track was clicked: look for it on
    /// YouTube and offer the best match. Nothing plays without a click.
    pub(crate) fn yt_fallback(&mut self, row: &webapi::TrackRow) {
        if !self.yt_ready() {
            return;
        }
        {
            let mut f = self.ytd.fallback.lock().unwrap();
            if f.busy == row.uri {
                return;
            }
            f.busy = row.uri.clone();
            f.offer = None;
        }
        self.api.toast("Spotify'da çalınamıyor; YouTube'da aranıyor…".into());
        let target = Track::from(row);
        let q = format!("{} {}", target.artists.first().map_or("", |a| a.0.as_str()), target.title).trim().to_string();
        let src = YouTubeSource::from_settings(&self.settings);
        let (slot, api, ctx) = (self.ytd.fallback.clone(), self.api.clone(), self.ctx.clone());
        std::thread::spawn(move || {
            let res = src.search_videos(&q, 8, true);
            let found = res.map(|vids| {
                let vids: Vec<YtVideo> = vids.into_iter().filter(|v| v.embeddable).collect();
                // the videos' own candidates keep the channel ("- Topic" bonus)
                let cands: Vec<matcher::Candidate> = vids.iter().map(YtVideo::candidate).collect();
                matcher::best_match(&matcher::Candidate::from_track(&target), &cands).and_then(|(i, _)| vids.get(i).map(YtVideo::to_track))
            });
            {
                let mut f = slot.lock().unwrap();
                if f.busy != target.id.id {
                    return;
                }
                f.busy.clear();
                if let Ok(Some(t)) = &found {
                    f.offer = Some((t.clone(), target.title.clone(), Instant::now()));
                }
            }
            // (toast takes the store lock: never while holding ours)
            match found {
                Ok(Some(_)) => {}
                Ok(None) => api.toast("YouTube'da eşleşen bir sürüm bulunamadı".into()),
                Err(e) => api.toast(e),
            }
            ctx.request_repaint();
        });
    }

    /// The "YouTube'da bulundu: … Çal?" card.
    pub(crate) fn draw_yt_offer(&mut self, ui: &egui::Ui, screen: Rect, bar: Rect) {
        let offer = {
            let f = self.ytd.fallback.lock().unwrap();
            match &f.offer {
                Some((t, _, at)) => Some((t.clone(), *at)),
                None => None,
            }
        };
        let Some((t, at)) = offer else { return };
        const LIFE: f32 = 14.0;
        if at.elapsed().as_secs_f32() > LIFE {
            self.ytd.fallback.lock().unwrap().offer = None;
            return;
        }
        let ctx = ui.ctx().clone();
        ctx.request_repaint_after(Duration::from_millis(500));
        let msg = format!("YouTube'da bulundu: {} · {}. Çal?", t.title, t.artist_names());
        let g = wrapped(ui, &msg, f_semi(13.5), WHITE, 420.0, 2);
        let size = Vec2::new(g.size().x + 44.0 + 190.0, (g.size().y + 26.0).max(52.0));
        let base_y = if self.mini { screen.bottom() - 70.0 } else { bar.top() - 44.0 - size.y / 2.0 };
        let mut r = Rect::from_center_size(Pos2::new(screen.center().x, base_y), size);
        if self.yt.occludes(r) {
            r = Rect::from_center_size(Pos2::new(screen.center().x, screen.top() + 60.0 + size.y / 2.0), size);
        }
        let mut play = false;
        let mut close = false;
        egui::Area::new(egui::Id::new("yt-offer")).order(egui::Order::Foreground).fixed_pos(r.min).interactable(true).show(&ctx, |ui| {
            ui.set_min_size(r.size());
            glass_under(ui, r, 20.0);
            ui.painter().galley(Pos2::new(r.left() + 22.0, r.center().y - g.size().y / 2.0), g, WHITE);
            let pr = Rect::from_min_size(Pos2::new(r.right() - 186.0, r.center().y - 17.0), Vec2::new(78.0, 34.0));
            let cr = Rect::from_min_size(Pos2::new(r.right() - 100.0, r.center().y - 17.0), Vec2::new(86.0, 34.0));
            if pill_btn(ui, "yt-offer-play", pr, I_PLAY, "Çal", Some(rgb(self.accent))) {
                play = true;
            }
            if pill_btn(ui, "yt-offer-no", cr, extras::I_CLOSE, "Vazgeç", None) {
                close = true;
            }
        });
        if play || close {
            self.ytd.fallback.lock().unwrap().offer = None;
        }
        if play {
            self.router.play(vec![t], 0);
        }
    }
}
