//! "Akıllı listeler": lists filled from Mood's own listening history
//! (`history.jsonl`, see stats.rs) and the liked songs.
//!
//! The UI thread only takes a snapshot (shared strings, no disk) when the
//! inputs changed, and at most every [`MIN_GAP`]; the ranking runs on a
//! worker thread and the result is cached in [`STATE`]. Without a change the
//! lists are still refreshed every [`MAX_AGE`] (the time windows move).

use crate::local_lists as ll;
use crate::webapi::{Store, TrackRow};
use crate::*;
use std::collections::{HashMap, HashSet};

const DAY: i64 = 86_400;
const TOP: usize = 50;
const MIN_GAP: Duration = Duration::from_secs(30);
const MAX_AGE: Duration = Duration::from_secs(300);

/// One recorded play (copied out of stats.rs; the strings are shared).
#[derive(Clone, Debug, Default)]
pub struct Play {
    pub ts: i64,
    pub uri: Arc<str>,
    pub name: Arc<str>,
    pub artists: Arc<str>,
    pub album: Arc<str>,
    pub album_id: Arc<str>,
    pub image: Arc<str>,
    pub dur: u64,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum SmartKind {
    Favorites,
    LikedUnplayed,
    Forgotten,
    Repeat,
}

impl SmartKind {
    pub const ALL: [SmartKind; 4] = [SmartKind::Favorites, SmartKind::LikedUnplayed, SmartKind::Forgotten, SmartKind::Repeat];

    fn idx(self) -> usize {
        self as usize
    }

    pub fn title(self) -> &'static str {
        match self {
            SmartKind::Favorites => "Son 30 günün favorileri",
            SmartKind::LikedUnplayed => "Beğenip hiç dinlemediklerin",
            SmartKind::Forgotten => "Unuttukların",
            SmartKind::Repeat => "Tekrar tekrar",
        }
    }

    fn about(self) -> &'static str {
        match self {
            SmartKind::Favorites => "Son 30 günde en az iki kez dinlediğin şarkılar, en çok dinlenenden başlayarak",
            SmartKind::LikedUnplayed => "Beğendiğin ama Mood'da hiç dinlemediğin şarkılar, en eski beğeniden başlayarak",
            SmartKind::Forgotten => "90 günden önce çok dinlediğin, son 60 günde hiç açmadığın şarkılar",
            SmartKind::Repeat => "Tüm zamanların en çok dinlediklerin",
        }
    }

    fn hue(self, accent: [f32; 3]) -> Color32 {
        let base = rgb(accent);
        let mix = |c: Color32, k: [u8; 3]| Color32::from_rgb(((c.r() as u16 + k[0] as u16) / 2) as u8, ((c.g() as u16 + k[1] as u16) / 2) as u8, ((c.b() as u16 + k[2] as u16) / 2) as u8);
        match self {
            SmartKind::Favorites => mix(base, [255, 150, 90]),
            SmartKind::LikedUnplayed => mix(base, [255, 90, 150]),
            SmartKind::Forgotten => mix(base, [110, 150, 255]),
            SmartKind::Repeat => mix(base, [120, 230, 170]),
        }
    }
}

/// Computed lists (the rows are ready for the track table).
#[derive(Default)]
pub struct Lists {
    rows: [Vec<TrackRow>; 4],
    /// days since the first recorded play (0 = nothing recorded yet)
    span_days: i64,
    liked_total: usize,
}

impl Lists {
    fn empty_text(&self, k: SmartKind) -> String {
        const MORE: &str = "Mood daha çok dinleme verisi topladıkça dolacak.";
        let since = if self.span_days > 0 { format!("Mood dinlediklerini {} gündür kaydediyor. ", self.span_days) } else { "Mood henüz bir dinleme kaydetmedi. ".to_string() };
        match k {
            SmartKind::Favorites => format!("Son 30 günde iki kez dinlediğin bir şarkı yok. {since}{MORE}"),
            SmartKind::LikedUnplayed if self.liked_total == 0 => "Beğendiğin şarkılar yüklenince bu liste dolacak.".into(),
            SmartKind::LikedUnplayed => "Beğendiğin her şarkıyı Mood'da en az bir kez dinlemişsin.".into(),
            SmartKind::Forgotten => format!("Bu liste için 90 günden eski dinlemeler gerekiyor. {since}{MORE}"),
            SmartKind::Repeat => format!("Bir şarkıyı en az üç kez dinlediğinde burada görünür. {since}{MORE}"),
        }
    }
}

