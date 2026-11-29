//! Genre / style-aware mixes built from a seed song or artist
//! ("Bu şarkıya benzer", "Arabesk karışımı", …).
//!
//! With the user's Last.fm API key (read-only endpoints, no session needed):
//! - seed tags: track.getTopTags, topped up with artist.getTopTags; junk tags
//!   (years, "seen live", favourites, artist names, very rare tags) dropped
//! - candidates: track.getSimilar, artist.getSimilar (those artists' songs via
//!   Spotify search, checked against the seed's tags) and tag.getTopTracks of
//!   the top one or two tags
//! - scored by similarity, tag overlap and how many sources agree; at most 4
//!   songs per artist and never more than 2 in a row; the seed and recently
//!   played tracks are skipped; each pick is resolved to a playable Spotify
//!   track via search
//! - Turkish seeds (Turkish tags, or Turkish letters when there are no tags
//!   saying otherwise) stay in Turkish music: generic tags are localised
//!   ("pop" → "turkish pop") and non-Turkish similar artists are skipped.
//!
//! Without a key: a widened search-based artist mix (the artist's songs,
//! their collaborators' songs) and a one-time hint to connect Last.fm.
//!
//! All network and disk work runs on background threads; the UI only reads a
//! small map (`chips`). Last.fm responses and Spotify resolutions are cached
//! for 7 days in `%LOCALAPPDATA%\Muzik\genre_cache\`.

use crate::mixes::{Extender, Mixes};
use crate::webapi::{enc, is_unplayable, track_of, Api, TrackRow};
use eframe::egui;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

const LFM_URL: &str = "https://ws.audioscrobbler.com/2.0/";
const USER_AGENT: &str = "Mood/0.6";
const CACHE_TTL: i64 = 7 * 86400;
const MIX_LEN: usize = 40;
const ENDLESS_ADD: usize = 15;
const MAX_PER_ARTIST: usize = 4;
const MAX_RUN: usize = 2;
/// parallel Spotify searches while resolving
const RESOLVE_PAR: usize = 6;

pub const HINT: &str = "Türe göre karışım için Ayarlar → Kaynaklar'a Last.fm anahtarını ekle";

// ---------------------------------------------------------------- public types

#[derive(Clone, PartialEq, Debug, Default)]
pub struct Seed {
    pub uri: String,
    /// track title; empty for an artist seed (artist page)
    pub name: String,
    pub artists: Vec<String>,
    /// Spotify id of the first artist (for the plain artist mix)
    pub artist_id: String,
}

impl Seed {
    pub fn from_row(r: &TrackRow) -> Seed {
        Seed {
            uri: r.uri.clone(),
            name: r.name.clone(),
            artists: r.artists.iter().map(|a| a.0.clone()).filter(|a| !a.is_empty()).collect(),
            artist_id: r.artists.first().map(|a| a.1.clone()).unwrap_or_default(),
        }
    }
    pub fn artist(id: &str, name: &str) -> Seed {
        Seed { artists: vec![name.to_string()], artist_id: id.to_string(), ..Default::default() }
    }
    pub fn artist_name(&self) -> &str {
        self.artists.first().map(|s| s.as_str()).unwrap_or("")
    }
    fn key(&self) -> String {
        cand_key(self.artist_name(), &self.name)
    }
}

#[derive(Clone, PartialEq, Debug)]
pub enum Req {
    /// songs like the seed (or like the seed artist when it has no title)
    Similar(Seed),
    /// tag.getTopTracks of this (Last.fm) tag, flavoured by the seed
    Tag(Seed, String),
    /// the existing search-based artist mix
    Artist(Seed),
}

#[derive(Clone)]
enum TagSt {
    Loading,
    Done(Vec<(String, f32)>),
}

#[derive(Default)]
struct Inner {
    tags: HashMap<String, TagSt>,
    busy: bool,
}

pub struct GenreMix {
    api: Arc<Api>,
    ctx: egui::Context,
    inner: Arc<Mutex<Inner>>,
}

static HINT_DONE: AtomicBool = AtomicBool::new(false);
static PRUNED: AtomicBool = AtomicBool::new(false);

impl GenreMix {
    pub fn new(api: Arc<Api>, ctx: egui::Context) -> GenreMix {
        GenreMix { api, ctx, inner: Arc::new(Mutex::new(Inner::default())) }
    }

    /// Called when the mix menu opens: fetches the seed's tags in the
    /// background (or shows the one-time Last.fm hint without a key).
    pub fn prepare(&self, seed: &Seed, key: Option<String>) {
        let Some(key) = key else {
            self.hint_once();
            return;
        };
        let k = seed.key();
        {
            let mut g = self.inner.lock().unwrap();
            if g.tags.contains_key(&k) {
                return;
            }
            g.tags.insert(k.clone(), TagSt::Loading);
        }
        let (inner, ctx, seed) = (self.inner.clone(), self.ctx.clone(), seed.clone());
        std::thread::Builder::new()
            .name("genre-tags".into())
            .spawn(move || {
                let res = seed_tags(&key, &seed);
                let mut g = inner.lock().unwrap();
                match res {
                    Ok(t) => {
                        g.tags.insert(k, TagSt::Done(t));
                    }
                    // network failure: forget it so reopening the menu retries
                    Err(()) => {
                        g.tags.remove(&k);
                    }
                }
                drop(g);
                ctx.request_repaint();
            })
            .ok();
    }

    /// Tag chips for the menu: `(last.fm tag, Turkish label)`. `None` while
    /// loading. Cheap (one lock, a few strings); safe to call while drawing.
    pub fn chips(&self, seed: &Seed) -> Option<Vec<(String, String)>> {
        let g = self.inner.lock().unwrap();
        match g.tags.get(&seed.key()) {
            Some(TagSt::Done(t)) => {
                let turkish = is_turkish_seed(t, seed);
                Some(chip_tags(t, turkish).into_iter().take(3).map(|(t, l, _)| (t, l)).collect())
            }
            _ => None,
        }
    }

