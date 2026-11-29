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
pub const FOUND_ON_SPOTIFY: &str = "Spotify'da bulundu, oradan çalıyor";
/// Longest a video waits for its Spotify lookup before it plays anyway.
const LOOKUP_WAIT: Duration = Duration::from_secs(4);

/// Public watch link; used as the display uri of a YouTube track.
/// Seed for "similar songs" from a video: "Artist - Title" titles give both;
/// otherwise the channel (without " - Topic") stands in for the artist.
pub fn yt_seed(t: &Track) -> crate::genre_mix::Seed {
    let (artist, title) = crate::youtube::artist_title(&t.title, t.artists.first().map_or("", |a| a.0.as_str()));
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

/// Width a Spotify row reserves for the "YouTube" chip (see `yt_alt_chip`).
pub const YT_CHIP_W: f32 = 84.0;

/// YouTube's part of the merged "Şarkılar" search list.
#[derive(Default, Debug, PartialEq)]
pub struct YtSongs {
    /// per Spotify row: the video of the same song (playable ones only)
    pub alt: Vec<Option<YtVideo>>,
    /// videos that are no Spotify song of the list, in YouTube's order
    pub extra: Vec<YtVideo>,
    pub loading: bool,
    pub err: String,
}

impl YtSongs {
    pub fn any_alt(&self) -> bool {
        self.alt.iter().any(Option::is_some)
    }
}

/// Last merge (key = hash of both result lists), so matching runs once per change.
static SONGS: Mutex<Option<(u64, Arc<YtSongs>)>> = Mutex::new(None);

/// Pair YouTube's results with Spotify's: a video that is the same song as a
/// Spotify row (matcher score ≥ MATCH_MIN, one-to-one) becomes that row's
/// "YouTube" chip; the rest are listed after the Spotify songs. A video that
/// can't be embedded and is a duplicate of a Spotify song is dropped.
pub fn merge_songs(rows: &[webapi::TrackRow], vids: &[YtVideo], loading: bool, err: &str) -> YtSongs {
    let targets: Vec<matcher::Candidate> = rows.iter().map(|r| matcher::Candidate::from_track(&Track::from(r))).collect();
    let ok: Vec<usize> = (0..vids.len()).filter(|&i| vids[i].embeddable).collect();
    let cands: Vec<matcher::Candidate> = ok.iter().map(|&i| vids[i].candidate()).collect();
    let (of, rest) = matcher::pair_up(&targets, &cands, matcher::MATCH_MIN);
    let alt = of.into_iter().map(|c| c.map(|c| vids[ok[c]].clone())).collect();
    let mut extra_idx: Vec<usize> = rest.into_iter().map(|c| ok[c]).collect();
    for (i, v) in vids.iter().enumerate() {
        // (any Spotify row as the target: the video's own candidate keeps the channel)
        let dup = targets.iter().any(|t| matcher::score(t, &v.candidate()) >= matcher::MATCH_MIN);
        if !v.embeddable && !dup {
            extra_idx.push(i);
        }
    }
    extra_idx.sort_unstable();
    YtSongs { alt, extra: extra_idx.into_iter().map(|i| vids[i].clone()).collect(), loading, err: err.to_string() }
}

#[cfg(test)]
mod merge_tests {
    use super::*;

    fn row(name: &str, artist: &str, secs: u64) -> webapi::TrackRow {
        webapi::TrackRow { uri: format!("spotify:track:{name}"), name: name.into(), artists: vec![(artist.into(), String::new())], duration_ms: secs * 1000, ..Default::default() }
    }

    fn vid(id: &str, title: &str, channel: &str, secs: u64, embeddable: bool) -> YtVideo {
        YtVideo { id: id.into(), title: title.into(), channel: channel.into(), duration_ms: secs * 1000, embeddable, ..Default::default() }
    }

    #[test]
    fn matched_video_becomes_chip_rest_follows() {
        let rows = vec![row("Şımarık", "Tarkan", 233), row("Kuzu Kuzu", "Tarkan", 245)];
        let vids = vec![
            vid("a", "Tarkan - Şımarık (Official Video)", "Tarkan", 236, true),
            vid("b", "Tarkan - Live in Concert 2010", "Tarkan", 3600, true),
            vid("c", "Tarkan - Kuzu Kuzu (Official Video)", "Tarkan", 247, false),
            vid("d", "Tarkan Interview", "Some TV", 900, false),
        ];
        let m = merge_songs(&rows, &vids, false, "");
        assert_eq!(m.alt[0].as_ref().map(|v| v.id.as_str()), Some("a"));
        // the only Kuzu Kuzu video can't be embedded: no chip, and not listed twice
        assert!(m.alt[1].is_none());
        let extra: Vec<&str> = m.extra.iter().map(|v| v.id.as_str()).collect();
        assert_eq!(extra, vec!["b", "d"]);
        assert!(m.any_alt());
    }

    #[test]
    fn no_spotify_rows_lists_everything() {
        let vids = vec![vid("a", "Song", "X", 200, true), vid("b", "Other", "Y", 200, false)];
        let m = merge_songs(&[], &vids, true, "kota");
        assert_eq!(m.extra.len(), 2);
        assert!(m.loading);
        assert_eq!(m.err, "kota");
    }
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
    /// the rect Now Playing / the mini player reserved this frame
    pub slot: Option<Rect>,
    /// the floating player's video rect this frame (a page is shown)
    pip: Option<Rect>,
    pub search: Arc<Mutex<YtSearch>>,
    pub search_due: Option<Instant>,
    pub searched: String,
    pub fallback: Arc<Mutex<Fallback>>,
    /// "Mümkünse Spotify'dan çal": video id being looked up on Spotify (the
    /// load waits; no WebView yet)
    checking: Option<(String, Instant)>,
    /// lookup answer: (video id, Spotify track if confidently the same song)
    lookup: Arc<Mutex<Option<(String, Option<webapi::TrackRow>)>>>,
    /// videos the user wants as videos (fallback offer, "Videoyu aç")
    force_video: std::collections::HashSet<String>,
    /// a video now playing as its Spotify track: (Spotify uri, video, since)
    swapped: Option<(String, Track, Instant)>,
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
            pip: None,
            continued: String::new(),
            recorded: String::new(),
            pip_closed: false,
            search: Arc::default(),
            search_due: None,
            searched: String::new(),
            fallback: Arc::default(),
            checking: None,
            lookup: Arc::default(),
            force_video: Default::default(),
            swapped: None,
        }
    }
}

