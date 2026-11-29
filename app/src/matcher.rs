//! Cross-source matching: "is this YouTube video the same song as that
//! Spotify track?" See docs/plan-katmanli-mimari.md §3.6.
//!
//! 1. ISRC on both sides and equal: certain (1.0).
//! 2. Otherwise a 0..1 score from the normalised title, the first artist and
//!    the duration (±3 s counts as equal). Official uploads ("Official Audio",
//!    "- Topic" channels) get a small bonus; covers, live takes, remixes etc.
//!    a penalty unless the target is one too.
#![allow(dead_code)]

use crate::source::Track;

/// Scores at or above this are treated as the same song.
pub const MATCH_MIN: f32 = 0.72;

/// What the matcher needs to know about one side.
#[derive(Clone, Debug, Default)]
pub struct Candidate {
    pub title: String,
    pub artists: Vec<String>,
    pub duration_ms: u64,
    pub isrc: Option<String>,
    /// raw uploader / channel name (YouTube), e.g. "Tarkan - Topic"
    pub channel: Option<String>,
}

impl Candidate {
    pub fn from_track(t: &Track) -> Candidate {
        Candidate {
            title: t.title.clone(),
            artists: t.artists.iter().map(|a| a.0.clone()).collect(),
            duration_ms: t.duration_ms,
            isrc: t.isrc.clone(),
            channel: None,
        }
    }
}

impl From<&Track> for Candidate {
    fn from(t: &Track) -> Self {
        Candidate::from_track(t)
    }
}

// ------------------------------------------------------------------ text

/// Lowercase with Turkish rules (İ→i, I→ı) and then fold to plain Latin
/// letters (ı→i, ş→s, ğ→g, ç→c, ö→o, ü→u, é→e …), so "KIŞ", "Kış" and
/// "Kis" all end up as "kis". YouTube titles often drop Turkish letters.
pub fn fold(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        let m: &str = match c {
            'İ' | 'I' | 'ı' | 'i' | 'Í' | 'í' | 'Ì' | 'ì' | 'Î' | 'î' | 'Ï' | 'ï' => "i",
            'Ş' | 'ş' | 'Š' | 'š' | 'Ś' | 'ś' => "s",
            'Ğ' | 'ğ' => "g",
            'Ç' | 'ç' | 'Ć' | 'ć' | 'Č' | 'č' => "c",
            'Ö' | 'ö' | 'Ó' | 'ó' | 'Ò' | 'ò' | 'Ô' | 'ô' | 'Õ' | 'õ' | 'Ø' | 'ø' => "o",
            'Ü' | 'ü' | 'Ú' | 'ú' | 'Ù' | 'ù' | 'Û' | 'û' => "u",
            'Â' | 'â' | 'Á' | 'á' | 'À' | 'à' | 'Ä' | 'ä' | 'Ã' | 'ã' | 'Å' | 'å' => "a",
            'É' | 'é' | 'È' | 'è' | 'Ê' | 'ê' | 'Ë' | 'ë' => "e",
            'Ñ' | 'ñ' => "n",
            'Ý' | 'ý' | 'ÿ' => "y",
            'Ž' | 'ž' | 'Ź' | 'ź' | 'Ż' | 'ż' => "z",
            'Ł' | 'ł' => "l",
            'ß' => "ss",
            '’' | '‘' | '`' | '´' => "'",
            '“' | '”' | '„' => "\"",
            '–' | '—' | '−' => "-",
            '（' => "(",
            '）' => ")",
            '【' => "[",
            '】' => "]",
            // combining marks (e.g. the dot left by a plain "İ".to_lowercase())
            '\u{0300}'..='\u{036F}' => "",
            _ => {
                for l in c.to_lowercase() {
                    o.push(l);
                }
                continue;
            }
        };
        o.push_str(m);
    }
    o
}

