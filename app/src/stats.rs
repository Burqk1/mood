//! Local "Wrapped"-style listening history.
//!
//! Every finished play (≥ 30 s or ≥ 50 % of the track) is appended as one JSON
//! line to `%APPDATA%\muzik\history.jsonl`. A single background thread first
//! loads the existing file and then serves appends, so nothing is ever read
//! twice and the UI thread never touches the disk.

use crate::*;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::io::{BufRead, Write as _};
use std::sync::mpsc;
use std::time::{SystemTime, UNIX_EPOCH};

const CAP: usize = 200_000;
const PAUSE_END: Duration = Duration::from_secs(600);
const MIN_MS: f64 = 30_000.0;

#[derive(Clone, Debug)]
pub enum StatsAction {
    PlayTrack(String),
    OpenArtist(String),
    OpenAlbum(String),
}

#[derive(Clone)]
struct Entry {
    ts: i64,
    uri: Arc<str>,
    name: Arc<str>,
    artists: Arc<str>,
    album: Arc<str>,
    album_id: Arc<str>,
    image: Arc<str>,
    ms: u64,
    /// track length (ms), 0 when unknown
    dur: u64,
}

#[derive(Default)]
struct Interner(HashSet<Arc<str>>);
impl Interner {
    fn get(&mut self, s: &str) -> Arc<str> {
        if let Some(a) = self.0.get(s) {
            return a.clone();
        }
        let a: Arc<str> = Arc::from(s);
        self.0.insert(a.clone());
        a
    }
}

/// The play currently being listened to.
struct Cur {
    uri: String,
    name: String,
    artists: String,
    album: String,
    album_id: String,
    image: String,
    dur: f64,
    ctx: String,
    ts: i64,
    listened: f64,
    last: Option<Instant>,
    paused_at: Option<Instant>,
    last_pos: f64,
}

impl Cur {
    fn new(st: &soloist::State) -> Option<Cur> {
        let t = st.track.as_ref()?;
        if t.uri.is_empty() {
            return None;
        }
        let mut c = Cur {
            uri: t.uri.clone(),
            name: t.name.clone(),
            artists: t.artists.clone(),
            album: t.album.clone(),
            album_id: String::new(),
            image: t.cover_large.clone(),
            dur: t.duration_ms,
            ctx: st.context.clone(),
            ts: 0,
            listened: 0.0,
            last: None,
            paused_at: None,
            last_pos: 0.0,
        };
        c.fill_row(st);
        Some(c)
    }
    fn fill_row(&mut self, st: &soloist::State) {
        if let Some(r) = &st.current_row {
            if r.uri == self.uri {
                if self.album_id.is_empty() {
                    self.album_id = r.album_id.clone();
                }
                if !r.image_large.is_empty() && self.image != r.image_large {
                    self.image = r.image_large.clone();
                }
                if self.album.is_empty() {
                    self.album = r.album.clone();
                }
            }
        }
    }
    fn counted(&self) -> bool {
        self.listened >= MIN_MS || (self.dur > 0.0 && self.listened >= self.dur * 0.5)
    }
}

enum Msg {
    Line(String),
    Sync(mpsc::Sender<()>),
}

type Loaded = (Vec<Entry>, Interner);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Period {
    Week,
    Month,
    Year,
    All,
}
const PERIODS: [(Period, &str); 4] = [(Period::Week, "Bu hafta"), (Period::Month, "Bu ay"), (Period::Year, "Bu yıl"), (Period::All, "Tüm zamanlar")];

struct TopTrack {
    uri: Arc<str>,
    name: Arc<str>,
    artists: Arc<str>,
    image: Arc<str>,
    count: u32,
    ms: u64,
}
struct TopAlbum {
    id: Arc<str>,
    name: Arc<str>,
    artist: String,
    image: Arc<str>,
    count: u32,
}

#[derive(Default)]
struct Agg {
    total_ms: u64,
    plays: u32,
    tracks: usize,
    artists: usize,
    top_tracks: Vec<TopTrack>,
    top_artists: Vec<(String, u32, u64)>,
    top_albums: Vec<TopAlbum>,
    hours: [u64; 24],
    days: [u64; 7],
    streak: u32,
    peak_hour: Option<usize>,
}

pub struct Stats {
    ctx: egui::Context,
    entries: Vec<Entry>,
    intern: Interner,
    cur: Option<Cur>,
    tx: Option<mpsc::Sender<Msg>>,
    load_rx: Option<mpsc::Receiver<Loaded>>,
    loaded: bool,
    period: Period,
    dirty: bool,
    agg: Agg,
    agg_day: i64,
    off: i64,
}

fn unix_now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

