//! Reusable drawn widgets: buttons, sliders, glass panes, meters, links.
#![allow(unused_imports)]
use crate::*;
use crate::webapi::Kind;
use eframe::egui::{self, Align2, Color32, FontFamily, FontId, Key, Pos2, Rect, Sense, Vec2};
use serde_json::json;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// The current scene (shader + frame inputs) so popup layers can draw the
/// same Liquid Glass under themselves.
pub struct GlassCtx {
    pub gl: Arc<Mutex<glass::Gl>>,
    pub frame: glass::Frame,
    pub screen: Rect,
}
/// Artist names drawn as separate links ("A, B"): hover underlines, click opens
/// the artist. Names without an id are plain text. Returns the clicked id.
pub fn artist_links(ui: &egui::Ui, pos: Pos2, artists: &[(String, String)], font: FontId, col: Color32, max_w: f32, salt: &str) -> Option<String> {
    let mut x = pos.x;
    let right = pos.x + max_w;
    let mut clicked = None;
    for (i, (name, id)) in artists.iter().enumerate() {
        if x >= right - 8.0 {
            break;
        }
        let text = if i + 1 < artists.len() { format!("{name},") } else { name.clone() };
        let g = wrapped(ui, &text, font.clone(), col, (right - x).max(20.0), 1);
        let rr = Rect::from_min_size(Pos2::new(x, pos.y), g.size());
        let link = !id.is_empty();
        let hovered = link && ui.rect_contains_pointer(rr);
        ui.painter().galley_with_override_text_color(rr.min, g, if hovered { WHITE } else { col });
        if hovered {
            let name_w = rr.width() - if i + 1 < artists.len() { 4.0 } else { 0.0 };
            ui.painter().line_segment([Pos2::new(rr.left(), rr.bottom() - 1.0), Pos2::new(rr.left() + name_w, rr.bottom() - 1.0)], egui::Stroke::new(1.0, WHITE));
        }
        if link && ui.interact(rr, ui.make_persistent_id(("artist-link", salt, i)), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
            clicked = Some(id.clone());
        }
        x = rr.right() + 5.0;
    }
    clicked
}

/// Paint a Liquid Glass pane for `r` on the layer of `ui` (call before the
/// layer's content).
pub fn glass_under(ui: &egui::Ui, r: Rect, rad: f32) {
    let g = GLASS.lock().unwrap();
    let Some(c) = g.as_ref() else { return };
    let mut f = c.frame.clone();
    f.boxes = vec![[r.center().x, r.center().y, r.width() / 2.0, r.height() / 2.0]];
    f.rads = vec![rad];
    f.glass_only = true;
    f.art_alpha = 1.0;
    f.glass_alpha = 1.0;
    let gl = c.gl.clone();
    let screen = c.screen;
    let cb = egui_glow::CallbackFn::new(move |info, painter| {
        gl.lock().unwrap().paint(painter.gl(), &info, &f, None);
    });
    let mut p = ui.painter().clone();
    p.set_clip_rect(screen);
    p.add(egui::PaintCallback { rect: screen, callback: Arc::new(cb) });
    p.rect_stroke(r, rad, egui::Stroke::new(1.0, Color32::from_white_alpha(30)), egui::StrokeKind::Inside);
}

pub fn icon_btn(ui: &mut egui::Ui, id: &str, c: Pos2, r: f32, glyph: &str, size: f32, col: Color32) -> bool {
    let rect = Rect::from_center_size(c, Vec2::splat(r * 2.0));
    let resp = ui.interact(rect, ui.make_persistent_id(("ib", id)), Sense::click());
    if resp.hovered() {
        ui.painter().circle_filled(c, r, Color32::from_white_alpha(24));
    }
    ui.painter().text(c, Align2::CENTER_CENTER, glyph, f_icon(size), col);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked()
}

/// Menu row text: icon glyph + label.
pub fn mi_text(icon: &str, label: &str) -> egui::text::LayoutJob {
    let mut j = egui::text::LayoutJob::default();
    j.append(icon, 2.0, egui::TextFormat { font_id: f_icon(14.0), color: dim(), valign: egui::Align::Center, ..Default::default() });
    j.append(label, 16.0, egui::TextFormat { font_id: f_semi(14.0), color: WHITE, valign: egui::Align::Center, ..Default::default() });
    j
}

