//! Spotify Web API (user's own developer app, Development Mode).
//! Login: Authorization Code + PKCE in the browser (Spotify's own page);
//! tokens live in %APPDATA%\muzik\spotify_token.json and refresh themselves.
//! Everything the UI shows from the library goes through `Store`.

use eframe::egui;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const DEFAULT_CLIENT_ID: &str = "3d61b8a6fb274bc99fe1b27b3240a74c";

fn client_id_path() -> std::path::PathBuf {
    std::path::PathBuf::from(std::env::var("APPDATA").unwrap_or_default()).join("muzik").join("client_id.txt")
}

/// The Web API app id: %APPDATA%\muzik\client_id.txt overrides the built-in one
/// (a friend can use their own Spotify developer app).
pub fn client_id() -> String {
    std::fs::read_to_string(client_id_path()).ok().map(|s| s.trim().to_string()).filter(|s| s.len() == 32 && s.chars().all(|c| c.is_ascii_hexdigit())).unwrap_or_else(|| DEFAULT_CLIENT_ID.to_string())
}

pub fn set_client_id(id: &str) -> bool {
    let id = id.trim();
    if id.is_empty() {
        let _ = std::fs::remove_file(client_id_path());
        return true;
    }
    if id.len() != 32 || !id.chars().all(|c| c.is_ascii_hexdigit()) {
        return false;
    }
    let p = client_id_path();
    if let Some(d) = p.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    std::fs::write(p, id).is_ok()
}
const REDIRECT: &str = "http://127.0.0.1:8898/callback";
const SCOPES: &str = "user-read-private user-library-read user-library-modify playlist-read-private playlist-read-collaborative user-read-recently-played user-top-read user-follow-read user-read-playback-state user-modify-playback-state playlist-modify-public playlist-modify-private user-follow-modify ugc-image-upload user-read-playback-position";
const API: &str = "https://api.spotify.com/v1";

fn unix_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// Endpoint of a URL for rate-limit bookkeeping: path without query, ids
/// collapsed ("/artists/*/albums").
fn endpoint_key(url: &str) -> String {
    let path = url.strip_prefix(API).unwrap_or(url);
    let path = path.split('?').next().unwrap_or(path);
    path.split('/').map(|seg| if seg.len() >= 16 && seg.chars().all(|c| c.is_ascii_alphanumeric()) { "*" } else { seg }).collect::<Vec<_>>().join("/")
}

/// Endpoints Spotify told to wait for a long time (key, unix secs until).
static BLOCKED: Mutex<Vec<(String, u64)>> = Mutex::new(Vec::new());
static RATE_TOAST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn blocked_for(key: &str) -> Option<u64> {
    let now = unix_secs();
    let mut b = BLOCKED.lock().unwrap();
    b.retain(|(_, until)| *until > now);
    b.iter().find(|(k, _)| k == key).map(|(_, until)| until - now)
}

fn rate_msg(secs: u64) -> String {
    format!("Spotify istek sınırı: yaklaşık {} dk sonra yenilenecek", secs.div_ceil(60).max(1))
}

#[derive(Clone, Default, Debug)]
pub struct TrackRow {
    pub uri: String,
    pub name: String,
    pub artists: Vec<(String, String)>, // (name, id)
    pub album: String,
    pub album_id: String,
    pub image: String,
    /// bigger artwork for cards (rows use `image`)
    pub image_large: String,
    pub duration_ms: u64,
}

impl TrackRow {
    pub fn artist_names(&self) -> String {
        self.artists.iter().map(|a| a.0.as_str()).collect::<Vec<_>>().join(", ")
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Kind {
    #[default]
    Playlist,
    Album,
    Artist,
}

#[derive(Clone, Default, Debug)]
pub struct Card {
    pub kind: Kind,
    pub id: String,
    pub uri: String,
    pub name: String,
    pub sub: String,
    pub image: String,
    pub owned: bool,
    /// playlists: public on the profile?
    pub public: Option<bool>,
}

#[derive(Clone, Default)]
pub struct Page {
    pub kind: Kind,
    pub title: String,
    pub sub: String,
    pub image: String,
    pub uri: String,
    pub tracks: Vec<TrackRow>,
    pub cards: Vec<Card>,
    pub note: String,
    pub loading: bool,
}

#[derive(Clone, Default)]
pub struct SearchRes {
    pub tracks: Vec<TrackRow>,
    pub artists: Vec<Card>,
    pub albums: Vec<Card>,
    pub playlists: Vec<Card>,
}

#[derive(Default)]
pub struct Store {
    pub user_image: String,
    pub followers: u64,
    pub following_total: u64,
    pub top_artists_month: Vec<Card>,
    pub top_tracks_month: Vec<TrackRow>,
    pub profile_loading: bool,
    pub logged_in: bool,
    pub logging_in: bool,
    pub user_name: String,
    pub user_id: String,
    pub playlists: Vec<Card>,
    pub playlists_loaded: bool,
    pub liked: Vec<TrackRow>,
    pub liked_total: usize,
    pub liked_loading: bool,
    pub albums: Vec<Card>,
    pub artists: Vec<Card>,
    pub recent: Vec<TrackRow>,
    /// played_at (unix ms) for each `recent` row
    pub recent_at: Vec<i64>,
    pub top_artists: Vec<Card>,
    pub pages: HashMap<String, Page>,
    pub search: Option<(String, SearchRes)>,
    pub search_loading: bool,
    pub errors: HashMap<String, String>,
    pub device_id: Option<String>,
    pub toast: String,
    /// token was granted before new scopes were added: ask to reconnect once
    pub need_reauth: bool,
    /// liked track URIs (complete once liked songs finished loading)
    pub liked_set: std::collections::HashSet<String>,
    /// saved/followed state of albums, artists, playlists (uri -> saved)
    pub saved: HashMap<String, bool>,
    /// Spotify Connect devices from /me/player/devices: (id, name, type, active)
    pub devices: Vec<(String, String, String, bool)>,
}

#[derive(Clone)]
struct Token {
    scope: String,
    access: String,
    refresh: String,
    expires: f64,
}

pub struct Api {
    tok: Mutex<Option<Token>>,
    pub store: Mutex<Store>,
    ctx: egui::Context,
}

fn token_path() -> std::path::PathBuf {
    std::path::PathBuf::from(std::env::var("APPDATA").unwrap_or_default()).join("muzik").join("spotify_token.json")
}

/// Append a line to %APPDATA%\muzik\muzik.log (no tokens or codes are written).
pub fn log(msg: &str) {
    let p = token_path().with_file_name("muzik.log");
    if let Some(d) = p.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(p) {
        let _ = writeln!(f, "{:.0} {msg}", now());
    }
}

fn now() -> f64 {
    crate::soloist::now_ms() / 1000.0
}

pub(crate) fn enc(s: &str) -> String {
    let mut o = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => o.push(b as char),
            _ => o.push_str(&format!("%{b:02X}")),
        }
    }
    o
}

fn rand_str(n: usize) -> String {
    const CH: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    let mut buf = vec![0u8; n];
    getrandom::fill(&mut buf).expect("rng");
    buf.iter().map(|b| CH[(*b as usize) % CH.len()] as char).collect()
}

/// Prefer Chrome (where the user's Spotify session lives) so the consent
/// page needs one click instead of a fresh Apple/passkey sign-in; fall back
/// to the default browser.
pub fn open_browser(url: &str) {
    use std::os::windows::process::CommandExt;
    let chrome = [std::env::var("ProgramFiles").unwrap_or_default(), std::env::var("ProgramFiles(x86)").unwrap_or_default(), std::env::var("LOCALAPPDATA").unwrap_or_default()]
        .into_iter()
        .map(|b| std::path::PathBuf::from(b).join(r"Google\Chrome\Application\chrome.exe"))
        .find(|p| p.exists());
    if let Some(c) = chrome {
        if std::process::Command::new(c).arg(url).spawn().is_ok() {
            return;
        }
    }
    let _ = std::process::Command::new("rundll32").args(["url.dll,FileProtocolHandler", url]).creation_flags(0x0800_0000).spawn();
}