/// Single words that mark a bracket / dash part as packaging, not the song.
const NOISE_WORDS: &[&str] = &[
    "official", "offical", "video", "audio", "lyric", "lyrics", "remaster", "remastered", "remasterizado", "klip", "klibi", "resmi",
    "sozleri", "sozler", "sozlu", "visualizer", "hd", "hq", "4k", "1080p", "mv", "explicit", "clean", "feat", "ft", "featuring", "prod",
    "mono", "stereo", "videoclip", "videoclipe", "musikvideo",
];
/// Multi-word phrases with the same meaning.
const NOISE_PHRASES: &[&str] = &["radio edit", "single version", "album version", "radio version", "original version", "music video", "bonus track", "m v"];
/// Version words: kept in the title, and a mismatch is penalised.
const VERSION_WORDS: &[&str] =
    &["live", "canli", "cover", "remix", "karaoke", "instrumental", "enstrumantal", "nightcore", "acoustic", "akustik", "slowed", "reverb", "sped", "8d", "mashup", "reaction"];

fn words(s: &str) -> Vec<&str> {
    s.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect()
}

fn is_noise(part: &str) -> bool {
    let w = words(part);
    if w.iter().any(|x| NOISE_WORDS.contains(x)) {
        return true;
    }
    let joined = w.join(" ");
    let padded = format!(" {joined} ");
    NOISE_PHRASES.iter().any(|p| padded.contains(&format!(" {p} ")))
}

/// Remove "( … )" / "[ … ]" groups that are packaging ("Official Video",
/// "Remastered 2011", "feat. X", "[Lyrics]"), keep the rest ("(Live)").
fn strip_brackets(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let chars: Vec<char> = s.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let close = match c {
            '(' => Some(')'),
            '[' => Some(']'),
            '{' => Some('}'),
            _ => None,
        };
        if let Some(cl) = close {
            if let Some(j) = chars[i + 1..].iter().position(|&x| x == cl).map(|p| p + i + 1) {
                let inner: String = chars[i + 1..j].iter().collect();
                if !is_noise(&inner) {
                    out.push(' ');
                    out.push_str(&inner);
                    out.push(' ');
                }
                i = j + 1;
                continue;
            }
        }
        out.push(c);
        i += 1;
    }
    out
}

/// Cut an unbracketed "feat. X" / "ft. X" / "featuring X" tail.
fn strip_feat(s: &str) -> String {
    let padded = format!(" {s} ");
    let mut cut = padded.len();
    // ("with" is left alone: too common inside real titles)
    for k in [" feat. ", " feat ", " ft. ", " ft ", " featuring "] {
        if let Some(p) = padded.find(k) {
            cut = cut.min(p);
        }
    }
    padded[..cut].trim().to_string()
}

/// Split "A - B - C" into parts (spaced dash only, so "Hip-Hop" stays whole).
fn dash_parts(s: &str) -> Vec<String> {
    s.split(" - ").map(|p| p.trim().to_string()).filter(|p| !p.is_empty()).collect()
}

fn punct_to_space(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        if c == '&' || c == '+' {
            o.push_str(" and ");
        } else if c == '\'' {
            // "don't" → "dont", "Mood'un" → "moodun"
        } else if c.is_alphanumeric() {
            o.push(c);
        } else {
            o.push(' ');
        }
    }
    o.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Normalised artist name: folded, punctuation removed, "- Topic" and
/// "VEVO" suffixes dropped.
pub fn norm_artist(s: &str) -> String {
    let mut f = fold(s.trim());
    for suf in [" - topic", "vevo", " official", " resmi"] {
        if let Some(x) = f.strip_suffix(suf) {
            f = x.to_string();
        }
    }
    punct_to_space(&f)
}

/// Normalised song title: packaging removed, folded, no punctuation.
/// "Şımarık (Official Video) [HD]" → "simarik".
pub fn norm_title(s: &str) -> String {
    norm_title_for(s, &[])
}

/// Like [`norm_title`], but also drops an "Artist - " prefix or " - Artist"
/// suffix when it names one of `artists` (typical YouTube upload title).
pub fn norm_title_for(s: &str, artists: &[String]) -> String {
    let f = fold(s);
    let f = strip_brackets(&f);
    let arts: Vec<String> = artists.iter().map(|a| norm_artist(a)).filter(|a| !a.is_empty()).collect();
    let mut parts = dash_parts(&f);
    // drop "- Remastered 2011", "- Radio Edit" …
    if parts.len() > 1 {
        let first = parts.remove(0);
        parts.retain(|p| !is_noise(p));
        parts.insert(0, first);
    }
    // drop the part that is just an artist name
    if parts.len() > 1 && !arts.is_empty() {
        let is_artist = |p: &str| {
            let n = punct_to_space(&strip_feat(p));
            !n.is_empty() && arts.iter().any(|a| *a == n || n.split(" and ").any(|x| x.trim() == a) || n.split(" x ").any(|x| x.trim() == a))
        };
        if let Some(i) = parts.iter().position(|p| is_artist(p)) {
            parts.remove(i);
        }
    }
    let joined = parts.join(" ");
    let t = punct_to_space(&strip_feat(&joined));
    if t.is_empty() {
        punct_to_space(&f)
    } else {
        t
    }
}

