//! Personal mixes (YouTube-Music-like "Senin karışımın", Sakin, Enerjik, Odak,
//! Keşfet) and endless play.
//!
//! One background thread gathers a candidate pool (top tracks, recent plays,
//! liked songs, local history, top artists' catalogues, genre search), reads
//! the locally produced audio features and builds all five mixes at once.
//! Results are cached for 6 h in memory and in `%APPDATA%\muzik\mixes_cache.json`.
//! The UI thread never touches the disk or the network and never locks the
//! Api store from `draw_home` (the caller may already hold it).

use crate::webapi::{enc, is_unplayable, track_of, Api, TrackRow};
use crate::*;
use crate::router::Router;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet, VecDeque};

const TTL_SECS: i64 = 6 * 3600;
const MIX_LEN: usize = 50;
const ENDLESS_ADD: usize = 15;

/// Endless-play source for externally built mixes (genre mixes): given the
/// current track and the URIs to avoid, returns the next batch. Runs on a
/// background thread.
pub type Extender = Arc<dyn Fn(&TrackRow, &HashSet<String>) -> Vec<TrackRow> + Send + Sync>;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum MixKind {
    Daily,
    Calm,
    Energy,
    Focus,
    Discover,
}

impl MixKind {
    pub const ALL: [MixKind; 5] = [MixKind::Daily, MixKind::Calm, MixKind::Energy, MixKind::Focus, MixKind::Discover];
    pub fn title(self) -> &'static str {
        match self {
            MixKind::Daily => "Senin karışımın",
            MixKind::Calm => "Sakin",
            MixKind::Energy => "Enerjik",
            MixKind::Focus => "Odak",
            MixKind::Discover => "Keşfet",
        }
    }
    fn tagline(self) -> &'static str {
        match self {
            MixKind::Daily => "Senin için",
            MixKind::Calm => "Yavaş ve yumuşak",
            MixKind::Energy => "Tempoyu yükselt",
            MixKind::Focus => "Dikkatini topla",
            MixKind::Discover => "Yeni keşifler",
        }
    }
    fn key(self) -> &'static str {
        match self {
            MixKind::Daily => "daily",
            MixKind::Calm => "calm",
            MixKind::Energy => "energy",
            MixKind::Focus => "focus",
            MixKind::Discover => "discover",
        }
    }
    fn hue(self, accent: [f32; 3]) -> Color32 {
        match self {
            MixKind::Daily => rgb(accent),
            MixKind::Calm => Color32::from_rgb(86, 146, 210),
            MixKind::Energy => Color32::from_rgb(238, 96, 72),
            MixKind::Focus => Color32::from_rgb(150, 122, 230),
            MixKind::Discover => Color32::from_rgb(70, 196, 150),
        }
    }
}

#[derive(Clone, Copy, Default, Debug)]
struct Feat {
    bpm: Option<f32>,
    energy: Option<f32>,
}

#[derive(Default)]
struct Inner {
    mixes: HashMap<MixKind, Vec<TrackRow>>,
    built_at: i64,
    building: bool,
    pending_play: Option<MixKind>,
    /// every candidate of the last build (used by endless play)
    pool: Arc<Vec<TrackRow>>,
    feats: Arc<HashMap<String, Feat>>,
    // endless
    endless: bool,
    endless_busy: bool,
    started: HashSet<String>,
    recent: VecDeque<String>,
    last_track: String,
    fired_for: String,
    /// set while an external (genre) mix is playing
    ext: Option<Extender>,
}

pub struct Mixes {
    api: Arc<Api>,
    router: Router,
    ctx: egui::Context,
    inner: Arc<Mutex<Inner>>,
}

// ---------------------------------------------------------------- small utils

fn unix_now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

fn data_path(file: &str) -> std::path::PathBuf {
    std::path::PathBuf::from(std::env::var("APPDATA").unwrap_or_default()).join("muzik").join(file)
}

#[cfg(windows)]
fn utc_offset_secs() -> i64 {
    #[repr(C)]
    #[allow(dead_code)]
    struct Tzi {
        bias: i32,
        sname: [u16; 32],
        sdate: [u16; 8],
        sbias: i32,
        dname: [u16; 32],
        ddate: [u16; 8],
        dbias: i32,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetTimeZoneInformation(p: *mut Tzi) -> u32;
    }
    let mut t: Tzi = unsafe { std::mem::zeroed() };
    let r = unsafe { GetTimeZoneInformation(&mut t) };
    if r == u32::MAX {
        return 0;
    }
    let b = t.bias + if r == 2 { t.dbias } else { t.sbias };
    -(b as i64) * 60
}
#[cfg(not(windows))]
fn utc_offset_secs() -> i64 {
    0
}

struct Rng(u64);
impl Rng {
    fn new() -> Rng {
        let mut b = [0u8; 8];
        let _ = getrandom::fill(&mut b);
        Rng(u64::from_le_bytes(b) | 1)
    }
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
    fn f(&mut self) -> f32 {
        ((self.next() >> 40) as f32 + 0.5) / (1u64 << 24) as f32
    }
    fn below(&mut self, n: usize) -> usize {
        if n == 0 {
            0
        } else {
            (self.next() % n as u64) as usize
        }
    }
    fn shuffle<T>(&mut self, v: &mut [T]) {
        for i in (1..v.len()).rev() {
            let j = self.below(i + 1);
            v.swap(i, j);
        }
    }
}

fn first_artist(r: &TrackRow) -> String {
    r.artists.first().map(|a| a.0.to_lowercase()).unwrap_or_default()
}

fn artist_set(r: &TrackRow) -> Vec<String> {
    r.artists.iter().map(|a| a.0.to_lowercase()).filter(|a| !a.is_empty()).collect()
}

