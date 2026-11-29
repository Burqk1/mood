//! "DJ": a background thread that owns the Soloist playback volume.
//!
//! - Track analysis from the WASAPI loopback (loudness, tempo, energy, outro
//!   silence, lead silence, natural fade-out point, downbeat phase), persisted
//!   to `%APPDATA%\muzik\track_features.json`.
//! - Loudness leveling (gain toward -16 dB, smoothed) with loudness continuity
//!   across a transition.
//! - Transitions (one track at a time, never overlapping):
//!   * dead air is skipped: trailing silence -> `skip_next`, learned leading
//!     silence -> seek past it;
//!   * outro-adaptive ending: a track that fades out by itself is left alone and
//!     skipped once it is 30 dB under its body loudness; a hard/loud ending gets
//!     a 2-bar (or 3 s) dB-linear fade to -30 dB, then `skip_next`;
//!   * long low-energy tails are cut at a phrase boundary;
//!   * skips are beat-timed (downbeat grid minus measured skip latency);
//!   * a short fade-in only for tracks known to start with a hard hit.
//! - Volume ownership: the UI sets the *user* volume; the DJ derives and sends
//!   the applied Soloist volume, and adopts external changes (phone app).
//!
//! Runs at ~60 Hz on its own thread and never touches the UI thread, so it keeps
//! working while the window is hidden.
//!
//! Note: loudness is measured on the output, i.e. after Soloist's volume. It is
//! compensated assuming Soloist volume scales amplitude linearly (v/100).

#![allow(dead_code)]

use serde_json::{json, Map, Value};
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::audio::Analyzer;
use crate::soloist::Engine;

const FPS: f32 = 60.0;
const TARGET_DB: f32 = -16.0;
const GATE_DB: f32 = -50.0;
const TAIL_DB: f32 = -45.0;
/// rms is clamped at -60 dBFS and smoothed; below this the raw value is noise floor
const RAW_FLOOR: f32 = -57.0;
/// 12 s tempo window, re-estimated every 6 s
const WIN: usize = 720;
const HOP: usize = 360;
const SAVE_EVERY: Duration = Duration::from_secs(30);

/// body loudness used before anything is known about a track
const BODY_FALLBACK: f32 = -14.0;
/// all outro decisions happen in the last 25 s
const OUTRO_WIN_MS: f64 = 25_000.0;
/// dead air: short-term level this far under the body loudness ...
const DEAD_REL_DB: f32 = -35.0;
/// ... for this long -> skip
const DEAD_HOLD_MS: f32 = 600.0;
/// leading silence ends where the level first exceeds body - 30 dB
const LEAD_REL_DB: f32 = -30.0;
const LEAD_MARGIN_MS: f64 = 80.0;
const LEAD_MIN_MS: f32 = 250.0;
/// self-fading outro: slope over the last 2 s below this (dB/s)
const SELF_FADE_SLOPE: f32 = -3.0;
const SLOPE_WIN_MS: f64 = 2000.0;
/// self-fading outro is skipped here (relative to body)
const END_REL_DB: f32 = -30.0;
/// our own fade goes down to this, dB-linear
const FADE_FLOOR_DB: f32 = -30.0;
const HARD_FADE_MS: f64 = 3000.0;
/// fade-in for tracks known to start with a hard hit
const FADE_IN_DB: f32 = -9.0;
const FADE_IN_S: f32 = 0.5;
const INTRO_WIN_MS: f64 = 200.0;
const INTRO_HOT_REL: f32 = -6.0;
/// loudness continuity
const CONT_S: f32 = 3.0;
const CONT_TAU: f32 = 0.1;
const CONT_LIMIT_DB: f32 = 4.0;
/// early mix: outro 6 dB under body for > 8 s
const LOW_REL_DB: f32 = -6.0;
const LOW_HOLD_MS: f64 = 8000.0;
const PHRASE_BARS: f64 = 8.0;
/// skip -> audio latency
const LAT_DEFAULT_MS: f64 = 250.0;
const LAT_KEEP: usize = 9;

#[derive(Clone, Copy, Debug, Default)]
pub struct Feat {
    pub bpm: f32,
    pub bpm_conf: f32,
    pub energy: f32,
    pub loud_db: f32,
    pub silence_tail_ms: f32,
}

/// Learned transition profile. Negative = unknown.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Prof {
    /// time until the level first exceeds body - 30 dB
    lead_ms: f32,
    /// where a natural fade-out begins; 0 = the track ends hard
    outro_fade_ms: f32,
    /// downbeat position within a bar (ms from track start, mod bar)
    downbeat_ms: f32,
    /// tempo the downbeat phase was measured with
    grid_bpm: f32,
    downbeat_conf: f32,
    /// 1 = strong onset in the first 200 ms (averaged over plays)
    intro_hot: f32,
}

impl Default for Prof {
    fn default() -> Prof {
        Prof { lead_ms: -1.0, outro_fade_ms: -1.0, downbeat_ms: -1.0, grid_bpm: 0.0, downbeat_conf: 0.0, intro_hot: -1.0 }
    }
}

/// Stored record. Internally `silence_tail_ms < 0` means "unknown".
#[derive(Clone, Copy, Debug, Default)]
struct Rec {
    f: Feat,
    p: Prof,
    n: u32,
}

#[derive(Clone, Copy, Default)]
struct Opts {
    smart: bool,
    level: bool,
    analyze: bool,
    vis: bool,
}

struct VolCtl {
    user: u8,
    /// set by the UI before the first Soloist state arrived
    explicit: bool,
    init: bool,
}

struct Inner {
    opts: Mutex<Opts>,
    vol: Mutex<VolCtl>,
    db: Mutex<HashMap<String, Rec>>,
    live: Mutex<Option<(String, Feat)>>,
    gain: Mutex<f32>,
}

#[derive(Clone)]
pub struct Dj {
    inner: Arc<Inner>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn public(f: Feat) -> Feat {
    Feat { silence_tail_ms: f.silence_tail_ms.max(0.0), ..f }
}

fn amp(db: f32) -> f32 {
    10f32.powf(db / 20.0)
}

impl Dj {
    pub fn start(engine: Engine, analyzer: Arc<Analyzer>) -> Dj {
        let vol0 = lock(&engine.state).volume;
        let inner = Arc::new(Inner {
            opts: Mutex::new(Opts::default()),
            vol: Mutex::new(VolCtl { user: vol0, explicit: false, init: false }),
            db: Mutex::new(load_db()),
            live: Mutex::new(None),
            gain: Mutex::new(0.0),
        });
        let inn = inner.clone();
        let _ = std::thread::Builder::new().name("muzik-dj".into()).spawn(move || run(engine, analyzer, inn));
        Dj { inner }
    }

    pub fn set_options(&self, smart: bool, level: bool, analyze: bool, visualizer_visible: bool) {
        *lock(&self.inner.opts) = Opts { smart, level, analyze, vis: visualizer_visible };
    }

    pub fn set_user_volume(&self, v: u8) {
        let mut c = lock(&self.inner.vol);
        c.user = v.min(100);
        if !c.init {
            c.explicit = true;
        }
    }

    pub fn user_volume(&self) -> u8 {
        lock(&self.inner.vol).user
    }

    pub fn features(&self, uri: &str) -> Option<Feat> {
        if let Some(r) = lock(&self.inner.db).get(uri) {
            return Some(public(r.f));
        }
        match lock(&self.inner.live).as_ref() {
            Some((u, f)) if u == uri => Some(public(*f)),
            _ => None,
        }
    }

    pub fn current_gain_db(&self) -> f32 {
        *lock(&self.inner.gain)
    }