fn version_words(s: &str) -> Vec<&'static str> {
    let f = fold(s);
    let w = words(&f);
    VERSION_WORDS.iter().copied().filter(|v| w.contains(v)).collect()
}

/// Dice coefficient over word sets, with a little credit for prefixes so
/// "seni" vs "senı" style leftovers still count.
fn token_sim(a: &str, b: &str) -> f32 {
    if a == b {
        return if a.is_empty() { 0.0 } else { 1.0 };
    }
    let wa: Vec<&str> = a.split(' ').filter(|w| !w.is_empty()).collect();
    let wb: Vec<&str> = b.split(' ').filter(|w| !w.is_empty()).collect();
    if wa.is_empty() || wb.is_empty() {
        return 0.0;
    }
    let mut hit = 0.0f32;
    let mut used = vec![false; wb.len()];
    for x in &wa {
        if let Some(j) = (0..wb.len()).find(|&j| !used[j] && wb[j] == *x) {
            used[j] = true;
            hit += 1.0;
        } else if let Some(j) = (0..wb.len()).find(|&j| !used[j] && x.len() >= 4 && wb[j].len() >= 4 && (wb[j].starts_with(x) || x.starts_with(wb[j]))) {
            used[j] = true;
            hit += 0.7;
        }
    }
    2.0 * hit / (wa.len() + wb.len()) as f32
}

fn duration_score(a: u64, b: u64) -> f32 {
    if a == 0 || b == 0 {
        return 0.5; // unknown: neutral
    }
    let d = (a as i64 - b as i64).unsigned_abs() as f32 / 1000.0;
    if d <= 3.0 {
        1.0
    } else if d <= 10.0 {
        1.0 - 0.5 * (d - 3.0) / 7.0
    } else if d <= 30.0 {
        0.5 - 0.5 * (d - 10.0) / 20.0
    } else {
        0.0
    }
}

fn artist_score(target: &Candidate, cand: &Candidate) -> f32 {
    let Some(first) = target.artists.first().map(|a| norm_artist(a)).filter(|a| !a.is_empty()) else { return 0.5 };
    let mut names: Vec<String> = cand.artists.iter().map(|a| norm_artist(a)).collect();
    if let Some(ch) = &cand.channel {
        names.push(norm_artist(ch));
    }
    let mut best = 0.0f32;
    for n in names.iter().filter(|n| !n.is_empty()) {
        let s = if *n == first {
            1.0
        } else if format!(" {n} ").contains(&format!(" {first} ")) || format!(" {first} ").contains(&format!(" {n} ")) {
            0.85
        } else {
            token_sim(n, &first) * 0.8
        };
        best = best.max(s);
    }
    // "Tarkan - Şımarık" uploaded by some label channel
    let raw = format!(" {} ", punct_to_space(&fold(&cand.title)));
    if raw.contains(&format!(" {first} ")) {
        best = best.max(0.9);
    }
    best
}

