//! "Mümkünse Spotify'dan çal": before a YouTube video starts, look for the
//! same song on Spotify. A confident match (matcher score ≥ MATCH_MIN)
//! plays on Spotify instead and no WebView is created. Lookups run off the
//! UI thread; answers (video id -> Spotify track or "none") are kept on disk
//! for 30 days in %APPDATA%\muzik\yt_spotify.json.

use crate::matcher::{self, Candidate};
use crate::source::Track;
use crate::webapi::{self, Api, TrackRow};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Mutex;

const TTL_SECS: i64 = 30 * 86400;
const CACHE_MAX: usize = 3000;

/// What is known about a video.
#[derive(Clone, Debug)]
pub enum Known {
    /// the same song on Spotify
    Spotify(TrackRow),
    /// looked up: no confident match
    Video,
    /// not looked up yet (or the answer expired)
    Unknown,
}

type Map = HashMap<String, (i64, Option<TrackRow>)>;
static CACHE: Mutex<Option<Map>> = Mutex::new(None);

fn path() -> std::path::PathBuf {
    std::path::PathBuf::from(std::env::var("APPDATA").unwrap_or_default()).join("muzik").join("yt_spotify.json")
}

fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

fn row_json(r: &TrackRow) -> Value {
    json!({
        "uri": r.uri, "name": r.name, "album": r.album, "album_id": r.album_id, "image": r.image, "image_large": r.image_large, "dur": r.duration_ms,
        "artists": r.artists.iter().map(|(n, i)| json!([n, i])).collect::<Vec<_>>(),
    })
}

fn row_from_json(v: &Value) -> Option<TrackRow> {
    let s = |k: &str| v[k].as_str().unwrap_or_default().to_string();
    let uri = s("uri");
    if !uri.starts_with("spotify:track:") {
        return None;
    }
    Some(TrackRow {
        uri,
        name: s("name"),
        artists: v["artists"].as_array()?.iter().filter_map(|a| Some((a[0].as_str()?.to_string(), a[1].as_str().unwrap_or_default().to_string()))).collect(),
        album: s("album"),
        album_id: s("album_id"),
        image: s("image"),
        image_large: s("image_large"),
        duration_ms: v["dur"].as_u64().unwrap_or(0),
    })
}

fn parse(text: &str) -> Map {
    let mut m = Map::new();
    let Ok(Value::Object(o)) = serde_json::from_str::<Value>(text) else { return m };
    for (id, e) in o {
        let Some(at) = e["at"].as_i64() else { continue };
        m.insert(id, (at, row_from_json(&e["sp"])));
    }
    m
}

fn dump(m: &Map) -> String {
    let o: serde_json::Map<String, Value> =
        m.iter().map(|(id, (at, r))| (id.clone(), json!({"at": at, "sp": r.as_ref().map(row_json).unwrap_or(Value::Null)}))).collect();
    Value::Object(o).to_string()
}

fn with<R>(f: impl FnOnce(&mut Map) -> R) -> R {
    let mut g = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let m = g.get_or_insert_with(|| std::fs::read_to_string(path()).map(|t| parse(&t)).unwrap_or_default());
    f(m)
}

fn known_in(m: &Map, id: &str, now: i64) -> Known {
    match m.get(id) {
        Some((at, _)) if now - at > TTL_SECS => Known::Unknown,
        Some((_, Some(r))) => Known::Spotify(r.clone()),
        Some((_, None)) => Known::Video,
        None => Known::Unknown,
    }
}

/// Cached answer for a video (cheap; reads the file once per run).
pub fn known(video_id: &str) -> Known {
    with(|m| known_in(m, video_id, now()))
}

/// Remember an answer (written to disk at once; the file stays small).
pub fn remember(video_id: &str, sp: Option<TrackRow>) {
    let text = with(|m| {
        let t = now();
        m.insert(video_id.to_string(), (t, sp));
        m.retain(|_, (at, _)| t - *at <= TTL_SECS);
        if m.len() > CACHE_MAX {
            let mut ages: Vec<(i64, String)> = m.iter().map(|(k, (at, _))| (*at, k.clone())).collect();
            ages.sort();
            for (_, k) in ages.into_iter().take(m.len() - CACHE_MAX) {
                m.remove(&k);
            }
        }
        dump(m)
    });
    if let Some(d) = path().parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let _ = std::fs::write(path(), text);
}

/// Spotify search queries for a video, strictest first.
pub fn queries(video: &Track) -> Vec<String> {
    let seed = crate::yt_ui::yt_seed(video);
    let artist = seed.artists.first().cloned().unwrap_or_default().replace('"', "");
    let title = seed.name.replace('"', "");
    if title.trim().is_empty() {
        return Vec::new();
    }
    let mut q = vec![format!("track:\"{title}\" artist:\"{artist}\"")];
    if !artist.is_empty() {
        q.push(format!("{artist} {title}"));
    }
    q
}

