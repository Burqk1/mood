//! Mood-held play queue and the PlaybackRouter that feeds it to engines.
//! See docs/plan-katmanli-mimari.md §3.4.
//!
//! Consecutive tracks of one source form a *run*. A Spotify run goes to
//! Soloist as one group (Web API play_uris / play_context), so Spotify plays
//! it gaplessly and Spotify Connect keeps working. Inside a group Soloist is
//! the authority: every Soloist event is mirrored back (`sync`), so skips
//! from a phone, shuffle, repeat and "Next up" items move the queue here too.
//!
//! A YouTube run is played by the official IFrame player (`ytplayer.rs`),
//! which lives on the UI thread. The router therefore only *decides*: it
//! queues [`YtCmd`]s that `App` applies to its `YtPlayer` every frame, and
//! App reports back ([`Router::yt_next`], [`Router::yt_stopped`]).
//! Hand-overs never overlap:
//! - Spotify -> YouTube: Soloist is paused first; App loads the video only
//!   once Soloist reports it stopped ([`yt_start_mode`]).
//! - YouTube -> Spotify: YouTube fades out and is paused/destroyed
//!   ([`YtCmd::Stop`]); only then ([`Router::yt_stopped`]) is the next Spotify
//!   group sent.
//! Local files and servers have no engine yet; their runs are skipped.

use crate::dj_plan::TransitionPlan;
use crate::soloist::{Engine, QueueItem, State};
use crate::source::{Quality, SourceKind, Track, TrackId};
use crate::webapi::Api;
use std::ops::Range;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// One row of "Sıradakiler".
#[derive(Clone, Debug)]
pub struct Entry {
    pub track: Track,
    /// added by the user ("Next up"): plays before the rest of the context
    pub user: bool,
    /// artist names joined once (panels draw this every frame)
    pub artists: String,
}

impl Entry {
    fn new(track: &Track, user: bool) -> Entry {
        Entry { artists: track.artist_names(), track: track.clone(), user }
    }
}

/// Spotify track known only by uri (and maybe Soloist's flat names).
fn bare(uri: &str, name: &str, artists: &str) -> Track {
    Track {
        id: TrackId { kind: SourceKind::Spotify, id: uri.to_string() },
        title: name.to_string(),
        artists: artists.split(", ").filter(|a| !a.is_empty()).map(|a| (a.to_string(), String::new())).collect(),
        album: String::new(),
        album_id: String::new(),
        duration_ms: 0,
        image: String::new(),
        image_large: String::new(),
        isrc: None,
        quality: Quality::Lossy { kbps: 160 },
        playable: true,
    }
}

/// A YouTube watch link as a video track (metadata from Mood's own history
/// when it is there).
fn video_of_link(uri: &str) -> Option<Track> {
    let id = crate::youtube::id_from_link(uri)?;
    if let Some(e) = crate::history::entries().into_iter().find(|e| e.track.is(SourceKind::YouTube) && e.track.id.id == id) {
        return Some(e.track);
    }
    Some(Track { id: TrackId { kind: SourceKind::YouTube, id: id.to_string() }, quality: Quality::Unknown, ..bare(uri, "YouTube", "") })
}

/// Soloist queue entry -> Track, keeping richer metadata we already had
/// (Soloist sometimes sends undecorated entries).
fn merged(q: &QueueItem, known: &[Track]) -> Track {
    let uri = q.row.as_ref().map(|r| r.uri.as_str()).filter(|u| !u.is_empty()).unwrap_or(&q.uri);
    let old = known.iter().find(|t| t.id.id == uri);
    match (&q.row, old) {
        (Some(r), Some(k)) if r.name.is_empty() || r.image.is_empty() => k.clone(),
        (Some(r), _) => Track::from(r),
        (None, Some(k)) => k.clone(),
        (None, None) => bare(uri, &q.name, &q.artists),
    }
}

/// The queue Mood owns.
#[derive(Default)]
pub struct Queue {
    /// the context in play order: history, current (`index`), the rest
    pub items: Vec<Track>,
    pub index: usize,
    /// user-added tracks waiting to play (Spotify's "Next up")
    pub next_up: Vec<Track>,
    /// (uri, name) of the playlist/album; None for ad-hoc lists
    pub context: Option<(String, String)>,
    pub shuffle: bool,
    /// the user's repeat mode ("off" | "context" | "track"); Mood applies it
    /// to its own list, Soloist gets [`soloist_repeat`] of it
    pub repeat: String,
    /// last repeat mode Soloist reported / Mood sent it (a change Soloist
    /// reports that Mood did not send came from elsewhere, e.g. the phone)
    seen_repeat: String,
    sent_repeat: String,
    /// play order of the Mood-held part before shuffle (to undo it)
    order: Vec<TrackId>,
    /// uri Soloist reported as current at the last sync
    cur: String,
    /// which engine has the current track
    pub now: Now,
    /// Spotify refuses repeat for what it plays now (see `State::no_repeat`)
    pub sp_locked: bool,
}

/// Which engine plays the current track.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Now {
    #[default]
    Spotify,
    /// `user`: it came from "Next up"; `resume`: the Spotify context waits
    /// paused at `items[index]` and continues after it.
    YouTube { track: Arc<Track>, user: bool, resume: bool },
}

/// What to start.
#[derive(Clone, Debug, PartialEq)]
pub enum Start {
    /// Spotify group (uris, offset)
    Spotify(Vec<String>, usize),
    YouTube(Arc<Track>),
    /// Soloist is paused at the context track that should play next: seek 0, play
    Resume,
}

/// Spotify finished its part (see `Queue::sync`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Handover {
    /// start the run at this item
    Run(usize),
    /// a user-added YouTube item is now current
    User,
}

/// What clicking row `qi` of the up-next list should do.
#[derive(Debug, PartialEq)]
pub enum Jump {
    /// restart the context at this track (keeps the rest of the list)
    Context(String, String),
    /// skip forward this many tracks
    Skip(usize),
    /// start over at this item (other sources, or past the Spotify group)
    Start(usize),
    /// play this user-added YouTube item of `next_up` now
    User(usize),
    None,
}

impl Queue {
    /// Maximal run of same-source tracks around `i`.
    fn run_at(&self, i: usize) -> Range<usize> {
        let Some(k) = self.items.get(i).map(|t| t.id.kind) else { return i..i };
        let mut a = i;
        while a > 0 && self.items[a - 1].id.kind == k {
            a -= 1;
        }
        let mut b = i + 1;
        while b < self.items.len() && self.items[b].id.kind == k {
            b += 1;
        }
        a..b
    }

    /// End of the run that is playing now (items after it wait in Mood).
    fn group_end(&self) -> usize {
        if self.index < self.items.len() { self.run_at(self.index).end } else { self.items.len() }
    }

