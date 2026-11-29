//! Discord Rich Presence ("Listening to …") over Discord's local IPC named pipe.
//!
//! - Client id is read from `%APPDATA%\muzik\discord_client_id.txt`; without it the
//!   module is disabled and never touches the pipe.
//! - All pipe I/O happens on a background worker thread. The UI thread only
//!   compares a few values and occasionally builds a small JSON value.
//! - Reads are non-blocking (PeekNamedPipe), so the worker can always write new
//!   activity and detect a closed pipe.

use serde_json::{json, Value};
use std::fs::File;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const OP_HANDSHAKE: u32 = 0;
const OP_FRAME: u32 = 1;
const OP_CLOSE: u32 = 2;
const OP_PING: u32 = 3;
const OP_PONG: u32 = 4;

const RECONNECT_EVERY: Duration = Duration::from_secs(15);
const RATE_LIMIT: Duration = Duration::from_secs(15);
const URGENT_MIN_GAP: Duration = Duration::from_millis(1500);
const POLL: Duration = Duration::from_millis(200);
const SEEK_JUMP_MS: f64 = 3000.0;

/// Pending activity the worker should push to Discord.
struct Desired {
    seq: u64,
    activity: Value, // Value::Null clears
    urgent: bool,
}

/// What `update()` last reported (UI-thread side change detection).
struct Last {
    valid: bool,
    uri: String,
    title: String,
    playing: bool,
    anchor_pos: f64,
    anchor_t: Instant,
    dur_ms: f64,
}

struct Inner {
    generation: AtomicU64,
    enabled: AtomicBool,
    connected: AtomicBool,
    client_id: Mutex<Option<String>>,
    desired: Mutex<Desired>,
    last: Mutex<Last>,
}

pub struct Discord {
    inner: Arc<Inner>,
}

impl Discord {
    pub fn start() -> Discord {
        let id = read_client_id();
        let inner = Arc::new(Inner {
            generation: AtomicU64::new(0),
            enabled: AtomicBool::new(id.is_some()),
            connected: AtomicBool::new(false),
            client_id: Mutex::new(id.clone()),
            desired: Mutex::new(Desired { seq: 0, activity: Value::Null, urgent: false }),
            last: Mutex::new(Last {
                valid: false,
                uri: String::new(),
                title: String::new(),
                playing: false,
                anchor_pos: 0.0,
                anchor_t: Instant::now(),
                dur_ms: 0.0,
            }),
        });
        let d = Discord { inner };
        if let Some(id) = id {
            d.spawn_worker(id);
        }
        d
    }

    /// True when a client id is configured.
    pub fn enabled(&self) -> bool {
        self.inner.enabled.load(Ordering::Relaxed)
    }

    /// True while the IPC handshake with a running Discord client succeeded.
    pub fn connected(&self) -> bool {
        self.inner.connected.load(Ordering::Relaxed)
    }

    /// Validates (digits only), saves to `%APPDATA%\muzik\discord_client_id.txt`
    /// and (re)starts the worker. Returns false if the id is invalid or can't be saved.
    pub fn set_client_id(&self, id: &str) -> bool {
        let id = id.trim();
        if !valid_id(id) {
            return false;
        }
        if write_client_id(id).is_err() {
            return false;
        }
        if let Ok(mut g) = self.inner.client_id.lock() {
            *g = Some(id.to_string());
        }
        self.inner.enabled.store(true, Ordering::Relaxed);
        // Force the current track to be re-sent to the new application.
        if let Ok(mut d) = self.inner.desired.lock() {
            d.urgent = true;
        }
        self.spawn_worker(id.to_string());
        true
    }

    /// Called every frame; cheap. Only queues a new activity when the track or
    /// play state changed or the position jumped > 3 s (seek). The worker applies
    /// a 15 s rate limit except for track changes.
    #[allow(clippy::too_many_arguments)]
    pub fn update(
        &self,
        uri: &str,
        title: &str,
        artists: &str,
        album: &str,
        cover_url: &str,
        playing: bool,
        pos_ms: f64,
        dur_ms: f64,
    ) {
        if !self.enabled() {
            return;
        }
        let Ok(mut last) = self.inner.last.lock() else { return };
        let now = Instant::now();
        let nothing = uri.is_empty() || title.trim().is_empty();
        let pos_ms = if pos_ms.is_finite() { pos_ms.max(0.0) } else { 0.0 };
        let dur_ms = if dur_ms.is_finite() { dur_ms.max(0.0) } else { 0.0 };

        let track_changed = !last.valid || last.uri != uri || last.title != title;
        let mut changed = track_changed || last.playing != playing;
        if !changed && !nothing && playing {
            let expected = last.anchor_pos + now.duration_since(last.anchor_t).as_secs_f64() * 1000.0;
            if (pos_ms - expected).abs() > SEEK_JUMP_MS || (dur_ms - last.dur_ms).abs() > SEEK_JUMP_MS {
                changed = true;
            }
        } else if !changed && !nothing && !playing && (pos_ms - last.anchor_pos).abs() > SEEK_JUMP_MS {
            // Paused seek doesn't change what's displayed; just re-anchor.
            last.anchor_pos = pos_ms;
            last.anchor_t = now;
        }
        if !changed {
            return;
        }

        last.valid = true;
        if last.uri != uri {
            last.uri.clear();
            last.uri.push_str(uri);
        }
        if last.title != title {
            last.title.clear();
            last.title.push_str(title);
        }
        last.playing = playing;
        last.anchor_pos = pos_ms;
        last.anchor_t = now;
        last.dur_ms = dur_ms;
        drop(last);

        let activity = if nothing {
            Value::Null
        } else {
            build_activity(title, artists, album, cover_url, playing, pos_ms, dur_ms)
        };
        if let Ok(mut d) = self.inner.desired.lock() {
            d.seq = d.seq.wrapping_add(1);
            d.activity = activity;
            d.urgent |= track_changed;
        }
    }

