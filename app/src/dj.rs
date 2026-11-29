//! "DJ": a background thread that owns the Soloist playback volume.
//!
//! - Track analysis from the WASAPI loopback (loudness, tempo, energy, outro
//!   silence), persisted to `%APPDATA%\muzik\track_features.json`.
//! - Loudness leveling (gain toward -16 dB, smoothed).
//! - Smart transitions: equal-power fade-out at the end, silence skip,
//!   fade-in after a faded transition.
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
const SKIP_DB: f32 = -48.0;
/// rms is clamped at -60 dBFS and smoothed; below this the raw value is noise floor
const RAW_FLOOR: f32 = -57.0;
/// 12 s tempo window, re-estimated every 6 s
const WIN: usize = 720;
const HOP: usize = 360;
const FADE_OUT_MS: f64 = 5000.0;
const FADE_IN_S: f32 = 1.2;
/// -12 dB amplitude
const FADE_IN_FROM: f32 = 0.251_188_6;
const SAVE_EVERY: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, Debug, Default)]
pub struct Feat {
    pub bpm: f32,
    pub bpm_conf: f32,
    pub energy: f32,
    pub loud_db: f32,
    pub silence_tail_ms: f32,
}

/// Stored record. Internally `silence_tail_ms < 0` means "unknown".
#[derive(Clone, Copy, Debug, Default)]
struct Rec {
    f: Feat,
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

fn load_db() -> HashMap<String, Rec> {
    let mut out = HashMap::new();
    let Ok(txt) = std::fs::read_to_string(db_path()) else { return out };
    let Ok(Value::Object(m)) = serde_json::from_str::<Value>(txt.trim_start_matches('\u{feff}')) else { return out };
    for (k, v) in m {
        let g = |key: &str, d: f64| v[key].as_f64().unwrap_or(d) as f32;
        let f = Feat {
            bpm: g("bpm", 0.0),
            bpm_conf: g("bpm_conf", 0.0),
            energy: g("energy", 0.0),
            loud_db: g("loud_db", TARGET_DB as f64),
            silence_tail_ms: g("silence_tail_ms", -1.0),
        };
        let n = v["n"].as_u64().unwrap_or(1).max(1) as u32;
        out.insert(k, Rec { f, n });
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

fn save_db(db: &HashMap<String, Rec>, extra: Option<(&str, Rec)>) {
    let mut m = Map::new();
    let mut put = |k: &str, r: &Rec| {
        m.insert(
            k.to_string(),
            json!({
                "bpm": r2(r.f.bpm),
                "bpm_conf": r2(r.f.bpm_conf),
                "energy": r2(r.f.energy),
                "loud_db": r2(r.f.loud_db),
                "silence_tail_ms": r2(r.f.silence_tail_ms.max(0.0)),
                "n": r.n,
            }),
        );
    };
    for (k, r) in db {
        put(k, r);
    }
    if let Some((k, r)) = extra {
        put(k, &r);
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
fn merge(old: Option<Rec>, new: Feat) -> Rec {
    let Some(o) = old else { return Rec { f: new, n: 1 } };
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
    Rec { f, n: o.n.saturating_add(1) }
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
// Per-track accumulator
// ---------------------------------------------------------------------------

struct Acc {
    uri: String,
    loud_sum: f64,
    loud_n: u32,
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
}

impl Acc {
    fn new(uri: &str) -> Acc {
        Acc {
            uri: uri.to_string(),
            loud_sum: 0.0,
            loud_n: 0,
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
        }
    }

    fn reset_onsets(&mut self) {
        self.ring.clear();
        self.prev = None;
        self.since_est = 0;
    }

    /// Outro tracking (also runs during fades while the volume is usable).
    fn track_tail(&mut self, pos: f64, comp_db: f32, raw_db: f32) {
        if comp_db > TAIL_DB && raw_db > RAW_FLOOR {
            self.last_loud_pos = pos;
        }
        self.end_pos = self.end_pos.max(pos);
    }

    fn frame(&mut self, comp_db: f32, raw_db: f32, bands: &[f32; crate::audio::BANDS]) {
        self.frames += 1;
        if comp_db > GATE_DB && raw_db > RAW_FLOOR {
            self.loud_sum += comp_db as f64;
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

    fn loud(&self) -> Option<f32> {
        (self.loud_n > 0).then(|| (self.loud_sum / self.loud_n as f64) as f32)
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

    /// Features so far; None until ~`min_s` seconds of non-silent audio.
    fn feat(&self, min_s: f32, dur: f64) -> Option<Feat> {
        if (self.loud_n as f32) < min_s * FPS {
            return None;
        }
        let loud = self.loud()?;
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
    let mut db = lock(&inner.db);
    let r = merge(db.get(&acc.uri).copied(), f);
    db.insert(acc.uri.clone(), r);
    save_db(&db, None);
}

fn run(engine: Engine, an: Arc<Analyzer>, inner: Arc<Inner>) {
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
    let mut fade_in_t: Option<f32> = None;
    let mut seek_lock = false;
    let mut skip_sent = false;
    let mut silent_ms = 0f32;
    let mut known: Option<Feat> = None;
    let mut last_sent: Option<u8> = None;
    let mut last_send: Option<Instant> = None;
    let mut last_save = Instant::now();
    let mut last_live = Instant::now();

    loop {
        let t0 = Instant::now();
        let dt = last_tick.elapsed().as_secs_f32().clamp(0.0, 0.25);
        last_tick = t0;
        let s = snap(&engine);
        let opts = *lock(&inner.opts);
        let analysis_on = opts.smart || opts.level || opts.analyze;
        let any = opts.smart || opts.level;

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

        // track change / seek / replay
        if s.uri != cur_uri {
            let prev_near_end = cur_dur > 0.0 && last_pos >= cur_dur - 8000.0;
            let prev_faded = factor < 0.9 || skip_sent;
            finalize(&inner, acc.take(), cur_dur);
            last_save = Instant::now();
            cur_uri = s.uri.clone();
            acc = (!cur_uri.is_empty()).then(|| Acc::new(&cur_uri));
            known = lock(&inner.db).get(&cur_uri).map(|r| r.f);
            if let Some(k) = known {
                target_gain = level_gain(k.loud_db);
            }
            fade_in_t = (opts.smart && !s.repeat_one && !cur_uri.is_empty() && (prev_near_end || prev_faded)).then_some(0.0);
            seek_lock = false;
            skip_sent = false;
            silent_ms = 0.0;
            track_start = t0;
            *lock(&inner.live) = None;
        } else if !cur_uri.is_empty() {
            let expected = if s.playing { last_pos + dt as f64 * 1000.0 } else { last_pos };
            if (s.pos - expected).abs() > 2000.0 && track_start.elapsed() > Duration::from_millis(1500) {
                if last_pos >= cur_dur - 6000.0 && s.pos < 6000.0 {
                    // same track started again (repeat / replay)
                    let prev_faded = factor < 0.9 || skip_sent;
                    finalize(&inner, acc.take(), cur_dur);
                    last_save = Instant::now();
                    acc = Some(Acc::new(&cur_uri));
                    fade_in_t = (opts.smart && !s.repeat_one && prev_faded).then_some(0.0);
                    seek_lock = false;
                    skip_sent = false;
                    track_start = t0;
                } else {
                    // user seek
                    if s.pos >= cur_dur - 25000.0 {
                        seek_lock = true;
                    }
                    if let Some(a) = acc.as_mut() {
                        a.reset_onsets();
                        if seek_lock {
                            a.tail_valid = false;
                        }
                    }
                }
                silent_ms = 0.0;
            }
        }
        cur_dur = s.dur;
        last_pos = s.pos;
        let age = track_start.elapsed().as_secs_f32();
        let user = lock(&inner.vol).user;
        let stable = last_sent.map_or(false, |v| (v as i32 - s.vol as i32).abs() <= 1);

        // analysis
        if let Some(a) = acc.as_mut() {
            if analysis_on && s.playing && lv.active && age > 0.7 && play_age > 0.7 && user > 0 {
                if s.vol >= 12 {
                    a.track_tail(s.pos, comp_db, raw_db);
                }
                if s.vol > 5 && factor >= 0.99 && fade_in_t.is_none() && stable {
                    a.frame(comp_db, raw_db, &lv.bands);
                }
            }
        }

        // leveling target
        if opts.level {
            match known {
                Some(k) => target_gain = level_gain(k.loud_db),
                None => {
                    if let Some(a) = acc.as_ref() {
                        if a.loud_n as f32 >= 6.0 * FPS {
                            if let Some(l) = a.loud() {
                                target_gain = level_gain(l);
                            }
                        }
                    }
                }
            }
        } else {
            target_gain = 0.0;
        }
        gain += (target_gain - gain) * (1.0 - (-dt / 0.6).exp());

        // smart transitions
        let mut out = 1.0f32;
        let smart_ok = opts.smart && !s.repeat_one && !seek_lock && cur_dur >= 30000.0 && age > 1.5;
        if smart_ok {
            let tail = known.map_or(0.0, |k| k.silence_tail_ms as f64);
            let tail = if tail >= 1000.0 { tail } else { 0.0 };
            let fade_end = cur_dur - tail;
            let fade_start = fade_end - FADE_OUT_MS;
            let ended = !s.playing && s.pos >= cur_dur - 1500.0;
            if s.pos >= fade_start && !ended {
                let t = ((s.pos - fade_start) / FADE_OUT_MS).clamp(0.0, 1.0) as f32;
                out = (t * std::f32::consts::FRAC_PI_2).cos();
            }
            if s.playing && !skip_sent && play_age > 1.0 {
                if tail > 0.0 && s.pos >= fade_end {
                    engine.cmd("skip_next");
                    skip_sent = true;
                }
                if !skip_sent && s.pos >= cur_dur - 20000.0 && lv.active && s.vol >= 12 && factor >= 0.3 {
                    if comp_db < SKIP_DB || raw_db <= RAW_FLOOR {
                        silent_ms += dt * 1000.0;
                    } else {
                        silent_ms = 0.0;
                    }
                    if silent_ms >= 1200.0 {
                        engine.cmd("skip_next");
                        skip_sent = true;
                        if let Some(a) = acc.as_mut() {
                            if a.last_loud_pos > 0.0 {
                                a.tail_ms = Some((cur_dur - a.last_loud_pos).max(0.0) as f32);
                            }
                        }
                    }
                } else {
                    silent_ms = 0.0;
                }
            }
        } else {
            silent_ms = 0.0;
        }
        let mut fin = 1.0f32;
        if !opts.smart || s.repeat_one {
            fade_in_t = None;
        }
        if let Some(t) = fade_in_t.as_mut() {
            if s.playing {
                *t += dt;
            }
            let x = (*t / FADE_IN_S).min(1.0);
            fin = FADE_IN_FROM + (1.0 - FADE_IN_FROM) * (x * std::f32::consts::FRAC_PI_2).sin();
            if x >= 1.0 {
                fade_in_t = None;
            }
        }
        let cf = (out * fin).clamp(0.0, 1.0);
        factor = if cf < factor { cf } else { (factor + 1.5 * dt).min(cf) };

        // external volume change (phone app etc.)
        let mut user = user;
        let fading = factor < 0.999 || fade_in_t.is_some();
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
            fade_in_t = None;
            user
        } else {
            (user as f32 * 10f32.powf(gain / 20.0) * factor).round().clamp(0.0, 100.0) as u8
        };
        *lock(&inner.gain) = if opts.level { gain } else { 0.0 };

        if init && s.connected && last_sent != Some(applied) && last_send.map_or(true, |t| t.elapsed() >= Duration::from_millis(50)) {
            engine.cmd_with("set_volume", json!({ "volume": applied }));
            last_sent = Some(applied);
            last_send = Some(Instant::now());
        }

        // live features + periodic save
        if last_live.elapsed() >= Duration::from_secs(1) {
            last_live = Instant::now();
            if let Some(a) = acc.as_ref() {
                if let Some(f) = a.feat(6.0, cur_dur) {
                    *lock(&inner.live) = Some((a.uri.clone(), f));
                }
            }
        }
        if last_save.elapsed() >= SAVE_EVERY {
            last_save = Instant::now();
            if let Some(a) = acc.as_ref() {
                if let Some(f) = a.feat(10.0, cur_dur) {
                    let db = lock(&inner.db);
                    let r = merge(db.get(&a.uri).copied(), f);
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
        let r = merge(None, a);
        let r = merge(Some(r), Feat { loud_db: -12.0, silence_tail_ms: 2000.0, ..a });
        assert_eq!(r.n, 2);
        assert!((r.f.loud_db + 11.0).abs() < 1e-4);
        assert!((r.f.silence_tail_ms - 2000.0).abs() < 1e-3);
    }
}
