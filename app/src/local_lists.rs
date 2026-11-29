//! Mood's own playlists and likes. They can hold Spotify and YouTube songs
//! together (Spotify playlists cannot hold YouTube videos, and Spotify has no
//! likes for them).
//!
//! Stored as one JSON file in the data dir (`mood_lists.json`), loaded once,
//! written (temp file + rename) only when something changes. Drawing reads
//! cached `Arc`s, so a frame costs one uncontended lock and no allocation.
//!
//! Format (v1):
//! ```json
//! {"v":1,
//!  "lists":[{"id":"…","name":"…","desc":"…","created":ms,"updated":ms,
//!            "tracks":[{"k":"spotify","id":"spotify:track:…","t":"…","ar":[["name","id"]],
//!                       "al":"…","ali":"…","ms":123,"i":"…","il":"…","at":ms}]}],
//!  "likes":[ …same track objects, newest first… ]}
//! ```
//! Spotify likes stay on Spotify; `likes` only ever holds non-Spotify songs.

use crate::source::{Quality, SourceKind, Track, TrackId};
use crate::webapi::TrackRow;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

#[derive(Clone, Debug)]
pub struct Entry {
    pub track: Track,
    /// unix ms
    pub at: i64,
}

#[derive(Clone, Debug)]
pub struct MoodList {
    pub id: String,
    pub name: String,
    pub desc: String,
    pub created: i64,
    pub updated: i64,
    pub tracks: Vec<Entry>,
}

/// What the sidebar and menus need about a list.
#[derive(Clone, Debug)]
pub struct Summary {
    pub id: String,
    pub name: String,
    pub desc: String,
    pub count: usize,
    pub duration_ms: u64,
    pub image: String,
    pub image_large: String,
    pub youtube: usize,
    /// sidebar subtitle, e.g. "Mood listesi · 12 şarkı"
    pub sub: String,
}

/// A list as the page draws it: rows (YouTube rows use the watch link as uri).
pub struct Page {
    pub summary: Summary,
    pub rows: Vec<TrackRow>,
    #[allow(dead_code)]
    pub tracks: Vec<Track>,
    /// added time per row, unix ms
    pub added: Vec<i64>,
}

pub struct Lists {
    path: PathBuf,
    lists: Vec<MoodList>,
    /// non-Spotify likes, newest first
    likes: Vec<Entry>,
    like_ids: HashSet<TrackId>,
    // caches rebuilt on change
    summaries: Arc<Vec<Summary>>,
    pages: Vec<Arc<Page>>,
    like_rows: Arc<Vec<(TrackRow, i64)>>,
}

pub fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

const YT_PREFIX: &str = "https://www.youtube.com/watch?v=";

/// The row uri of a track: Spotify uri, or the YouTube watch link.
pub fn uri_of(t: &Track) -> String {
    match t.id.kind {
        SourceKind::YouTube => format!("{YT_PREFIX}{}", t.id.id),
        _ => t.id.id.clone(),
    }
}

/// TrackId behind a row uri.
pub fn id_of_uri(uri: &str) -> TrackId {
    match uri.strip_prefix(YT_PREFIX) {
        Some(v) => TrackId { kind: SourceKind::YouTube, id: v.to_string() },
        None => TrackId { kind: SourceKind::Spotify, id: uri.to_string() },
    }
}

pub fn row_of(t: &Track) -> TrackRow {
    let mut r = TrackRow::from(t);
    r.uri = uri_of(t);
    r
}

