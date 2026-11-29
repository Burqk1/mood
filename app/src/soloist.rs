//! Spotify Soloist (official headless client) over its local WebSocket API.
//! Protocol: https://developer.spotify.com/documentation/soloist/reference/websocket-api
//! A background thread owns the socket: it starts soloist.exe when nothing is
//! listening, applies server events to `State`, and forwards commands.

use eframe::egui;
use serde_json::{json, Value};
use std::net::TcpStream;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tungstenite::stream::MaybeTlsStream;
use tungstenite::{Message, WebSocket};

pub const WS_ADDR: &str = "127.0.0.1:9090";
/// Name shown in Spotify Connect: %LOCALAPPDATA%\Muzik\device_name.txt,
/// otherwise "<Username> PC".
pub fn device_name() -> &'static str {
    static NAME: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    NAME.get_or_init(|| {
        if let Ok(s) = std::fs::read_to_string(data_dir().join("device_name.txt")) {
            let s = s.trim().to_string();
            if !s.is_empty() {
                return s;
            }
        }
        let user = std::env::var("USERNAME").unwrap_or_default();
        let mut c = user.chars();
        let cap: String = c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default();
        if cap.is_empty() { "Mood PC".into() } else { format!("{cap} PC") }
    })
}

/// %LOCALAPPDATA%\Muzik (Soloist install, device name)
pub fn data_dir() -> std::path::PathBuf {
    std::path::PathBuf::from(std::env::var("LOCALAPPDATA").unwrap_or_default()).join("Muzik")
}

#[derive(Clone, Default, PartialEq)]
pub struct Track {
    pub uri: String,
    pub name: String,
    pub artists: String,
    pub album: String,
    pub cover_small: String,
    pub cover_large: String,
    pub duration_ms: f64,
}

#[derive(Clone, Default)]
pub struct QueueItem {
    pub name: String,
    pub artists: String,
    pub source: String,
    pub row: Option<crate::webapi::TrackRow>,
    pub uri: String,
}

#[derive(Clone, Default)]
pub struct State {
    pub connected: bool,
    pub logged_in: bool,
    pub is_active: bool,
    pub status: String,
    pub track: Option<Track>,
    pub context: String,
    /// spotify:playlist:… etc. of what is playing
    pub context_uri: String,
    /// current track as a table row (for playlists the Web API hides)
    pub current_row: Option<crate::webapi::TrackRow>,
    pub pos_ms: f64,
    pub pos_ts: f64,
    pub speed: f64,
    pub volume: u8,
    pub shuffle: bool,
    pub repeat: String,
    pub upcoming: Vec<QueueItem>,
    pub error: String,
    pub note: String,
    /// "play" requested while another device was active: sent once the
    /// transfer to us has finished (otherwise the transferred paused state
    /// overrides it a few seconds later)
    pub pending_play: Option<f64>,
    /// bumped on every event that can change track, queue, context or options
    /// (the router re-syncs only then)
    pub rev: u64,
    /// Spotify does not offer repeat for the current playback (no
    /// `set_repeat` in `available_actions`): Mood repeats by itself then
    pub no_repeat: bool,
}

pub fn now_ms() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64() * 1000.0).unwrap_or(0.0)
}

impl State {
    pub fn playing(&self) -> bool {
        self.status == "playing"
    }
    /// position interpolated from the last anchor (same machine: no clock skew)
    pub fn position_ms(&self) -> f64 {
        let p = self.pos_ms + (now_ms() - self.pos_ts) * self.speed;
        let dur = self.track.as_ref().map_or(f64::MAX, |t| t.duration_ms);
        p.clamp(0.0, dur)
    }
}

#[derive(Clone)]
pub struct Engine {
    pub state: Arc<Mutex<State>>,
    tx: Sender<Value>,
    /// Mood repeats the current track itself (Spotify refused repeat): the
    /// DJ must not fade it out at its end
    pub mood_repeat_one: Arc<std::sync::atomic::AtomicBool>,
}

impl Engine {
    pub fn cmd(&self, command: &str) {
        let _ = self.tx.send(json!({"type": "command", "command": command}));
    }
    pub fn cmd_with(&self, command: &str, extra: Value) {
        let mut v = json!({"type": "command", "command": command});
        if let (Some(o), Some(e)) = (v.as_object_mut(), extra.as_object()) {
            for (k, x) in e {
                o.insert(k.clone(), x.clone());
            }
        }
        let _ = self.tx.send(v);
    }
    /// Play here: if Soloist is not the active device, take over first and
    /// resume when the transfer has landed.
    pub fn play_here(&self) {
        let active = self.state.lock().unwrap().is_active;
        if active {
            self.cmd("play");
        } else {
            self.state.lock().unwrap().pending_play = Some(now_ms());
            self.cmd("activate");
        }
    }