/// Context-menu row with an icon.
pub fn mi(ui: &mut egui::Ui, icon: &str, label: &str) -> bool {
    ui.add(egui::Button::new(mi_text(icon, label)).min_size(Vec2::new(236.0, 38.0))).clicked()
}

/// Roomy rows inside a context menu / submenu.
pub fn menu_style(ui: &mut egui::Ui) {
    let s = ui.spacing_mut();
    s.interact_size.y = 38.0;
    s.button_padding = Vec2::new(14.0, 10.0);
    s.item_spacing.y = 3.0;
    ui.set_min_width(250.0);
    // egui draws the menu frame transparent; the glass goes under the items
    let id = ui.layer_id().id;
    if let Some(r) = ui.ctx().memory(|m| m.area_rect(id)) {
        glass_under(ui, r, 14.0);
    }
}

/// Small frosted play disc shown on hovered cards/tiles.
pub fn play_btn(ui: &mut egui::Ui, id: &str, c: Pos2, r: f32, _accent: Color32, playing: bool) -> bool {
    let rect = Rect::from_center_size(c, Vec2::splat(r * 2.0));
    let resp = ui.interact(rect, ui.make_persistent_id(("pb", id)), Sense::click());
    ui.painter().circle_filled(c + Vec2::new(0.0, 3.0), r + 2.0, Color32::from_black_alpha(60));
    ui.painter().circle_filled(c, if resp.hovered() { r + 1.0 } else { r }, Color32::from_white_alpha(if resp.hovered() { 250 } else { 230 }));
    ui.painter().text(c + Vec2::new(if playing { 0.0 } else { r * 0.06 }, 0.0), Align2::CENTER_CENTER, if playing { I_PAUSE } else { I_PLAY }, f_icon(r * 0.7), Color32::from_rgb(14, 12, 18));
    resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked()
}

/// Rounded pill button with icon + label (page headers).
pub fn pill_btn(ui: &mut egui::Ui, id: &str, rect: Rect, icon: &str, label: &str, fill: Option<Color32>) -> bool {
    let resp = ui.interact(rect, ui.make_persistent_id(("pill", id)), Sense::click());
    let h = resp.hovered();
    let r = rect.height() / 2.0;
    let fg = match fill {
        Some(c) => {
            ui.painter().rect_filled(rect, r, if h { c } else { c.gamma_multiply(0.92) });
            let l = 0.2126 * c.r() as f32 + 0.7152 * c.g() as f32 + 0.0722 * c.b() as f32;
            if l > 150.0 { Color32::from_rgb(14, 12, 18) } else { WHITE }
        }
        None => {
            ui.painter().rect_filled(rect, r, Color32::from_white_alpha(if h { 30 } else { 14 }));
            ui.painter().rect_stroke(rect, r, egui::Stroke::new(1.0, Color32::from_white_alpha(46)), egui::StrokeKind::Inside);
            WHITE
        }
    };
    let g = wrapped(ui, label, f_semi(14.5), fg, rect.width(), 1);
    let total = 16.0 + 8.0 + g.size().x;
    let x = rect.center().x - total / 2.0;
    ui.painter().text(Pos2::new(x + 8.0, rect.center().y), Align2::CENTER_CENTER, icon, f_icon(13.0), fg);
    ui.painter().galley(Pos2::new(x + 24.0, rect.center().y - g.size().y / 2.0), g, fg);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked()
}

/// Soft shadow under artwork, tinted with the artwork's own colour.
pub fn tinted_shadow(p: &egui::Painter, r: Rect, rad: f32, tint: Color32, strength: f32) {
    // let the soft edge spill sideways past the page clip (no hard cut at the left)
    let mut p = p.clone();
    let c = p.clip_rect();
    p.set_clip_rect(Rect::from_min_max(Pos2::new(c.left() - 24.0, c.top()), Pos2::new(c.right() + 24.0, c.bottom())));
    for k in 1..=7 {
        let k = k as f32;
        let a = ((8.0 - k) * 4.2 * strength).clamp(0.0, 255.0) as u8;
        let c = Color32::from_rgba_unmultiplied(tint.r() / 2, tint.g() / 2, tint.b() / 2, a);
        p.rect_filled(r.expand(k * 2.6).translate(Vec2::new(0.0, 5.0 + k * 1.6)), rad + k * 2.6, c);
    }
}