/// Normalised (title, first artist) so remasters / live / deluxe copies collapse.
fn dedupe_key(r: &TrackRow) -> String {
    let mut n = r.name.to_lowercase();
    for sep in [" - ", " (", " [", " – "] {
        if let Some(i) = n.find(sep) {
            let tail = &n[i..];
            if ["remaster", "live", "version", "deluxe", "mono", "stereo", "edit", "anniversary", "bonus"].iter().any(|k| tail.contains(k)) {
                n.truncate(i);
            }
        }
    }
    let n: String = n.chars().filter(|c| c.is_alphanumeric()).collect();
    format!("{n}|{}", first_artist(r))
}

fn row_json(r: &TrackRow) -> Value {
    json!({
        "uri": r.uri, "name": r.name,
        "artists": r.artists.iter().map(|a| json!([a.0, a.1])).collect::<Vec<_>>(),
        "album": r.album, "album_id": r.album_id, "image": r.image, "image_large": r.image_large, "dur": r.duration_ms,
    })
}

fn row_from_json(v: &Value) -> Option<TrackRow> {
    let s = |k: &str| v[k].as_str().unwrap_or("").to_string();
    let uri = s("uri");
    if uri.is_empty() {
        return None;
    }
    Some(TrackRow {
        uri,
        name: s("name"),
        artists: v["artists"]
            .as_array()
            .map(|a| a.iter().map(|x| (x[0].as_str().unwrap_or("").to_string(), x[1].as_str().unwrap_or("").to_string())).collect())
            .unwrap_or_default(),
        album: s("album"),
        album_id: s("album_id"),
        image: s("image"),
        image_large: s("image_large"),
        duration_ms: v["dur"].as_u64().unwrap_or(0),
    })
}

fn pick_image(imgs: &Value, want: u64) -> String {
    let Some(a) = imgs.as_array() else { return String::new() };
    let mut best: Option<(u64, &str)> = None;
    for i in a {
        let w = i["width"].as_u64().unwrap_or(640);
        let Some(u) = i["url"].as_str() else { continue };
        let better = match best {
            None => true,
            Some((bw, _)) => (w >= want && (bw < want || w < bw)) || (bw < want && w > bw),
        };
        if better {
            best = Some((w, u));
        }
    }
    best.map(|b| b.1.to_string()).unwrap_or_default()
}

fn load_feats() -> HashMap<String, Feat> {
    let mut out = HashMap::new();
    let Ok(s) = std::fs::read_to_string(data_path("track_features.json")) else { return out };
    let Ok(Value::Object(m)) = serde_json::from_str::<Value>(&s) else { return out };
    for (uri, v) in m {
        let conf = v["bpm_conf"].as_f64().unwrap_or(1.0) as f32;
        let bpm = v["bpm"].as_f64().map(|b| b as f32).filter(|b| *b > 30.0 && *b < 260.0 && conf >= 0.3);
        let energy = v["energy"].as_f64().map(|e| (e as f32).clamp(0.0, 1.0));
        if bpm.is_some() || energy.is_some() {
            out.insert(uri, Feat { bpm, energy });
        }
    }
    out
}

/// BPM distance that treats half / double time as close.
fn bpm_dist(a: f32, b: f32) -> f32 {
    (a - b).abs().min((a * 2.0 - b).abs() + 4.0).min((a - b * 2.0).abs() + 4.0)
}

// ---------------------------------------------------------------- candidates

#[derive(Clone, Default)]
struct Cand {
    row: TrackRow,
    plays: u32,
    plays14: f32,
    last_ts: i64,
    liked: bool,
    short_rank: Option<usize>,
    medium: bool,
    long: bool,
    recent: bool,
    artist_top: bool,
    disc: bool,
    genre: bool,
    /// local-hour buckets of plays: night, morning, day, evening
    hours: [u16; 4],
    energy: f32,
    has_feat: bool,
    focusy: bool,
}

struct Pool {
    cands: Vec<Cand>,
    hist_recent: Vec<String>,
}

fn arr<'a>(v: &'a Value, path: &str) -> &'a [Value] {
    v.pointer(path).and_then(|x| x.as_array()).map(|a| a.as_slice()).unwrap_or(&[])
}

/// GET with `market=from_token` on track-returning endpoints; on a
/// 400 "Invalid limit" retries once with limit=10.
fn fetch(api: &Api, url: &str) -> Result<Value, String> {
    let tracky = url.contains("/tracks") || url.contains("/top-tracks") || url.contains("/recently-played") || url.contains("type=track");
    let url = if tracky && !url.contains("market=") { format!("{url}{}market=from_token", if url.contains('?') { "&" } else { "?" }) } else { url.to_string() };
    match api.get(&url) {
        Err(e) if e.to_lowercase().contains("invalid limit") => {
            let mut fixed = String::new();
            for (i, part) in url.split(['?', '&']).enumerate() {
                if i > 0 {
                    fixed.push(if i == 1 { '?' } else { '&' });
                }
                fixed.push_str(if part.starts_with("limit=") { "limit=10" } else { part });
            }
            api.get(&fixed)
        }
        r => r,
    }
}

/// `track_of` that also drops tracks Spotify marks as not playable.
fn tr(t: &Value) -> Option<TrackRow> {
    if t["is_playable"].as_bool() == Some(false) {
        return None;
    }
    track_of(t).filter(|r| !is_unplayable(&r.uri))
}