/// The matcher's view of a video: the raw title (so "(Live)" and the like
/// still count as a different version) with the parsed artist.
fn target(video: &Track) -> Candidate {
    let seed = crate::yt_ui::yt_seed(video);
    Candidate { title: video.title.clone(), artists: seed.artists, duration_ms: video.duration_ms, isrc: None, channel: None }
}

/// Index of the Spotify row that is confidently the same song.
pub fn best(video: &Track, rows: &[TrackRow]) -> Option<usize> {
    let t = target(video);
    let mut best: Option<(usize, f32)> = None;
    for (i, r) in rows.iter().enumerate() {
        let c = Candidate::from_track(&Track::from(r));
        // a music video is often longer than its song (intro, outro): a
        // longer video says nothing; a much shorter one still counts against
        let mut t = t.clone();
        if t.duration_ms > c.duration_ms + 10_000 {
            t.duration_ms = 0;
        }
        let s = matcher::score(&t, &c);
        if s >= matcher::MATCH_MIN && best.is_none_or(|(_, b)| s > b) {
            best = Some((i, s));
        }
    }
    best.map(|(i, _)| i)
}

/// Look the video up on Spotify (blocking; call off the UI thread).
/// Ok(None): no confident match. Err: network / API trouble (not cached).
pub fn search(api: &Api, video: &Track) -> Result<Option<TrackRow>, String> {
    for q in queries(video) {
        let v = api.get(&format!("/search?type=track&limit=8&market=from_token&q={}", webapi::enc(&q)))?;
        let rows: Vec<TrackRow> = v
            .pointer("/tracks/items")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter(|t| t["is_playable"].as_bool() != Some(false)).filter_map(webapi::track_of).filter(|r| r.uri.starts_with("spotify:track:") && !webapi::is_unplayable(&r.uri)).collect())
            .unwrap_or_default();
        if let Some(i) = best(video, &rows) {
            return Ok(rows.into_iter().nth(i));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::{Quality, SourceKind, TrackId};

    fn video(title: &str, channel: &str, secs: u64) -> Track {
        Track {
            id: TrackId { kind: SourceKind::YouTube, id: "F05Vugxb_c0".into() },
            title: title.into(),
            artists: vec![(channel.into(), String::new())],
            album: String::new(),
            album_id: String::new(),
            duration_ms: secs * 1000,
            image: String::new(),
            image_large: String::new(),
            isrc: None,
            quality: Quality::Unknown,
            playable: true,
        }
    }
    fn row(name: &str, artist: &str, secs: u64) -> TrackRow {
        TrackRow { uri: format!("spotify:track:{name}"), name: name.into(), artists: vec![(artist.into(), "id".into())], duration_ms: secs * 1000, ..Default::default() }
    }

    #[test]
    fn queries_use_the_parsed_artist_and_title() {
        let v = video("Serdar Ortaç - MESAFE (Official Video)", "Poll Production", 317);
        assert_eq!(queries(&v), ["track:\"MESAFE\" artist:\"Serdar Ortaç\"", "Serdar Ortaç MESAFE"]);
        let v = video("Kış Güneşi", "Tarkan - Topic", 250);
        assert_eq!(queries(&v)[0], "track:\"Kış Güneşi\" artist:\"Tarkan\"");
    }

    #[test]
    fn confident_match_only() {
        let v = video("Serdar Ortaç - Mesafe (Official Video)", "Poll Production", 317);
        let rows = vec![row("Kalbimin Tek Sahibine", "Serdar Ortaç", 300), row("Mesafe", "Serdar Ortaç", 312)];
        assert_eq!(best(&v, &rows), Some(1));
        // another singer's song with the same name is not it
        assert_eq!(best(&v, &[row("Mesafe", "Someone Else", 200)]), None);
        // a live video is not the studio track
        let live = video("Serdar Ortaç - Mesafe (Live)", "Poll Production", 330);
        assert_eq!(best(&live, &[row("Mesafe", "Serdar Ortaç", 312)]), None);
        // a music video with a long intro still matches its song
        let mv = video("Tarkan - Kuzu Kuzu (Official Video)", "TarkanVEVO", 290);
        assert_eq!(best(&mv, &[row("Kuzu Kuzu", "Tarkan", 236)]), Some(0));
    }

    #[test]
    fn cache_answers_expire_after_30_days() {
        let mut m = Map::new();
        m.insert("a".into(), (1000, Some(row("Mesafe", "Serdar Ortaç", 312))));
        m.insert("b".into(), (1000, None));
        let back = parse(&dump(&m));
        assert!(matches!(known_in(&back, "a", 1000 + 86400), Known::Spotify(r) if r.uri == "spotify:track:Mesafe"));
        assert!(matches!(known_in(&back, "b", 1000), Known::Video));
        assert!(matches!(known_in(&back, "a", 1000 + TTL_SECS + 1), Known::Unknown));
        assert!(matches!(known_in(&back, "zzz", 1000), Known::Unknown));
    }
}