    /// Move to `i` and return what to start there: a Spotify group
    /// (uris, offset) or a YouTube video. Runs of sources without an engine
    /// and YouTube videos that cannot be embedded are skipped.
    fn start_at(&mut self, mut i: usize) -> Option<Start> {
        while i < self.items.len() {
            let r = self.run_at(i);
            let t = &self.items[i];
            match t.id.kind {
                SourceKind::Spotify => {
                    self.index = i;
                    self.now = Now::Spotify;
                    let uris = self.items[r.clone()].iter().map(|t| t.id.id.clone()).collect();
                    return Some(Start::Spotify(uris, i - r.start));
                }
                SourceKind::YouTube if t.playable && crate::ytplayer::valid_video_id(&t.id.id) => {
                    self.index = i;
                    let t = Arc::new(t.clone());
                    self.now = Now::YouTube { track: t.clone(), user: false, resume: false };
                    return Some(Start::YouTube(t));
                }
                SourceKind::YouTube => {
                    eprintln!("router: YouTube video cannot be embedded, skipped");
                    i += 1;
                }
                k => {
                    eprintln!("router: no engine for {k:?} yet, skipping {} track(s)", r.end - i);
                    i = r.end;
                }
            }
        }
        None
    }

    pub fn is_yt(&self) -> bool {
        matches!(self.now, Now::YouTube { .. })
    }

    /// Does the list hold anything Soloist does not play (YouTube, …)?
    /// Then shuffle and repeat are Mood's job; Spotify-only lists keep
    /// Soloist's own behaviour.
    pub fn mixed(&self) -> bool {
        self.is_yt() || self.items.iter().chain(self.next_up.iter()).any(|t| !t.is(SourceKind::Spotify))
    }

    /// Mood applies repeat itself: mixed lists, and playback Spotify will
    /// not repeat.
    pub fn own_repeat(&self) -> bool {
        self.mixed() || self.sp_locked
    }

    /// Start of the part of the list Mood holds (Soloist has the group before it).
    fn mood_from(&self) -> usize {
        let from = if self.is_yt() { self.index + 1 } else { self.group_end() };
        from.min(self.items.len())
    }

    /// Shuffle the Mood-held rest of a mixed list (`seed` drives the order).
    pub fn shuffle_rest(&mut self, mut seed: u64) {
        let from = self.mood_from();
        if self.items.len() - from < 2 {
            return;
        }
        if self.order.is_empty() {
            self.order = self.items[from..].iter().map(|t| t.id.clone()).collect();
        }
        let rest = &mut self.items[from..];
        // Fisher–Yates with xorshift
        seed |= 1;
        for i in (1..rest.len()).rev() {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            rest.swap(i, (seed % (i as u64 + 1)) as usize);
        }
    }

    /// Undo `shuffle_rest`: the Mood-held rest goes back to its old order
    /// (tracks added since stay at the end).
    pub fn unshuffle_rest(&mut self) {
        let order = std::mem::take(&mut self.order);
        if order.is_empty() {
            return;
        }
        let from = self.mood_from();
        let pos = |t: &Track| order.iter().position(|o| *o == t.id).unwrap_or(usize::MAX);
        self.items[from..].sort_by_key(pos);
    }

    /// The YouTube track playing now (None while Spotify is current).
    pub fn yt_track(&self) -> Option<Arc<Track>> {
        match &self.now {
            Now::YouTube { track, .. } => Some(track.clone()),
            Now::Spotify => None,
        }
    }

    /// A YouTube track finished (ended, failed or was skipped): what next?
    fn yt_next(&mut self) -> Option<Start> {
        let Now::YouTube { user, resume, .. } = self.now.clone() else { return None };
        // user-added YouTube items play first
        if let Some(k) = self.next_up.iter().position(|t| t.is(SourceKind::YouTube) && t.playable) {
            let t = Arc::new(self.next_up.remove(k));
            self.now = Now::YouTube { track: t.clone(), user: true, resume: user && resume };
            return Some(Start::YouTube(t));
        }
        if user && resume && self.items.get(self.index).is_some_and(|t| t.is(SourceKind::Spotify)) {
            // the Spotify context waits paused at `index`
            self.now = Now::Spotify;
            return Some(Start::Resume);
        }
        let next = self.start_at(self.index + 1);
        if next.is_none() && self.repeat == "context" {
            // repeat the whole list
            return self.start_at(0);
        }
        next
    }

    /// "Previous" on a YouTube item of the list: the item before it.
    fn yt_prev(&mut self) -> Option<Start> {
        match self.now {
            Now::YouTube { user: false, .. } if self.index > 0 => self.start_at(self.index - 1),
            _ => None,
        }
    }

    /// The next track, when it is not Spotify's (the DJ plans the fade for it).
    fn next_other(&self) -> Option<Track> {
        if self.is_yt() {
            return None;
        }
        if !self.next_up.iter().any(|t| t.is(SourceKind::Spotify)) {
            if let Some(t) = self.next_up.first() {
                return Some(t.clone());
            }
        }
        let gend = self.group_end();
        (self.index + 1 == gend).then(|| self.items.get(gend).cloned()).flatten().filter(|t| !t.is(SourceKind::Spotify))
    }

    /// Up-next rows: user items first, then the rest of the context.
    pub fn upcoming(&self) -> Vec<Entry> {
        // while a user-added YouTube item plays, the context waits at `index`
        let from = match self.now {
            Now::YouTube { user: true, resume: true, .. } => self.index,
            _ => self.index + 1,
        };
        let rest = self.items.get(from..).unwrap_or(&[]);
        self.next_up.iter().map(|t| Entry::new(t, true)).chain(rest.iter().map(|t| Entry::new(t, false))).collect()
    }

    pub fn jump(&self, up: &[Entry], qi: usize) -> Jump {
        let Some(e) = up.get(qi) else { return Jump::None };
        let users = up.iter().take_while(|e| e.user).count();
        if self.is_yt() || !e.track.is(SourceKind::Spotify) {
            if e.user {
                // only YouTube items wait in Mood's own "Next up"
                return match self.next_up.iter().position(|t| t.id == e.track.id) {
                    Some(k) if e.track.is(SourceKind::YouTube) => Jump::User(k),
                    _ => Jump::None,
                };
            }
            let from = match self.now {
                Now::YouTube { user: true, resume: true, .. } => self.index,
                _ => self.index + 1,
            };
            let i = from + (qi - users);
            return if self.items.get(i).is_some_and(|t| t.id == e.track.id) { Jump::Start(i) } else { Jump::None };
        }
        if !e.user && self.index + 1 + (qi - users) >= self.group_end() {
            // beyond the Spotify group Soloist holds: start over there
            return Jump::Start(self.index + 1 + (qi - users));
        }
        match &self.context {
            // Spotify only accepts a start offset for album and playlist contexts;
            // others (artist, collection, station) answer "400 Invalid context uri"
            Some((c, _)) if !e.user && !e.track.id.id.is_empty() && (c.starts_with("spotify:album:") || c.starts_with("spotify:playlist:")) => {
                Jump::Context(c.clone(), e.track.id.id.clone())
            }
            _ => Jump::Skip(qi + 1),
        }
    }

