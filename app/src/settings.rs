//! Small persisted preferences (%APPDATA%\muzik\settings.json).

use serde_json::{json, Value};

#[derive(Clone)]
pub struct Settings {
    /// fade out the last seconds of a track and fade the next one in
    pub fade: bool,
    /// keep Soloist at 100% and drive the Windows endpoint volume instead
    pub bitperfect: bool,
    /// WASAPI endpoint id passed to Soloist with --audio-device (None = default)
    pub audio_device: Option<String>,
    pub close_to_tray: bool,
    /// real spectrum/VU from WASAPI loopback
    pub visualizer: bool,
    /// transition length in seconds (smart transitions)
    pub xfade: f32,
    /// loudness leveling between tracks
    pub level: bool,
    /// learn tempo / energy of played tracks
    pub analyze: bool,
    /// fixed theme colour; None = follow the album cover
    pub accent: Option<[f32; 3]>,
    /// playlist ids pinned to the top of the sidebar
    pub pinned: Vec<String>,
    /// saved colour profiles (name, rgb)
    pub profiles: Vec<(String, [f32; 3])>,
    /// search YouTube (Data API) and play through the official player
    pub youtube_enabled: bool,
    /// YouTube Data API v3 key; never logged or shown after entry
    pub youtube_key: String,
    /// Now Playing shows the YouTube player large (instead of the cover)
    pub yt_video_large: bool,
    /// play a YouTube pick from Spotify when the same song is there
    pub yt_prefer_spotify: bool,
}

// hand-written so the API key can't end up in a log via {:?}
impl std::fmt::Debug for Settings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Settings")
            .field("fade", &self.fade)
            .field("bitperfect", &self.bitperfect)
            .field("audio_device", &self.audio_device)
            .field("close_to_tray", &self.close_to_tray)
            .field("visualizer", &self.visualizer)
            .field("xfade", &self.xfade)
            .field("level", &self.level)
            .field("analyze", &self.analyze)
            .field("accent", &self.accent)
            .field("pinned", &self.pinned)
            .field("profiles", &self.profiles)
            .field("youtube_enabled", &self.youtube_enabled)
            .field("youtube_key", &if self.youtube_key.is_empty() { "" } else { "***" })
            .field("yt_video_large", &self.yt_video_large)
            .field("yt_prefer_spotify", &self.yt_prefer_spotify)
            .finish()
    }
}

impl Default for Settings {
    fn default() -> Self {
        Settings { fade: false, bitperfect: false, audio_device: None, close_to_tray: true, visualizer: true, level: true, analyze: true, xfade: 6.0, accent: None, profiles: Vec::new(), pinned: Vec::new(), youtube_enabled: false, youtube_key: String::new(), yt_video_large: true, yt_prefer_spotify: true }
    }
}

fn path() -> std::path::PathBuf {
    std::path::PathBuf::from(std::env::var("APPDATA").unwrap_or_default()).join("muzik").join("settings.json")
}

impl Settings {
    pub fn load() -> Settings {
        let d = Settings::default();
        let Some(v) = std::fs::read_to_string(path()).ok().and_then(|s| serde_json::from_str::<Value>(&s).ok()) else { return d };
        Settings {
            fade: v["fade"].as_bool().unwrap_or(d.fade),
            bitperfect: v["bitperfect"].as_bool().unwrap_or(d.bitperfect),
            audio_device: v["audio_device"].as_str().filter(|s| !s.is_empty()).map(String::from),
            close_to_tray: v["close_to_tray"].as_bool().unwrap_or(d.close_to_tray),
            visualizer: v["visualizer"].as_bool().unwrap_or(d.visualizer),
            level: v["level"].as_bool().unwrap_or(d.level),
            xfade: v["xfade"].as_f64().map(|x| x as f32).unwrap_or(d.xfade),
            analyze: v["analyze"].as_bool().unwrap_or(d.analyze),
            pinned: v["pinned"].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default(),
            profiles: v["profiles"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|p| {
                            let c = p["c"].as_array().filter(|c| c.len() == 3)?;
                            Some((p["name"].as_str()?.to_string(), [c[0].as_f64()? as f32, c[1].as_f64()? as f32, c[2].as_f64()? as f32]))
                        })
                        .collect()
                })
                .unwrap_or_default(),
            youtube_enabled: v["youtube_enabled"].as_bool().unwrap_or(d.youtube_enabled),
            youtube_key: v["youtube_key"].as_str().unwrap_or_default().trim().to_string(),
            yt_video_large: v["yt_video_large"].as_bool().unwrap_or(d.yt_video_large),
            yt_prefer_spotify: v["yt_prefer_spotify"].as_bool().unwrap_or(d.yt_prefer_spotify),
            accent: v["accent"].as_array().filter(|a| a.len() == 3).map(|a| [a[0].as_f64().unwrap_or(0.5) as f32, a[1].as_f64().unwrap_or(0.5) as f32, a[2].as_f64().unwrap_or(0.5) as f32]),
        }
    }

    pub fn save(&self) {
        let v = json!({
            "fade": self.fade,
            "bitperfect": self.bitperfect,
            "audio_device": self.audio_device.clone().unwrap_or_default(),
            "close_to_tray": self.close_to_tray,
            "visualizer": self.visualizer,
            "level": self.level,
            "xfade": self.xfade,
            "analyze": self.analyze,
            "pinned": self.pinned,
            "profiles": self.profiles.iter().map(|(n, c)| json!({"name": n, "c": [c[0], c[1], c[2]]})).collect::<Vec<_>>(),
            "youtube_enabled": self.youtube_enabled,
            "youtube_key": self.youtube_key,
            "yt_video_large": self.yt_video_large,
            "yt_prefer_spotify": self.yt_prefer_spotify,
            "accent": self.accent.map(|a| json!([a[0], a[1], a[2]])).unwrap_or(Value::Null),
        });
        let p = path();
        if let Some(d) = p.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        let _ = std::fs::write(p, v.to_string());
    }
}
