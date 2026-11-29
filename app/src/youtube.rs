//! YouTube Data API v3 client and `YouTubeSource`.
//!
//! Official API only (search.list, videos.list). No stream extraction, no
//! scraping; playback will go through the official IFrame player.
//! See docs/plan-katmanli-mimari.md, Aşama 3.
//!
//! Quota: the default daily quota is 10,000 units; search.list costs 100,
//! videos.list 1. A counter per (Pacific) day is kept in
//! %LOCALAPPDATA%\Muzik\youtube_quota.json and searches stop before the limit.
//! Search results are cached for 7 days in youtube_search_cache.json.
//!
//! The API key is sent in the `X-Goog-Api-Key` header (never in the URL) and
//! is never logged; error texts are passed through [`redact`] anyway.
#![allow(dead_code)]

use crate::source::{caps_of, Caps, EngineKind, Quality, Source, SourceKind, SourceStatus, Track, TrackId};
use serde_json::{json, Value};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

const API: &str = "https://www.googleapis.com/youtube/v3";

pub const DAILY_QUOTA: u32 = 10_000;
pub const COST_SEARCH: u32 = 100;
pub const COST_VIDEOS: u32 = 1;
/// Kept free for videos.list / key tests after the last allowed search.
const RESERVE: u32 = 200;
const CACHE_TTL_SECS: u64 = 7 * 24 * 3600;
const CACHE_MAX: usize = 400;
/// "Music" category; used for normal song searches.
const MUSIC_CATEGORY: &str = "10";

/// Error text when the daily quota is used up. The UI can test for it with
/// [`is_quota_error`].
pub const QUOTA_ERR: &str = "YouTube'un günlük arama sınırı doldu. Sınır her gün saat 11.00'de sıfırlanır.";

pub fn is_quota_error(e: &str) -> bool {
    e == QUOTA_ERR
}

// ------------------------------------------------------------------ video

/// One YouTube video as Mood needs it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct YtVideo {
    pub id: String,
    pub title: String,
    /// raw channel title, e.g. "Tarkan - Topic"
    pub channel: String,
    pub channel_id: String,
    pub duration_ms: u64,
    /// medium (320×180) thumbnail
    pub thumb: String,
    /// high (480×360) or better thumbnail
    pub thumb_large: String,
    /// false when the uploader disabled embedding (the IFrame player can't play it)
    pub embeddable: bool,
}

impl YtVideo {
    pub fn to_track(&self) -> Track {
        Track {
            id: TrackId { kind: SourceKind::YouTube, id: self.id.clone() },
            title: self.title.clone(),
            artists: vec![(clean_channel(&self.channel), self.channel_id.clone())],
            album: String::new(),
            album_id: String::new(),
            duration_ms: self.duration_ms,
            image: self.thumb.clone(),
            image_large: self.thumb_large.clone(),
            isrc: None,
            quality: Quality::Unknown,
            playable: self.embeddable,
        }
    }

    /// Input for `matcher::score` (keeps the raw channel for the "- Topic" bonus).
    pub fn candidate(&self) -> crate::matcher::Candidate {
        crate::matcher::Candidate {
            title: self.title.clone(),
            artists: vec![clean_channel(&self.channel)],
            duration_ms: self.duration_ms,
            isrc: None,
            channel: Some(self.channel.clone()),
        }
    }

    fn to_json(&self) -> Value {
        json!({"id": self.id, "title": self.title, "ch": self.channel, "chid": self.channel_id, "ms": self.duration_ms, "th": self.thumb, "thl": self.thumb_large, "emb": self.embeddable})
    }

    fn from_json(v: &Value) -> Option<YtVideo> {
        Some(YtVideo {
            id: v["id"].as_str()?.to_string(),
            title: v["title"].as_str().unwrap_or_default().to_string(),
            channel: v["ch"].as_str().unwrap_or_default().to_string(),
            channel_id: v["chid"].as_str().unwrap_or_default().to_string(),
            duration_ms: v["ms"].as_u64().unwrap_or(0),
            thumb: v["th"].as_str().unwrap_or_default().to_string(),
            thumb_large: v["thl"].as_str().unwrap_or_default().to_string(),
            embeddable: v["emb"].as_bool().unwrap_or(true),
        })
    }
}