fn gather(api: &Api, feats: &HashMap<String, Feat>) -> Pool {
    // local snapshot of the store (no network while holding the lock)
    let (liked, store_top): (Vec<TrackRow>, Vec<String>) = {
        let s = api.store.lock().unwrap();
        (s.liked.clone(), s.top_artists.iter().map(|c| c.id.clone()).collect())
    };
    let mut map: HashMap<String, Cand> = HashMap::new();
    let mut order: Vec<String> = Vec::new();
    let mut add = |map: &mut HashMap<String, Cand>, row: TrackRow, f: &dyn Fn(&mut Cand)| {
        if !row.uri.starts_with("spotify:track:") {
            return;
        }
        let e = map.entry(row.uri.clone()).or_insert_with(|| {
            order.push(row.uri.clone());
            Cand { row: row.clone(), ..Default::default() }
        });
        // prefer API rows (artist ids, artwork) over history rows
        if e.row.artists.iter().all(|a| a.1.is_empty()) && row.artists.iter().any(|a| !a.1.is_empty()) {
            e.row = row;
        } else if e.row.image_large.is_empty() && !row.image_large.is_empty() {
            e.row.image_large = row.image_large;
        }
        f(e);
    };

    for (range, which) in [("short_term", 0u8), ("medium_term", 1), ("long_term", 2)] {
        if let Ok(v) = fetch(api, &format!("/me/top/tracks?time_range={range}&limit=50")) {
            for (i, t) in arr(&v, "/items").iter().enumerate() {
                if let Some(r) = tr(t) {
                    add(&mut map, r, &|c: &mut Cand| match which {
                        0 => c.short_rank = Some(c.short_rank.map_or(i, |x| x.min(i))),
                        1 => c.medium = true,
                        _ => c.long = true,
                    });
                }
            }
        }
    }
    if let Ok(v) = fetch(api, "/me/player/recently-played?limit=50") {
        for it in arr(&v, "/items") {
            if let Some(r) = tr(&it["track"]) {
                add(&mut map, r, &|c: &mut Cand| c.recent = true);
            }
        }
    }
    for r in liked {
        add(&mut map, r, &|c: &mut Cand| c.liked = true);
    }

    // local history
    let now = unix_now();
    let off = utc_offset_secs();
    let mut hist_recent: VecDeque<String> = VecDeque::new();
    if let Ok(s) = std::fs::read_to_string(data_path("history.jsonl")) {
        for l in s.lines() {
            let Ok(v) = serde_json::from_str::<Value>(l) else { continue };
            let uri = v["uri"].as_str().unwrap_or("");
            let ts = v["ts"].as_i64().unwrap_or(0);
            if uri.is_empty() || ts == 0 {
                continue;
            }
            let row = TrackRow {
                uri: uri.to_string(),
                name: v["name"].as_str().unwrap_or("").to_string(),
                artists: v["artists"].as_str().unwrap_or("").split(", ").filter(|a| !a.is_empty()).map(|a| (a.to_string(), String::new())).collect(),
                album: v["album"].as_str().unwrap_or("").to_string(),
                album_id: v["album_id"].as_str().unwrap_or("").to_string(),
                image: v["image"].as_str().unwrap_or("").to_string(),
                image_large: String::new(),
                duration_ms: v["dur"].as_u64().unwrap_or(0),
            };
            let age_days = (now - ts) as f32 / 86400.0;
            let hour = ((ts + off).rem_euclid(86400) / 3600) as usize;
            let bucket = match hour {
                22..=23 | 0..=5 => 0,
                6..=8 => 1,
                9..=16 => 2,
                _ => 3,
            };
            add(&mut map, row, &|c: &mut Cand| {
                c.plays += 1;
                c.last_ts = c.last_ts.max(ts);
                if age_days <= 14.0 {
                    // newer plays weigh more
                    c.plays14 += 1.0 - age_days / 28.0;
                }
                c.hours[bucket] = c.hours[bucket].saturating_add(1);
            });
            hist_recent.push_back(uri.to_string());
            if hist_recent.len() > 50 {
                hist_recent.pop_front();
            }
        }
    }

    // top artists (with genres)
    let mut artists: Vec<(String, Vec<String>)> = Vec::new();
    for range in ["short_term", "medium_term"] {
        if let Ok(v) = fetch(api, &format!("/me/top/artists?time_range={range}&limit=20")) {
            for a in arr(&v, "/items") {
                let id = a["id"].as_str().unwrap_or("").to_string();
                if id.is_empty() || artists.iter().any(|x| x.0 == id) {
                    continue;
                }
                let g = a["genres"].as_array().map(|g| g.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default();
                artists.push((id, g));
            }
        }
    }
    for id in store_top {
        if !id.is_empty() && !artists.iter().any(|x| x.0 == id) {
            artists.push((id, Vec::new()));
        }
    }
    for (id, _) in artists.iter().take(10) {
        if let Ok(v) = fetch(api, &format!("/artists/{id}/top-tracks")) {
            for t in arr(&v, "/tracks") {
                if let Some(r) = tr(t) {
                    add(&mut map, r, &|c: &mut Cand| c.artist_top = true);
                }
            }
        }
    }
    for (id, _) in artists.iter().take(8) {
        let Ok(v) = fetch(api, &format!("/artists/{id}/albums?include_groups=album,single&limit=6")) else { continue };
        for al in arr(&v, "/items").iter().take(2) {
            let aid = al["id"].as_str().unwrap_or("");
            if aid.is_empty() {
                continue;
            }
            let (aname, small, large) = (al["name"].as_str().unwrap_or("").to_string(), pick_image(&al["images"], 64), pick_image(&al["images"], 300));
            if let Ok(t) = fetch(api, &format!("/albums/{aid}/tracks?limit=10")) {
                for t in arr(&t, "/items") {
                    if let Some(mut r) = tr(t) {
                        r.album = aname.clone();
                        r.album_id = aid.to_string();
                        r.image = small.clone();
                        r.image_large = large.clone();
                        add(&mut map, r, &|c: &mut Cand| c.disc = true);
                    }
                }
            }
        }
    }
    // genre search (for Keşfet)
    let mut gcount: HashMap<String, usize> = HashMap::new();
    for (_, gs) in &artists {
        for g in gs {
            *gcount.entry(g.clone()).or_default() += 1;
        }
    }
    let mut genres: Vec<(String, usize)> = gcount.into_iter().collect();
    genres.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    for (g, _) in genres.iter().take(3) {
        for off in [0, 10] {
            if let Ok(v) = fetch(api, &format!("/search?type=track&limit=10&offset={off}&q={}", enc(&format!("genre:\"{g}\"")))) {
                for t in arr(&v, "/tracks/items") {
                    if let Some(r) = tr(t) {
                        add(&mut map, r, &|c: &mut Cand| c.genre = true);
                    }
                }
            }
        }
    }

    let mut cands: Vec<Cand> = order.into_iter().filter_map(|u| map.remove(&u)).collect();
    for c in &mut cands {
        estimate(c, feats);
    }
    Pool { cands, hist_recent: hist_recent.into_iter().collect() }
}

/// Energy from features, or from name keywords + listening hour.
fn estimate(c: &mut Cand, feats: &HashMap<String, Feat>) {
    let n = format!("{} {}", c.row.name, c.row.album).to_lowercase();
    let has = |ks: &[&str]| ks.iter().any(|k| n.contains(k));
    c.focusy = has(&["instrumental", "lofi", "lo-fi", "study", "ambient", "piano", "classical", "focus", "beats to", "enstrümantal"]);
    if let Some(e) = feats.get(&c.row.uri).and_then(|f| f.energy) {
        c.energy = e;
        c.has_feat = true;
        return;
    }
    let mut e = 0.5f32;
    if has(&["slowed", "acoustic", "akustik", "piano", "lofi", "lo-fi", "sleep", "ambient", "reverb", "chill", "ballad", "unplugged", "soft", "calm", "rain", "lullaby", "yavaş"]) {
        e -= 0.25;
    }
    if has(&["remix", "sped up", "speed up", "club", "phonk", "hardstyle", "techno", "edm", "bass boost", "workout", "rave", "party", "nightcore", "extended mix"]) {
        e += 0.25;
    }
    let tot: u16 = c.hours.iter().sum();
    if tot > 0 {
        let t = tot as f32;
        e -= 0.15 * c.hours[0] as f32 / t;
        e += 0.12 * c.hours[3] as f32 / t;
    }
    c.energy = e.clamp(0.0, 1.0);
}

// ---------------------------------------------------------------- selection

struct Picker<'a> {
    cands: &'a [Cand],
    used: HashSet<String>,
    keys: HashSet<String>,
    per_artist: HashMap<String, usize>,
    out: Vec<usize>,
    cap: usize,
}