    fn spawn_worker(&self, id: String) {
        let gen = self.inner.generation.fetch_add(1, Ordering::SeqCst) + 1;
        self.inner.connected.store(false, Ordering::Relaxed);
        let inner = self.inner.clone();
        let _ = thread::Builder::new()
            .name("discord-ipc".into())
            .spawn(move || worker(inner, gen, id));
    }
}

// ---------------------------------------------------------------- activity

fn build_activity(
    title: &str,
    artists: &str,
    album: &str,
    cover_url: &str,
    playing: bool,
    pos_ms: f64,
    dur_ms: f64,
) -> Value {
    let mut act = serde_json::Map::new();
    act.insert("type".into(), json!(2));
    act.insert("details".into(), json!(clamp_text(title)));

    let artists = artists.trim();
    let state = match (artists.is_empty(), playing) {
        (false, true) => Some(artists.to_string()),
        (false, false) => Some(format!("{artists} · Duraklatıldı")),
        (true, true) => None,
        (true, false) => Some("Duraklatıldı".to_string()),
    };
    if let Some(s) = state {
        act.insert("state".into(), json!(clamp_text(&s)));
    }

    if playing {
        let now = now_ms();
        let start = now - pos_ms as i64;
        let mut ts = serde_json::Map::new();
        ts.insert("start".into(), json!(start));
        if dur_ms > 0.0 {
            ts.insert("end".into(), json!(start + dur_ms as i64));
        }
        act.insert("timestamps".into(), Value::Object(ts));
    }

    let mut assets = serde_json::Map::new();
    let cover = cover_url.trim();
    if cover.starts_with("https://") && cover.len() <= 300 {
        assets.insert("large_image".into(), json!(cover));
    }
    let album = album.trim();
    if !album.is_empty() {
        assets.insert("large_text".into(), json!(clamp_text(album)));
    }
    if !assets.is_empty() {
        act.insert("assets".into(), Value::Object(assets));
    }
    Value::Object(act)
}

/// Discord requires 2..=128 characters for text fields.
fn clamp_text(s: &str) -> String {
    let s = s.trim();
    let n = s.chars().count();
    if n > 128 {
        let mut out: String = s.chars().take(127).collect();
        out.push('…');
        out
    } else if n < 2 {
        format!("{s}\u{2800}\u{2800}")
    } else {
        s.to_string()
    }
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

// ---------------------------------------------------------------- config file

fn config_path() -> Option<PathBuf> {
    let appdata = std::env::var_os("APPDATA")?;
    Some(PathBuf::from(appdata).join("muzik").join("discord_client_id.txt"))
}

fn valid_id(id: &str) -> bool {
    (15..=25).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_digit())
}

fn read_client_id() -> Option<String> {
    let text = std::fs::read_to_string(config_path()?).ok()?;
    let id = text.trim().trim_start_matches('\u{feff}').trim();
    valid_id(id).then(|| id.to_string())
}

/// Saves the client id to `%APPDATA%\muzik\discord_client_id.txt`.
pub fn write_client_id(id: &str) -> std::io::Result<()> {
    let path = config_path()
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "APPDATA not set"))?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(path, id.trim())
}

// ---------------------------------------------------------------- worker

fn worker(inner: Arc<Inner>, gen: u64, client_id: String) {
    let alive = |inner: &Inner| inner.generation.load(Ordering::SeqCst) == gen;
    while alive(&inner) {
        if let Some(pipe) = open_pipe() {
            let _ = run_connection(&inner, gen, &client_id, pipe);
            if alive(&inner) {
                inner.connected.store(false, Ordering::Relaxed);
            }
        }
        // Wait before reconnecting, but notice a generation change quickly.
        let t = Instant::now();
        while t.elapsed() < RECONNECT_EVERY {
            if !alive(&inner) {
                return;
            }
            thread::sleep(Duration::from_millis(250));
        }
    }
}

fn open_pipe() -> Option<File> {
    (0..10).find_map(|i| {
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(format!(r"\\.\pipe\discord-ipc-{i}"))
            .ok()
    })
}