// ------------------------------------------------------------ ranking (pure)

/// Per-track numbers over the whole history.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TrackAgg {
    pub total: u32,
    /// plays in the last 30 days
    pub recent: u32,
    /// plays older than 90 days
    pub old: u32,
    pub last_ts: i64,
    /// most plays on a single (UTC) day
    pub best_day: u32,
}

pub fn aggregate(plays: &[Play], now: i64) -> HashMap<Arc<str>, TrackAgg> {
    let mut m: HashMap<Arc<str>, TrackAgg> = HashMap::new();
    let mut per_day: HashMap<(&str, i64), u32> = HashMap::new();
    for p in plays {
        if p.uri.is_empty() {
            continue;
        }
        let a = m.entry(p.uri.clone()).or_default();
        a.total += 1;
        if p.ts >= now - 30 * DAY {
            a.recent += 1;
        }
        if p.ts < now - 90 * DAY {
            a.old += 1;
        }
        a.last_ts = a.last_ts.max(p.ts);
        let d = per_day.entry((&p.uri, p.ts.div_euclid(DAY))).or_default();
        *d += 1;
        a.best_day = a.best_day.max(*d);
    }
    m
}

fn ranked(aggs: &HashMap<Arc<str>, TrackAgg>, keep: impl Fn(&TrackAgg) -> bool, key: impl Fn(&TrackAgg) -> (u32, u32, i64)) -> Vec<Arc<str>> {
    let mut v: Vec<(&Arc<str>, &TrackAgg)> = aggs.iter().filter(|(_, a)| keep(a)).collect();
    v.sort_by(|x, y| key(y.1).cmp(&key(x.1)).then_with(|| x.0.cmp(y.0)));
    v.into_iter().take(TOP).map(|(u, _)| u.clone()).collect()
}

/// Most played in the last 30 days (at least 2 plays), top 50.
pub fn rank_favorites(aggs: &HashMap<Arc<str>, TrackAgg>) -> Vec<Arc<str>> {
    ranked(aggs, |a| a.recent >= 2, |a| (a.recent, a.total, a.last_ts))
}

/// ≥ 5 plays more than 90 days ago and none in the last 60 days.
pub fn rank_forgotten(aggs: &HashMap<Arc<str>, TrackAgg>, now: i64) -> Vec<Arc<str>> {
    ranked(aggs, |a| a.old >= 5 && a.last_ts < now - 60 * DAY, |a| (a.old, a.total, a.last_ts))
}

/// Most plays of all time (at least 3), ties broken by the best single day.
pub fn rank_repeat(aggs: &HashMap<Arc<str>, TrackAgg>) -> Vec<Arc<str>> {
    ranked(aggs, |a| a.total >= 3, |a| (a.total, a.best_day, a.last_ts))
}

/// Liked tracks never played, oldest like first (`liked` is newest first, as
/// Spotify returns it; `added` unknown keeps that order, after the known ones).
/// Returns indices into `liked`, at most 50.
pub fn liked_unplayed(liked: &[(&str, Option<i64>)], played: &HashSet<&str>) -> Vec<usize> {
    let mut v: Vec<usize> = (0..liked.len()).rev().filter(|&i| !played.contains(liked[i].0)).collect();
    v.sort_by_key(|&i| liked[i].1.unwrap_or(i64::MAX));
    v.truncate(TOP);
    v
}

// ------------------------------------------------------------ building rows

struct Input {
    plays: Vec<Play>,
    /// Spotify + Mood (YouTube) likes, newest first, with the like time (s)
    liked: Vec<(TrackRow, Option<i64>)>,
    now: i64,
}