    pub fn play(&self, req: Req, key: Option<String>, mixes: Arc<Mixes>) {
        let seed = match &req {
            Req::Similar(s) | Req::Tag(s, _) | Req::Artist(s) => s.clone(),
        };
        if let Req::Artist(s) = &req {
            if !s.artist_id.is_empty() {
                self.api.artist_mix(s.artist_id.clone(), s.artist_name().to_string());
                return;
            }
        }
        {
            let mut g = self.inner.lock().unwrap();
            if g.busy {
                drop(g);
                self.api.toast("Bir karışım zaten hazırlanıyor…".into());
                return;
            }
            g.busy = true;
        }
        let title = match &req {
            Req::Similar(s) if s.name.is_empty() => format!("{} benzeri", s.artist_name()),
            Req::Similar(s) => format!("“{}” benzeri", s.name),
            Req::Tag(_, t) => format!("{} karışımı", label_tr(t)),
            Req::Artist(s) => format!("{} karışımı", s.artist_name()),
        };
        self.api.toast(format!("{title} hazırlanıyor…"));
        let cached = match self.inner.lock().unwrap().tags.get(&seed.key()) {
            Some(TagSt::Done(t)) => Some(t.clone()),
            _ => None,
        };
        let (api, inner, ctx) = (self.api.clone(), self.inner.clone(), self.ctx.clone());
        std::thread::Builder::new()
            .name("genre-mix".into())
            .spawn(move || {
                prune_cache_once();
                let mut exclude = mixes.recent_uris();
                exclude.insert(seed.uri.clone());
                let (mut rows, ext) = match (&req, key.as_deref()) {
                    (Req::Similar(s), Some(k)) => build_similar(&api, k, s, cached, &exclude),
                    (Req::Tag(s, t), Some(k)) => build_tag(&api, k, s, t, cached, &exclude),
                    _ => (Vec::new(), None),
                };
                if rows.len() < 10 && !matches!(req, Req::Tag(..)) {
                    let have: HashSet<String> = rows.iter().map(|r| r.uri.clone()).collect();
                    let more = build_fallback(&api, &seed, &exclude);
                    rows.extend(more.into_iter().filter(|r| !have.contains(&r.uri)));
                    rows.truncate(MIX_LEN + 10);
                }
                inner.lock().unwrap().busy = false;
                if rows.is_empty() {
                    api.toast("Karışım için şarkı bulunamadı".into());
                } else {
                    mixes.play_custom(&title, rows, ext);
                }
                ctx.request_repaint();
            })
            .ok();
    }

    /// A single song is about to run out: append ~25 similar Spotify songs
    /// after it (Spotify plays them without a video window).
    pub fn continue_after(&self, seed: Seed, key: Option<String>, router: crate::router::Router) {
        let (api, ctx) = (self.api.clone(), self.ctx.clone());
        std::thread::Builder::new()
            .name("genre-continue".into())
            .spawn(move || {
                let mut exclude = HashSet::new();
                exclude.insert(seed.uri.clone());
                let (mut rows, _) = match key.as_deref() {
                    Some(k) => build_similar(&api, k, &seed, None, &exclude),
                    None => (Vec::new(), None),
                };
                if rows.len() < 10 {
                    let have: HashSet<String> = rows.iter().map(|r| r.uri.clone()).collect();
                    rows.extend(build_fallback(&api, &seed, &exclude).into_iter().filter(|r| !have.contains(&r.uri)));
                }
                rows.truncate(25);
                if !rows.is_empty() {
                    if router.yt_track().is_some() {
                        // after a video: Mood's list plays them once it ends
                        router.append(rows.iter().map(Into::into).collect());
                    } else {
                        // a Spotify song: Spotify's own queue plays them next
                        for r in &rows {
                            router.enqueue((&*r).into());
                        }
                    }
                    let name = if seed.name.is_empty() { seed.artist_name().to_string() } else { seed.name.clone() };
                    api.toast(format!("Sıra “{name}” benzerleriyle devam edecek"));
                    ctx.request_repaint();
                }
            })
            .ok();
    }

    fn hint_once(&self) {
        if HINT_DONE.swap(true, Ordering::Relaxed) {
            return;
        }
        let api = self.api.clone();
        std::thread::spawn(move || {
            let p = cache_dir().join("lastfm_hint_shown");
            if !p.exists() {
                let _ = std::fs::create_dir_all(cache_dir());
                let _ = std::fs::write(&p, b"1");
                api.toast(HINT.into());
            }
        });
    }
}

// ---------------------------------------------------------------- builders

fn build_similar(api: &Arc<Api>, key: &str, seed: &Seed, cached: Option<Vec<(String, f32)>>, exclude: &HashSet<String>) -> (Vec<TrackRow>, Option<Extender>) {
    let tags = cached.or_else(|| seed_tags(key, seed).ok()).unwrap_or_default();
    let turkish = is_turkish_seed(&tags, seed);
    let a = seed.artist_name().to_string();
    let mut pool = Pool::default();
    if !seed.name.is_empty() {
        similar_tracks(key, &a, &seed.name, 60, 1.0, &mut pool);
    }
    // similar artists: their tags decide whether they fit, their songs come from Spotify
    if let Ok(v) = lfm(key, "artist.getSimilar", &[("artist", &a), ("limit", "20"), ("autocorrect", "1")]) {
        let sims: Vec<(String, f32)> = items(&v["similarartists"]["artist"]).iter().filter_map(|x| Some((x["name"].as_str()?.to_string(), num(&x["match"])))).take(10).collect();
        let found: Vec<(String, f32, bool, Vec<TrackRow>)> = std::thread::scope(|s| {
            let hs: Vec<_> = sims
                .iter()
                .map(|(name, m)| {
                    let tags = &tags;
                    s.spawn(move || {
                        let at = lfm(key, "artist.getTopTags", &[("artist", name), ("autocorrect", "1")]).map(|v| clean_tags(&parse_tags(&v), std::slice::from_ref(name))).unwrap_or_default();
                        let tr_ev = at.iter().take(5).any(|(t, _)| is_turkish_tag(t)) || has_tr_letters(name);
                        if turkish && !at.is_empty() && !tr_ev {
                            return None;
                        }
                        let base = 0.5 + m * 1.2 + tag_overlap(tags, &at) * 1.5;
                        let rows = sp_search(api, &format!("artist:\"{}\"", name.replace('"', "")), 10, 0).unwrap_or_default();
                        let rows: Vec<TrackRow> = rows.into_iter().filter(|r| r.artists.first().is_some_and(|x| name_match(&x.0, name))).take(4).collect();
                        Some((name.clone(), base, tr_ev, rows))
                    })
                })
                .collect();
            hs.into_iter().filter_map(|h| h.join().ok().flatten()).collect()
        });
        for (name, base, tr_ev, rows) in found {
            for (j, r) in rows.into_iter().enumerate() {
                let t = r.name.clone();
                pool.add(&name, &t, base - j as f32 * 0.1, tr_ev || turkish, Some(r));
            }
        }
    }
    for (t, w) in top_query_tags(&tags, turkish, 2) {
        tag_tracks(key, &t, 50, 1, w, &mut pool);
    }
    // a few of the seed artist's own songs
    if let Ok(rows) = sp_search(api, &format!("artist:\"{}\"", a.replace('"', "")), 10, 0) {
        for r in rows.into_iter().filter(|r| r.artists.first().is_some_and(|x| name_match(&x.0, &a))).take(3) {
            let t = r.name.clone();
            pool.add(&a, &t, 0.7, true, Some(r));
        }
    }
    let sa = norm(&a);
    let cap = move |x: &str| if x == sa { 3 } else { MAX_PER_ARTIST };
    let mut rows = finish(api, pool, exclude, &seed.key(), MIX_LEN, turkish, &cap);
    lead_with_other(&mut rows, &a);
    let ext = extender(api.clone(), key.to_string(), tags, turkish, None);
    (rows, Some(ext))
}