/// Where the YouTube player goes this frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Place {
    /// the rect Now Playing / the mini player reserved
    Main,
    /// the floating player (bottom right, above the bar)
    Pip,
    /// paused + hidden
    Hidden,
}

/// The one rule for placing the player. `main`: Now Playing or the mini
/// player reserved a rect this frame; `pip_ok`: the floating player was
/// laid out (no main rect, not the mini player, not closed with ×);
/// `shown`: the window is on screen (not minimized, not in the tray);
/// `covered`: a dialog/palette/menu would be drawn over it.
pub fn place(alive: bool, main: bool, pip_ok: bool, shown: bool, covered: bool) -> Place {
    if !alive || !shown || covered {
        Place::Hidden
    } else if main {
        Place::Main
    } else if pip_ok {
        Place::Pip
    } else {
        Place::Hidden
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn player_placement() {
        // Now Playing / mini player first
        assert_eq!(place(true, true, false, true, false), Place::Main);
        // Now Playing collapsed: the floating player takes over, no pause
        assert_eq!(place(true, false, true, true, false), Place::Pip);
        // × closed it (no floating rect): paused + hidden
        assert_eq!(place(true, false, false, true, false), Place::Hidden);
        // minimized / tray, or a dialog over it: paused + hidden
        assert_eq!(place(true, true, true, false, false), Place::Hidden);
        assert_eq!(place(true, false, true, true, true), Place::Hidden);
        // no WebView: nothing to place
        assert_eq!(place(false, true, true, true, false), Place::Hidden);
    }

    #[test]
    fn seed_from_video_title() {
        let t = crate::youtube::YtVideo { id: "F05Vugxb_c0".into(), title: "Serdar Ortaç - MESAFE (Official Video)".into(), channel: "Poll Production".into(), ..Default::default() }.to_track();
        let s = yt_seed(&t);
        assert_eq!((s.name.as_str(), s.artists[0].as_str()), ("MESAFE", "Serdar Ortaç"));
    }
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

    /// Can the player be on screen this frame (Now Playing, the mini player
    /// or the floating player; window shown; no dialog over it)?
    fn yt_can_show(&self, ctx: &egui::Context) -> bool {
        let minimized = ctx.input(|i| i.viewport().minimized.unwrap_or(false));
        let covered = self.dialog.is_some() || self.palette.open;
        (self.view == View::Now || self.mini || !self.ytd.pip_closed) && !minimized && !covered && tray::window_shown()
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
        if let Some((sh, rep)) = self.router.modes() {
            s.shuffle = sh;
            s.repeat = rep;
        }
        s
    }

    /// The state the UI shows: the YouTube track while one is current; for a
    /// mixed list Mood's own shuffle/repeat (Soloist only sees its group).
    /// None = show Soloist's state as it is (Spotify-only: no copy).
    pub(crate) fn display_state(&self, real: &soloist::State, yt: Option<&Arc<Track>>) -> Option<soloist::State> {
        if let Some(t) = yt {
            return Some(self.yt_display(real, t));
        }
        let (sh, rep) = self.router.modes().filter(|(sh, rep)| *sh != real.shuffle || *rep != real.repeat)?;
        let mut s = real.clone();
        s.shuffle = sh;
        s.repeat = rep;
        Some(s)
    }

    /// What stats and Last.fm record for a video: the song's artist and
    /// title parsed from it (not the raw upload title / channel).
    pub(crate) fn yt_listen(disp: &soloist::State, t: &Track) -> soloist::State {
        let mut s = disp.clone();
        let seed = yt_seed(t);
        if let Some(tr) = s.track.as_mut() {
            tr.name = seed.name;
            tr.artists = seed.artists.join(", ");
            tr.album.clear();
        }
        s
    }

    // ------------------------------------------------------------ prefer Spotify

    /// Should this video be looked up on Spotify before it plays?
    fn prefer_spotify(&self, t: &Track) -> bool {
        self.settings.yt_prefer_spotify && !self.ytd.force_video.contains(&t.id.id) && self.router.yt_from_list() && self.api.store.lock().unwrap().logged_in
    }

    /// Play the Spotify match instead of the video (no WebView is made).
    fn yt_swap(&mut self, video: &Arc<Track>, row: webapi::TrackRow) -> bool {
        let sp = Track::from(&row);
        if !self.router.swap_to_spotify(&video.id.id, sp) {
            return false;
        }
        self.ytd.pending = None;
        self.ytd.checking = None;
        self.ytd.reset(0);
        if self.yt.alive() {
            self.yt.pause();
        }
        // (views ask for a lone Spotify song's continuation; this one came as a video)
        if self.router.remaining() == 0 {
            self.genre.continue_after(crate::genre_mix::Seed::from_row(&row), self.lastfm.api_key(), self.router.clone());
        }
        self.ytd.swapped = Some((row.uri.clone(), (**video).clone(), Instant::now()));
        true
    }

    /// Look the video up on Spotify in the background (answer in `lookup`).
    fn yt_lookup(&mut self, video: &Arc<Track>) {
        let id = video.id.id.clone();
        self.ytd.checking = Some((id.clone(), Instant::now()));
        let (api, slot, ctx, v) = (self.api.clone(), self.ytd.lookup.clone(), self.ctx.clone(), (**video).clone());
        std::thread::spawn(move || {
            let found = match crate::yt_prefer::search(&api, &v) {
                Ok(f) => {
                    crate::yt_prefer::remember(&id, f.clone());
                    f
                }
                // trouble: the video plays, nothing is remembered
                Err(_) => None,
            };
            *slot.lock().unwrap() = Some((id, found));
            ctx.request_repaint();
        });
    }

    /// "Videoyu aç": back to the video of a song that plays from Spotify.
    fn yt_open_video(&mut self) {
        let Some((uri, video, _)) = self.ytd.swapped.take() else { return };
        self.ytd.force_video.insert(video.id.id.clone());
        if !self.router.swap_to_video(&uri, video) {
            self.api.toast("Bu şarkı artık çalmıyor".into());
        }
    }

    /// The "Spotify'da bulundu, oradan çalıyor · Videoyu aç" card.
    fn draw_swapped(&mut self, ui: &egui::Ui, screen: Rect, bar: Rect) {
        let Some((_, _, at)) = &self.ytd.swapped else { return };
        const LIFE: f32 = 10.0;
        let e = at.elapsed().as_secs_f32();
        if e > LIFE {
            self.ytd.swapped = None;
            return;
        }
        let ctx = ui.ctx().clone();
        ctx.request_repaint_after(Duration::from_millis(500));
        let g = wrapped(ui, FOUND_ON_SPOTIFY, f_semi(13.5), WHITE, 380.0, 1);
        let size = Vec2::new(g.size().x + 44.0 + 196.0, 52.0);
        let base_y = if self.mini { screen.bottom() - 70.0 } else { bar.top() - 44.0 - size.y / 2.0 };
        let mut r = Rect::from_center_size(Pos2::new(screen.center().x, base_y), size);
        if self.yt.occludes(r) {
            r = Rect::from_center_size(Pos2::new(screen.center().x, screen.top() + 60.0 + size.y / 2.0), size);
        }
        let (mut open, mut close) = (false, false);
        egui::Area::new(egui::Id::new("yt-swapped")).order(egui::Order::Foreground).fixed_pos(r.min).interactable(true).show(&ctx, |ui| {
            ui.set_min_size(r.size());
            glass_under(ui, r, 20.0);
            ui.painter().galley(Pos2::new(r.left() + 22.0, r.center().y - g.size().y / 2.0), g, WHITE);
            let pr = Rect::from_min_size(Pos2::new(r.right() - 186.0, r.center().y - 17.0), Vec2::new(124.0, 34.0));
            let cr = Rect::from_center_size(Pos2::new(r.right() - 32.0, r.center().y), Vec2::splat(30.0));
            open = pill_btn(ui, "yt-swapped-open", pr, I_PLAY, "Videoyu aç", None);
            close = icon_btn(ui, "yt-swapped-close", cr.center(), 14.0, extras::I_CLOSE, 10.0, dim());
        });
        if open {
            self.yt_open_video();
        } else if close {
            self.ytd.swapped = None;
        }
    }

    /// Once per frame, before drawing: player events, router commands,
    /// queued loads, stops and the volume.
    pub(crate) fn yt_frame(&mut self, ctx: &egui::Context, frame: &eframe::Frame, real: &soloist::State) {
        if self.yt.alive() {
            for ev in self.yt.poll() {
                self.yt_event(ev);
            }
        }
        for c in self.router.take_yt_cmds() {
            match c {
                YtCmd::Load { track, auto, reveal } => {
                    self.ytd.stopping = None;
                    self.ytd.checking = None;
                    self.ytd.swapped = None;
                    // "Mümkünse Spotify'dan çal": a known match plays on Spotify at once
                    let mut look = false;
                    if self.prefer_spotify(&track) {
                        match crate::yt_prefer::known(&track.id.id) {
                            crate::yt_prefer::Known::Spotify(row) => {
                                if self.yt_swap(&track, row) {
                                    continue;
                                }
                            }
                            crate::yt_prefer::Known::Video => {}
                            crate::yt_prefer::Known::Unknown => look = true,
                        }
                    }
                    if reveal && !self.mini && self.view != View::Now {
                        self.go(View::Now);
                    }
                    self.ytd.reset(track.duration_ms);
                    self.ytd.paused_soloist = false;
                    if look {
                        // the previous video (if any) must not go on meanwhile
                        if self.yt.alive() {
                            self.yt.pause();
                        }
                        self.yt_lookup(&track);
                    }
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
        if let Some((id, since)) = self.ytd.checking.clone() {
            let answer = self.ytd.lookup.lock().unwrap().take_if(|(v, _)| *v == id);
            match answer {
                Some((_, Some(row))) => {
                    self.ytd.checking = None;
                    let track = self.ytd.pending.as_ref().filter(|p| p.0.id.id == id).map(|p| p.0.clone());
                    if let Some(t) = track {
                        self.yt_swap(&t, row);
                    }
                }
                // no match (or lookup trouble / too slow): the video plays
                Some((_, None)) => self.ytd.checking = None,
                None if since.elapsed() > LOOKUP_WAIT => self.ytd.checking = None,
                None => ctx.request_repaint_after(Duration::from_millis(80)),
            }
            if self.ytd.checking.is_none() {
                // (the wait for Soloist to stop starts now)
                if let Some(p) = self.ytd.pending.as_mut() {
                    p.2 = Instant::now();
                }
            }
        }
        if let Some((track, auto, since)) = self.ytd.pending.clone().filter(|_| self.ytd.checking.is_none()) {
            // "playing" on another device is not heard here
            let busy = real.playing() && real.is_active;
            match yt_start_mode(auto, self.yt_can_show(ctx), busy, since.elapsed()) {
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
                // Spotify keeps its own history; videos go to Mood's (only
                // once one really opens: a Spotify match replaces it before)
                if self.ytd.recorded != t.id.id {
                    self.ytd.recorded = t.id.id.clone();
                    crate::history::record(t);
                }
                // a lone video: keep the music going with similar songs afterwards
                if self.ytd.continued != t.id.id && self.router.remaining() == 0 {
                    self.ytd.continued = t.id.id.clone();
                    self.genre.continue_after(yt_seed(t), self.lastfm.api_key(), self.router.clone());
                }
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
                // (repeat-one: no end fade, the video loops on Ended)
                if self.ytd.state == PlayerState::Playing && !self.ytd.advanced && !self.router.repeat_one() {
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
                    if self.router.repeat_one() {
                        // repeat-one: the same video again
                        self.yt_seek(0.0);
                        self.yt.play();
                    } else {
                        self.ytd.advanced = true;
                        self.router.yt_next(false);
                    }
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
        let Some(t) = self.yt_now() else { return };
        if self.ytd.pending.is_some() {
            return;
        }
        let active = matches!(self.yt.state(), PlayerState::Playing | PlayerState::Buffering);
        if self.yt.alive() && self.yt.video_id() == t.id.id && active {
            self.yt.pause();
            return;
        }
        // play brings a closed floating player back (it is placed at the end
        // of this frame, and the video starts the moment it is visible)
        self.ytd.pip_closed = false;
        if !self.yt.alive() || self.yt.video_id() != t.id.id {
            // ended or freed: load it again (a click)
            self.ytd.reset(t.duration_ms);
            self.ytd.pending = Some((t, false, Instant::now()));
            return;
        }
        if self.ytd.faded {
            // paused during the end fade: come back at full volume
            self.ytd.faded = false;
        }
        let ctx = self.ctx.clone();
        if !self.yt.play() && !self.yt_can_show(&ctx) {
            self.api.toast(YT_NEEDS_VISIBLE.into());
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
            // × stops the music (it does not come back by itself)
            self.ytd.pip_closed = true;
            self.yt.pause();
            return;
        }
        self.ytd.pip = Some(video);
    }

    /// End of frame: put the player where the view reserved room for it, or
    /// pause + hide it. Popups and dialogs cannot be drawn over it, so it
    /// steps aside (paused) while one would be covered.
    pub(crate) fn yt_place(&mut self, ctx: &egui::Context) {
        let main = self.ytd.slot.take();
        let pip = self.ytd.pip.take();
        if !self.yt.alive() {
            return;
        }
        let (minimized, pressed) = ctx.input(|i| (i.viewport().minimized.unwrap_or(false), i.pointer.any_pressed()));
        if pressed {
            // a click into the player took keyboard focus; a click in Mood gives it back
            self.yt.focus_parent();
        }
        let r = main.or(pip);
        let covered = r.is_some_and(|r| self.dialog.is_some() || self.palette.open || (self.pop.is_some() && self.pop_rect.intersects(r)));
        let shown = !minimized && tray::window_shown();
        let at = match place(true, main.is_some(), pip.is_some(), shown, covered) {
            Place::Main => main,
            Place::Pip => pip,
            Place::Hidden => None,
        };
        match at {
            Some(r) => {
                self.yt.set_rect(r, ctx.pixels_per_point());
                self.yt.show();
            }
            None => self.yt.pause_and_hide(),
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

    /// The YouTube side of the merged "Şarkılar" list for Spotify's results
    /// `rows` of query `q` (None: YouTube is off). Matching runs only when
    /// either side changes, not every frame.
    pub(crate) fn yt_songs(&self, q: &str, rows: &[webapi::TrackRow]) -> Option<Arc<YtSongs>> {
        if !self.yt_ready() {
            return None;
        }
        let pending = self.ytd.search_due.is_some();
        let s = self.ytd.search.lock().unwrap();
        let key = {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            (q, &s.q, s.loading, &s.err, pending).hash(&mut h);
            for v in &s.res {
                v.id.hash(&mut h);
            }
            for r in rows {
                r.uri.hash(&mut h);
            }
            h.finish()
        };
        let mut cache = SONGS.lock().unwrap();
        if let Some((k, v)) = cache.as_ref() {
            if *k == key {
                return Some(v.clone());
            }
        }
        let songs = if s.q.is_empty() || s.q != q {
            // YouTube has not caught up with this text yet (it waits longer)
            YtSongs { alt: vec![None; rows.len()], loading: s.loading || pending, ..Default::default() }
        } else {
            merge_songs(rows, &s.res, s.loading, &s.err)
        };
        let songs = Arc::new(songs);
        *cache = Some((key, songs.clone()));
        Some(songs)
    }

    /// "Aranıyor…", a quota / key error, or "nothing on YouTube" under the list.
    pub(crate) fn yt_songs_status(&self, ui: &mut egui::Ui, s: &YtSongs) {
        if s.loading {
            ui.add_space(8.0);
            ui.label(egui::RichText::new("YouTube'da aranıyor…").font(f_reg(13.5)).color(dim()));
        }
        if !s.err.is_empty() {
            ui.add_space(8.0);
            let g = wrapped(ui, &s.err, f_reg(13.5), Color32::from_rgb(255, 170, 150), ui.available_width().min(620.0), 3);
            let (r, _) = ui.allocate_exact_size(g.size() + Vec2::new(0.0, 8.0), Sense::hover());
            ui.painter().galley(r.min, g, WHITE);
        }
    }

    /// Small "YouTube" chip on a Spotify row that has a video version, drawn
    /// into the `YT_CHIP_W` reserved left of the heart. Click plays the video,
    /// right click also offers "Sıraya ekle". Returns true when it played.
    pub(crate) fn yt_alt_chip(&mut self, ui: &mut egui::Ui, row: Rect, i: usize, v: &YtVideo, current: &str) -> bool {
        let g = ui.painter().layout_no_wrap("YouTube".into(), f_semi(10.5), WHITE);
        let size = Vec2::new(g.size().x + 30.0, 22.0);
        let r = Rect::from_min_size(Pos2::new(row.right() - 104.0 - size.x, row.center().y - size.y / 2.0), size);
        let resp = ui.interact(r, ui.make_persistent_id(("yt-alt", i, &v.id)), Sense::click());
        let playing = current == yt_link(&v.id);
        let accent = rgb(self.accent);
        let row_hover = ui.ctx().pointer_hover_pos().is_some_and(|p| row.contains(p));
        let a = if resp.hovered() { 46 } else if row_hover || playing { 26 } else { 14 };
        ui.painter().rect_filled(r, r.height() / 2.0, Color32::from_white_alpha(a));
        ui.painter().rect_stroke(r, r.height() / 2.0, egui::Stroke::new(1.0, if playing { accent } else { Color32::from_white_alpha(40) }), egui::StrokeKind::Inside);
        let fg = if playing { accent } else if resp.hovered() || row_hover { WHITE } else { dim() };
        ui.painter().text(Pos2::new(r.left() + 11.0, r.center().y), Align2::CENTER_CENTER, I_PLAY, f_icon(8.5), fg);
        ui.painter().text(Pos2::new(r.left() + 20.0, r.center().y), Align2::LEFT_CENTER, "YouTube", f_semi(10.5), fg);
        let mut played = false;
        let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(format!("YouTube sürümünü çal: {} · {}", v.title, crate::youtube::clean_channel(&v.channel)));
        if resp.clicked() {
            self.router.play(vec![v.to_track()], 0);
            played = true;
        }
        resp.context_menu(|ui| {
            menu_style(ui);
            if mi(ui, I_PLAY, "YouTube sürümünü çal") {
                self.router.play(vec![v.to_track()], 0);
                played = true;
                ui.close();
            }
            if mi(ui, I_LIST, "YouTube sürümünü sıraya ekle") {
                self.router.enqueue(v.to_track());
                self.api.toast(format!("Sıraya eklendi: {}", v.title));
                ui.close();
            }
        });
        played
    }

    /// A YouTube video as a row of the "Şarkılar" list (same columns as a
    /// Spotify row): square-cropped thumbnail, "YouTube" badge, the channel as
    /// the artist. A click plays it; "Sıraya ekle" on hover and right click.
    /// Returns true when it started playing.
    pub(crate) fn yt_song_row(&mut self, ui: &mut egui::Ui, n: usize, v: &YtVideo, current: &str) -> bool {
        const ROW_H: f32 = 56.0;
        let w = ui.available_width();
        let (r, resp) = ui.allocate_exact_size(Vec2::new(w, ROW_H), Sense::click());
        if !ui.is_rect_visible(r) {
            return false;
        }
        let ok = v.embeddable;
        let add_r = Rect::from_center_size(Pos2::new(r.right() - 82.0, r.center().y), Vec2::splat(30.0));
        let add = if ok { Some(ui.interact(add_r, ui.make_persistent_id(("yt-add", n, &v.id)), Sense::click())) } else { None };
        let hovered = resp.hovered() || add.as_ref().is_some_and(|a| a.hovered());
        let playing = current == yt_link(&v.id);
        let accent = rgb(self.accent);
        if hovered || playing {
            ui.painter().rect_filled(r, 10.0, Color32::from_white_alpha(if hovered { 20 } else { 12 }));
        }
        let num = Rect::from_min_size(r.min, Vec2::new(44.0, ROW_H));
        if !ok {
            ui.painter().text(num.center(), Align2::CENTER_CENTER, format!("{}", n + 1), f_mono(12.5), Color32::from_white_alpha(60));
        } else if hovered {
            ui.painter().text(num.center(), Align2::CENTER_CENTER, I_PLAY, f_icon(13.0), WHITE);
        } else if playing {
            ui.painter().text(num.center(), Align2::CENTER_CENTER, I_VOLUME, f_icon(14.0), accent);
        } else {
            ui.painter().text(num.center(), Align2::CENTER_CENTER, format!("{}", n + 1), f_mono(12.5), faint());
        }
        let art = Rect::from_min_size(Pos2::new(r.left() + 52.0, r.top() + 8.0), Vec2::splat(40.0));
        self.yt_art(ui, &v.thumb, art, 6.0);
        if !ok {
            ui.painter().rect_filled(art, 6.0, Color32::from_black_alpha(150));
        }
        let x0 = art.right() + 14.0;
        let usable = w - (x0 - r.left()) - 110.0;
        let tw = usable * 0.56;
        let (c1, c2) = if ok { (if playing { accent } else { WHITE }, dim()) } else { (Color32::from_white_alpha(90), Color32::from_white_alpha(60)) };
        let g = wrapped(ui, &v.title, f_semi(15.0), c1, tw - 12.0, 1);
        ui.painter().galley(Pos2::new(x0, r.top() + 9.0), g, WHITE);
        let bw = yt_badge(ui, Pos2::new(x0, r.top() + 38.0), 9.0) + 6.0;
        let g = wrapped(ui, &crate::youtube::clean_channel(&v.channel), f_reg(13.0), c2, (tw - 12.0 - bw).max(20.0), 1);
        ui.painter().galley(Pos2::new(x0 + bw, r.top() + 30.0), g, WHITE);
        if !ok {
            let g = wrapped(ui, "Dışarıda oynatmaya kapalı", f_reg(13.5), c2, usable - tw - 12.0, 1);
            ui.painter().galley(Pos2::new(x0 + tw, r.center().y - 9.0), g, WHITE);
        }
        if v.duration_ms > 0 {
            ui.painter().text(Pos2::new(r.right() - 18.0, r.center().y), Align2::RIGHT_CENTER, fmt_ms(v.duration_ms as f64), f_mono(12.0), dim());
        }
        let mut played = false;
        let mut queue = false;
        if let Some(add) = add {
            if hovered {
                let col = if add.hovered() { WHITE } else { dim() };
                ui.painter().text(add_r.center(), Align2::CENTER_CENTER, menus::I_ADD, f_icon(13.0), col);
            }
            if add.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text("Sıraya ekle").clicked() {
                queue = true;
            }
        }
        let resp = if ok { resp.on_hover_cursor(egui::CursorIcon::PointingHand) } else { resp.on_hover_text("Yükleyen, videonun başka uygulamalarda oynatılmasını kapatmış") };
        if ok && !queue && resp.clicked() {
            self.router.play(vec![v.to_track()], 0);
            played = true;
        }
        let link = yt_link(&v.id);
        resp.context_menu(|ui| {
            menu_style(ui);
            if ok && mi(ui, I_PLAY, "Çal") {
                self.router.play(vec![v.to_track()], 0);
                played = true;
                ui.close();
            }
            if ok && mi(ui, I_LIST, "Sıraya ekle") {
                queue = true;
                ui.close();
            }
            if ok {
                // Mood likes and lists (Spotify ones cannot hold videos)
                let t = v.to_track();
                let liked = crate::local_lists::is_liked(&t.id);
                if mi(ui, if liked { I_HEART } else { menus::I_HEART_OUT }, if liked { "Beğenilenlerden çıkar" } else { "Beğenilenlere ekle" }) {
                    self.acts.push(Act::Like(crate::local_lists::row_of(&t), !liked));
                    ui.close();
                }
                ui.menu_button(mi_text(menus::I_ADD, "Listeye ekle"), |ui| {
                    menu_style(ui);
                    crate::mood_ui::list_menu(ui, std::slice::from_ref(&t), &mut self.acts);
                });
            }
            if mi(ui, menus::I_LINK, "Bağlantıyı kopyala") {
                self.acts.push(Act::Copy(link.clone()));
                ui.close();
            }
        });
        if queue {
            self.router.enqueue(v.to_track());
            self.api.toast(format!("Sıraya eklendi: {}", v.title));
        }
        played
    }

    /// Songs list with YouTube only (a pasted link, or no Spotify results).
    /// Returns true when a row started playing.
    pub(crate) fn yt_search_section(&mut self, ui: &mut egui::Ui, current: &str, title: &str) -> bool {
        let q = self.ytd.search.lock().unwrap().q.clone();
        let Some(s) = self.yt_songs(&q, &[]) else { return false };
        if q.is_empty() {
            return false;
        }
        ui.add_space(26.0);
        ui.label(egui::RichText::new(title).font(f_serif(27.0)).color(WHITE));
        ui.add_space(10.0);
        if !s.loading && s.err.is_empty() && s.extra.is_empty() {
            ui.label(egui::RichText::new(format!("“{q}” için YouTube'da sonuç yok")).font(f_reg(14.0)).color(dim()));
        }
        ui.spacing_mut().item_spacing.y = 0.0;
        let mut played = false;
        for (i, v) in s.extra.iter().enumerate() {
            played |= self.yt_song_row(ui, i, v, current);
        }
        ui.spacing_mut().item_spacing.y = 8.0;
        self.yt_songs_status(ui, &s);
        played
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
        self.draw_swapped(ui, screen, bar);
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
            // the offer is for a song Spotify cannot play: no Spotify lookup
            self.ytd.force_video.insert(t.id.id.clone());
            self.router.play(vec![t], 0);
        }
    }
}