    pub fn set_repeat(&self, mode: &str) {
        // order matters (see the API reference)
        match mode {
            "track" => {
                self.cmd_with("set_repeat_context", json!({"enabled": false}));
                self.cmd_with("set_repeat_track", json!({"enabled": true}));
            }
            "context" => {
                self.cmd_with("set_repeat_track", json!({"enabled": false}));
                self.cmd_with("set_repeat_context", json!({"enabled": true}));
            }
            _ => {
                self.cmd_with("set_repeat_track", json!({"enabled": false}));
                self.cmd_with("set_repeat_context", json!({"enabled": false}));
            }
        }
    }
}

pub fn soloist_path() -> std::path::PathBuf {
    if let Some(p) = std::env::var_os("MUZIK_SOLOIST") {
        return p.into();
    }
    let local = data_dir().join("soloist");
    let exe_dir = std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.to_path_buf())).unwrap_or_default();
    let cands = [
        local.join("bin").join("soloist.exe"),
        local.join("soloist.exe"),
        exe_dir.join("soloist").join("bin").join("soloist.exe"),
        exe_dir.join("soloist").join("soloist.exe"),
        std::path::PathBuf::from(r"C:\proje_buyuk\muzik\soloist\bin\soloist.exe"),
    ];
    cands.iter().find(|p| p.exists()).cloned().unwrap_or_else(|| cands[0].clone())
}

pub fn installed() -> bool {
    soloist_path().exists()
}

/// Newest Soloist Windows zip in the Downloads folder.
pub fn find_zip() -> Option<std::path::PathBuf> {
    let dl = std::path::PathBuf::from(std::env::var("USERPROFILE").ok()?).join("Downloads");
    std::fs::read_dir(dl)
        .ok()?
        .filter_map(|e| e.ok())
        .filter(|e| {
            let n = e.file_name().to_string_lossy().to_lowercase();
            n.starts_with("soloist") && n.contains("windows") && n.ends_with(".zip")
        })
        .max_by_key(|e| e.metadata().and_then(|m| m.modified()).ok())
        .map(|e| e.path())
}

/// Extract the official Soloist zip into %LOCALAPPDATA%\Muzik\soloist (tar.exe ships with Windows).
pub fn install_zip(zip: &std::path::Path) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    let dir = data_dir().join("soloist");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let out = std::process::Command::new("tar")
        .arg("-xf")
        .arg(zip)
        .arg("-C")
        .arg(&dir)
        .creation_flags(0x0800_0000)
        .output()
        .map_err(|e| format!("tar çalıştırılamadı: {e}"))?;
    if !out.status.success() {
        return Err(format!("Zip açılamadı: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    if installed() { Ok(()) } else { Err("Zip içinde soloist.exe bulunamadı".into()) }
}

/// `soloist setup-api-key` reads the key from stdin.
pub fn set_api_key(key: &str) -> Result<(), String> {
    use std::io::Write;
    use std::os::windows::process::CommandExt;
    let mut child = std::process::Command::new(soloist_path())
        .arg("setup-api-key")
        .creation_flags(0x0800_0000)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| format!("Soloist başlatılamadı: {e}"))?;
    if let Some(mut i) = child.stdin.take() {
        let _ = writeln!(i, "{}", key.trim());
    }
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(())
    } else {
        let msg = String::from_utf8_lossy(&out.stderr).to_string() + &String::from_utf8_lossy(&out.stdout);
        Err(format!("Anahtar kaydedilemedi: {}", msg.trim()))
    }
}

/// Stop the running Soloist so the engine starts it again (picks up a new key).
pub fn restart() {
    use std::os::windows::process::CommandExt;
    let _ = std::process::Command::new("taskkill").args(["/IM", "soloist.exe", "/F"]).creation_flags(0x0800_0000).output();
}

fn spawn_soloist() -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    let exe = soloist_path();
    if !exe.exists() {
        return Err(format!("soloist.exe bulunamadı: {}", exe.display()));
    }
    let mut args: Vec<String> = ["-n", device_name(), "--ws", WS_ADDR, "--cache-size", "500"].iter().map(|s| s.to_string()).collect();
    if let Some(d) = crate::settings::Settings::load().audio_device {
        args.push("--audio-device".into());
        args.push(d);
    }
    std::process::Command::new(&exe)
        .args(&args)
        .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("Soloist başlatılamadı: {e}"))
}

