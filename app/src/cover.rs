//! Album art: downloaded from Spotify's image CDN (the URLs Soloist reports),
//! decoded to RGBA for the GL texture, plus an accent colour for the UI.
//! Nothing is written to disk.

use eframe::egui;
use std::io::Read;
use std::sync::{Arc, Mutex};

pub struct Cover {
    pub url: String,
    pub w: u32,
    pub h: u32,
    pub rgba: Vec<u8>,
    /// UI accent taken from the art (vivid only when it covers enough of it)
    pub accent: [f32; 3],
    /// distinct colours of the art, largest first (for the colour picker)
    pub palette: Vec<[f32; 3]>,
}

pub type Slot = Arc<Mutex<Option<Cover>>>;

fn fetch(url: &str) -> Result<Vec<u8>, String> {
    let resp = ureq::get(url).timeout(std::time::Duration::from_secs(10)).call().map_err(|e| e.to_string())?;
    let mut buf = Vec::new();
    resp.into_reader().take(8 << 20).read_to_end(&mut buf).map_err(|e| e.to_string())?;
    Ok(buf)
}

/// Brightness-normalised so a colour works as a UI accent on dark glass.
fn ui_colour(c: [f32; 3]) -> [f32; 3] {
    let mx = c[0].max(c[1]).max(c[2]).max(1e-3);
    let mn = c[0].min(c[1]).min(c[2]);
    let sat = if mx > 0.0 { (mx - mn) / mx } else { 0.0 };
    if sat < 0.18 {
        // greys/blacks/whites: a light neutral that keeps the cover's tint
        let l = (c[0] + c[1] + c[2]) / 3.0;
        let t = [c[0] - l, c[1] - l, c[2] - l];
        return [(0.80 + t[0] * 0.6).clamp(0.0, 1.0), (0.80 + t[1] * 0.6).clamp(0.0, 1.0), (0.82 + t[2] * 0.6).clamp(0.0, 1.0)];
    }
    let k = 0.85 / mx;
    [(c[0] * k).min(1.0), (c[1] * k).min(1.0), (c[2] * k).min(1.0)]
}

/// Colour groups of the artwork, largest first: (share of the image, mean colour).
fn palette_of(img: &image::RgbaImage) -> Vec<(f32, [f32; 3])> {
    let small = image::imageops::thumbnail(img, 48, 48);
    // bins: 12 hues × 3 saturation × 3 lightness, plus 4 neutral lightness bins
    let mut sums: std::collections::HashMap<u32, ([f32; 3], u32)> = std::collections::HashMap::new();
    let mut n = 0u32;
    for p in small.pixels() {
        let c = [p[0] as f32 / 255.0, p[1] as f32 / 255.0, p[2] as f32 / 255.0];
        let mx = c[0].max(c[1]).max(c[2]);
        let mn = c[0].min(c[1]).min(c[2]);
        let l = (mx + mn) / 2.0;
        let sat = if mx > 0.0 { (mx - mn) / mx } else { 0.0 };
        let key = if sat < 0.18 || mx < 0.12 {
            1000 + (l * 3.99) as u32
        } else {
            let d = (mx - mn).max(1e-6);
            let h = if mx == c[0] { ((c[1] - c[2]) / d).rem_euclid(6.0) } else if mx == c[1] { (c[2] - c[0]) / d + 2.0 } else { (c[0] - c[1]) / d + 4.0 } / 6.0;
            ((h * 12.0) as u32 % 12) * 9 + ((sat * 2.99) as u32) * 3 + (l * 2.99) as u32
        };
        let e = sums.entry(key).or_insert(([0.0; 3], 0));
        for i in 0..3 {
            e.0[i] += c[i];
        }
        e.1 += 1;
        n += 1;
    }
    let mut v: Vec<(f32, [f32; 3])> = sums.into_values().map(|(s, k)| (k as f32 / n.max(1) as f32, [s[0] / k as f32, s[1] / k as f32, s[2] / k as f32])).collect();
    v.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
    v
}

fn is_vivid(c: [f32; 3]) -> bool {
    let mx = c[0].max(c[1]).max(c[2]);
    let mn = c[0].min(c[1]).min(c[2]);
    mx > 0.15 && (mx - mn) / mx.max(1e-3) >= 0.25
}

