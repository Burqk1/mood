//! Mood-held play queue and the PlaybackRouter that feeds it to engines.
//! See docs/plan-katmanli-mimari.md §3.4.
//!
//! Consecutive tracks of one source form a *run*. A Spotify run goes to
//! Soloist as one group (Web API play_uris / play_context), so Spotify plays
//! it gaplessly and Spotify Connect keeps working. Inside a group Soloist is
//! the authority: every Soloist event is mirrored back (`sync`), so skips
//! from a phone, shuffle, repeat and "Next up" items move the queue here too.
//! Only Spotify has an engine today; other runs are logged and skipped.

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
    pub repeat: String,
    /// uri Soloist reported as current at the last sync
    cur: String,
}

/// What clicking row `qi` of the up-next list should do.
#[derive(Debug, PartialEq)]
pub enum Jump {
    /// restart the context at this track (keeps the rest of the list)
    Context(String, String),
    /// skip forward this many tracks
    Skip(usize),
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

    /// Move to `i` and return the Spotify group to send from there:
    /// (uris, offset). Runs of sources without an engine are skipped for now.
    fn start_at(&mut self, mut i: usize) -> Option<(Vec<String>, usize)> {
        while i < self.items.len() {
            let r = self.run_at(i);
            if self.items[i].is(SourceKind::Spotify) {
                self.index = i;
                let uris = self.items[r.clone()].iter().map(|t| t.id.id.clone()).collect();
                return Some((uris, i - r.start));
            }
            // TODO(YouTube engine): start it here, after Soloist has stopped
            eprintln!("router: no engine for {:?} yet, skipping {} track(s)", self.items[i].id.kind, r.end - i);
            i = r.end;
        }
        None
    }

    /// Up-next rows: user items first, then the rest of the context.
    pub fn upcoming(&self) -> Vec<Entry> {
        let rest = self.items.get(self.index + 1..).unwrap_or(&[]);
        self.next_up.iter().map(|t| Entry::new(t, true)).chain(rest.iter().map(|t| Entry::new(t, false))).collect()
    }

