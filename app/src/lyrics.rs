//! Synced lyrics from LRCLIB (https://lrclib.net, free, no key).
//! Fetches run on background threads; results are cached in memory and on
//! disk at %APPDATA%\muzik\lyrics\<sanitized uri>.json (not-found entries
//! expire after 7 days).

use crate::*;
use eframe::egui::{self, Align2, Color32, Pos2, Rect, Sense, Vec2};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const UA: &str = "Mood/0.7 (desktop)";
const NOT_FOUND_TTL_SECS: u64 = 7 * 24 * 3600;

#[derive(Clone, Debug)]
pub enum LyricsState {
    Loading,
    Synced(Arc<Vec<(u64, String)>>),
    Plain(Arc<String>),
    Instrumental,
    NotFound,
}

#[derive(Clone)]
pub struct Lyrics {
    ctx: egui::Context,
    map: Arc<Mutex<HashMap<String, LyricsState>>>,
}

impl Lyrics {
    pub fn new(ctx: egui::Context) -> Lyrics {
        Lyrics { ctx, map: Arc::new(Mutex::new(HashMap::new())) }
    }

    /// Called every frame with the current track; starts a background fetch
    /// once per track uri (dedupe), requests a repaint when done.
    pub fn want(&self, uri: &str, name: &str, artist: &str, album: &str, duration_ms: f64) {
        if uri.is_empty() {
            return;
        }
        {
            let mut m = self.map.lock().unwrap_or_else(|e| e.into_inner());
            if m.contains_key(uri) {
                return;
            }
            m.insert(uri.to_owned(), LyricsState::Loading);
        }
        let (uri, mut name, mut artist, mut album) = (uri.to_owned(), name.to_owned(), artist.to_owned(), album.to_owned());
        let mut duration_ms = duration_ms;
        if crate::youtube::id_from_link(&uri).is_some() {
            // a video: search with the song's artist/title, not the upload
            // title; its length (intro, outro) says little about the song's
            (artist, name) = crate::youtube::artist_title(&name, &artist);
            album.clear();
            duration_ms = 0.0;
        }
        let map = self.map.clone();
        let ctx = self.ctx.clone();
        std::thread::spawn(move || {
            let st = match read_cache(&uri) {
                Some(s) => s,
                None => match fetch(&name, &artist, &album, duration_ms) {
                    Ok(raw) => {
                        write_cache(&uri, &raw);
                        raw.to_state()
                    }
                    // Network trouble: not cached on disk, shown as not found this session.
                    Err(_) => LyricsState::NotFound,
                },
            };
            map.lock().unwrap_or_else(|e| e.into_inner()).insert(uri, st);
            ctx.request_repaint();
        });
    }

    /// Clone of the state for that uri (None if `want` was never called for it).
    pub fn state(&self, uri: &str) -> Option<LyricsState> {
        self.map.lock().unwrap_or_else(|e| e.into_inner()).get(uri).cloned()
    }
}

// ---------------------------------------------------------------- fetching

/// What LRCLIB gave us, in the form we persist.
struct Raw {
    kind: &'static str, // "synced" | "plain" | "instrumental" | "notfound"
    synced: String,
    plain: String,
}

impl Raw {
    fn not_found() -> Raw {
        Raw { kind: "notfound", synced: String::new(), plain: String::new() }
    }

    fn from_json(v: &serde_json::Value) -> Raw {
        let s = |k: &str| v.get(k).and_then(|x| x.as_str()).unwrap_or("").to_owned();
        let synced = s("syncedLyrics");
        let plain = s("plainLyrics");
        let instrumental = v.get("instrumental").and_then(|x| x.as_bool()).unwrap_or(false);
        if !synced.trim().is_empty() && !parse_lrc(&synced).is_empty() {
            Raw { kind: "synced", synced, plain }
        } else if !plain.trim().is_empty() {
            Raw { kind: "plain", synced: String::new(), plain }
        } else if instrumental {
            Raw { kind: "instrumental", synced: String::new(), plain: String::new() }
        } else {
            Raw::not_found()
        }
    }

    fn to_state(&self) -> LyricsState {
        match self.kind {
            "synced" => {
                let lines = parse_lrc(&self.synced);
                if !lines.is_empty() {
                    LyricsState::Synced(Arc::new(lines))
                } else if !self.plain.trim().is_empty() {
                    LyricsState::Plain(Arc::new(self.plain.trim().to_owned()))
                } else {
                    LyricsState::NotFound
                }
            }
            "plain" => LyricsState::Plain(Arc::new(self.plain.trim().to_owned())),
            "instrumental" => LyricsState::Instrumental,
            _ => LyricsState::NotFound,
        }
    }
}