fn history_path() -> std::path::PathBuf {
    std::path::PathBuf::from(std::env::var("APPDATA").unwrap_or_default()).join("muzik").join("history.jsonl")
}

/// Current local UTC offset in seconds (applied to the whole history).
#[cfg(windows)]
fn utc_offset_secs() -> i64 {
    #[repr(C)]
    #[allow(dead_code)]
    struct Tzi {
        bias: i32,
        sname: [u16; 32],
        sdate: [u16; 8],
        sbias: i32,
        dname: [u16; 32],
        ddate: [u16; 8],
        dbias: i32,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetTimeZoneInformation(p: *mut Tzi) -> u32;
    }
    let mut t: Tzi = unsafe { std::mem::zeroed() };
    let r = unsafe { GetTimeZoneInformation(&mut t) };
    if r == u32::MAX {
        return 0;
    }
    let b = t.bias + if r == 2 { t.dbias } else { t.sbias };
    -(b as i64) * 60
}
#[cfg(not(windows))]
fn utc_offset_secs() -> i64 {
    0
}

fn civil(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + if m <= 2 { 1 } else { 0 }, m, d)
}

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Monday = 0
fn weekday(day: i64) -> usize {
    (day + 3).rem_euclid(7) as usize
}

fn parse_line(l: &str, it: &mut Interner) -> Option<Entry> {
    let v: Value = serde_json::from_str(l).ok()?;
    let s = |k: &str| v[k].as_str().unwrap_or("").to_string();
    let uri = s("uri");
    if uri.is_empty() {
        return None;
    }
    Some(Entry {
        ts: v["ts"].as_i64()?,
        uri: it.get(&uri),
        name: it.get(&s("name")),
        artists: it.get(&s("artists")),
        album: it.get(&s("album")),
        album_id: it.get(&s("album_id")),
        image: it.get(&s("image")),
        ms: v["ms"].as_u64().unwrap_or(0),
        dur: v["dur"].as_u64().unwrap_or(0),
    })
}

fn writer(rx: mpsc::Receiver<Msg>, load_tx: mpsc::Sender<Loaded>, ctx: egui::Context) {
    let path = history_path();
    // 1) load
    let mut it = Interner::default();
    let mut v = Vec::new();
    if let Ok(f) = std::fs::File::open(&path) {
        for l in std::io::BufReader::new(f).lines().map_while(Result::ok) {
            let l = l.trim_start_matches('\u{feff}');
            if l.trim().is_empty() {
                continue;
            }
            if let Some(e) = parse_line(l, &mut it) {
                v.push(e);
            }
        }
    }
    if v.len() > CAP {
        v.drain(..v.len() - CAP);
    }
    let _ = load_tx.send((v, it));
    ctx.request_repaint();
    // 2) append
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let mut out: Option<std::io::BufWriter<std::fs::File>> = None;
    while let Ok(first) = rx.recv() {
        let mut acks = Vec::new();
        let mut next = Some(first);
        while let Some(m) = next {
            match m {
                Msg::Line(s) => {
                    if out.is_none() {
                        out = std::fs::OpenOptions::new().create(true).append(true).open(&path).ok().map(std::io::BufWriter::new);
                    }
                    if let Some(w) = out.as_mut() {
                        let _ = w.write_all(s.as_bytes());
                        let _ = w.write_all(b"\n");
                    }
                }
                Msg::Sync(a) => acks.push(a),
            }
            next = rx.try_recv().ok();
        }
        if let Some(w) = out.as_mut() {
            let _ = w.flush();
        }
        for a in acks {
            let _ = a.send(());
        }
    }
}

impl Stats {
    pub fn new(ctx: egui::Context) -> Stats {
        let (tx, rx) = mpsc::channel::<Msg>();
        let (ltx, lrx) = mpsc::channel::<Loaded>();
        let c2 = ctx.clone();
        let ok = std::thread::Builder::new().name("history".into()).spawn(move || writer(rx, ltx, c2)).is_ok();
        Stats {
            ctx,
            entries: Vec::new(),
            intern: Interner::default(),
            cur: None,
            tx: ok.then_some(tx),
            load_rx: Some(lrx),
            loaded: !ok,
            period: Period::Month,
            dirty: true,
            agg: Agg::default(),
            agg_day: 0,
            off: utc_offset_secs(),
        }
    }

