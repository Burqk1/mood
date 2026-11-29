//! DJ transition planner: pure numbers, no I/O, no threads.
//!
//! The DJ engine (`dj.rs`) measures the audio and applies volume through
//! Soloist; it asks this module *when* and *how much*. See
//! docs/plan-katmanli-mimari.md §3.3–3.4.
//!
//! Rule: when either side of a transition cannot overlap (`Caps::overlap_ok`
//! is false: Spotify, YouTube) the plan is sequential: the outgoing track
//! fades down and is cut, then the incoming one rises from low. Only when both
//! sides allow it (local files, servers) is the plan a real crossfade.
#![allow(dead_code)]

use crate::source::{caps_of, Caps, SourceKind, Track};

/// The outgoing envelope only runs on tracks at least this long.
pub const MIN_SMART_MS: f64 = 30_000.0;
/// skip_next is sent this long before the audible end.
pub const CUT_LEAD_MS: f64 = 200.0;
/// A dead tail shorter than this is ignored.
pub const TAIL_MIN_MS: f64 = 1000.0;
/// Depth of the transition fade-out (dB at the cut).
pub const OUT_DEPTH_DB: f32 = -26.0;
/// Depth the incoming track rises from (dB).
pub const IN_DEPTH_DB: f32 = -20.0;
/// Incoming rise: half the crossfade setting, within these bounds.
pub const FADE_IN_MIN_MS: f64 = 1200.0;
pub const FADE_IN_MAX_MS: f64 = 4000.0;
/// Quick fade taken before a skip decided while the track is still loud.
pub const QUICK_FADE_MS: f64 = 1200.0;
/// Above this volume factor an early skip fades first.
pub const QUICK_FROM_MIN: f32 = 0.25;
const QUICK_FLOOR: f32 = 0.02;
/// Crossfade slider range.
pub const XFADE_MIN_MS: f64 = 1000.0;
pub const XFADE_MAX_MS: f64 = 12_000.0;
/// Our own hard-ending fade when the tempo is unknown.
pub const HARD_FADE_MS: f64 = 3000.0;
pub const PHRASE_BARS: f64 = 8.0;

pub(crate) fn amp(db: f32) -> f32 {
    10f32.powf(db / 20.0)
}

/// What the analysis knows about a track (subset of `dj::Feat`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Analysis {
    pub bpm: f32,
    pub bpm_conf: f32,
    pub energy: f32,
    /// trailing dead air (ms); < 0 or 0 = none / unknown
    pub silence_tail_ms: f32,
}

/// One side of a transition.
#[derive(Clone, Copy, Debug)]
pub struct Side {
    pub kind: SourceKind,
    pub caps: Caps,
    pub duration_ms: f64,
    pub feat: Option<Analysis>,
}

impl Side {
    pub fn new(kind: SourceKind, duration_ms: f64) -> Side {
        Side { kind, caps: caps_of(kind), duration_ms, feat: None }
    }

    pub fn with_feat(mut self, feat: Option<Analysis>) -> Side {
        self.feat = feat;
        self
    }

    pub fn of_track(t: &Track) -> Side {
        Side::new(t.id.kind, t.duration_ms as f64)
    }

    /// Dead tail long enough to cut before.
    pub fn dead_tail_ms(&self) -> f64 {
        let t = self.feat.map_or(0.0, |f| f.silence_tail_ms as f64);
        if t >= TAIL_MIN_MS { t } else { 0.0 }
    }

