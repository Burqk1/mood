//! Windows audio helpers: output-device listing, endpoint master volume and a
//! lightweight WASAPI loopback analyzer (levels + 32-band spectrum).
//!
//! All COM work happens on threads we own (MTA), never on the UI thread.

#![allow(dead_code)]

use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::{
    eConsole, eRender, IAudioCaptureClient, IAudioClient, IMMDevice, IMMDeviceEnumerator,
    MMDeviceEnumerator, AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED,
    AUDCLNT_STREAMFLAGS_LOOPBACK, DEVICE_STATE_ACTIVE, WAVEFORMATEX,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL,
    COINIT_MULTITHREADED, STGM_READ,
};

// ---------------------------------------------------------------------------
// Public types
// ---------------------------------------------------------------------------

pub const BANDS: usize = 32;

#[derive(Clone, Default)]
pub struct Levels {
    /// RMS level mapped from -60..0 dBFS to 0..1.
    pub rms: f32,
    /// Peak L/R mapped from -60..0 dBFS to 0..1.
    pub peak: [f32; 2],
    /// 32 log-spaced bands 40 Hz..16 kHz, 0..1.
    pub bands: [f32; BANDS],
    /// True while a loopback stream is open.
    pub active: bool,
}

#[derive(Clone, Debug)]
pub struct Device {
    pub id: String,
    pub name: String,
    pub default: bool,
}

// ---------------------------------------------------------------------------
// COM helpers
// ---------------------------------------------------------------------------

struct ComGuard(bool);
impl ComGuard {
    fn new() -> Self {
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        ComGuard(hr.is_ok())
    }
}
impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}

/// Run `f` on a fresh COM (MTA) thread and wait for the result.
fn with_com<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    thread::Builder::new()
        .name("muzik-audio-com".into())
        .spawn(move || {
            let _com = ComGuard::new();
            f()
        })
        .ok()?
        .join()
        .ok()
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn enumerator() -> Option<IMMDeviceEnumerator> {
    unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok() }
}

fn take_pwstr(p: PWSTR) -> Option<String> {
    if p.is_null() {
        return None;
    }
    let s = unsafe { p.to_string().ok() };
    unsafe { CoTaskMemFree(Some(p.0 as *const _)) };
    s
}

fn device_id(d: &IMMDevice) -> Option<String> {
    take_pwstr(unsafe { d.GetId().ok()? })
}

fn friendly_name(d: &IMMDevice) -> Option<String> {
    unsafe {
        let store = d.OpenPropertyStore(STGM_READ).ok()?;
        let pv = store.GetValue(&PKEY_Device_FriendlyName).ok()?;
        let s = pv.to_string();
        if s.is_empty() {
            None
        } else {
            Some(s)
        }
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn get_device(en: &IMMDeviceEnumerator, id: Option<&str>) -> Option<IMMDevice> {
    unsafe {
        match id {
            Some(id) => {
                let w = wide(id);
                en.GetDevice(PCWSTR(w.as_ptr())).ok()
            }
            None => en.GetDefaultAudioEndpoint(eRender, eConsole).ok(),
        }
    }
}

fn default_id(en: &IMMDeviceEnumerator) -> Option<String> {
    get_device(en, None).and_then(|d| device_id(&d))
}

// ---------------------------------------------------------------------------
// Device list + volume
// ---------------------------------------------------------------------------

/// Active render endpoints. Blocks for a few ms (runs on a COM worker thread).
pub fn devices() -> Vec<Device> {
    with_com(|| {
        let mut out = Vec::new();
        let Some(en) = enumerator() else { return out };
        let def = default_id(&en);
        let Ok(coll) = (unsafe { en.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE) }) else {
            return out;
        };
        let n = unsafe { coll.GetCount() }.unwrap_or(0);
        for i in 0..n {
            let Ok(d) = (unsafe { coll.Item(i) }) else { continue };
            let Some(id) = device_id(&d) else { continue };
            let name = friendly_name(&d).unwrap_or_else(|| id.clone());
            let default = def.as_deref() == Some(id.as_str());
            out.push(Device { id, name, default });
        }
        out
    })
    .unwrap_or_default()
}

fn endpoint_volume(id: Option<&str>) -> Option<IAudioEndpointVolume> {
    let en = enumerator()?;
    let d = get_device(&en, id)?;
    unsafe { d.Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None).ok() }
}

