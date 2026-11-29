//! Last.fm: the user's own API key (enough for genre / similar-song mixes,
//! set in Settings → Kaynaklar) and, optionally, scrobbling on top of it
//! (desktop auth flow, needs the shared secret too; Kurulum page).
//!
//! - Credentials/session: `%APPDATA%\muzik\lastfm.json` {key, secret, session, username, enabled}
//! - Failed scrobbles:    `%APPDATA%\muzik\lastfm_queue.json` (flushed in batches of 50)
//! - All network on background threads; `update()` is O(1) (a lock + maybe a channel send).
//! - MD5 for API signatures is implemented here (RFC 1321); sha2 has no md5.

use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const API_URL: &str = "https://ws.audioscrobbler.com/2.0/";
const AUTH_URL: &str = "https://www.last.fm/api/auth/";
const USER_AGENT: &str = "Mood/0.7";
const BATCH: usize = 50;
const QUEUE_CAP: usize = 3000;

#[derive(Clone, Debug, PartialEq)]
pub enum LfmStatus {
    Off,
    NeedsKey,
    Authorizing,
    Connected(String),
    Error(String),
}

#[derive(Clone, Default)]
struct Creds {
    key: String,
    secret: String,
    session: String,
    username: String,
}

struct Shared {
    status: LfmStatus, // status when enabled
    creds: Creds,
}

#[derive(Clone)]
struct Track {
    artist: String,
    track: String,
    album: String,
    dur_s: u64,
}

enum Ev {
    NowPlaying(Track),
    Scrobble(Track, u64),
    Wake,
}

/// Per-play tracking, touched only by `update()`.
#[derive(Default)]
struct Play {
    uri: String,
    start_unix: u64,
    played_ms: f64,
    last_tick: Option<Instant>,
    last_pos: f64,
    np_sent: bool,
    scrobbled: bool,
    was_playing: bool,
}

pub struct LastFm {
    shared: Arc<Mutex<Shared>>,
    enabled: Arc<AtomicBool>,
    auth_gen: Arc<AtomicU64>,
    tx: Sender<Ev>,
    play: Mutex<Play>,
}

impl LastFm {
    pub fn start() -> LastFm {
        let (creds, enabled) = load_config();
        let status = if creds.session.is_empty() { LfmStatus::NeedsKey } else { LfmStatus::Connected(creds.username.clone()) };
        let shared = Arc::new(Mutex::new(Shared { status, creds }));
        let enabled = Arc::new(AtomicBool::new(enabled));
        let (tx, rx) = channel::<Ev>();
        {
            let shared = shared.clone();
            let enabled = enabled.clone();
            std::thread::Builder::new()
                .name("lastfm".into())
                .spawn(move || worker(rx, shared, enabled))
                .ok();
        }
        LastFm { shared, enabled, auth_gen: Arc::new(AtomicU64::new(0)), tx, play: Mutex::new(Play::default()) }
    }

    pub fn status(&self) -> LfmStatus {
        if !self.enabled() {
            return LfmStatus::Off;
        }
        self.shared.lock().map(|s| s.status.clone()).unwrap_or(LfmStatus::Off)
    }

    /// Starts the browser auth flow (auth.getToken → browser → poll auth.getSession).
    pub fn connect(&self, api_key: &str, secret: &str) {
        let key = api_key.trim().to_string();
        let secret = secret.trim().to_string();
        if key.is_empty() || secret.is_empty() {
            set_status(&self.shared, LfmStatus::Error("API anahtarı ve gizli anahtar gerekli".into()));
            return;
        }
        self.enabled.store(true, Ordering::Relaxed);
        set_status(&self.shared, LfmStatus::Authorizing);
        let gen = self.auth_gen.fetch_add(1, Ordering::SeqCst) + 1;
        let auth_gen = self.auth_gen.clone();
        let shared = self.shared.clone();
        let enabled = self.enabled.clone();
        let tx = self.tx.clone();
        std::thread::Builder::new()
            .name("lastfm-auth".into())
            .spawn(move || {
                let res = auth_flow(&key, &secret, || auth_gen.load(Ordering::SeqCst) != gen);
                if auth_gen.load(Ordering::SeqCst) != gen {
                    return; // cancelled / superseded
                }
                match res {
                    Ok((session, username)) => {
                        let creds = Creds { key, secret, session, username: username.clone() };
                        if let Ok(mut s) = shared.lock() {
                            s.creds = creds.clone();
                            s.status = LfmStatus::Connected(username);
                        }
                        save_config(&creds, enabled.load(Ordering::Relaxed));
                        let _ = tx.send(Ev::Wake); // flush any queued scrobbles
                    }
                    Err(e) => set_status(&shared, LfmStatus::Error(e)),
                }
            })
            .ok();
    }