    /// Called every frame; O(1).
    pub fn tick(&mut self, st: &soloist::State) {
        if let Some(rx) = &self.load_rx {
            if let Ok((mut v, mut it)) = rx.try_recv() {
                for s in self.intern.0.drain() {
                    it.0.insert(s);
                }
                v.append(&mut self.entries);
                if v.len() > CAP {
                    v.drain(..v.len() - CAP);
                }
                self.entries = v;
                self.intern = it;
                self.loaded = true;
                self.load_rx = None;
                self.dirty = true;
            }
        }

        let now = Instant::now();
        let uri = st.track.as_ref().map_or("", |t| t.uri.as_str());
        if self.cur.as_ref().map_or("", |c| c.uri.as_str()) != uri {
            self.close();
            self.cur = Cur::new(st);
        }
        let Some(c) = self.cur.as_mut() else { return };
        if c.album_id.is_empty() || c.image.is_empty() {
            c.fill_row(st);
        }
        let mut restart = false;
        if st.playing() {
            c.paused_at = None;
            let pos = st.position_ms();
            // repeat-one: position wrapped from the end back to the start
            if c.dur > 0.0 && c.last_pos > c.dur * 0.8 && pos < 5000.0 && c.listened > 0.0 {
                restart = true;
            }
            c.last_pos = pos;
            if !restart {
                if let Some(l) = c.last {
                    c.listened += now.duration_since(l).as_secs_f64() * 1000.0;
                    if c.dur > 0.0 {
                        c.listened = c.listened.min(c.dur);
                    }
                }
                if c.ts == 0 {
                    c.ts = unix_now();
                }
                c.last = Some(now);
            }
        } else {
            c.last = None;
            let p = *c.paused_at.get_or_insert(now);
            if c.listened > 0.0 && now.duration_since(p) > PAUSE_END {
                restart = true;
            }
        }
        if restart {
            self.close();
            if let Some(c) = self.cur.as_mut() {
                if st.playing() {
                    c.ts = unix_now();
                    c.last = Some(now);
                }
            }
        }
    }

    /// Finalizes the current play (if counted) and resets it in place.
    fn close(&mut self) {
        let Some(c) = self.cur.as_mut() else { return };
        let counted = c.counted();
        let ms = c.listened.round() as u64;
        let ts = if c.ts == 0 { unix_now() } else { c.ts };
        c.listened = 0.0;
        c.ts = 0;
        c.last = None;
        if !counted {
            return;
        }
        let mut line = serde_json::json!({
            "ts": ts, "uri": c.uri, "name": c.name, "artists": c.artists, "album": c.album,
            "album_id": c.album_id, "image": c.image, "ms": ms, "dur": c.dur.round() as u64, "ctx": c.ctx,
        });
        if crate::youtube::id_from_link(&c.uri).is_some() {
            // (Spotify lines stay as they were)
            line["src"] = "youtube".into();
        }
        let line = line.to_string();
        let e = Entry {
            ts,
            uri: self.intern.get(&c.uri),
            name: self.intern.get(&c.name),
            artists: self.intern.get(&c.artists),
            album: self.intern.get(&c.album),
            album_id: self.intern.get(&c.album_id),
            image: self.intern.get(&c.image),
            ms,
            dur: c.dur.round() as u64,
        };
        if let Some(tx) = &self.tx {
            let _ = tx.send(Msg::Line(line));
        }
        self.entries.push(e);
        if self.entries.len() > CAP + 1000 {
            let n = self.entries.len() - CAP;
            self.entries.drain(..n);
        }
        self.dirty = true;
        self.ctx.request_repaint();
    }

    /// Call on exit: records the running play and waits (≤ 1 s) for the disk.
    pub fn flush(&mut self) {
        self.close();
        if let Some(tx) = &self.tx {
            let (a, b) = mpsc::channel();
            if tx.send(Msg::Sync(a)).is_ok() {
                let _ = b.recv_timeout(Duration::from_secs(1));
            }
        }
    }

    /// Changes whenever a play is recorded or the file finished loading;
    /// None until then (smart lists wait for the full history).
    pub fn version(&self) -> Option<(usize, i64)> {
        self.loaded.then(|| (self.entries.len(), self.entries.last().map_or(0, |e| e.ts)))
    }

    /// Copy of every recorded play for the smart lists (shares the strings).
    pub fn plays(&self) -> Vec<crate::smart_lists::Play> {
        self.entries
            .iter()
            .map(|e| crate::smart_lists::Play {
                ts: e.ts,
                uri: e.uri.clone(),
                name: e.name.clone(),
                artists: e.artists.clone(),
                album: e.album.clone(),
                album_id: e.album_id.clone(),
                image: e.image.clone(),
                dur: e.dur,
            })
            .collect()
    }

    fn today(&self) -> i64 {
        (unix_now() + self.off).div_euclid(86_400)
    }