/// Windows master volume (scalar 0..1) of an endpoint (None = default).
pub fn get_volume(id: Option<&str>) -> Option<f32> {
    let id = id.map(str::to_owned);
    with_com(move || {
        let v = endpoint_volume(id.as_deref())?;
        unsafe { v.GetMasterVolumeLevelScalar().ok() }
    })
    .flatten()
}

type VolMsg = (Option<String>, f32);

fn volume_worker() -> &'static Mutex<Option<Sender<VolMsg>>> {
    static TX: OnceLock<Mutex<Option<Sender<VolMsg>>>> = OnceLock::new();
    TX.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<VolMsg>();
        let ok = thread::Builder::new()
            .name("muzik-volume".into())
            .spawn(move || volume_loop(rx))
            .is_ok();
        Mutex::new(ok.then_some(tx))
    })
}

fn volume_loop(rx: Receiver<VolMsg>) {
    let _com = ComGuard::new();
    let mut cached: Option<(Option<String>, IAudioEndpointVolume)> = None;
    while let Ok(mut msg) = rx.recv() {
        // Coalesce slider spam: only apply the latest value.
        while let Ok(m) = rx.try_recv() {
            msg = m;
        }
        let (id, v) = msg;
        if !v.is_finite() {
            continue;
        }
        let v = v.clamp(0.0, 1.0);
        for attempt in 0..2 {
            if cached.as_ref().map(|(cid, _)| cid != &id).unwrap_or(true) {
                cached = endpoint_volume(id.as_deref()).map(|e| (id.clone(), e));
            }
            let Some((_, ep)) = cached.as_ref() else { break };
            let r = unsafe { ep.SetMasterVolumeLevelScalar(v, std::ptr::null()) };
            if r.is_ok() || attempt == 1 {
                break;
            }
            cached = None; // device probably went away; re-acquire once
        }
    }
}

/// Set Windows master volume (scalar 0..1). Non-blocking; latest value wins.
pub fn set_volume(id: Option<&str>, v: f32) {
    let guard = lock(volume_worker());
    if let Some(tx) = guard.as_ref() {
        let _ = tx.send((id.map(str::to_owned), v));
    }
}

// ---------------------------------------------------------------------------
// Analyzer
// ---------------------------------------------------------------------------

struct Ctrl {
    device: Option<String>,
    running: bool,
    gen: u64,
    quit: bool,
}

struct Shared {
    levels: Mutex<Levels>,
    ctrl: Mutex<Ctrl>,
    cv: Condvar,
}

pub struct Analyzer {
    shared: Arc<Shared>,
}

impl Analyzer {
    /// Spawn the analyzer thread. Never panics; on failure levels stay default.
    pub fn start() -> Analyzer {
        let shared = Arc::new(Shared {
            levels: Mutex::new(Levels::default()),
            ctrl: Mutex::new(Ctrl { device: None, running: true, gen: 0, quit: false }),
            cv: Condvar::new(),
        });
        let sh = shared.clone();
        let _ = thread::Builder::new()
            .name("muzik-analyzer".into())
            .spawn(move || analyzer_main(sh));
        Analyzer { shared }
    }

    /// Choose the endpoint to capture (None = follow the default device).
    pub fn set_device(&self, id: Option<String>) {
        let mut c = lock(&self.shared.ctrl);
        if c.device != id {
            c.device = id;
            c.gen += 1;
            self.shared.cv.notify_all();
        }
    }