fn build_tag(api: &Arc<Api>, key: &str, seed: &Seed, tag: &str, cached: Option<Vec<(String, f32)>>, exclude: &HashSet<String>) -> (Vec<TrackRow>, Option<Extender>) {
    let turkish = is_turkish_tag(tag) || cached.as_ref().is_some_and(|t| is_turkish_seed(t, seed));
    let mut pool = Pool::default();
    tag_tracks(key, tag, 100, 1, 1.0, &mut pool);
    // artists close to the seed rank a little higher
    let a = seed.artist_name();
    if !a.is_empty() {
        if let Ok(v) = lfm(key, "artist.getSimilar", &[("artist", a), ("limit", "30"), ("autocorrect", "1")]) {
            let set: HashSet<String> = items(&v["similarartists"]["artist"]).iter().filter_map(|x| x["name"].as_str().map(norm)).chain(std::iter::once(norm(a))).collect();
            pool.boost_artists(&set, 0.4);
        }
    }
    let rows = finish(api, pool, exclude, &seed.key(), MIX_LEN, turkish, &|_| MAX_PER_ARTIST);
    let ext = extender(api.clone(), key.to_string(), vec![(tag.to_string(), 1.0)], turkish, Some(tag.to_string()));
    (rows, Some(ext))
}

/// No Last.fm: the artist's songs, the seed's other artists and the artists
/// they collaborate with, interleaved (≤2 in a row).
fn build_fallback(api: &Api, seed: &Seed, exclude: &HashSet<String>) -> Vec<TrackRow> {
    let a = seed.artist_name().to_string();
    if a.is_empty() {
        return Vec::new();
    }
    let mut rng = Rng::new();
    let mut picked: Vec<(f32, String, TrackRow)> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let seed_key = seed.key();
    let mut push = |picked: &mut Vec<(f32, String, TrackRow)>, r: TrackRow, s: f32| {
        let fa = r.artists.first().map(|x| x.0.clone()).unwrap_or_default();
        if exclude.contains(&r.uri) || is_unplayable(&r.uri) || cand_key(&fa, &r.name) == seed_key || !seen.insert(r.uri.clone()) || !seen.insert(cand_key(&fa, &r.name)) {
            return;
        }
        picked.push((s, norm(&fa), r));
    };
    let mut collabs: Vec<String> = seed.artists.iter().skip(1).cloned().collect();
    let q = format!("artist:\"{}\"", a.replace('"', ""));
    for off in [0, 10, 20] {
        let Ok(rows) = sp_search(api, &q, 10, off) else { break };
        let n = rows.len();
        for (i, r) in rows.into_iter().enumerate() {
            if !r.artists.iter().any(|x| name_match(&x.0, &a)) {
                continue;
            }
            for (other, _) in r.artists.iter().filter(|x| !name_match(&x.0, &a)) {
                if !collabs.iter().any(|c| name_match(c, other)) {
                    collabs.push(other.clone());
                }
            }
            push(&mut picked, r, 1.0 - (off + i) as f32 * 0.01 + rng.f() * 0.3);
        }
        if n < 10 {
            break;
        }
    }
    // songs that mention the artist (features, covers) bring in more artists
    if let Ok(rows) = sp_search(api, &a, 10, 0) {
        for r in rows {
            if let Some(f) = r.artists.first().filter(|x| !name_match(&x.0, &a)) {
                if !collabs.iter().any(|c| name_match(c, &f.0)) {
                    collabs.push(f.0.clone());
                }
            }
            push(&mut picked, r, 0.6 + rng.f() * 0.3);
        }
    }
    for c in collabs.iter().take(6) {
        if let Ok(rows) = sp_search(api, &format!("artist:\"{}\"", c.replace('"', "")), 10, 0) {
            for r in rows.into_iter().filter(|r| r.artists.first().is_some_and(|x| name_match(&x.0, c))).take(3) {
                push(&mut picked, r, 0.7 + rng.f() * 0.3);
            }
        }
    }
    let sa = norm(&a);
    let mut rows = order_with_caps(picked, &|x| if x == sa { 12 } else { MAX_PER_ARTIST }, MAX_RUN);
    rows.truncate(50);
    rows
}

/// Endless mode for a genre mix: songs similar to the current one plus the
/// next page of the mix's tags.
fn extender(api: Arc<Api>, key: String, tags: Vec<(String, f32)>, turkish: bool, focus: Option<String>) -> Extender {
    let page = Arc::new(AtomicUsize::new(2));
    Arc::new(move |cur: &TrackRow, exclude: &HashSet<String>| {
        let p = page.fetch_add(1, Ordering::Relaxed);
        let mut pool = Pool::default();
        let a = cur.artists.first().map(|x| x.0.clone()).unwrap_or_default();
        if !a.is_empty() && !cur.name.is_empty() {
            similar_tracks(&key, &a, &cur.name, 25, 1.0, &mut pool);
        }
        let qt = match &focus {
            Some(t) => vec![(t.clone(), 1.0)],
            None => top_query_tags(&tags, turkish, 2),
        };
        for (t, w) in qt {
            tag_tracks(&key, &t, 50, p, w, &mut pool);
        }
        let mut rows = finish(&api, pool, exclude, &cand_key(&a, &cur.name), ENDLESS_ADD, turkish, &|_| 2);
        lead_with_other(&mut rows, &a);
        rows
    })
}

// ---------------------------------------------------------------- candidates

#[derive(Clone, Debug, Default)]
struct Cand {
    artist: String,
    title: String,
    score: f32,
    /// evidence that this is Turkish music (for Turkish seeds)
    tr: bool,
    row: Option<TrackRow>,
}

#[derive(Default)]
struct Pool {
    map: HashMap<String, Cand>,
}

impl Pool {
    /// Same song from several sources: best score plus 40 % of the other.
    fn add(&mut self, artist: &str, title: &str, score: f32, tr: bool, row: Option<TrackRow>) {
        if artist.trim().is_empty() || title.trim().is_empty() {
            return;
        }
        let k = cand_key(artist, title);
        match self.map.get_mut(&k) {
            Some(c) => {
                c.score = c.score.max(score) + 0.4 * c.score.min(score);
                c.tr |= tr;
                if c.row.is_none() {
                    c.row = row;
                }
            }
            None => {
                self.map.insert(k, Cand { artist: artist.to_string(), title: title.to_string(), score, tr, row });
            }
        }
    }
    fn boost_artists(&mut self, set: &HashSet<String>, by: f32) {
        for c in self.map.values_mut() {
            if set.contains(&norm(&c.artist)) {
                c.score += by;
            }
        }
    }
}

