//! "Yeni çıkanlar": new albums and singles from the artists the user follows.
//!
//! Spotify no longer gives Development Mode apps Release Radar or
//! /browse/new-releases, so Mood builds its own list:
//! - followed artists (`/me/following?type=artist`, cursor paging), topped up
//!   with the user's top artists when they follow fewer than ten
//! - each artist's newest albums and singles (`/artists/{id}/albums`), one
//!   request per artist with a short pause in between
//! - releases from the last 30 days, deduplicated, newest first, at most 30
//!
//! Runs on a background thread at most every 12 hours; the result and the ids
//! the user has already seen live in `%LOCALAPPDATA%\Muzik\new_releases.json`
//! so the section shows instantly at startup. A 403/404 (endpoint closed for
//! Development Mode apps) just hides the section; it is logged once per try.

use crate::webapi::{log, Api, Card, Kind};
use crate::*;
use eframe::egui::{self, Align2, Color32, Rect, Sense, Vec2};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// refresh at most this often
const TTL_SECS: i64 = 12 * 3600;
/// after a failed / rate-limited run
const RETRY_SECS: i64 = 3600;
/// how far back a release counts as new
const WINDOW_DAYS: i64 = 30;
const MAX_ITEMS: usize = 30;
const MAX_ARTISTS: usize = 100;
/// pages of 50 followed artists
const MAX_FOLLOW_PAGES: usize = 4;
/// pause between artist requests
const ARTIST_GAP: Duration = Duration::from_millis(300);
/// seen ids kept on disk
const MAX_SEEN: usize = 500;

#[derive(Clone, Debug, PartialEq, Default)]
pub struct Release {
    pub id: String,
    pub name: String,
    pub artist: String,
    pub image: String,
    /// Spotify album_type: "album", "single", "compilation"
    pub kind: String,
    /// release day, days since 1970-01-01
    pub day: i64,
}

impl Release {
    fn to_json(&self) -> Value {
        json!({"id": self.id, "name": self.name, "artist": self.artist, "image": self.image, "kind": self.kind, "day": self.day})
    }
    fn from_json(v: &Value) -> Option<Release> {
        Some(Release {
            id: v["id"].as_str()?.to_string(),
            name: v["name"].as_str().unwrap_or("").to_string(),
            artist: v["artist"].as_str().unwrap_or("").to_string(),
            image: v["image"].as_str().unwrap_or("").to_string(),
            kind: v["kind"].as_str().unwrap_or("album").to_string(),
            day: v["day"].as_i64()?,
        })
    }
}

#[derive(Default)]
struct Inner {
    items: Vec<Release>,
    /// unix seconds of the last finished refresh (0 = never)
    fetched_at: i64,
    /// don't try again before this (unix seconds)
    retry_at: i64,
    /// a refresh has succeeded before (no toast on the very first one)
    ok_once: bool,
    /// ids the user has already been shown (oldest first)
    seen: Vec<String>,
    /// ids that were unseen when this session got them: they get the badge
    fresh: HashSet<String>,
}

impl Inner {
    fn to_json(&self) -> Value {
        json!({
            "fetched_at": self.fetched_at,
            "retry_at": self.retry_at,
            "ok_once": self.ok_once,
            "items": self.items.iter().map(Release::to_json).collect::<Vec<_>>(),
            "seen": self.seen,
        })
    }
    fn from_json(v: &Value) -> Inner {
        let items: Vec<Release> = v["items"].as_array().map(|a| a.iter().filter_map(Release::from_json).collect()).unwrap_or_default();
        let seen: Vec<String> = v["seen"].as_array().map(|a| a.iter().filter_map(|s| s.as_str().map(String::from)).collect()).unwrap_or_default();
        let fresh = unseen_ids(&items, &seen);
        Inner { items, fetched_at: v["fetched_at"].as_i64().unwrap_or(0), retry_at: v["retry_at"].as_i64().unwrap_or(0), ok_once: v["ok_once"].as_bool().unwrap_or(false), seen, fresh }
    }
}

pub struct NewReleases {
    api: Arc<Api>,
    ctx: egui::Context,
    inner: Arc<Mutex<Inner>>,
    running: Arc<AtomicBool>,
    next_check: Instant,
    expanded: bool,
}