    /// Mirror what Soloist reports. Returns Some when Spotify has finished
    /// its part and another source should start: the run at `i`, or a
    /// user-added YouTube item (already made current).
    pub fn sync(&mut self, st: &State) -> Option<Handover> {
        let ctx_same = self.context.as_ref().map_or("", |c| c.0.as_str()) == st.context_uri;
        match &self.context {
            _ if st.context_uri.is_empty() => self.context = None,
            Some((u, n)) if *u == st.context_uri && *n == st.context => {}
            _ => self.context = Some((st.context_uri.clone(), st.context.clone())),
        }
        self.shuffle = st.shuffle;
        self.sp_locked = st.no_repeat;
        if self.seen_repeat != st.repeat {
            self.seen_repeat = st.repeat.clone();
            // (what Mood sent coming back is not a change; anything else is,
            // e.g. repeat switched on the phone)
            if st.repeat != self.sent_repeat {
                self.repeat = st.repeat.clone();
                self.sent_repeat = st.repeat.clone();
            }
        }
        let t = st.track.as_ref()?;
        let cur = t.uri.as_str();
        let gend = self.group_end();
        let only_auto = st.upcoming.iter().all(|q| q.source == "autoplay");
        let at_last = self.index + 1 == gend && gend <= self.items.len();
        let last = if at_last { self.items[gend - 1].id.id.as_str() } else { "" };
        let finished = at_last && cur == last && !st.playing() && st.position_ms() + 1500.0 >= t.duration_ms;
        // (not when the phone started something else: that has a new context)
        let autoplayed = at_last && cur != last && self.cur == last && (ctx_same || st.upcoming.iter().any(|q| q.source == "autoplay"));

        // a user-added YouTube item waits (Spotify's own "Next up" is empty)
        // and Spotify moved on from the track that was playing: it plays now
        let yt_waits = self.next_up.first().is_some_and(|t| t.is(SourceKind::YouTube) && t.playable) && !st.upcoming.iter().any(|q| q.source == "queue");
        // (from a context track, or from a Spotify "Next up" track that is not in the list)
        let from_known = !self.cur.is_empty() && (self.items.get(self.index).is_some_and(|x| x.id.id == self.cur) || !self.items.iter().any(|x| x.id.id == self.cur));
        if yt_waits && from_known {
            let moved_on = cur != self.cur && self.items.get(self.index + 1).is_some_and(|x| x.id.id == cur);
            if moved_on || finished || autoplayed {
                let tr = Arc::new(self.next_up.remove(0));
                if moved_on {
                    self.index += 1;
                }
                self.now = Now::YouTube { track: tr, user: true, resume: moved_on };
                self.cur = cur.to_string();
                return Some(Handover::User);
            }
        }

        // the group ran out and Mood holds more: hand over to the next run
        if gend < self.items.len() && at_last && only_auto && (finished || autoplayed) {
            self.cur = cur.to_string();
            return Some(Handover::Run(gend));
        }
        // repeat of a mixed list: after its last Spotify group, from the top
        // (Soloist was told "off" so it does not loop its group alone)
        if gend == self.items.len() && (self.items.len() > 1 || self.sp_locked) && at_last && only_auto && (finished || autoplayed) && self.repeat == "context" && self.own_repeat() {
            self.cur = cur.to_string();
            return Some(Handover::Run(0));
        }

        // where are we now?
        let fwd = (self.index + 1).min(gend);
        if self.items.get(self.index).is_some_and(|x| x.id.id == cur) {
        } else if let Some(j) = self.items[fwd..gend].iter().position(|x| x.id.id == cur) {
            self.index = fwd + j;
        } else if self.index < self.items.len() && self.next_up.iter().any(|x| x.id.id == cur) {
            // a user-added track: the context waits at `index`
        } else if let Some(j) = self.items[..self.index.min(self.items.len())].iter().rposition(|x| x.id.id == cur) {
            self.index = j; // skip back / repeat context
        } else {
            // started elsewhere (phone, other app, artist mix): adopt Soloist's state
            let first = st.current_row.as_ref().map(Track::from).unwrap_or_else(|| bare(cur, &t.name, &t.artists));
            self.items = vec![first];
            self.index = 0;
        }
        if self.cur != cur {
            self.cur = cur.to_string();
        }

        // the rest of the group is what Soloist says (its order follows shuffle)
        let gend = self.group_end();
        let mut known: Vec<Track> = self.items.drain(self.index + 1..gend).collect();
        let held: Vec<Track> = std::mem::take(&mut self.next_up);
        known.extend(held.iter().cloned());
        let mut ctx_up = Vec::new();
        for q in &st.upcoming {
            let tr = merged(q, &known);
            if q.source == "queue" {
                self.next_up.push(tr);
            } else {
                ctx_up.push(tr);
            }
        }
        // user items of other sources wait after Spotify's own "Next up"
        self.next_up.extend(held.into_iter().filter(|t| !t.is(SourceKind::Spotify)));
        let at = self.index + 1;
        self.items.splice(at..at, ctx_up);
        None
    }
}

/// While a play request is on its way, Soloist still reports the old state.
struct Pending {
    cur: String,
    expect: String,
    rev: u64,
    at: Instant,
}

impl Pending {
    fn done(&self, st: &State) -> bool {
        let cur = st.track.as_ref().map_or("", |t| t.uri.as_str());
        cur != self.cur || (cur == self.expect && st.rev != self.rev) || self.at.elapsed() > Duration::from_secs(4)
    }
}

/// Commands for the YouTube player. `App` applies them on the UI thread
/// (`YtPlayer` is not Send) and reports back.
#[derive(Clone, Debug, PartialEq)]
pub enum YtCmd {
    /// Load and play `track` once Soloist has stopped. `auto`: a hand-over
    /// nobody clicked (starts only if the player is on screen; fades in).
    /// `reveal`: the user asked for exactly this video (open Now Playing).
    Load { track: Arc<Track>, auto: bool, reveal: bool },
    /// Fade out (`fade`: a quick fade, else stop at once), pause and drop the
    /// WebView, then call [`Router::yt_stopped`].
    Stop { fade: bool },
    Toggle,
    /// "previous": restart the video, or [`Router::yt_prev`]
    Prev,
}

/// What runs once YouTube is silent.
enum Then {
    Start(Start),
    Context(String, Option<String>),
    Nothing,
}

/// How App should start a queued YouTube load this frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum YtStart {
    /// Soloist is still playing on this computer: pause it and wait
    Wait,
    Play,
    /// load without playing (the player is not on screen, or Soloist would
    /// not stop): the user presses play
    Cue,
}

/// Repeat mode for Soloist. In a mixed list Mood repeats the whole list
/// itself; Soloist looping only its Spotify group would skip the videos.
pub fn soloist_repeat(mode: &str, mixed: bool) -> &str {
    if mixed && mode == "context" {
        "off"
    } else {
        mode
    }
}

/// Max time a YouTube start waits for Soloist to report "paused".
pub const SOLOIST_STOP_WAIT: Duration = Duration::from_secs(3);