/// "Tarkan - Topic" → "Tarkan".
pub fn clean_channel(s: &str) -> String {
    let t = s.trim();
    t.strip_suffix(" - Topic").or_else(|| t.strip_suffix(" - topic")).unwrap_or(t).trim().to_string()
}

/// ISO-8601 duration as used by videos.list ("PT3M45S", "PT1H2M", "P1DT2S",
/// "P0D" for live streams) → milliseconds.
pub fn parse_duration(s: &str) -> Option<u64> {
    let rest = s.strip_prefix('P')?;
    let mut total: u64 = 0;
    let mut num = String::new();
    let mut in_time = false;
    let mut any = false;
    for c in rest.chars() {
        match c {
            '0'..='9' | '.' => num.push(c),
            'T' if !in_time && num.is_empty() => in_time = true,
            'W' | 'D' | 'H' | 'M' | 'S' => {
                let n: f64 = num.parse().ok()?;
                num.clear();
                let secs = match (c, in_time) {
                    ('W', false) => 7.0 * 86400.0,
                    ('D', false) => 86400.0,
                    ('H', true) => 3600.0,
                    ('M', true) => 60.0,
                    ('S', true) => 1.0,
                    _ => return None, // months/years or misplaced unit
                };
                total += (n * secs * 1000.0).round() as u64;
                any = true;
            }
            _ => return None,
        }
    }
    (any && num.is_empty()).then_some(total)
}

fn thumb(sn: &Value, keys: &[&str]) -> String {
    keys.iter().find_map(|k| sn["thumbnails"][*k]["url"].as_str().filter(|u| !u.is_empty())).unwrap_or_default().to_string()
}

/// One item of a videos.list response.
fn parse_video(v: &Value) -> Option<YtVideo> {
    let id = v["id"].as_str()?.to_string();
    let sn = &v["snippet"];
    Some(YtVideo {
        id,
        title: sn["title"].as_str().unwrap_or_default().to_string(),
        channel: sn["channelTitle"].as_str().unwrap_or_default().to_string(),
        channel_id: sn["channelId"].as_str().unwrap_or_default().to_string(),
        duration_ms: v["contentDetails"]["duration"].as_str().and_then(parse_duration).unwrap_or(0),
        thumb: thumb(sn, &["medium", "high", "default"]),
        // sharpest first: the big cover is drawn at ~450 px
        thumb_large: thumb(sn, &["maxres", "standard", "high", "medium", "default"]),
        embeddable: v["status"]["embeddable"].as_bool().unwrap_or(true),
    })
}

/// Video ids of a search.list response, in order.
fn search_ids(v: &Value) -> Vec<String> {
    v["items"].as_array().map(|a| a.iter().filter_map(|i| i["id"]["videoId"].as_str().map(String::from)).collect()).unwrap_or_default()
}

/// Replace any occurrence of the key in `msg`.
pub fn redact(msg: &str, key: &str) -> String {
    let k = key.trim();
    if k.len() < 6 {
        msg.to_string()
    } else {
        msg.replace(k, "***")
    }
}

// ------------------------------------------------------------------ quota

fn data_dir() -> PathBuf {
    crate::soloist::data_dir()
}