static SAVE_LOCK: Mutex<()> = Mutex::new(());

fn path() -> std::path::PathBuf {
    crate::soloist::data_dir().join("new_releases.json")
}

fn unix_now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

fn save(inner: &Mutex<Inner>) {
    let _g = SAVE_LOCK.lock().unwrap();
    let s = inner.lock().unwrap().to_json().to_string();
    let p = path();
    if let Some(d) = p.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let tmp = p.with_extension("json.tmp");
    if std::fs::write(&tmp, s).is_ok() {
        let _ = std::fs::rename(&tmp, &p);
    }
}

impl NewReleases {
    pub fn new(api: Arc<Api>, ctx: egui::Context) -> NewReleases {
        let inner = std::fs::read_to_string(path()).ok().and_then(|s| serde_json::from_str::<Value>(&s).ok()).map(|v| Inner::from_json(&v)).unwrap_or_default();
        NewReleases {
            api,
            ctx,
            inner: Arc::new(Mutex::new(inner)),
            running: Arc::new(AtomicBool::new(false)),
            // let the startup loads (library, mixes) go first
            next_check: Instant::now() + Duration::from_secs(20),
            expanded: false,
        }
    }

    /// Called every frame: starts a background refresh when the cache is
    /// older than 12 hours (checks once a minute).
    pub fn tick(&mut self) {
        let now = Instant::now();
        if now < self.next_check {
            return;
        }
        self.next_check = now + Duration::from_secs(60);
        if self.running.load(Ordering::Relaxed) || !self.api.store.lock().unwrap().logged_in {
            return;
        }
        let t = unix_now();
        let due = {
            let g = self.inner.lock().unwrap();
            t - g.fetched_at >= TTL_SECS && t >= g.retry_at
        };
        if !due {
            return;
        }
        self.running.store(true, Ordering::Relaxed);
        let (api, ctx, inner, running) = (self.api.clone(), self.ctx.clone(), self.inner.clone(), self.running.clone());
        let spawned = std::thread::Builder::new().name("new-releases".into()).spawn(move || {
            refresh(&api, &inner);
            running.store(false, Ordering::Relaxed);
            ctx.request_repaint();
        });
        if spawned.is_err() {
            self.running.store(false, Ordering::Relaxed);
        }
    }

    /// Releases to show and whether each one gets the "Yeni" badge.
    fn snapshot(&self) -> Vec<(Release, bool)> {
        let g = self.inner.lock().unwrap();
        g.items.iter().map(|r| (r.clone(), g.fresh.contains(&r.id))).collect()
    }

    /// Remember these ids as seen (on disk); the badge stays for this session.
    fn mark_shown(&self, ids: &[String]) {
        let changed = {
            let mut g = self.inner.lock().unwrap();
            let before = g.seen.len();
            for id in ids {
                if !g.seen.contains(id) {
                    g.seen.push(id.clone());
                }
            }
            let n = g.seen.len();
            if n > MAX_SEEN {
                g.seen.drain(..n - MAX_SEEN);
            }
            g.seen.len() != before
        };
        if changed {
            let inner = self.inner.clone();
            std::thread::spawn(move || save(&inner));
        }
    }
}

// ---------------------------------------------------------------- fetching

enum Fail {
    /// 403/404: closed for this app
    Blocked,
    /// network trouble or rate limit that outlasted the retries
    Later,
}

fn classify(e: &str) -> Fail {
    if e.contains("(403") || e.contains("(404)") {
        Fail::Blocked
    } else {
        Fail::Later
    }
}