    pub fn disconnect(&self) {
        self.auth_gen.fetch_add(1, Ordering::SeqCst);
        let creds = if let Ok(mut s) = self.shared.lock() {
            s.creds.session.clear();
            s.creds.username.clear();
            s.status = LfmStatus::NeedsKey;
            s.creds.clone()
        } else {
            return;
        };
        save_config(&creds, self.enabled());
    }

    pub fn set_enabled(&self, on: bool) {
        self.enabled.store(on, Ordering::Relaxed);
        let creds = self.shared.lock().map(|s| s.creds.clone()).unwrap_or_default();
        save_config(&creds, on);
        if on {
            let _ = self.tx.send(Ev::Wake);
        }
    }

    pub fn enabled(&self) -> bool {
        self.enabled.load(Ordering::Relaxed)
    }

    /// The user's own API key (read-only endpoints need nothing else), from
    /// either path: saved on its own (Kaynaklar) or with a scrobbling login.
    pub fn api_key(&self) -> Option<String> {
        self.shared.lock().ok().map(|s| s.creds.key.clone()).filter(|k| !k.trim().is_empty())
    }

    /// True when scrobbling is logged in (has a session).
    pub fn has_session(&self) -> bool {
        self.shared.lock().map(|s| !s.creds.session.is_empty()).unwrap_or(false)
    }

    /// Saves just the API key (no secret, no browser step). A different key
    /// ends a scrobbling login made with the old one; an empty one removes it.
    pub fn set_api_key(&self, key: &str) {
        let key = key.trim().to_string();
        let creds = if let Ok(mut s) = self.shared.lock() {
            if s.creds.key != key {
                self.auth_gen.fetch_add(1, Ordering::SeqCst); // cancel a pending login
                s.creds = Creds { key, ..Creds::default() };
                s.status = LfmStatus::NeedsKey;
            }
            s.creds.clone()
        } else {
            return;
        };
        save_config(&creds, self.enabled());
    }

    /// Call every frame / player tick. O(1).
    pub fn update(&self, uri: &str, title: &str, artists: &str, album: &str, dur_ms: f64, playing: bool, pos_ms: f64) {
        let Ok(mut p) = self.play.lock() else { return };
        let now = Instant::now();
        if uri.is_empty() {
            p.last_tick = None;
            p.was_playing = false;
            return;
        }
        // New play: different track, or same track restarted (repeat / seek to start).
        let restarted = p.uri == uri && pos_ms < 3000.0 && p.last_pos > pos_ms + 10_000.0;
        if p.uri != uri || restarted {
            *p = Play { uri: uri.to_string(), start_unix: unix_now().saturating_sub((pos_ms.max(0.0) / 1000.0) as u64), ..Play::default() };
        }
        // Accumulate actually-played wall time (capped per tick so sleeps/stalls don't count).
        if playing && p.was_playing {
            if let Some(t) = p.last_tick {
                let wall = now.duration_since(t).as_secs_f64() * 1000.0;
                p.played_ms += wall.min(5000.0);
            }
        }
        p.last_tick = Some(now);
        p.last_pos = pos_ms;
        p.was_playing = playing;

        if !self.enabled.load(Ordering::Relaxed) || title.is_empty() {
            return;
        }
        let make = || Track {
            artist: first_artist(artists),
            track: title.to_string(),
            album: album.to_string(),
            dur_s: (dur_ms.max(0.0) / 1000.0) as u64,
        };
        if playing && !p.np_sent {
            p.np_sent = true;
            let _ = self.tx.send(Ev::NowPlaying(make()));
        }
        if !p.scrobbled && dur_ms > 30_000.0 && p.played_ms >= (dur_ms / 2.0).min(240_000.0) {
            p.scrobbled = true;
            let _ = self.tx.send(Ev::Scrobble(make(), p.start_unix));
        }
    }
}