fn similar_tracks(key: &str, artist: &str, title: &str, limit: usize, w: f32, pool: &mut Pool) {
    let lim = limit.to_string();
    let Ok(v) = lfm(key, "track.getSimilar", &[("artist", artist), ("track", &clean_title(title)), ("limit", &lim), ("autocorrect", "1")]) else { return };
    for t in items(&v["similartracks"]["track"]) {
        let (Some(name), Some(art)) = (t["name"].as_str(), t["artist"]["name"].as_str()) else { continue };
        let m = num(&t["match"]);
        pool.add(art, name, w * (0.8 + 2.0 * m), m >= 0.25 || has_tr_letters(art) || has_tr_letters(name), None);
    }
}

fn tag_tracks(key: &str, tag: &str, limit: usize, page: usize, w: f32, pool: &mut Pool) {
    let (lim, pg) = (limit.to_string(), page.to_string());
    let Ok(v) = lfm(key, "tag.getTopTracks", &[("tag", tag), ("limit", &lim), ("page", &pg)]) else { return };
    let tr = is_turkish_tag(tag);
    for (i, t) in items(&v["tracks"]["track"]).iter().enumerate() {
        let (Some(name), Some(art)) = (t["name"].as_str(), t["artist"]["name"].as_str()) else { continue };
        pool.add(art, name, 0.4 + w * (1.0 - i as f32 / limit.max(1) as f32 * 0.6), tr, None);
    }
}

/// Scores, caps and resolves candidates to playable Spotify tracks.
fn finish(api: &Api, pool: Pool, exclude: &HashSet<String>, seed_key: &str, want: usize, turkish: bool, cap: &dyn Fn(&str) -> usize) -> Vec<TrackRow> {
    let mut rng = Rng::new();
    let mut cands: Vec<Cand> = pool.map.into_iter().filter(|(k, _)| k != seed_key).map(|(_, c)| c).collect();
    for c in &mut cands {
        c.score = final_score(c.score, turkish, c.tr) + rng.f() * 0.35;
    }
    cands.sort_by(|a, b| b.score.total_cmp(&a.score));
    // cap before resolving so no searches are wasted on songs we would drop
    let mut per: HashMap<String, usize> = HashMap::new();
    let mut chosen: Vec<Cand> = Vec::new();
    for c in cands {
        let a = norm(&c.artist);
        let n = per.entry(a.clone()).or_default();
        if *n >= cap(&a) {
            continue;
        }
        *n += 1;
        chosen.push(c);
        if chosen.len() >= want * 3 {
            break;
        }
    }
    let mut out: Vec<(f32, String, TrackRow)> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for chunk in chosen.chunks(RESOLVE_PAR) {
        if out.len() >= want + want / 3 {
            break;
        }
        let resolved: Vec<Option<TrackRow>> = std::thread::scope(|s| {
            let hs: Vec<_> = chunk.iter().map(|c| s.spawn(move || c.row.clone().or_else(|| resolve(api, &c.artist, &c.title)))).collect();
            hs.into_iter().map(|h| h.join().ok().flatten()).collect()
        });
        for (c, r) in chunk.iter().zip(resolved) {
            let Some(r) = r else { continue };
            let fa = r.artists.first().map(|x| x.0.clone()).unwrap_or_default();
            let dk = cand_key(&fa, &r.name);
            if exclude.contains(&r.uri) || is_unplayable(&r.uri) || dk == seed_key || !seen.insert(r.uri.clone()) || !seen.insert(dk) {
                continue;
            }
            out.push((c.score, norm(&fa), r));
        }
    }
    let mut rows = order_with_caps(out, cap, MAX_RUN);
    rows.truncate(want);
    rows
}

/// Turkish seeds push candidates without any Turkish evidence down.
fn final_score(score: f32, turkish: bool, tr: bool) -> f32 {
    if turkish && !tr {
        score - 0.5
    } else {
        score
    }
}

/// Best first, at most `cap(artist)` per artist and never more than
/// `max_run` of the same artist in a row (items that cannot be placed are
/// dropped).
fn order_with_caps<T>(mut items: Vec<(f32, String, T)>, cap: &dyn Fn(&str) -> usize, max_run: usize) -> Vec<T> {
    items.sort_by(|a, b| b.0.total_cmp(&a.0));
    let mut count: HashMap<String, usize> = HashMap::new();
    let mut kept: Vec<(f32, String, T)> = Vec::new();
    for it in items {
        let c = count.entry(it.1.clone()).or_default();
        if *c < cap(&it.1) {
            *c += 1;
            kept.push(it);
        }
    }
    let mut out = Vec::with_capacity(kept.len());
    let mut last: Option<String> = None;
    let mut run = 0;
    while let Some(i) = kept.iter().position(|it| !(last.as_deref() == Some(it.1.as_str()) && run >= max_run)) {
        let it = kept.remove(i);
        if last.as_deref() == Some(it.1.as_str()) {
            run += 1;
        } else {
            last = Some(it.1.clone());
            run = 1;
        }
        out.push(it.2);
    }
    out
}

/// Keeps the seed artist out of the first slot.
fn lead_with_other(rows: &mut Vec<TrackRow>, artist: &str) {
    let is_seed = |r: &TrackRow| r.artists.first().is_some_and(|x| name_match(&x.0, artist));
    if rows.first().is_some_and(is_seed) {
        if let Some(p) = rows.iter().position(|r| !is_seed(r)) {
            let r = rows.remove(p);
            rows.insert(0, r);
        }
    }
}

// ---------------------------------------------------------------- tags

fn seed_tags(key: &str, seed: &Seed) -> Result<Vec<(String, f32)>, ()> {
    let a = seed.artist_name();
    let mut ok = true;
    let mut tags = Vec::new();
    if !seed.name.is_empty() {
        match lfm(key, "track.getTopTags", &[("artist", a), ("track", &clean_title(&seed.name)), ("autocorrect", "1")]) {
            Ok(v) => tags = clean_tags(&parse_tags(&v), &seed.artists),
            Err(()) => ok = false,
        }
    }
    if tags.len() < 3 {
        match lfm(key, "artist.getTopTags", &[("artist", a), ("autocorrect", "1")]) {
            Ok(v) => merge_tags(&mut tags, &clean_tags(&parse_tags(&v), &seed.artists), 0.8),
            Err(()) => ok = false,
        }
    }
    tags.truncate(8);
    if tags.is_empty() && !ok {
        Err(())
    } else {
        Ok(tags)
    }
}

/// `toptags.tag[] {name, count 0..100}` → (name, count / 100)
fn parse_tags(v: &Value) -> Vec<(String, f32)> {
    items(&v["toptags"]["tag"]).iter().filter_map(|t| Some((t["name"].as_str()?.to_string(), num(&t["count"]) / 100.0))).collect()
}