    /// Pause (release the stream) or resume capture.
    pub fn set_running(&self, on: bool) {
        let mut c = lock(&self.shared.ctrl);
        if c.running != on {
            c.running = on;
            self.shared.cv.notify_all();
        }
    }

    pub fn levels(&self) -> Levels {
        lock(&self.shared.levels).clone()
    }
}

impl Drop for Analyzer {
    fn drop(&mut self) {
        lock(&self.shared.ctrl).quit = true;
        self.shared.cv.notify_all();
    }
}

enum Exit {
    Quit,
    Reconfigure,
    Error,
}

fn analyzer_main(sh: Arc<Shared>) {
    let _com = ComGuard::new();
    let mut dsp = Dsp::new();
    loop {
        let (dev, gen) = {
            let mut c = lock(&sh.ctrl);
            while !c.running && !c.quit {
                *lock(&sh.levels) = Levels::default();
                dsp.reset();
                c = sh.cv.wait(c).unwrap_or_else(|e| e.into_inner());
            }
            if c.quit {
                return;
            }
            (c.device.clone(), c.gen)
        };

        let exit = match Capture::open(dev.as_deref()) {
            Some(cap) => run_capture(&sh, cap, gen, &mut dsp),
            None => Exit::Error,
        };
        match exit {
            Exit::Quit => return,
            Exit::Reconfigure => {}
            Exit::Error => {
                // Device missing/invalidated: keep decaying to zero, retry ~1 s later.
                let t0 = Instant::now();
                let mut last = Instant::now();
                while t0.elapsed() < Duration::from_millis(1000) {
                    {
                        let c = lock(&sh.ctrl);
                        if c.quit {
                            return;
                        }
                        if c.gen != gen || !c.running {
                            break;
                        }
                        let _ = sh.cv.wait_timeout(c, Duration::from_millis(33));
                    }
                    let dt = last.elapsed().as_secs_f32();
                    last = Instant::now();
                    let mut l = dsp.tick(dt, 48000, false);
                    l.active = false;
                    *lock(&sh.levels) = l;
                }
            }
        }
    }
}

fn run_capture(sh: &Shared, cap: Capture, gen: u64, dsp: &mut Dsp) -> Exit {
    let follow_default = lock(&sh.ctrl).device.is_none();
    let en = enumerator();
    let mut last_default_check = Instant::now();
    let mut last = Instant::now();
    loop {
        {
            let c = lock(&sh.ctrl);
            let (c, _) = sh
                .cv
                .wait_timeout(c, Duration::from_millis(16))
                .unwrap_or_else(|e| e.into_inner());
            if c.quit {
                return Exit::Quit;
            }
            if c.gen != gen || !c.running {
                return Exit::Reconfigure;
            }
        }

        let got = match cap.drain(dsp) {
            Ok(n) => n > 0,
            Err(_) => return Exit::Error,
        };

        let dt = last.elapsed().as_secs_f32().min(0.25);
        last = Instant::now();
        let mut l = dsp.tick(dt, cap.rate, got);
        l.active = true;
        *lock(&sh.levels) = l;

        // When following the default device, notice when the user switches it.
        if follow_default && last_default_check.elapsed() > Duration::from_secs(2) {
            last_default_check = Instant::now();
            if let Some(en) = en.as_ref() {
                if let Some(cur) = default_id(en) {
                    if Some(&cur) != cap.id.as_ref() {
                        return Exit::Reconfigure;
                    }
                }
            }
        }
    }
}

#[derive(Clone, Copy)]
enum SampleFmt {
    F32,
    I16,
    I32,
}

struct Capture {
    client: IAudioClient,
    capture: IAudioCaptureClient,
    id: Option<String>,
    rate: u32,
    channels: usize,
    fmt: SampleFmt,
    block: usize,
}