fn set_status(shared: &Arc<Mutex<Shared>>, st: LfmStatus) {
    if let Ok(mut s) = shared.lock() {
        s.status = st;
    }
}

fn first_artist(artists: &str) -> String {
    artists.split(", ").next().unwrap_or("").trim().to_string()
}

fn unix_now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

// ---------------------------------------------------------------- worker

fn worker(rx: std::sync::mpsc::Receiver<Ev>, shared: Arc<Mutex<Shared>>, enabled: Arc<AtomicBool>) {
    let mut queue = load_queue();
    let mut next_retry = Instant::now();
    loop {
        let ev = match rx.recv_timeout(Duration::from_secs(60)) {
            Ok(ev) => Some(ev),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => return,
        };
        let creds = shared.lock().map(|s| s.creds.clone()).unwrap_or_default();
        let connected = !creds.session.is_empty();
        let on = enabled.load(Ordering::Relaxed);
        let mut force = false;
        match ev {
            Some(Ev::NowPlaying(t)) => {
                if on && connected {
                    let mut p = vec![
                        ("method", "track.updateNowPlaying".to_string()),
                        ("artist", t.artist.clone()),
                        ("track", t.track.clone()),
                        ("sk", creds.session.clone()),
                    ];
                    if !t.album.is_empty() {
                        p.push(("album", t.album.clone()));
                    }
                    if t.dur_s > 0 {
                        p.push(("duration", t.dur_s.to_string()));
                    }
                    if let Err(ApiErr::Api(9, _)) = call(&creds, p) {
                        session_invalid(&shared, &enabled);
                    }
                }
            }
            Some(Ev::Scrobble(t, ts)) => {
                queue.push((t, ts));
                if queue.len() > QUEUE_CAP {
                    let drop_n = queue.len() - QUEUE_CAP;
                    queue.drain(..drop_n);
                }
                save_queue(&queue);
                force = true;
            }
            Some(Ev::Wake) => force = true,
            None => {}
        }
        if on && connected && !queue.is_empty() && (force || Instant::now() >= next_retry) {
            match flush(&creds, &mut queue) {
                Ok(()) => next_retry = Instant::now(),
                Err(fatal_session) => {
                    next_retry = Instant::now() + Duration::from_secs(120);
                    if fatal_session {
                        session_invalid(&shared, &enabled);
                    }
                }
            }
            save_queue(&queue);
        }
    }
}

/// Sends queued scrobbles in batches. Err(true) = session invalid.
fn flush(creds: &Creds, queue: &mut Vec<(Track, u64)>) -> Result<(), bool> {
    while !queue.is_empty() {
        let n = queue.len().min(BATCH);
        let mut p: Vec<(String, String)> = vec![("method".into(), "track.scrobble".into()), ("sk".into(), creds.session.clone())];
        for (i, (t, ts)) in queue[..n].iter().enumerate() {
            p.push((format!("artist[{i}]"), t.artist.clone()));
            p.push((format!("track[{i}]"), t.track.clone()));
            p.push((format!("timestamp[{i}]"), ts.to_string()));
            if !t.album.is_empty() {
                p.push((format!("album[{i}]"), t.album.clone()));
            }
            if t.dur_s > 0 {
                p.push((format!("duration[{i}]"), t.dur_s.to_string()));
            }
        }
        match call_owned(creds, p) {
            Ok(_) => {
                queue.drain(..n);
            }
            Err(ApiErr::Api(9, _)) => return Err(true),
            // Temporary: service offline / unavailable / rate limit / network.
            Err(ApiErr::Net(_)) | Err(ApiErr::Api(8 | 11 | 16 | 29, _)) => return Err(false),
            // Permanent rejection of this batch: drop it so it doesn't block the queue.
            Err(ApiErr::Api(_, _)) => {
                queue.drain(..n);
            }
        }
    }
    Ok(())
}

fn session_invalid(shared: &Arc<Mutex<Shared>>, enabled: &Arc<AtomicBool>) {
    let creds = if let Ok(mut s) = shared.lock() {
        s.creds.session.clear();
        s.creds.username.clear();
        s.status = LfmStatus::Error("Oturum geçersiz, yeniden bağlanın".into());
        s.creds.clone()
    } else {
        return;
    };
    save_config(&creds, enabled.load(Ordering::Relaxed));
}