/// Lower-cased, junk dropped, weights relative to the strongest tag, rare
/// tags (<10 %) dropped, duplicates merged, strongest first, at most 8.
fn clean_tags(raw: &[(String, f32)], artists: &[String]) -> Vec<(String, f32)> {
    let max = raw.iter().map(|t| t.1).fold(0.0f32, f32::max);
    let mut out: Vec<(String, f32)> = Vec::new();
    for (t, w) in raw {
        let t = lower(t.trim());
        let w = if max > 0.0 { w / max } else { 0.0 };
        if w < 0.1 || is_junk_tag(&t, artists) {
            continue;
        }
        let k = norm(&t);
        if out.iter().any(|(o, _)| norm(o) == k) {
            continue;
        }
        out.push((t, w));
    }
    out.sort_by(|a, b| b.1.total_cmp(&a.1));
    out.truncate(8);
    out
}

fn merge_tags(dst: &mut Vec<(String, f32)>, src: &[(String, f32)], f: f32) {
    for (t, w) in src {
        if !dst.iter().any(|(d, _)| norm(d) == norm(t)) {
            dst.push((t.clone(), w * f));
        }
    }
    dst.sort_by(|a, b| b.1.total_cmp(&a.1));
}

const JUNK: &[&str] = &[
    "seen live", "favorites", "favourites", "favorite", "favourite", "my favorites", "my favourites", "favorite songs", "favourite songs", "love", "loved", "i love", "lovely", "awesome",
    "amazing", "beautiful", "cool", "best", "good", "great", "epic", "spotify", "youtube", "radio", "albums i own", "check out", "all", "music", "songs", "my music", "to listen", "listen", "owned",
    "vinyl", "tracks", "new", "top", "hits", "fav", "favs", "best of", "seen", "live", "cover", "covers", "sexy", "catchy", "under 2000 listeners", "random", "misc", "other", "unknown", "wishlist",
];

fn is_junk_tag(t: &str, artists: &[String]) -> bool {
    let k = norm(t);
    if k.chars().count() < 2 || t.chars().count() > 32 {
        return true;
    }
    // years ("2014", "1987"); decades like "80s" stay
    if k.chars().all(|c| c.is_ascii_digit() || c == ' ') {
        return true;
    }
    if JUNK.contains(&k.as_str()) || k.contains("favorit") || k.contains("favourit") || k.contains("listeners") {
        return true;
    }
    artists.iter().any(|a| {
        let an = norm(a);
        !an.is_empty() && (an == k || (an.chars().count() >= 4 && k.contains(&an)))
    })
}

fn is_turkish_tag(t: &str) -> bool {
    let k = norm(t);
    ["turk", "arabesk", "arabesque", "fantezi", "anatolian", "anadolu", "istanbul", "halk muzigi", "sanat muzigi"].iter().any(|m| k.contains(m))
}

/// Tags naming another music culture ("tags say otherwise").
fn is_foreign_tag(t: &str) -> bool {
    let k = norm(t);
    [
        "german", "deutsch", "azerbaijan", "azeri", "kurdish", "kurdi", "greek", "arabic", "persian", "iranian", "french", "spanish", "latin", "k pop", "kpop", "j pop", "russian", "italian", "bosnian",
        "balkan", "british", "american",
    ]
    .iter()
    .any(|m| k.contains(m))
}

/// ğ ş ı İ: specific to Turkish (and Azerbaijani) text.
fn has_tr_chars(s: &str) -> bool {
    s.chars().any(|c| matches!(c, 'ğ' | 'Ğ' | 'ş' | 'Ş' | 'ı' | 'İ'))
}

/// Weaker evidence (also ç ö ü), for candidates only.
fn has_tr_letters(s: &str) -> bool {
    has_tr_chars(s) || s.chars().any(|c| matches!(c, 'ç' | 'Ç' | 'ö' | 'Ö' | 'ü' | 'Ü'))
}

fn is_turkish_seed(tags: &[(String, f32)], seed: &Seed) -> bool {
    if tags.iter().take(5).any(|(t, _)| is_turkish_tag(t)) {
        return true;
    }
    let letters = has_tr_chars(seed.artist_name()) || has_tr_chars(&seed.name);
    letters && !tags.iter().take(5).any(|(t, _)| is_foreign_tag(t))
}

/// For Turkish seeds a generic tag means its Turkish variant.
fn localize(tag: &str, turkish: bool) -> String {
    if !turkish {
        return tag.to_string();
    }
    match norm(tag).as_str() {
        "pop" => "turkish pop",
        "rock" | "alternative rock" => "turkish rock",
        "rap" | "hip hop" | "hiphop" => "turkish rap",
        "folk" => "turkish folk",
        "metal" => "turkish metal",
        "indie" => "turkish indie",
        "trap" => "turkish trap",
        "jazz" => "turkish jazz",
        _ => return tag.to_string(),
    }
    .to_string()
}

/// Query tags for the menu / mixes: `(tag, label, weight)`; localised,
/// de-duplicated by label, the bare "Türkçe" tag last.
fn chip_tags(tags: &[(String, f32)], turkish: bool) -> Vec<(String, String, f32)> {
    let mut out: Vec<(String, String, f32)> = Vec::new();
    for (t, w) in tags {
        let q = localize(t, turkish);
        let l = label_tr(&q);
        if !out.iter().any(|(_, ol, _)| lower(ol) == lower(&l)) {
            out.push((q, l, *w));
        }
    }
    let generic = |l: &str| l == "Türkçe";
    out.sort_by_key(|x| generic(&x.1));
    out
}

fn top_query_tags(tags: &[(String, f32)], turkish: bool, n: usize) -> Vec<(String, f32)> {
    chip_tags(tags, turkish).into_iter().take(n).map(|(t, _, w)| (t, w)).collect()
}

/// Weighted share of `a`'s tags that `b` also has (0..1).
fn tag_overlap(a: &[(String, f32)], b: &[(String, f32)]) -> f32 {
    let total: f32 = a.iter().map(|x| x.1).sum();
    if total <= 0.0 || b.is_empty() {
        return 0.0;
    }
    let common: f32 = a.iter().filter_map(|(t, w)| b.iter().find(|(u, _)| norm(u) == norm(t)).map(|(_, v)| w.min(*v))).sum();
    (common / total).clamp(0.0, 1.0)
}