/// A row back to a track (YouTube rows carry everything a Track needs).
pub fn track_of_row(r: &TrackRow) -> Track {
    match r.uri.strip_prefix(YT_PREFIX) {
        Some(v) => Track {
            id: TrackId { kind: SourceKind::YouTube, id: v.to_string() },
            title: r.name.clone(),
            artists: r.artists.clone(),
            album: String::new(),
            album_id: String::new(),
            duration_ms: r.duration_ms,
            image: r.image.clone(),
            image_large: r.image_large.clone(),
            isrc: None,
            quality: Quality::Unknown,
            playable: true,
        },
        None => Track::from(r),
    }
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

fn entry_json(e: &Entry) -> Value {
    let t = &e.track;
    json!({
        "k": kind_str(t.id.kind), "id": t.id.id, "t": t.title,
        "ar": t.artists.iter().map(|a| json!([a.0, a.1])).collect::<Vec<_>>(),
        "al": t.album, "ali": t.album_id, "ms": t.duration_ms, "i": t.image, "il": t.image_large,
        "at": e.at,
    })
}

fn entry_of(v: &Value) -> Option<Entry> {
    let s = |k: &str| v[k].as_str().unwrap_or_default().to_string();
    let kind = kind_of(v["k"].as_str()?)?;
    let id = v["id"].as_str()?.to_string();
    if id.is_empty() {
        return None;
    }
    let artists = v["ar"].as_array().map(|a| a.iter().filter_map(|a| Some((a[0].as_str()?.to_string(), a[1].as_str().unwrap_or_default().to_string()))).collect()).unwrap_or_default();
    Some(Entry {
        track: Track {
            id: TrackId { kind, id },
            title: s("t"),
            artists,
            album: s("al"),
            album_id: s("ali"),
            duration_ms: v["ms"].as_u64().unwrap_or(0),
            image: s("i"),
            image_large: s("il"),
            isrc: None,
            quality: if kind == SourceKind::Spotify { Quality::Lossy { kbps: 160 } } else { Quality::Unknown },
            playable: true,
        },
        at: v["at"].as_i64().unwrap_or(0),
    })
}

fn list_json(l: &MoodList) -> Value {
    json!({
        "id": l.id, "name": l.name, "desc": l.desc, "created": l.created, "updated": l.updated,
        "tracks": l.tracks.iter().map(entry_json).collect::<Vec<_>>(),
    })
}

fn list_of(v: &Value) -> Option<MoodList> {
    let id = v["id"].as_str()?.to_string();
    if id.is_empty() {
        return None;
    }
    Some(MoodList {
        id,
        name: v["name"].as_str().unwrap_or_default().to_string(),
        desc: v["desc"].as_str().unwrap_or_default().to_string(),
        created: v["created"].as_i64().unwrap_or(0),
        updated: v["updated"].as_i64().unwrap_or(0),
        tracks: v["tracks"].as_array().map(|a| a.iter().filter_map(entry_of).collect()).unwrap_or_default(),
    })
}

fn new_id() -> String {
    let mut b = [0u8; 4];
    let _ = getrandom::fill(&mut b);
    format!("{:x}{:08x}", now_ms(), u32::from_le_bytes(b))
}

/// Write `data` next to `path` and move it over (a crash never leaves half a file).
fn write_atomic(path: &Path, data: &str) -> std::io::Result<()> {
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d)?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, data)?;
    // on Windows std::fs::rename replaces an existing file
    std::fs::rename(&tmp, path)
}

/// Move the item at `from` so it lands before the item that was at `to`
/// (`to` may be `len`: the end). Same convention as the playlist drag.
fn move_item<T>(v: &mut Vec<T>, from: usize, to: usize) -> bool {
    if from >= v.len() || to > v.len() || to == from || to == from + 1 {
        return false;
    }
    let t = v.remove(from);
    let at = if to > from { to - 1 } else { to };
    v.insert(at.min(v.len()), t);
    true
}

impl Lists {
    pub fn empty(path: PathBuf) -> Lists {
        let mut l = Lists { path, lists: Vec::new(), likes: Vec::new(), like_ids: HashSet::new(), summaries: Arc::default(), pages: Vec::new(), like_rows: Arc::default() };
        l.rebuild();
        l
    }

