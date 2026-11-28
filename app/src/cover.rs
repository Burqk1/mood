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
    /// saturated, mid-bright colour taken from the art
    pub accent: [f32; 3],
}

pub type Slot = Arc<Mutex<Option<Cover>>>;

fn fetch(url: &str) -> Result<Vec<u8>, String> {
    let resp = ureq::get(url).timeout(std::time::Duration::from_secs(10)).call().map_err(|e| e.to_string())?;
    let mut buf = Vec::new();
    resp.into_reader().take(8 << 20).read_to_end(&mut buf).map_err(|e| e.to_string())?;
    Ok(buf)
}

fn accent_of(img: &image::RgbaImage) -> [f32; 3] {
    let small = image::imageops::thumbnail(img, 24, 24);
    let mut best = (0.0f32, [0.5f32, 0.4, 0.6]);
    let mut avg = [0.0f32; 3];
    for p in small.pixels() {
        let c = [p[0] as f32 / 255.0, p[1] as f32 / 255.0, p[2] as f32 / 255.0];
        for i in 0..3 {
            avg[i] += c[i];
        }
        let mx = c[0].max(c[1]).max(c[2]);
        let mn = c[0].min(c[1]).min(c[2]);
        let sat = if mx > 0.0 { (mx - mn) / mx } else { 0.0 };
        let l = 0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2];
        // prefer vivid colours that are neither near-black nor near-white
        let score = sat * (1.0 - (l - 0.5).abs() * 1.4).max(0.0);
        if score > best.0 {
            best = (score, c);
        }
    }
    let n = (small.width() * small.height()) as f32;
    let c = if best.0 > 0.12 { best.1 } else { [avg[0] / n, avg[1] / n, avg[2] / n] };
    // normalise brightness so it works as a UI accent on dark glass
    let mx = c[0].max(c[1]).max(c[2]).max(1e-3);
    let k = 0.85 / mx;
    [(c[0] * k).min(1.0), (c[1] * k).min(1.0), (c[2] * k).min(1.0)]
}

/// Download + decode in the background; the result lands in `slot`.
pub fn load(url: String, slot: Slot, ctx: egui::Context) {
    std::thread::spawn(move || {
        let Ok(bytes) = fetch(&url) else { return };
        let Ok(img) = image::load_from_memory(&bytes) else { return };
        let mut rgba = img.to_rgba8();
        if rgba.width() > 640 {
            rgba = image::imageops::resize(&rgba, 640, 640, image::imageops::FilterType::Triangle);
        }
        let accent = accent_of(&rgba);
        let (w, h) = rgba.dimensions();
        *slot.lock().unwrap() = Some(Cover { url, w, h, rgba: rgba.into_raw(), accent });
        ctx.request_repaint();
    });
}