fn now_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// Quota day number. Google resets at midnight Pacific time; we use UTC-8
/// all year, so during summer time our counter resets an hour late (safe side).
fn quota_day(secs: u64) -> u64 {
    secs.saturating_sub(8 * 3600) / 86400
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Quota {
    day: u64,
    used: u32,
}

impl Quota {
    fn load(p: &Path, today: u64) -> Quota {
        let v = std::fs::read_to_string(p).ok().and_then(|s| serde_json::from_str::<Value>(&s).ok()).unwrap_or(Value::Null);
        let q = Quota { day: v["day"].as_u64().unwrap_or(0), used: v["used"].as_u64().unwrap_or(0) as u32 };
        if q.day == today {
            q
        } else {
            Quota { day: today, used: 0 }
        }
    }
    fn save(&self, p: &Path) {
        if let Some(d) = p.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        let _ = std::fs::write(p, json!({"day": self.day, "used": self.used}).to_string());
    }
    fn can_search(&self) -> bool {
        self.used + COST_SEARCH + COST_VIDEOS <= DAILY_QUOTA - RESERVE
    }
    fn can_spend(&self, units: u32) -> bool {
        self.used + units <= DAILY_QUOTA
    }
}

static QUOTA_LOCK: Mutex<()> = Mutex::new(());

fn quota_path() -> PathBuf {
    data_dir().join("youtube_quota.json")
}

/// Units used today (as far as Mood knows; other apps on the same key also count).
pub fn quota_used() -> u32 {
    let _g = QUOTA_LOCK.lock().unwrap();
    Quota::load(&quota_path(), quota_day(now_secs())).used
}

/// Roughly how many searches are left today.
pub fn searches_left() -> u32 {
    let used = quota_used();
    (DAILY_QUOTA - RESERVE).saturating_sub(used) / (COST_SEARCH + COST_VIDEOS)
}

/// Reserve `units` before a request. Err when it would cross the limit.
fn charge(units: u32, search: bool) -> Result<(), String> {
    let _g = QUOTA_LOCK.lock().unwrap();
    let p = quota_path();
    let mut q = Quota::load(&p, quota_day(now_secs()));
    let ok = if search { q.can_search() } else { q.can_spend(units) };
    if !ok {
        return Err(QUOTA_ERR.into());
    }
    q.used += units;
    q.save(&p);
    Ok(())
}

/// Google said the quota is gone: believe it for the rest of the day.
fn mark_exhausted() {
    let _g = QUOTA_LOCK.lock().unwrap();
    let p = quota_path();
    let mut q = Quota::load(&p, quota_day(now_secs()));
    q.used = DAILY_QUOTA;
    q.save(&p);
}

// ------------------------------------------------------------------ cache

/// Cache key: Turkish-aware lowercase, single spaces. Diacritics are kept
/// (YouTube may rank "kış" and "kis" differently).
pub fn cache_key(q: &str, music_only: bool) -> String {
    let mut s = String::with_capacity(q.len());
    for c in q.chars() {
        match c {
            'İ' => s.push('i'),
            'I' => s.push('ı'),
            _ => s.extend(c.to_lowercase()),
        }
    }
    let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if music_only {
        s
    } else {
        format!("{s}\u{1}all")
    }
}

#[derive(Default)]
struct Cache {
    /// key → (saved at, requested limit, videos)
    map: Vec<(String, u64, usize, Vec<YtVideo>)>,
}

impl Cache {
    fn load(p: &Path) -> Cache {
        let v = std::fs::read_to_string(p).ok().and_then(|s| serde_json::from_str::<Value>(&s).ok()).unwrap_or(Value::Null);
        let map = v["entries"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|e| {
                        let vids = e["v"].as_array()?.iter().filter_map(YtVideo::from_json).collect();
                        Some((e["k"].as_str()?.to_string(), e["t"].as_u64()?, e["n"].as_u64().unwrap_or(0) as usize, vids))
                    })
                    .collect()
            })
            .unwrap_or_default();
        Cache { map }
    }
    fn save(&self, p: &Path) {
        let entries: Vec<Value> = self.map.iter().map(|(k, t, n, v)| json!({"k": k, "t": t, "n": n, "v": v.iter().map(|x| x.to_json()).collect::<Vec<_>>()})).collect();
        if let Some(d) = p.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        let _ = std::fs::write(p, json!({"entries": entries}).to_string());
    }
    fn get(&self, key: &str, limit: usize, now: u64) -> Option<Vec<YtVideo>> {
        let (_, t, n, v) = self.map.iter().find(|e| e.0 == key)?;
        // a cached short list can't answer a request for more, unless that
        // was everything YouTube had
        let enough = *n >= limit || v.len() < *n;
        (now.saturating_sub(*t) < CACHE_TTL_SECS && enough).then(|| v.iter().take(limit).cloned().collect())
    }
    fn put(&mut self, key: String, limit: usize, now: u64, vids: Vec<YtVideo>) {
        self.map.retain(|e| e.0 != key && now.saturating_sub(e.1) < CACHE_TTL_SECS);
        self.map.push((key, now, limit, vids));
        if self.map.len() > CACHE_MAX {
            self.map.sort_by_key(|e| std::cmp::Reverse(e.1));
            self.map.truncate(CACHE_MAX);
        }
    }
}