/// Accent: a vivid colour only when it covers a real part of the cover;
/// otherwise the cover's own (neutral) tone. Plus up to 6 distinct swatches.
fn colours_of(img: &image::RgbaImage) -> ([f32; 3], Vec<[f32; 3]>) {
    let pal = palette_of(img);
    let vivid_total: f32 = pal.iter().filter(|p| is_vivid(p.1)).map(|p| p.0).sum();
    let accent = match pal.iter().filter(|p| is_vivid(p.1)).max_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal)) {
        Some(v) if v.0 >= 0.12 || vivid_total >= 0.3 => ui_colour(v.1),
        _ => ui_colour(pal.first().map(|p| p.1).unwrap_or([0.5, 0.5, 0.5])),
    };
    // swatches: significant groups, visually distinct
    let mut sw: Vec<[f32; 3]> = Vec::new();
    for (share, c) in pal.iter() {
        if *share < 0.004 {
            continue;
        }
        let u = ui_colour(*c);
        if sw.iter().all(|s| (0..3).map(|i| (s[i] - u[i]).abs()).sum::<f32>() > 0.18) {
            sw.push(u);
        }
        if sw.len() >= 6 {
            break;
        }
    }
    (accent, sw)
}

/// YouTube video thumbnail (i.ytimg.com)?
pub fn is_yt_thumb(url: &str) -> bool {
    url.contains(".ytimg.com/")
}

/// A video thumbnail as square artwork: drop the letterbox bars of 4:3
/// thumbnails ("hqdefault"), then take the centre square of the 16:9 picture.
pub fn square_of_video(img: image::RgbaImage) -> image::RgbaImage {
    let (w, h) = img.dimensions();
    let (mut y0, mut ch) = (0, h);
    if w * 3 == h * 4 {
        y0 = h / 8;
        ch = h - 2 * y0;
    }
    let side = w.min(ch);
    let x0 = (w - side) / 2;
    let y0 = y0 + (ch - side) / 2;
    image::imageops::crop_imm(&img, x0, y0, side, side).to_image()
}

/// Download + decode in the background; the result lands in `slot`.
pub fn load(url: String, slot: Slot, ctx: egui::Context) {
    std::thread::spawn(move || {
        let Ok(bytes) = fetch(&url) else { return };
        let Ok(img) = image::load_from_memory(&bytes) else { return };
        let mut rgba = img.to_rgba8();
        if is_yt_thumb(&url) {
            rgba = square_of_video(rgba);
        }
        if rgba.width() > 640 {
            rgba = image::imageops::resize(&rgba, 640, 640, image::imageops::FilterType::Triangle);
        }
        let (accent, palette) = colours_of(&rgba);
        let (w, h) = rgba.dimensions();
        *slot.lock().unwrap() = Some(Cover { url, w, h, rgba: rgba.into_raw(), accent, palette });
        ctx.request_repaint();
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn img(f: impl Fn(u32, u32) -> [u8; 3]) -> image::RgbaImage {
        image::RgbaImage::from_fn(96, 96, |x, y| {
            let c = f(x, y);
            image::Rgba([c[0], c[1], c[2], 255])
        })
    }

    #[test]
    fn video_thumbnails_become_square() {
        let hq = image::RgbaImage::new(480, 360);
        assert_eq!(square_of_video(hq).dimensions(), (270, 270));
        let mq = image::RgbaImage::new(320, 180);
        assert_eq!(square_of_video(mq).dimensions(), (180, 180));
        assert!(is_yt_thumb("https://i.ytimg.com/vi/abc/hqdefault.jpg"));
        assert!(!is_yt_thumb("https://i.scdn.co/image/ab67"));
    }

    #[test]
    fn grey_cover_with_small_blue_spot_is_neutral() {
        let im = img(|x, y| if x < 8 && y < 8 { [30, 120, 230] } else { [40, 40, 44] });
        let (a, pal) = colours_of(&im);
        let mx = a[0].max(a[1]).max(a[2]);
        let mn = a[0].min(a[1]).min(a[2]);
        assert!((mx - mn) / mx < 0.2, "accent should be neutral, got {a:?}");
        assert!(pal.len() >= 2, "palette should include the blue spot too");
    }

    #[test]
    fn half_red_cover_is_red() {
        let im = img(|x, _| if x < 48 { [200, 30, 40] } else { [20, 20, 22] });
        let (a, _) = colours_of(&im);
        assert!(a[0] > a[1] * 2.0 && a[0] > a[2] * 2.0, "accent should be red, got {a:?}");
    }
}