// ---------------------------------------------------------------- parsing

fn best_image(imgs: &Value, want: u64) -> String {
    let Some(a) = imgs.as_array() else { return String::new() };
    // images come largest first; take the smallest that is still >= want
    let mut best: Option<(u64, &str)> = None;
    for i in a {
        let w = i["width"].as_u64().unwrap_or(640);
        let u = i["url"].as_str().unwrap_or("");
        if u.is_empty() {
            continue;
        }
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

fn unplayable_set() -> &'static Mutex<std::collections::HashSet<String>> {
    static S: std::sync::OnceLock<Mutex<std::collections::HashSet<String>>> = std::sync::OnceLock::new();
    S.get_or_init(|| Mutex::new(std::collections::HashSet::new()))
}

fn added_map() -> &'static Mutex<HashMap<String, i64>> {
    static S: std::sync::OnceLock<Mutex<HashMap<String, i64>>> = std::sync::OnceLock::new();
    S.get_or_init(|| Mutex::new(HashMap::new()))
}
fn explicit_set() -> &'static Mutex<std::collections::HashSet<String>> {
    static S: std::sync::OnceLock<Mutex<std::collections::HashSet<String>>> = std::sync::OnceLock::new();
    S.get_or_init(|| Mutex::new(std::collections::HashSet::new()))
}

fn meta_cache() -> &'static Mutex<HashMap<String, Option<TrackRow>>> {
    static S: std::sync::OnceLock<Mutex<HashMap<String, Option<TrackRow>>>> = std::sync::OnceLock::new();
    S.get_or_init(|| Mutex::new(HashMap::new()))
}

/// When a liked/playlist track was added (unix seconds).
pub fn added_at(uri: &str) -> Option<i64> {
    added_map().lock().ok()?.get(uri).copied()
}
pub fn is_explicit(uri: &str) -> bool {
    explicit_set().lock().map(|s| s.contains(uri)).unwrap_or(false)
}