/// Similarity of `cand` to `target` in 0..1.
pub fn score(target: &Candidate, cand: &Candidate) -> f32 {
    if let (Some(a), Some(b)) = (&target.isrc, &cand.isrc) {
        if !a.is_empty() && a.trim().eq_ignore_ascii_case(b.trim()) {
            return 1.0;
        }
    }
    let mut arts = target.artists.clone();
    arts.extend(cand.artists.iter().cloned());
    if let Some(ch) = &cand.channel {
        arts.push(ch.clone());
    }
    let ta = norm_title_for(&target.title, &arts);
    let ca = norm_title_for(&cand.title, &arts);
    let title = token_sim(&ta, &ca);
    let artist = artist_score(target, cand);
    let dur = duration_score(target.duration_ms, cand.duration_ms);
    // base tops out at 0.9 so the bonuses below can still rank uploads of
    // the same song; 1.0 is reserved for ISRC
    let mut s = 0.9 * (0.5 * title + 0.3 * artist + 0.2 * dur);

    // official uploads first
    let raw = fold(&cand.title);
    if cand.channel.as_deref().is_some_and(|c| fold(c).trim_end().ends_with("- topic")) {
        s += 0.06;
    }
    if raw.contains("official audio") || raw.contains("resmi ses") {
        s += 0.04;
    } else if raw.contains("official video") || raw.contains("official music video") || raw.contains("resmi video") {
        s += 0.02;
    }
    // a live take / cover / remix is a different recording
    let tv = version_words(&target.title);
    let cv = version_words(&cand.title);
    let extra = cv.iter().filter(|v| !tv.contains(v)).count() + tv.iter().filter(|v| !cv.contains(v)).count();
    s -= 0.25 * extra.min(2) as f32;
    // a wrong title can't be rescued by artist and duration alone
    if title < 0.5 {
        s = s.min(title + 0.3);
    }
    s.clamp(0.0, 1.0)
}

/// Score of two tracks (any sources).
pub fn score_tracks(a: &Track, b: &Track) -> f32 {
    score(&Candidate::from_track(a), &Candidate::from_track(b))
}

/// Best candidate for `target` with its score, if it reaches [`MATCH_MIN`].
pub fn best_match(target: &Candidate, cands: &[Candidate]) -> Option<(usize, f32)> {
    best_match_min(target, cands, MATCH_MIN)
}

/// [`best_match`] with an explicit threshold.
pub fn best_match_min(target: &Candidate, cands: &[Candidate], min: f32) -> Option<(usize, f32)> {
    let mut best: Option<(usize, f32)> = None;
    for (i, c) in cands.iter().enumerate() {
        let s = score(target, c);
        if s >= min && best.is_none_or(|(_, b)| s > b) {
            best = Some((i, s));
        }
    }
    best
}

/// One-to-one pairing of two result lists (e.g. Spotify songs and YouTube
/// videos for the same search): the best-scoring pairs ≥ `min` are taken
/// first, so a video stands in for at most one song and the other way round.
/// Returns, per target, the index of its candidate (if any), and the indices
/// of candidates left over, in their original order.
pub fn pair_up(targets: &[Candidate], cands: &[Candidate], min: f32) -> (Vec<Option<usize>>, Vec<usize>) {
    let mut pairs: Vec<(f32, usize, usize)> = Vec::new();
    for (ti, t) in targets.iter().enumerate() {
        for (ci, c) in cands.iter().enumerate() {
            let s = score(t, c);
            if s >= min {
                pairs.push((s, ti, ci));
            }
        }
    }
    // best first; ties keep list order (earlier results rank higher)
    pairs.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)));
    let mut of_target = vec![None; targets.len()];
    let mut used = vec![false; cands.len()];
    for (_, ti, ci) in pairs {
        if of_target[ti].is_none() && !used[ci] {
            of_target[ti] = Some(ci);
            used[ci] = true;
        }
    }
    let rest = (0..cands.len()).filter(|&i| !used[i]).collect();
    (of_target, rest)
}