fn refresh(api: &Arc<Api>, inner: &Arc<Mutex<Inner>>) {
    let t = unix_now();
    let today = t.div_euclid(86400);
    match fetch(api, today) {
        Ok(list) => {
            let toast = {
                let mut g = inner.lock().unwrap();
                let first_run = !g.ok_once;
                let old: HashSet<String> = g.items.iter().map(|r| r.id.clone()).collect();
                let brand_new: Vec<&Release> = list.iter().filter(|r| !old.contains(&r.id) && !g.seen.contains(&r.id)).collect();
                let toast = if first_run { None } else { toast_text(&brand_new) };
                let fresh = unseen_ids(&list, &g.seen);
                g.fresh.extend(fresh);
                g.items = list;
                g.fetched_at = t;
                g.retry_at = 0;
                g.ok_once = true;
                toast
            };
            save(inner);
            if let Some(msg) = toast {
                api.toast(msg);
            }
        }
        Err(Fail::Blocked) => {
            // keep whatever was cached; try again after the normal interval
            let mut g = inner.lock().unwrap();
            g.fetched_at = t;
            g.retry_at = 0;
            drop(g);
            save(inner);
        }
        Err(Fail::Later) => {
            inner.lock().unwrap().retry_at = t + RETRY_SECS;
            save(inner);
        }
    }
}

/// Followed artists, topped up with top artists when there are few.
fn artists(api: &Api) -> Result<Vec<(String, String)>, Fail> {
    let mut out: Vec<(String, String)> = Vec::new();
    let mut follow_err = None;
    let mut url = "/me/following?type=artist&limit=50".to_string();
    for _ in 0..MAX_FOLLOW_PAGES {
        match api.get(&url) {
            Ok(v) => {
                let a = &v["artists"];
                for it in a["items"].as_array().into_iter().flatten() {
                    if let (Some(id), Some(name)) = (it["id"].as_str(), it["name"].as_str()) {
                        out.push((id.to_string(), name.to_string()));
                    }
                }
                match a["cursors"]["after"].as_str() {
                    Some(after) if !after.is_empty() && a["next"].is_string() => url = format!("/me/following?type=artist&limit=50&after={}", crate::webapi::enc(after)),
                    _ => break,
                }
            }
            Err(e) => {
                log(&format!("new releases: followed artists unavailable: {e}"));
                follow_err = Some(classify(&e));
                break;
            }
        }
    }
    if matches!(follow_err, Some(Fail::Later)) && out.is_empty() {
        return Err(Fail::Later);
    }
    if out.len() < 10 {
        match api.get("/me/top/artists?limit=20&time_range=medium_term") {
            Ok(v) => {
                for it in v["items"].as_array().into_iter().flatten() {
                    if let (Some(id), Some(name)) = (it["id"].as_str(), it["name"].as_str()) {
                        if !out.iter().any(|a| a.0 == id) {
                            out.push((id.to_string(), name.to_string()));
                        }
                    }
                }
            }
            Err(e) => log(&format!("new releases: top artists unavailable: {e}")),
        }
    }
    if out.is_empty() {
        return Err(follow_err.unwrap_or(Fail::Blocked));
    }
    out.truncate(MAX_ARTISTS);
    Ok(out)
}

fn fetch(api: &Api, today: i64) -> Result<Vec<Release>, Fail> {
    let list = artists(api)?;
    let mut cands = Vec::new();
    let mut ok = 0usize;
    for (i, (id, _name)) in list.iter().enumerate() {
        if i > 0 {
            std::thread::sleep(ARTIST_GAP);
        }
        let v = match api.get(&format!("/artists/{}/albums?include_groups=album,single&limit=10", crate::webapi::enc(id))) {
            Ok(v) => v,
            Err(e) => match classify(&e) {
                // one removed artist: skip it
                Fail::Blocked if e.contains("(404)") && ok > 0 => continue,
                Fail::Blocked if ok == 0 => {
                    log(&format!("new releases: artist albums unavailable: {e}"));
                    return Err(Fail::Blocked);
                }
                // closed half way or rate limited: stop, keep the old list
                f => {
                    log(&format!("new releases: stopped after {ok} artists: {e}"));
                    return Err(f);
                }
            },
        };
        ok += 1;
        let items = v["items"].as_array().cloned().unwrap_or_default();
        let has_single = items.iter().any(|a| a["album_type"].as_str() == Some("single"));
        cands.extend(items.iter().filter_map(parse_album));
        // albums come before singles: an artist with many albums can hide a
        // fresh single past the first page
        let total = v["total"].as_u64().unwrap_or(0) as usize;
        if !has_single && total > items.len() {
            std::thread::sleep(ARTIST_GAP);
            if let Ok(v) = api.get(&format!("/artists/{}/albums?include_groups=single&limit=10", crate::webapi::enc(id))) {
                cands.extend(v["items"].as_array().into_iter().flatten().filter_map(parse_album));
            }
        }
    }
    Ok(select(cands, today))
}