impl Capture {
    fn open(id: Option<&str>) -> Option<Capture> {
        unsafe {
            let en = enumerator()?;
            let dev = get_device(&en, id)?;
            let dev_id = device_id(&dev);
            let client: IAudioClient = dev.Activate(CLSCTX_ALL, None).ok()?;
            let pwfx = client.GetMixFormat().ok()?;
            if pwfx.is_null() {
                return None;
            }
            let wfx: WAVEFORMATEX = std::ptr::read_unaligned(pwfx);
            let tag = wfx.wFormatTag as u32;
            let bits = wfx.wBitsPerSample;
            let mut sub_is_float = tag == 3;
            let mut sub_is_pcm = tag == 1;
            if tag == 0xFFFE && wfx.cbSize >= 22 {
                // WAVEFORMATEXTENSIBLE: SubFormat GUID's Data1 sits at byte offset 24.
                let data1 = std::ptr::read_unaligned((pwfx as *const u8).add(24) as *const u32);
                sub_is_float = data1 == 3;
                sub_is_pcm = data1 == 1;
            }
            let fmt = match (sub_is_float, sub_is_pcm, bits) {
                (true, _, 32) => Some(SampleFmt::F32),
                (_, true, 16) => Some(SampleFmt::I16),
                (_, true, 32) => Some(SampleFmt::I32),
                _ => None,
            };
            let ok = fmt.is_some()
                && client
                    .Initialize(
                        AUDCLNT_SHAREMODE_SHARED,
                        AUDCLNT_STREAMFLAGS_LOOPBACK,
                        2_000_000, // 200 ms buffer, polled every 16 ms
                        0,
                        pwfx,
                        None,
                    )
                    .is_ok();
            CoTaskMemFree(Some(pwfx as *const _));
            if !ok {
                return None;
            }
            let capture: IAudioCaptureClient = client.GetService().ok()?;
            client.Start().ok()?;
            Some(Capture {
                client,
                capture,
                id: dev_id,
                rate: wfx.nSamplesPerSec.max(1),
                channels: wfx.nChannels.max(1) as usize,
                fmt: fmt?,
                block: wfx.nBlockAlign.max(1) as usize,
            })
        }
    }

    /// Read every pending packet into the DSP. Returns frames read.
    fn drain(&self, dsp: &mut Dsp) -> windows::core::Result<usize> {
        let mut total = 0usize;
        unsafe {
            loop {
                let n = self.capture.GetNextPacketSize()?;
                if n == 0 {
                    break;
                }
                let mut data: *mut u8 = std::ptr::null_mut();
                let mut frames = 0u32;
                let mut flags = 0u32;
                self.capture.GetBuffer(&mut data, &mut frames, &mut flags, None, None)?;
                let frames_us = frames as usize;
                if frames_us > 0 {
                    let silent = flags & (AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) != 0;
                    if silent || data.is_null() {
                        for _ in 0..frames_us {
                            dsp.push(0.0, 0.0);
                        }
                    } else {
                        let bytes = std::slice::from_raw_parts(data, frames_us * self.block);
                        self.feed(bytes, frames_us, dsp);
                    }
                }
                self.capture.ReleaseBuffer(frames)?;
                total += frames_us;
            }
        }
        Ok(total)
    }

    fn feed(&self, bytes: &[u8], frames: usize, dsp: &mut Dsp) {
        let ch = self.channels;
        let bps = match self.fmt {
            SampleFmt::F32 | SampleFmt::I32 => 4,
            SampleFmt::I16 => 2,
        };
        if self.block < ch.min(2) * bps {
            return;
        }
        let sample = |frame: usize, c: usize| -> f32 {
            let off = frame * self.block + c * bps;
            match self.fmt {
                SampleFmt::F32 => {
                    f32::from_le_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]])
                }
                SampleFmt::I32 => {
                    i32::from_le_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]])
                        as f32
                        / 2147483648.0
                }
                SampleFmt::I16 => {
                    i16::from_le_bytes([bytes[off], bytes[off + 1]]) as f32 / 32768.0
                }
            }
        };
        for f in 0..frames {
            let l = sample(f, 0);
            let r = if ch > 1 { sample(f, 1) } else { l };
            let l = if l.is_finite() { l } else { 0.0 };
            let r = if r.is_finite() { r } else { 0.0 };
            dsp.push(l, r);
        }
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        unsafe {
            let _ = self.client.Stop();
        }
    }
}