    fn compute(&mut self) {
        let today = self.today();
        let start_day = match self.period {
            Period::Week => today - weekday(today) as i64,
            Period::Month => {
                let (y, m, _) = civil(today);
                days_from_civil(y, m, 1)
            }
            Period::Year => {
                let (y, _, _) = civil(today);
                days_from_civil(y, 1, 1)
            }
            Period::All => i64::MIN / 2,
        };
        let start_ts = start_day.saturating_mul(86_400) - self.off;
        let off = self.off;

        let mut a = Agg::default();
        let mut tracks: HashMap<&str, (u32, u64, &Entry)> = HashMap::new();
        let mut artists: HashMap<&str, (u32, u64)> = HashMap::new();
        let mut albums: HashMap<&str, (u32, u64, &Entry)> = HashMap::new();
        let mut days: Vec<i64> = Vec::new();
        for e in self.entries.iter().filter(|e| e.ts >= start_ts) {
            a.total_ms += e.ms;
            a.plays += 1;
            let t = tracks.entry(&e.uri).or_insert((0, 0, e));
            t.0 += 1;
            t.1 += e.ms;
            t.2 = e;
            for ar in e.artists.split(", ").map(str::trim).filter(|s| !s.is_empty()) {
                let x = artists.entry(ar).or_insert((0, 0));
                x.0 += 1;
                x.1 += e.ms;
            }
            let key: &str = if !e.album_id.is_empty() { &e.album_id } else { &e.album };
            if !key.is_empty() {
                let x = albums.entry(key).or_insert((0, 0, e));
                x.0 += 1;
                x.1 += e.ms;
                if x.2.image.is_empty() {
                    x.2 = e;
                }
            }
            let local = e.ts + off;
            let day = local.div_euclid(86_400);
            a.hours[(local.rem_euclid(86_400) / 3600) as usize] += e.ms;
            a.days[weekday(day)] += e.ms;
            if days.last() != Some(&day) {
                days.push(day);
            }
        }
        a.tracks = tracks.len();
        a.artists = artists.len();

        let mut tv: Vec<_> = tracks.into_values().collect();
        tv.sort_unstable_by(|x, y| y.0.cmp(&x.0).then(y.1.cmp(&x.1)));
        a.top_tracks = tv
            .into_iter()
            .take(10)
            .map(|(c, ms, e)| TopTrack { uri: e.uri.clone(), name: e.name.clone(), artists: e.artists.clone(), image: e.image.clone(), count: c, ms })
            .collect();

        let mut av: Vec<_> = artists.into_iter().collect();
        av.sort_unstable_by(|x, y| y.1 .0.cmp(&x.1 .0).then(y.1 .1.cmp(&x.1 .1)));
        a.top_artists = av.into_iter().take(10).map(|(n, (c, ms))| (n.to_string(), c, ms)).collect();

        let mut alv: Vec<_> = albums.into_values().collect();
        alv.sort_unstable_by(|x, y| y.0.cmp(&x.0).then(y.1.cmp(&x.1)));
        a.top_albums = alv
            .into_iter()
            .take(8)
            .map(|(c, _, e)| TopAlbum {
                id: e.album_id.clone(),
                name: if e.album.is_empty() { e.name.clone() } else { e.album.clone() },
                artist: e.artists.split(", ").next().unwrap_or("").to_string(),
                image: e.image.clone(),
                count: c,
            })
            .collect();

        days.sort_unstable();
        days.dedup();
        let (mut best, mut run) = (0u32, 0u32);
        for (i, d) in days.iter().enumerate() {
            run = if i > 0 && *d == days[i - 1] + 1 { run + 1 } else { 1 };
            best = best.max(run);
        }
        a.streak = best;
        a.peak_hour = (a.total_ms > 0).then(|| (0..24).max_by_key(|&h| a.hours[h]).unwrap_or(0));

        self.agg = a;
        self.agg_day = today;
        self.dirty = false;
    }