impl<'a> Picker<'a> {
    fn new(cands: &'a [Cand], cap: usize) -> Picker<'a> {
        Picker { cands, used: HashSet::new(), keys: HashSet::new(), per_artist: HashMap::new(), out: Vec::new(), cap }
    }
    fn ok(&self, i: usize) -> bool {
        let r = &self.cands[i].row;
        !self.used.contains(&r.uri) && !self.keys.contains(&dedupe_key(r)) && self.per_artist.get(&first_artist(r)).copied().unwrap_or(0) < self.cap
    }
    fn take(&mut self, i: usize) {
        let r = &self.cands[i].row;
        self.used.insert(r.uri.clone());
        self.keys.insert(dedupe_key(r));
        *self.per_artist.entry(first_artist(r)).or_default() += 1;
        self.out.push(i);
    }
    /// Weighted random sample (Efraimidis–Spirakis) of up to `n` candidates.
    fn sample(&mut self, rng: &mut Rng, n: usize, w: &dyn Fn(&Cand) -> f32) -> usize {
        let mut keyed: Vec<(f32, usize)> = (0..self.cands.len())
            .filter_map(|i| {
                let wi = w(&self.cands[i]);
                (wi > 0.0).then(|| (-rng.f().ln() / wi, i))
            })
            .collect();
        keyed.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut got = 0;
        for (_, i) in keyed {
            if got >= n {
                break;
            }
            if self.ok(i) {
                self.take(i);
                got += 1;
            }
        }
        got
    }
    fn rows(&self) -> Vec<TrackRow> {
        self.out.iter().map(|&i| self.cands[i].row.clone()).collect()
    }
}

fn fam(c: &Cand) -> f32 {
    1.0 + (1.0 + c.plays as f32).ln() + if c.liked { 1.0 } else { 0.0 } + if c.short_rank.is_some() || c.medium { 1.0 } else { 0.0 }
}

fn build_kind(kind: MixKind, pool: &Pool, rng: &mut Rng) -> Vec<TrackRow> {
    let now = unix_now();
    let cs = &pool.cands[..];
    let mut p = Picker::new(cs, 4);
    match kind {
        MixKind::Daily => {
            // 40% heavy rotation
            let rot = |c: &Cand| c.plays14 * 1.0 + c.short_rank.map_or(0.0, |r| 1.0 + 3.0 * (50 - r.min(50)) as f32 / 50.0) + if c.recent { 0.5 } else { 0.0 };
            p.sample(rng, MIX_LEN * 40 / 100, &|c| rot(c));
            // 25% forgotten favourites
            let forgot = |c: &Cand| {
                if !c.liked || c.recent || c.short_rank.is_some() || (c.last_ts > 0 && now - c.last_ts < 30 * 86400) {
                    0.0
                } else {
                    1.0 + (1.0 + c.plays as f32).ln()
                }
            };
            p.sample(rng, MIX_LEN * 25 / 100, &forgot);
            // 25% top artists' tracks you rarely play
            p.sample(rng, MIX_LEN * 25 / 100, &|c| if c.artist_top && c.plays <= 2 && c.short_rank.is_none() { 1.0 } else { 0.0 });
            // 10% discovery
            p.sample(rng, MIX_LEN - p.out.len(), &|c| if (c.disc || c.artist_top) && c.plays == 0 && !c.liked && !c.recent { 1.0 } else { 0.0 });
            // fill
            p.sample(rng, MIX_LEN.saturating_sub(p.out.len()), &|c| rot(c) + if c.liked { 0.5 } else { 0.0 } + if c.medium || c.long { 0.5 } else { 0.0 });
        }
        MixKind::Calm | MixKind::Energy | MixKind::Focus => {
            let w = |c: &Cand| -> f32 {
                let base = fam(c) * if c.disc || c.genre { 0.5 } else { 1.0 };
                let tot: u16 = c.hours.iter().sum::<u16>().max(1);
                match kind {
                    MixKind::Calm if c.energy < 0.4 => base * (0.5 + (0.4 - c.energy) * 4.0),
                    MixKind::Energy if c.energy > 0.6 => base * (0.5 + (c.energy - 0.6) * 4.0),
                    MixKind::Focus if (0.35..=0.65).contains(&c.energy) => {
                        let day = c.hours[2] as f32 / tot as f32;
                        base * (1.0 - (c.energy - 0.5).abs() * 4.0).max(0.2) * (1.0 + day) * if c.focusy { 2.0 } else { 1.0 }
                    }
                    _ => 0.0,
                }
            };
            p.sample(rng, MIX_LEN, &w);
            if p.out.len() < 40 {
                // relax: nearest by energy
                let target = match kind {
                    MixKind::Calm => 0.2,
                    MixKind::Energy => 0.85,
                    _ => 0.5,
                };
                let mut idx: Vec<usize> = (0..cs.len()).collect();
                rng.shuffle(&mut idx);
                idx.sort_by(|&a, &b| (cs[a].energy - target).abs().total_cmp(&(cs[b].energy - target).abs()));
                for i in idx {
                    if p.out.len() >= MIX_LEN {
                        break;
                    }
                    if p.ok(i) {
                        p.take(i);
                    }
                }
            }
        }
        MixKind::Discover => {
            let unheard = |c: &Cand| c.plays == 0 && !c.liked && !c.recent && c.short_rank.is_none() && !c.medium && !c.long;
            p.sample(rng, MIX_LEN, &|c| if !unheard(c) { 0.0 } else if c.disc { 1.5 } else if c.artist_top { 1.2 } else if c.genre { 1.0 } else { 0.0 });
            if p.out.len() < 40 {
                p.sample(rng, MIX_LEN - p.out.len(), &|c| if c.plays <= 1 && !c.liked { 1.0 } else { 0.0 });
            }
        }
    }
    p.rows()
}

/// Smooth ordering: artists ≥ 3 apart; with features, chain by BPM/energy
/// along a gentle arc (start mid, rise, settle).
fn flow(rows: Vec<TrackRow>, feats: &HashMap<String, Feat>, est: &HashMap<String, f32>, rng: &mut Rng, start: Option<(Option<f32>, f32)>) -> Vec<TrackRow> {
    let n = rows.len();
    if n < 3 {
        return rows;
    }
    let featured = rows.iter().filter(|r| feats.get(&r.uri).is_some_and(|f| f.energy.is_some() || f.bpm.is_some())).count();
    let use_feat = featured * 2 >= n;
    let energy = |r: &TrackRow| feats.get(&r.uri).and_then(|f| f.energy).or_else(|| est.get(&r.uri).copied()).unwrap_or(0.5);
    let bpm = |r: &TrackRow| feats.get(&r.uri).and_then(|f| f.bpm);
    let mut rest = rows;
    rng.shuffle(&mut rest);
    let (mut lo, mut hi) = (1.0f32, 0.0f32);
    if use_feat {
        let mut es: Vec<f32> = rest.iter().map(&energy).collect();
        es.sort_by(|a, b| a.total_cmp(b));
        lo = es[es.len() / 10];
        hi = es[es.len() * 9 / 10];
        if hi - lo < 0.05 {
            hi = lo + 0.05;
        }
    }
    let arc = |t: f32| if t < 0.65 { 0.45 + 0.55 * (t / 0.65) } else { 1.0 - 0.5 * ((t - 0.65) / 0.35) };
    let mut out: Vec<TrackRow> = Vec::with_capacity(n);
    let mut prev: Option<(Option<f32>, f32)> = start;
    while !rest.is_empty() {
        let blocked: Vec<String> = out.iter().rev().take(2).flat_map(artist_set).collect();
        let free = |r: &TrackRow| !artist_set(r).iter().any(|a| blocked.contains(a));
        let pick = if use_feat {
            let t = out.len() as f32 / (n - 1).max(1) as f32;
            let target = lo + (hi - lo) * arc(t);
            let mut best: Option<(f32, usize)> = None;
            for (i, r) in rest.iter().enumerate() {
                let mut cost = (energy(r) - target).abs() * 2.0;
                if let Some((pb, pe)) = prev {
                    cost += (energy(r) - pe).abs();
                    cost += match (pb, bpm(r)) {
                        (Some(a), Some(b)) => bpm_dist(a, b) / 40.0,
                        _ => 0.3,
                    };
                }
                if !free(r) {
                    cost += 100.0;
                }
                if best.is_none_or(|b| cost < b.0) {
                    best = Some((cost, i));
                }
            }
            best.map(|b| b.1).unwrap_or(0)
        } else {
            rest.iter().position(free).unwrap_or(0)
        };
        let r = rest.swap_remove(pick);
        prev = Some((bpm(&r), energy(&r)));
        out.push(r);
    }
    out
}

// ---------------------------------------------------------------- cache

fn save_cache(inner: &Inner) {
    let mut mixes = serde_json::Map::new();
    for k in MixKind::ALL {
        if let Some(v) = inner.mixes.get(&k) {
            mixes.insert(k.key().into(), Value::Array(v.iter().map(row_json).collect()));
        }
    }
    let v = json!({"built": inner.built_at, "mixes": mixes, "pool": inner.pool.iter().map(row_json).collect::<Vec<_>>()});
    let p = data_path("mixes_cache.json");
    if let Some(d) = p.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let tmp = p.with_extension("json.tmp");
    if std::fs::write(&tmp, v.to_string()).is_ok() {
        let _ = std::fs::rename(&tmp, &p);
    }
}

fn load_cache(inner: &mut Inner) {
    let Ok(s) = std::fs::read_to_string(data_path("mixes_cache.json")) else { return };
    let Ok(v) = serde_json::from_str::<Value>(&s) else { return };
    inner.built_at = v["built"].as_i64().unwrap_or(0);
    for k in MixKind::ALL {
        let rows: Vec<TrackRow> = arr(&v["mixes"], &format!("/{}", k.key())).iter().filter_map(row_from_json).collect();
        if !rows.is_empty() {
            inner.mixes.insert(k, rows);
        }
    }
    inner.pool = Arc::new(arr(&v, "/pool").iter().filter_map(row_from_json).collect());
}

// ---------------------------------------------------------------- public API

impl Mixes {
    pub fn new(api: Arc<Api>, router: Router, ctx: egui::Context) -> Mixes {
        let inner = Arc::new(Mutex::new(Inner { endless: true, ..Default::default() }));
        let i2 = inner.clone();
        let c2 = ctx.clone();
        // disk reads off the UI thread
        std::thread::spawn(move || {
            let feats = load_feats();
            let mut tmp = Inner::default();
            load_cache(&mut tmp);
            let mut g = i2.lock().unwrap();
            if g.built_at == 0 && !tmp.mixes.is_empty() {
                g.mixes = tmp.mixes;
                g.built_at = tmp.built_at;
                g.pool = tmp.pool;
            }
            if g.feats.is_empty() {
                g.feats = Arc::new(feats);
            }
            drop(g);
            c2.request_repaint();
        });
        Mixes { api, router, ctx, inner }
    }