    pub fn load(path: PathBuf) -> Lists {
        let v = std::fs::read_to_string(&path).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()).unwrap_or(Value::Null);
        let mut l = Lists::empty(path);
        l.lists = v["lists"].as_array().map(|a| a.iter().filter_map(list_of).collect()).unwrap_or_default();
        l.likes = v["likes"].as_array().map(|a| a.iter().filter_map(entry_of).filter(|e| e.track.id.kind != SourceKind::Spotify).collect()).unwrap_or_default();
        l.rebuild();
        l
    }

    fn to_json(&self) -> String {
        json!({
            "v": 1,
            "lists": self.lists.iter().map(list_json).collect::<Vec<_>>(),
            "likes": self.likes.iter().map(entry_json).collect::<Vec<_>>(),
        })
        .to_string()
    }

    fn save(&self) {
        if let Err(e) = write_atomic(&self.path, &self.to_json()) {
            eprintln!("mood lists: not saved: {e}");
        }
    }

    /// Refresh the drawing caches and write the file.
    fn changed(&mut self) {
        self.rebuild();
        self.save();
    }

    fn rebuild(&mut self) {
        self.like_ids = self.likes.iter().map(|e| e.track.id.clone()).collect();
        self.like_rows = Arc::new(self.likes.iter().map(|e| (row_of(&e.track), e.at)).collect());
        self.pages = self
            .lists
            .iter()
            .map(|l| {
                let first = l.tracks.iter().find(|e| !e.track.image.is_empty());
                let summary = Summary {
                    id: l.id.clone(),
                    name: l.name.clone(),
                    desc: l.desc.clone(),
                    count: l.tracks.len(),
                    duration_ms: l.tracks.iter().map(|e| e.track.duration_ms).sum(),
                    image: first.map(|e| e.track.image.clone()).unwrap_or_default(),
                    image_large: first.map(|e| if e.track.image_large.is_empty() { e.track.image.clone() } else { e.track.image_large.clone() }).unwrap_or_default(),
                    youtube: l.tracks.iter().filter(|e| e.track.id.kind == SourceKind::YouTube).count(),
                    sub: format!("Mood listesi · {} şarkı", l.tracks.len()),
                };
                Arc::new(Page {
                    summary,
                    rows: l.tracks.iter().map(|e| row_of(&e.track)).collect(),
                    tracks: l.tracks.iter().map(|e| e.track.clone()).collect(),
                    added: l.tracks.iter().map(|e| e.at).collect(),
                })
            })
            .collect();
        self.summaries = Arc::new(self.pages.iter().map(|p| p.summary.clone()).collect());
    }

    fn list_mut(&mut self, id: &str) -> Option<&mut MoodList> {
        self.lists.iter_mut().find(|l| l.id == id)
    }

    // ---------------------------------------------------------------- lists

    /// Newest list first. Returns its id.
    pub fn create(&mut self, name: &str, desc: &str) -> String {
        let id = new_id();
        let now = now_ms();
        self.lists.insert(0, MoodList { id: id.clone(), name: name.trim().to_string(), desc: desc.trim().to_string(), created: now, updated: now, tracks: Vec::new() });
        self.changed();
        id
    }

    #[allow(dead_code)]
    pub fn rename(&mut self, id: &str, name: &str) -> bool {
        self.set_details(id, name, None)
    }

    /// New name, and the description when given.
    pub fn set_details(&mut self, id: &str, name: &str, desc: Option<&str>) -> bool {
        let name = name.trim();
        if name.is_empty() {
            return false;
        }
        let Some(l) = self.list_mut(id) else { return false };
        l.name = name.to_string();
        if let Some(d) = desc {
            l.desc = d.trim().to_string();
        }
        l.updated = now_ms();
        self.changed();
        true
    }

    pub fn delete(&mut self, id: &str) -> bool {
        let before = self.lists.len();
        self.lists.retain(|l| l.id != id);
        let gone = self.lists.len() < before;
        if gone {
            self.changed();
        }
        gone
    }

    /// Append tracks not already in the list. Returns how many were added.
    pub fn add(&mut self, id: &str, tracks: &[Track]) -> usize {
        let now = now_ms();
        let Some(l) = self.list_mut(id) else { return 0 };
        let mut have: HashSet<TrackId> = l.tracks.iter().map(|e| e.track.id.clone()).collect();
        let mut n = 0;
        for t in tracks {
            if have.insert(t.id.clone()) {
                l.tracks.push(Entry { track: t.clone(), at: now });
                n += 1;
            }
        }
        if n > 0 {
            l.updated = now;
            self.changed();
        }
        n
    }

    pub fn remove(&mut self, id: &str, track: &TrackId) -> bool {
        let Some(l) = self.list_mut(id) else { return false };
        let before = l.tracks.len();
        l.tracks.retain(|e| e.track.id != *track);
        if l.tracks.len() == before {
            return false;
        }
        l.updated = now_ms();
        self.changed();
        true
    }

    /// Drag reorder: the row at `from` lands before the row that was at `to`.
    pub fn reorder(&mut self, id: &str, from: usize, to: usize) -> bool {
        let Some(l) = self.list_mut(id) else { return false };
        if !move_item(&mut l.tracks, from, to) {
            return false;
        }
        l.updated = now_ms();
        self.changed();
        true
    }

    pub fn summaries(&self) -> Arc<Vec<Summary>> {
        self.summaries.clone()
    }

    pub fn page(&self, id: &str) -> Option<Arc<Page>> {
        self.pages.iter().find(|p| p.summary.id == id).cloned()
    }

    pub fn added_at(&self, id: &str, uri: &str) -> Option<i64> {
        let p = self.pages.iter().find(|p| p.summary.id == id)?;
        p.rows.iter().position(|r| r.uri == uri).map(|i| p.added[i])
    }

    // ---------------------------------------------------------------- likes

    /// Like or unlike a non-Spotify song (Spotify likes go to Spotify).
    pub fn like(&mut self, track: &Track, on: bool) -> bool {
        if track.id.kind == SourceKind::Spotify || self.like_ids.contains(&track.id) == on {
            return false;
        }
        if on {
            self.likes.insert(0, Entry { track: track.clone(), at: now_ms() });
        } else {
            self.likes.retain(|e| e.track.id != track.id);
        }
        self.changed();
        true
    }

    pub fn is_liked(&self, id: &TrackId) -> bool {
        self.like_ids.contains(id)
    }

    pub fn like_rows(&self) -> Arc<Vec<(TrackRow, i64)>> {
        self.like_rows.clone()
    }

    /// A stored copy of a track (for row uris that lost the details).
    pub fn find(&self, id: &TrackId) -> Option<Track> {
        self.likes.iter().chain(self.lists.iter().flat_map(|l| l.tracks.iter())).find(|e| e.track.id == *id).map(|e| e.track.clone())
    }
}