    pub fn draw(&mut self, ui: &mut egui::Ui, accent: [f32; 3], img: &mut dyn FnMut(&egui::Ui, &str, Rect, f32)) -> Option<StatsAction> {
        if self.dirty || self.agg_day != self.today() {
            self.compute();
        }
        let mut act = None;
        let mut period = self.period;
        let loaded = self.loaded;
        let total_plays = self.entries.len();
        let a = &self.agg;
        let acc = rgb(accent);
        egui::ScrollArea::vertical().id_salt("stats").auto_shrink([false, false]).show(ui, |ui| {
            ui.label(egui::RichText::new("Dinleme istatistiklerin").font(f_serif(42.0)).color(WHITE));
            ui.add_space(4.0);
            let sub = if loaded { format!("YEREL GEÇMİŞ · TOPLAM {} DİNLEME", fmt_n(total_plays as u64)) } else { "GEÇMİŞ YÜKLENİYOR…".to_string() };
            let g = kicker(ui, &sub, 11.0, faint());
            let (r, _) = ui.allocate_exact_size(g.size(), Sense::hover());
            ui.painter().galley(r.min, g, faint());
            ui.add_space(18.0);

            segmented(ui, &mut period);
            ui.add_space(22.0);

            if a.plays == 0 {
                empty(ui, loaded);
                return;
            }

            tiles(ui, a);

            let w = ui.available_width();
            if w > 980.0 {
                ui.columns(2, |cols| {
                    if let Some(x) = artists_list(&mut cols[0], a) {
                        act = Some(x);
                    }
                    if let Some(x) = tracks_list(&mut cols[1], a, &mut *img) {
                        act = Some(x);
                    }
                });
            } else {
                if let Some(x) = artists_list(ui, a) {
                    act = Some(x);
                }
                if let Some(x) = tracks_list(ui, a, &mut *img) {
                    act = Some(x);
                }
            }

            if let Some(x) = albums_grid(ui, a, &mut *img) {
                act = Some(x);
            }

            section(ui, "Ne zaman dinliyorsun");
            let w = ui.available_width();
            let gap = 14.0;
            let hours_lbl = |i: usize| if i % 6 == 0 { Some(format!("{i:02}")) } else { None };
            let day_names = ["Pzt", "Sal", "Çar", "Per", "Cum", "Cmt", "Paz"];
            if w > 820.0 {
                let (row, _) = ui.allocate_exact_size(Vec2::new(w, 190.0), Sense::hover());
                let lw = (w - gap) * 0.62;
                let l = Rect::from_min_size(row.min, Vec2::new(lw, row.height()));
                let r = Rect::from_min_max(Pos2::new(l.right() + gap, row.top()), row.max);
                histogram(ui, l, "GÜNÜN SAATLERİ", &a.hours, acc, "h", hours_lbl, |i| format!("{i:02}:00"));
                histogram(ui, r, "HAFTANIN GÜNLERİ", &a.days, acc, "d", |i| Some(day_names[i].to_string()), |i| day_names[i].to_string());
            } else {
                let (l, _) = ui.allocate_exact_size(Vec2::new(w, 190.0), Sense::hover());
                histogram(ui, l, "GÜNÜN SAATLERİ", &a.hours, acc, "h", hours_lbl, |i| format!("{i:02}:00"));
                ui.add_space(gap);
                let (r, _) = ui.allocate_exact_size(Vec2::new(w, 190.0), Sense::hover());
                histogram(ui, r, "HAFTANIN GÜNLERİ", &a.days, acc, "d", |i| Some(day_names[i].to_string()), |i| day_names[i].to_string());
            }
            ui.add_space(40.0);
        });
        if period != self.period {
            self.period = period;
            self.dirty = true;
        }
        act
    }
}

// ------------------------------------------------------------ formatting

fn fmt_n(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push('.');
        }
        out.push(ch);
    }
    out
}

fn fmt_dur(ms: u64) -> String {
    let m = ms / 60_000;
    let h = m / 60;
    if h > 0 {
        format!("{} sa {} dk", fmt_n(h), m % 60)
    } else {
        format!("{m} dk")
    }
}

/// Numbers large, units small, all mono.
fn big_number(ui: &egui::Ui, s: &str, size: f32) -> Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::default();
    for (i, tok) in s.split(' ').enumerate() {
        let num = tok.chars().next().is_some_and(|c| c.is_ascii_digit());
        let lead = if i > 0 { if num { size * 0.3 } else { size * 0.12 } } else { 0.0 };
        let (font, col) = if num { (f_mono(size), WHITE) } else { (f_mono(size * 0.46), dim()) };
        job.append(tok, lead, egui::TextFormat { font_id: font, color: col, valign: egui::Align::BOTTOM, ..Default::default() });
    }
    ui.fonts_mut(|f| f.layout_job(job))
}

// ------------------------------------------------------------ pieces

fn section(ui: &mut egui::Ui, text: &str) {
    ui.add_space(30.0);
    ui.label(egui::RichText::new(text).font(f_serif(27.0)).color(WHITE));
    ui.add_space(12.0);
}

fn card(ui: &egui::Ui, r: Rect, hovered: bool) {
    ui.painter().rect_filled(r, 14.0, Color32::from_white_alpha(if hovered { 18 } else { 10 }));
    ui.painter().rect_stroke(r, 14.0, egui::Stroke::new(1.0, Color32::from_white_alpha(18)), egui::StrokeKind::Inside);
}