    /// Build all mixes in the background (call after login). No-op while
    /// the cache is fresh.
    pub fn prefetch(&self) {
        let fresh = {
            let g = self.inner.lock().unwrap();
            !g.mixes.is_empty() && unix_now() - g.built_at < TTL_SECS
        };
        if !fresh {
            self.rebuild();
        }
    }

    pub fn is_building(&self, kind: MixKind) -> bool {
        let g = self.inner.lock().unwrap();
        g.building && !g.mixes.contains_key(&kind)
    }

    fn rebuild(&self) {
        {
            let mut g = self.inner.lock().unwrap();
            if g.building {
                return;
            }
            g.building = true;
        }
        let api = self.api.clone();
        let router = self.router.clone();
        let inner = self.inner.clone();
        let ctx = self.ctx.clone();
        std::thread::Builder::new()
            .name("mixes".into())
            .spawn(move || {
                let feats = load_feats();
                let pool = gather(&api, &feats);
                let mut rng = Rng::new();
                let est: HashMap<String, f32> = pool.cands.iter().map(|c| (c.row.uri.clone(), c.energy)).collect();
                let mut mixes = HashMap::new();
                for k in MixKind::ALL {
                    let rows = build_kind(k, &pool, &mut rng);
                    if !rows.is_empty() {
                        mixes.insert(k, flow(rows, &feats, &est, &mut rng, None));
                    }
                }
                let pending = {
                    let mut g = inner.lock().unwrap();
                    g.building = false;
                    if !mixes.is_empty() {
                        g.mixes = mixes;
                        g.built_at = unix_now();
                        g.pool = Arc::new(pool.cands.iter().filter(|c| !c.genre || c.plays > 0).map(|c| c.row.clone()).collect());
                        g.feats = Arc::new(feats);
                        for u in pool.hist_recent.iter().rev() {
                            if !g.recent.contains(u) {
                                g.recent.push_back(u.clone());
                            }
                            if g.recent.len() >= 50 {
                                break;
                            }
                        }
                        save_cache(&g);
                    }
                    let p = g.pending_play.take();
                    p.and_then(|k| g.mixes.get(&k).map(|rows| (k, rows.clone())))
                };
                match pending {
                    Some((k, rows)) => start_mix(&api, &router, &inner, k, rows),
                    None if inner.lock().unwrap().mixes.is_empty() => api.toast("Karışım için yeterli şarkı bulunamadı".into()),
                    None => {}
                }
                ctx.request_repaint();
            })
            .ok();
    }

