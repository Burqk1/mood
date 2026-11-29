//! Mood's own listening history for sources Spotify does not record
//! (YouTube). Spotify's `recently-played` covers Spotify itself; the search
//! page merges both by time.

use crate::source::{Quality, SourceKind, Track, TrackId};
use serde_json::{json, Value};
use std::sync::Mutex;

const MAX: usize = 50;

#[derive(Clone)]
pub struct Entry {
    pub track: Track,
    /// unix ms
    pub at: i64,
}

static LIST: Mutex<Option<Vec<Entry>>> = Mutex::new(None);

fn path() -> std::path::PathBuf {
    crate::soloist::data_dir().join("history.json")
}

pub fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

fn kind_str(k: SourceKind) -> &'static str {
    match k {
        SourceKind::Spotify => "spotify",
        SourceKind::YouTube => "youtube",
        SourceKind::Local => "local",
        SourceKind::Server => "server",
    }
}

fn kind_of(s: &str) -> Option<SourceKind> {
    Some(match s {
        "spotify" => SourceKind::Spotify,
        "youtube" => SourceKind::YouTube,
        "local" => SourceKind::Local,
        "server" => SourceKind::Server,
        _ => return None,
    })
}

fn to_json(e: &Entry) -> Value {
    let t = &e.track;
    json!({
        "k": kind_str(t.id.kind), "id": t.id.id, "t": t.title,
        "ar": t.artists.iter().map(|a| json!([a.0, a.1])).collect::<Vec<_>>(),
        "al": t.album, "ms": t.duration_ms, "i": t.image, "il": t.image_large, "at": e.at,
    })
}

fn from_json(v: &Value) -> Option<Entry> {
    let s = |k: &str| v[k].as_str().unwrap_or_default().to_string();
    let artists = v["ar"].as_array()?.iter().filter_map(|a| Some((a[0].as_str()?.to_string(), a[1].as_str().unwrap_or_default().to_string()))).collect();
    Some(Entry {
        track: Track {
            id: TrackId { kind: kind_of(v["k"].as_str()?)?, id: v["id"].as_str()?.to_string() },
            title: s("t"),
            artists,
            album: s("al"),
            album_id: String::new(),
            duration_ms: v["ms"].as_u64().unwrap_or(0),
            image: s("i"),
            image_large: s("il"),
            isrc: None,
            quality: Quality::Unknown,
            playable: true,
        },
        at: v["at"].as_i64().unwrap_or(0),
    })
}

fn with<R>(f: impl FnOnce(&mut Vec<Entry>) -> R) -> R {
    let mut g = LIST.lock().unwrap();
    let v = g.get_or_insert_with(|| {
        std::fs::read_to_string(path())
            .ok()
            .and_then(|t| serde_json::from_str::<Value>(&t).ok())
            .and_then(|v| v.as_array().map(|a| a.iter().filter_map(from_json).collect()))
            .unwrap_or_default()
    });
    f(v)
}

/// Newest first.
pub fn entries() -> Vec<Entry> {
    with(|v| v.clone())
}

/// Record a play. The same track again moves to the top instead of repeating.
pub fn record(track: &Track) {
    let data = with(|v| {
        v.retain(|e| e.track.id != track.id);
        v.insert(0, Entry { track: track.clone(), at: now_ms() });
        v.truncate(MAX);
        Value::Array(v.iter().map(to_json).collect()).to_string()
    });
    let _ = std::fs::write(path(), data);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_roundtrip() {
        let t = Track {
            id: TrackId { kind: SourceKind::YouTube, id: "F05Vugxb_c0".into() },
            title: "Serdar Ortaç - MESAFE".into(),
            artists: vec![("Poll Production".into(), "UC1".into())],
            album: String::new(),
            album_id: String::new(),
            duration_ms: 317_000,
            image: "m".into(),
            image_large: "l".into(),
            isrc: None,
            quality: Quality::Unknown,
            playable: true,
        };
        let e = from_json(&to_json(&Entry { track: t.clone(), at: 5 })).unwrap();
        assert_eq!(e.track.id, t.id);
        assert_eq!(e.track.artists, t.artists);
        assert_eq!((e.track.duration_ms, e.at), (317_000, 5));
    }
}