/// Convenience over tracks.
pub fn best_track_match(target: &Track, cands: &[Track]) -> Option<(usize, f32)> {
    let t = Candidate::from_track(target);
    let c: Vec<Candidate> = cands.iter().map(Candidate::from_track).collect();
    best_match(&t, &c)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c(title: &str, artist: &str, secs: u64, channel: Option<&str>) -> Candidate {
        Candidate { title: title.into(), artists: if artist.is_empty() { vec![] } else { vec![artist.into()] }, duration_ms: secs * 1000, isrc: None, channel: channel.map(String::from) }
    }

    #[test]
    fn fold_turkish() {
        assert_eq!(fold("İSTANBUL"), "istanbul");
        assert_eq!(fold("KIŞ"), "kis");
        assert_eq!(fold("Kış"), "kis");
        assert_eq!(fold("ĞÜŞİÖÇ ğüşıöç"), "gusioc gusioc");
        assert_eq!(fold("Beyoncé"), "beyonce");
        // plain to_lowercase of İ leaves a combining dot; ours doesn't
        assert_eq!(fold("i\u{0307}"), "i");
    }

    #[test]
    fn title_packaging_removed() {
        assert_eq!(norm_title("Şımarık (Official Video)"), "simarik");
        assert_eq!(norm_title("Hey Jude - Remastered 2015"), "hey jude");
        assert_eq!(norm_title("Hey Jude - 2015 Remaster"), "hey jude");
        assert_eq!(norm_title("Blinding Lights - Radio Edit"), "blinding lights");
        assert_eq!(norm_title("Bohemian Rhapsody [Lyrics]"), "bohemian rhapsody");
        assert_eq!(norm_title("Bohemian Rhapsody (Official Audio)"), "bohemian rhapsody");
        assert_eq!(norm_title("Stay (feat. Justin Bieber)"), "stay");
        assert_eq!(norm_title("Stay feat. Justin Bieber"), "stay");
        assert_eq!(norm_title("Don't Stop Me Now"), "dont stop me now");
        assert_eq!(norm_title("Gülpembe (Şarkı Sözleri)"), "gulpembe");
        assert_eq!(norm_title("Kuzu Kuzu (Resmi Klip)"), "kuzu kuzu");
        assert_eq!(norm_title("Rock & Roll"), "rock and roll");
    }

    #[test]
    fn version_kept_in_title() {
        assert_eq!(norm_title("Yalnızlık Senfonisi (Live)"), "yalnizlik senfonisi live");
        assert_eq!(norm_title("Hip-Hop Hooray"), "hip hop hooray");
    }

    #[test]
    fn artist_prefix_dropped() {
        let a = vec!["Tarkan".to_string()];
        assert_eq!(norm_title_for("TARKAN - Şımarık (Official Video)", &a), "simarik");
        assert_eq!(norm_title_for("Şımarık - Tarkan", &a), "simarik");
        let a = vec!["Sezen Aksu".to_string()];
        assert_eq!(norm_title_for("Sezen Aksu - Gülümse [HD]", &a), "gulumse");
    }

    #[test]
    fn artist_norm() {
        assert_eq!(norm_artist("Tarkan - Topic"), "tarkan");
        assert_eq!(norm_artist("TarkanVEVO"), "tarkan");
        assert_eq!(norm_artist("Barış Manço"), "baris manco");
        assert_eq!(norm_artist("BARIŞ MANÇO"), "baris manco");
    }

    #[test]
    fn isrc_is_exact() {
        let mut a = c("X", "Y", 100, None);
        let mut b = c("Totally different", "Z", 300, None);
        a.isrc = Some("TRA119900001".into());
        b.isrc = Some("tra119900001".into());
        assert_eq!(score(&a, &b), 1.0);
    }

    #[test]
    fn turkish_match_scores_high() {
        let sp = c("Şımarık", "Tarkan", 236, None);
        let yt = c("TARKAN - Şımarık (Official Video)", "TarkanVEVO", 238, Some("TarkanVEVO"));
        let s = score(&sp, &yt);
        assert!(s >= MATCH_MIN, "{s}");
        // dotless / ascii spelling on YouTube
        let yt2 = c("Tarkan - Simarik", "Some Label", 236, Some("Some Label"));
        assert!(score(&sp, &yt2) >= MATCH_MIN, "{}", score(&sp, &yt2));
        let sp = c("Kış Güneşi", "Tarkan", 250, None);
        let yt = c("KIŞ GÜNEŞİ", "Tarkan", 251, Some("Tarkan - Topic"));
        assert!(score(&sp, &yt) > 0.9);
    }

    #[test]
    fn wrong_song_scores_low() {
        let sp = c("Şımarık", "Tarkan", 236, None);
        let yt = c("Tarkan - Kuzu Kuzu", "Tarkan", 236, Some("Tarkan - Topic"));
        assert!(score(&sp, &yt) < MATCH_MIN, "{}", score(&sp, &yt));
    }

    #[test]
    fn duration_matters() {
        let sp = c("Gülümse", "Sezen Aksu", 240, None);
        let near = c("Gülümse", "Sezen Aksu", 242, Some("Sezen Aksu - Topic"));
        let far = c("Gülümse", "Sezen Aksu", 400, Some("Sezen Aksu - Topic"));
        assert!(score(&sp, &near) > score(&sp, &far));
        assert_eq!(duration_score(240_000, 243_000), 1.0);
        assert!(duration_score(240_000, 250_000) < 1.0);
        assert_eq!(duration_score(240_000, 300_000), 0.0);
        assert_eq!(duration_score(0, 300_000), 0.5);
    }

    #[test]
    fn live_and_cover_penalised() {
        let sp = c("Bir Derdim Var", "mor ve ötesi", 270, None);
        let studio = c("mor ve ötesi - Bir Derdim Var (Official Audio)", "mor ve ötesi", 271, Some("mor ve ötesi"));
        let live = c("mor ve ötesi - Bir Derdim Var (Live)", "mor ve ötesi", 272, Some("mor ve ötesi"));
        let cover = c("Bir Derdim Var cover", "Someone", 270, Some("Someone"));
        assert!(score(&sp, &studio) > score(&sp, &live));
        assert!(score(&sp, &live) < MATCH_MIN);
        assert!(score(&sp, &cover) < MATCH_MIN);
        // but a live target matches a live upload
        let sp_live = c("Bir Derdim Var - Live", "mor ve ötesi", 272, None);
        assert!(score(&sp_live, &live) >= MATCH_MIN, "{}", score(&sp_live, &live));
    }

    #[test]
    fn prefers_topic_and_official_audio() {
        let sp = c("Blinding Lights", "The Weeknd", 200, None);
        let cands = vec![
            c("The Weeknd - Blinding Lights (Official Video)", "The Weeknd", 262, Some("TheWeekndVEVO")),
            c("Blinding Lights", "The Weeknd", 200, Some("The Weeknd - Topic")),
            c("The Weeknd - Blinding Lights (Official Audio)", "The Weeknd", 201, Some("The Weeknd")),
            c("Blinding Lights (Slowed + Reverb)", "xyz", 260, Some("xyz")),
        ];
        let (i, s) = best_match(&sp, &cands).unwrap();
        assert_eq!(i, 1, "score {s}");
        let only_audio = vec![cands[0].clone(), cands[2].clone(), cands[3].clone()];
        assert_eq!(best_match(&sp, &only_audio).unwrap().0, 1);
    }

    #[test]
    fn nothing_good_returns_none() {
        let sp = c("Gesi Bağları", "Fikret Kızılok", 200, None);
        let cands = vec![c("Totally Different Song", "Other", 200, Some("Other")), c("Another Thing (Official Video)", "Nope", 180, None)];
        assert!(best_match(&sp, &cands).is_none());
    }

    #[test]
    fn pair_up_one_to_one() {
        let sp = vec![c("Şımarık", "Tarkan", 233, None), c("Kuzu Kuzu", "Tarkan", 245, None), c("Gesi Bağları", "Fikret Kızılok", 200, None)];
        let yt = vec![
            c("Tarkan - Kuzu Kuzu (Official Video)", "Tarkan", 247, Some("Tarkan")),
            c("Şımarık", "Tarkan", 233, Some("Tarkan - Topic")),
            c("Tarkan - Şımarık (Official Video)", "Tarkan", 236, Some("Tarkan")),
            c("Totally Different Song", "Other", 200, Some("Other")),
        ];
        let (of, rest) = pair_up(&sp, &yt, MATCH_MIN);
        // the Topic upload wins Şımarık; the other Şımarık video stays unmatched
        assert_eq!(of, vec![Some(1), Some(0), None]);
        assert_eq!(rest, vec![2, 3]);
    }

    #[test]
    fn pair_up_empty_sides() {
        let sp = vec![c("Şımarık", "Tarkan", 233, None)];
        assert_eq!(pair_up(&sp, &[], MATCH_MIN), (vec![None], vec![]));
        let yt = vec![c("Şımarık", "Tarkan", 233, Some("Tarkan - Topic"))];
        assert_eq!(pair_up(&[], &yt, MATCH_MIN), (vec![], vec![0]));
    }

    #[test]
    fn score_in_range() {
        let a = c("", "", 0, None);
        let b = c("", "", 0, None);
        let s = score(&a, &b);
        assert!((0.0..=1.0).contains(&s));
    }
}