/// Natural Turkish label for a Last.fm tag; otherwise the tag capitalised.
pub fn label_tr(tag: &str) -> String {
    let l = match norm(tag).as_str() {
        "arabesk" | "arabesque" | "turkish arabesque" | "turkish arabesk" | "arabesk muzik" => "Arabesk",
        "fantezi" | "turkish fantezi" | "fantezi muzik" => "Fantezi",
        "turkish folk" | "turk halk muzigi" | "halk muzigi" | "turkish folk music" | "turku" | "turkuler" => "Türk halk müziği",
        "turkish classical" | "turk sanat muzigi" | "sanat muzigi" | "turkish classical music" | "turkish art music" => "Türk sanat müziği",
        "turkish pop" | "turkce pop" | "turk pop" => "Türkçe pop",
        "turkish rock" | "turkce rock" | "turk rock" => "Türkçe rock",
        "anatolian rock" | "anadolu rock" => "Anadolu rock",
        "turkish rap" | "turkce rap" | "turkish hip hop" | "turk rap" | "turkce hip hop" => "Türkçe rap",
        "turkish trap" | "turkce trap" => "Türkçe trap",
        "turkish metal" | "turkce metal" => "Türkçe metal",
        "turkish indie" | "turkce indie" => "Türkçe indie",
        "turkish jazz" => "Türk cazı",
        "turkish" | "turkce" | "turk" | "turkey" | "turkiye" | "turkish music" | "turk muzigi" => "Türkçe",
        "pop" => "Pop",
        "rock" => "Rock",
        "rap" => "Rap",
        "hip hop" | "hiphop" => "Hip hop",
        "slow" | "slow songs" => "Slow",
        "ballad" | "ballads" => "Balad",
        "acoustic" | "akustik" => "Akustik",
        "electronic" | "electronica" => "Elektronik",
        "dance" => "Dans",
        "jazz" => "Caz",
        "classical" => "Klasik",
        "alternative" => "Alternatif",
        "alternative rock" => "Alternatif rock",
        "indie" => "Indie",
        "indie rock" => "Indie rock",
        "indie pop" => "Indie pop",
        "metal" => "Metal",
        "heavy metal" => "Heavy metal",
        "folk" => "Folk",
        "chillout" | "chill" => "Sakin",
        "sad" => "Hüzünlü",
        "melancholic" | "melancholy" => "Melankolik",
        "romantic" => "Romantik",
        "love songs" => "Aşk şarkıları",
        "60s" => "60'lar",
        "70s" => "70'ler",
        "80s" => "80'ler",
        "90s" => "90'lar",
        "00s" | "2000s" => "2000'ler",
        "soundtrack" => "Film müziği",
        "instrumental" => "Enstrümantal",
        "female vocalists" => "Kadın vokal",
        "male vocalists" => "Erkek vokal",
        "rnb" | "r b" | "r and b" => "R&B",
        "soul" => "Soul",
        "trap" => "Trap",
        "psychedelic" => "Psikedelik",
        "psychedelic rock" => "Psikedelik rock",
        "oriental" => "Oryantal",
        "sufi" => "Tasavvuf",
        "lo fi" | "lofi" => "Lo-fi",
        "house" => "House",
        "techno" => "Tekno",
        "blues" => "Blues",
        "reggae" => "Reggae",
        "punk" => "Punk",
        "ambient" => "Ambiyans",
        "world" => "Dünya müziği",
        "singer songwriter" => "Söz yazarı",
        "piano" => "Piyano",
        "happy" => "Neşeli",
        "party" => "Parti",
        "upbeat" => "Hareketli",
        "mellow" => "Yumuşak",
        "relax" | "relaxing" => "Rahatlatıcı",
        _ => return capitalise(tag.trim()),
    };
    l.to_string()
}

fn capitalise(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}

// ---------------------------------------------------------------- text utils

/// Lower case that keeps Turkish İ as i.
fn lower(s: &str) -> String {
    s.replace('İ', "i").to_lowercase()
}

/// Matching key: lower case, Turkish letters folded to ASCII, punctuation
/// as spaces, whitespace collapsed.
fn norm(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    let mut space = true;
    for c in lower(s).chars() {
        let c = match c {
            'ı' => 'i',
            'ğ' => 'g',
            'ş' => 's',
            'ç' => 'c',
            'ö' => 'o',
            'ü' => 'u',
            'â' | 'á' | 'à' | 'ä' => 'a',
            'î' | 'í' => 'i',
            'û' | 'ú' => 'u',
            'é' | 'è' | 'ê' => 'e',
            c => c,
        };
        if c.is_alphanumeric() {
            o.push(c);
            space = false;
        } else if !space {
            o.push(' ');
            space = true;
        }
    }
    o.trim_end().to_string()
}

/// "Song - Remastered 2011" / "Song (feat. X)" → "Song"
fn clean_title(s: &str) -> String {
    let mut t = s.split(" - ").next().unwrap_or(s).to_string();
    for (open, close) in [('(', ')'), ('[', ']')] {
        while let Some(a) = t.find(open) {
            let Some(b) = t[a..].find(close).map(|b| a + b) else { break };
            let inner = lower(&t[a + 1..b]);
            if ["feat", "ft.", "with ", "remaster", "version", "edit", "deluxe", "mono", "stereo", "bonus"].iter().any(|m| inner.contains(m)) {
                t.replace_range(a..=b, "");
            } else {
                break;
            }
        }
    }
    t.trim().to_string()
}

fn cand_key(artist: &str, title: &str) -> String {
    format!("{}|{}", norm(artist), norm(&clean_title(title)))
}

fn name_match(a: &str, b: &str) -> bool {
    let (x, y) = (norm(a), norm(b));
    if x.is_empty() || y.is_empty() {
        return false;
    }
    x == y || (x.chars().count().min(y.chars().count()) >= 4 && (x.contains(&y) || y.contains(&x)))
}

fn title_match(a: &str, b: &str) -> bool {
    let (x, y) = (norm(&clean_title(a)), norm(&clean_title(b)));
    if x.is_empty() || y.is_empty() {
        return false;
    }
    x == y || (x.chars().count().min(y.chars().count()) >= 4 && (x.starts_with(&y) || y.starts_with(&x)))
}

fn items(v: &Value) -> Vec<&Value> {
    match v {
        Value::Array(a) => a.iter().collect(),
        Value::Object(_) => vec![v],
        _ => Vec::new(),
    }
}

fn num(v: &Value) -> f32 {
    v.as_f64().or_else(|| v.as_str().and_then(|s| s.parse().ok())).unwrap_or(0.0) as f32
}

struct Rng(u64);
impl Rng {
    fn new() -> Rng {
        Rng(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(7) | 1)
    }
    fn f(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        ((self.0 >> 40) as f32) / (1u64 << 24) as f32
    }
}

// ---------------------------------------------------------------- Spotify

fn sp_search(api: &Api, q: &str, limit: usize, offset: usize) -> Result<Vec<TrackRow>, String> {
    let v = api.get(&format!("/search?type=track&limit={limit}&offset={offset}&market=from_token&q={}", enc(q)))?;
    Ok(v.pointer("/tracks/items")
        .and_then(|x| x.as_array())
        .map(|a| a.iter().filter(|t| t["is_playable"].as_bool() != Some(false)).filter_map(track_of).filter(|r| r.uri.starts_with("spotify:track:") && !is_unplayable(&r.uri)).collect())
        .unwrap_or_default())
}