    /// Where the audible content ends.
    pub fn end_ms(&self) -> f64 {
        self.duration_ms - self.dead_tail_ms()
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Settings {
    /// the crossfade slider (ms); clamped to 1–12 s
    pub crossfade_ms: f64,
    /// smart transitions on/off
    pub smart: bool,
}

impl Settings {
    pub fn xfade(&self) -> f64 {
        self.crossfade_ms.clamp(XFADE_MIN_MS, XFADE_MAX_MS)
    }
}

/// The numbers of one transition, all positions in the outgoing track's ms.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TransitionPlan {
    /// true = real crossfade (both sides overlap_ok); false = out, then in
    pub overlap: bool,
    pub duration_ms: f64,
    /// audible end (duration minus a dead tail)
    pub end_ms: f64,
    pub fade_out_start_ms: f64,
    /// 0 = no transition fade-out
    pub fade_out_ms: f64,
    /// where the outgoing track is stopped (skip_next); None = let it end
    pub cut_ms: Option<f64>,
    /// where the incoming track starts (== cut when sequential)
    pub next_start_ms: Option<f64>,
    /// 0 = the incoming track starts at full level
    pub fade_in_ms: f64,
    /// fade taken before an early skip; 0 = skip immediately
    pub quick_fade_ms: f64,
}

/// Plan the transition from `out` to `inc` (None = next track unknown; treated
/// as non-overlapping).
pub fn plan(out: &Side, inc: Option<&Side>, s: &Settings) -> TransitionPlan {
    let end = out.end_ms();
    let overlap = out.caps.overlap_ok && inc.map_or(false, |i| i.caps.overlap_ok);
    let mut p = TransitionPlan {
        overlap: false,
        duration_ms: out.duration_ms,
        end_ms: end,
        fade_out_start_ms: end,
        fade_out_ms: 0.0,
        cut_ms: None,
        next_start_ms: None,
        fade_in_ms: 0.0,
        quick_fade_ms: 0.0,
    };
    if !s.smart {
        return p;
    }
    let xf = s.xfade();
    p.quick_fade_ms = QUICK_FADE_MS;
    if overlap {
        // crossfade: both fade over the whole slider length at the same time
        p.overlap = true;
        p.fade_in_ms = xf;
    } else {
        p.fade_in_ms = (xf * 0.5).clamp(FADE_IN_MIN_MS, FADE_IN_MAX_MS);
    }
    if out.duration_ms < MIN_SMART_MS {
        return p;
    }
    // a fade can never be longer than the audible part
    let len = xf.min(end.max(0.0));
    p.fade_out_ms = len;
    p.fade_out_start_ms = end - len;
    if p.overlap {
        let inc_len = inc.map_or(f64::MAX, |i| i.end_ms());
        let ov = len.min(inc_len.max(0.0));
        p.fade_out_ms = ov;
        p.fade_out_start_ms = end - ov;
        p.fade_in_ms = ov;
        p.cut_ms = Some(end);
        p.next_start_ms = Some(end - ov);
    } else {
        let cut = end - CUT_LEAD_MS;
        p.cut_ms = Some(cut);
        p.next_start_ms = Some(cut);
    }
    p
}

impl TransitionPlan {
    /// Outgoing gain at `pos` (smooth dB curve down to OUT_DEPTH_DB at the end).
    pub fn out_gain(&self, pos: f64) -> f32 {
        if self.fade_out_ms <= 0.0 {
            return 1.0;
        }
        let rem = self.end_ms - pos;
        if rem < self.fade_out_ms {
            let k = (1.0 - rem / self.fade_out_ms).clamp(0.0, 1.0) as f32;
            amp(OUT_DEPTH_DB * k.powf(1.5))
        } else {
            1.0
        }
    }

    /// Time to stop the outgoing track.
    pub fn should_cut(&self, pos: f64) -> bool {
        self.fade_out_ms > 0.0 && pos > self.fade_out_start_ms && self.cut_ms.map_or(false, |c| pos >= c)
    }

    /// Incoming gain `t_s` seconds into its rise.
    pub fn in_gain(&self, t_s: f32) -> f32 {
        if self.fade_in_ms <= 0.0 {
            return 1.0;
        }
        let k = self.in_progress(t_s);
        amp(IN_DEPTH_DB * (1.0 - k) * (1.0 - k))
    }

    pub fn in_progress(&self, t_s: f32) -> f32 {
        if self.fade_in_ms <= 0.0 {
            return 1.0;
        }
        (t_s / (self.fade_in_ms / 1000.0) as f32).min(1.0)
    }

    pub fn in_done(&self, t_s: f32) -> bool {
        self.in_progress(t_s) >= 1.0
    }

    /// Should a skip decided now (at volume `factor`) fade first?
    pub fn early_skip_fades(&self, factor: f32, quick_running: bool) -> bool {
        self.quick_fade_ms > 0.0 && (factor > QUICK_FROM_MIN || quick_running)
    }

    /// Quick-fade gain `el_s` seconds after it started from `from`.
    pub fn quick_gain(&self, from: f32, el_s: f32) -> f32 {
        let k = self.quick_progress(el_s);
        from * (1.0 - k).powi(2) + QUICK_FLOOR
    }

    pub fn quick_progress(&self, el_s: f32) -> f32 {
        if self.quick_fade_ms <= 0.0 {
            return 1.0;
        }
        (el_s / (self.quick_fade_ms / 1000.0) as f32).min(1.0)
    }

    pub fn quick_done(&self, el_s: f32) -> bool {
        self.quick_progress(el_s) >= 1.0
    }