fn segmented(ui: &mut egui::Ui, period: &mut Period) {
    let seg_w: Vec<f32> = PERIODS
        .iter()
        .map(|(_, l)| ui.fonts_mut(|f| f.layout_no_wrap(l.to_string(), f_semi(13.0), WHITE)).size().x + 28.0)
        .collect();
    let total: f32 = seg_w.iter().sum::<f32>() + 6.0;
    let (r, _) = ui.allocate_exact_size(Vec2::new(total, 34.0), Sense::hover());
    ui.painter().rect_filled(r, 17.0, Color32::from_white_alpha(10));
    ui.painter().rect_stroke(r, 17.0, egui::Stroke::new(1.0, Color32::from_white_alpha(18)), egui::StrokeKind::Inside);
    let mut x = r.left() + 3.0;
    for (i, (p, label)) in PERIODS.iter().enumerate() {
        let sr = Rect::from_min_size(Pos2::new(x, r.top() + 3.0), Vec2::new(seg_w[i], r.height() - 6.0));
        x += seg_w[i];
        let resp = ui.interact(sr, ui.make_persistent_id(("stats-seg", i)), Sense::click());
        let sel = *p == *period;
        if sel {
            ui.painter().rect_filled(sr, 14.0, Color32::from_white_alpha(38));
        } else if resp.hovered() {
            ui.painter().rect_filled(sr, 14.0, Color32::from_white_alpha(14));
        }
        let col = if sel { WHITE } else { dim() };
        ui.painter().text(sr.center(), Align2::CENTER_CENTER, *label, f_semi(13.0), col);
        if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
            *period = *p;
        }
    }
}

fn empty(ui: &mut egui::Ui, loaded: bool) {
    let w = ui.available_width();
    let (r, _) = ui.allocate_exact_size(Vec2::new(w, 260.0), Sense::hover());
    card(ui, r, false);
    let p = ui.painter();
    p.text(r.center() - Vec2::new(0.0, 56.0), Align2::CENTER_CENTER, I_MUSIC, f_icon(34.0), faint());
    let title = if loaded { "Dinledikçe burası dolacak" } else { "Geçmiş yükleniyor…" };
    p.text(r.center(), Align2::CENTER_CENTER, title, f_serif(28.0), WHITE);
    let g = wrapped(
        ui,
        "30 saniyeden uzun dinlediğin her şarkı bu cihazda kaydedilir; en çok dinlediklerin, sanatçıların ve dinleme saatlerin burada görünür.",
        f_reg(14.0),
        dim(),
        (w - 80.0).min(520.0),
        3,
    );
    let gw = g.size();
    ui.painter().galley(Pos2::new(r.center().x - gw.x / 2.0, r.center().y + 30.0), g, dim());
}

fn tiles(ui: &mut egui::Ui, a: &Agg) {
    let items: [(&str, String, String); 6] = [
        ("DİNLEME SÜRESİ", fmt_dur(a.total_ms), format!("{} dakika", fmt_n(a.total_ms / 60_000))),
        ("DİNLEME", fmt_n(a.plays as u64), "sayılan çalma".to_string()),
        ("FARKLI ŞARKI", fmt_n(a.tracks as u64), "en az bir kez".to_string()),
        ("FARKLI SANATÇI", fmt_n(a.artists as u64), "dinlediğin isim".to_string()),
        ("EN UZUN SERİ", format!("{} gün", a.streak), "art arda dinlenen gün".to_string()),
        ("EN YOĞUN SAAT", a.peak_hour.map_or("—".to_string(), |h| format!("{h:02}:00")), "en çok dinlediğin saat".to_string()),
    ];
    let w = ui.available_width();
    let cols = if w > 760.0 { 3 } else { 2 };
    let gap = 14.0;
    let th = 112.0;
    let tw = (w - gap * (cols as f32 - 1.0)) / cols as f32;
    let rows = items.len().div_ceil(cols);
    let (grid, _) = ui.allocate_exact_size(Vec2::new(w, rows as f32 * th + (rows - 1) as f32 * gap), Sense::hover());
    for (i, (k, v, s)) in items.iter().enumerate() {
        let r = Rect::from_min_size(grid.min + Vec2::new((i % cols) as f32 * (tw + gap), (i / cols) as f32 * (th + gap)), Vec2::new(tw, th));
        card(ui, r, false);
        let kg = kicker(ui, k, 10.5, faint());
        ui.painter().galley(r.min + Vec2::new(18.0, 16.0), kg, faint());
        let bg = big_number(ui, v, 30.0);
        ui.painter().galley(r.min + Vec2::new(18.0, 38.0), bg, WHITE);
        let sg = wrapped(ui, s, f_reg(12.5), faint(), tw - 36.0, 1);
        ui.painter().galley(Pos2::new(r.left() + 18.0, r.bottom() - 28.0), sg, faint());
    }
}

