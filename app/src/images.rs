//! Thumbnail cache for list/grid artwork: 4 download threads, decoded and
//! resized off the UI thread, uploaded as egui textures. Memory only.

use eframe::egui;
use std::collections::HashMap;
use std::io::Read;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};

pub struct Images {
    tex: HashMap<String, Option<egui::TextureHandle>>,
    tx: Sender<(String, u32)>,
    rx: Receiver<(String, egui::ColorImage)>,
}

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
        Images { tex: HashMap::new(), tx, rx }
    }

    pub fn poll(&mut self, ctx: &egui::Context) {
        while let Ok((key, img)) = self.rx.try_recv() {
            let t = ctx.load_texture(key.clone(), img, egui::TextureOptions::LINEAR);
            self.tex.insert(key, Some(t));
        }
    }

    /// Texture for `url` at about `px` pixels, requested on first use.
    pub fn get(&mut self, url: &str, px: u32) -> Option<egui::TextureId> {
        if url.is_empty() {
            return None;
        }
        let key = format!("{url}#{px}");
        match self.tex.get(&key) {
            Some(Some(t)) => Some(t.id()),
            Some(None) => None,
            None => {
                self.tex.insert(key, None);
                let _ = self.tx.send((url.to_string(), px));
                None
            }
        }
    }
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