/// A Last.fm API key looks like 32 hex digits.
pub fn looks_like_key(s: &str) -> bool {
    let s = s.trim();
    s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Checks a key with one cheap read call (`tag.getInfo` of a known tag).
/// Blocking: call it off the UI thread. The key never appears in the message.
pub fn test_key(key: &str) -> Result<(), String> {
    let key = key.trim();
    if key.is_empty() {
        return Err("Önce anahtarı yapıştır".into());
    }
    let url = format!("{API_URL}?method=tag.getinfo&tag=rock&api_key={}&format=json", enc(key));
    let agent = ureq::AgentBuilder::new().user_agent(USER_AGENT).timeout(Duration::from_secs(15)).build();
    let v: Value = match agent.get(&url).call() {
        Ok(r) => r.into_json().map_err(|_| "Last.fm'den anlaşılmayan bir yanıt geldi".to_string())?,
        Err(ureq::Error::Status(code, r)) => match r.into_json::<Value>() {
            Ok(v) if v.get("error").is_some() => v,
            _ => return Err(format!("Last.fm şu an yanıt vermiyor (HTTP {code}), sonra yine dene")),
        },
        Err(_) => return Err("Last.fm'e ulaşılamadı, internet bağlantını kontrol et".into()),
    };
    match v.get("error").and_then(|e| e.as_i64()) {
        None if v.get("tag").is_some() => Ok(()),
        None => Err("Last.fm'den anlaşılmayan bir yanıt geldi".into()),
        Some(10) => Err("Last.fm bu anahtarı tanımadı; doğru kopyaladığından emin ol".into()),
        Some(26) => Err("Bu anahtar Last.fm tarafından askıya alınmış".into()),
        Some(29) => Err("Last.fm çok sık istek aldı, biraz sonra yine dene".into()),
        Some(8 | 11 | 16) => Err("Last.fm şu an yanıt vermiyor, sonra yine dene".into()),
        Some(c) => Err(format!("Last.fm hatası {c}")),
    }
}

// ---------------------------------------------------------------- auth

fn auth_flow(key: &str, secret: &str, cancelled: impl Fn() -> bool) -> Result<(String, String), String> {
    let c = Creds { key: key.into(), secret: secret.into(), ..Creds::default() };
    let v = call(&c, vec![("method", "auth.getToken".into())]).map_err(|e| e.msg())?;
    let token = v.get("token").and_then(|t| t.as_str()).ok_or("Token alınamadı")?.to_string();
    crate::webapi::open_browser(&format!("{AUTH_URL}?api_key={}&token={}", enc(key), enc(&token)));
    let deadline = Instant::now() + Duration::from_secs(180);
    while Instant::now() < deadline {
        std::thread::sleep(Duration::from_secs(3));
        if cancelled() {
            return Err("İptal edildi".into());
        }
        match call(&c, vec![("method", "auth.getSession".into()), ("token", token.clone())]) {
            Ok(v) => {
                let s = v.get("session").ok_or("Geçersiz yanıt")?;
                let sk = s.get("key").and_then(|x| x.as_str()).unwrap_or("").to_string();
                let name = s.get("name").and_then(|x| x.as_str()).unwrap_or("").to_string();
                if sk.is_empty() {
                    return Err("Oturum anahtarı yok".into());
                }
                return Ok((sk, name));
            }
            Err(ApiErr::Api(14, _)) | Err(ApiErr::Net(_)) | Err(ApiErr::Api(11 | 16 | 29, _)) => continue,
            Err(e) => return Err(e.msg()),
        }
    }
    Err("Yetkilendirme zaman aşımına uğradı".into())
}

// ---------------------------------------------------------------- HTTP / signing

enum ApiErr {
    Net(String),
    Api(i64, String),
}

impl ApiErr {
    fn msg(&self) -> String {
        match self {
            ApiErr::Net(e) => format!("Ağ hatası: {e}"),
            ApiErr::Api(c, m) => format!("Last.fm hatası {c}: {m}"),
        }
    }
}

fn call(creds: &Creds, params: Vec<(&str, String)>) -> Result<Value, ApiErr> {
    call_owned(creds, params.into_iter().map(|(k, v)| (k.to_string(), v)).collect())
}

fn call_owned(creds: &Creds, mut params: Vec<(String, String)>) -> Result<Value, ApiErr> {
    params.push(("api_key".into(), creds.key.clone()));
    let sig = sign(&params, &creds.secret);
    params.push(("api_sig".into(), sig));
    params.push(("format".into(), "json".into()));
    let agent = ureq::AgentBuilder::new().user_agent(USER_AGENT).timeout(Duration::from_secs(20)).build();
    let form: Vec<(&str, &str)> = params.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    let v: Value = match agent.post(API_URL).send_form(&form) {
        Ok(r) => r.into_json().map_err(|e| ApiErr::Net(e.to_string()))?,
        Err(ureq::Error::Status(code, r)) => match r.into_json::<Value>() {
            Ok(v) if v.get("error").is_some() => v,
            _ => return Err(if code >= 500 { ApiErr::Net(format!("HTTP {code}")) } else { ApiErr::Api(-(code as i64), format!("HTTP {code}")) }),
        },
        Err(e) => return Err(ApiErr::Net(e.to_string())),
    };
    if let Some(code) = v.get("error").and_then(|e| e.as_i64()) {
        let msg = v.get("message").and_then(|m| m.as_str()).unwrap_or("").to_string();
        return Err(ApiErr::Api(code, msg));
    }
    Ok(v)
}

/// md5(sorted name+value pairs + secret), excluding format/callback.
fn sign(params: &[(String, String)], secret: &str) -> String {
    let mut p: Vec<&(String, String)> = params.iter().filter(|(k, _)| k != "format" && k != "callback").collect();
    p.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
    let mut s = String::new();
    for (k, v) in p {
        s.push_str(k);
        s.push_str(v);
    }
    s.push_str(secret);
    md5_hex(s.as_bytes())
}

fn enc(s: &str) -> String {
    let mut o = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            o.push(b as char);
        } else {
            o.push_str(&format!("%{b:02X}"));
        }
    }
    o
}