fn enc(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => o.push(b as char),
            _ => o.push_str(&format!("%{b:02X}")),
        }
    }
    o
}

fn get_json(url: &str) -> Result<Option<serde_json::Value>, String> {
    match ureq::get(url).set("User-Agent", UA).timeout(Duration::from_secs(15)).call() {
        Ok(r) => r.into_json::<serde_json::Value>().map(Some).map_err(|e| e.to_string()),
        Err(ureq::Error::Status(404, _)) => Ok(None),
        Err(e) => Err(e.to_string()),
    }
}

/// Ok(Raw) is a definitive answer (cacheable); Err is a transient failure.
fn fetch(name: &str, artist: &str, album: &str, duration_ms: f64) -> Result<Raw, String> {
    if name.trim().is_empty() {
        return Ok(Raw::not_found());
    }
    let secs = (duration_ms / 1000.0).round();
    if secs <= 0.0 {
        // (exact lookup needs the length; go straight to the search)
        return search(name, artist, secs);
    }
    let mut url = format!("https://lrclib.net/api/get?track_name={}&artist_name={}", enc(name), enc(artist));
    if !album.is_empty() {
        url.push_str(&format!("&album_name={}", enc(album)));
    }
    if secs > 0.0 {
        url.push_str(&format!("&duration={}", secs as u64));
    }
    if let Some(v) = get_json(&url)? {
        let raw = Raw::from_json(&v);
        if raw.kind != "notfound" {
            return Ok(raw);
        }
    }

    search(name, artist, secs)
}

/// Search, pick the first synced result within ±3 s (any length when `secs` is 0).
fn search(name: &str, artist: &str, secs: f64) -> Result<Raw, String> {
    let url = format!("https://lrclib.net/api/search?track_name={}&artist_name={}", enc(name), enc(artist));
    let Some(v) = get_json(&url)? else { return Ok(Raw::not_found()) };
    let Some(arr) = v.as_array() else { return Ok(Raw::not_found()) };
    let close = |x: &serde_json::Value| {
        if secs <= 0.0 {
            return true;
        }
        x.get("duration").and_then(|d| d.as_f64()).is_some_and(|d| (d - secs).abs() <= 3.0)
    };
    let has = |x: &serde_json::Value, k: &str| x.get(k).and_then(|s| s.as_str()).is_some_and(|s| !s.trim().is_empty());
    if let Some(x) = arr.iter().find(|x| close(x) && has(x, "syncedLyrics")) {
        return Ok(Raw::from_json(x));
    }
    let instr = |x: &serde_json::Value| x.get("instrumental").and_then(|b| b.as_bool()) == Some(true);
    if let Some(x) = arr.iter().find(|x| close(x) && (has(x, "plainLyrics") || instr(x))) {
        return Ok(Raw::from_json(x));
    }
    Ok(Raw::not_found())
}

// ---------------------------------------------------------------- disk cache

fn cache_path(uri: &str) -> PathBuf {
    let safe: String = uri.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '_' }).take(120).collect();
    PathBuf::from(std::env::var("APPDATA").unwrap_or_default()).join("muzik").join("lyrics").join(format!("{safe}.json"))
}

fn now_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn read_cache(uri: &str) -> Option<LyricsState> {
    let text = std::fs::read_to_string(cache_path(uri)).ok()?;
    let v: serde_json::Value = serde_json::from_str(&text).ok()?;
    let t = v.get("t").and_then(|x| x.as_u64()).unwrap_or(0);
    let kind: &'static str = match v.get("kind")?.as_str()? {
        "synced" => "synced",
        "plain" => "plain",
        "instrumental" => "instrumental",
        "notfound" => {
            if now_secs().saturating_sub(t) > NOT_FOUND_TTL_SECS {
                return None;
            }
            "notfound"
        }
        _ => return None,
    };
    let s = |k: &str| v.get(k).and_then(|x| x.as_str()).unwrap_or("").to_owned();
    Some(Raw { kind, synced: s("synced"), plain: s("plain") }.to_state())
}

fn write_cache(uri: &str, raw: &Raw) {
    let p = cache_path(uri);
    if let Some(dir) = p.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let v = serde_json::json!({ "v": 1, "t": now_secs(), "kind": raw.kind, "synced": raw.synced, "plain": raw.plain });
    let tmp = p.with_extension("json.tmp");
    if std::fs::write(&tmp, v.to_string()).is_ok() && std::fs::rename(&tmp, &p).is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
}