// ---------------------------------------------------------------- pure logic

/// Days since 1970-01-01 of a civil date (proleptic Gregorian).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

/// Spotify `release_date` + `release_date_precision` → day number.
/// Month precision counts as the 1st; year precision is too vague (None).
pub fn parse_release(date: &str, precision: &str) -> Option<i64> {
    let parts: Vec<&str> = date.trim().split('-').collect();
    let precision = if precision.is_empty() {
        match parts.len() {
            3 => "day",
            2 => "month",
            _ => "year",
        }
    } else {
        precision
    };
    let num = |i: usize| parts.get(i).and_then(|p| p.parse::<i64>().ok());
    let y = num(0).filter(|y| (1900..=9999).contains(y))?;
    let (m, d) = match precision {
        "day" => (num(1)?, num(2)?),
        "month" => (num(1)?, 1),
        _ => return None,
    };
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    Some(days_from_civil(y, m, d))
}

fn parse_album(a: &Value) -> Option<Release> {
    let id = a["id"].as_str().filter(|s| !s.is_empty())?;
    let day = parse_release(a["release_date"].as_str()?, a["release_date_precision"].as_str().unwrap_or(""))?;
    let artists: Vec<&str> = a["artists"].as_array().into_iter().flatten().filter_map(|x| x["name"].as_str()).take(2).collect();
    let imgs = a["images"].as_array().cloned().unwrap_or_default();
    // ~300 px is enough for a card
    let image = imgs.get(1).or(imgs.first()).and_then(|i| i["url"].as_str()).unwrap_or("").to_string();
    Some(Release {
        id: id.to_string(),
        name: a["name"].as_str().unwrap_or("").to_string(),
        artist: artists.join(", "),
        image,
        kind: a["album_type"].as_str().unwrap_or("album").to_string(),
        day,
    })
}

/// Last `WINDOW_DAYS` days (nothing unreleased), one entry per id and per
/// artist+title (the same release under several market ids), newest first.
pub fn select(mut cands: Vec<Release>, today: i64) -> Vec<Release> {
    cands.retain(|r| r.day <= today && today - r.day <= WINDOW_DAYS);
    cands.sort_by(|a, b| b.day.cmp(&a.day).then_with(|| a.artist.cmp(&b.artist)).then_with(|| a.name.cmp(&b.name)));
    let mut ids = HashSet::new();
    let mut keys = HashSet::new();
    cands.retain(|r| {
        let key = (r.artist.to_lowercase(), r.name.trim().to_lowercase());
        ids.insert(r.id.clone()) && keys.insert(key)
    });
    cands.truncate(MAX_ITEMS);
    cands
}

fn unseen_ids(items: &[Release], seen: &[String]) -> HashSet<String> {
    items.iter().filter(|r| !seen.contains(&r.id)).map(|r| r.id.clone()).collect()
}

/// One toast per refresh, summarised when several releases are new.
pub fn toast_text(new: &[&Release]) -> Option<String> {
    let first = new.first()?;
    Some(match new.len() {
        1 => format!("Yeni çıkan: {} – {}", first.artist, first.name),
        n => format!("Yeni çıkan: {} – {} ve {} yayın daha", first.artist, first.name, n - 1),
    })
}

pub fn kind_label(kind: &str) -> &'static str {
    match kind {
        "single" => "Tekli",
        "compilation" => "Derleme",
        _ => "Albüm",
    }
}

pub fn ago(day: i64, today: i64) -> String {
    match today - day {
        i64::MIN..=0 => "Bugün".into(),
        1 => "Dün".into(),
        n @ 2..=6 => format!("{n} gün önce"),
        n => format!("{} hafta önce", n / 7),
    }
}

// ---------------------------------------------------------------- home section