fn run_connection(inner: &Inner, gen: u64, client_id: &str, mut pipe: File) -> std::io::Result<()> {
    let alive = || inner.generation.load(Ordering::SeqCst) == gen;

    write_frame(&mut pipe, OP_HANDSHAKE, &json!({ "v": 1, "client_id": client_id }))?;

    // Wait for READY (DISPATCH) up to 10 s.
    let t = Instant::now();
    loop {
        if !alive() || t.elapsed() > Duration::from_secs(10) {
            return Ok(());
        }
        if bytes_available(&pipe)? >= 8 {
            let (op, body) = read_frame(&mut pipe)?;
            match op {
                OP_FRAME if body.get("evt").and_then(Value::as_str) == Some("READY") => break,
                OP_FRAME if body.get("evt").and_then(Value::as_str) == Some("ERROR") => {
                    return Err(err("handshake error"))
                }
                OP_CLOSE => return Err(err("closed during handshake")),
                OP_PING => write_frame(&mut pipe, OP_PONG, &body)?,
                _ => {}
            }
        } else {
            thread::sleep(Duration::from_millis(50));
        }
    }
    inner.connected.store(true, Ordering::Relaxed);

    let mut sent_seq: Option<u64> = None;
    let mut last_send: Option<Instant> = None;
    let mut nonce: u64 = 0;

    while alive() {
        // Drain incoming frames.
        while bytes_available(&pipe)? >= 8 {
            let (op, body) = read_frame(&mut pipe)?;
            match op {
                OP_PING => write_frame(&mut pipe, OP_PONG, &body)?,
                OP_CLOSE => return Ok(()),
                _ => {}
            }
        }

        // Decide whether to push the desired activity.
        let to_send = {
            let Ok(mut d) = inner.desired.lock() else { return Ok(()) };
            // A fresh connection has sent_seq == None, so the current state is
            // always pushed right after (re)connecting.
            let pending = sent_seq != Some(d.seq);
            let ok_time = match last_send.map(|t| t.elapsed()) {
                None => true,
                Some(e) if d.urgent => e >= URGENT_MIN_GAP,
                Some(e) => e >= RATE_LIMIT,
            };
            if pending && ok_time {
                d.urgent = false;
                Some((d.seq, d.activity.clone()))
            } else {
                None
            }
        };

        if let Some((seq, activity)) = to_send {
            nonce = nonce.wrapping_add(1);
            let frame = json!({
                "cmd": "SET_ACTIVITY",
                "args": { "pid": std::process::id(), "activity": activity },
                "nonce": format!("muzik-{}-{}", now_ms(), nonce),
            });
            write_frame(&mut pipe, OP_FRAME, &frame)?;
            sent_seq = Some(seq);
            last_send = Some(Instant::now());
        }

        thread::sleep(POLL);
    }

    // Generation changed (new client id): close politely.
    let _ = write_frame(&mut pipe, OP_CLOSE, &json!({}));
    Ok(())
}

fn err(msg: &str) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::Other, msg.to_string())
}

fn write_frame(pipe: &mut File, op: u32, body: &Value) -> std::io::Result<()> {
    let data = serde_json::to_vec(body).map_err(|e| err(&e.to_string()))?;
    let mut buf = Vec::with_capacity(8 + data.len());
    buf.extend_from_slice(&op.to_le_bytes());
    buf.extend_from_slice(&(data.len() as u32).to_le_bytes());
    buf.extend_from_slice(&data);
    pipe.write_all(&buf)?;
    pipe.flush()
}

fn read_frame(pipe: &mut File) -> std::io::Result<(u32, Value)> {
    let mut hdr = [0u8; 8];
    pipe.read_exact(&mut hdr)?;
    let op = u32::from_le_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]);
    let len = u32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]) as usize;
    if len > 1 << 20 {
        return Err(err("frame too large"));
    }
    let mut data = vec![0u8; len];
    pipe.read_exact(&mut data)?;
    let body = serde_json::from_slice(&data).unwrap_or(Value::Null);
    Ok((op, body))
}

#[cfg(windows)]
fn bytes_available(pipe: &File) -> std::io::Result<u32> {
    use std::os::windows::io::AsRawHandle;
    #[link(name = "kernel32")]
    extern "system" {
        fn PeekNamedPipe(
            h: *mut std::ffi::c_void,
            buf: *mut std::ffi::c_void,
            buf_size: u32,
            read: *mut u32,
            avail: *mut u32,
            left: *mut u32,
        ) -> i32;
    }
    let mut avail: u32 = 0;
    // SAFETY: valid pipe handle owned by `pipe`; null buffer with size 0 is allowed.
    let ok = unsafe {
        PeekNamedPipe(
            pipe.as_raw_handle() as *mut std::ffi::c_void,
            std::ptr::null_mut(),
            0,
            std::ptr::null_mut(),
            &mut avail,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(avail)
    }
}

#[cfg(not(windows))]
fn bytes_available(_pipe: &File) -> std::io::Result<u32> {
    Err(err("unsupported platform"))
}