/// "2026-11-29T03:12:45Z" → unix seconds (UTC).
pub fn parse_iso(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    if b.len() < 19 {
        return None;
    }
    let n = |a: usize, l: usize| s.get(a..a + l)?.parse::<i64>().ok();
    let (y, mo, d, h, mi, se) = (n(0, 4)?, n(5, 2)?, n(8, 2)?, n(11, 2)?, n(14, 2)?, n(17, 2)?);
    // days from civil (Howard Hinnant)
    let y2 = if mo <= 2 { y - 1 } else { y };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let doy = (153 * (mo + if mo > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    Some(days * 86400 + h * 3600 + mi * 60 + se)
}

fn card_json(c: &Card) -> Value {
    let k = match c.kind {
        Kind::Playlist => "p",
        Kind::Album => "a",
        Kind::Artist => "r",
    };
    json!({"k": k, "id": c.id, "uri": c.uri, "name": c.name, "sub": c.sub, "image": c.image, "owned": c.owned, "public": c.public})
}

fn card_from(v: &Value) -> Option<Card> {
    let s = |k: &str| v[k].as_str().unwrap_or("").to_string();
    Some(Card {
        kind: match v["k"].as_str()? {
            "p" => Kind::Playlist,
            "a" => Kind::Album,
            "r" => Kind::Artist,
            _ => return None,
        },
        id: v["id"].as_str()?.to_string(),
        uri: s("uri"),
        name: s("name"),
        sub: s("sub"),
        image: s("image"),
        owned: v["owned"].as_bool().unwrap_or(false),
        public: v["public"].as_bool(),
    })
}

fn row_json(r: &TrackRow) -> Value {
    json!({"u": r.uri, "n": r.name, "ar": r.artists.iter().map(|a| json!([a.0, a.1])).collect::<Vec<_>>(), "al": r.album, "ai": r.album_id, "i": r.image, "il": r.image_large, "d": r.duration_ms})
}

fn row_from(v: &Value) -> Option<TrackRow> {
    let s = |k: &str| v[k].as_str().unwrap_or("").to_string();
    Some(TrackRow {
        uri: v["u"].as_str()?.to_string(),
        name: s("n"),
        artists: v["ar"].as_array().map(|a| a.iter().map(|p| (p[0].as_str().unwrap_or("").to_string(), p[1].as_str().unwrap_or("").to_string())).collect()).unwrap_or_default(),
        album: s("al"),
        album_id: s("ai"),
        image: s("i"),
        image_large: s("il"),
        duration_ms: v["d"].as_u64().unwrap_or(0),
    })
}

fn note_item(item: &Value) {
    if let (Some(u), Some(t)) = (item["track"]["uri"].as_str(), item["added_at"].as_str().and_then(parse_iso)) {
        if let Ok(mut m) = added_map().lock() {
            m.insert(u.to_string(), t);
        }
    }
}

/// Tracks Spotify reports as not playable here (removed, region-locked…).
pub fn is_unplayable(uri: &str) -> bool {
    unplayable_set().lock().map(|s| s.contains(uri)).unwrap_or(false)
}

pub fn track_of(t: &Value) -> Option<TrackRow> {
    let uri = t["uri"].as_str()?;
    if !uri.starts_with("spotify:track:") && !uri.starts_with("spotify:episode:") {
        return None;
    }
    if t["explicit"].as_bool() == Some(true) {
        if let Ok(mut s) = explicit_set().lock() {
            s.insert(uri.to_string());
        }
    }
    // only present when the request carries market=from_token
    if let Ok(mut s) = unplayable_set().lock() {
        if t["is_playable"].as_bool() == Some(false) {
            s.insert(uri.to_string());
        } else if t["is_playable"].as_bool() == Some(true) {
            s.remove(uri);
        }
    }
    Some(TrackRow {
        uri: uri.to_string(),
        name: t["name"].as_str().unwrap_or("").to_string(),
        artists: t["artists"]
            .as_array()
            .map(|a| a.iter().map(|x| (x["name"].as_str().unwrap_or("").to_string(), x["id"].as_str().unwrap_or("").to_string())).collect())
            .unwrap_or_default(),
        album: t["album"]["name"].as_str().unwrap_or("").to_string(),
        album_id: t["album"]["id"].as_str().unwrap_or("").to_string(),
        image: best_image(&t["album"]["images"], 64),
        image_large: best_image(&t["album"]["images"], 300),
        duration_ms: t["duration_ms"].as_u64().unwrap_or(0),
    })
}

fn card_of(v: &Value, kind: Kind, me: &str) -> Option<Card> {
    let id = v["id"].as_str()?.to_string();
    let sub = match kind {
        Kind::Playlist => format!("Çalma listesi · {}", v["owner"]["display_name"].as_str().unwrap_or("")),
        Kind::Album => {
            let year = v["release_date"].as_str().unwrap_or("").get(..4).unwrap_or("").to_string();
            let art = v["artists"].as_array().and_then(|a| a.first()).and_then(|a| a["name"].as_str()).unwrap_or("").to_string();
            if year.is_empty() { art } else { format!("{year} · {art}") }
        }
        Kind::Artist => "Sanatçı".to_string(),
    };
    Some(Card {
        kind,
        uri: v["uri"].as_str().unwrap_or("").to_string(),
        name: v["name"].as_str().unwrap_or("").to_string(),
        sub,
        image: best_image(&v["images"], 300),
        owned: kind == Kind::Playlist && (v["owner"]["id"].as_str() == Some(me) || v["collaborative"].as_bool() == Some(true)),
        public: v["public"].as_bool(),
        id,
    })
}

// ---------------------------------------------------------------- api

impl Api {
    pub fn new(ctx: egui::Context) -> Arc<Api> {
        let raw = std::fs::read_to_string(token_path()).ok().and_then(|s| serde_json::from_str::<Value>(&s).ok());
        let granted = raw.as_ref().and_then(|v| v["scope"].as_str().map(String::from)).unwrap_or_default();
        let tok = raw.and_then(|v| Some(Token { scope: v["scope"].as_str().unwrap_or("").to_string(), access: v["access"].as_str()?.to_string(), refresh: v["refresh"].as_str()?.to_string(), expires: v["expires"].as_f64().unwrap_or(0.0) }));
        let api = Arc::new(Api { tok: Mutex::new(tok.clone()), store: Mutex::new(Store::default()), ctx });
        if tok.is_some() {
            {
                let mut s = api.store.lock().unwrap();
                s.logged_in = true;
                s.need_reauth = !SCOPES.split(' ').all(|sc| granted.split(' ').any(|g| g == sc));
            }
            api.load_basics();
        }
        api
    }

    fn save_token(&self, t: &Token) {
        let p = token_path();
        if let Some(d) = p.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        let _ = std::fs::write(p, json!({"access": t.access, "refresh": t.refresh, "expires": t.expires, "scope": t.scope}).to_string());
    }

    fn token_from(&self, v: &Value, old_refresh: Option<String>) -> Option<Token> {
        let old_scope = self.tok.lock().unwrap().as_ref().map(|t| t.scope.clone()).unwrap_or_default();
        let t = Token {
            scope: v["scope"].as_str().map(String::from).unwrap_or(old_scope),
            access: v["access_token"].as_str()?.to_string(),
            refresh: v["refresh_token"].as_str().map(String::from).or(old_refresh)?,
            expires: now() + v["expires_in"].as_f64().unwrap_or(3600.0) - 60.0,
        };
        self.save_token(&t);
        *self.tok.lock().unwrap() = Some(t.clone());
        Some(t)
    }

    fn access(&self) -> Result<String, String> {
        let cur = self.tok.lock().unwrap().clone().ok_or("Spotify'a giriş yapılmadı")?;
        if now() < cur.expires {
            return Ok(cur.access);
        }
        let r = ureq::post("https://accounts.spotify.com/api/token")
            .timeout(Duration::from_secs(15))
            .send_form(&[("grant_type", "refresh_token"), ("refresh_token", &cur.refresh), ("client_id", &client_id())]);
        match r {
            Ok(resp) => {
                let v: Value = resp.into_json().map_err(|e| e.to_string())?;
                self.token_from(&v, Some(cur.refresh)).map(|t| t.access).ok_or_else(|| "token yenilenemedi".into())
            }
            Err(ureq::Error::Status(400, _)) => {
                // refresh token revoked: log in again
                *self.tok.lock().unwrap() = None;
                let _ = std::fs::remove_file(token_path());
                self.store.lock().unwrap().logged_in = false;
                Err("Spotify oturumu sona erdi, tekrar giriş yapın".into())
            }
            Err(e) => Err(e.to_string()),
        }
    }

    pub(crate) fn call(&self, method: &str, url: &str, body: Option<Value>) -> Result<Value, String> {
        let full = if url.starts_with("http") { url.to_string() } else { format!("{API}{url}") };
        // network hiccups (DPI tools, Wi-Fi) are retried; POST is not, a
        // repeated POST could add a track twice
        let tries = if method == "POST" { 3 } else { 6 };
        let key = endpoint_key(&full);
        if let Some(left) = blocked_for(&key) {
            return Err(rate_msg(left));
        }
        let mut limited = 0;
        for attempt in 0..tries {
            let tok = self.access()?;
            let req = ureq::request(method, &full).timeout(Duration::from_secs(20)).set("Authorization", &format!("Bearer {tok}"));
            let res = match &body {
                Some(b) => req.send_json(b.clone()),
                None if method == "GET" => req.call(),
                None => req.send_bytes(&[]),
            };
            match res {
                Ok(r) => {
                    let mut s = String::new();
                    let _ = r.into_reader().take(16 << 20).read_to_string(&mut s);
                    return Ok(if s.trim().is_empty() { Value::Null } else { serde_json::from_str(&s).unwrap_or(Value::Null) });
                }
                Err(ureq::Error::Status(429, r)) => {
                    let wait = r.header("Retry-After").and_then(|v| v.parse::<u64>().ok()).unwrap_or(2);
                    limited += 1;
                    if wait > 20 || limited > 2 {
                        // a long ban (quota): stop asking until it is over,
                        // every extra request only extends it
                        let wait = wait.max(30);
                        BLOCKED.lock().unwrap().push((key.clone(), unix_secs() + wait));
                        log(&format!("rate limited: {key} for {wait}s"));
                        let now = unix_secs();
                        if now.saturating_sub(RATE_TOAST.swap(now, std::sync::atomic::Ordering::Relaxed)) > 600 {
                            self.toast(rate_msg(wait));
                        }
                        return Err(rate_msg(wait));
                    }
                    std::thread::sleep(Duration::from_secs(wait));
                }
                Err(ureq::Error::Status(401, _)) => {
                    if let Some(t) = self.tok.lock().unwrap().as_mut() {
                        t.expires = 0.0;
                    }
                }
                Err(ureq::Error::Status(code, r)) => {
                    let msg = r.into_json::<Value>().ok().and_then(|v| v["error"]["message"].as_str().map(String::from)).unwrap_or_default();
                    return Err(match code {
                        403 => format!("Spotify bu bölüme izin vermiyor (403{})", if msg.is_empty() { String::new() } else { format!(": {msg}") }),
                        404 => "bulunamadı (404)".to_string(),
                        _ => format!("Spotify hatası {code}: {msg}"),
                    });
                }
                Err(e) => {
                    if method == "POST" || attempt + 1 >= tries {
                        log(&format!("net error {method} {url}: {e}"));
                        return Err(format!("Bağlantı hatası: {e}"));
                    }
                    std::thread::sleep(Duration::from_millis(250 * (attempt as u64 + 1)));
                }
            }
        }
        Err("Spotify yanıt vermedi".into())
    }

    pub fn get(&self, url: &str) -> Result<Value, String> {
        self.call("GET", url, None)
    }

    fn set_err(&self, key: &str, e: String) {
        let mut s = self.store.lock().unwrap();
        s.errors.insert(key.to_string(), e);
        drop(s);
        self.ctx.request_repaint();
    }

    pub(crate) fn spawn(self: &Arc<Self>, f: impl FnOnce(&Arc<Api>) + Send + 'static) {
        let me = self.clone();
        std::thread::spawn(move || {
            f(&me);
            me.ctx.request_repaint();
        });
    }

    // ------------------------------------------------------------ login

    pub fn login(self: &Arc<Self>) {
        {
            let mut s = self.store.lock().unwrap();
            if s.logging_in {
                return;
            }
            s.logging_in = true;
        }
        self.spawn(|api| {
            log("login: start");
            let r = api.login_flow();
            log(&format!("login: result {:?}", r));
            let mut s = api.store.lock().unwrap();
            s.logging_in = false;
            match r {
                Ok(()) => {
                    s.logged_in = true;
                    s.need_reauth = false;
                    s.errors.remove("login");
                    drop(s);
                    api.load_basics();
                }
                Err(e) => {
                    s.errors.insert("login".into(), e);
                }
            }
        });
    }

    fn login_flow(&self) -> Result<(), String> {
        use base64::Engine;
        use sha2::Digest;
        let verifier = rand_str(64);
        let challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(sha2::Sha256::digest(verifier.as_bytes()));
        let state = rand_str(16);
        let listener = std::net::TcpListener::bind("127.0.0.1:8898").map_err(|e| format!("8898 portu açılamadı: {e}"))?;
        let url = format!(
            "https://accounts.spotify.com/authorize?client_id={}&response_type=code&redirect_uri={}&code_challenge_method=S256&code_challenge={challenge}&state={state}&scope={}",
            client_id(),
            enc(REDIRECT),
            enc(SCOPES)
        );
        open_browser(&url);
        log("login: browser opened, waiting for callback on 127.0.0.1:8898");
        listener.set_nonblocking(false).ok();
        let deadline = std::time::Instant::now() + Duration::from_secs(300);
        let code = loop {
            if std::time::Instant::now() > deadline {
                return Err("giriş zaman aşımına uğradı".into());
            }
            let (mut sock, _) = listener.accept().map_err(|e| e.to_string())?;
            let mut line = String::new();
            BufReader::new(&sock).read_line(&mut line).ok();
            let path = line.split_whitespace().nth(1).unwrap_or("").to_string();
            log(&format!("login: request {}", path.split('?').next().unwrap_or("")));
            if !path.starts_with("/callback") {
                let _ = sock.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n");
                continue;
            }
            let q = path.split_once('?').map(|x| x.1).unwrap_or("");
            let get = |k: &str| q.split('&').find_map(|kv| kv.strip_prefix(&format!("{k}=")).map(String::from));
            let ok = get("state").as_deref() == Some(state.as_str()) && get("code").is_some();
            log(&format!("login: callback state_ok={} has_code={} error={:?}", get("state").as_deref() == Some(state.as_str()), get("code").is_some(), get("error")));
            let html = if ok { "Giriş tamam. Bu sekmeyi kapatıp Mood'a dönebilirsiniz." } else { "Giriş başarısız. Mood'dan tekrar deneyin." };
            let body = format!("<!doctype html><meta charset=utf-8><body style=\"font-family:Segoe UI;background:#111;color:#eee;display:grid;place-items:center;height:100vh;margin:0\"><h2>{html}</h2>");
            let _ = sock.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes());
            if let Some(e) = get("error") {
                return Err(format!("Spotify girişi reddedildi: {e}"));
            }
            if ok {
                break get("code").unwrap();
            }
        };
        let resp = ureq::post("https://accounts.spotify.com/api/token")
            .timeout(Duration::from_secs(15))
            .send_form(&[("grant_type", "authorization_code"), ("code", &code), ("redirect_uri", REDIRECT), ("client_id", &client_id()), ("code_verifier", &verifier)])
            .map_err(|e| format!("token alınamadı: {e}"))?;
        let v: Value = resp.into_json().map_err(|e| e.to_string())?;
        self.token_from(&v, None).map(|_| ()).ok_or_else(|| "token yanıtı beklenmedik".into())
    }

    pub fn logout(&self) {
        *self.tok.lock().unwrap() = None;
        let _ = std::fs::remove_file(token_path());
        *self.store.lock().unwrap() = Store::default();
    }

    // ------------------------------------------------------------ library

    /// Write what the library pages show, so the next start (or a rate
    /// limit) still has it.
    fn save_library(&self) {
        let data = {
            let s = self.store.lock().unwrap();
            if s.user_id.is_empty() && s.playlists.is_empty() && s.liked.is_empty() {
                return;
            }
            let added = added_map().lock().map(|m| s.liked.iter().filter_map(|r| m.get(&r.uri).map(|t| (r.uri.clone(), json!(t)))).collect::<serde_json::Map<_, _>>()).unwrap_or_default();
            json!({
                "v": 1,
                "me": {"name": s.user_name, "id": s.user_id, "image": s.user_image, "followers": s.followers, "following_total": s.following_total},
                "playlists": s.playlists.iter().map(card_json).collect::<Vec<_>>(),
                "albums": s.albums.iter().map(card_json).collect::<Vec<_>>(),
                "artists": s.artists.iter().map(card_json).collect::<Vec<_>>(),
                "top_artists": s.top_artists.iter().map(card_json).collect::<Vec<_>>(),
                "liked": s.liked.iter().map(row_json).collect::<Vec<_>>(),
                "liked_total": s.liked_total,
                "added": added,
            })
            .to_string()
        };
        let p = crate::soloist::data_dir().join("library_cache.json");
        let tmp = p.with_extension("tmp");
        if std::fs::write(&tmp, data).is_ok() {
            let _ = std::fs::rename(&tmp, &p);
        }
    }

    /// Fill the store from the disk cache (start-up, before the network).
    fn load_library_cache(&self) -> bool {
        let Some(v) = std::fs::read_to_string(crate::soloist::data_dir().join("library_cache.json")).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()) else {
            return false;
        };
        let cards = |k: &str| v[k].as_array().map(|a| a.iter().filter_map(card_from).collect::<Vec<_>>()).unwrap_or_default();
        let liked: Vec<TrackRow> = v["liked"].as_array().map(|a| a.iter().filter_map(row_from).collect()).unwrap_or_default();
        if let (Some(o), Ok(mut m)) = (v["added"].as_object(), added_map().lock()) {
            for (u, t) in o {
                if let Some(t) = t.as_i64() {
                    m.insert(u.clone(), t);
                }
            }
        }
        let mut s = self.store.lock().unwrap();
        let me = &v["me"];
        s.user_name = me["name"].as_str().unwrap_or("").to_string();
        s.user_id = me["id"].as_str().unwrap_or("").to_string();
        s.user_image = me["image"].as_str().unwrap_or("").to_string();
        s.followers = me["followers"].as_u64().unwrap_or(0);
        s.following_total = me["following_total"].as_u64().unwrap_or(0);
        s.playlists = cards("playlists");
        s.playlists_loaded = !s.playlists.is_empty();
        s.albums = cards("albums");
        s.artists = cards("artists");
        s.top_artists = cards("top_artists");
        s.liked_total = v["liked_total"].as_u64().map_or(liked.len(), |n| n as usize);
        s.liked_set = liked.iter().map(|r| r.uri.clone()).collect();
        s.liked = liked;
        true
    }

    pub fn load_basics(self: &Arc<Self>) {
        if self.store.lock().unwrap().playlists.is_empty() && self.load_library_cache() {
            self.ctx.request_repaint();
        }
        self.spawn(|api| {
            if let Ok(me) = api.get("/me") {
                let mut s = api.store.lock().unwrap();
                s.user_name = me["display_name"].as_str().unwrap_or("").to_string();
                s.user_id = me["id"].as_str().unwrap_or("").to_string();
                s.user_image = best_image(&me["images"], 300);
                s.followers = me["followers"]["total"].as_u64().unwrap_or(0);
            }
            api.load_playlists();
            api.save_library();
        });
        self.spawn(|api| api.load_liked());
        self.spawn(|api| {
            api.load_recent();
            match api.get("/me/top/artists?limit=12&time_range=medium_term") {
                Ok(v) => {
                    let c: Vec<Card> = v["items"].as_array().map(|a| a.iter().filter_map(|x| card_of(x, Kind::Artist, "")).collect()).unwrap_or_default();
                    api.store.lock().unwrap().top_artists = c;
                }
                Err(e) => api.set_err("top", e),
            }
            match api.get("/me/albums?limit=50") {
                Ok(v) => {
                    let c: Vec<Card> = v["items"].as_array().map(|a| a.iter().filter_map(|x| card_of(&x["album"], Kind::Album, "")).collect()).unwrap_or_default();
                    api.store.lock().unwrap().albums = c;
                }
                Err(e) => api.set_err("albums", e),
            }
            match api.get("/me/following?type=artist&limit=50") {
                Ok(v) => {
                    let c: Vec<Card> = v["artists"]["items"].as_array().map(|a| a.iter().filter_map(|x| card_of(x, Kind::Artist, "")).collect()).unwrap_or_default();
                    let mut s = api.store.lock().unwrap();
                    s.following_total = v["artists"]["total"].as_u64().unwrap_or(c.len() as u64);
                    s.artists = c;
                }
                Err(e) => api.set_err("artists", e),
            }
            api.save_library();
        });
    }

    /// Profile page data: this month's top artists and tracks.
    pub fn load_profile(self: &Arc<Self>) {
        {
            let mut s = self.store.lock().unwrap();
            if s.profile_loading || !s.top_tracks_month.is_empty() {
                return;
            }
            s.profile_loading = true;
        }
        self.spawn(|api| {
            if let Ok(v) = api.get("/me/top/artists?limit=10&time_range=short_term") {
                let c: Vec<Card> = v["items"].as_array().map(|a| a.iter().filter_map(|x| card_of(x, Kind::Artist, "")).collect()).unwrap_or_default();
                api.store.lock().unwrap().top_artists_month = c;
            }
            if let Ok(v) = api.get("/me/top/tracks?limit=10&time_range=short_term&market=from_token") {
                let rows: Vec<TrackRow> = v["items"].as_array().map(|a| a.iter().filter_map(track_of).collect()).unwrap_or_default();
                api.store.lock().unwrap().top_tracks_month = rows;
            }
            api.store.lock().unwrap().profile_loading = false;
            api.ctx.request_repaint();
        });
    }

    pub fn load_playlists(&self) {
        let me = self.store.lock().unwrap().user_id.clone();
        let mut out = Vec::new();
        let mut url = "/me/playlists?limit=50".to_string();
        let cached = !self.store.lock().unwrap().playlists.is_empty();
        loop {
            match self.get(&url) {
                Ok(v) => {
                    out.extend(v["items"].as_array().into_iter().flatten().filter_map(|x| card_of(x, Kind::Playlist, &me)));
                    let more = v["next"].as_str().is_some() && out.len() < 1000;
                    if !cached || !more {
                        let mut s = self.store.lock().unwrap();
                        s.playlists = out.clone();
                    }
                    self.ctx.request_repaint();
                    match v["next"].as_str() {
                        Some(n) if out.len() < 1000 => url = n.to_string(),
                        _ => break,
                    }
                }
                Err(e) => {
                    if !cached {
                        self.set_err("playlists", e);
                    }
                    break;
                }
            }
        }
        self.store.lock().unwrap().playlists_loaded = true;
    }

    fn load_liked(&self) {
        let cached = {
            let mut s = self.store.lock().unwrap();
            s.liked_loading = true;
            (s.liked_total, s.liked.iter().take(50).map(|r| r.uri.clone()).collect::<Vec<_>>())
        };
        let mut url = "/me/tracks?limit=50&market=from_token".to_string();
        let mut first = true;
        loop {
            match self.get(&url) {
                Ok(v) => {
                    let rows: Vec<TrackRow> = v["items"].as_array().map(|a| a.iter().inspect(|i| note_item(i)).filter_map(|i| track_of(&i["track"])).collect()).unwrap_or_default();
                    let total = v["total"].as_u64().unwrap_or(0) as usize;
                    if first {
                        first = false;
                        if !cached.1.is_empty() && total == cached.0 && rows.iter().map(|r| &r.uri).eq(cached.1.iter()) {
                            // unchanged since the cache: no need to page through it all
                            break;
                        }
                        let mut s = self.store.lock().unwrap();
                        s.liked.clear();
                        s.liked_set.clear();
                    }
                    {
                        let mut s = self.store.lock().unwrap();
                        s.liked_total = total;
                        s.liked_set.extend(rows.iter().map(|r| r.uri.clone()));
                        s.liked.extend(rows);
                    }
                    self.ctx.request_repaint();
                    match v["next"].as_str() {
                        Some(n) if self.store.lock().unwrap().liked.len() < 10_000 => url = n.to_string(),
                        _ => break,
                    }
                }
                Err(e) => {
                    if cached.1.is_empty() {
                        self.set_err("liked", e);
                    }
                    break;
                }
            }
        }
        self.store.lock().unwrap().liked_loading = false;
        self.save_library();
    }

    // ------------------------------------------------------------ pages

    pub fn open(self: &Arc<Self>, kind: Kind, id: &str) {
        let key = format!("{kind:?}:{id}");
        {
            let mut s = self.store.lock().unwrap();
            if s.pages.contains_key(&key) {
                return;
            }
            s.pages.insert(key.clone(), Page { kind, loading: true, ..Default::default() });
        }
        let id = id.to_string();
        self.spawn(move |api| {
            let page = match kind {
                Kind::Playlist => api.playlist_page(&id),
                Kind::Album => api.album_page(&id),
                Kind::Artist => api.artist_page(&id),
            };
            let mut s = api.store.lock().unwrap();
            match page {
                Ok(p) => {
                    s.pages.insert(key, p);
                }
                Err(e) => {
                    s.pages.insert(key, Page { kind, note: e, ..Default::default() });
                }
            }
        });
    }

    fn playlist_page(&self, id: &str) -> Result<Page, String> {
        let me = self.store.lock().unwrap().user_id.clone();
        let v = self.get(&format!("/playlists/{id}?fields=name,uri,images,owner(id,display_name),description,collaborative,followers(total)"))?;
        let owned = v["owner"]["id"].as_str() == Some(me.as_str()) || v["collaborative"].as_bool() == Some(true);
        let mut p = Page {
            kind: Kind::Playlist,
            title: v["name"].as_str().unwrap_or("").to_string(),
            sub: v["owner"]["display_name"].as_str().unwrap_or("").to_string(),
            image: best_image(&v["images"], 300),
            uri: v["uri"].as_str().unwrap_or("").to_string(),
            ..Default::default()
        };
        // Development Mode only returns items for playlists the user owns or collaborates on
        let mut url = format!("/playlists/{id}/items?limit=100&market=from_token");
        loop {
            match self.get(&url) {
                Ok(v) => {
                    p.tracks.extend(v["items"].as_array().into_iter().flatten().filter_map(|i| track_of(if i["track"].is_object() { &i["track"] } else { &i["item"] })));
                    match v["next"].as_str() {
                        Some(n) if p.tracks.len() < 5000 => url = n.to_string(),
                        _ => break,
                    }
                }
                Err(e) => {
                    if p.tracks.is_empty() {
                        p.note = if owned { e } else { "Spotify, başkalarının oluşturduğu listelerin şarkılarını geliştirici uygulamalarına göstermiyor. Listeyi yine de çalabilirsiniz.".into() };
                    }
                    break;
                }
            }
        }
        Ok(p)
    }

    fn album_page(&self, id: &str) -> Result<Page, String> {
        let v = self.get(&format!("/albums/{id}?market=from_token"))?;
        let image = best_image(&v["images"], 300);
        let small = best_image(&v["images"], 64);
        let artists: Vec<(String, String)> = v["artists"].as_array().map(|a| a.iter().map(|x| (x["name"].as_str().unwrap_or("").to_string(), x["id"].as_str().unwrap_or("").to_string())).collect()).unwrap_or_default();
        let tracks = v["tracks"]["items"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|t| {
                        let mut r = track_of(t)?;
                        r.album = v["name"].as_str().unwrap_or("").to_string();
                        r.album_id = id.to_string();
                        r.image = small.clone();
                        r.image_large = image.clone();
                        Some(r)
                    })
                    .collect()
            })
            .unwrap_or_default();
        Ok(Page {
            kind: Kind::Album,
            title: v["name"].as_str().unwrap_or("").to_string(),
            sub: format!("{} · {}", artists.iter().map(|a| a.0.as_str()).collect::<Vec<_>>().join(", "), v["release_date"].as_str().unwrap_or("").get(..4).unwrap_or("")),
            image,
            uri: v["uri"].as_str().unwrap_or("").to_string(),
            tracks,
            ..Default::default()
        })
    }

    fn artist_page(&self, id: &str) -> Result<Page, String> {
        let v = self.get(&format!("/artists/{id}"))?;
        let mut p = Page {
            kind: Kind::Artist,
            title: v["name"].as_str().unwrap_or("").to_string(),
            sub: String::new(),
            image: best_image(&v["images"], 300),
            uri: v["uri"].as_str().unwrap_or("").to_string(),
            ..Default::default()
        };
        // popular tracks: /artists/{id}/top-tracks is closed for this app; the
        // search ranks an artist's tracks by popularity
        let name = p.title.clone();
        if let Ok(s) = self.get(&format!("/search?type=track&limit=10&market=from_token&q={}", enc(&format!("artist:\"{name}\"")))) {
            p.tracks = s["tracks"]["items"].as_array().map(|a| a.iter().filter_map(track_of).filter(|t| t.artists.iter().any(|x| x.1 == id)).collect()).unwrap_or_default();
        }
        // this endpoint now allows at most 10 per page: follow `next` a few pages
        let mut url = format!("/artists/{id}/albums?include_groups=album,single,compilation&limit=10");
        for _ in 0..6 {
            match self.get(&url) {
                Ok(a) => {
                    p.cards.extend(a["items"].as_array().map(|x| x.iter().filter_map(|al| card_of(al, Kind::Album, "")).collect::<Vec<_>>()).unwrap_or_default());
                    match a["next"].as_str() {
                        Some(n) => url = n.to_string(),
                        None => break,
                    }
                }
                Err(e) => {
                    if p.cards.is_empty() {
                        p.note = e;
                    }
                    break;
                }
            }
        }
        let singles = p.cards.len();
        p.sub = if singles > 0 { format!("{singles} albüm ve single") } else { String::new() };
        Ok(p)
    }

    pub fn search(self: &Arc<Self>, q: String) {
        if q.trim().is_empty() {
            return;
        }
        self.store.lock().unwrap().search_loading = true;
        self.spawn(move |api| {
            let r = api.get(&format!("/search?q={}&type=track,artist,album,playlist&limit=10&market=from_token", enc(&q)));
            let mut s = api.store.lock().unwrap();
            s.search_loading = false;
            match r {
                Ok(v) => {
                    let me = s.user_id.clone();
                    let list = |k: &str, kind: Kind| -> Vec<Card> { v[k]["items"].as_array().map(|a| a.iter().filter(|x| !x.is_null()).filter_map(|x| card_of(x, kind, &me)).collect()).unwrap_or_default() };
                    let res = SearchRes {
                        tracks: v["tracks"]["items"].as_array().map(|a| a.iter().filter_map(track_of).collect()).unwrap_or_default(),
                        artists: list("artists", Kind::Artist),
                        albums: list("albums", Kind::Album),
                        playlists: list("playlists", Kind::Playlist),
                    };
                    s.search = Some((q, res));
                    s.errors.remove("search");
                }
                Err(e) => {
                    s.errors.insert("search".into(), e);
                }
            }
        });
    }

    // ------------------------------------------------------------ playback (targets Soloist)

    fn device(&self) -> Result<String, String> {
        if let Some(d) = self.store.lock().unwrap().device_id.clone() {
            return Ok(d);
        }
        let v = self.get("/me/player/devices")?;
        let id = v["devices"]
            .as_array()
            .and_then(|a| a.iter().find(|d| d["name"].as_str() == Some(crate::soloist::device_name())))
            .and_then(|d| d["id"].as_str())
            .map(String::from)
            .ok_or("“Burak PC” cihazı Spotify'da görünmüyor (Soloist çalışıyor mu?)")?;
        self.store.lock().unwrap().device_id = Some(id.clone());
        Ok(id)
    }

    pub fn toast(&self, msg: String) {
        self.store.lock().unwrap().toast = msg;
        self.ctx.request_repaint();
    }

    /// Play a context (playlist/album/artist/liked songs) on Soloist, optionally from a track.
    pub fn play_context(self: &Arc<Self>, context_uri: String, offset_uri: Option<String>) {
        self.spawn(move |api| {
            let r = api.device().and_then(|dev| {
                let mut body = json!({"context_uri": context_uri});
                if let Some(o) = offset_uri {
                    body["offset"] = json!({"uri": o});
                }
                api.call("PUT", &format!("/me/player/play?device_id={dev}"), Some(body)).map(|_| ())
            });
            if let Err(e) = r {
                api.store.lock().unwrap().device_id = None;
                api.toast(format!("Çalınamadı: {e}"));
            }
        });
    }

    /// Recently played songs (newest first, no repeats).
    pub fn load_recent(&self) {
        match self.get("/me/player/recently-played?limit=40") {
            Ok(v) => {
                let mut seen = std::collections::HashSet::new();
                let (mut rows, mut at) = (Vec::new(), Vec::new());
                for i in v["items"].as_array().map(|a| a.as_slice()).unwrap_or_default() {
                    if let Some(t) = track_of(&i["track"]).filter(|t| seen.insert(t.uri.clone())) {
                        rows.push(t);
                        at.push(i["played_at"].as_str().and_then(parse_iso).map(|s| s * 1000).unwrap_or(0));
                    }
                }
                let mut s = self.store.lock().unwrap();
                s.recent = rows;
                s.recent_at = at;
            }
            Err(e) => self.set_err("recent", e),
        }
    }

    /// Refresh the recent list in the background, at most once a minute.
    pub fn refresh_recent(self: &Arc<Self>) {
        static LAST: Mutex<Option<std::time::Instant>> = Mutex::new(None);
        {
            let mut g = LAST.lock().unwrap();
            if g.is_some_and(|t| t.elapsed() < std::time::Duration::from_secs(60)) {
                return;
            }
            *g = Some(std::time::Instant::now());
        }
        let api = self.clone();
        std::thread::spawn(move || {
            api.load_recent();
            api.ctx.request_repaint();
        });
    }

    /// Play loose tracks (search results, recent) as an ad-hoc list.
    pub fn play_uris(self: &Arc<Self>, uris: Vec<String>, start: usize) {
        self.spawn(move |api| {
            let r = api.device().and_then(|dev| {
                let body = json!({"uris": uris, "offset": {"position": start}});
                api.call("PUT", &format!("/me/player/play?device_id={dev}"), Some(body)).map(|_| ())
            });
            if let Err(e) = r {
                api.store.lock().unwrap().device_id = None;
                api.toast(format!("Çalınamadı: {e}"));
            }
        });
    }

    // ------------------------------------------------------------ library edits

    /// Heart a track (or un-heart). Updates the local state first.
    pub fn set_liked(self: &Arc<Self>, row: TrackRow, liked: bool) {
        {
            let mut s = self.store.lock().unwrap();
            if liked {
                s.liked_set.insert(row.uri.clone());
                if !s.liked.iter().any(|r| r.uri == row.uri) {
                    s.liked.insert(0, row.clone());
                    s.liked_total += 1;
                }
            } else {
                s.liked_set.remove(&row.uri);
                let before = s.liked.len();
                s.liked.retain(|r| r.uri != row.uri);
                if s.liked.len() < before {
                    s.liked_total = s.liked_total.saturating_sub(1);
                }
            }
        }
        let uri = row.uri.clone();
        self.spawn(move |api| {
            let r = api.call(if liked { "PUT" } else { "DELETE" }, &format!("/me/library?uris={}", enc(&uri)), None);
            if let Err(e) = r {
                api.toast(format!("Beğeni kaydedilemedi: {e}"));
            } else {
                api.toast(if liked { "Beğenilen Şarkılar'a eklendi".into() } else { "Beğenilen Şarkılar'dan çıkarıldı".into() });
            }
        });
    }

    /// Save/follow (or remove) an album, artist, playlist or show.
    pub fn set_saved(self: &Arc<Self>, uri: String, saved: bool) {
        self.store.lock().unwrap().saved.insert(uri.clone(), saved);
        self.spawn(move |api| {
            let r = api.call(if saved { "PUT" } else { "DELETE" }, &format!("/me/library?uris={}", enc(&uri)), None);
            match r {
                Ok(_) => {
                    api.toast(if saved { "Kütüphanene eklendi".into() } else { "Kütüphaneden çıkarıldı".into() });
                    api.load_playlists_again();
                }
                Err(e) => {
                    api.store.lock().unwrap().saved.insert(uri.clone(), !saved);
                    api.toast(format!("Kaydedilemedi: {e}"));
                }
            }
        });
    }

    /// Ask once whether an album/artist/playlist is in the library.
    pub fn check_saved(self: &Arc<Self>, uri: String) {
        {
            let mut s = self.store.lock().unwrap();
            if s.saved.contains_key(&uri) {
                return;
            }
            s.saved.insert(uri.clone(), false);
        }
        self.spawn(move |api| {
            if let Ok(v) = api.get(&format!("/me/library/contains?uris={}", enc(&uri))) {
                let b = v.as_array().and_then(|a| a.first()).and_then(|x| x.as_bool()).unwrap_or(false);
                api.store.lock().unwrap().saved.insert(uri, b);
            }
        });
    }

    fn load_playlists_again(&self) {
        self.load_playlists();
    }

    pub fn add_to_playlist(self: &Arc<Self>, playlist_id: String, name: String, uri: String) {
        self.spawn(move |api| match api.call("POST", &format!("/playlists/{playlist_id}/items"), Some(json!({"uris": [uri]}))) {
            Ok(_) => {
                api.store.lock().unwrap().pages.remove(&format!("{:?}:{playlist_id}", Kind::Playlist));
                api.toast(format!("“{name}” listesine eklendi"));
            }
            Err(e) => api.toast(format!("Eklenemedi: {e}")),
        });
    }

    pub fn remove_from_playlist(self: &Arc<Self>, playlist_id: String, uri: String) {
        let key = format!("{:?}:{playlist_id}", Kind::Playlist);
        if let Some(p) = self.store.lock().unwrap().pages.get_mut(&key) {
            p.tracks.retain(|t| t.uri != uri);
        }
        self.spawn(move |api| {
            if let Err(e) = api.call("DELETE", &format!("/playlists/{playlist_id}/items"), Some(json!({"tracks": [{"uri": uri}]}))) {
                api.toast(format!("Çıkarılamadı: {e}"));
                api.store.lock().unwrap().pages.remove(&key);
            } else {
                api.toast("Listeden çıkarıldı".into());
            }
        });
    }

    pub fn create_playlist(self: &Arc<Self>, name: String) {
        self.spawn(move |api| match api.call("POST", "/me/playlists", Some(json!({"name": name, "public": false}))) {
            Ok(_) => {
                api.toast(format!("“{name}” oluşturuldu"));
                api.load_playlists();
            }
            Err(e) => api.toast(format!("Liste oluşturulamadı: {e}")),
        });
    }

    /// Track metadata for a bare URI (queue items Soloist has not decorated yet).
    /// Returns the cached row; the first call starts a background fetch.
    pub fn track_meta(self: &Arc<Self>, uri: &str) -> Option<TrackRow> {
        let id = uri.strip_prefix("spotify:track:")?.to_string();
        {
            let mut c = meta_cache().lock().ok()?;
            match c.get(uri) {
                Some(v) => return v.clone(),
                None => {
                    c.insert(uri.to_string(), None);
                }
            }
        }
        let uri = uri.to_string();
        self.spawn(move |api| {
            if let Ok(v) = api.get(&format!("/tracks/{id}?market=from_token")) {
                if let Some(r) = track_of(&v) {
                    meta_cache().lock().unwrap().insert(uri, Some(r));
                    api.ctx.request_repaint();
                }
            }
        });
        None
    }

    /// All track URIs of a playlist / album / liked songs (capped).
    pub fn track_uris(&self, kind: Kind, id: &str) -> Result<Vec<String>, String> {
        if id == "__liked" {
            return Ok(self.store.lock().unwrap().liked.iter().map(|t| t.uri.clone()).collect());
        }
        let mut url = match kind {
            Kind::Album => format!("/albums/{id}/tracks?limit=10&market=from_token"),
            _ => format!("/playlists/{id}/items?limit=100&market=from_token"),
        };
        let mut out = Vec::new();
        for _ in 0..30 {
            let v = self.get(&url)?;
            for it in v["items"].as_array().into_iter().flatten() {
                let t = if it["track"].is_object() { &it["track"] } else if it["item"].is_object() { &it["item"] } else { it };
                if let Some(r) = track_of(t) {
                    if !is_unplayable(&r.uri) {
                        out.push(r.uri);
                    }
                }
            }
            match v["next"].as_str() {
                Some(n) if out.len() < 1000 => url = n.to_string(),
                _ => break,
            }
        }
        Ok(out)
    }

    /// Add every track of one list to an own playlist (100 per request).
    pub fn copy_into(self: &Arc<Self>, kind: Kind, src: String, dst: String, dst_name: String) {
        self.spawn(move |api| {
            let uris = match api.track_uris(kind, &src) {
                Ok(u) => u,
                Err(e) => return api.toast(format!("Şarkılar alınamadı: {e}")),
            };
            for chunk in uris.chunks(100) {
                if let Err(e) = api.call("POST", &format!("/playlists/{dst}/items"), Some(json!({"uris": chunk}))) {
                    return api.toast(format!("Eklenemedi: {e}"));
                }
            }
            api.store.lock().unwrap().pages.remove(&format!("{:?}:{dst}", Kind::Playlist));
            api.toast(format!("{} şarkı “{dst_name}” listesine eklendi", uris.len()));
        });
    }

    pub fn set_public(self: &Arc<Self>, id: String, public: bool) {
        self.spawn(move |api| match api.call("PUT", &format!("/playlists/{id}"), Some(json!({"public": public}))) {
            Ok(_) => {
                api.toast(if public { "Liste artık profilinde herkese açık".into() } else { "Liste gizlendi".into() });
                api.load_playlists();
            }
            Err(e) => api.toast(format!("Değiştirilemedi: {e}")),
        });
    }

    pub fn update_details(self: &Arc<Self>, id: String, name: String, desc: String) {
        self.spawn(move |api| {
            let mut body = json!({"name": name});
            if !desc.trim().is_empty() {
                body["description"] = json!(desc.trim());
            }
            match api.call("PUT", &format!("/playlists/{id}"), Some(body)) {
                Ok(_) => {
                    api.store.lock().unwrap().pages.remove(&format!("{:?}:{id}", Kind::Playlist));
                    api.toast("Liste ayrıntıları güncellendi".into());
                    api.load_playlists();
                }
                Err(e) => api.toast(format!("Güncellenemedi: {e}")),
            }
        });
    }

    pub fn rename_playlist(self: &Arc<Self>, id: String, name: String) {
        self.spawn(move |api| match api.call("PUT", &format!("/playlists/{id}"), Some(json!({"name": name}))) {
            Ok(_) => {
                api.store.lock().unwrap().pages.remove(&format!("{:?}:{id}", Kind::Playlist));
                api.toast("Liste adı değişti".into());
                api.load_playlists();
            }
            Err(e) => api.toast(format!("Ad değiştirilemedi: {e}")),
        });
    }

    /// Spotify "deletes" a playlist by unfollowing it.
    pub fn delete_playlist(self: &Arc<Self>, id: String) {
        self.spawn(move |api| match api.call("DELETE", &format!("/me/library?uris={}", enc(&format!("spotify:playlist:{id}"))), None) {
            Ok(_) => {
                api.toast("Liste kütüphaneden kaldırıldı".into());
                api.load_playlists();
            }
            Err(e) => api.toast(format!("Silinemedi: {e}")),
        });
    }

    /// Move one track inside an own playlist (local first, then the API).
    pub fn reorder(self: &Arc<Self>, playlist_id: String, from: usize, to: usize) {
        let key = format!("{:?}:{playlist_id}", Kind::Playlist);
        {
            let mut s = self.store.lock().unwrap();
            if let Some(p) = s.pages.get_mut(&key) {
                if from < p.tracks.len() && to <= p.tracks.len() {
                    let t = p.tracks.remove(from);
                    let at = if to > from { to - 1 } else { to };
                    p.tracks.insert(at.min(p.tracks.len()), t);
                }
            }
        }
        self.spawn(move |api| {
            if let Err(e) = api.call("PUT", &format!("/playlists/{playlist_id}/items"), Some(json!({"range_start": from, "insert_before": to, "range_length": 1}))) {
                api.toast(format!("Sıra değiştirilemedi: {e}"));
                api.store.lock().unwrap().pages.remove(&key);
            }
        });
    }

    /// "Radio" substitute: the artist's top tracks, tracks from the same
    /// genres and from their recent releases, shuffled into one queue.
    pub fn artist_mix(self: &Arc<Self>, artist_id: String, name: String) {
        self.toast(format!("“{name}” karışımı hazırlanıyor…"));
        self.spawn(move |api| {
            let mut uris: Vec<String> = Vec::new();
            fn push(uris: &mut Vec<String>, v: &Value, path: &str) {
                if let Some(a) = v.pointer(path).and_then(|x| x.as_array()) {
                    for t in a {
                        if let Some(u) = t["uri"].as_str() {
                            if u.starts_with("spotify:track:") && !uris.iter().any(|x| x == u) {
                                uris.push(u.to_string());
                            }
                        }
                    }
                }
            }
            if let Ok(v) = api.get(&format!("/search?type=track&limit=10&market=from_token&q={}", enc(&format!("artist:\"{name}\"")))) {
                push(&mut uris, &v, "/tracks/items");
            }
            let top_n = uris.len();
            if let Ok(a) = api.get(&format!("/artists/{artist_id}")) {
                let genres: Vec<String> = a["genres"].as_array().map(|g| g.iter().filter_map(|x| x.as_str().map(String::from)).take(3).collect()).unwrap_or_default();
                for g in genres {
                    for off in [0, 10] {
                        if let Ok(v) = api.get(&format!("/search?type=track&limit=10&offset={off}&q={}", enc(&format!("genre:\"{g}\"")))) {
                            push(&mut uris, &v, "/tracks/items");
                        }
                    }
                }
            }
            if uris.len() < 25 {
                if let Ok(v) = api.get(&format!("/artists/{artist_id}/albums?include_groups=album,single&limit=6")) {
                    let ids: Vec<String> = v["items"].as_array().map(|a| a.iter().filter_map(|x| x["id"].as_str().map(String::from)).collect()).unwrap_or_default();
                    for id in ids {
                        if let Ok(t) = api.get(&format!("/albums/{id}/tracks?limit=8")) {
                            push(&mut uris, &t, "/items");
                        }
                    }
                }
            }
            if uris.is_empty() {
                api.toast("Karışım için şarkı bulunamadı".into());
                return;
            }
            // shuffle everything after a couple of the artist's own hits
            let mut seed = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(7) | 1;
            let mut rnd = |n: usize| {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                (seed % n as u64) as usize
            };
            let keep = top_n.min(2);
            let tail = &mut uris[keep..];
            for i in (1..tail.len()).rev() {
                let j = rnd(i + 1);
                tail.swap(i, j);
            }
            uris.truncate(80);
            api.toast(format!("“{name}” karışımı · {} şarkı", uris.len()));
            api.play_uris(uris, 0);
        });
    }

    pub fn load_devices(self: &Arc<Self>) {
        self.spawn(|api| match api.get("/me/player/devices") {
            Ok(v) => {
                let d = v["devices"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .map(|d| (d["id"].as_str().unwrap_or("").to_string(), d["name"].as_str().unwrap_or("").to_string(), d["type"].as_str().unwrap_or("").to_string(), d["is_active"].as_bool().unwrap_or(false)))
                            .filter(|d| !d.0.is_empty())
                            .collect()
                    })
                    .unwrap_or_default();
                api.store.lock().unwrap().devices = d;
            }
            Err(e) => api.toast(format!("Cihazlar alınamadı: {e}")),
        });
    }

    pub fn transfer_to(self: &Arc<Self>, device_id: String) {
        self.spawn(move |api| match api.call("PUT", "/me/player", Some(json!({"device_ids": [device_id], "play": true}))) {
            Ok(_) => api.toast("Çalma cihazı değişti".into()),
            Err(e) => api.toast(format!("Cihaz değiştirilemedi: {e}")),
        });
    }

    /// Take playback over to Soloist and keep playing.
    pub fn transfer_here(self: &Arc<Self>) {
        self.spawn(|api| {
            let r = api.device().and_then(|dev| api.call("PUT", "/me/player", Some(json!({"device_ids": [dev], "play": true}))).map(|_| ()));
            if let Err(e) = r {
                api.store.lock().unwrap().device_id = None;
                api.toast(format!("Cihaz değiştirilemedi: {e}"));
            }
        });
    }
}