/// Decide how to start a YouTube load. `auto` = a hand-over nobody clicked;
/// `visible` = the player will be on screen; `soloist_busy` = Soloist still
/// plays on this computer; `waited` = time since the load was queued.
pub fn yt_start_mode(auto: bool, visible: bool, soloist_busy: bool, waited: Duration) -> YtStart {
    if soloist_busy {
        return if waited < SOLOIST_STOP_WAIT { YtStart::Wait } else { YtStart::Cue };
    }
    if auto && !visible {
        YtStart::Cue
    } else {
        // a click: YtPlayer itself holds playback back until the player is shown
        YtStart::Play
    }
}

/// What to do at `pos_ms` of a playing YouTube track, given the DJ plan for
/// its end (sequential: fade down, then the next track starts).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum YtTick {
    None,
    /// start fading out over this many ms
    FadeOut(u32),
    /// the audible part is over: go to the next item
    Advance,
}

pub fn yt_tick(plan: &TransitionPlan, pos_ms: f64, faded: bool) -> YtTick {
    if plan.duration_ms <= 0.0 {
        return YtTick::None;
    }
    if plan.cut_ms.is_some_and(|c| pos_ms >= c) {
        return YtTick::Advance;
    }
    if !faded && plan.fade_out_ms > 0.0 && pos_ms >= plan.fade_out_start_ms {
        let left = (plan.end_ms - pos_ms).max(0.0).min(plan.fade_out_ms);
        return YtTick::FadeOut(left.round() as u32);
    }
    YtTick::None
}

struct Inner {
    q: Queue,
    rev: u64,
    pending: Option<Pending>,
    snap: Arc<Vec<Entry>>,
    yt_cmds: Vec<YtCmd>,
    /// runs once YouTube has stopped (never while it can still be heard)
    then: Option<Then>,
    /// when the current YouTube track was started
    yt_since: Instant,
    dj: Option<crate::dj::Dj>,
    /// id of the non-Spotify track the DJ was last told comes next
    next_other: Option<TrackId>,
    /// last Mood-side repeat-one seek (Spotify refused repeat)
    looped: Instant,
}

/// Decides which engine plays what. Cheap to clone (shared handle).
#[derive(Clone)]
pub struct Router {
    inner: Arc<Mutex<Inner>>,
    api: Arc<Api>,
    engine: Engine,
    ctx: Arc<std::sync::OnceLock<eframe::egui::Context>>,
    /// `Queue::mixed`, readable without the lock (the UI asks every frame)
    mixed: Arc<std::sync::atomic::AtomicBool>,
}

impl Router {
    pub fn new(api: Arc<Api>, engine: Engine) -> Router {
        let q = Queue { repeat: "off".into(), ..Default::default() };
        let inner = Inner { q, rev: u64::MAX, pending: None, snap: Arc::default(), yt_cmds: Vec::new(), then: None, yt_since: Instant::now(), dj: None, next_other: None, looped: Instant::now() };
        Router { inner: Arc::new(Mutex::new(inner)), api, engine, ctx: Arc::default(), mixed: Arc::default() }
    }

    /// Shuffle / repeat as Mood applies them, when the list is mixed
    /// (None for Spotify-only lists: Soloist's own state is the truth).
    pub fn modes(&self) -> Option<(bool, String)> {
        let g = self.inner.lock().unwrap();
        if !g.q.own_repeat() {
            return None;
        }
        Some((g.q.shuffle, g.q.repeat.clone()))
    }

    /// The DJ is told about non-Spotify next tracks (it plans the fade out);
    /// `ctx` wakes the UI when YouTube commands are queued.
    pub fn attach(&self, dj: crate::dj::Dj, ctx: eframe::egui::Context) {
        self.inner.lock().unwrap().dj = Some(dj);
        let _ = self.ctx.set(ctx);
    }

    fn repaint(&self) {
        if let Some(c) = self.ctx.get() {
            c.request_repaint();
        }
    }

    /// Snapshot for the up-next panels (rebuilt only when the queue changes).
    pub fn upcoming(&self) -> Arc<Vec<Entry>> {
        self.inner.lock().unwrap().snap.clone()
    }

    /// The YouTube track that is current (None while Spotify is).
    pub fn yt_track(&self) -> Option<Arc<Track>> {
        self.inner.lock().unwrap().q.yt_track()
    }

    /// The current video is an item of the list (not a user-added "Next up"
    /// item, which waits for the Spotify context to resume after it).
    pub fn yt_from_list(&self) -> bool {
        matches!(self.inner.lock().unwrap().q.now, Now::YouTube { user: false, .. })
    }

    /// Commands for App's YouTube player (empty most frames; no allocation then).
    pub fn take_yt_cmds(&self) -> Vec<YtCmd> {
        std::mem::take(&mut self.inner.lock().unwrap().yt_cmds)
    }

    fn refresh(&self, g: &mut Inner) {
        g.snap = Arc::new(g.q.upcoming());
        let mixed = g.q.mixed();
        self.mixed.store(mixed, std::sync::atomic::Ordering::Relaxed);
        // a video joined (or left) a list on repeat: Soloist's mode follows
        let want = soloist_repeat(&g.q.repeat, mixed).to_string();
        if !g.q.repeat.is_empty() && !g.q.sent_repeat.is_empty() && want != g.q.sent_repeat {
            g.q.sent_repeat = want.clone();
            self.engine.set_repeat(&want);
        }
        let nx = g.q.next_other();
        let id = nx.as_ref().map(|t| t.id.clone());
        if id != g.next_other {
            g.next_other = id;
            if let Some(dj) = &g.dj {
                dj.set_next(nx.as_ref());
            }
        }
    }

    fn expect(&self, g: &mut Inner, expect: String) {
        let s = self.engine.state.lock().unwrap();
        let cur = s.track.as_ref().map(|t| t.uri.clone()).unwrap_or_default();
        g.pending = Some(Pending { cur, expect, rev: s.rev, at: Instant::now() });
    }

    /// Start `s`; `was_yt` = YouTube had the current track. Never overlaps:
    /// Soloist is paused before a video loads, and Spotify starts only after
    /// YouTube has stopped (`yt_stopped`).
    fn begin(&self, mut g: std::sync::MutexGuard<'_, Inner>, was_yt: bool, s: Option<Start>, fade: bool, auto: bool, reveal: bool) {
        match s {
            Some(Start::YouTube(t)) => {
                // consecutive videos reuse the WebView; a pending Spotify start is dropped
                g.then = None;
                g.yt_cmds.push(YtCmd::Load { track: t, auto, reveal });
                g.yt_since = Instant::now();
                self.refresh(&mut g);
                drop(g);
                if !was_yt {
                    self.engine.cmd("pause");
                }
                self.repaint();
            }
            other => {
                let then = other.map_or(Then::Nothing, Then::Start);
                if was_yt {
                    g.then = Some(then);
                    g.yt_cmds.push(YtCmd::Stop { fade });
                    self.refresh(&mut g);
                    drop(g);
                    self.repaint();
                } else {
                    drop(g);
                    self.run(then);
                }
            }
        }
    }