// ---------------------------------------------------------------- persistence

fn dir() -> PathBuf {
    PathBuf::from(std::env::var("APPDATA").unwrap_or_default()).join("muzik")
}

fn load_config() -> (Creds, bool) {
    let Ok(txt) = std::fs::read_to_string(dir().join("lastfm.json")) else { return (Creds::default(), true) };
    let Ok(v) = serde_json::from_str::<Value>(&txt) else { return (Creds::default(), true) };
    let g = |k: &str| v.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string();
    let creds = Creds { key: g("key"), secret: g("secret"), session: g("session"), username: g("username") };
    (creds, v.get("enabled").and_then(|x| x.as_bool()).unwrap_or(true))
}

fn save_config(c: &Creds, enabled: bool) {
    let v = json!({ "key": c.key, "secret": c.secret, "session": c.session, "username": c.username, "enabled": enabled });
    write_atomic("lastfm.json", &v.to_string());
}

fn load_queue() -> Vec<(Track, u64)> {
    let Ok(txt) = std::fs::read_to_string(dir().join("lastfm_queue.json")) else { return Vec::new() };
    let Ok(Value::Array(arr)) = serde_json::from_str::<Value>(&txt) else { return Vec::new() };
    arr.iter()
        .filter_map(|e| {
            let g = |k: &str| e.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string();
            let t = Track { artist: g("artist"), track: g("track"), album: g("album"), dur_s: e.get("duration").and_then(|x| x.as_u64()).unwrap_or(0) };
            let ts = e.get("timestamp").and_then(|x| x.as_u64())?;
            (!t.artist.is_empty() && !t.track.is_empty()).then_some((t, ts))
        })
        .collect()
}

fn save_queue(q: &[(Track, u64)]) {
    let arr: Vec<Value> = q
        .iter()
        .map(|(t, ts)| json!({ "artist": t.artist, "track": t.track, "album": t.album, "duration": t.dur_s, "timestamp": ts }))
        .collect();
    write_atomic("lastfm_queue.json", &Value::Array(arr).to_string());
}