/// Dot-matrix meter driven by the loopback spectrum (6 columns × 4 rows).
pub fn vu_bands(p: &egui::Painter, origin: Pos2, bands: &[f32; 32], col: Color32) {
    let (cols, rows, step) = (6usize, 4, 4.5);
    for c in 0..cols {
        let a = c * 32 / cols;
        let b = ((c + 1) * 32 / cols).max(a + 1);
        let v = bands[a..b].iter().cloned().fold(0.0f32, f32::max);
        let lvl = (v.clamp(0.0, 1.0) * rows as f32).round() as i32;
        for r in 0..rows {
            let pos = origin + Vec2::new(c as f32 * step, -(r as f32) * step);
            p.circle_filled(pos, 1.25, if r < lvl { col } else { Color32::from_white_alpha(34) });
        }
    }
}

/// Thin spectrum bars (now playing).
pub fn spectrum(p: &egui::Painter, rect: Rect, bands: &[f32; 32], col: Color32) {
    let n = bands.len() as f32;
    let gap = 3.0;
    let w = ((rect.width() - gap * (n - 1.0)) / n).max(1.0);
    for (i, b) in bands.iter().enumerate() {
        let h = (b.clamp(0.0, 1.0) * rect.height()).max(2.0);
        let x = rect.left() + i as f32 * (w + gap);
        let r = Rect::from_min_max(Pos2::new(x, rect.bottom() - h), Pos2::new(x + w, rect.bottom()));
        p.rect_filled(r, w / 2.0, col.gamma_multiply(0.55 + 0.45 * b.clamp(0.0, 1.0)));
    }
}

/// Dot-matrix level meter (idle state / fallback without loopback).
pub fn vu(p: &egui::Painter, origin: Pos2, t: f32, playing: bool, col: Color32) {
    let (cols, rows, step) = (6, 4, 4.5);
    for c in 0..cols {
        let cf = c as f32;
        let lvl = if playing {
            let v = 0.55 + 0.25 * (t * (3.1 + cf * 0.9)).sin() + 0.2 * (t * (7.3 - cf * 0.7) + cf * 1.7).sin();
            (v.clamp(0.05, 1.0) * rows as f32).round() as i32
        } else {
            1
        };
        for r in 0..rows {
            let on = r < lvl;
            let pos = origin + Vec2::new(cf * step, -(r as f32) * step);
            p.circle_filled(pos, 1.25, if on { col } else { Color32::from_white_alpha(34) });
        }
    }
}

/// Horizontal slider drawn on glass. Returns (value while dragging, released).
pub fn glass_slider(ui: &mut egui::Ui, id: &str, track: Rect, value: f32) -> (Option<f32>, bool) {
    let hit = track.expand2(Vec2::new(6.0, 10.0));
    let resp = ui.interact(hit, ui.make_persistent_id(("sl", id)), Sense::click_and_drag());
    let mut live = None;
    if resp.is_pointer_button_down_on() || resp.dragged() {
        if let Some(p) = resp.interact_pointer_pos() {
            live = Some(((p.x - track.left()) / track.width()).clamp(0.0, 1.0));
        }
    }
    let released = resp.drag_stopped() || resp.clicked();
    let v = live.unwrap_or(value).clamp(0.0, 1.0);
    let p = ui.painter();
    let h = if resp.hovered() || live.is_some() { 4.0 } else { 2.0 };
    let bar = Rect::from_center_size(track.center(), Vec2::new(track.width(), h));
    p.rect_filled(bar, h / 2.0, Color32::from_white_alpha(44));
    p.rect_filled(Rect::from_min_size(bar.min, Vec2::new(bar.width() * v, h)), h / 2.0, Color32::from_white_alpha(225));
    if resp.hovered() || live.is_some() {
        p.circle_filled(Pos2::new(bar.left() + bar.width() * v, bar.center().y), 5.0, WHITE);
    }
    if released {
        if let Some(p) = resp.interact_pointer_pos() {
            return (Some(((p.x - track.left()) / track.width()).clamp(0.0, 1.0)), true);
        }
    }
    (live, false)
}