#[cfg(test)]
mod cache_tests {
    use super::*;

    #[test]
    fn endpoint_keys_collapse_ids() {
        assert_eq!(endpoint_key("https://api.spotify.com/v1/me/tracks?limit=50&offset=100"), "/me/tracks");
        assert_eq!(endpoint_key("/artists/4Z8W4fKeB5YxbusRsdQVPb/albums?limit=10"), "/artists/*/albums");
        assert_eq!(endpoint_key("/me"), "/me");
    }

    #[test]
    fn card_and_row_roundtrip() {
        let c = Card { kind: Kind::Album, id: "x".into(), uri: "spotify:album:x".into(), name: "N".into(), sub: "S".into(), image: "i".into(), owned: true, public: Some(false) };
        let b = card_from(&card_json(&c)).unwrap();
        assert_eq!((b.kind, b.id, b.owned, b.public), (Kind::Album, "x".to_string(), true, Some(false)));
        let r = TrackRow { uri: "spotify:track:t".into(), name: "T".into(), artists: vec![("A".into(), "a1".into())], album: "Al".into(), album_id: "al".into(), image: "i".into(), image_large: "il".into(), duration_ms: 123 };
        let q = row_from(&row_json(&r)).unwrap();
        assert_eq!((q.uri, q.artists, q.duration_ms), (r.uri, r.artists, 123));
    }
}