static CACHE: Mutex<Option<Cache>> = Mutex::new(None);

fn cache_path() -> PathBuf {
    data_dir().join("youtube_search_cache.json")
}

fn cache_get(key: &str, limit: usize) -> Option<Vec<YtVideo>> {
    let mut g = CACHE.lock().unwrap();
    g.get_or_insert_with(|| Cache::load(&cache_path())).get(key, limit, now_secs())
}

fn cache_put(key: String, limit: usize, vids: Vec<YtVideo>) {
    let mut g = CACHE.lock().unwrap();
    let c = g.get_or_insert_with(|| Cache::load(&cache_path()));
    c.put(key, limit, now_secs(), vids);
    c.save(&cache_path());
}

// ------------------------------------------------------------------ http

fn log(msg: &str) {
    crate::webapi::log(msg);
}

/// Turn an API error body into a short Turkish message.
fn api_error(code: u16, body: &Value) -> String {
    let reason = body["error"]["errors"][0]["reason"].as_str().or_else(|| body["error"]["details"][0]["reason"].as_str()).unwrap_or_default();
    let text = body.to_string();
    if matches!(reason, "quotaExceeded" | "dailyLimitExceeded") {
        return QUOTA_ERR.into();
    }
    if reason == "keyInvalid" || text.contains("API_KEY_INVALID") || text.contains("API key not valid") {
        return "YouTube API anahtarı geçersiz.".into();
    }
    if reason == "accessNotConfigured" || text.contains("SERVICE_DISABLED") {
        return "Bu anahtarın projesinde YouTube Data API v3 açık değil.".into();
    }
    if reason == "ipRefererBlocked" || text.contains("API_KEY_HTTP_REFERRER_BLOCKED") || text.contains("API_KEY_IP_ADDRESS_BLOCKED") || text.contains("API_KEY_SERVICE_BLOCKED") {
        return "Anahtarın kısıtlamaları bu kullanıma izin vermiyor.".into();
    }
    if code == 429 || reason == "rateLimitExceeded" || reason == "userRateLimitExceeded" {
        return "YouTube çok fazla istek aldı, biraz sonra tekrar dene.".into();
    }
    let r = if reason.is_empty() { String::new() } else { format!(": {reason}") };
    match code {
        403 => format!("YouTube erişimi reddetti (403{r})."),
        404 => "YouTube: bulunamadı (404).".into(),
        c => format!("YouTube hatası {c}{r}"),
    }
}

/// GET `{API}/{endpoint}?{query}` with the key in a header. `query` must
/// already be URL-encoded and must not contain the key.
fn get(key: &str, endpoint: &str, query: &str) -> Result<Value, String> {
    let url = format!("{API}/{endpoint}?{query}");
    let tries = 4;
    for attempt in 0..tries {
        let res = ureq::get(&url).timeout(Duration::from_secs(15)).set("X-Goog-Api-Key", key.trim()).set("Accept", "application/json").call();
        match res {
            Ok(r) => {
                let mut s = String::new();
                let _ = r.into_reader().take(8 << 20).read_to_string(&mut s);
                return serde_json::from_str(&s).map_err(|_| "YouTube yanıtı okunamadı".to_string());
            }
            Err(ureq::Error::Status(code, r)) if code >= 500 && attempt + 1 < tries => {
                drop(r);
                std::thread::sleep(Duration::from_millis(400 * (attempt as u64 + 1)));
            }
            Err(ureq::Error::Status(code, r)) => {
                let body = r.into_json::<Value>().unwrap_or(Value::Null);
                let e = api_error(code, &body);
                if is_quota_error(&e) {
                    mark_exhausted();
                }
                log(&format!("youtube {endpoint}: http {code}"));
                return Err(redact(&e, key));
            }
            Err(e) => {
                if attempt + 1 >= tries {
                    log(&redact(&format!("net error youtube {endpoint}: {e}"), key));
                    return Err(redact(&format!("Bağlantı hatası: {e}"), key));
                }
                std::thread::sleep(Duration::from_millis(250 * (attempt as u64 + 1)));
            }
        }
    }
    Err("YouTube yanıt vermedi".into())
}