/// Last.fm (artist, title) → Spotify track, cached (also "not found").
fn resolve(api: &Api, artist: &str, title: &str) -> Option<TrackRow> {
    let ck = format!("sp|{}", cand_key(artist, title));
    if let Some(v) = cache_get(&ck) {
        return row_from_json(&v).filter(|r| !is_unplayable(&r.uri));
    }
    let (a, t) = (artist.replace('"', ""), clean_title(title).replace('"', ""));
    let mut found = None;
    for q in [format!("track:\"{t}\" artist:\"{a}\""), format!("{a} {t}")] {
        match sp_search(api, &q, 5, 0) {
            Ok(rows) => {
                if let Some(r) = rows.into_iter().find(|r| r.artists.iter().any(|x| name_match(&x.0, artist)) && title_match(&r.name, title)) {
                    found = Some(r);
                    break;
                }
            }
            Err(_) => return None, // network trouble: do not cache a miss
        }
    }
    cache_put(&ck, &found.as_ref().map(row_json).unwrap_or(Value::Null));
    found
}

fn row_json(r: &TrackRow) -> Value {
    json!({
        "uri": r.uri, "name": r.name, "album": r.album, "album_id": r.album_id, "image": r.image, "image_large": r.image_large, "dur": r.duration_ms,
        "artists": r.artists.iter().map(|(n, i)| json!([n, i])).collect::<Vec<_>>(),
    })
}

fn row_from_json(v: &Value) -> Option<TrackRow> {
    let s = |k: &str| v[k].as_str().unwrap_or("").to_string();
    let uri = v["uri"].as_str()?.to_string();
    Some(TrackRow {
        uri,
        name: s("name"),
        album: s("album"),
        album_id: s("album_id"),
        image: s("image"),
        image_large: s("image_large"),
        duration_ms: v["dur"].as_u64().unwrap_or(0),
        artists: v["artists"].as_array().map(|a| a.iter().map(|p| (p[0].as_str().unwrap_or("").to_string(), p[1].as_str().unwrap_or("").to_string())).collect()).unwrap_or_default(),
    })
}

// ---------------------------------------------------------------- Last.fm + cache

fn agent() -> &'static ureq::Agent {
    static A: OnceLock<ureq::Agent> = OnceLock::new();
    A.get_or_init(|| ureq::AgentBuilder::new().user_agent(USER_AGENT).timeout(Duration::from_secs(15)).build())
}

/// Read-only Last.fm call (api_key only), cached for 7 days. `Err` only on
/// network / key trouble; "not found" is an empty `Ok(Null)`.
fn lfm(key: &str, method: &str, params: &[(&str, &str)]) -> Result<Value, ()> {
    let mut q = format!("method={method}");
    for (k, v) in params {
        q.push_str(&format!("&{k}={}", enc(v)));
    }
    let ck = format!("lfm|{}", lower(&q));
    if let Some(v) = cache_get(&ck) {
        return Ok(v);
    }
    let url = format!("{LFM_URL}?{q}&api_key={}&format=json", enc(key));
    for attempt in 0..4u64 {
        let v: Option<Value> = match agent().get(&url).call() {
            Ok(r) => r.into_json::<Value>().ok(),
            Err(ureq::Error::Status(code, r)) => match r.into_json::<Value>() {
                Ok(v) if v.get("error").is_some() => Some(v),
                _ if code == 429 || code >= 500 => None,
                _ => return Err(()),
            },
            Err(_) => None,
        };
        match v {
            Some(v) => match v.get("error").and_then(|e| e.as_i64()) {
                None => {
                    cache_put(&ck, &v);
                    return Ok(v);
                }
                Some(6) => {
                    cache_put(&ck, &Value::Null);
                    return Ok(Value::Null);
                }
                // rate limit / temporary
                Some(8 | 11 | 16 | 29) => std::thread::sleep(Duration::from_millis(1500 * (attempt + 1))),
                Some(_) => return Err(()),
            },
            None => std::thread::sleep(Duration::from_millis(250 * (attempt + 1))),
        }
    }
    Err(())
}

fn cache_dir() -> std::path::PathBuf {
    crate::soloist::data_dir().join("genre_cache")
}

fn unix_now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