    /// Builds if needed, then plays the mix from the start.
    pub fn play(&self, kind: MixKind) {
        let (ready, stale) = {
            let mut g = self.inner.lock().unwrap();
            let stale = unix_now() - g.built_at >= TTL_SECS;
            match g.mixes.get(&kind) {
                Some(rows) if !stale => (Some(rows.clone()), false),
                _ => {
                    g.pending_play = Some(kind);
                    (None, stale)
                }
            }
        };
        match ready {
            Some(rows) => start_mix(&self.api, &self.router, &self.inner, kind, rows),
            None => {
                let _ = stale;
                self.api.toast(format!("“{}” hazırlanıyor…", kind.title()));
                self.rebuild();
            }
        }
    }

    /// Plays an externally built mix (genre mix) through the same path as the
    /// built-in mixes; `ext` keeps extending it in endless mode.
    pub fn play_custom(&self, title: &str, rows: Vec<TrackRow>, ext: Option<Extender>) {
        let uris: Vec<String> = rows.iter().map(|r| r.uri.clone()).collect();
        if uris.is_empty() {
            return;
        }
        {
            let mut g = self.inner.lock().unwrap();
            g.started = uris.iter().cloned().collect();
            g.fired_for.clear();
            g.ext = ext;
        }
        self.api.toast(format!("{title} · {} şarkı", uris.len()));
        self.router.play(rows.iter().map(Into::into).collect(), 0);
    }

    /// Recently played track URIs (newest first, up to 50).
    pub fn recent_uris(&self) -> HashSet<String> {
        self.inner.lock().unwrap().recent.iter().cloned().collect()
    }

    pub fn set_endless(&self, on: bool) {
        self.inner.lock().unwrap().endless = on;
    }
    pub fn endless(&self) -> bool {
        self.inner.lock().unwrap().endless
    }