    pub fn jump(&self, up: &[Entry], qi: usize) -> Jump {
        let Some(e) = up.get(qi) else { return Jump::None };
        if !e.track.is(SourceKind::Spotify) {
            return Jump::None; // no other engine yet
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

    /// Mirror what Soloist reports. Returns Some(i) when the Spotify group
    /// has finished and the run at `i` (another source) should start.
    pub fn sync(&mut self, st: &State) -> Option<usize> {
        let ctx_same = self.context.as_ref().map_or("", |c| c.0.as_str()) == st.context_uri;
        match &self.context {
            _ if st.context_uri.is_empty() => self.context = None,
            Some((u, n)) if *u == st.context_uri && *n == st.context => {}
            _ => self.context = Some((st.context_uri.clone(), st.context.clone())),
        }
        self.shuffle = st.shuffle;
        if self.repeat != st.repeat {
            self.repeat = st.repeat.clone();
        }
        let t = st.track.as_ref()?;
        let cur = t.uri.as_str();
        let gend = self.group_end();

        // the group ran out and Mood holds more: hand over to the next run
        if gend < self.items.len() && self.index + 1 == gend && st.upcoming.iter().all(|q| q.source == "autoplay") {
            let last = self.items[gend - 1].id.id.as_str();
            let finished = cur == last && !st.playing() && st.position_ms() + 1500.0 >= t.duration_ms;
            // (not when the phone started something else: that has a new context)
            let autoplayed = cur != last && self.cur == last && (ctx_same || st.upcoming.iter().any(|q| q.source == "autoplay"));
            if finished || autoplayed {
                self.cur = cur.to_string();
                return Some(gend);
            }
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

struct Inner {
    q: Queue,
    rev: u64,
    pending: Option<Pending>,
    snap: Arc<Vec<Entry>>,
}

/// Decides which engine plays what. Cheap to clone (shared handle).
#[derive(Clone)]
pub struct Router {
    inner: Arc<Mutex<Inner>>,
    api: Arc<Api>,
    engine: Engine,
}

impl Router {
    pub fn new(api: Arc<Api>, engine: Engine) -> Router {
        let q = Queue { repeat: "off".into(), ..Default::default() };
        Router { inner: Arc::new(Mutex::new(Inner { q, rev: u64::MAX, pending: None, snap: Arc::default() })), api, engine }
    }

    /// Snapshot for the up-next panels (rebuilt only when the queue changes).
    pub fn upcoming(&self) -> Arc<Vec<Entry>> {
        self.inner.lock().unwrap().snap.clone()
    }

    fn expect(&self, g: &mut Inner, expect: String) {
        let s = self.engine.state.lock().unwrap();
        let cur = s.track.as_ref().map(|t| t.uri.clone()).unwrap_or_default();
        g.pending = Some(Pending { cur, expect, rev: s.rev, at: Instant::now() });
    }

    /// Play a list (mixes, ad-hoc lists, search results) from `start`.
    pub fn play(&self, tracks: Vec<Track>, start: usize) {
        let mut g = self.inner.lock().unwrap();
        g.q.items = tracks;
        g.q.context = None;
        let Some((uris, off)) = g.q.start_at(start) else { return };
        let first = uris[off].clone();
        // the panel keeps the old list until Soloist reports the new one
        // (bare uris would otherwise trigger a metadata fetch per row)
        self.expect(&mut g, first);
        drop(g);
        self.api.play_uris(uris, off);
    }

    pub fn play_uris(&self, uris: Vec<String>, start: usize) {
        self.play(uris.iter().map(|u| bare(u, "", "")).collect(), start);
    }

    /// Play a Spotify context (playlist/album/artist/liked/show). Its tracks
    /// fill in from Soloist's reports.
    pub fn play_context(&self, ctx: String, offset: Option<String>) {
        let mut g = self.inner.lock().unwrap();
        g.q.items.clear();
        g.q.index = 0;
        g.q.context = Some((ctx.clone(), String::new()));
        self.expect(&mut g, offset.clone().unwrap_or_default());
        drop(g);
        self.api.play_context(ctx, offset);
    }

    /// "Sıraya ekle": Spotify items go straight to Soloist's queue (so the
    /// phone sees them too); Soloist reports them back.
    pub fn enqueue(&self, t: Track) {
        if t.is(SourceKind::Spotify) {
            self.engine.cmd_with("add_to_queue", serde_json::json!({"uri": t.id.id}));
        } else {
            eprintln!("router: no engine for {:?} yet, not queued: {}", t.id.kind, t.title);
        }
    }

    pub fn enqueue_uri(&self, uri: String) {
        self.enqueue(bare(&uri, "", ""));
    }

    pub fn next(&self) {
        self.engine.cmd("skip_next");
    }

    pub fn prev(&self) {
        self.engine.cmd("skip_prev");
    }

    pub fn set_shuffle(&self, on: bool) {
        self.inner.lock().unwrap().q.shuffle = on;
        self.engine.cmd_with("set_shuffle", serde_json::json!({"enabled": on}));
    }

    pub fn set_repeat(&self, mode: &str) {
        self.inner.lock().unwrap().q.repeat = mode.to_string();
        self.engine.set_repeat(mode);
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
            Jump::None => {}
        }
    }

    /// Call every frame with the Soloist state: returns at once unless
    /// Soloist reported something new (`State::rev`).
    pub fn sync(&self, st: &State) {
        let mut g = self.inner.lock().unwrap();
        if st.rev == g.rev && g.pending.is_none() {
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
        let start = next.and_then(|i| g.q.start_at(i));
        if let Some((uris, off)) = &start {
            let first = uris[*off].clone();
            self.expect(&mut g, first);
        }
        g.snap = Arc::new(g.q.upcoming());
        drop(g);
        if next.is_some() {
            // never overlap: Spotify stops before anything else starts
            self.engine.cmd("pause");
        }
        if let Some((uris, off)) = start {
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
    fn yt(u: &str) -> Track {
        Track { id: TrackId { kind: SourceKind::YouTube, id: u.into() }, ..bare(u, u, "A") }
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
        assert_eq!(q.start_at(1), Some((vec!["a".into(), "b".into(), "c".into()], 1)));
        assert_eq!(q.index, 1);
    }

    #[test]
    fn other_sources_are_skipped_for_now() {
        let mut q = Queue { items: vec![sp("a"), yt("y1"), yt("y2"), sp("b"), sp("c")], ..Default::default() };
        assert_eq!(q.start_at(1), Some((vec!["b".into(), "c".into()], 0)));
        assert_eq!(q.index, 3);
        let mut q = Queue { items: vec![yt("y")], ..Default::default() };
        assert_eq!(q.start_at(0), None);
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
        assert_eq!(uris(&q), ["a", "b", "y", "c"]);
        q.sync(&st("b", &[]));
        assert_eq!(q.index, 1);
        // Spotify's autoplay took over after the last track
        assert_eq!(q.sync(&st("auto", &[])), Some(2));
        assert_eq!(q.start_at(2), Some((vec!["c".into()], 0)));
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