// -------------------------------------------------------------------- global

static STORE: Mutex<Option<Lists>> = Mutex::new(None);

fn path() -> PathBuf {
    crate::soloist::data_dir().join("mood_lists.json")
}

/// Runs `f` on the store (loaded from disk on first use).
pub fn with<R>(f: impl FnOnce(&mut Lists) -> R) -> R {
    let mut g = STORE.lock().unwrap_or_else(|e| e.into_inner());
    f(g.get_or_insert_with(|| Lists::load(path())))
}

pub fn summaries() -> Arc<Vec<Summary>> {
    with(|l| l.summaries())
}

pub fn page(id: &str) -> Option<Arc<Page>> {
    with(|l| l.page(id))
}

pub fn is_liked_uri(uri: &str) -> bool {
    uri.starts_with(YT_PREFIX) && with(|l| l.is_liked(&id_of_uri(uri)))
}

pub fn is_liked(id: &TrackId) -> bool {
    with(|l| l.is_liked(id))
}

/// When the song was liked in Mood (unix ms).
pub fn liked_at(uri: &str) -> Option<i64> {
    if !uri.starts_with(YT_PREFIX) {
        return None;
    }
    with(|l| l.like_rows.iter().find(|r| r.0.uri == uri).map(|r| r.1))
}

