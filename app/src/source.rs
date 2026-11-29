//! Source layer: the shared track model and the trait every music source
//! (Spotify, YouTube, later local files and servers) implements.
//! See docs/plan-katmanli-mimari.md §3.2–3.4.
#![allow(dead_code)]

use crate::webapi::TrackRow;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum SourceKind {
    Spotify,
    YouTube,
    Local,
    Server,
}

/// (source, id inside that source), e.g. (Spotify, "spotify:track:…") or (YouTube, video id).
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct TrackId {
    pub kind: SourceKind,
    pub id: String,
}

#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub enum Quality {
    #[default]
    Unknown,
    Lossy { kbps: u32 },
    Lossless { bits: u16, hz: u32 },
}

/// One track, whatever it comes from.
#[derive(Clone, Debug, PartialEq)]
pub struct Track {
    pub id: TrackId,
    pub title: String,
    /// (name, id inside the source; may be empty)
    pub artists: Vec<(String, String)>,
    pub album: String,
    pub album_id: String,
    pub duration_ms: u64,
    /// small artwork url (rows)
    pub image: String,
    /// large artwork url (cards, Now Playing)
    pub image_large: String,
    pub isrc: Option<String>,
    pub quality: Quality,
    pub playable: bool,
}

impl Track {
    pub fn artist_names(&self) -> String {
        self.artists.iter().map(|a| a.0.as_str()).collect::<Vec<_>>().join(", ")
    }
    pub fn is(&self, kind: SourceKind) -> bool {
        self.id.kind == kind
    }
}

impl From<&TrackRow> for Track {
    fn from(r: &TrackRow) -> Self {
        Track {
            id: TrackId { kind: SourceKind::Spotify, id: r.uri.clone() },
            title: r.name.clone(),
            artists: r.artists.clone(),
            album: r.album.clone(),
            album_id: r.album_id.clone(),
            duration_ms: r.duration_ms,
            image: r.image.clone(),
            image_large: r.image_large.clone(),
            isrc: None,
            quality: Quality::Lossy { kbps: 160 },
            playable: !crate::webapi::is_unplayable(&r.uri),
        }
    }
}

impl From<&Track> for TrackRow {
    fn from(t: &Track) -> Self {
        TrackRow {
            uri: t.id.id.clone(),
            name: t.title.clone(),
            artists: t.artists.clone(),
            album: t.album.clone(),
            album_id: t.album_id.clone(),
            image: t.image.clone(),
            image_large: t.image_large.clone(),
            duration_ms: t.duration_ms,
        }
    }
}

/// Which engine actually makes the sound.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum EngineKind {
    /// Spotify's official Soloist client.
    Soloist,
    /// Official YouTube IFrame player in a WebView2 child window.
    YouTubeEmbed,
    /// Mood's own decoder/mixer (local files, servers). Not built yet.
    Native,
}

/// What a source allows. The DJ planner and the UI read this.
#[derive(Clone, Copy, Debug, Default)]
pub struct Caps {
    /// May its audio overlap with another track during a transition?
    /// Always false for Spotify (Developer Policy).
    pub overlap_ok: bool,
    /// May Mood process the audio (EQ, analysis of samples)?
    pub process_ok: bool,
    pub like: bool,
    pub playlist_edit: bool,
    /// Must a visible player be on screen while it plays (YouTube)?
    pub needs_visible_player: bool,
    /// Keeps playing while minimized / in tray?
    pub background_ok: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum SourceStatus {
    Ready,
    NeedsLogin,
    Disabled,
    Error(String),
}

/// A music source. Calls are blocking; run them off the UI thread.
pub trait Source: Send + Sync {
    fn kind(&self) -> SourceKind;
    fn engine(&self) -> EngineKind;
    fn caps(&self) -> Caps;
    fn status(&self) -> SourceStatus;
    fn search(&self, q: &str, limit: usize) -> Result<Vec<Track>, String>;
}

pub fn caps_of(kind: SourceKind) -> Caps {
    match kind {
        SourceKind::Spotify => Caps {
            overlap_ok: false,
            process_ok: false,
            like: true,
            playlist_edit: true,
            needs_visible_player: false,
            background_ok: true,
        },
        SourceKind::YouTube => Caps {
            overlap_ok: false, // fades are done by the player's own volume, one at a time
            process_ok: false,
            like: true,
            playlist_edit: true,
            needs_visible_player: true,
            background_ok: false,
        },
        SourceKind::Local | SourceKind::Server => Caps {
            overlap_ok: true,
            process_ok: true,
            like: false,
            playlist_edit: false,
            needs_visible_player: false,
            background_ok: true,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spotify_never_overlaps() {
        assert!(!caps_of(SourceKind::Spotify).overlap_ok);
        assert!(!caps_of(SourceKind::YouTube).background_ok);
    }

    #[test]
    fn row_roundtrip() {
        let r = TrackRow {
            uri: "spotify:track:x".into(),
            name: "N".into(),
            artists: vec![("A".into(), "1".into())],
            album: "Al".into(),
            album_id: "2".into(),
            image: "i".into(),
            image_large: "L".into(),
            duration_ms: 1000,
        };
        let t = Track::from(&r);
        assert!(t.is(SourceKind::Spotify));
        let back = TrackRow::from(&t);
        assert_eq!(back.uri, r.uri);
        assert_eq!(back.artists, r.artists);
    }
}