    pub fn known_tracks(&self) -> usize {
        lock(&self.inner.db).len()
    }
}

// ---------------------------------------------------------------------------
// Persistence
// ---------------------------------------------------------------------------

fn db_path() -> PathBuf {
    PathBuf::from(std::env::var("APPDATA").unwrap_or_default()).join("muzik").join("track_features.json")
}

fn parse_rec(v: &Value) -> Rec {
    let g = |key: &str, d: f64| v[key].as_f64().unwrap_or(d) as f32;
    let f = Feat {
        bpm: g("bpm", 0.0),
        bpm_conf: g("bpm_conf", 0.0),
        energy: g("energy", 0.0),
        loud_db: g("loud_db", TARGET_DB as f64),
        silence_tail_ms: g("silence_tail_ms", -1.0),
    };
    let p = Prof {
        lead_ms: g("lead_silence_ms", -1.0),
        outro_fade_ms: g("outro_fade_start_ms", -1.0),
        downbeat_ms: g("downbeat_ms", -1.0),
        grid_bpm: g("grid_bpm", 0.0),
        downbeat_conf: g("downbeat_conf", 0.0),
        intro_hot: g("intro_hot", -1.0),
    };
    let n = v["n"].as_u64().unwrap_or(1).max(1) as u32;
    Rec { f, p, n }
}

fn load_db() -> HashMap<String, Rec> {
    let mut out = HashMap::new();
    let Ok(txt) = std::fs::read_to_string(db_path()) else { return out };
    let Ok(Value::Object(m)) = serde_json::from_str::<Value>(txt.trim_start_matches('\u{feff}')) else { return out };
    for (k, v) in m {
        out.insert(k, parse_rec(&v));
    }
    out
}

/// Reads `%APPDATA%\muzik\track_features.json`.
pub fn load_features() -> HashMap<String, Feat> {
    load_db().into_iter().map(|(k, r)| (k, public(r.f))).collect()
}

fn r2(x: f32) -> f64 {
    ((x as f64) * 100.0).round() / 100.0
}

fn rec_json(r: &Rec) -> Value {
    json!({
        "bpm": r2(r.f.bpm),
        "bpm_conf": r2(r.f.bpm_conf),
        "energy": r2(r.f.energy),
        "loud_db": r2(r.f.loud_db),
        "silence_tail_ms": r2(r.f.silence_tail_ms.max(0.0)),
        "lead_silence_ms": r2(r.p.lead_ms),
        "outro_fade_start_ms": r2(r.p.outro_fade_ms),
        "downbeat_ms": r2(r.p.downbeat_ms),
        "grid_bpm": r2(r.p.grid_bpm),
        "downbeat_conf": r2(r.p.downbeat_conf),
        "intro_hot": r2(r.p.intro_hot),
        "n": r.n,
    })
}

fn save_db(db: &HashMap<String, Rec>, extra: Option<(&str, Rec)>) {
    let mut m = Map::new();
    for (k, r) in db {
        m.insert(k.clone(), rec_json(r));
    }
    if let Some((k, r)) = extra {
        m.insert(k.to_string(), rec_json(&r));
    }
    let path = db_path();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let tmp = path.with_extension("json.tmp");
    if std::fs::write(&tmp, Value::Object(m).to_string()).is_ok() {
        let _ = std::fs::rename(&tmp, &path);
    }
}

/// Merge one play into the stored record (running average over plays).
fn merge(old: Option<Rec>, new: Feat, np: Prof) -> Rec {
    let Some(o) = old else { return Rec { f: new, p: np, n: 1 } };
    let w = 1.0 / (o.n as f32 + 1.0);
    let avg = |a: f32, b: f32| a + (b - a) * w;
    let mut f = o.f;
    f.loud_db = avg(o.f.loud_db, new.loud_db);
    f.energy = avg(o.f.energy, new.energy);
    if new.bpm > 0.0 && new.bpm_conf >= 0.05 {
        if o.f.bpm > 0.0 && (new.bpm / o.f.bpm - 1.0).abs() < 0.06 {
            f.bpm = avg(o.f.bpm, new.bpm);
            f.bpm_conf = avg(o.f.bpm_conf, new.bpm_conf);
        } else if o.f.bpm <= 0.0 || new.bpm_conf > o.f.bpm_conf {
            f.bpm = new.bpm;
            f.bpm_conf = new.bpm_conf;
        }
    }
    if new.silence_tail_ms >= 0.0 {
        f.silence_tail_ms = if o.f.silence_tail_ms >= 0.0 { avg(o.f.silence_tail_ms, new.silence_tail_ms) } else { new.silence_tail_ms };
    }
    let mut p = o.p;
    if np.lead_ms >= 0.0 {
        p.lead_ms = if o.p.lead_ms >= 0.0 { avg(o.p.lead_ms, np.lead_ms) } else { np.lead_ms };
    }
    if np.outro_fade_ms >= 0.0 {
        p.outro_fade_ms = if o.p.outro_fade_ms > 0.0 && np.outro_fade_ms > 0.0 { avg(o.p.outro_fade_ms, np.outro_fade_ms) } else { np.outro_fade_ms };
    }
    if np.intro_hot >= 0.0 {
        p.intro_hot = if o.p.intro_hot >= 0.0 { avg(o.p.intro_hot, np.intro_hot) } else { np.intro_hot };
    }
    if np.downbeat_ms >= 0.0 && np.downbeat_conf > 0.0 {
        let same_grid = o.p.grid_bpm > 0.0 && (np.grid_bpm / o.p.grid_bpm - 1.0).abs() < 0.01;
        if o.p.downbeat_ms < 0.0 || !same_grid || np.downbeat_conf >= o.p.downbeat_conf * 0.8 {
            p.downbeat_ms = np.downbeat_ms;
            p.grid_bpm = np.grid_bpm;
            p.downbeat_conf = np.downbeat_conf;
        }
    }
    Rec { f, p, n: o.n.saturating_add(1) }
}

// ---------------------------------------------------------------------------
// Tempo
// ---------------------------------------------------------------------------

/// BPM from an onset-strength envelope sampled at `fps`. Autocorrelation with a
/// 2x comb, BPM range 70..180, folded by 2x only when that lands in 90..150 and
/// the ACF supports it. Returns (bpm, confidence 0..1).
pub(crate) fn estimate_bpm(x: &[f32], fps: f32) -> Option<(f32, f32)> {
    let n = x.len();
    let lmin = (fps * 60.0 / 180.0).floor().max(2.0) as usize;
    let lmax = (fps * 60.0 / 70.0).ceil() as usize;
    let lmax2 = lmax * 2 + 2;
    if n < lmax2 * 2 {
        return None;
    }
    let mean = x.iter().sum::<f32>() / n as f32;
    let d: Vec<f32> = x.iter().map(|v| v - mean).collect();
    let r0 = d.iter().map(|v| v * v).sum::<f32>() / n as f32;
    if !(r0 > 1e-9) {
        return None;
    }
    let mut r = vec![0f32; lmax2 + 1];
    r[0] = 1.0;
    for l in 1..=lmax2 {
        let mut s = 0.0f32;
        for i in 0..n - l {
            s += d[i] * d[i + l];
        }
        r[l] = s / (n - l) as f32 / r0;
    }
    let score = |l: usize| r[l] + 0.5 * r[2 * l];
    let mut best = lmin;
    for l in lmin..=lmax {
        if score(l) > score(best) + 1e-6 {
            best = l;
        }
    }
    if r[best] <= 0.0 {
        return None;
    }
    let (a, b, c) = (score(best - 1), score(best), score(best + 1));
    let den = a - 2.0 * b + c;
    let off = if den.abs() > 1e-9 { (0.5 * (a - c) / den).clamp(-0.5, 0.5) } else { 0.0 };
    let lag = best as f32 + off;
    let mut bpm = 60.0 * fps / lag;
    let conf = r[best].clamp(0.0, 1.0);
    let at = |l: f32| -> f32 {
        let i = l.floor().max(0.0) as usize;
        let f = l - i as f32;
        if i + 1 >= r.len() {
            return 0.0;
        }
        r[i] * (1.0 - f) + r[i + 1] * f
    };
    if bpm < 90.0 && (90.0..=150.0).contains(&(bpm * 2.0)) && at(lag / 2.0) >= 0.5 * r[best] {
        bpm *= 2.0;
    } else if bpm > 150.0 && (90.0..=150.0).contains(&(bpm / 2.0)) && at(lag * 2.0) >= 0.5 * r[best] {
        bpm /= 2.0;
    }
    Some((bpm, conf))
}

// ---------------------------------------------------------------------------
// Transition building blocks (pure, unit-tested)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq)]
enum Ending {
    /// the track is fading out by itself
    SelfFade,
    /// ends hard / loud
    Hard,
    /// not enough data
    Unknown,
}

/// Least-squares slope (dB/s) of (pos_ms, dB) samples.
fn slope_db_s(buf: &VecDeque<(f64, f32)>) -> Option<f32> {
    let n = buf.len();
    if n < 20 {
        return None;
    }
    let span = buf.back()?.0 - buf.front()?.0;
    if span < SLOPE_WIN_MS * 0.75 {
        return None;
    }
    let mx = buf.iter().map(|p| p.0).sum::<f64>() / n as f64;
    let my = buf.iter().map(|p| p.1 as f64).sum::<f64>() / n as f64;
    let (mut sxy, mut sxx) = (0.0f64, 0.0f64);
    for &(x, y) in buf {
        sxy += (x - mx) * (y as f64 - my);
        sxx += (x - mx) * (x - mx);
    }
    if sxx <= 1e-9 {
        return None;
    }
    Some((sxy / sxx * 1000.0) as f32)
}

/// Outro classifier over the last ~2 s of short-term level.
fn classify_ending(buf: &VecDeque<(f64, f32)>, body: f32) -> Ending {
    let Some(sl) = slope_db_s(buf) else { return Ending::Unknown };
    let last = buf.back().map_or(body, |p| p.1);
    if sl < SELF_FADE_SLOPE && last < body - 3.0 {
        Ending::SelfFade
    } else {
        Ending::Hard
    }
}

/// Dead-air test for one frame. `rel` is the short-term level relative to the
/// body loudness; `floor_rel` is where the raw noise floor lands relative to it.
fn is_dead(rel: f32, raw_db: f32, floor_rel: f32, thresh: f32) -> bool {
    rel <= thresh || (raw_db <= RAW_FLOOR && floor_rel <= thresh + 7.0)
}

#[derive(Clone, Copy, Default, Debug)]
struct DeadAir {
    ms: f32,
}

impl DeadAir {
    /// Returns true once the signal has been dead for `DEAD_HOLD_MS`.
    fn feed(&mut self, dt_ms: f32, dead: bool) -> bool {
        if dead {
            self.ms += dt_ms;
        } else {
            self.ms = 0.0;
        }
        self.ms >= DEAD_HOLD_MS
    }
}

/// Beat/bar grid in the track's position domain.
#[derive(Clone, Copy, Debug)]
struct Grid {
    beat: f64,
    bar: f64,
    /// a downbeat position (ms)
    phase: f64,
    /// first downbeat after the lead silence (phrase origin)
    origin: f64,
}

/// First grid point >= pos.
fn next_grid(pos: f64, phase: f64, period: f64) -> f64 {
    if period <= 0.0 {
        return pos;
    }
    phase + ((pos - phase) / period).ceil() * period
}

/// Last grid point <= pos.
fn prev_grid(pos: f64, phase: f64, period: f64) -> f64 {
    if period <= 0.0 {
        return pos;
    }
    phase + ((pos - phase) / period).floor() * period
}

/// Length of our own fade: 2 bars when the tempo is known, else 3 s.
fn fade_len(bpm: f32) -> f64 {
    if bpm > 0.0 {
        (8.0 * 60_000.0 / bpm as f64).clamp(1500.0, 6000.0)
    } else {
        HARD_FADE_MS
    }
}

/// Regular hard-ending plan: (fade start, skip position). The fade ends where
/// skip_next is sent; audio of the next track then lands on a downbeat.
fn plan_cut(limit: f64, grid: Option<Grid>, bpm: f32, lat: f64) -> (f64, f64) {
    let len = fade_len(bpm);
    let end = match grid {
        Some(g) => prev_grid(limit, g.phase, g.bar) - lat,
        None => limit,
    };
    (end - len, end)
}

/// Early-mix plan for a long low-energy tail, cut at the next phrase boundary
/// (or the next bar if no phrase boundary fits before `limit`).
fn plan_early(pos: f64, limit: f64, grid: Option<Grid>, bpm: f32, lat: f64) -> Option<(f64, f64)> {
    let len = fade_len(bpm);
    match grid {
        Some(g) => {
            let from = pos + len + lat;
            let mut cut = next_grid(from, g.origin, g.bar * PHRASE_BARS);
            if cut > limit {
                cut = next_grid(from, g.phase, g.bar);
            }
            (cut <= limit).then(|| (cut - lat - len, cut - lat))
        }
        None => (pos + len <= limit).then(|| (pos, pos + len)),
    }
}

/// Position at which to send skip_next so the next track starts on a downbeat
/// (or the next beat if the downbeat is far away).
fn beat_skip(pos: f64, grid: Option<Grid>, lat: f64) -> f64 {
    let Some(g) = grid else { return pos };
    let t = next_grid(pos + lat, g.phase, g.bar);
    let t = if t - pos > 2500.0 { next_grid(pos + lat, g.phase, g.beat) } else { t };
    t - lat
}

fn median(v: &VecDeque<f64>) -> Option<f64> {
    if v.is_empty() {
        return None;
    }
    let mut s: Vec<f64> = v.iter().copied().collect();
    s.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    Some(s[s.len() / 2])
}

/// Median of a 0.5 dB histogram covering -60..0 dB.
fn hist_median(h: &[u32; 120]) -> Option<f32> {
    let total: u64 = h.iter().map(|&x| x as u64).sum();
    if total == 0 {
        return None;
    }
    let mut acc = 0u64;
    for (i, &c) in h.iter().enumerate() {
        acc += c as u64;
        if acc * 2 >= total {
            return Some(-60.0 + (i as f32 + 0.5) * 0.5);
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Per-track accumulator
// ---------------------------------------------------------------------------

struct Acc {
    uri: String,
    loud_n: u32,
    hist: [u32; 120],
    hi_sum: f64,
    frames: u32,
    onsets: u32,
    flux_mean: f32,
    refractory: u32,
    prev: Option<[f32; 13]>,
    ring: VecDeque<f32>,
    since_est: usize,
    tempos: Vec<(f32, f32)>,
    last_loud_pos: f64,
    end_pos: f64,
    tail_valid: bool,
    tail_ms: Option<f32>,
    // downbeat phase: positive flux of the 40..150 Hz bands folded over a bar
    prev_low: Option<[f32; 8]>,
    grid_bpm: f32,
    bins: [f32; 64],
    phase_n: u32,
    // lead silence
    lead_ok: bool,
    pre: Vec<(f64, f32)>,
    // outro / intro profile
    outro_fade_ms: Option<f32>,
    intro_hot: Option<bool>,
}

impl Acc {
    fn new(uri: &str) -> Acc {
        Acc {
            uri: uri.to_string(),
            loud_n: 0,
            hist: [0; 120],
            hi_sum: 0.0,
            frames: 0,
            onsets: 0,
            flux_mean: 0.0,
            refractory: 0,
            prev: None,
            ring: VecDeque::with_capacity(WIN + 1),
            since_est: 0,
            tempos: Vec::new(),
            last_loud_pos: 0.0,
            end_pos: 0.0,
            tail_valid: true,
            tail_ms: None,
            prev_low: None,
            grid_bpm: 0.0,
            bins: [0.0; 64],
            phase_n: 0,
            lead_ok: true,
            pre: Vec::new(),
            outro_fade_ms: None,
            intro_hot: None,
        }
    }

    fn reset_onsets(&mut self) {
        self.ring.clear();
        self.prev = None;
        self.prev_low = None;
        self.since_est = 0;
    }

    fn set_grid(&mut self, bpm: f32) {
        if bpm <= 0.0 {
            return;
        }
        if self.grid_bpm <= 0.0 || (bpm / self.grid_bpm - 1.0).abs() > 0.015 {
            self.grid_bpm = bpm;
            self.bins = [0.0; 64];
            self.phase_n = 0;
        }
    }

    /// Outro tracking (also runs during fades while the volume is usable).
    fn track_tail(&mut self, pos: f64, comp_db: f32, raw_db: f32) {
        if comp_db > TAIL_DB && raw_db > RAW_FLOOR {
            self.last_loud_pos = pos;
        }
        self.end_pos = self.end_pos.max(pos);
    }

    /// Intro samples for the lead-silence measurement.
    fn track_lead(&mut self, pos: f64, comp_db: f32) {
        if self.lead_ok && pos < 20_000.0 && self.pre.len() < 1500 {
            self.pre.push((pos, comp_db));
        }
    }

    fn frame(&mut self, pos: f64, comp_db: f32, raw_db: f32, bands: &[f32; crate::audio::BANDS]) {
        self.frames += 1;
        if comp_db > GATE_DB && raw_db > RAW_FLOOR {
            let i = (((comp_db + 60.0) * 2.0).floor().max(0.0) as usize).min(119);
            self.hist[i] += 1;
            self.loud_n += 1;
            let all: f32 = bands.iter().sum::<f32>() / bands.len() as f32;
            let hi: f32 = bands[20..].iter().sum::<f32>() / (bands.len() - 20) as f32;
            self.hi_sum += (hi / (all + 1e-3)).min(2.0) as f64;
        }
        let mut low = [0f32; 13];
        low.copy_from_slice(&bands[..13]);
        let flux = match self.prev {
            Some(p) => low.iter().zip(p.iter()).map(|(a, b)| (a - b).max(0.0)).sum::<f32>(),
            None => 0.0,
        };
        self.prev = Some(low);
        // kick-range flux (bands 0..8 = 40..~150 Hz) for the downbeat phase
        let mut l8 = [0f32; 8];
        l8.copy_from_slice(&bands[..8]);
        let kflux = match self.prev_low {
            Some(p) => l8.iter().zip(p.iter()).map(|(a, b)| (a - b).max(0.0)).sum::<f32>(),
            None => 0.0,
        };
        self.prev_low = Some(l8);
        if self.grid_bpm > 0.0 {
            let bar = 240_000.0 / self.grid_bpm as f64;
            let b = ((pos.rem_euclid(bar) / bar) * 64.0).floor() as usize;
            self.bins[b.min(63)] += kflux;
            self.phase_n += 1;
        }
        // onset events for density
        if self.refractory > 0 {
            self.refractory -= 1;
        } else if flux > self.flux_mean * 1.8 + 0.05 {
            self.onsets += 1;
            self.refractory = 6;
        }
        self.flux_mean += (flux - self.flux_mean) * 0.02;
        // tempo windows
        self.ring.push_back(flux);
        if self.ring.len() > WIN {
            self.ring.pop_front();
        }
        self.since_est += 1;
        if self.ring.len() == WIN && self.since_est >= HOP {
            self.since_est = 0;
            let v: Vec<f32> = self.ring.iter().copied().collect();
            if let Some((b, c)) = estimate_bpm(&v, FPS) {
                if c >= 0.05 {
                    self.tempos.push((b, c));
                }
            }
        }
    }

    /// Median body loudness once `min_s` seconds of non-silent audio were seen.
    fn body(&self, min_s: f32) -> Option<f32> {
        if (self.loud_n as f32) < min_s * FPS {
            return None;
        }
        hist_median(&self.hist)
    }

    fn tempo(&self) -> (f32, f32) {
        let mut t = self.tempos.clone();
        if t.is_empty() && self.ring.len() >= HOP {
            let v: Vec<f32> = self.ring.iter().copied().collect();
            if let Some((b, c)) = estimate_bpm(&v, FPS) {
                t.push((b, c * 0.5));
            }
        }
        if t.is_empty() {
            return (0.0, 0.0);
        }
        t.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
        let med = t[t.len() / 2].0;
        let near = t.iter().filter(|x| (x.0 / med - 1.0).abs() < 0.04).count() as f32 / t.len() as f32;
        let mc = t.iter().map(|x| x.1).sum::<f32>() / t.len() as f32;
        (med, (mc * near).clamp(0.0, 1.0))
    }

    /// Downbeat phase (ms within a bar of `grid_bpm`) and confidence 0..1.
    fn downbeat(&self) -> Option<(f32, f32)> {
        if self.grid_bpm <= 0.0 || (self.phase_n as f32) < 20.0 * FPS {
            return None;
        }
        let mut fold = [0f32; 16];
        for (i, v) in self.bins.iter().enumerate() {
            fold[i % 16] += v;
        }
        let sm = |a: &[f32], i: usize| {
            let n = a.len();
            0.25 * a[(i + n - 1) % n] + 0.5 * a[i % n] + 0.25 * a[(i + 1) % n]
        };
        let mean = fold.iter().sum::<f32>() / 16.0;
        if mean <= 1e-6 {
            return None;
        }
        let mut jb = 0;
        for j in 1..16 {
            if sm(&fold, j) > sm(&fold, jb) {
                jb = j;
            }
        }
        let ratio = sm(&fold, jb) / mean;
        if ratio < 1.4 {
            return None;
        }
        let mut kb = 0;
        for k in 1..4 {
            if sm(&self.bins, jb + 16 * k) > sm(&self.bins, jb + 16 * kb) {
                kb = k;
            }
        }
        let bar = 240_000.0 / self.grid_bpm;
        let ms = ((jb + 16 * kb) as f32 + 0.5) / 64.0 * bar;
        Some((ms, ((ratio - 1.0) / 2.0).clamp(0.0, 1.0)))
    }

    /// Leading silence (ms) relative to `body`.
    fn lead(&self, body: f32) -> Option<f32> {
        if !self.lead_ok {
            return None;
        }
        let first = self.pre.first()?;
        if first.0 > 1500.0 {
            return None;
        }
        let thr = body + LEAD_REL_DB;
        if first.1 >= thr {
            return (first.0 < 400.0).then_some(0.0);
        }
        self.pre.iter().find(|p| p.1 >= thr).map(|p| p.0 as f32)
    }

    fn prof(&self, body: f32) -> Prof {
        let mut p = Prof::default();
        if let Some(l) = self.lead(body) {
            p.lead_ms = l;
        }
        if let Some(o) = self.outro_fade_ms {
            p.outro_fade_ms = o;
        }
        if let Some((ms, c)) = self.downbeat() {
            p.downbeat_ms = ms;
            p.grid_bpm = self.grid_bpm;
            p.downbeat_conf = c;
        }
        if let Some(h) = self.intro_hot {
            p.intro_hot = if h { 1.0 } else { 0.0 };
        }
        p
    }

    /// Features so far; None until ~`min_s` seconds of non-silent audio.
    fn feat(&self, min_s: f32, dur: f64) -> Option<Feat> {
        let loud = self.body(min_s)?;
        let (bpm, bpm_conf) = self.tempo();
        let secs = (self.frames as f32 / FPS).max(1.0);
        let loud01 = ((loud + 30.0) / 24.0).clamp(0.0, 1.0);
        let dens01 = (self.onsets as f32 / secs / 4.0).clamp(0.0, 1.0);
        let hi = (self.hi_sum / self.loud_n as f64) as f32;
        let hi01 = ((hi - 0.3) / 0.7).clamp(0.0, 1.0);
        let energy = (0.45 * loud01 + 0.35 * dens01 + 0.2 * hi01).clamp(0.0, 1.0);
        let tail = match self.tail_ms {
            Some(t) => t,
            None if self.tail_valid && dur > 0.0 && self.end_pos >= dur - 1500.0 && self.last_loud_pos > 0.0 => {
                let t = (dur - self.last_loud_pos).max(0.0) as f32;
                if t < 1000.0 { 0.0 } else { t }
            }
            None => -1.0,
        };
        Some(Feat { bpm, bpm_conf, energy, loud_db: loud, silence_tail_ms: tail })
    }
}

// ---------------------------------------------------------------------------
// Thread
// ---------------------------------------------------------------------------

struct Snap {
    connected: bool,
    ready: bool,
    uri: String,
    dur: f64,
    playing: bool,
    pos: f64,
    vol: u8,
    repeat_one: bool,
}

fn snap(engine: &Engine) -> Snap {
    let s = lock(&engine.state);
    Snap {
        connected: s.connected,
        ready: s.connected && !s.status.is_empty(),
        uri: s.track.as_ref().map(|t| t.uri.clone()).unwrap_or_default(),
        dur: s.track.as_ref().map_or(0.0, |t| t.duration_ms),
        playing: s.playing(),
        pos: s.position_ms(),
        vol: s.volume,
        repeat_one: s.repeat == "track",
    }
}

fn level_gain(loud_db: f32) -> f32 {
    (TARGET_DB - loud_db).clamp(-8.0, 6.0)
}

/// Commit a finished play to the DB and write the file.
fn finalize(inner: &Inner, acc: Option<Acc>, dur: f64) {
    let Some(acc) = acc else { return };
    let Some(f) = acc.feat(10.0, dur) else { return };
    let p = acc.prof(f.loud_db);
    let mut db = lock(&inner.db);
    let r = merge(db.get(&acc.uri).copied(), f, p);
    db.insert(acc.uri.clone(), r);
    save_db(&db, None);
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Mode {
    #[default]
    Idle,
    /// the track fades by itself; `learned` = from the profile, not live
    SelfFade { learned: bool },
    /// our own dB-linear fade, skip at `end`
    Fade { start: f64, end: f64 },
}

/// Per-play outro state.
#[derive(Default)]
struct Outro {
    mode: Mode,
    st: Option<f32>,
    buf: VecDeque<(f64, f32)>,
    dead: DeadAir,
    low_since: Option<f64>,
    last_body_pos: f64,
    skip_at: Option<f64>,
    plan: Option<(f64, f64)>,
    early: bool,
}

/// Per-play intro state (fade-in + onset learning).
struct Intro {
    /// -9 dB held until the audio starts
    held: bool,
    ramp: Option<f32>,
    first: Option<f64>,
    max_rel: f32,
    learned: bool,
    since: Instant,
}

impl Intro {
    fn new(held: bool) -> Intro {
        Intro { held, ramp: None, first: None, max_rel: -99.0, learned: false, since: Instant::now() }
    }

    fn gain(&self) -> f32 {
        match self.ramp {
            Some(t) => amp(FADE_IN_DB * (1.0 - (t / FADE_IN_S).min(1.0))),
            None if self.held => amp(FADE_IN_DB),
            None => 1.0,
        }
    }

    fn active(&self) -> bool {
        self.held || self.ramp.is_some()
    }
}

/// Transition length (ms) like Apple/Spotify's crossfade slider: the last part
/// of a track always fades down on a smooth curve, the next one rises from low.
static XFADE_MS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(6000);

pub fn set_crossfade(secs: f32) {
    XFADE_MS.store((secs.clamp(1.0, 12.0) * 1000.0) as u32, std::sync::atomic::Ordering::Relaxed);
}

/// Append a line to %APPDATA%\muzik\dj.log (kept small) for diagnosing transitions.
fn dlog(msg: &str) {
    use std::io::Write;
    let p = std::path::PathBuf::from(std::env::var("APPDATA").unwrap_or_default()).join("muzik").join("dj.log");
    if std::fs::metadata(&p).map(|m| m.len() > 512 * 1024).unwrap_or(false) {
        let _ = std::fs::remove_file(&p);
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&p) {
        let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0);
        let _ = writeln!(f, "{t:.1} {msg}");
    }
}

fn run(engine: Engine, an: Arc<Analyzer>, inner: Arc<Inner>) {
    let mut xin: Option<f32> = None; // seconds into the fade-in of a new track
    let mut quick: Option<(Instant, f32)> = None; // a skip was decided while still loud: fade first
    let mut last_dlog = Instant::now();
    let mut last_run: Option<bool> = None;
    let mut acc: Option<Acc> = None;
    let mut cur_uri = String::new();
    let mut cur_dur = 0.0f64;
    let mut last_pos = 0.0f64;
    let mut last_tick = Instant::now();
    let mut track_start = Instant::now();
    let mut playing_since: Option<Instant> = None;
    let mut gain = 0f32;
    let mut target_gain = 0f32;
    let mut factor = 1f32;
    let mut seek_lock = false;
    let mut skip_sent = false;
    let mut skip_time: Option<Instant> = None;
    let mut known: Option<Feat> = None;
    let mut prof = Prof::default();
    let mut last_sent: Option<u8> = None;
    let mut last_send: Option<Instant> = None;
    let mut last_save = Instant::now();
    let mut last_live = Instant::now();
    let mut o = Outro::default();
    let mut intro = Intro::new(false);
    let mut cont: Option<f32> = None;
    let mut last_body: Option<f32> = None;
    let mut intro_seek: Option<f64> = None;
    let mut own_seek_until: Option<Instant> = None;
    let mut rise_wait: Option<Instant> = None;
    let mut lat_samples: VecDeque<f64> = VecDeque::new();

    loop {
        let t0 = Instant::now();
        let dt = last_tick.elapsed().as_secs_f32().clamp(0.0, 0.25);
        last_tick = t0;
        let s = snap(&engine);
        let opts = *lock(&inner.opts);
        let analysis_on = opts.smart || opts.level || opts.analyze;
        let any = opts.smart || opts.level;
        let mut urgent = false;

        // first real Soloist state: adopt its volume
        {
            let mut v = lock(&inner.vol);
            if !v.init && s.ready {
                if !v.explicit {
                    v.user = s.vol;
                }
                v.init = true;
                last_sent = Some(s.vol);
            }
        }
        let init = lock(&inner.vol).init;

        // analyzer control
        let need_run = s.playing && (analysis_on || opts.vis);
        if last_run != Some(need_run) {
            an.set_running(need_run);
            last_run = Some(need_run);
        }
        if s.playing {
            playing_since.get_or_insert(t0);
        } else {
            playing_since = None;
        }
        let play_age = playing_since.map_or(0.0, |t| t.elapsed().as_secs_f32());
        let lv = if need_run { an.levels() } else { Default::default() };
        let raw_db = lv.rms * 60.0 - 60.0;
        let vol_db = 20.0 * (s.vol.max(1) as f32 / 100.0).log10();
        let comp_db = raw_db - vol_db;
        let own_seek = own_seek_until.map_or(false, |t| t0 < t);

        // track change / seek / replay
        if s.uri != cur_uri {
            let prev_near_end = cur_dur > 0.0 && last_pos >= cur_dur - 8000.0;
            let we_skipped = skip_sent;
            let transition = opts.smart && !s.repeat_one && !s.uri.is_empty() && (prev_near_end || we_skipped);
            let prev_heard = last_body.map(|b| b + gain);
            finalize(&inner, acc.take(), cur_dur);
            last_save = Instant::now();
            cur_uri = s.uri.clone();
            acc = (!cur_uri.is_empty()).then(|| Acc::new(&cur_uri));
            let rec = lock(&inner.db).get(&cur_uri).copied();
            known = rec.map(|r| r.f);
            prof = rec.map_or(Prof::default(), |r| r.p);
            if let (Some(a), Some(k)) = (acc.as_mut(), known) {
                if k.bpm > 0.0 && k.bpm_conf >= 0.15 {
                    a.set_grid(k.bpm);
                }
            }
            if let Some(k) = known {
                target_gain = level_gain(k.loud_db);
            }
            o = Outro::default();
            dlog(&format!("track {} transition={} prev_pos={:.0}/{:.0} we_skipped={}", &cur_uri[cur_uri.len().saturating_sub(8)..], transition, last_pos, cur_dur, we_skipped));
            xin = transition.then_some(0.0);
            quick = None;
            intro = Intro::new(transition && prof.intro_hot >= 0.5);
            cont = if transition { prev_heard } else { None };
            intro_seek = (opts.smart && !s.repeat_one && s.dur >= 30_000.0 && prof.lead_ms >= LEAD_MIN_MS)
                .then(|| prof.lead_ms as f64 - LEAD_MARGIN_MS);
            rise_wait = if we_skipped { skip_time } else { None };
            factor = intro.gain();
            urgent = true;
            seek_lock = false;
            skip_sent = false;
            skip_time = None;
            last_body = None;
            track_start = t0;
            *lock(&inner.live) = None;
        } else if !cur_uri.is_empty() {
            let expected = if s.playing { last_pos + dt as f64 * 1000.0 } else { last_pos };
            if (s.pos - expected).abs() > 2000.0 && track_start.elapsed() > Duration::from_millis(1500) && !own_seek {
                if last_pos >= cur_dur - 6000.0 && s.pos < 6000.0 {
                    // same track started again (repeat / replay)
                    let transition = opts.smart && !s.repeat_one && skip_sent;
                    finalize(&inner, acc.take(), cur_dur);
                    last_save = Instant::now();
                    let mut a = Acc::new(&cur_uri);
                    if let Some(k) = known {
                        if k.bpm > 0.0 && k.bpm_conf >= 0.15 {
                            a.set_grid(k.bpm);
                        }
                    }
                    acc = Some(a);
                    o = Outro::default();
                    intro = Intro::new(transition && prof.intro_hot >= 0.5);
                    factor = intro.gain();
                    urgent = true;
                    seek_lock = false;
                    skip_sent = false;
                    skip_time = None;
                    track_start = t0;
                } else {
                    // user seek: drop any outro plan
                    if s.pos >= cur_dur - OUTRO_WIN_MS {
                        seek_lock = true;
                    }
                    o = Outro::default();
                    intro_seek = None;
                    if let Some(a) = acc.as_mut() {
                        a.reset_onsets();
                        a.lead_ok = false;
                        if seek_lock {
                            a.tail_valid = false;
                        }
                    }
                }
            }
        }
        cur_dur = s.dur;
        last_pos = s.pos;
        let age = track_start.elapsed().as_secs_f32();
        let user = lock(&inner.vol).user;
        let stable = last_sent.map_or(false, |v| (v as i32 - s.vol as i32).abs() <= 1);
        // the output level can be trusted (compensated for our volume)
        let valid = s.playing && lv.active && s.vol >= 8 && stable && user > 0;

        // skip past a learned leading silence (only while playing)
        if let Some(target) = intro_seek {
            if age > 5.0 || !opts.smart {
                intro_seek = None;
            } else if s.playing {
                if s.pos < target - 150.0 {
                    engine.cmd_with("seek", json!({ "position_ms": target.round() as i64 }));
                    own_seek_until = Some(t0 + Duration::from_millis(2500));
                    if let Some(a) = acc.as_mut() {
                        a.lead_ok = false;
                    }
                }
                intro_seek = None;
            }
        }

        // body loudness of the current track
        let body_known = known.map(|k| k.loud_db).or_else(|| acc.as_ref().and_then(|a| a.body(8.0)));
        last_body = body_known.or(last_body);
        let body = body_known.unwrap_or(BODY_FALLBACK);
        let ref_db = body_known.or(cont.map(|h| h - gain)).unwrap_or(BODY_FALLBACK);

        // skip -> audio latency
        if let Some(t) = rise_wait {
            let el = t.elapsed().as_secs_f64() * 1000.0;
            if el > 4000.0 {
                rise_wait = None;
            } else if lv.active && raw_db > RAW_FLOOR + 6.0 {
                if (20.0..2500.0).contains(&el) {
                    lat_samples.push_back(el);
                    if lat_samples.len() > LAT_KEEP {
                        lat_samples.pop_front();
                    }
                }
                rise_wait = None;
            }
        }
        let lat = median(&lat_samples).unwrap_or(LAT_DEFAULT_MS);

        // analysis
        if let Some(a) = acc.as_mut() {
            if analysis_on && valid {
                a.track_lead(s.pos, comp_db);
            }
            if analysis_on && s.playing && lv.active && age > 0.7 && play_age > 0.7 && user > 0 {
                if s.vol >= 12 {
                    a.track_tail(s.pos, comp_db, raw_db);
                }
                if s.vol > 5 && factor >= 0.99 && !intro.active() && stable {
                    a.frame(s.pos, comp_db, raw_db, &lv.bands);
                }
            }
        }

        // intro: start the held fade-in with the audio, learn onset strength
        if intro.first.is_none() {
            let started = valid && comp_db > ref_db + LEAD_REL_DB;
            if started {
                intro.first = Some(s.pos);
            }
            if (started || intro.since.elapsed() > Duration::from_millis(2000)) && intro.held {
                intro.held = false;
                intro.ramp = Some(0.0);
            }
        }
        if let Some(f) = intro.first {
            if !intro.learned {
                if valid {
                    intro.max_rel = intro.max_rel.max(comp_db - ref_db);
                }
                if s.pos - f >= INTRO_WIN_MS {
                    intro.learned = true;
                    if let Some(a) = acc.as_mut() {
                        if analysis_on && f < 3000.0 + prof.lead_ms.max(0.0) as f64 {
                            a.intro_hot = Some(intro.max_rel >= INTRO_HOT_REL);
                        }
                    }
                }
            }
        }
        if let Some(t) = intro.ramp.as_mut() {
            if s.playing {
                *t += dt;
            }
            if *t >= FADE_IN_S {
                intro.ramp = None;
            }
        }
        if !opts.smart || s.repeat_one {
            intro.held = false;
            intro.ramp = None;
        }

        // leveling target (+ loudness continuity over the first 3 s)
        let base = if opts.level {
            match known {
                Some(k) => level_gain(k.loud_db),
                None => match acc.as_ref() {
                    Some(a) if a.loud_n as f32 >= 6.0 * FPS => a.body(6.0).map_or(target_gain, level_gain),
                    _ => target_gain,
                },
            }
        } else {
            0.0
        };
        target_gain = base;
        if age >= CONT_S || !opts.smart {
            cont = None;
        }
        let mut tau = 0.6;
        if let (Some(h), Some(k)) = (cont, known) {
            target_gain = (h - k.loud_db).clamp(base - CONT_LIMIT_DB, base + CONT_LIMIT_DB);
            tau = CONT_TAU;
        }
        gain += (target_gain - gain) * (1.0 - (-dt / tau).exp());

        // smart transitions (outro)
        let smart_ok = opts.smart && !s.repeat_one && !seek_lock && cur_dur >= 30_000.0 && age > 1.5;
        if smart_ok {
            // short-term level
            if valid {
                let a = 1.0 - (-dt / 0.06).exp();
                let st = match o.st {
                    Some(v) => v + (comp_db - v) * a,
                    None => comp_db,
                };
                o.st = Some(st);
                o.buf.push_back((s.pos, st));
                while o.buf.front().map_or(false, |p| p.0 < s.pos - SLOPE_WIN_MS) {
                    o.buf.pop_front();
                }
                let rel = st - body;
                if rel >= -3.0 {
                    o.last_body_pos = s.pos;
                }
                if rel < LOW_REL_DB {
                    o.low_since.get_or_insert(s.pos);
                } else {
                    o.low_since = None;
                }
            }
            let rel = o.st.map_or(0.0, |v| v - body);
            let floor_rel = (RAW_FLOOR - vol_db) - body;
            let in_win = s.pos >= cur_dur - OUTRO_WIN_MS;
            let tail = known.map_or(0.0, |k| k.silence_tail_ms as f64);
            let tail = if tail >= 1000.0 { tail } else { 0.0 };
            let limit = cur_dur - tail;

            if s.playing && !skip_sent && play_age > 1.0 {
                let mut skip_now = false;
                // 1. dead air: immediate, no fade
                if in_win && valid && o.dead.feed(dt * 1000.0, is_dead(rel, raw_db, floor_rel, DEAD_REL_DB)) {
                    skip_now = true;
                    if let Some(a) = acc.as_mut() {
                        if a.last_loud_pos > 0.0 {
                            a.tail_ms = Some((cur_dur - a.last_loud_pos).max(0.0) as f32);
                        }
                    }
                }
                if tail > 0.0 && s.pos >= limit {
                    skip_now = true;
                }

                // grid (only near the end)
                let grid = if s.pos >= limit - 40_000.0 {
                    let bpm_k = known.filter(|k| k.bpm > 0.0 && k.bpm_conf >= 0.15).map(|k| k.bpm);
                    let live = acc.as_ref().and_then(|a| a.downbeat().filter(|d| d.1 >= 0.25).map(|d| (a.grid_bpm, d.0)));
                    let stored = (prof.downbeat_ms >= 0.0 && prof.downbeat_conf >= 0.25)
                        .then_some((prof.grid_bpm, prof.downbeat_ms))
                        .filter(|g| bpm_k.map_or(false, |b| (g.0 / b - 1.0).abs() < 0.01));
                    live.or(stored).map(|(b, ph)| {
                        let beat = 60_000.0 / b as f64;
                        let bar = beat * 4.0;
                        let phase = ph as f64;
                        Grid { beat, bar, phase, origin: next_grid(prof.lead_ms.max(0.0) as f64, phase, bar) }
                    })
                } else {
                    None
                };
                let bpm = grid.map(|g| (60_000.0 / g.beat) as f32).or_else(|| known.filter(|k| k.bpm_conf >= 0.15).map(|k| k.bpm)).unwrap_or(0.0);
                if o.plan.is_none() && s.pos >= limit - 40_000.0 {
                    o.plan = Some(plan_cut(limit, grid, bpm, lat));
                }

                // 2. classify the ending
                match o.mode {
                    Mode::Idle => {
                        if prof.outro_fade_ms > 0.0 && s.pos >= prof.outro_fade_ms as f64 && (prof.outro_fade_ms as f64) >= limit - 60_000.0 {
                            o.mode = Mode::SelfFade { learned: true };
                        } else if in_win && valid && classify_ending(&o.buf, body) == Ending::SelfFade {
                            o.mode = Mode::SelfFade { learned: false };
                            if let Some(a) = acc.as_mut() {
                                a.outro_fade_ms = Some(o.last_body_pos.max(1.0) as f32);
                            }
                        } else if let Some((start, end)) = o.plan {
                            if s.pos >= start {
                                if classify_ending(&o.buf, body) == Ending::SelfFade {
                                    o.mode = Mode::SelfFade { learned: false };
                                    if let Some(a) = acc.as_mut() {
                                        a.outro_fade_ms = Some(o.last_body_pos.max(1.0) as f32);
                                    }
                                } else {
                                    o.mode = Mode::Fade { start, end: end.max(s.pos + 500.0) };
                                    if let Some(a) = acc.as_mut() {
                                        a.outro_fade_ms.get_or_insert(0.0);
                                    }
                                }
                            }
                        }
                    }
                    Mode::SelfFade { learned } => {
                        if !learned && valid && rel > -2.0 && o.skip_at.is_none() {
                            // false alarm, the track came back
                            o.mode = Mode::Idle;
                            if let Some(a) = acc.as_mut() {
                                a.outro_fade_ms = None;
                            }
                        } else if valid && o.skip_at.is_none() && is_dead(rel, raw_db, floor_rel, END_REL_DB) {
                            o.skip_at = Some(beat_skip(s.pos, grid, lat));
                        }
                    }
                    Mode::Fade { .. } => {}
                }

                // 3. early mix for a long low-energy tail
                if !o.early && in_win && matches!(o.mode, Mode::Idle | Mode::SelfFade { .. }) && o.skip_at.is_none() {
                    if o.low_since.map_or(false, |p| s.pos - p > LOW_HOLD_MS) {
                        if let Some((start, end)) = plan_early(s.pos, limit, grid, bpm, lat) {
                            o.mode = Mode::Fade { start, end };
                            o.early = true;
                        }
                    }
                }

                // 4. scheduled skips
                if let Mode::Fade { end, .. } = o.mode {
                    if s.pos >= end {
                        skip_now = true;
                    }
                }
                if o.skip_at.map_or(false, |t| s.pos >= t) {
                    skip_now = true;
                }
                if skip_now {
                    if opts.smart && (factor > 0.25 || quick.is_some()) {
                        // never cut audibly: take the level down first; the
                        // quick fade itself sends the skip when it is done
                        if quick.is_none() {
                            dlog(&format!("skip requested at pos={:.0} factor={factor:.2} -> quick fade", s.pos));
                            quick = Some((t0, factor));
                        }
                    } else {
                        dlog(&format!("skip pos={:.0} factor={factor:.2}", s.pos));
                        engine.cmd("skip_next");
                        skip_sent = true;
                        skip_time = Some(t0);
                    }
                }
            } else if !s.playing {
                o.dead = DeadAir::default();
            }
        } else {
            o.dead = DeadAir::default();
        }
        // skip had no effect (end of context): give the volume back
        if skip_sent && skip_time.map_or(false, |t| t.elapsed() > Duration::from_secs(4)) {
            o.mode = Mode::Idle;
            o.skip_at = None;
            quick = None;
        }

        let mut out = match o.mode {
            Mode::Fade { start, end } if smart_ok || skip_sent => {
                let t = ((s.pos - start) / (end - start).max(1.0)).clamp(0.0, 1.0) as f32;
                amp(FADE_FLOOR_DB * t)
            }
            _ => 1.0,
        };
        // always-on transition envelope (no overlap is possible, so: smooth
        // dip out, cut before the natural gap, rise in)
        let xf = XFADE_MS.load(std::sync::atomic::Ordering::Relaxed) as f64;
        if opts.smart && !s.repeat_one && cur_dur >= 30_000.0 && !seek_lock && s.playing {
            let tail = known.map_or(0.0, |k| k.silence_tail_ms as f64);
            let end = cur_dur - if tail >= 1000.0 { tail } else { 0.0 };
            let rem = end - s.pos;
            if rem < xf {
                let k = (1.0 - rem / xf).clamp(0.0, 1.0) as f32;
                out = out.min(amp(-26.0 * k.powf(1.5)));
                if rem <= 200.0 && !skip_sent {
                    dlog(&format!("cut pos={:.0} end={:.0} factor={factor:.2}", s.pos, end));
                    engine.cmd("skip_next");
                    skip_sent = true;
                    skip_time = Some(t0);
                }
            }
        }
        if let Some((q, from)) = quick {
            let k = (q.elapsed().as_secs_f32() / 1.2).min(1.0);
            out = out.min(from * (1.0 - k).powi(2) + 0.02);
            if k >= 1.0 && !skip_sent {
                dlog(&format!("skip after quick fade pos={:.0}", s.pos));
                engine.cmd("skip_next");
                skip_sent = true;
                skip_time = Some(t0);
            }
        }
        let mut env_in = 1.0f32;
        if let Some(t) = xin.as_mut() {
            if s.playing && s.pos > 50.0 {
                *t += dt;
            }
            let len = ((xf / 1000.0) as f32 * 0.5).clamp(1.2, 4.0);
            let k = (*t / len).min(1.0);
            env_in = amp(-20.0 * (1.0 - k) * (1.0 - k));
            if k >= 1.0 {
                xin = None;
            }
        }
        if !opts.smart {
            xin = None;
            env_in = 1.0;
        }
        let fin = intro.gain();
        let cf = (out * fin * env_in).clamp(0.0, 1.0);
        if (cf < 0.995 || out < 0.995) && last_dlog.elapsed() > Duration::from_millis(700) {
            last_dlog = Instant::now();
            dlog(&format!("env pos={:.0}/{:.0} out={out:.2} in={env_in:.2} mode={} user={} vol={}", s.pos, cur_dur, match o.mode { Mode::Idle => "idle", Mode::SelfFade { .. } => "selffade", Mode::Fade { .. } => "fade" }, lock(&inner.vol).user, s.vol));
        }
        factor = if urgent || intro.ramp.is_some() || cf < factor { cf } else { (factor + 1.5 * dt).min(cf) };

        // external volume change (phone app etc.)
        let mut user = user;
        let fading = factor < 0.999 || intro.active();
        let leveling = (target_gain - gain).abs() > 0.3;
        if init && s.connected && !fading && !leveling {
            if let Some(ls) = last_sent {
                let quiet = last_send.map_or(true, |t| t.elapsed() > Duration::from_millis(1500));
                if (s.vol as i32 - ls as i32).abs() >= 2 && quiet {
                    let mult = if any { 10f32.powf(gain / 20.0) } else { 1.0 };
                    user = (s.vol as f32 / mult).round().clamp(0.0, 100.0) as u8;
                    lock(&inner.vol).user = user;
                    last_sent = Some(s.vol);
                }
            }
        }

        // applied volume
        let applied: u8 = if !any {
            gain = 0.0;
            target_gain = 0.0;
            factor = 1.0;
            intro.held = false;
            intro.ramp = None;
            user
        } else {
            (user as f32 * 10f32.powf(gain / 20.0) * factor).round().clamp(0.0, 100.0) as u8
        };
        *lock(&inner.gain) = if opts.level { gain } else { 0.0 };

        let can_send = urgent || last_send.map_or(true, |t| t.elapsed() >= Duration::from_millis(50));
        if init && s.connected && last_sent != Some(applied) && can_send {
            engine.cmd_with("set_volume", json!({ "volume": applied }));
            last_sent = Some(applied);
            last_send = Some(Instant::now());
        }

        // live features, live tempo grid, periodic save
        if last_live.elapsed() >= Duration::from_secs(1) {
            last_live = Instant::now();
            if let Some(a) = acc.as_mut() {
                if known.map_or(true, |k| k.bpm_conf < 0.15) {
                    let (b, c) = a.tempo();
                    if c >= 0.2 {
                        a.set_grid(b);
                    }
                }
                if let Some(f) = a.feat(6.0, cur_dur) {
                    *lock(&inner.live) = Some((a.uri.clone(), f));
                }
            }
        }
        if last_save.elapsed() >= SAVE_EVERY {
            last_save = Instant::now();
            if let Some(a) = acc.as_ref() {
                if let Some(f) = a.feat(10.0, cur_dur) {
                    let p = a.prof(f.loud_db);
                    let db = lock(&inner.db);
                    let r = merge(db.get(&a.uri).copied(), f, p);
                    save_db(&db, Some((&a.uri, r)));
                }
            }
        }

        let period = if s.playing || fading { Duration::from_micros(16_667) } else { Duration::from_millis(100) };
        let el = t0.elapsed();
        if el < period {
            std::thread::sleep(period - el);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn train(bpm: f32, secs: f32, noise: f32) -> Vec<f32> {
        let n = (secs * FPS) as usize;
        let mut v = vec![0f32; n];
        let mut seed = 12345u32;
        for x in v.iter_mut() {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            *x = (seed >> 8) as f32 / (1u32 << 24) as f32 * noise;
        }
        let period = FPS * 60.0 / bpm;
        let mut k = 0.0f32;
        while (k.round() as usize) < n {
            v[k.round() as usize] += 1.0;
            k += period;
        }
        v
    }

    /// 2 s of short-term level at 60 Hz: `f(t_s)` relative dB, with jitter.
    fn levels(body: f32, f: impl Fn(f32) -> f32) -> VecDeque<(f64, f32)> {
        let mut seed = 777u32;
        (0..120)
            .map(|i| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let j = ((seed >> 8) as f32 / (1u32 << 24) as f32 - 0.5) * 1.0;
                let t = i as f32 / FPS;
                (200_000.0 + t as f64 * 1000.0, body + f(t) + j)
            })
            .collect()
    }

    #[test]
    fn dj_bpm_pulse_trains() {
        for &bpm in &[120.0f32, 100.0, 128.0, 140.0, 95.0, 174.0] {
            let v = train(bpm, 12.0, 0.15);
            let (b, c) = estimate_bpm(&v, FPS).expect("estimate");
            assert!((b - bpm).abs() < 2.0, "want {bpm}, got {b} (conf {c})");
            assert!(c > 0.3, "low confidence {c} for {bpm}");
        }
    }

    #[test]
    fn dj_bpm_fold_and_silence() {
        // 72 BPM pulses with an off-beat in between -> 144
        let mut v = train(72.0, 12.0, 0.05);
        let half = train(144.0, 12.0, 0.0);
        for (a, b) in v.iter_mut().zip(half.iter()) {
            *a = a.max(*b * 0.8);
        }
        let (b, _) = estimate_bpm(&v, FPS).unwrap();
        assert!((b - 144.0).abs() < 3.0, "got {b}");
        assert!(estimate_bpm(&vec![0.0; 720], FPS).is_none());
    }

    #[test]
    fn dj_merge_average() {
        let a = Feat { bpm: 120.0, bpm_conf: 0.5, energy: 0.4, loud_db: -10.0, silence_tail_ms: -1.0 };
        let r = merge(None, a, Prof::default());
        let p = Prof { lead_ms: 400.0, outro_fade_ms: 180_000.0, ..Prof::default() };
        let r = merge(Some(r), Feat { loud_db: -12.0, silence_tail_ms: 2000.0, ..a }, p);
        assert_eq!(r.n, 2);
        assert!((r.f.loud_db + 11.0).abs() < 1e-4);
        assert!((r.f.silence_tail_ms - 2000.0).abs() < 1e-3);
        assert!((r.p.lead_ms - 400.0).abs() < 1e-3);
        assert!((r.p.outro_fade_ms - 180_000.0).abs() < 1e-3);
        assert!(r.p.intro_hot < 0.0);
    }

    #[test]
    fn dj_profile_json_roundtrip_and_old_format() {
        let r = Rec {
            f: Feat { bpm: 124.0, bpm_conf: 0.6, energy: 0.7, loud_db: -9.5, silence_tail_ms: 1500.0 },
            p: Prof { lead_ms: 820.0, outro_fade_ms: 0.0, downbeat_ms: 310.0, grid_bpm: 124.0, downbeat_conf: 0.5, intro_hot: 1.0 },
            n: 3,
        };
        let back = parse_rec(&rec_json(&r));
        assert_eq!(back.p, r.p);
        assert_eq!(back.n, 3);
        // pre-profile files still load, profile unknown
        let old = parse_rec(&json!({"bpm": 120.0, "bpm_conf": 0.4, "energy": 0.5, "loud_db": -11.0, "silence_tail_ms": 0.0, "n": 2}));
        assert_eq!(old.p, Prof::default());
        assert!((old.f.loud_db + 11.0).abs() < 1e-4);
    }

    #[test]
    fn dj_outro_self_fading() {
        // -5 dB/s fade that is already 4 dB under the body
        let buf = levels(-12.0, |t| -4.0 - 5.0 * t);
        assert_eq!(classify_ending(&buf, -12.0), Ending::SelfFade);
        let sl = slope_db_s(&buf).unwrap();
        assert!((sl + 5.0).abs() < 0.5, "slope {sl}");
    }

    #[test]
    fn dj_outro_hard_ending() {
        // loud and flat right up to the end
        let buf = levels(-12.0, |_| 0.0);
        assert_eq!(classify_ending(&buf, -12.0), Ending::Hard);
        // gentle -1 dB/s sag is not a fade-out
        let buf = levels(-12.0, |t| -1.0 * t);
        assert_eq!(classify_ending(&buf, -12.0), Ending::Hard);
        // a loud last hit after a quick drop is not a fade-out (level still at body)
        let buf = levels(-12.0, |t| 6.0 - 4.0 * t);
        assert_eq!(classify_ending(&buf, -12.0), Ending::Hard);
        // too little data
        let short: VecDeque<(f64, f32)> = levels(-12.0, |_| 0.0).into_iter().take(30).collect();
        assert_eq!(classify_ending(&short, -12.0), Ending::Unknown);
    }

    #[test]
    fn dj_dead_air_detector() {
        let body = -12.0;
        let mut d = DeadAir::default();
        let frame = 1000.0 / FPS;
        // music: never dead
        for _ in 0..300 {
            assert!(!d.feed(frame, is_dead(-3.0, -20.0, -40.0, DEAD_REL_DB)));
        }
        // 35 dB under body: fires after 600 ms, not before
        let mut fired_at = None;
        for i in 0..60 {
            let lvl = body - 40.0;
            if d.feed(frame, is_dead(lvl - body, lvl, -40.0, DEAD_REL_DB)) {
                fired_at = Some(i);
                break;
            }
        }
        let n = fired_at.expect("dead air not detected");
        assert!((35..=37).contains(&n), "fired after {n} frames");
        // a short quiet gap interrupted by music resets the counter
        let mut d = DeadAir::default();
        for _ in 0..30 {
            assert!(!d.feed(frame, true));
        }
        assert!(!d.feed(frame, false));
        for _ in 0..30 {
            assert!(!d.feed(frame, true));
        }
        // quiet but present outro (-25 dB) is not dead air
        assert!(!is_dead(-25.0, -40.0, -45.0, DEAD_REL_DB));
        // raw floor counts only when the floor is far enough under the body
        assert!(is_dead(-20.0, -60.0, -30.0, DEAD_REL_DB));
        assert!(!is_dead(-20.0, -60.0, -15.0, DEAD_REL_DB));
    }

    #[test]
    fn dj_grid_and_plans() {
        assert_eq!(next_grid(1000.0, 250.0, 500.0), 1250.0);
        assert_eq!(next_grid(1250.0, 250.0, 500.0), 1250.0);
        assert_eq!(prev_grid(1249.0, 250.0, 500.0), 750.0);
        // 120 BPM: beat 500, bar 2000, 2-bar fade = 4 s
        let g = Grid { beat: 500.0, bar: 2000.0, phase: 100.0, origin: 100.0 };
        let (start, end) = plan_cut(200_000.0, Some(g), 120.0, 250.0);
        assert!((end + 250.0 - 198_100.0).abs() < 1e-6, "end {end}");
        assert!((end - start - 4000.0).abs() < 1e-6);
        // without tempo: 3 s fade to the limit
        assert_eq!(plan_cut(200_000.0, None, 0.0, 250.0), (197_000.0, 200_000.0));
        // beat-timed skip lands next audio on a downbeat
        let at = beat_skip(150_000.0, Some(g), 250.0);
        assert!(((at + 250.0 - 100.0) % 2000.0).abs() < 1e-6 && at >= 150_000.0);
        // early mix: phrase boundary (16 s) if it fits, else next bar
        let (_, e) = plan_early(150_000.0, 200_000.0, Some(g), 120.0, 250.0).unwrap();
        assert!(((e + 250.0 - 100.0) % 16_000.0).abs() < 1e-6);
        let (_, e) = plan_early(190_000.0, 199_000.0, Some(g), 120.0, 250.0).unwrap();
        assert!(((e + 250.0 - 100.0) % 2000.0).abs() < 1e-6 && e + 250.0 <= 199_000.0);
    }

    #[test]
    fn dj_lead_silence_and_body() {
        let mut a = Acc::new("x");
        for i in 0..120 {
            let pos = i as f64 * 1000.0 / 60.0;
            a.track_lead(pos, if pos < 900.0 { -58.0 } else { -12.0 });
        }
        let l = a.lead(-12.0).unwrap();
        assert!((900.0..920.0).contains(&l), "lead {l}");
        let mut h = [0u32; 120];
        h[96] = 10; // -12 dB
        h[40] = 3;
        assert!((hist_median(&h).unwrap() + 11.75).abs() < 1e-4);
    }
}