pub fn start(ctx: egui::Context) -> Engine {
    let state = Arc::new(Mutex::new(State { volume: 40, repeat: "off".into(), ..Default::default() }));
    let (tx, rx) = channel::<Value>();
    let st = state.clone();
    std::thread::spawn(move || run(st, rx, ctx));
    Engine { state, tx, mood_repeat_one: Arc::default() }
}

fn run(state: Arc<Mutex<State>>, rx: Receiver<Value>, ctx: egui::Context) {
    let mut spawned = false;
    loop {
        match tungstenite::connect(format!("ws://{WS_ADDR}")) {
            Ok((mut ws, _)) => {
                if let MaybeTlsStream::Plain(s) = ws.get_mut() {
                    let _ = s.set_read_timeout(Some(Duration::from_millis(40)));
                    let _ = s.set_nodelay(true);
                }
                {
                    let mut s = state.lock().unwrap();
                    s.connected = true;
                    s.note.clear();
                }
                let _ = ws.send(Message::Text(json!({"type":"command","command":"get_queue","limit":100}).to_string().into()));
                ctx.request_repaint();
                session(&mut ws, &state, &rx, &ctx);
                state.lock().unwrap().connected = false;
                ctx.request_repaint();
            }
            Err(_) => {
                if !spawned {
                    spawned = true;
                    let r = spawn_soloist();
                    let mut s = state.lock().unwrap();
                    s.note = match r {
                        Ok(()) => "Soloist başlatılıyor…".into(),
                        Err(e) => e,
                    };
                    ctx.request_repaint();
                }
                // drop commands sent while offline
                while rx.try_recv().is_ok() {}
                std::thread::sleep(Duration::from_millis(700));
            }
        }
    }
}

fn session(ws: &mut WebSocket<MaybeTlsStream<TcpStream>>, state: &Arc<Mutex<State>>, rx: &Receiver<Value>, ctx: &egui::Context) {
    loop {
        while let Ok(v) = rx.try_recv() {
            if ws.send(Message::Text(v.to_string().into())).is_err() {
                return;
            }
        }
        match ws.read() {
            Ok(Message::Text(t)) => {
                if let Ok(v) = serde_json::from_str::<Value>(&t) {
                    let send_play = {
                        let mut s = state.lock().unwrap();
                        apply(&mut s, &v);
                        let kind = v["type"].as_str().unwrap_or("");
                        match s.pending_play {
                            Some(t0) if now_ms() - t0 > 8000.0 => {
                                s.pending_play = None;
                                false
                            }
                            // transfer landed: we are active and the state snapshot arrived
                            Some(_) if s.is_active && matches!(kind, "device_changed" | "auth_state" | "playback_state" | "playback_changed") => {
                                s.pending_play = None;
                                s.status != "playing"
                            }
                            _ => false,
                        }
                    };
                    if matches!(v["type"].as_str(), Some("track_changed" | "context_changed")) {
                        let _ = ws.send(Message::Text(json!({"type":"command","command":"get_queue","limit":100}).to_string().into()));
                    }
                    if send_play {
                        let _ = ws.send(Message::Text(json!({"type":"command","command":"play"}).to_string().into()));
                    }
                    ctx.request_repaint();
                }
            }
            Ok(Message::Close(_)) => return,
            Ok(_) => {}
            Err(tungstenite::Error::Io(e)) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {}
            Err(_) => return,
        }
    }
}

fn name_of(e: &Value) -> String {
    e["decorations"]["identity"]["name"].as_str().unwrap_or("").to_string()
}

fn artists_of(e: &Value) -> String {
    e["decorations"]["creators"]
        .as_array()
        .map(|a| a.iter().map(|c| name_of(&c["entity"])).filter(|s| !s.is_empty()).collect::<Vec<_>>().join(", "))
        .unwrap_or_default()
}

fn cover_of(e: &Value, sizes: &[&str]) -> String {
    let covers = e["decorations"]["visual_identity"]["cover"].as_array();
    for want in sizes {
        if let Some(c) = covers.and_then(|a| a.iter().find(|c| c["size"].as_str() == Some(want))) {
            if let Some(u) = c["url"].as_str() {
                return u.to_string();
            }
        }
    }
    String::new()
}

fn id_of(uri: &str) -> String {
    uri.rsplit(':').next().unwrap_or("").to_string()
}

