//! Colours, fonts, icons and small text helpers.
#![allow(unused_imports)]
use crate::*;
use crate::webapi::Kind;
use eframe::egui::{self, Align2, Color32, FontFamily, FontId, Key, Pos2, Rect, Sense, Vec2};
use serde_json::json;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub fn f_reg(s: f32) -> FontId {
    FontId::new(s, FontFamily::Proportional)
}
pub fn f_semi(s: f32) -> FontId {
    FontId::new(s, FontFamily::Name("semibold".into()))
}
pub fn f_bold(s: f32) -> FontId {
    FontId::new(s, FontFamily::Name("bold".into()))
}
/// Editorial display serif (Sitka, falls back to Georgia).
pub fn f_serif(s: f32) -> FontId {
    FontId::new(s, FontFamily::Name("serif".into()))
}
/// Metadata: times, counts, kickers.
pub fn f_mono(s: f32) -> FontId {
    FontId::new(s, FontFamily::Name("mono".into()))
}
pub fn f_icon(s: f32) -> FontId {
    FontId::new(s, FontFamily::Name("icons".into()))
}

pub fn dim() -> Color32 {
    Color32::from_white_alpha(178)
}
pub fn faint() -> Color32 {
    Color32::from_white_alpha(120)
}

pub(crate) fn install_fonts(ctx: &egui::Context) {
    let mut defs = egui::FontDefinitions::default();
    let dir = std::path::Path::new(r"C:\Windows\Fonts");
    let mut load = |key: &str, file: &str| -> bool {
        match std::fs::read(dir.join(file)) {
            Ok(b) => {
                defs.font_data.insert(key.into(), Arc::new(egui::FontData::from_owned(b)));
                true
            }
            Err(_) => false,
        }
    };
    let has_segoe = load("segoe", "segoeui.ttf");
    let has_semi = load("semibold", "seguisb.ttf");
    let has_bold = load("bold", "segoeuib.ttf");
    let has_icons = load("icons", "SegoeIcons.ttf") || load("icons", "segmdl2.ttf");
    let has_serif = load("serif", "georgia.ttf");
    let has_mono = load("mono", "CascadiaMono.ttf") || load("mono", "consola.ttf");
    // fallbacks for emoji, symbols and other scripts in titles (drawn monochrome)
    let mut extra: Vec<String> = Vec::new();
    for (k, f) in [("emoji", "seguiemj.ttf"), ("symbol", "seguisym.ttf")] {
        if load(k, f) {
            extra.push(k.into());
        }
    }
    if let Some(prop) = defs.families.get_mut(&FontFamily::Proportional) {
        prop.extend(extra.iter().cloned());
    }
    let base = defs.families.get(&FontFamily::Proportional).cloned().unwrap_or_default();
    if has_segoe {
        defs.families.get_mut(&FontFamily::Proportional).unwrap().insert(0, "segoe".into());
    }
    let with = |first: Option<&str>| -> Vec<String> {
        let mut v: Vec<String> = first.into_iter().map(String::from).collect();
        if has_segoe {
            v.push("segoe".into());
        }
        v.extend(base.iter().cloned());
        v
    };
    defs.families.insert(FontFamily::Name("semibold".into()), with(has_semi.then_some("semibold")));
    defs.families.insert(FontFamily::Name("bold".into()), with(has_bold.then_some("bold")));
    defs.families.insert(FontFamily::Name("icons".into()), with(has_icons.then_some("icons")));
    defs.families.insert(FontFamily::Name("serif".into()), with(has_serif.then_some("serif")));
    defs.families.insert(FontFamily::Name("mono".into()), with(has_mono.then_some("mono")));
    ctx.set_fonts(defs);
    ctx.all_styles_mut(|s| {
        s.visuals.dark_mode = true;
        s.visuals.override_text_color = Some(WHITE);
        s.visuals.extreme_bg_color = Color32::from_black_alpha(90);
        s.visuals.selection.bg_fill = Color32::from_rgb(90, 70, 160);
        s.visuals.window_fill = Color32::from_rgb(30, 28, 38);
        s.visuals.panel_fill = Color32::TRANSPARENT;
        s.spacing.scroll.bar_width = 6.0;
        s.spacing.scroll.floating = true;
        // no visible scroll bars (wheel, touchpad and middle-click autoscroll still work)
        s.spacing.scroll.floating_allocated_width = 0.0;
        s.spacing.scroll.dormant_background_opacity = 0.0;
        s.spacing.scroll.active_background_opacity = 0.0;
        s.spacing.scroll.interact_background_opacity = 0.0;
        s.spacing.scroll.dormant_handle_opacity = 0.0;
        s.spacing.scroll.active_handle_opacity = 0.0;
        s.spacing.scroll.interact_handle_opacity = 0.0;
        // context menus / popups: dark glass panel, soft shadow, roomy rows
        s.visuals.window_fill = Color32::from_rgb(29, 28, 34);
        s.visuals.window_stroke = egui::Stroke::new(1.0, Color32::from_white_alpha(34));
        s.visuals.menu_corner_radius = egui::CornerRadius::same(14);
        s.visuals.popup_shadow = egui::epaint::Shadow { offset: [0, 10], blur: 30, spread: 0, color: Color32::from_black_alpha(130) };
        s.spacing.menu_margin = egui::Margin::same(9);
        s.spacing.button_padding = Vec2::new(12.0, 8.0);
        s.spacing.menu_width = 230.0;
        s.spacing.item_spacing.y = 1.0;
        s.visuals.widgets.noninteractive.bg_stroke = egui::Stroke::new(1.0, Color32::from_white_alpha(22));
        for w in [&mut s.visuals.widgets.inactive, &mut s.visuals.widgets.hovered, &mut s.visuals.widgets.active, &mut s.visuals.widgets.open] {
            w.corner_radius = egui::CornerRadius::same(9);
            w.bg_stroke = egui::Stroke::NONE;
            w.expansion = 0.0;
        }
        s.visuals.widgets.inactive.weak_bg_fill = Color32::TRANSPARENT;
        s.visuals.widgets.hovered.weak_bg_fill = Color32::from_white_alpha(22);
        s.visuals.widgets.active.weak_bg_fill = Color32::from_white_alpha(34);
        s.visuals.widgets.open.weak_bg_fill = Color32::from_white_alpha(22);
        s.text_styles.insert(egui::TextStyle::Button, f_semi(13.5));
    });
}