    fn run(&self, t: Then) {
        match t {
            Then::Start(Start::Spotify(uris, off)) => {
                let first = uris[off].clone();
                // the panel keeps the old list until Soloist reports the new one
                // (bare uris would otherwise trigger a metadata fetch per row)
                self.expect(&mut self.inner.lock().unwrap(), first);
                self.api.play_uris(uris, off);
            }
            Then::Start(Start::Resume) => {
                self.engine.cmd_with("seek", serde_json::json!({"position_ms": 0}));
                self.engine.cmd("play");
            }
            Then::Context(c, o) => {
                self.expect(&mut self.inner.lock().unwrap(), o.clone().unwrap_or_default());
                self.api.play_context(c, o);
            }
            Then::Start(Start::YouTube(_)) | Then::Nothing => {}
        }
    }

    /// App: YouTube is silent now (faded, paused, WebView gone). Runs the
    /// Spotify start that waited for it.
    pub fn yt_stopped(&self) {
        let t = self.inner.lock().unwrap().then.take();
        if let Some(t) = t {
            self.run(t);
        }
    }

    /// App: the YouTube track is over (ended, the DJ cut point, or an error
    /// that skips it). `fade`: still audible, fade it out first.
    pub fn yt_next(&self, fade: bool) {
        let mut g = self.inner.lock().unwrap();
        if !g.q.is_yt() {
            return;
        }
        let s = g.q.yt_next();
        self.begin(g, true, s, fade, true, false);
    }

    /// App: "previous" early in a video. Returns false when there is no item
    /// before it (App restarts the video instead).
    pub fn yt_prev(&self) -> bool {
        let mut g = self.inner.lock().unwrap();
        if !g.q.is_yt() {
            return false;
        }
        match g.q.yt_prev() {
            Some(s) => {
                self.begin(g, true, Some(s), true, false, false);
                true
            }
            None => false,
        }
    }

    /// Play a list (mixes, ad-hoc lists, search results) from `start`.
    pub fn play(&self, tracks: Vec<Track>, start: usize) {
        let mut g = self.inner.lock().unwrap();
        let was_yt = g.q.is_yt();
        g.q.items = tracks;
        g.q.context = None;
        g.q.now = Now::Spotify;
        let s = g.q.start_at(start);
        if s.is_none() && !was_yt {
            return;
        }
        self.begin(g, was_yt, s, true, false, true);
    }

    pub fn play_uris(&self, uris: Vec<String>, start: usize) {
        // (a YouTube watch link, e.g. from the stats page, plays as a video)
        self.play(uris.iter().map(|u| video_of_link(u).unwrap_or_else(|| bare(u, "", ""))).collect(), start);
    }

    /// "Mümkünse Spotify'dan çal": the list item `video_id`, current but not
    /// started yet, is replaced by the same song on Spotify, which plays now.
    /// False when the video is no longer the current list item.
    pub fn swap_to_spotify(&self, video_id: &str, sp: Track) -> bool {
        let mut g = self.inner.lock().unwrap();
        let i = g.q.index;
        let ok = matches!(&g.q.now, Now::YouTube { track, user: false, .. } if track.id.id == video_id) && g.q.items.get(i).is_some_and(|t| t.id.id == video_id);
        if !ok {
            return false;
        }
        g.q.items[i] = sp;
        let s = g.q.start_at(i);
        self.begin(g, true, s, false, false, false);
        true
    }

    /// "Videoyu aç": the current Spotify track `sp_uri` (found for a video)
    /// is replaced by that video again, which plays now.
    pub fn swap_to_video(&self, sp_uri: &str, video: Track) -> bool {
        let mut g = self.inner.lock().unwrap();
        let i = g.q.index;
        if g.q.is_yt() || !g.q.items.get(i).is_some_and(|t| t.id.id == sp_uri) {
            return false;
        }
        g.q.items[i] = video;
        let s = g.q.start_at(i);
        self.begin(g, false, s, true, false, true);
        true
    }

    /// Play a Spotify context (playlist/album/artist/liked/show). Its tracks
    /// fill in from Soloist's reports.
    pub fn play_context(&self, ctx: String, offset: Option<String>) {
        let mut g = self.inner.lock().unwrap();
        let was_yt = g.q.is_yt();
        g.q.items.clear();
        g.q.index = 0;
        g.q.now = Now::Spotify;
        g.q.context = Some((ctx.clone(), String::new()));
        if was_yt {
            g.then = Some(Then::Context(ctx, offset));
            g.yt_cmds.push(YtCmd::Stop { fade: true });
            self.refresh(&mut g);
            drop(g);
            self.repaint();
            return;
        }
        drop(g);
        self.run(Then::Context(ctx, offset));
    }

    /// "Sıraya ekle": Spotify items go straight to Soloist's queue (so the
    /// phone sees them too); Soloist reports them back. YouTube items wait in
    /// Mood's queue and play after the current track.
    pub fn enqueue(&self, t: Track) {
        match t.id.kind {
            SourceKind::Spotify => self.engine.cmd_with("add_to_queue", serde_json::json!({"uri": t.id.id})),
            SourceKind::YouTube => {
                let mut g = self.inner.lock().unwrap();
                g.q.next_up.push(t);
                self.refresh(&mut g);
            }
            k => eprintln!("router: no engine for {k:?} yet, not queued: {}", t.title),
        }
    }

    /// Append tracks after the end of the list (continuation of a single song).
    pub fn append(&self, tracks: Vec<Track>) {
        let mut g = self.inner.lock().unwrap();
        g.q.items.extend(tracks);
        self.refresh(&mut g);
    }

    /// Items still to come after the current one (list + user-added).
    pub fn remaining(&self) -> usize {
        let g = self.inner.lock().unwrap();
        g.q.items.len().saturating_sub(g.q.index + 1) + g.q.next_up.len()
    }

    pub fn enqueue_uri(&self, uri: String) {
        self.enqueue(bare(&uri, "", ""));
    }

    pub fn next(&self) {
        let mut g = self.inner.lock().unwrap();
        if g.q.is_yt() {
            let s = g.q.yt_next();
            self.begin(g, true, s, true, false, false);
            return;
        }
        drop(g);
        self.engine.cmd("skip_next");
    }

    pub fn prev(&self) {
        let mut g = self.inner.lock().unwrap();
        if g.q.is_yt() {
            g.yt_cmds.push(YtCmd::Prev);
            drop(g);
            self.repaint();
            return;
        }
        drop(g);
        self.engine.cmd("skip_prev");
    }

    /// Play/pause for callers off the UI thread (tray): drives whichever
    /// engine has the current track. `playing` = Soloist's state.
    pub fn toggle(&self, playing: bool) {
        let mut g = self.inner.lock().unwrap();
        if g.q.is_yt() {
            g.yt_cmds.push(YtCmd::Toggle);
            drop(g);
            self.repaint();
            return;
        }
        drop(g);
        self.engine.cmd(if playing { "pause" } else { "play" });
    }