// ---------------------------------------------------------------- LRC parser

/// "mm:ss", "mm:ss.xx", "mm:ss.xxx", "mm:ss:xx" -> ms.
fn parse_time(t: &str) -> Option<i64> {
    let (m, rest) = t.trim().split_once(':')?;
    let m: i64 = m.trim().parse().ok()?;
    let (s, frac) = match rest.find(['.', ':']) {
        Some(i) => (&rest[..i], &rest[i + 1..]),
        None => (rest, ""),
    };
    let s: i64 = s.trim().parse().ok()?;
    if !(0..60).contains(&s) || m < 0 {
        return None;
    }
    let frac = frac.trim();
    let f_ms = if frac.is_empty() {
        0
    } else {
        if !frac.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let d = &frac[..frac.len().min(3)];
        let n: i64 = d.parse().ok()?;
        match d.len() {
            1 => n * 100,
            2 => n * 10,
            _ => n,
        }
    };
    Some(m * 60_000 + s * 1000 + f_ms)
}

/// Removes enhanced-LRC word stamps like "<00:12.34>".
fn strip_word_stamps(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('<') {
        out.push_str(&rest[..i]);
        let after = &rest[i + 1..];
        match after.find('>') {
            Some(j) if parse_time(&after[..j]).is_some() => rest = &after[j + 1..],
            _ => {
                out.push('<');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

fn parse_lrc(src: &str) -> Vec<(u64, String)> {
    let mut offset: i64 = 0;
    let mut out: Vec<(i64, String)> = Vec::new();
    for line in src.lines() {
        let mut rest = line.trim_start_matches('\u{feff}').trim();
        let mut times: Vec<i64> = Vec::new();
        while let Some(stripped) = rest.strip_prefix('[') {
            let Some(end) = stripped.find(']') else { break };
            let tag = &stripped[..end];
            if let Some(ms) = parse_time(tag) {
                times.push(ms);
            } else if let Some((k, v)) = tag.split_once(':') {
                if k.trim().eq_ignore_ascii_case("offset") {
                    offset = v.trim().trim_start_matches('+').parse().unwrap_or(0);
                }
            }
            rest = stripped[end + 1..].trim_start();
        }
        if times.is_empty() {
            continue;
        }
        let text = strip_word_stamps(rest).split_whitespace().collect::<Vec<_>>().join(" ");
        for t in times {
            out.push((t, text.clone()));
        }
    }
    // Positive offset = lyrics shown earlier.
    let mut v: Vec<(u64, String)> = out.into_iter().map(|(t, s)| ((t - offset).max(0) as u64, s)).collect();
    v.sort_by_key(|(t, _)| *t);
    // Collapse runs of empty lines, drop trailing empties.
    v.dedup_by(|b, a| a.1.is_empty() && b.1.is_empty());
    while v.last().is_some_and(|(_, s)| s.is_empty()) {
        v.pop();
    }
    if v.iter().all(|(_, s)| s.is_empty()) {
        v.clear();
    }
    v
}

// ---------------------------------------------------------------- drawing

fn with_alpha(c: Color32, a: f32) -> Color32 {
    let [r, g, b, al] = c.to_srgba_unmultiplied();
    Color32::from_rgba_unmultiplied(r, g, b, (al as f32 * a.clamp(0.0, 1.0)) as u8)
}

fn message(ui: &egui::Ui, rect: Rect, text: &str) {
    ui.painter_at(rect).text(rect.center(), Align2::CENTER_CENTER, text, f_semi(18.0), dim());
}

/// Draws the lyrics in `rect`. Returns Some(ms) when a synced line was clicked.
pub fn draw(ui: &mut egui::Ui, rect: Rect, state: &LyricsState, pos_ms: f64, accent: [f32; 3]) -> Option<f64> {
    draw_sized(ui, rect, state, pos_ms, accent, 26.0)
}

/// Same as `draw` with a custom line size (full-screen lyrics use ~40).
pub fn draw_sized(ui: &mut egui::Ui, rect: Rect, state: &LyricsState, pos_ms: f64, accent: [f32; 3], size: f32) -> Option<f64> {
    match state {
        LyricsState::Loading => message(ui, rect, "Sözler yükleniyor…"),
        LyricsState::NotFound => message(ui, rect, "Bu şarkı için söz bulunamadı"),
        LyricsState::Instrumental => message(ui, rect, "Enstrümantal"),
        LyricsState::Plain(text) => draw_plain(ui, rect, text),
        LyricsState::Synced(lines) => return draw_synced(ui, rect, lines, pos_ms, accent, size),
    }
    None
}

fn draw_plain(ui: &mut egui::Ui, rect: Rect, text: &str) {
    let pad = 24.0;
    let w = (rect.width() - pad * 2.0).max(40.0);
    ui.scope_builder(egui::UiBuilder::new().max_rect(rect), |ui| {
        ui.set_clip_rect(rect.intersect(ui.clip_rect()));
        egui::ScrollArea::vertical().id_salt("lyrics_plain").auto_shrink([false, false]).show(ui, |ui| {
            ui.add_space(pad);
            ui.horizontal(|ui| {
                ui.add_space(pad);
                let g = wrapped(ui, text, f_reg(18.0), dim(), w, usize::MAX);
                ui.label(g);
            });
            ui.add_space(pad);
        });
    });
}

fn draw_synced(ui: &mut egui::Ui, rect: Rect, lines: &Arc<Vec<(u64, String)>>, pos_ms: f64, accent: [f32; 3], size: f32) -> Option<f64> {
    if lines.is_empty() {
        message(ui, rect, "Bu şarkı için söz bulunamadı");
        return None;
    }
    let pad_x = 24.0;
    let gap = size * 0.6;
    let w = (rect.width() - pad_x * 2.0).max(40.0);
    let font = if size > 30.0 { f_serif(size) } else { f_semi(size) };

    // Current line = last line whose time has passed (None before the first).
    let pos = pos_ms.max(0.0) as u64;
    let cur = lines.partition_point(|(t, _)| *t <= pos).checked_sub(1);

    // Layout (egui caches galleys, so re-laying out each frame is cheap).
    let mut items = Vec::with_capacity(lines.len());
    let mut y = 0.0f32;
    for (_, text) in lines.iter() {
        let shown = if text.is_empty() { "♪" } else { text.as_str() };
        let g = wrapped(ui, shown, font.clone(), WHITE, w, usize::MAX);
        let h = g.size().y;
        items.push((y, h, g));
        y += h + gap;
    }

    // Keep the current line's centre ~40% from the top.
    let anchor = rect.height() * 0.4;
    let ci = cur.unwrap_or(0);
    let target = items[ci].0 + items[ci].1 * 0.5 - anchor;
    let anim_id = ui.scope_id().with(("lyrics_scroll", Arc::as_ptr(lines) as usize));
    let scroll = ui.ctx().animate_value_with_time(anim_id, target, 0.45);

    let painter = ui.painter_at(rect);
    let accent_c = rgb(accent);
    let fade = 56.0f32.min(rect.height() * 0.2);
    let mut clicked = None;

    for (i, (ly, h, g)) in items.iter().enumerate() {
        let top = rect.top() + ly - scroll;
        if top + h < rect.top() || top > rect.bottom() {
            continue;
        }
        let lr = Rect::from_min_size(Pos2::new(rect.left() + pad_x, top), Vec2::new(w, *h));
        let hit = lr.expand2(Vec2::new(8.0, gap * 0.5)).intersect(rect);
        let resp = ui.interact(hit, ui.scope_id().with(("lyrics_line", i)), Sense::click());
        let is_cur = Some(i) == cur;
        let mut col = if is_cur {
            WHITE
        } else {
            let dist = cur.map_or(i + 1, |c| c.abs_diff(i));
            if dist <= 2 { dim() } else { faint() }
        };
        if resp.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            if !is_cur {
                col = accent_c.lerp_to_gamma(WHITE, 0.35);
            }
        }
        // Soft fade at the top and bottom edges.
        let mid = top + h * 0.5;
        let edge = (mid - rect.top()).min(rect.bottom() - mid);
        let a = if fade > 0.0 { (edge / fade).clamp(0.15, 1.0) } else { 1.0 };
        painter.galley_with_override_text_color(lr.min, g.clone(), with_alpha(col, a));
        if resp.clicked() {
            clicked = Some(lines[i].0 as f64);
        }
    }
    clicked
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lrc_basic() {
        let src = "[ar:X]\n[offset:+500]\n[00:01.00][00:10.5]Hello <00:01.20>world\n\n[00:05.00]\n[00:06.00]\n[01:02.345]Bye\nnot a line";
        let v = parse_lrc(src);
        let want: Vec<(u64, String)> = vec![(500, "Hello world".into()), (4500, "".into()), (10000, "Hello world".into()), (61845, "Bye".into())];
        assert_eq!(v, want);
    }
}