fn row_of_play(p: &Play) -> TrackRow {
    TrackRow {
        uri: p.uri.to_string(),
        name: p.name.to_string(),
        artists: p.artists.split(", ").map(str::trim).filter(|s| !s.is_empty()).map(|s| (s.to_string(), String::new())).collect(),
        album: p.album.to_string(),
        album_id: p.album_id.to_string(),
        image: p.image.to_string(),
        image_large: p.image.to_string(),
        duration_ms: p.dur,
    }
}

fn compute(inp: Input) -> Lists {
    let aggs = aggregate(&inp.plays, inp.now);
    // newest metadata of each track (with artwork when some play has it)
    let mut meta: HashMap<&str, &Play> = HashMap::new();
    for p in &inp.plays {
        let e = meta.entry(&p.uri).or_insert(p);
        if !p.image.is_empty() || e.image.is_empty() {
            *e = p;
        }
    }
    let liked_by_uri: HashMap<&str, &TrackRow> = inp.liked.iter().map(|(r, _)| (r.uri.as_str(), r)).collect();
    let rows = |uris: Vec<Arc<str>>| -> Vec<TrackRow> {
        uris.iter()
            .filter(|u| !crate::webapi::is_unplayable(u))
            .filter_map(|u| match liked_by_uri.get(&**u) {
                Some(r) => Some((*r).clone()),
                None => meta.get(&**u).map(|p| row_of_play(p)),
            })
            .collect()
    };
    let played: HashSet<&str> = aggs.keys().map(|k| &**k).collect();
    let playable: Vec<&(TrackRow, Option<i64>)> = inp.liked.iter().filter(|(r, _)| !crate::webapi::is_unplayable(&r.uri)).collect();
    let keys: Vec<(&str, Option<i64>)> = playable.iter().map(|(r, t)| (r.uri.as_str(), *t)).collect();
    let unplayed = liked_unplayed(&keys, &played).into_iter().map(|i| playable[i].0.clone()).collect();
    let first = inp.plays.iter().map(|p| p.ts).min();
    Lists {
        rows: [rows(rank_favorites(&aggs)), unplayed, rows(rank_forgotten(&aggs, inp.now)), rows(rank_repeat(&aggs))],
        span_days: first.map_or(0, |f| ((inp.now - f) / DAY).max(1)),
        liked_total: inp.liked.len(),
    }
}

// ------------------------------------------------------------ cache

type Key = (Option<(usize, i64)>, usize, bool, usize);