    /// Soloist shuffles the Spotify group it plays; in a mixed list Mood also
    /// shuffles (or restores) the part it holds itself.
    pub fn set_shuffle(&self, on: bool) {
        {
            let mut g = self.inner.lock().unwrap();
            g.q.shuffle = on;
            if g.q.mixed() {
                if on {
                    let seed = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(7);
                    g.q.shuffle_rest(seed);
                } else {
                    g.q.unshuffle_rest();
                }
                self.refresh(&mut g);
            }
        }
        self.engine.cmd_with("set_shuffle", serde_json::json!({"enabled": on}));
    }

    pub fn set_repeat(&self, mode: &str) {
        let send = {
            let mut g = self.inner.lock().unwrap();
            g.q.repeat = mode.to_string();
            let s = soloist_repeat(mode, g.q.mixed()).to_string();
            g.q.sent_repeat = s.clone();
            s
        };
        self.engine.set_repeat(&send);
    }

    /// Repeat-one is on (a video loops itself on Ended).
    pub fn repeat_one(&self) -> bool {
        self.inner.lock().unwrap().q.repeat == "track"
    }

    /// Click on row `qi` of the up-next list.
    pub fn jump(&self, qi: usize) {
        let plan = {
            let g = self.inner.lock().unwrap();
            g.q.jump(&g.snap, qi)
        };
        match plan {
            Jump::Context(c, u) => self.play_context(c, Some(u)),
            Jump::Skip(n) => {
                for _ in 0..n {
                    self.engine.cmd("skip_next");
                }
            }
            Jump::Start(i) => {
                let mut g = self.inner.lock().unwrap();
                let was_yt = g.q.is_yt();
                let s = g.q.start_at(i);
                self.begin(g, was_yt, s, true, false, false);
            }
            Jump::User(k) => {
                let mut g = self.inner.lock().unwrap();
                if k >= g.q.next_up.len() {
                    return;
                }
                let was_yt = g.q.is_yt();
                let resume = matches!(g.q.now, Now::YouTube { user: true, resume: true, .. });
                let t = Arc::new(g.q.next_up.remove(k));
                g.q.now = Now::YouTube { track: t.clone(), user: true, resume };
                self.begin(g, was_yt, Some(Start::YouTube(t)), true, false, false);
            }
            Jump::None => {}
        }
    }