    /// Call every frame. Cheap: a few comparisons; network work runs on a
    /// background thread at most once per track.
    pub fn tick_endless(&self, st: &crate::soloist::State, router: &Router) {
        let Some(tr) = st.track.as_ref() else { return };
        let mut g = self.inner.lock().unwrap();
        if g.last_track != tr.uri {
            g.last_track = tr.uri.clone();
            if !g.recent.contains(&tr.uri) {
                g.recent.push_front(tr.uri.clone());
                if g.recent.len() > 50 {
                    g.recent.pop_back();
                }
            }
        }
        if !g.endless || g.endless_busy || g.fired_for == tr.uri || !st.playing() {
            return;
        }
        if !(st.repeat.is_empty() || st.repeat == "off") || st.position_ms() < 8000.0 {
            return;
        }
        let ahead = st.upcoming.iter().filter(|q| q.source != "autoplay").count();
        if ahead >= 3 {
            return;
        }
        // only at the end of one of our mixes or an ad-hoc track list; never in
        // the middle of a playlist/album/liked songs (queued items would jump
        // ahead of the user's list)
        let ours = g.started.contains(&tr.uri);
        if !(ours || st.context_uri.is_empty()) {
            return;
        }
        g.fired_for = tr.uri.clone();
        g.endless_busy = true;
        let mut exclude: HashSet<String> = g.recent.iter().cloned().collect();
        exclude.extend(st.upcoming.iter().filter_map(|q| q.row.as_ref().map(|r| r.uri.clone())));
        exclude.insert(tr.uri.clone());
        let pool = g.pool.clone();
        let feats = g.feats.clone();
        let ext = if ours { g.ext.clone() } else { None };
        drop(g);
        let current = st.current_row.clone().unwrap_or_else(|| TrackRow {
            uri: tr.uri.clone(),
            name: tr.name.clone(),
            artists: tr.artists.split(", ").map(|a| (a.to_string(), String::new())).collect(),
            ..Default::default()
        });
        let api = self.api.clone();
        let inner = self.inner.clone();
        let router = router.clone();
        std::thread::spawn(move || {
            let mut rows = match ext {
                Some(f) => f(&current, &exclude),
                None => Vec::new(),
            };
            if rows.is_empty() {
                rows = endless_batch(&api, &current, &pool, &feats, &exclude);
            }
            let n = rows.len();
            for r in &rows {
                router.enqueue(r.into());
            }
            {
                let mut g = inner.lock().unwrap();
                g.endless_busy = false;
                g.started.extend(rows.into_iter().map(|r| r.uri));
            }
            if n > 0 {
                api.toast(format!("Sonsuz çalma · {n} şarkı sıraya eklendi"));
            }
        });
    }

    /// Row of five mix cards. Returns the clicked kind (caller plays it).
    pub fn draw_home(&self, ui: &mut egui::Ui, img: &mut dyn FnMut(&egui::Ui, &str, egui::Rect, f32), accent: [f32; 3]) -> Option<MixKind> {
        // snapshot (never touch Api.store here)
        let (cards, building, stale_with_pool) = {
            let g = self.inner.lock().unwrap();
            let cards: Vec<(MixKind, usize, Vec<String>)> = MixKind::ALL
                .iter()
                .map(|&k| {
                    let rows = g.mixes.get(&k);
                    let mut urls: Vec<String> = Vec::new();
                    let mut albums: HashSet<&str> = HashSet::new();
                    for r in rows.into_iter().flatten() {
                        let u = if r.image_large.is_empty() { &r.image } else { &r.image_large };
                        if !u.is_empty() && albums.insert(if r.album_id.is_empty() { u.as_str() } else { r.album_id.as_str() }) {
                            urls.push(u.clone());
                            if urls.len() == 4 {
                                break;
                            }
                        }
                    }
                    (k, rows.map_or(0, |r| r.len()), urls)
                })
                .collect();
            (cards, g.building, !g.pool.is_empty() && !g.building && unix_now() - g.built_at >= TTL_SECS)
        };
        if stale_with_pool {
            self.rebuild();
        }
        let mut clicked = None;
        let w = ui.available_width();
        let gap = 18.0;
        let cw = ((w - gap * 4.0) / 5.0).clamp(150.0, 260.0);
        let ch = cw + 64.0;
        let total = cw * 5.0 + gap * 4.0;
        egui::ScrollArea::horizontal().id_salt("mixes-row").auto_shrink([false, true]).show(ui, |ui| {
            let (row, _) = ui.allocate_exact_size(Vec2::new(total.max(w), ch + 36.0), Sense::hover());
            let t = ui.input(|i| i.time) as f32;
            for (i, (kind, count, urls)) in cards.iter().enumerate() {
                let r = Rect::from_min_size(row.min + Vec2::new(2.0 + i as f32 * (cw + gap), 14.0), Vec2::new(cw, ch));
                if !ui.is_rect_visible(r) {
                    continue;
                }
                let resp = ui.interact(r, ui.make_persistent_id(("mix-card", i)), Sense::click());
                // pointer-in-rect, not hovered(): the play button on top takes the hover,
                // which would drop the lift, hide the button and flicker back and forth
                let over = resp.contains_pointer();
                let lift = ui.ctx().animate_bool_with_time(ui.make_persistent_id(("mix-lift", i)), over, 0.18);
                let art = Rect::from_min_size(r.min - Vec2::new(0.0, 4.0 * lift), Vec2::splat(cw));
                let hue = kind.hue(accent);
                tinted_shadow(ui.painter(), art, 9.0, hue, 0.5 + 0.5 * lift);
                let p = ui.painter();
                if urls.is_empty() {
                    p.rect_filled(art, 9.0, Color32::from_rgb(hue.r() / 4 + 12, hue.g() / 4 + 10, hue.b() / 4 + 16));
                }
                if urls.len() >= 4 {
                    let s = (cw - 3.0) / 2.0;
                    for (j, u) in urls.iter().take(4).enumerate() {
                        let o = Vec2::new((j % 2) as f32 * (s + 3.0), (j / 2) as f32 * (s + 3.0));
                        img(ui, u, Rect::from_min_size(art.min + o, Vec2::splat(s)), 9.0);
                    }
                } else if let Some(u) = urls.first() {
                    img(ui, u, art, 9.0);
                } else {
                    // gradient placeholder (pulses while building)
                    let pulse = if building { 0.75 + 0.25 * (t * 2.4 + i as f32).sin() } else { 1.0 };
                    for k in 0..6 {
                        let f = 1.0 - k as f32 * 0.14;
                        let a = (26.0 + k as f32 * 16.0) * pulse;
                        let rr = Rect::from_min_size(art.min, Vec2::splat(cw * f));
                        p.rect_filled(rr, 9.0, Color32::from_rgba_unmultiplied(hue.r(), hue.g(), hue.b(), a as u8));
                    }
                    p.text(art.center(), Align2::CENTER_CENTER, I_MUSIC, f_icon(cw * 0.2), Color32::from_white_alpha(150));
                    if building {
                        ui.ctx().request_repaint();
                    }
                }
                // kind badge
                let kg = kicker(ui, "KARIŞIM", 10.0, WHITE);
                let badge = Rect::from_min_size(art.min + Vec2::new(10.0, 10.0), kg.size() + Vec2::new(14.0, 8.0));
                ui.painter().rect_filled(badge, badge.height() / 2.0, Color32::from_black_alpha(130));
                ui.painter().galley(badge.min + Vec2::new(7.0, 4.0), kg, WHITE);
                // texts
                let base = Rect::from_min_size(r.min, Vec2::splat(cw));
                let g1 = wrapped(ui, kind.title(), f_serif(21.0), WHITE, cw, 1);
                ui.painter().galley(Pos2::new(r.left(), base.bottom() + 10.0), g1, WHITE);
                let sub = if *count == 0 {
                    if building { "Hazırlanıyor…".to_string() } else { format!("{} · dokun ve hazırla", kind.tagline()) }
                } else {
                    format!("{} · {count} şarkı", kind.tagline())
                };
                let g2 = wrapped(ui, &sub, f_reg(13.0), dim(), cw, 1);
                ui.painter().galley(Pos2::new(r.left(), base.bottom() + 38.0), g2, dim());
                let mut played = false;
                if over {
                    let pc = art.right_bottom() - Vec2::new(30.0, 30.0);
                    if play_btn(ui, &format!("mix-p{i}"), pc, 22.0, hue, false) {
                        played = true;
                        clicked = Some(*kind);
                    }
                }
                if !played && resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                    clicked = Some(*kind);
                }
            }
        });
        clicked
    }
}