#[derive(Default)]
struct State {
    lists: Option<Arc<Lists>>,
    busy: bool,
    started: Option<Instant>,
    key: Option<Key>,
    /// list the current playback was started from
    playing: Option<SmartKind>,
    saving: bool,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

fn with<R>(f: impl FnOnce(&mut State) -> R) -> R {
    let mut g = STATE.lock().unwrap_or_else(|e| e.into_inner());
    f(g.get_or_insert_with(State::default))
}

fn unix_now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// Starts a recompute on a worker when the inputs changed (or the cache is
/// old). Cheap when nothing is due: a few comparisons.
fn refresh(ctx: &egui::Context, stats: Option<&crate::stats::Stats>, store: &Store) {
    let Some(stats) = stats else { return };
    let Some(ver) = stats.version() else { return };
    let yt_likes = ll::like_rows();
    let key: Key = (Some(ver), store.liked.len(), store.liked_loading, yt_likes.len());
    let due = with(|s| {
        if s.busy {
            return false;
        }
        let age = s.started.map(|t| t.elapsed());
        let changed = s.key != Some(key);
        let due = s.lists.is_none() || age.is_none_or(|a| a >= MAX_AGE) || (changed && age.is_none_or(|a| a >= MIN_GAP));
        if due {
            s.busy = true;
            s.started = Some(Instant::now());
            s.key = Some(key);
        }
        due
    });
    if !due {
        if with(|s| s.key != Some(key) && !s.busy) {
            // changed while throttled: come back when the gap is over
            ctx.request_repaint_after(MIN_GAP);
        }
        return;
    }
    let mut liked: Vec<(TrackRow, Option<i64>)> = store.liked.iter().map(|r| (r.clone(), crate::webapi::added_at(&r.uri))).collect();
    // Mood's YouTube likes (newest first, like Spotify's)
    let mut yt: Vec<(TrackRow, Option<i64>)> = yt_likes.iter().map(|(r, ms)| (r.clone(), Some(ms / 1000))).collect();
    yt.sort_by_key(|x| std::cmp::Reverse(x.1));
    liked.extend(yt);
    let inp = Input { plays: stats.plays(), liked, now: unix_now() };
    let ctx = ctx.clone();
    let ok = std::thread::Builder::new()
        .name("smart-lists".into())
        .spawn(move || {
            let l = compute(inp);
            with(|s| {
                s.lists = Some(Arc::new(l));
                s.busy = false;
            });
            ctx.request_repaint();
        })
        .is_ok();
    if !ok {
        with(|s| s.busy = false);
    }
}

fn lists() -> Option<Arc<Lists>> {
    with(|s| s.lists.clone())
}

/// Up to four distinct album covers of a list (2×2 collage).
fn collage(rows: &[TrackRow]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut seen: HashSet<&str> = HashSet::new();
    for r in rows {
        let u = if r.image_large.is_empty() { &r.image } else { &r.image_large };
        if !u.is_empty() && seen.insert(if r.album_id.is_empty() { u.as_str() } else { r.album_id.as_str() }) {
            out.push(u.clone());
            if out.len() == 4 {
                break;
            }
        }
    }
    out
}

/// Only Spotify tracks can go into a Spotify playlist.
fn spotify_uris(rows: &[TrackRow]) -> Vec<String> {
    rows.iter().filter(|r| r.uri.starts_with("spotify:track:")).map(|r| r.uri.clone()).collect()
}

fn save_to_spotify(api: &Arc<crate::webapi::Api>, kind: SmartKind, rows: &[TrackRow]) {
    let uris = spotify_uris(rows);
    if uris.is_empty() {
        api.toast("Bu listede Spotify şarkısı yok".into());
        return;
    }
    if with(|s| std::mem::replace(&mut s.saving, true)) {
        return;
    }
    let skipped = rows.len() - uris.len();
    let name = kind.title().to_string();
    api.spawn(move |api| {
        let body = serde_json::json!({"name": name, "public": false, "description": format!("Mood akıllı listesi: {}", kind.about())});
        let res = api.call("POST", "/me/playlists", Some(body)).and_then(|v| v["id"].as_str().map(String::from).ok_or_else(|| "liste kimliği gelmedi".to_string())).and_then(|id| {
            for chunk in uris.chunks(100) {
                api.call("POST", &format!("/playlists/{id}/items"), Some(serde_json::json!({ "uris": chunk })))?;
            }
            Ok(())
        });
        with(|s| s.saving = false);
        match res {
            Ok(()) => {
                let extra = if skipped > 0 { format!(" ({skipped} YouTube şarkısı eklenemedi)") } else { String::new() };
                api.toast(format!("“{name}” Spotify'a kaydedildi: {} şarkı{extra}", uris.len()));
                api.load_playlists();
            }
            Err(e) => api.toast(format!("Spotify listesi oluşturulamadı: {e}")),
        }
    });
}

// ------------------------------------------------------------ UI

impl App {
    /// "Akıllı listeler" row on the home page. `store` is the caller's lock.
    pub(crate) fn smart_home(&mut self, ui: &mut egui::Ui, store: &Store) {
        refresh(ui.ctx(), self.stats.as_ref(), store);
        let lists = lists();
        ui.add_space(26.0);
        ui.label(egui::RichText::new("Akıllı listeler").font(f_serif(27.0)).color(WHITE));
        ui.add_space(10.0);
        let cards: Vec<(SmartKind, usize, Vec<String>)> = SmartKind::ALL
            .iter()
            .map(|&k| {
                let rows = lists.as_ref().map(|l| &l.rows[k.idx()][..]).unwrap_or(&[]);
                (k, rows.len(), collage(rows))
            })
            .collect();
        let w = ui.available_width();
        let gap = 18.0;
        let n = cards.len() as f32;
        let cw = ((w - gap * (n - 1.0)) / n).clamp(150.0, 240.0);
        let ch = cw + 64.0;
        let total = cw * n + gap * (n - 1.0);
        let accent = self.accent;
        let mut go = None;
        let mut play = None;
        egui::ScrollArea::horizontal().id_salt("smart-row").auto_shrink([false, true]).show(ui, |ui| {
            let (row, _) = ui.allocate_exact_size(Vec2::new(total.max(w), ch + 36.0), Sense::hover());
            for (i, (kind, count, urls)) in cards.iter().enumerate() {
                let r = Rect::from_min_size(row.min + Vec2::new(2.0 + i as f32 * (cw + gap), 14.0), Vec2::new(cw, ch));
                if !ui.is_rect_visible(r) {
                    continue;
                }
                let resp = ui.interact(r, ui.make_persistent_id(("smart-card", i)), Sense::click());
                // pointer-in-rect, not hovered(): the play button on top takes the hover
                let over = resp.contains_pointer();
                let lift = ui.ctx().animate_bool_with_time(ui.make_persistent_id(("smart-lift", i)), over, 0.18);
                let art = Rect::from_min_size(r.min - Vec2::new(0.0, 4.0 * lift), Vec2::splat(cw));
                let hue = kind.hue(accent);
                tinted_shadow(ui.painter(), art, 9.0, hue, 0.5 + 0.5 * lift);
                if urls.len() >= 4 {
                    let s = (cw - 3.0) / 2.0;
                    for (j, u) in urls.iter().take(4).enumerate() {
                        let o = Vec2::new((j % 2) as f32 * (s + 3.0), (j / 2) as f32 * (s + 3.0));
                        self.img(ui, u, 0, Rect::from_min_size(art.min + o, Vec2::splat(s)), 9.0);
                    }
                } else if let Some(u) = urls.first() {
                    self.img(ui, u, 0, art, 9.0);
                } else {
                    let p = ui.painter();
                    for k in 0..6 {
                        let f = 1.0 - k as f32 * 0.14;
                        let rr = Rect::from_min_size(art.min, Vec2::splat(cw * f));
                        p.rect_filled(rr, 9.0, Color32::from_rgba_unmultiplied(hue.r(), hue.g(), hue.b(), (26 + k * 16) as u8));
                    }
                    p.text(art.center(), Align2::CENTER_CENTER, I_MUSIC, f_icon(cw * 0.2), Color32::from_white_alpha(150));
                }
                let kg = kicker(ui, "AKILLI LİSTE", 10.0, WHITE);
                let badge = Rect::from_min_size(art.min + Vec2::new(10.0, 10.0), kg.size() + Vec2::new(14.0, 8.0));
                ui.painter().rect_filled(badge, badge.height() / 2.0, Color32::from_black_alpha(130));
                ui.painter().galley(badge.min + Vec2::new(7.0, 4.0), kg, WHITE);
                let base = Rect::from_min_size(r.min, Vec2::splat(cw));
                let g1 = wrapped(ui, kind.title(), f_serif(21.0), WHITE, cw, 1);
                ui.painter().galley(Pos2::new(r.left(), base.bottom() + 10.0), g1, WHITE);
                let sub = match (&lists, count) {
                    (None, _) => "Hazırlanıyor…".to_string(),
                    (Some(_), 0) => "Henüz boş · veri toplanıyor".to_string(),
                    (Some(_), c) => format!("{c} şarkı"),
                };
                let g2 = wrapped(ui, &sub, f_reg(13.0), dim(), cw, 1);
                ui.painter().galley(Pos2::new(r.left(), base.bottom() + 38.0), g2, dim());
                let mut played = false;
                if over && *count > 0 {
                    let pc = art.right_bottom() - Vec2::new(30.0, 30.0);
                    if play_btn(ui, &format!("smart-p{i}"), pc, 22.0, hue, false) {
                        played = true;
                        play = Some(*kind);
                    }
                }
                if !played && resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                    go = Some(*kind);
                }
            }
        });
        if let (Some(k), Some(l)) = (play, &lists) {
            with(|s| s.playing = Some(k));
            crate::mood_ui::set_playing("");
            self.play_mixed(&l.rows[k.idx()], 0, false);
        }
        if let Some(k) = go {
            self.acts.push(Act::Go(View::Smart(k)));
        }
    }