/// Soloist entity -> the same row type the Web API pages use.
pub fn row_of(e: &Value) -> Option<crate::webapi::TrackRow> {
    let uri = e["uri"].as_str()?;
    if !uri.starts_with("spotify:track:") && !uri.starts_with("spotify:episode:") {
        return None;
    }
    let parent = &e["decorations"]["parent"]["entity"];
    Some(crate::webapi::TrackRow {
        uri: uri.to_string(),
        name: name_of(e),
        artists: e["decorations"]["creators"]
            .as_array()
            .map(|a| a.iter().map(|c| (name_of(&c["entity"]), id_of(c["entity"]["uri"].as_str().unwrap_or("")))).collect())
            .unwrap_or_default(),
        album: name_of(parent),
        album_id: id_of(parent["uri"].as_str().unwrap_or("")),
        image: cover_of(e, &["small", "default"]),
        image_large: cover_of(e, &["default", "large", "xlarge"]),
        duration_ms: e["decorations"]["playback"]["duration_ms"].as_f64().unwrap_or(0.0) as u64,
    })
}

fn track_of(e: &Value) -> Option<Track> {
    let uri = e["uri"].as_str().unwrap_or("");
    if uri.is_empty() {
        return None;
    }
    Some(Track {
        uri: uri.to_string(),
        name: name_of(e),
        artists: artists_of(e),
        album: name_of(&e["decorations"]["parent"]["entity"]),
        cover_small: cover_of(e, &["small", "default"]),
        cover_large: cover_of(e, &["xlarge", "large", "default"]),
        duration_ms: e["decorations"]["playback"]["duration_ms"].as_f64().unwrap_or(0.0),
    })
}

fn apply_position(s: &mut State, p: &Value) {
    if let Some(ms) = p["position_ms"].as_f64() {
        s.pos_ms = ms;
        s.pos_ts = p["timestamp_ms"].as_f64().unwrap_or_else(now_ms);
        s.speed = p["speed"].as_f64().unwrap_or(0.0);
    }
}

fn apply_options(s: &mut State, o: &Value) {
    if let Some(b) = o["shuffle"].as_bool() {
        s.shuffle = b;
    }
    if let Some(r) = o["repeat"].as_str() {
        s.repeat = r.to_string();
    }
}

fn apply(s: &mut State, v: &Value) {
    let kind = v["type"].as_str().unwrap_or("");
    if matches!(kind, "auth_state" | "playback_state" | "track_changed" | "playback_changed" | "context_changed" | "options_changed" | "queue_changed") {
        s.rev = s.rev.wrapping_add(1);
    }
    match kind {
        "auth_state" => {
            s.logged_in = v["logged_in"].as_bool().unwrap_or(false);
            s.is_active = v["is_active"].as_bool().unwrap_or(false);
        }
        "playback_state" => {
            s.status = v["status"].as_str().unwrap_or("idle").to_string();
            s.track = track_of(&v["item"]);
            s.current_row = row_of(&v["item"]);
            s.context = name_of(&v["context"]);
            s.context_uri = v["context"]["uri"].as_str().unwrap_or("").to_string();
            apply_position(s, &v["position"]);
            if let Some(vol) = v["volume"].as_u64() {
                s.volume = vol.min(100) as u8;
            }
            s.is_active = v["is_active"].as_bool().unwrap_or(s.is_active);
            apply_options(s, &v["options"]);
            if let Some(a) = v["available_actions"].as_object() {
                s.no_repeat = !a.contains_key("set_repeat");
            }
        }
        "track_changed" => {
            s.track = track_of(&v["item"]);
            s.current_row = row_of(&v["item"]);
        }
        "playback_changed" => {
            if let Some(st) = v["status"].as_str() {
                s.status = st.to_string();
            }
        }
        "volume_changed" => {
            if let Some(vol) = v["volume"].as_u64() {
                s.volume = vol.min(100) as u8;
            }
        }
        "device_changed" => s.is_active = v["is_active"].as_bool().unwrap_or(s.is_active),
        "context_changed" => {
            s.context = name_of(&v["context"]);
            s.context_uri = v["context"]["uri"].as_str().unwrap_or("").to_string();
        }
        "options_changed" => apply_options(s, &v["options"]),
        "position_sync" => apply_position(s, &v["position"]),
        "queue_changed" => {
            s.upcoming = v["upcoming"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .map(|q| QueueItem {
                            name: name_of(&q["item"]),
                            artists: artists_of(&q["item"]),
                            source: q["source"].as_str().unwrap_or("").to_string(),
                            uri: q["item"]["uri"].as_str().unwrap_or("").to_string(),
                            row: row_of(&q["item"]),
                        })
                        .collect()
                })
                .unwrap_or_default();
        }
        "error" => s.error = v["message"].as_str().unwrap_or("hata").to_string(),
        "command_result" => s.error.clear(),
        _ => {}
    }
}