impl App {
    /// "Yeni çıkanlar" on the home page (hidden while there is nothing to show).
    pub(crate) fn new_releases_section(&mut self, ui: &mut egui::Ui, uid: &str) {
        let list = self.new_rel.snapshot();
        if list.is_empty() {
            return;
        }
        let today = unix_now().div_euclid(86400);
        let w = ui.available_width();
        let gap = 18.0;
        // same column maths as `card_grid`
        let cols = ((w + gap) / (190.0 + gap)).floor().max(1.0) as usize;
        let cw = (w - gap * (cols as f32 - 1.0)) / cols as f32;
        let ch = cw + 62.0;
        let max = if self.new_rel.expanded { list.len() } else { cols.min(list.len()) };

        ui.add_space(26.0);
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new("Yeni çıkanlar").font(f_serif(27.0)).color(WHITE));
            if list.len() > cols {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let txt = if self.new_rel.expanded { "Daha az göster" } else { "Tümünü göster" };
                    let g = wrapped(ui, txt, f_semi(13.0), dim(), 300.0, 1);
                    let (r, resp) = ui.allocate_exact_size(g.size(), Sense::click());
                    let col = if resp.hovered() { WHITE } else { dim() };
                    ui.painter().text(r.left_center(), Align2::LEFT_CENTER, txt, f_semi(13.0), col);
                    if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                        self.new_rel.expanded = !self.new_rel.expanded;
                    }
                });
            }
        });
        ui.add_space(10.0);

        let cards: Vec<Card> = list
            .iter()
            .take(max)
            .map(|(r, _)| Card {
                kind: Kind::Album,
                id: r.id.clone(),
                uri: format!("spotify:album:{}", r.id),
                name: r.name.clone(),
                sub: format!("{} · {} · {}", r.artist, kind_label(&r.kind), ago(r.day, today)),
                image: r.image.clone(),
                ..Default::default()
            })
            .collect();
        let top = ui.cursor().min;
        let salt = "new-rel";
        self.card_grid(ui, salt, &cards, max, uid);

        // "Yeni" badges on top of the covers (same lift as the card)
        let accent = rgb(self.accent);
        let grid_min = top + Vec2::new(0.0, 8.0);
        let mut shown = Vec::new();
        for (i, (r, fresh)) in list.iter().take(max).enumerate() {
            let cell = Rect::from_min_size(grid_min + Vec2::new((i % cols) as f32 * (cw + gap), (i / cols) as f32 * (ch + gap)), Vec2::new(cw, ch));
            if !ui.is_rect_visible(cell) {
                continue;
            }
            shown.push(r.id.clone());
            if !*fresh {
                continue;
            }
            let hover = ui.rect_contains_pointer(cell);
            let lift = ui.ctx().animate_bool_with_time(ui.make_persistent_id((salt, i, "lift")), hover, 0.18);
            let font = f_semi(11.0);
            let g = ui.painter().layout_no_wrap("YENİ".into(), font, Color32::from_rgb(14, 12, 18));
            let pill = Rect::from_min_size(cell.min + Vec2::new(8.0, 8.0 - 4.0 * lift), g.size() + Vec2::new(14.0, 6.0));
            ui.painter().rect_filled(pill.translate(Vec2::new(0.0, 1.5)), pill.height() / 2.0, Color32::from_black_alpha(70));
            ui.painter().rect_filled(pill, pill.height() / 2.0, accent);
            let fg = if 0.2126 * accent.r() as f32 + 0.7152 * accent.g() as f32 + 0.0722 * accent.b() as f32 > 150.0 { Color32::from_rgb(14, 12, 18) } else { WHITE };
            ui.painter().text(pill.center(), Align2::CENTER_CENTER, "YENİ", f_semi(11.0), fg);
        }
        if !shown.is_empty() {
            self.new_rel.mark_shown(&shown);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rel(id: &str, artist: &str, name: &str, day: i64) -> Release {
        Release { id: id.into(), name: name.into(), artist: artist.into(), image: String::new(), kind: "single".into(), day }
    }

    #[test]
    fn civil_days() {
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(days_from_civil(2000, 3, 1), 11017);
        assert_eq!(days_from_civil(2026, 11, 29) - days_from_civil(2026, 10, 30), 30);
        assert_eq!(days_from_civil(2024, 3, 1) - days_from_civil(2024, 2, 28), 2); // leap year
    }

    #[test]
    fn release_precision() {
        let d = days_from_civil(2026, 11, 20);
        assert_eq!(parse_release("2026-11-20", "day"), Some(d));
        assert_eq!(parse_release("2026-11-20", ""), Some(d));
        assert_eq!(parse_release("2026-11", "month"), Some(days_from_civil(2026, 11, 1)));
        assert_eq!(parse_release("2026-11", ""), Some(days_from_civil(2026, 11, 1)));
        assert_eq!(parse_release("2026", "year"), None);
        assert_eq!(parse_release("2026", ""), None);
        assert_eq!(parse_release("garbage", "day"), None);
        assert_eq!(parse_release("2026-13-01", "day"), None);
        assert_eq!(parse_release("0000-00-00", "day"), None);
    }

    #[test]
    fn parse_album_json() {
        let v = json!({
            "id": "abc", "name": "Yeni Şarkı", "album_type": "single",
            "release_date": "2026-11-25", "release_date_precision": "day",
            "artists": [{"name": "Sezen Aksu"}, {"name": "Tarkan"}, {"name": "Üçüncü"}],
            "images": [{"url": "big"}, {"url": "mid"}, {"url": "small"}]
        });
        let r = parse_album(&v).unwrap();
        assert_eq!(r.id, "abc");
        assert_eq!(r.artist, "Sezen Aksu, Tarkan");
        assert_eq!(r.image, "mid");
        assert_eq!(r.kind, "single");
        assert_eq!(r.day, days_from_civil(2026, 11, 25));
        assert!(parse_album(&json!({"id": "x", "release_date": "2026", "release_date_precision": "year"})).is_none());
    }

    #[test]
    fn select_filters_dedupes_sorts() {
        let today = days_from_civil(2026, 11, 29);
        let c = vec![
            rel("old", "A", "Eski", today - 31),
            rel("edge", "A", "Sınır", today - 30),
            rel("future", "A", "Gelecek", today + 3),
            rel("n1", "B", "Bir", today - 2),
            rel("n1", "B", "Bir", today - 2),
            rel("n1-other-market", "b", "Bir ", today - 2),
            rel("n0", "C", "Bugün", today),
        ];
        let s = select(c, today);
        let ids: Vec<&str> = s.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids, vec!["n0", "n1", "edge"]);
    }

    #[test]
    fn select_caps() {
        let today = 20000;
        let c: Vec<Release> = (0..50).map(|i| rel(&format!("id{i}"), "A", &format!("t{i}"), today - (i % 20))).collect();
        let s = select(c, today);
        assert_eq!(s.len(), MAX_ITEMS);
        assert!(s.windows(2).all(|w| w[0].day >= w[1].day));
    }

    #[test]
    fn toast_and_labels() {
        let a = rel("1", "Duman", "Yeni", 0);
        let b = rel("2", "Mor ve Ötesi", "Tek", 0);
        assert_eq!(toast_text(&[]), None);
        assert_eq!(toast_text(&[&a]).unwrap(), "Yeni çıkan: Duman – Yeni");
        assert_eq!(toast_text(&[&a, &b]).unwrap(), "Yeni çıkan: Duman – Yeni ve 1 yayın daha");
        assert_eq!(kind_label("single"), "Tekli");
        assert_eq!(kind_label("album"), "Albüm");
        assert_eq!(ago(10, 10), "Bugün");
        assert_eq!(ago(9, 10), "Dün");
        assert_eq!(ago(7, 10), "3 gün önce");
        assert_eq!(ago(0, 14), "2 hafta önce");
    }

    #[test]
    fn json_roundtrip_and_fresh() {
        let mut g = Inner::default();
        g.items = vec![rel("1", "A", "x", 5), rel("2", "B", "y", 4)];
        g.seen = vec!["1".into()];
        g.fetched_at = 42;
        let back = Inner::from_json(&g.to_json());
        assert_eq!(back.items, g.items);
        assert_eq!(back.fetched_at, 42);
        assert_eq!(back.fresh, ["2".to_string()].into_iter().collect());
    }
}