pub fn fmt_ms(ms: f64) -> String {
    let s = (ms / 1000.0).max(0.0) as u64;
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, (s / 60) % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

pub fn rgb(c: [f32; 3]) -> Color32 {
    Color32::from_rgb((c[0] * 255.0) as u8, (c[1] * 255.0) as u8, (c[2] * 255.0) as u8)
}

/// One neutral surface colour for every floating panel (menus, popups,
/// dialogs, palette): grey for monochrome covers, a light album tint otherwise.
pub fn panel_tint(a: [f32; 3], alpha: u8) -> Color32 {
    let l = 0.2126 * a[0] + 0.7152 * a[1] + 0.0722 * a[2];
    let ch = |c: f32| (30.0 + (c - l) * 34.0 + l * 14.0).clamp(18.0, 70.0) as u8;
    Color32::from_rgba_unmultiplied(ch(a[0]), ch(a[1]), ch(a[2]), alpha)
}

/// Uppercase monospaced label with tracking.
pub fn kicker(ui: &egui::Ui, text: &str, size: f32, col: Color32) -> Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::default();
    job.append(text, 0.0, egui::TextFormat { font_id: f_mono(size), color: col, extra_letter_spacing: size * 0.14, ..Default::default() });
    ui.fonts_mut(|f| f.layout_job(job))
}

pub fn wrapped(ui: &egui::Ui, text: &str, font: FontId, col: Color32, width: f32, rows: usize) -> Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::simple(text.to_owned(), font, col, width.max(30.0));
    job.wrap.max_rows = rows;
    job.wrap.break_anywhere = rows == 1;
    ui.fonts_mut(|f| f.layout_job(job))
}