/// videos.list for up to 50 ids (1 unit). Unknown / private ids are skipped;
/// the order of `ids` is kept.
pub fn videos(key: &str, ids: &[String]) -> Result<Vec<YtVideo>, String> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    for chunk in ids.chunks(50) {
        charge(COST_VIDEOS, false)?;
        let q = format!("part=snippet,contentDetails,status&maxResults=50&id={}", crate::webapi::enc(&chunk.join(",")));
        let v = get(key, "videos", &q)?;
        let got: Vec<YtVideo> = v["items"].as_array().map(|a| a.iter().filter_map(parse_video).collect()).unwrap_or_default();
        for id in chunk {
            if let Some(x) = got.iter().find(|g| &g.id == id) {
                out.push(x.clone());
            }
        }
    }
    Ok(out)
}

/// search.list (100 units) + videos.list for durations (1 unit).
/// `music_only` restricts to the Music category (normal song searches).
/// Results are cached on disk for 7 days.
pub fn search(key: &str, q: &str, limit: usize, music_only: bool) -> Result<Vec<YtVideo>, String> {
    let q = q.trim();
    if q.is_empty() {
        return Ok(Vec::new());
    }
    if key.trim().is_empty() {
        return Err("YouTube API anahtarı girilmemiş.".into());
    }
    let limit = limit.clamp(1, 50);
    let ck = cache_key(q, music_only);
    if let Some(v) = cache_get(&ck, limit) {
        return Ok(v);
    }
    charge(COST_SEARCH, true)?;
    let mut query = format!("part=snippet&type=video&maxResults={limit}&q={}", crate::webapi::enc(q));
    if music_only {
        query.push_str("&videoCategoryId=");
        query.push_str(MUSIC_CATEGORY);
    }
    let v = get(key, "search", &query)?;
    let ids = search_ids(&v);
    let vids = videos(key, &ids)?;
    cache_put(ck, limit, vids.clone());
    Ok(vids)
}

/// One cheap call (videos.list, 1 unit) to check that a key works.
pub fn test_key(key: &str) -> Result<(), String> {
    if key.trim().is_empty() {
        return Err("Anahtar boş.".into());
    }
    charge(COST_VIDEOS, false)?;
    // "Me at the zoo", the first YouTube video; part=id is enough
    let v = get(key, "videos", "part=id&id=jNQXAC9IVRw")?;
    if v["items"].is_array() {
        Ok(())
    } else {
        Err("YouTube beklenmeyen bir yanıt verdi.".into())
    }
}

/// Quick sanity check on the key's shape (Google API keys: "AIza" + 35 chars).
pub fn looks_like_key(s: &str) -> bool {
    let s = s.trim();
    s.len() == 39 && s.starts_with("AIza") && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

// ------------------------------------------------------------------ source

pub struct YouTubeSource {
    key: String,
    enabled: bool,
}

impl std::fmt::Debug for YouTubeSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("YouTubeSource").field("enabled", &self.enabled).field("has_key", &!self.key.is_empty()).finish()
    }
}

impl YouTubeSource {
    pub fn new(key: &str, enabled: bool) -> YouTubeSource {
        YouTubeSource { key: key.trim().to_string(), enabled }
    }

    pub fn from_settings(s: &crate::settings::Settings) -> YouTubeSource {
        YouTubeSource::new(&s.youtube_key, s.youtube_enabled)
    }

    /// Search returning the raw videos (with channel, for the matcher).
    pub fn search_videos(&self, q: &str, limit: usize, music_only: bool) -> Result<Vec<YtVideo>, String> {
        match self.status() {
            SourceStatus::Ready => search(&self.key, q, limit, music_only),
            SourceStatus::Disabled => Err("YouTube kapalı.".into()),
            SourceStatus::NeedsLogin => Err("YouTube API anahtarı girilmemiş.".into()),
            SourceStatus::Error(e) => Err(e),
        }
    }