fn fnv64(s: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

fn cache_path(k: &str) -> std::path::PathBuf {
    cache_dir().join(format!("{:016x}.json", fnv64(k)))
}

fn cache_get(k: &str) -> Option<Value> {
    let s = std::fs::read_to_string(cache_path(k)).ok()?;
    let v: Value = serde_json::from_str(&s).ok()?;
    (v["k"].as_str() == Some(k) && unix_now() - v["t"].as_i64().unwrap_or(0) < CACHE_TTL).then(|| v["v"].clone())
}

fn cache_put(k: &str, v: &Value) {
    let _ = std::fs::create_dir_all(cache_dir());
    let p = cache_path(k);
    let tmp = p.with_extension("tmp");
    if std::fs::write(&tmp, json!({"k": k, "t": unix_now(), "v": v}).to_string()).is_ok() {
        let _ = std::fs::rename(&tmp, &p);
    }
}

/// Once per run: delete cache files older than twice the TTL.
fn prune_cache_once() {
    if PRUNED.swap(true, Ordering::Relaxed) {
        return;
    }
    let Ok(rd) = std::fs::read_dir(cache_dir()) else { return };
    let max = Duration::from_secs((CACHE_TTL * 2) as u64);
    for e in rd.flatten() {
        let p = e.path();
        if p.extension().and_then(|x| x.to_str()) != Some("json") {
            continue;
        }
        if let Ok(age) = e.metadata().and_then(|m| m.modified()).map(|m| m.elapsed().unwrap_or_default()) {
            if age > max {
                let _ = std::fs::remove_file(p);
            }
        }
    }
}

// ---------------------------------------------------------------- tests

#[cfg(test)]
mod tests {
    use super::*;

    fn t(v: &[(&str, f32)]) -> Vec<(String, f32)> {
        v.iter().map(|(a, b)| (a.to_string(), *b)).collect()
    }

    #[test]
    fn tag_filter_drops_junk() {
        let raw = t(&[
            ("Arabesk", 1.0),
            ("seen live", 0.9),
            ("1993", 0.8),
            ("Müslüm Gürses", 0.7),
            ("turkish", 0.6),
            ("My Favorites", 0.5),
            ("80s", 0.3),
            ("obscure", 0.05),
            ("ARABESK", 0.2),
        ]);
        let got = clean_tags(&raw, &["Müslüm Gürses".to_string()]);
        let names: Vec<&str> = got.iter().map(|x| x.0.as_str()).collect();
        assert_eq!(names, vec!["arabesk", "turkish", "80s"]);
        assert!((got[0].1 - 1.0).abs() < 1e-6);
        // relative weights
        let got = clean_tags(&t(&[("rock", 0.5), ("pop", 0.25)]), &[]);
        assert!((got[0].1 - 1.0).abs() < 1e-6 && (got[1].1 - 0.5).abs() < 1e-6);
        // artist name inside a tag, and Turkish İ lower-casing
        assert!(is_junk_tag("tarkan best", &["Tarkan".to_string()]));
        assert_eq!(clean_tags(&t(&[("İstanbul", 1.0)]), &[])[0].0, "istanbul");
    }

    #[test]
    fn turkish_detection_and_localisation() {
        let seed = Seed { name: "Gitme".into(), artists: vec!["Sezen Aksu".into()], ..Default::default() };
        assert!(is_turkish_seed(&t(&[("turkish pop", 1.0), ("pop", 0.8)]), &seed));
        assert!(!is_turkish_seed(&t(&[("pop", 1.0)]), &seed));
        let s2 = Seed { name: "Kış Güneşi".into(), artists: vec!["Tarkan".into()], ..Default::default() };
        assert!(is_turkish_seed(&[], &s2));
        assert!(is_turkish_seed(&t(&[("pop", 1.0)]), &s2));
        assert!(!is_turkish_seed(&t(&[("azerbaijani", 1.0)]), &s2));
        assert_eq!(localize("pop", true), "turkish pop");
        assert_eq!(localize("pop", false), "pop");
        assert_eq!(localize("arabesk", true), "arabesk");
        // "pop" and "turkish pop" collapse into one chip; bare "Türkçe" goes last
        let chips = chip_tags(&t(&[("turkish", 1.0), ("turkish pop", 0.9), ("pop", 0.8), ("slow", 0.5)]), true);
        let labels: Vec<&str> = chips.iter().map(|c| c.1.as_str()).collect();
        assert_eq!(labels, vec!["Türkçe pop", "Slow", "Türkçe"]);
    }

    #[test]
    fn turkish_labels() {
        assert_eq!(label_tr("arabesk"), "Arabesk");
        assert_eq!(label_tr("Arabesque"), "Arabesk");
        assert_eq!(label_tr("fantezi"), "Fantezi");
        assert_eq!(label_tr("Turkish Folk"), "Türk halk müziği");
        assert_eq!(label_tr("türk halk müziği"), "Türk halk müziği");
        assert_eq!(label_tr("türkçe pop"), "Türkçe pop");
        assert_eq!(label_tr("turkish pop"), "Türkçe pop");
        assert_eq!(label_tr("Hip-Hop"), "Hip hop");
        assert_eq!(label_tr("acoustic"), "Akustik");
        assert_eq!(label_tr("slow"), "Slow");
        assert_eq!(label_tr("90s"), "90'lar");
        assert_eq!(label_tr("shoegaze"), "Shoegaze");
        assert_eq!(label_tr("özgün müzik"), "Özgün müzik");
    }

    #[test]
    fn artist_caps_and_runs() {
        let mut items = Vec::new();
        for i in 0..8 {
            items.push((10.0 - i as f32 * 0.1, "a".to_string(), format!("a{i}")));
        }
        for i in 0..3 {
            items.push((5.0 - i as f32, "b".to_string(), format!("b{i}")));
        }
        items.push((1.0, "c".to_string(), "c0".to_string()));
        let out = order_with_caps(items, &|_| MAX_PER_ARTIST, MAX_RUN);
        let art: Vec<char> = out.iter().map(|s| s.chars().next().unwrap()).collect();
        assert_eq!(art.iter().filter(|c| **c == 'a').count(), 4);
        for w in art.windows(3) {
            assert!(!(w[0] == w[1] && w[1] == w[2]), "three in a row: {art:?}");
        }
        assert_eq!(out[0], "a0"); // best first
        // a lone artist cannot fill more than max_run slots
        let solo = order_with_caps((0..5).map(|i| (1.0, "x".to_string(), i)).collect(), &|_| 10, 2);
        assert_eq!(solo.len(), 2);
    }

    #[test]
    fn scoring() {
        let mut p = Pool::default();
        p.add("Ferdi Tayfur", "Ben de Özledim", 1.0, true, None);
        p.add("ferdi tayfur", "Ben De Özledim (Remastered)", 0.5, false, None);
        p.add("Other", "Song", 0.8, false, None);
        assert_eq!(p.map.len(), 2);
        let c = &p.map[&cand_key("Ferdi Tayfur", "Ben de Özledim")];
        assert!((c.score - 1.2).abs() < 1e-5 && c.tr);
        let set: HashSet<String> = [norm("OTHER")].into_iter().collect();
        p.boost_artists(&set, 0.4);
        assert!((p.map[&cand_key("Other", "Song")].score - 1.2).abs() < 1e-5);
        // tag overlap
        let a = t(&[("arabesk", 1.0), ("turkish", 0.5)]);
        assert!((tag_overlap(&a, &a) - 1.0).abs() < 1e-6);
        assert_eq!(tag_overlap(&a, &t(&[("rock", 1.0)])), 0.0);
        assert!((tag_overlap(&a, &t(&[("Arabesk", 1.0)])) - 1.0 / 1.5).abs() < 1e-6);
        // Turkish seeds push non-Turkish candidates down
        assert!(final_score(1.0, true, false) < final_score(1.0, true, true));
        assert_eq!(final_score(1.0, false, false), 1.0);
    }

    #[test]
    fn text_matching() {
        assert_eq!(norm("Müslüm  Gürses!"), "muslum gurses");
        assert_eq!(norm("İSTANBUL"), "istanbul");
        assert_eq!(clean_title("Gitme - Remastered 2011"), "Gitme");
        assert_eq!(clean_title("Song (feat. X) [Deluxe Edition]"), "Song");
        assert_eq!(clean_title("Song (Akustik)"), "Song (Akustik)");
        assert!(name_match("Muslum Gurses", "Müslüm Gürses"));
        assert!(!name_match("Ali", "Alice"));
        assert!(title_match("Kış Güneşi - Live", "Kis Gunesi"));
        assert!(!title_match("Gitme", "Gel"));
        assert_eq!(items(&json!({"name": "x"})).len(), 1);
        assert_eq!(num(&json!("0.5")), 0.5);
        let r = TrackRow { uri: "spotify:track:1".into(), name: "n".into(), artists: vec![("a".into(), "id".into())], duration_ms: 5, ..Default::default() };
        let back = row_from_json(&row_json(&r)).unwrap();
        assert_eq!((back.uri, back.artists, back.duration_ms), (r.uri, r.artists, 5));
    }
}