fn start_mix(api: &Arc<Api>, router: &Router, inner: &Arc<Mutex<Inner>>, kind: MixKind, rows: Vec<TrackRow>) {
    if rows.is_empty() {
        return;
    }
    {
        let mut g = inner.lock().unwrap();
        g.started = rows.iter().map(|r| r.uri.clone()).collect();
        g.fired_for.clear();
        g.ext = None;
    }
    api.toast(format!("{} · {} şarkı", kind.title(), rows.len()));
    router.play(rows.iter().map(Into::into).collect(), 0);
}

/// ~15 tracks continuing from `cur`: its artists' top tracks plus nearest
/// pool tracks by BPM / energy, never repeating `exclude`.
fn endless_batch(api: &Api, cur: &TrackRow, pool: &[TrackRow], feats: &HashMap<String, Feat>, exclude: &HashSet<String>) -> Vec<TrackRow> {
    let mut rng = Rng::new();
    let mut out: Vec<TrackRow> = Vec::new();
    let mut keys: HashSet<String> = HashSet::new();
    let mut push = |out: &mut Vec<TrackRow>, r: TrackRow| {
        if !r.uri.starts_with("spotify:track:") || exclude.contains(&r.uri) || out.iter().any(|x| x.uri == r.uri) || !keys.insert(dedupe_key(&r)) {
            return false;
        }
        out.push(r);
        true
    };
    for (_, id) in cur.artists.iter().filter(|a| !a.1.is_empty()).take(2) {
        if let Ok(v) = fetch(api, &format!("/artists/{id}/top-tracks")) {
            let mut ts: Vec<TrackRow> = arr(&v, "/tracks").iter().filter_map(tr).collect();
            rng.shuffle(&mut ts);
            let mut n = 0;
            for t in ts {
                if n >= 3 {
                    break;
                }
                if push(&mut out, t) {
                    n += 1;
                }
            }
        }
    }
    let ce = feats.get(&cur.uri).and_then(|f| f.energy);
    let cb = feats.get(&cur.uri).and_then(|f| f.bpm);
    let cur_artists = artist_set(cur);
    let mut scored: Vec<(f32, &TrackRow)> = pool
        .iter()
        .map(|r| {
            let f = feats.get(&r.uri).copied().unwrap_or_default();
            let mut s = rng.f() * 0.6;
            if let (Some(a), Some(b)) = (ce, f.energy) {
                s += (a - b).abs() * 2.0;
            } else {
                s += 0.4;
            }
            if let (Some(a), Some(b)) = (cb, f.bpm) {
                s += bpm_dist(a, b) / 30.0;
            } else {
                s += 0.4;
            }
            if artist_set(r).iter().any(|a| cur_artists.contains(a)) {
                s -= 0.3;
            }
            (s, r)
        })
        .collect();
    scored.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut per_artist: HashMap<String, usize> = HashMap::new();
    for (_, r) in scored {
        if out.len() >= ENDLESS_ADD {
            break;
        }
        let a = first_artist(r);
        if per_artist.get(&a).copied().unwrap_or(0) >= 2 {
            continue;
        }
        if push(&mut out, r.clone()) {
            *per_artist.entry(a).or_default() += 1;
        }
    }
    out.truncate(ENDLESS_ADD);
    let est = HashMap::new();
    let start = Some((cb, ce.unwrap_or(0.5)));
    // keep the current artist away from the first two slots
    let mut ordered = flow(out, feats, &est, &mut rng, start);
    if let Some(p) = ordered.iter().position(|r| !artist_set(r).iter().any(|a| cur_artists.contains(a))) {
        if p > 0 {
            let r = ordered.remove(p);
            ordered.insert(0, r);
        }
    }
    ordered
}