    pub fn videos(&self, ids: &[String]) -> Result<Vec<YtVideo>, String> {
        videos(&self.key, ids)
    }
}

impl Source for YouTubeSource {
    fn kind(&self) -> SourceKind {
        SourceKind::YouTube
    }
    fn engine(&self) -> EngineKind {
        EngineKind::YouTubeEmbed
    }
    fn caps(&self) -> Caps {
        caps_of(SourceKind::YouTube)
    }
    fn status(&self) -> SourceStatus {
        if !self.enabled {
            SourceStatus::Disabled
        } else if self.key.is_empty() {
            SourceStatus::NeedsLogin
        } else if searches_left() == 0 {
            SourceStatus::Error(QUOTA_ERR.into())
        } else {
            SourceStatus::Ready
        }
    }
    fn search(&self, q: &str, limit: usize) -> Result<Vec<Track>, String> {
        Ok(self.search_videos(q, limit, true)?.iter().map(YtVideo::to_track).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations() {
        assert_eq!(parse_duration("PT3M45S"), Some(225_000));
        assert_eq!(parse_duration("PT45S"), Some(45_000));
        assert_eq!(parse_duration("PT4M"), Some(240_000));
        assert_eq!(parse_duration("PT1H2M3S"), Some(3_723_000));
        assert_eq!(parse_duration("PT1H"), Some(3_600_000));
        assert_eq!(parse_duration("P1DT2S"), Some(86_402_000));
        assert_eq!(parse_duration("P0D"), Some(0));
        assert_eq!(parse_duration("PT1.5S"), Some(1_500));
        assert_eq!(parse_duration(""), None);
        assert_eq!(parse_duration("PT"), None);
        assert_eq!(parse_duration("3M45S"), None);
        assert_eq!(parse_duration("PT3X"), None);
        assert_eq!(parse_duration("P1M"), None); // months: not used by YouTube
    }

    #[test]
    fn channel_cleanup() {
        assert_eq!(clean_channel("Tarkan - Topic"), "Tarkan");
        assert_eq!(clean_channel("Sezen Aksu"), "Sezen Aksu");
        assert_eq!(clean_channel(" Barış Manço - Topic "), "Barış Manço");
    }

    #[test]
    fn parse_videos_response() {
        let v: Value = serde_json::from_str(
            r#"{"items":[{"id":"abc123","snippet":{"title":"Şımarık","channelTitle":"Tarkan - Topic","channelId":"UC1",
            "thumbnails":{"default":{"url":"d"},"medium":{"url":"m"},"high":{"url":"h"}}},
            "contentDetails":{"duration":"PT3M56S"},"status":{"embeddable":false}}]}"#,
        )
        .unwrap();
        let x = parse_video(&v["items"][0]).unwrap();
        assert_eq!(x.duration_ms, 236_000);
        assert_eq!((x.thumb.as_str(), x.thumb_large.as_str()), ("m", "h"));
        assert!(!x.embeddable);
        let t = x.to_track();
        assert!(t.is(SourceKind::YouTube));
        assert_eq!(t.id.id, "abc123");
        assert_eq!(t.artists, vec![("Tarkan".to_string(), "UC1".to_string())]);
        assert_eq!(t.image_large, "h");
        assert!(!t.playable);
        // the matcher still sees the Topic channel
        assert_eq!(x.candidate().channel.as_deref(), Some("Tarkan - Topic"));
    }

    #[test]
    fn parse_search_ids() {
        let v: Value = serde_json::from_str(r#"{"items":[{"id":{"kind":"youtube#video","videoId":"a"}},{"id":{"kind":"youtube#channel","channelId":"c"}},{"id":{"videoId":"b"}}]}"#).unwrap();
        assert_eq!(search_ids(&v), vec!["a", "b"]);
    }

    #[test]
    fn video_json_roundtrip() {
        let x = YtVideo { id: "i".into(), title: "T".into(), channel: "C - Topic".into(), channel_id: "U".into(), duration_ms: 5, thumb: "m".into(), thumb_large: "h".into(), embeddable: false };
        assert_eq!(YtVideo::from_json(&x.to_json()).unwrap(), x);
    }

    #[test]
    fn quota_rules() {
        let mut q = Quota { day: 1, used: 0 };
        assert!(q.can_search());
        q.used = DAILY_QUOTA - RESERVE - COST_SEARCH - COST_VIDEOS;
        assert!(q.can_search());
        q.used += 1;
        assert!(!q.can_search());
        assert!(q.can_spend(COST_VIDEOS));
        q.used = DAILY_QUOTA;
        assert!(!q.can_spend(1));
    }

    #[test]
    fn quota_file_resets_on_new_day() {
        let dir = std::env::temp_dir().join(format!("mood-yt-test-{}", std::process::id()));
        let p = dir.join("q.json");
        Quota { day: 5, used: 700 }.save(&p);
        assert_eq!(Quota::load(&p, 5).used, 700);
        assert_eq!(Quota::load(&p, 6), Quota { day: 6, used: 0 });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn quota_day_is_pacific() {
        // 2026-11-29 07:59 UTC is still 28 Nov in California
        let t = 1_795_939_140; // 2026-11-29T07:59:00Z
        assert_eq!(quota_day(t), quota_day(t - 3600 * 7));
        assert_ne!(quota_day(t), quota_day(t + 120));
    }

    #[test]
    fn cache_keys() {
        assert_eq!(cache_key("  Tarkan   ŞIMARIK ", true), "tarkan şımarık");
        assert_eq!(cache_key("İstanbul", true), "istanbul");
        assert_ne!(cache_key("x", true), cache_key("x", false));
    }

    #[test]
    fn cache_ttl_and_limit() {
        let v = |id: &str| YtVideo { id: id.into(), ..Default::default() };
        let mut c = Cache::default();
        c.put("a".into(), 10, 1000, vec![v("1"), v("2"), v("3")]);
        // fewer results than asked: that was everything, so it serves any limit
        assert_eq!(c.get("a", 20, 1000).map(|x| x.len()), Some(3));
        assert_eq!(c.get("a", 2, 1000).map(|x| x.len()), Some(2));
        assert!(c.get("a", 2, 1000 + CACHE_TTL_SECS).is_none());
        c.put("b".into(), 2, 1000, vec![v("1"), v("2")]);
        assert!(c.get("b", 10, 1000).is_none());
        // roundtrip through disk
        let dir = std::env::temp_dir().join(format!("mood-yt-cache-{}", std::process::id()));
        let p = dir.join("c.json");
        c.save(&p);
        let d = Cache::load(&p);
        assert_eq!(d.get("a", 3, 1000).unwrap()[2].id, "3");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn errors_are_turkish_and_keyless() {
        let b: Value = serde_json::from_str(r#"{"error":{"code":403,"errors":[{"reason":"quotaExceeded"}]}}"#).unwrap();
        assert!(is_quota_error(&api_error(403, &b)));
        let b: Value = serde_json::from_str(r#"{"error":{"code":400,"message":"API key not valid. Please pass a valid API key.","errors":[{"reason":"badRequest"}],"details":[{"reason":"API_KEY_INVALID"}]}}"#).unwrap();
        assert_eq!(api_error(400, &b), "YouTube API anahtarı geçersiz.");
        let b: Value = serde_json::from_str(r#"{"error":{"errors":[{"reason":"accessNotConfigured"}]}}"#).unwrap();
        assert!(api_error(403, &b).contains("açık değil"));
        let key = concat!("AIza", "FAKE_TEST_KEY_000000000000000000000");
        assert_eq!(redact(&format!("https://x/?key={key}: dns"), key), "https://x/?key=***: dns");
        assert!(looks_like_key(key));
        assert!(!looks_like_key("spak_123"));
    }

    #[test]
    fn source_status() {
        assert_eq!(YouTubeSource::new("", true).status(), SourceStatus::NeedsLogin);
        assert_eq!(YouTubeSource::new("AIzaX", false).status(), SourceStatus::Disabled);
        assert!(YouTubeSource::new("", false).search("x", 5).is_err());
        assert!(!format!("{:?}", YouTubeSource::new("AIzaSECRETSECRET", true)).contains("SECRET"));
    }
}

/// Video id from a pasted YouTube link (watch, youtu.be, music.youtube.com,
/// shorts, embed, live). Plain words are never taken as ids.
pub fn video_id_from_url(q: &str) -> Option<String> {
    let q = q.trim();
    if !q.contains("youtu") {
        return None;
    }
    let cand = if let Some(i) = q.find("v=") {
        // only the `v=` parameter, not e.g. `list=…&v=` look-alikes inside other values
        let pre = &q[..i];
        if pre.ends_with('?') || pre.ends_with('&') { Some(&q[i + 2..]) } else { None }
    } else {
        None
    }
    .or_else(|| ["youtu.be/", "/shorts/", "/embed/", "/live/"].iter().find_map(|m| q.find(m).map(|i| &q[i + m.len()..])))?;
    let id: String = cand.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_').collect();
    (id.len() == 11).then_some(id)
}

/// (artist, song title) of a video for lyrics, scrobbles and matching:
/// "Artist - Title" uploads give both; otherwise the channel (without
/// " - Topic") stands in for the artist. Packaging after "(", "[" or "|"
/// ("(Official Video)", "[Lyrics]") is cut from the title.
pub fn artist_title(title: &str, channel: &str) -> (String, String) {
    let chan = clean_channel(channel);
    let (artist, song) = match title.split_once(" - ") {
        Some((a, b)) if !a.trim().is_empty() && !b.trim().is_empty() => (a.trim().to_string(), b.trim().to_string()),
        _ => (chan, title.trim().to_string()),
    };
    let cut = song.split(['(', '[', '|']).next().unwrap_or(&song).trim();
    let song = if cut.is_empty() { song.clone() } else { cut.to_string() };
    (artist, song)
}

/// Watch link -> video id (the display uri of a YouTube track).
pub fn id_from_link(uri: &str) -> Option<&str> {
    uri.strip_prefix("https://www.youtube.com/watch?v=").filter(|id| id.len() == 11)
}

#[cfg(test)]
mod meta_tests {
    use super::*;
    #[test]
    fn artist_and_title_from_a_video() {
        assert_eq!(artist_title("Serdar Ortaç - MESAFE (Official Video)", "Poll Production"), ("Serdar Ortaç".into(), "MESAFE".into()));
        assert_eq!(artist_title("Kış Güneşi", "Tarkan - Topic"), ("Tarkan".into(), "Kış Güneşi".into()));
        assert_eq!(artist_title("Gülümse [HD] | 1991", "Sezen Aksu"), ("Sezen Aksu".into(), "Gülümse".into()));
        // a title that is only brackets is kept
        assert_eq!(artist_title("(Live)", "X"), ("X".into(), "(Live)".into()));
        assert_eq!(id_from_link("https://www.youtube.com/watch?v=F05Vugxb_c0"), Some("F05Vugxb_c0"));
        assert_eq!(id_from_link("spotify:track:x"), None);
    }
}

#[cfg(test)]
mod url_tests {
    use super::video_id_from_url as f;
    #[test]
    fn links() {
        assert_eq!(f("https://www.youtube.com/watch?v=F05Vugxb_c0&list=LL&index=4").as_deref(), Some("F05Vugxb_c0"));
        assert_eq!(f("https://youtu.be/F05Vugxb_c0?si=x").as_deref(), Some("F05Vugxb_c0"));
        assert_eq!(f("https://music.youtube.com/watch?v=F05Vugxb_c0").as_deref(), Some("F05Vugxb_c0"));
        assert_eq!(f("youtube.com/shorts/F05Vugxb_c0").as_deref(), Some("F05Vugxb_c0"));
        assert_eq!(f("https://www.youtube.com/watch?list=LL&v=F05Vugxb_c0").as_deref(), Some("F05Vugxb_c0"));
        assert_eq!(f("Mesafe Serdar Ortaç"), None);
        assert_eq!(f("https://www.youtube.com/playlist?list=LL"), None);
    }
}