fn meta_right(ui: &egui::Ui, r: Rect, count: u32, ms: u64) -> f32 {
    let p = ui.painter();
    let t = p.text(Pos2::new(r.right() - 14.0, r.center().y), Align2::RIGHT_CENTER, fmt_dur(ms), f_mono(11.5), faint());
    let c = p.text(Pos2::new(t.left() - 14.0, r.center().y), Align2::RIGHT_CENTER, format!("{count}×"), f_mono(12.5), dim());
    c.left()
}

fn artists_list(ui: &mut egui::Ui, a: &Agg) -> Option<StatsAction> {
    section(ui, "En çok dinlediğin sanatçılar");
    let mut act = None;
    let w = ui.available_width();
    let rh = 52.0;
    for (i, (name, count, ms)) in a.top_artists.iter().enumerate() {
        let (r, _) = ui.allocate_exact_size(Vec2::new(w, rh), Sense::hover());
        let resp = ui.interact(r, ui.make_persistent_id(("stats-ar", i)), Sense::click());
        if resp.hovered() {
            ui.painter().rect_filled(r, 10.0, Color32::from_white_alpha(14));
        }
        let rank_col = if i < 3 { WHITE } else { faint() };
        ui.painter().text(Pos2::new(r.left() + 14.0, r.center().y), Align2::LEFT_CENTER, format!("{:02}", i + 1), f_mono(13.0), rank_col);
        let left = meta_right(ui, r, *count, *ms);
        let x0 = r.left() + 52.0;
        let g = wrapped(ui, name, f_semi(15.0), WHITE, (left - x0 - 12.0).max(40.0), 1);
        let gh = g.size().y;
        ui.painter().galley(Pos2::new(x0, r.center().y - gh / 2.0), g, WHITE);
        if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
            act = Some(StatsAction::OpenArtist(name.clone()));
        }
    }
    act
}

fn tracks_list(ui: &mut egui::Ui, a: &Agg, img: &mut dyn FnMut(&egui::Ui, &str, Rect, f32)) -> Option<StatsAction> {
    section(ui, "En çok dinlediğin şarkılar");
    let mut act = None;
    let w = ui.available_width();
    let rh = 52.0;
    for (i, t) in a.top_tracks.iter().enumerate() {
        let (r, _) = ui.allocate_exact_size(Vec2::new(w, rh), Sense::hover());
        let resp = ui.interact(r, ui.make_persistent_id(("stats-tr", i)), Sense::click());
        if resp.hovered() {
            ui.painter().rect_filled(r, 10.0, Color32::from_white_alpha(14));
        }
        let rank_col = if i < 3 { WHITE } else { faint() };
        ui.painter().text(Pos2::new(r.left() + 14.0, r.center().y), Align2::LEFT_CENTER, format!("{:02}", i + 1), f_mono(13.0), rank_col);
        let art = Rect::from_min_size(Pos2::new(r.left() + 46.0, r.center().y - 19.0), Vec2::splat(38.0));
        if t.image.is_empty() {
            ui.painter().rect_filled(art, 6.0, Color32::from_white_alpha(16));
            ui.painter().text(art.center(), Align2::CENTER_CENTER, I_MUSIC, f_icon(15.0), faint());
        } else {
            img(ui, &t.image, art, 6.0);
        }
        let left = meta_right(ui, r, t.count, t.ms);
        let x0 = art.right() + 12.0;
        let tw = (left - x0 - 12.0).max(40.0);
        let g1 = wrapped(ui, &t.name, f_semi(14.5), WHITE, tw, 1);
        let g2 = wrapped(ui, &t.artists, f_reg(12.5), dim(), tw, 1);
        ui.painter().galley(Pos2::new(x0, r.center().y - 18.0), g1, WHITE);
        ui.painter().galley(Pos2::new(x0, r.center().y + 1.0), g2, dim());
        let resp = resp.on_hover_text("Çalmak için çift tıkla");
        if resp.double_clicked() {
            act = Some(StatsAction::PlayTrack(t.uri.to_string()));
        }
    }
    act
}