// ---------------------------------------------------------------------------
// DSP: levels + spectrum
// ---------------------------------------------------------------------------

const N: usize = 2048;
const LOG2N: u32 = 11;
const F_LO: f32 = 40.0;
const F_HI: f32 = 16000.0;
const ATTACK_S: f32 = 0.025;
const RELEASE_S: f32 = 0.30;

fn db01(lin: f32, floor_db: f32, top_db: f32) -> f32 {
    let db = 20.0 * lin.max(1e-9).log10();
    ((db - floor_db) / (top_db - floor_db)).clamp(0.0, 1.0)
}

fn smooth(cur: f32, target: f32, a_att: f32, a_rel: f32) -> f32 {
    let a = if target > cur { a_att } else { a_rel };
    let v = cur + (target - cur) * a;
    if v < 1e-4 {
        0.0
    } else {
        v
    }
}

struct Dsp {
    ring: Vec<f32>,
    wpos: usize,
    peak: [f32; 2],
    sumsq: f64,
    count: usize,
    window: Vec<f32>,
    window_sum: f32,
    bitrev: Vec<u32>,
    tw_re: Vec<f32>,
    tw_im: Vec<f32>,
    re: Vec<f32>,
    im: Vec<f32>,
    band_rate: u32,
    band_bins: [(usize, usize); BANDS],
    band_tilt: [f32; BANDS],
    out: Levels,
}

impl Dsp {
    fn new() -> Dsp {
        let window: Vec<f32> = (0..N)
            .map(|i| 0.5 - 0.5 * (2.0 * std::f32::consts::PI * i as f32 / (N as f32 - 1.0)).cos())
            .collect();
        let window_sum = window.iter().sum();
        let bitrev = (0..N as u32).map(|i| i.reverse_bits() >> (32 - LOG2N)).collect();
        let tw_re = (0..N / 2)
            .map(|k| (-2.0 * std::f64::consts::PI * k as f64 / N as f64).cos() as f32)
            .collect();
        let tw_im = (0..N / 2)
            .map(|k| (-2.0 * std::f64::consts::PI * k as f64 / N as f64).sin() as f32)
            .collect();
        // Gentle +3 dB/oct tilt so the display isn't dominated by bass.
        let total_oct = (F_HI / F_LO).log2();
        let mut band_tilt = [1.0f32; BANDS];
        for (k, t) in band_tilt.iter_mut().enumerate() {
            let octs = (k as f32 + 0.5) / BANDS as f32 * total_oct;
            *t = 10f32.powf(3.0 * octs / 20.0);
        }
        Dsp {
            ring: vec![0.0; N],
            wpos: 0,
            peak: [0.0; 2],
            sumsq: 0.0,
            count: 0,
            window,
            window_sum,
            bitrev,
            tw_re,
            tw_im,
            re: vec![0.0; N],
            im: vec![0.0; N],
            band_rate: 0,
            band_bins: [(0, 0); BANDS],
            band_tilt,
            out: Levels::default(),
        }
    }

    fn reset(&mut self) {
        self.ring.iter_mut().for_each(|x| *x = 0.0);
        self.peak = [0.0; 2];
        self.sumsq = 0.0;
        self.count = 0;
        self.out = Levels::default();
    }

    #[inline]
    fn push(&mut self, l: f32, r: f32) {
        self.peak[0] = self.peak[0].max(l.abs());
        self.peak[1] = self.peak[1].max(r.abs());
        self.sumsq += (l as f64 * l as f64 + r as f64 * r as f64) * 0.5;
        self.count += 1;
        self.ring[self.wpos] = (l + r) * 0.5;
        self.wpos = (self.wpos + 1) & (N - 1);
    }

