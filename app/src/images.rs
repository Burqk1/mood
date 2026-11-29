//! Thumbnail cache for list/grid artwork: 4 download threads, decoded and
//! resized off the UI thread, uploaded as egui textures. Memory only.

use eframe::egui;
use std::collections::HashMap;
use std::io::Read;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};

pub struct Images {
    tex: HashMap<String, Option<(egui::TextureHandle, egui::Color32)>>,
    tx: Sender<(String, u32)>,
    rx: Receiver<(String, egui::ColorImage)>,
    /// last frame each texture was drawn (LRU eviction keeps RAM flat)
    used: HashMap<String, u64>,
    frame: u64,
}

const MAX_TEX: usize = 200;
const KEEP_TEX: usize = 150;

impl Images {
    pub fn new(ctx: egui::Context) -> Images {
        let (tx, jobs) = channel::<(String, u32)>();
        let (done_tx, rx) = channel();
        let jobs = Arc::new(Mutex::new(jobs));
        for _ in 0..4 {
            let jobs = jobs.clone();
            let done_tx = done_tx.clone();
            let ctx = ctx.clone();
            std::thread::spawn(move || loop {
                let job = jobs.lock().unwrap().recv();
                let Ok((url, px)) = job else { return };
                if let Some(img) = fetch(&url, px) {
                    let _ = done_tx.send((format!("{url}#{px}"), img));
                    ctx.request_repaint();
                }
            });
        }
        Images { tex: HashMap::new(), tx, rx, used: HashMap::new(), frame: 0 }
    }

    pub fn poll(&mut self, ctx: &egui::Context) {
        self.frame += 1;
        if self.tex.len() > MAX_TEX {
            let mut loaded: Vec<(u64, String)> = self.tex.iter().filter(|(_, v)| v.is_some()).map(|(k, _)| (self.used.get(k).copied().unwrap_or(0), k.clone())).collect();
            loaded.sort();
            let drop_n = self.tex.len().saturating_sub(KEEP_TEX).min(loaded.len());
            for (_, k) in loaded.into_iter().take(drop_n) {
                self.tex.remove(&k);
                self.used.remove(&k);
            }
        }
        while let Ok((key, img)) = self.rx.try_recv() {
            let tint = mean_tint(&img);
            let t = ctx.load_texture(key.clone(), img, egui::TextureOptions::LINEAR);
            self.tex.insert(key, Some((t, tint)));
        }
    }

    /// Texture for `url` at about `px` pixels, requested on first use.
    /// Average (saturated) colour of an already loaded image, for tinted shadows.
    pub fn tint(&self, url: &str, px: u32) -> Option<egui::Color32> {
        self.tex.get(&format!("{url}#{px}")).and_then(|t| t.as_ref()).map(|t| t.1)
    }

    pub fn get(&mut self, url: &str, px: u32) -> Option<egui::TextureId> {
        if url.is_empty() {
            return None;
        }
        let key = format!("{url}#{px}");
        self.used.insert(key.clone(), self.frame);
        match self.tex.get(&key) {
            Some(Some(t)) => Some(t.0.id()),
            Some(None) => None,
            None => {
                self.tex.insert(key, None);
                let _ = self.tx.send((url.to_string(), px));
                None
            }
        }
    }
}

fn mean_tint(img: &egui::ColorImage) -> egui::Color32 {
    let (mut r, mut g, mut b, mut n) = (0u64, 0u64, 0u64, 0u64);
    for p in img.pixels.iter().step_by(7) {
        r += p.r() as u64;
        g += p.g() as u64;
        b += p.b() as u64;
        n += 1;
    }
    let n = n.max(1) as f32;
    let (r, g, b) = (r as f32 / n, g as f32 / n, b as f32 / n);
    let l = 0.2126 * r + 0.7152 * g + 0.0722 * b;
    // push away from grey so the glow reads as colour, keep it mid-bright
    let s = |c: f32| (l + (c - l) * 1.8).clamp(0.0, 255.0) as u8;
    egui::Color32::from_rgb(s(r), s(g), s(b))
}

fn fetch(url: &str, px: u32) -> Option<egui::ColorImage> {
    let resp = ureq::get(url).timeout(std::time::Duration::from_secs(15)).call().ok()?;
    let mut buf = Vec::new();
    resp.into_reader().take(8 << 20).read_to_end(&mut buf).ok()?;
    let img = image::load_from_memory(&buf).ok()?;
    // high quality downscale to the requested on-screen size
    let rgba = img.to_rgba8();
    let rgba = if rgba.width() > px || rgba.height() > px {
        let k = px as f32 / rgba.width().max(rgba.height()) as f32;
        let (w, h) = (((rgba.width() as f32 * k).round() as u32).max(1), ((rgba.height() as f32 * k).round() as u32).max(1));
        image::imageops::resize(&rgba, w, h, image::imageops::FilterType::CatmullRom)
    } else {
        rgba
    };
    Some(egui::ColorImage::from_rgba_unmultiplied([rgba.width() as usize, rgba.height() as usize], rgba.as_raw()))
}