fn albums_grid(ui: &mut egui::Ui, a: &Agg, img: &mut dyn FnMut(&egui::Ui, &str, Rect, f32)) -> Option<StatsAction> {
    if a.top_albums.is_empty() {
        return None;
    }
    section(ui, "En çok dinlediğin albümler");
    let mut act = None;
    let w = ui.available_width();
    let gap = 18.0;
    let cols = (((w + gap) / (150.0 + gap)).floor() as usize).clamp(2, 8);
    let cw = (w - gap * (cols as f32 - 1.0)) / cols as f32;
    let ch = cw + 62.0;
    let n = a.top_albums.len();
    let rows = n.div_ceil(cols);
    let (grid, _) = ui.allocate_exact_size(Vec2::new(w, rows as f32 * ch + (rows - 1) as f32 * gap), Sense::hover());
    for (i, al) in a.top_albums.iter().enumerate() {
        let r = Rect::from_min_size(grid.min + Vec2::new((i % cols) as f32 * (cw + gap), (i / cols) as f32 * (ch + gap)), Vec2::new(cw, ch));
        let resp = ui.interact(r, ui.make_persistent_id(("stats-al", i)), Sense::click());
        if resp.hovered() {
            ui.painter().rect_filled(r.expand(8.0), 14.0, Color32::from_white_alpha(14));
        }
        let art = Rect::from_min_size(r.min, Vec2::splat(cw));
        if al.image.is_empty() {
            ui.painter().rect_filled(art, 12.0, Color32::from_white_alpha(16));
            ui.painter().text(art.center(), Align2::CENTER_CENTER, I_MUSIC, f_icon(30.0), faint());
        } else {
            img(ui, &al.image, art, 12.0);
        }
        let rg = kicker(ui, &format!("{:02}", i + 1), 10.5, WHITE);
        let badge = Rect::from_min_size(art.min + Vec2::new(8.0, 8.0), rg.size() + Vec2::new(12.0, 6.0));
        ui.painter().rect_filled(badge, 6.0, Color32::from_black_alpha(140));
        ui.painter().galley(badge.min + Vec2::new(6.0, 3.0), rg, WHITE);
        let g1 = wrapped(ui, &al.name, f_semi(14.0), WHITE, cw, 1);
        ui.painter().galley(Pos2::new(r.left(), art.bottom() + 10.0), g1, WHITE);
        let g2 = wrapped(ui, &al.artist, f_reg(12.5), dim(), cw, 1);
        ui.painter().galley(Pos2::new(r.left(), art.bottom() + 30.0), g2, dim());
        ui.painter().text(Pos2::new(r.left(), art.bottom() + 52.0), Align2::LEFT_CENTER, format!("{}×", al.count), f_mono(11.0), faint());
        if !al.id.is_empty() && resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
            act = Some(StatsAction::OpenAlbum(al.id.to_string()));
        }
    }
    act
}

#[allow(clippy::too_many_arguments)]
fn histogram(
    ui: &egui::Ui,
    r: Rect,
    title: &str,
    vals: &[u64],
    acc: Color32,
    salt: &str,
    label: impl Fn(usize) -> Option<String>,
    tip: impl Fn(usize) -> String,
) {
    card(ui, r, false);
    let kg = kicker(ui, title, 10.5, faint());
    ui.painter().galley(r.min + Vec2::new(18.0, 16.0), kg, faint());
    let max = vals.iter().copied().max().unwrap_or(0).max(1);
    let area = Rect::from_min_max(Pos2::new(r.left() + 18.0, r.top() + 44.0), Pos2::new(r.right() - 18.0, r.bottom() - 34.0));
    let n = vals.len();
    let slot = area.width() / n as f32;
    let bw = (slot * 0.42).clamp(3.0, 14.0);
    for (i, &v) in vals.iter().enumerate() {
        let cx = area.left() + slot * (i as f32 + 0.5);
        let frac = v as f32 / max as f32;
        let h = (area.height() * frac).max(3.0);
        let bar = Rect::from_min_max(Pos2::new(cx - bw / 2.0, area.bottom() - h), Pos2::new(cx + bw / 2.0, area.bottom()));
        let col = if v == 0 { Color32::from_white_alpha(26) } else { acc.gamma_multiply(0.45 + 0.55 * frac) };
        ui.painter().rect_filled(bar, bw / 2.0, col);
        let hit = Rect::from_min_max(Pos2::new(cx - slot / 2.0, area.top()), Pos2::new(cx + slot / 2.0, area.bottom()));
        let resp = ui.interact(hit, ui.make_persistent_id(("stats-h", salt, i)), Sense::hover());
        if resp.hovered() {
            ui.painter().rect_filled(bar, bw / 2.0, Color32::from_white_alpha(40));
            resp.on_hover_text(format!("{} · {}", tip(i), fmt_dur(v)));
        }
        if let Some(l) = label(i) {
            ui.painter().text(Pos2::new(cx, r.bottom() - 18.0), Align2::CENTER_CENTER, l, f_mono(10.5), faint());
        }
    }
}