pub fn like_rows() -> Arc<Vec<(TrackRow, i64)>> {
    with(|l| l.like_rows())
}

/// Spotify's liked rows (newest first) with Mood's YouTube likes mixed in by
/// the time they were added. None when there are no YouTube likes.
pub fn merge_likes(spotify: &[TrackRow]) -> Option<Vec<TrackRow>> {
    let yt = like_rows();
    if yt.is_empty() {
        return None;
    }
    Some(merge_by_time(spotify, &yt, |u| crate::webapi::added_at(u).map(|s| s * 1000)))
}

fn merge_by_time(spotify: &[TrackRow], yt: &[(TrackRow, i64)], at: impl Fn(&str) -> Option<i64>) -> Vec<TrackRow> {
    let mut out = Vec::with_capacity(spotify.len() + yt.len());
    let mut y = yt.iter().peekable();
    for r in spotify {
        let t = at(&r.uri).unwrap_or(0);
        while let Some((yr, _)) = y.next_if(|(_, ya)| *ya >= t) {
            out.push(yr.clone());
        }
        out.push(r.clone());
    }
    out.extend(y.map(|(r, _)| r.clone()));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn yt(id: &str) -> Track {
        Track {
            id: TrackId { kind: SourceKind::YouTube, id: id.into() },
            title: format!("Video {id}"),
            artists: vec![("Kanal".into(), "UC1".into())],
            album: String::new(),
            album_id: String::new(),
            duration_ms: 200_000,
            image: "s".into(),
            image_large: "l".into(),
            isrc: None,
            quality: Quality::Unknown,
            playable: true,
        }
    }

    fn sp(id: &str) -> Track {
        Track { id: TrackId { kind: SourceKind::Spotify, id: format!("spotify:track:{id}") }, album: "Al".into(), album_id: "a1".into(), quality: Quality::Lossy { kbps: 160 }, ..yt(id) }
    }

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("mood-lists-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d.join("mood_lists.json")
    }

    fn ids(l: &Lists, id: &str) -> Vec<String> {
        l.page(id).unwrap().tracks.iter().map(|t| t.id.id.clone()).collect()
    }

    #[test]
    fn create_rename_delete() {
        let p = tmp("crud");
        let mut l = Lists::load(p.clone());
        let a = l.create("  Yolculuk ", "");
        let b = l.create("Gece", "sakin");
        assert_eq!(l.summaries().iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["Gece", "Yolculuk"]);
        assert!(l.rename(&a, "Uzun yol"));
        assert!(!l.rename(&a, "   "));
        assert!(!l.rename("nope", "x"));
        assert!(l.set_details(&b, "Gece", Some("çok sakin")));
        assert_eq!(l.page(&b).unwrap().summary.desc, "çok sakin");
        assert!(l.delete(&b));
        assert!(!l.delete(&b));
        let back = Lists::load(p.clone());
        assert_eq!(back.summaries().len(), 1);
        assert_eq!(back.summaries()[0].name, "Uzun yol");
        assert!(!p.with_extension("json.tmp").exists());
    }

    #[test]
    fn add_dedupes_and_mixes_sources() {
        let mut l = Lists::empty(tmp("add"));
        let id = l.create("Karışık", "");
        assert_eq!(l.add(&id, &[sp("1"), yt("v1"), sp("1")]), 2);
        assert_eq!(l.add(&id, &[yt("v1"), yt("v2")]), 1);
        assert_eq!(ids(&l, &id), ["spotify:track:1", "v1", "v2"]);
        let page = l.page(&id).unwrap();
        assert_eq!(page.rows[1].uri, "https://www.youtube.com/watch?v=v1");
        assert_eq!(page.summary.youtube, 2);
        assert_eq!(page.summary.count, 3);
        assert_eq!(page.summary.duration_ms, 600_000);
        assert!(l.added_at(&id, "https://www.youtube.com/watch?v=v2").is_some());
        assert_eq!(l.add("nope", &[yt("x")]), 0);
    }

    #[test]
    fn remove_and_reorder() {
        let mut l = Lists::empty(tmp("order"));
        let id = l.create("S", "");
        l.add(&id, &[sp("a"), yt("b"), sp("c"), yt("d")]);
        // a b c d: drag a below c (lands before d)
        assert!(l.reorder(&id, 0, 3));
        assert_eq!(ids(&l, &id), ["b", "spotify:track:c", "spotify:track:a", "d"]);
        // drag d to the top
        assert!(l.reorder(&id, 3, 0));
        assert_eq!(ids(&l, &id), ["d", "b", "spotify:track:c", "spotify:track:a"]);
        // no-ops
        assert!(!l.reorder(&id, 1, 1));
        assert!(!l.reorder(&id, 1, 2));
        assert!(!l.reorder(&id, 9, 0));
        assert!(l.remove(&id, &id_of_uri("https://www.youtube.com/watch?v=b")));
        assert!(!l.remove(&id, &id_of_uri("https://www.youtube.com/watch?v=b")));
        assert!(l.remove(&id, &id_of_uri("spotify:track:a")));
        assert_eq!(ids(&l, &id), ["d", "spotify:track:c"]);
    }

    #[test]
    fn persists_tracks_and_likes() {
        let p = tmp("persist");
        let mut l = Lists::load(p.clone());
        let id = l.create("Kalıcı", "not");
        l.add(&id, &[sp("1"), yt("v1")]);
        assert!(l.like(&yt("v9"), true));
        assert!(!l.like(&yt("v9"), true));
        assert!(!l.like(&sp("1"), true), "Spotify likes stay on Spotify");
        let back = Lists::load(p);
        let page = back.page(&id).unwrap();
        assert_eq!(page.tracks[0], sp("1"));
        assert_eq!(page.tracks[1], yt("v1"));
        assert_eq!(page.summary.desc, "not");
        assert!(back.is_liked(&yt("v9").id));
        assert_eq!(back.like_rows()[0].0.uri, "https://www.youtube.com/watch?v=v9");
        assert!(back.find(&yt("v1").id).is_some());
    }

    #[test]
    fn unlike() {
        let mut l = Lists::empty(tmp("unlike"));
        l.like(&yt("a"), true);
        l.like(&yt("b"), true);
        assert_eq!(l.like_rows().iter().map(|r| r.0.name.as_str()).collect::<Vec<_>>(), ["Video b", "Video a"]);
        assert!(l.like(&yt("a"), false));
        assert!(!l.is_liked(&yt("a").id));
        assert_eq!(l.like_rows().len(), 1);
    }

    #[test]
    fn broken_file_starts_empty() {
        let p = tmp("broken");
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, "{not json").unwrap();
        let l = Lists::load(p);
        assert!(l.summaries().is_empty());
    }

    #[test]
    fn rows_roundtrip() {
        let t = yt("F05Vugxb_c0");
        let back = track_of_row(&row_of(&t));
        assert_eq!(back, t);
        assert_eq!(track_of_row(&row_of(&sp("x"))).id, sp("x").id);
    }

    #[test]
    fn likes_merge_by_time() {
        let row = |u: &str| TrackRow { uri: u.into(), ..Default::default() };
        let spotify = [row("s3"), row("s2"), row("s1")];
        let at = |u: &str| Some(match u { "s3" => 300, "s2" => 200, _ => 100 });
        let yt = [(row("y4"), 400), (row("y2"), 250), (row("y0"), 50)];
        let m: Vec<String> = merge_by_time(&spotify, &yt, at).into_iter().map(|r| r.uri).collect();
        assert_eq!(m, ["y4", "s3", "y2", "s2", "s1", "y0"]);
    }
}