    /// A smart list's page: header (play, shuffle, save to Spotify) + rows.
    pub(crate) fn smart_page(&mut self, ui: &mut egui::Ui, kind: SmartKind, current: &str, st: &soloist::State) {
        let api = self.api.clone();
        {
            let store = api.store.lock().unwrap();
            refresh(ui.ctx(), self.stats.as_ref(), &store);
        }
        let lists = lists();
        let empty: Vec<TrackRow> = Vec::new();
        let rows: &[TrackRow] = lists.as_ref().map(|l| &l.rows[kind.idx()][..]).unwrap_or(&empty);
        let sub = if lists.is_none() { "Hazırlanıyor…".to_string() } else { format!("{} · {} şarkı", kind.about(), rows.len()) };
        let ctx_playing = st.playing() && with(|s| s.playing == Some(kind)) && rows.iter().any(|r| r.uri == current);
        let salt = format!("smart-{kind:?}");
        self.hdr_salt = Some(salt.clone());
        let image = collage(rows).into_iter().next().unwrap_or_default();
        let (play, shuf, pc) = self.header(ui, Some(&image), false, "AKILLI LİSTE", kind.title(), &sub, ctx_playing);
        if !rows.is_empty() {
            let saving = with(|s| s.saving);
            let sr = Rect::from_min_size(Pos2::new(pc.x + 116.0 - 20.0, pc.y - 22.0), Vec2::new(252.0, 44.0));
            let label = if saving { "Kaydediliyor…" } else { "Spotify listesi olarak kaydet" };
            if pill_btn(ui, &format!("smart-save-{kind:?}"), sr, menus::I_ADD, label, None) && !saving {
                save_to_spotify(&api, kind, rows);
            }
        }
        if (play || shuf) && !rows.is_empty() {
            if play && ctx_playing {
                self.toggle_play(st);
            } else {
                with(|s| s.playing = Some(kind));
                crate::mood_ui::set_playing("");
                self.play_mixed(rows, 0, shuf);
            }
        }
        let Some(l) = lists.as_ref() else { return };
        if rows.is_empty() {
            ui.add_space(12.0);
            let g = wrapped(ui, &l.empty_text(kind), f_reg(14.0), dim(), ui.available_width().min(620.0), 3);
            let (r, _) = ui.allocate_exact_size(g.size(), Sense::hover());
            ui.painter().galley(r.min, g, WHITE);
            return;
        }
        let store = api.store.lock().unwrap();
        let rc = crate::views::RowCtx { liked: &store.liked_set, playlists: &store.playlists, from_pl: None, reorder: false };
        self.track_table(ui, &salt, rows, None, current, &rc);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_800_000_000;

    fn play(uri: &str, days_ago: i64) -> Play {
        Play { ts: NOW - days_ago * DAY, uri: Arc::from(uri), name: Arc::from(uri), ..Default::default() }
    }

    fn plays(uri: &str, n: usize, days_ago: i64) -> Vec<Play> {
        (0..n).map(|_| play(uri, days_ago)).collect()
    }

    fn uris(v: &[Arc<str>]) -> Vec<&str> {
        v.iter().map(|u| &**u).collect()
    }

    #[test]
    fn aggregate_counts_windows_and_best_day() {
        let mut p = plays("a", 3, 1);
        p.push(play("a", 100));
        p.push(play("a", 40));
        let m = aggregate(&p, NOW);
        let a = &m["a"];
        assert_eq!((a.total, a.recent, a.old, a.best_day), (5, 3, 1, 3));
        assert_eq!(a.last_ts, NOW - DAY);
    }

    #[test]
    fn favorites_need_two_recent_plays_and_rank_by_count() {
        let mut p = plays("once", 1, 2);
        p.extend(plays("twice", 2, 5));
        p.extend(plays("five", 5, 10));
        // many plays, but outside the 30-day window
        p.extend(plays("old", 20, 45));
        let r = rank_favorites(&aggregate(&p, NOW));
        assert_eq!(uris(&r), vec!["five", "twice"]);
    }

    #[test]
    fn favorites_are_capped_at_fifty() {
        let mut p = Vec::new();
        for i in 0..80 {
            p.extend(plays(&format!("t{i:02}"), 2 + i % 3, 1));
        }
        assert_eq!(rank_favorites(&aggregate(&p, NOW)).len(), TOP);
    }

    #[test]
    fn forgotten_old_favorites_not_heard_lately() {
        let mut p = plays("forgot", 6, 120);
        // also old, but heard 30 days ago: not forgotten
        p.extend(plays("still", 8, 120));
        p.push(play("still", 30));
        // only 4 old plays: not enough
        p.extend(plays("few", 4, 200));
        // heard 70 days ago (outside 60) is fine
        p.extend(plays("forgot2", 9, 150));
        p.push(play("forgot2", 70));
        let r = rank_forgotten(&aggregate(&p, NOW), NOW);
        assert_eq!(uris(&r), vec!["forgot2", "forgot"]);
    }

    #[test]
    fn repeat_ranks_all_time_then_best_day() {
        let mut p = plays("spread", 4, 1);
        for d in 0..4 {
            p.push(play("daily", d * 3));
        }
        p.extend(plays("two", 2, 1));
        p.extend(plays("most", 9, 300));
        let r = rank_repeat(&aggregate(&p, NOW));
        // spread (4 in one day) beats daily (4 on different days)
        assert_eq!(uris(&r), vec!["most", "spread", "daily"]);
    }

    #[test]
    fn liked_unplayed_oldest_first_skips_played() {
        // newest first, as Spotify returns them
        let liked = [("new", Some(300)), ("played", Some(200)), ("mid", Some(150)), ("oldest", Some(100))];
        let played: HashSet<&str> = ["played"].into_iter().collect();
        let idx = liked_unplayed(&liked, &played);
        let names: Vec<&str> = idx.iter().map(|&i| liked[i].0).collect();
        assert_eq!(names, vec!["oldest", "mid", "new"]);
    }

    #[test]
    fn liked_unplayed_unknown_time_keeps_list_order_at_the_end() {
        let liked = [("b", None), ("a", None), ("known", Some(5))];
        let idx = liked_unplayed(&liked, &HashSet::new());
        let names: Vec<&str> = idx.iter().map(|&i| liked[i].0).collect();
        assert_eq!(names, vec!["known", "a", "b"]);
        let many: Vec<(String, Option<i64>)> = (0..70).map(|i| (format!("x{i}"), Some(i))).collect();
        let keys: Vec<(&str, Option<i64>)> = many.iter().map(|(u, t)| (u.as_str(), *t)).collect();
        assert_eq!(liked_unplayed(&keys, &HashSet::new()).len(), TOP);
    }

    #[test]
    fn compute_builds_rows_and_span() {
        let mut p = plays("spotify:track:a", 3, 2);
        p[0].artists = Arc::from("X, Y");
        p[0].image = Arc::from("img");
        let liked = vec![(TrackRow { uri: "spotify:track:z".into(), ..Default::default() }, Some(1))];
        let l = compute(Input { plays: p, liked, now: NOW });
        let fav = &l.rows[SmartKind::Favorites.idx()];
        assert_eq!(fav.len(), 1);
        assert_eq!(fav[0].artists, vec![("X".to_string(), String::new()), ("Y".to_string(), String::new())]);
        assert_eq!(fav[0].image, "img");
        assert_eq!(l.rows[SmartKind::LikedUnplayed.idx()].len(), 1);
        assert!(l.rows[SmartKind::Forgotten.idx()].is_empty());
        assert_eq!(l.span_days, 2);
        assert!(l.empty_text(SmartKind::Forgotten).contains("2 gündür"));
        assert_eq!(spotify_uris(&[fav[0].clone(), TrackRow { uri: "https://www.youtube.com/watch?v=abcdefghijk".into(), ..Default::default() }]).len(), 1);
    }
}