    /// Call every frame with the Soloist state: returns at once unless
    /// Soloist reported something new (`State::rev`).
    pub fn sync(&self, st: &State) {
        let mut g = self.inner.lock().unwrap();
        let mood_one = g.q.sp_locked && g.q.repeat == "track";
        if self.engine.mood_repeat_one.load(std::sync::atomic::Ordering::Relaxed) != mood_one {
            self.engine.mood_repeat_one.store(mood_one, std::sync::atomic::Ordering::Relaxed);
        }
        if mood_one && !g.q.is_yt() && st.playing() {
            let dur = st.track.as_ref().map_or(0.0, |t| t.duration_ms);
            if dur > 5000.0 && st.position_ms() >= dur - 900.0 && g.looped.elapsed() > Duration::from_secs(3) {
                g.looped = Instant::now();
                self.engine.cmd_with("seek", serde_json::json!({"position_ms": 0}));
            }
        }
        if st.rev == g.rev && g.pending.is_none() {
            return;
        }
        if g.q.is_yt() {
            g.rev = st.rev;
            g.pending = None;
            // Spotify was started from elsewhere (phone, desktop app): it wins
            // and YouTube stops (the grace covers our own pause landing late)
            if g.then.is_none() && st.playing() && st.is_active && g.yt_since.elapsed() > Duration::from_secs(4) {
                g.q.now = Now::Spotify;
                g.then = Some(Then::Nothing);
                g.yt_cmds.push(YtCmd::Stop { fade: false });
                let _ = g.q.sync(st);
                self.refresh(&mut g);
                drop(g);
                self.repaint();
            }
            return;
        }
        if let Some(p) = &g.pending {
            if !p.done(st) {
                return;
            }
            g.pending = None;
        }
        g.rev = st.rev;
        let next = g.q.sync(st);
        let start = match next {
            Some(Handover::Run(i)) => g.q.start_at(i),
            Some(Handover::User) => g.q.yt_track().map(Start::YouTube),
            None => None,
        };
        if let Some(Start::YouTube(t)) = start {
            // never overlap: Soloist is paused, App loads the video once it has stopped
            g.yt_cmds.push(YtCmd::Load { track: t, auto: true, reveal: false });
            g.yt_since = Instant::now();
            self.refresh(&mut g);
            drop(g);
            self.engine.cmd("pause");
            self.repaint();
            return;
        }
        if let Some(Start::Spotify(uris, off)) = &start {
            let first = uris[*off].clone();
            self.expect(&mut g, first);
        }
        self.refresh(&mut g);
        drop(g);
        if next.is_some() {
            // never overlap: Spotify stops before anything else starts
            self.engine.cmd("pause");
        }
        if let Some(Start::Spotify(uris, off)) = start {
            self.api.play_uris(uris, off);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::soloist::{QueueItem, Track as STrack};

    fn sp(u: &str) -> Track {
        bare(u, u, "A")
    }
    /// 11-char video id made from a short name
    fn vid(u: &str) -> String {
        format!("{u:_<11}")
    }
    fn yt(u: &str) -> Track {
        Track { id: TrackId { kind: SourceKind::YouTube, id: vid(u) }, ..bare(u, u, "A") }
    }
    fn item(u: &str, source: &str) -> QueueItem {
        QueueItem { name: u.into(), artists: "A".into(), source: source.into(), row: None, uri: u.into() }
    }
    fn st(cur: &str, up: &[(&str, &str)]) -> State {
        State {
            track: Some(STrack { uri: cur.into(), name: cur.into(), duration_ms: 1000.0, ..Default::default() }),
            upcoming: up.iter().map(|(u, s)| item(u, s)).collect(),
            status: "playing".into(),
            repeat: "off".into(),
            ..Default::default()
        }
    }
    fn uris(q: &Queue) -> Vec<String> {
        q.items.iter().map(|t| t.id.id.clone()).collect()
    }

    #[test]
    fn spotify_run_is_one_group() {
        let mut q = Queue { items: vec![sp("a"), sp("b"), sp("c")], ..Default::default() };
        assert_eq!(q.start_at(1), Some(Start::Spotify(vec!["a".into(), "b".into(), "c".into()], 1)));
        assert_eq!(q.index, 1);
    }

    #[test]
    fn youtube_runs_start_youtube() {
        let mut q = Queue { items: vec![sp("a"), yt("y1"), yt("y2"), sp("b"), sp("c")], ..Default::default() };
        assert!(matches!(q.start_at(1), Some(Start::YouTube(t)) if t.id.id == vid("y1")));
        assert_eq!(q.index, 1);
        assert!(q.is_yt());
        // an embed-disabled video is skipped
        let mut q = Queue { items: vec![Track { playable: false, ..yt("y1") }, sp("b")], ..Default::default() };
        assert_eq!(q.start_at(0), Some(Start::Spotify(vec!["b".into()], 0)));
        assert!(!q.is_yt());
    }

    #[test]
    fn follows_skips_and_mirrors_soloist() {
        let mut q = Queue { items: vec![sp("a"), sp("b"), sp("c"), sp("d")], ..Default::default() };
        q.sync(&st("a", &[("b", "context"), ("c", "context"), ("d", "context")]));
        assert_eq!(q.index, 0);
        // skipped twice from the phone
        q.sync(&st("c", &[("d", "context")]));
        assert_eq!(q.index, 2);
        assert_eq!(uris(&q), ["a", "b", "c", "d"]);
        // skip back
        q.sync(&st("b", &[("c", "context"), ("d", "context")]));
        assert_eq!(q.index, 1);
        assert_eq!(uris(&q), ["a", "b", "c", "d"]);
    }

    #[test]
    fn user_items_play_first_and_keep_the_context() {
        let mut q = Queue { items: vec![sp("a"), sp("b"), sp("c")], ..Default::default() };
        q.sync(&st("a", &[("x", "queue"), ("b", "context"), ("c", "context")]));
        let up = q.upcoming();
        assert_eq!(up.iter().map(|e| (e.track.id.id.as_str(), e.user)).collect::<Vec<_>>(), [("x", true), ("b", false), ("c", false)]);
        q.sync(&st("x", &[("b", "context"), ("c", "context")]));
        assert_eq!(q.index, 0);
        assert!(q.next_up.is_empty());
        q.sync(&st("b", &[("c", "context")]));
        assert_eq!(q.index, 1);
    }

    #[test]
    fn shuffle_order_comes_from_soloist() {
        let mut q = Queue { items: vec![sp("a"), sp("b"), sp("c"), sp("d")], ..Default::default() };
        q.sync(&st("a", &[("d", "context"), ("b", "context"), ("c", "context")]));
        assert_eq!(uris(&q), ["a", "d", "b", "c"]);
    }

    #[test]
    fn external_play_is_adopted() {
        let mut q = Queue { items: vec![sp("a"), sp("b")], ..Default::default() };
        let mut s = st("z", &[("z2", "context")]);
        s.context_uri = "spotify:playlist:p".into();
        s.context = "P".into();
        q.sync(&s);
        assert_eq!(uris(&q), ["z", "z2"]);
        assert_eq!(q.context, Some(("spotify:playlist:p".into(), "P".into())));
    }

    #[test]
    fn keeps_metadata_for_undecorated_entries() {
        let mut q = Queue { items: vec![sp("a"), Track { image: "img".into(), ..sp("b") }], ..Default::default() };
        q.sync(&st("a", &[("b", "context")]));
        assert_eq!(q.items[1].image, "img");
    }

    #[test]
    fn group_end_hands_over_to_the_next_run() {
        let mut q = Queue { items: vec![sp("a"), sp("b"), yt("y"), sp("c")], ..Default::default() };
        q.sync(&st("a", &[("b", "context")]));
        assert_eq!(uris(&q), ["a", "b", &vid("y"), "c"]);
        q.sync(&st("b", &[]));
        assert_eq!(q.index, 1);
        // Spotify's autoplay took over after the last track
        assert_eq!(q.sync(&st("auto", &[])), Some(Handover::Run(2)));
        assert!(matches!(q.start_at(2), Some(Start::YouTube(_))));
    }

    #[test]
    fn spotify_to_youtube_when_the_group_finishes() {
        let mut q = Queue { items: vec![sp("a"), yt("y")], ..Default::default() };
        q.sync(&st("a", &[]));
        assert_eq!(q.sync(&st("a", &[])), None); // still playing
        let mut end = st("a", &[]);
        end.status = "paused".into();
        end.pos_ms = 1000.0;
        end.pos_ts = crate::soloist::now_ms();
        assert_eq!(q.sync(&end), Some(Handover::Run(1)));
        assert!(matches!(q.start_at(1), Some(Start::YouTube(t)) if t.id.id == vid("y")));
        assert!(q.is_yt());
    }

    #[test]
    fn youtube_to_spotify_and_on() {
        let mut q = Queue { items: vec![yt("y1"), yt("y2"), sp("b"), sp("c"), yt("y3")], ..Default::default() };
        assert!(matches!(q.start_at(0), Some(Start::YouTube(_))));
        // consecutive videos: next one (the WebView is reused)
        assert!(matches!(q.yt_next(), Some(Start::YouTube(t)) if t.id.id == vid("y2")));
        // then the Spotify run goes to Soloist as one group
        assert_eq!(q.yt_next(), Some(Start::Spotify(vec!["b".into(), "c".into()], 0)));
        assert_eq!(q.index, 2);
        assert!(!q.is_yt());
        // the last video of the list: nothing after it
        let mut q = Queue { items: vec![yt("y1")], ..Default::default() };
        q.start_at(0);
        assert_eq!(q.yt_next(), None);
    }

    #[test]
    fn youtube_error_skips_to_the_next_item() {
        // an error that skips is the same step as "ended"; unplayable ones are passed over
        let mut q = Queue { items: vec![yt("bad"), Track { playable: false, ..yt("noembed") }, yt("ok")], ..Default::default() };
        q.start_at(0);
        assert!(matches!(q.yt_next(), Some(Start::YouTube(t)) if t.id.id == vid("ok")));
        assert_eq!(q.index, 2);
    }

    #[test]
    fn user_youtube_item_plays_after_the_current_song() {
        let mut q = Queue { items: vec![sp("a"), sp("b"), sp("c")], ..Default::default() };
        q.sync(&st("a", &[("b", "context"), ("c", "context")]));
        q.next_up.push(yt("y"));
        q.sync(&st("a", &[("b", "context"), ("c", "context")]));
        assert_eq!(q.upcoming().first().map(|e| (e.track.id.id.clone(), e.user)), Some((vid("y"), true)));
        // Spotify moved on to b: the video plays first, b waits
        assert_eq!(q.sync(&st("b", &[("c", "context")])), Some(Handover::User));
        assert_eq!(q.index, 1);
        assert!(matches!(&q.now, Now::YouTube { user: true, resume: true, .. }));
        assert_eq!(q.upcoming().first().map(|e| e.track.id.id.clone()), Some("b".into()));
        // after the video Soloist resumes b
        assert_eq!(q.yt_next(), Some(Start::Resume));
        assert!(!q.is_yt());
    }

    #[test]
    fn waiting_video_follows_a_spotify_next_up_track() {
        let mut q = Queue { items: vec![sp("a"), sp("b")], ..Default::default() };
        q.next_up.push(yt("y"));
        q.sync(&st("a", &[("x", "queue"), ("b", "context")]));
        assert_eq!(q.sync(&st("x", &[("b", "context")])), None);
        assert_eq!(q.sync(&st("b", &[])), Some(Handover::User));
        assert_eq!(q.index, 1);
        assert!(matches!(&q.now, Now::YouTube { resume: true, .. }));
    }

    #[test]
    fn spotify_queue_items_play_before_waiting_videos() {
        let mut q = Queue { items: vec![sp("a"), sp("b")], ..Default::default() };
        q.next_up.push(yt("y"));
        q.sync(&st("a", &[("x", "queue"), ("b", "context")]));
        assert_eq!(q.sync(&st("x", &[("b", "context")])), None);
        assert_eq!(q.next_up.iter().map(|t| t.id.id.clone()).collect::<Vec<_>>(), [vid("y")]);
    }

    #[test]
    fn start_mode_never_overlaps_and_needs_a_visible_player() {
        use std::time::Duration as D;
        // Soloist still plays here: wait for its pause, then only cue
        assert_eq!(yt_start_mode(true, true, true, D::ZERO), YtStart::Wait);
        assert_eq!(yt_start_mode(false, true, true, D::from_millis(500)), YtStart::Wait);
        assert_eq!(yt_start_mode(true, true, true, SOLOIST_STOP_WAIT), YtStart::Cue);
        // a hand-over into a hidden player stops at that item
        assert_eq!(yt_start_mode(true, false, false, D::ZERO), YtStart::Cue);
        assert_eq!(yt_start_mode(true, true, false, D::ZERO), YtStart::Play);
        // a click plays (YtPlayer holds it until the player is shown)
        assert_eq!(yt_start_mode(false, false, false, D::ZERO), YtStart::Play);
    }

    #[test]
    fn youtube_end_follows_the_dj_plan() {
        use crate::dj_plan::{plan, Settings, Side};
        let s = Settings { crossfade_ms: 6000.0, smart: true };
        let p = plan(&Side::new(SourceKind::YouTube, 200_000.0), Some(&Side::new(SourceKind::Spotify, 180_000.0)), &s);
        assert!(!p.overlap);
        assert_eq!(yt_tick(&p, 100_000.0, false), YtTick::None);
        assert_eq!(yt_tick(&p, 194_000.0, false), YtTick::FadeOut(6000));
        assert_eq!(yt_tick(&p, 195_000.0, true), YtTick::None);
        assert_eq!(yt_tick(&p, 199_900.0, true), YtTick::Advance);
        // smart transitions off: no fade, play to the end (Ended event)
        let p = plan(&Side::new(SourceKind::YouTube, 200_000.0), None, &Settings { smart: false, ..s });
        assert_eq!(yt_tick(&p, 199_990.0, false), YtTick::None);
    }

    #[test]
    fn up_next_rows_of_videos_start_there() {
        let mut q = Queue { items: vec![sp("a"), yt("y"), sp("b")], ..Default::default() };
        q.sync(&st("a", &[]));
        let up = q.upcoming();
        assert_eq!(q.jump(&up, 0), Jump::Start(1));
        assert_eq!(q.jump(&up, 1), Jump::Start(2)); // past the Spotify group
        q.next_up.push(yt("u"));
        let up = q.upcoming();
        assert_eq!(q.jump(&up, 0), Jump::User(0));
    }

    #[test]
    fn shuffle_of_a_mixed_list_moves_only_what_mood_holds() {
        let ids = |q: &Queue| q.items.iter().map(|t| t.id.id.clone()).collect::<Vec<_>>();
        // a video plays: everything after it is Mood's
        let mut q = Queue { items: vec![yt("y0"), sp("a"), yt("y1"), sp("b"), yt("y2"), sp("c")], ..Default::default() };
        q.start_at(0);
        assert!(q.mixed());
        let before = ids(&q);
        q.shuffle_rest(12345);
        let after = ids(&q);
        assert_eq!(after[0], before[0], "the current video stays");
        let mut a = after[1..].to_vec();
        let mut b = before[1..].to_vec();
        assert_ne!(a, b, "the rest is reordered");
        a.sort();
        b.sort();
        assert_eq!(a, b, "nothing lost");
        q.unshuffle_rest();
        assert_eq!(ids(&q), before, "shuffle off restores the order");
        // Spotify plays its group: only what comes after the group moves
        let mut q = Queue { items: vec![sp("a"), sp("b"), yt("y1"), yt("y2"), yt("y3"), yt("y4")], ..Default::default() };
        q.start_at(0);
        q.shuffle_rest(99);
        assert_eq!(&ids(&q)[..2], ["a", "b"]);
        // a Spotify-only list is not Mood's to shuffle
        let q = Queue { items: vec![sp("a"), sp("b")], ..Default::default() };
        assert!(!q.mixed());
    }

    #[test]
    fn repeat_of_a_mixed_list_is_moods() {
        assert_eq!(soloist_repeat("context", true), "off");
        assert_eq!(soloist_repeat("context", false), "context");
        assert_eq!(soloist_repeat("track", true), "track");
        // the last video of the list: from the top on repeat
        let mut q = Queue { items: vec![sp("a"), yt("y")], repeat: "context".into(), ..Default::default() };
        q.start_at(1);
        assert_eq!(q.yt_next(), Some(Start::Spotify(vec!["a".into()], 0)));
        assert_eq!(q.index, 0);
        // a lone video repeats itself
        let mut q = Queue { items: vec![yt("y")], repeat: "context".into(), ..Default::default() };
        q.start_at(0);
        assert!(matches!(q.yt_next(), Some(Start::YouTube(t)) if t.id.id == vid("y")));
        // off: the end is the end
        let mut q = Queue { items: vec![sp("a"), yt("y")], repeat: "off".into(), ..Default::default() };
        q.start_at(1);
        assert_eq!(q.yt_next(), None);
        // the last Spotify group of a mixed list ends: back to the first item
        let mut q = Queue { items: vec![yt("y"), sp("a")], repeat: "context".into(), sent_repeat: "off".into(), seen_repeat: "off".into(), ..Default::default() };
        q.index = 1;
        let mut end = st("a", &[]);
        end.status = "paused".into();
        end.pos_ms = 1000.0;
        end.pos_ts = crate::soloist::now_ms();
        q.cur = "a".into();
        assert_eq!(q.sync(&end), Some(Handover::Run(0)));
    }

    #[test]
    fn repeat_follows_the_phone_but_not_its_own_echo() {
        let mut q = Queue { repeat: "context".into(), sent_repeat: "off".into(), seen_repeat: "context".into(), ..Default::default() };
        // Soloist confirms the "off" Mood sent: Mood's "context" stays
        let mut s = st("a", &[]);
        s.repeat = "off".into();
        q.sync(&s);
        assert_eq!(q.repeat, "context");
        // repeat-one switched on the phone: followed
        s.repeat = "track".into();
        q.sync(&s);
        assert_eq!(q.repeat, "track");
    }

    #[test]
    fn jump_matches_todays_rules() {
        let mut q = Queue { items: vec![sp("a"), sp("b")], ..Default::default() };
        q.sync(&st("a", &[("x", "queue"), ("b", "context")]));
        let up = q.upcoming();
        assert_eq!(q.jump(&up, 0), Jump::Skip(1));
        assert_eq!(q.jump(&up, 1), Jump::Skip(2)); // ad-hoc list: no context
        q.context = Some(("spotify:album:1".into(), "Al".into()));
        assert_eq!(q.jump(&up, 1), Jump::Context("spotify:album:1".into(), "b".into()));
        assert_eq!(q.jump(&up, 0), Jump::Skip(1));
        assert_eq!(q.jump(&up, 9), Jump::None);
    }
}