    /// One dj.log line.
    pub fn describe(&self) -> String {
        format!(
            "plan {} end={:.0}/{:.0} fade_out={:.0}@{:.0} cut={} fade_in={:.0} quick={:.0}",
            if self.overlap { "overlap" } else { "seq" },
            self.end_ms,
            self.duration_ms,
            self.fade_out_ms,
            self.fade_out_start_ms,
            self.cut_ms.map_or("-".to_string(), |c| format!("{c:.0}")),
            self.fade_in_ms,
            self.quick_fade_ms
        )
    }
}

// ---------------------------------------------------------------------------
// Smart-outro building blocks (beat grid, own fades, early mix)
// ---------------------------------------------------------------------------

/// Beat/bar grid in the track's position domain.
#[derive(Clone, Copy, Debug)]
pub struct Grid {
    pub beat: f64,
    pub bar: f64,
    /// a downbeat position (ms)
    pub phase: f64,
    /// first downbeat after the lead silence (phrase origin)
    pub origin: f64,
}

/// First grid point >= pos.
pub fn next_grid(pos: f64, phase: f64, period: f64) -> f64 {
    if period <= 0.0 {
        return pos;
    }
    phase + ((pos - phase) / period).ceil() * period
}

/// Last grid point <= pos.
pub fn prev_grid(pos: f64, phase: f64, period: f64) -> f64 {
    if period <= 0.0 {
        return pos;
    }
    phase + ((pos - phase) / period).floor() * period
}

/// Length of our own fade: 2 bars when the tempo is known, else 3 s.
pub fn fade_len(bpm: f32) -> f64 {
    if bpm > 0.0 {
        (8.0 * 60_000.0 / bpm as f64).clamp(1500.0, 6000.0)
    } else {
        HARD_FADE_MS
    }
}

/// Regular hard-ending plan: (fade start, skip position). The fade ends where
/// skip_next is sent; audio of the next track then lands on a downbeat.
pub fn plan_cut(limit: f64, grid: Option<Grid>, bpm: f32, lat: f64) -> (f64, f64) {
    let len = fade_len(bpm);
    let end = match grid {
        Some(g) => prev_grid(limit, g.phase, g.bar) - lat,
        None => limit,
    };
    (end - len, end)
}

/// Early-mix plan for a long low-energy tail, cut at the next phrase boundary
/// (or the next bar if no phrase boundary fits before `limit`).
pub fn plan_early(pos: f64, limit: f64, grid: Option<Grid>, bpm: f32, lat: f64) -> Option<(f64, f64)> {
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
pub fn beat_skip(pos: f64, grid: Option<Grid>, lat: f64) -> f64 {
    let Some(g) = grid else { return pos };
    let t = next_grid(pos + lat, g.phase, g.bar);
    let t = if t - pos > 2500.0 { next_grid(pos + lat, g.phase, g.beat) } else { t };
    t - lat
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sp(dur: f64) -> Side {
        Side::new(SourceKind::Spotify, dur)
    }
    fn set(secs: f64) -> Settings {
        Settings { crossfade_ms: secs * 1000.0, smart: true }
    }

    /// The pre-planner inline formulas from dj.rs, for equivalence checks.
    fn old_out(pos: f64, end: f64, xf: f64) -> f32 {
        let rem = end - pos;
        if rem < xf {
            let k = (1.0 - rem / xf).clamp(0.0, 1.0) as f32;
            amp(-26.0 * k.powf(1.5))
        } else {
            1.0
        }
    }

    #[test]
    fn plan_spotify_to_spotify_is_sequential() {
        let p = plan(&sp(200_000.0), Some(&sp(180_000.0)), &set(6.0));
        assert!(!p.overlap);
        assert_eq!(p.end_ms, 200_000.0);
        assert_eq!(p.fade_out_ms, 6000.0);
        assert_eq!(p.fade_out_start_ms, 194_000.0);
        assert_eq!(p.cut_ms, Some(199_800.0));
        assert_eq!(p.next_start_ms, p.cut_ms);
        assert_eq!(p.fade_in_ms, 3000.0);
        assert_eq!(p.quick_fade_ms, 1200.0);
        // identical to the old inline envelope everywhere
        for i in 0..2200 {
            let pos = 190_000.0 + i as f64 * 5.0;
            assert!((p.out_gain(pos) - old_out(pos, 200_000.0, 6000.0)).abs() < 1e-6, "pos {pos}");
            let old_cut = 200_000.0 - pos < 6000.0 && 200_000.0 - pos <= 200.0;
            assert_eq!(p.should_cut(pos), old_cut, "pos {pos}");
        }
        assert!((p.out_gain(200_000.0) - amp(-26.0)).abs() < 1e-6);
        // Spotify -> YouTube / Local are sequential too
        for k in [SourceKind::YouTube, SourceKind::Local, SourceKind::Server] {
            assert!(!plan(&sp(200_000.0), Some(&Side::new(k, 200_000.0)), &set(6.0)).overlap);
            assert!(!plan(&Side::new(k, 200_000.0), Some(&sp(200_000.0)), &set(6.0)).overlap);
        }
        // unknown next: never overlap
        assert!(!plan(&Side::new(SourceKind::Local, 200_000.0), None, &set(6.0)).overlap);
    }

    #[test]
    fn plan_dead_tail_moves_the_end() {
        let f = Analysis { silence_tail_ms: 4000.0, ..Default::default() };
        let p = plan(&sp(200_000.0).with_feat(Some(f)), None, &set(6.0));
        assert_eq!(p.end_ms, 196_000.0);
        assert_eq!(p.cut_ms, Some(195_800.0));
        // tails under 1 s are ignored
        let f = Analysis { silence_tail_ms: 800.0, ..Default::default() };
        assert_eq!(plan(&sp(200_000.0).with_feat(Some(f)), None, &set(6.0)).end_ms, 200_000.0);
    }

    #[test]
    fn plan_long_vs_short_crossfade() {
        let long = plan(&sp(200_000.0), None, &set(12.0));
        let short = plan(&sp(200_000.0), None, &set(1.0));
        assert_eq!(long.fade_out_ms, 12_000.0);
        assert_eq!(long.fade_in_ms, 4000.0); // capped
        assert_eq!(short.fade_out_ms, 1000.0);
        assert_eq!(short.fade_in_ms, 1200.0); // floor
        assert_eq!(long.cut_ms, short.cut_ms);
        // out of range settings are clamped like set_crossfade did
        assert_eq!(plan(&sp(200_000.0), None, &set(30.0)).fade_out_ms, 12_000.0);
        assert_eq!(plan(&sp(200_000.0), None, &set(0.0)).fade_out_ms, 1000.0);
        // the rise: -20 dB at 0, full at the end
        assert!((long.in_gain(0.0) - amp(-20.0)).abs() < 1e-6);
        assert!(!long.in_done(3.9) && long.in_done(4.0));
        assert_eq!(long.in_gain(4.0), 1.0);
        // smart off: nothing at all
        let off = plan(&sp(200_000.0), None, &Settings { crossfade_ms: 6000.0, smart: false });
        assert_eq!((off.fade_out_ms, off.fade_in_ms, off.quick_fade_ms, off.cut_ms), (0.0, 0.0, 0.0, None));
        assert_eq!(off.out_gain(199_900.0), 1.0);
        assert!(!off.should_cut(199_900.0));
    }

    #[test]
    fn plan_track_shorter_than_fade() {
        // under 30 s: no outgoing envelope, but the next one still rises
        let p = plan(&sp(20_000.0), None, &set(12.0));
        assert_eq!(p.fade_out_ms, 0.0);
        assert_eq!(p.cut_ms, None);
        assert_eq!(p.out_gain(19_900.0), 1.0);
        assert_eq!(p.fade_in_ms, 4000.0);
        // long dead tail leaves 8 s of audio: the fade covers only that
        let f = Analysis { silence_tail_ms: 32_000.0, ..Default::default() };
        let p = plan(&sp(40_000.0).with_feat(Some(f)), None, &set(12.0));
        assert_eq!(p.end_ms, 8000.0);
        assert_eq!(p.fade_out_ms, 8000.0);
        assert_eq!(p.fade_out_start_ms, 0.0);
        assert!(p.out_gain(0.0) <= 1.0 && p.out_gain(8000.0) < 0.1);
    }

    #[test]
    fn plan_early_skip_quick_fade() {
        let p = plan(&sp(200_000.0), None, &set(6.0));
        assert!(p.early_skip_fades(0.8, false));
        assert!(!p.early_skip_fades(0.2, false));
        assert!(p.early_skip_fades(0.2, true));
        assert!((p.quick_gain(0.8, 0.0) - 0.82).abs() < 1e-6);
        assert!((p.quick_gain(0.8, 0.6) - (0.8 * 0.25 + 0.02)).abs() < 1e-6);
        assert!(!p.quick_done(1.1) && p.quick_done(1.2));
        assert!((p.quick_gain(0.8, 5.0) - 0.02).abs() < 1e-6);
        let off = plan(&sp(200_000.0), None, &Settings { crossfade_ms: 6000.0, smart: false });
        assert!(!off.early_skip_fades(0.8, false));
    }

    #[test]
    fn plan_both_overlap_ok_crossfades() {
        let a = Side::new(SourceKind::Local, 200_000.0);
        let b = Side::new(SourceKind::Server, 180_000.0);
        let p = plan(&a, Some(&b), &set(8.0));
        assert!(p.overlap);
        assert_eq!(p.fade_out_ms, 8000.0);
        assert_eq!(p.fade_in_ms, 8000.0);
        assert_eq!(p.next_start_ms, Some(192_000.0));
        assert_eq!(p.cut_ms, Some(200_000.0));
        // a very short incoming track shortens the overlap
        let tiny = Side::new(SourceKind::Local, 5000.0);
        let p = plan(&a, Some(&tiny), &set(8.0));
        assert_eq!(p.fade_out_ms, 5000.0);
        assert_eq!(p.next_start_ms, Some(195_000.0));
    }

    #[test]
    fn plan_grid_and_cuts() {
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
}