fn write_atomic(name: &str, content: &str) {
    let d = dir();
    let _ = std::fs::create_dir_all(&d);
    let tmp = d.join(format!("{name}.tmp"));
    if std::fs::write(&tmp, content).is_ok() {
        let _ = std::fs::rename(&tmp, d.join(name));
    }
}

// ---------------------------------------------------------------- MD5 (RFC 1321)

const MD5_S: [u32; 64] = [
    7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11,
    16, 23, 4, 11, 16, 23, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
];

const MD5_K: [u32; 64] = [
    0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613, 0xfd469501, 0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be,
    0x6b901122, 0xfd987193, 0xa679438e, 0x49b40821, 0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d, 0x02441453, 0xd8a1e681, 0xe7d3fbc8,
    0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed, 0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a, 0xfffa3942, 0x8771f681, 0x6d9d6122, 0xfde5380c,
    0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70, 0x289b7ec6, 0xeaa127fa, 0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665,
    0xf4292244, 0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1, 0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1,
    0xf7537e82, 0xbd3af235, 0x2ad7d2bb, 0xeb86d391,
];

fn md5(data: &[u8]) -> [u8; 16] {
    let mut msg = data.to_vec();
    let bit_len = (data.len() as u64).wrapping_mul(8);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_le_bytes());
    let (mut a0, mut b0, mut c0, mut d0) = (0x67452301u32, 0xefcdab89u32, 0x98badcfeu32, 0x10325476u32);
    for chunk in msg.chunks_exact(64) {
        let mut m = [0u32; 16];
        for (i, w) in m.iter_mut().enumerate() {
            *w = u32::from_le_bytes([chunk[i * 4], chunk[i * 4 + 1], chunk[i * 4 + 2], chunk[i * 4 + 3]]);
        }
        let (mut a, mut b, mut c, mut d) = (a0, b0, c0, d0);
        for i in 0..64 {
            let (f, g) = match i / 16 {
                0 => ((b & c) | (!b & d), i),
                1 => ((d & b) | (!d & c), (5 * i + 1) % 16),
                2 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | !d), (7 * i) % 16),
            };
            let f = f.wrapping_add(a).wrapping_add(MD5_K[i]).wrapping_add(m[g]);
            a = d;
            d = c;
            c = b;
            b = b.wrapping_add(f.rotate_left(MD5_S[i]));
        }
        a0 = a0.wrapping_add(a);
        b0 = b0.wrapping_add(b);
        c0 = c0.wrapping_add(c);
        d0 = d0.wrapping_add(d);
    }
    let mut out = [0u8; 16];
    out[..4].copy_from_slice(&a0.to_le_bytes());
    out[4..8].copy_from_slice(&b0.to_le_bytes());
    out[8..12].copy_from_slice(&c0.to_le_bytes());
    out[12..].copy_from_slice(&d0.to_le_bytes());
    out
}

fn md5_hex(data: &[u8]) -> String {
    md5(data).iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn md5_vectors() {
        assert_eq!(md5_hex(b""), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(md5_hex(b"abc"), "900150983cd24fb0d6963f7d28e17f72");
        assert_eq!(md5_hex(b"The quick brown fox jumps over the lazy dog"), "9e107d9d372bb6826bd81d3542a419d6");
        assert_eq!(
            md5_hex(b"12345678901234567890123456789012345678901234567890123456789012345678901234567890"),
            "57edf4a22be3c955ac49da2e2107b67a"
        );
    }

    #[test]
    fn signature_sorted_excludes_format() {
        let p = vec![
            ("method".to_string(), "auth.getToken".to_string()),
            ("api_key".to_string(), "K".to_string()),
            ("format".to_string(), "json".to_string()),
        ];
        assert_eq!(sign(&p, "S"), md5_hex(b"api_keyKmethodauth.getTokenS"));
    }

    #[test]
    fn key_shape() {
        assert!(looks_like_key("0123456789abcdef0123456789ABCDEF"));
        assert!(looks_like_key("  0123456789abcdef0123456789abcdef 
"));
        assert!(!looks_like_key("0123456789abcdef"));
        assert!(!looks_like_key("0123456789abcdef0123456789abcdeg"));
    }

    #[test]
    fn first_artist_only() {
        assert_eq!(first_artist("A, B"), "A");
        assert_eq!(first_artist("Solo"), "Solo");
    }
}