    fn setup_bands(&mut self, rate: u32) {
        if self.band_rate == rate {
            return;
        }
        self.band_rate = rate;
        let binw = rate as f32 / N as f32;
        let ratio = F_HI / F_LO;
        let maxbin = N / 2 - 1;
        for k in 0..BANDS {
            let f0 = F_LO * ratio.powf(k as f32 / BANDS as f32);
            let f1 = F_LO * ratio.powf((k + 1) as f32 / BANDS as f32);
            let lo = (f0 / binw).ceil() as usize;
            let hi = (f1 / binw).floor() as usize;
            let (lo, hi) = if hi < lo {
                let c = ((f0 * f1).sqrt() / binw).round() as usize;
                (c, c)
            } else {
                (lo, hi)
            };
            self.band_bins[k] = (lo.clamp(1, maxbin), hi.clamp(1, maxbin));
        }
    }

    fn fft(&mut self) {
        let (re, im) = (&mut self.re, &mut self.im);
        for i in 0..N {
            let j = self.bitrev[i] as usize;
            if j > i {
                re.swap(i, j);
                im.swap(i, j);
            }
        }
        let mut size = 2;
        while size <= N {
            let half = size / 2;
            let step = N / size;
            let mut start = 0;
            while start < N {
                for k in 0..half {
                    let wr = self.tw_re[k * step];
                    let wi = self.tw_im[k * step];
                    let a = start + k;
                    let b = a + half;
                    let tr = re[b] * wr - im[b] * wi;
                    let ti = re[b] * wi + im[b] * wr;
                    re[b] = re[a] - tr;
                    im[b] = im[a] - ti;
                    re[a] += tr;
                    im[a] += ti;
                }
                start += size;
            }
            size <<= 1;
        }
    }

    /// Produce smoothed levels for the elapsed `dt`. `got` = new audio arrived.
    fn tick(&mut self, dt: f32, rate: u32, got: bool) -> Levels {
        let dt = dt.max(0.001);
        let a_att = 1.0 - (-dt / ATTACK_S).exp();
        let a_rel = 1.0 - (-dt / RELEASE_S).exp();

        let mut t_rms = 0.0;
        let mut t_peak = [0.0f32; 2];
        let mut t_bands = [0.0f32; BANDS];

        if got && self.count > 0 {
            let rms = (self.sumsq / self.count as f64).sqrt() as f32;
            t_rms = db01(rms, -60.0, 0.0);
            t_peak = [db01(self.peak[0], -60.0, 0.0), db01(self.peak[1], -60.0, 0.0)];

            if rms > 1e-6 {
                self.setup_bands(rate);
                for i in 0..N {
                    let s = self.ring[(self.wpos + i) & (N - 1)];
                    self.re[i] = s * self.window[i];
                    self.im[i] = 0.0;
                }
                self.fft();
                // Amplitude normalised so a full-scale sine reads ~0 dBFS.
                let norm = 2.0 / self.window_sum;
                for (k, &(lo, hi)) in self.band_bins.iter().enumerate() {
                    let mut m = 0.0f32;
                    for b in lo..=hi {
                        let p = self.re[b] * self.re[b] + self.im[b] * self.im[b];
                        m = m.max(p);
                    }
                    let amp = m.sqrt() * norm * self.band_tilt[k];
                    t_bands[k] = db01(amp, -66.0, -6.0);
                }
            }
        }
        self.peak = [0.0; 2];
        self.sumsq = 0.0;
        self.count = 0;

        let o = &mut self.out;
        o.rms = smooth(o.rms, t_rms, a_att, a_rel);
        o.peak[0] = smooth(o.peak[0], t_peak[0], a_att, a_rel);
        o.peak[1] = smooth(o.peak[1], t_peak[1], a_att, a_rel);
        for k in 0..BANDS {
            o.bands[k] = smooth(o.bands[k], t_bands[k], a_att, a_rel);
        }
        o.clone()
    }
}
