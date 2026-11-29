//! The left sidebar: account, navigation, playlists.
#![allow(unused_imports)]
use crate::*;
use crate::webapi::Kind;
use eframe::egui::{self, Align2, Color32, FontFamily, FontId, Key, Pos2, Rect, Sense, Vec2};
use serde_json::json;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

impl App {
    pub(crate) fn sidebar(&mut self, ui: &mut egui::Ui, side: Rect) {
        let accent = rgb(self.accent);
        let p = ui.painter().clone();

        let on = self.view == View::Settings;
        if icon_btn(ui, "nav-settings", Pos2::new(side.right() - 30.0, side.top() + 34.0), 16.0, menus::I_SETTINGS, 15.0, if on { WHITE } else { dim() }) {
            self.acts.push(Act::Go(View::Settings));
        }
        // account avatar → account menu
        let (img_url, uname) = {
            let s = self.api.store.lock().unwrap();
            (s.user_image.clone(), s.user_name.clone())
        };
        let av = Rect::from_center_size(Pos2::new(side.left() + 32.0, side.top() + 34.0), Vec2::splat(32.0));
        let aresp = ui.interact(av.expand(3.0), ui.make_persistent_id("nav-avatar"), Sense::click());
        if img_url.is_empty() {
            ui.painter().circle_filled(av.center(), 16.0, Color32::from_white_alpha(40));
            ui.painter().text(av.center(), Align2::CENTER_CENTER, uname.chars().next().map(|c| c.to_uppercase().to_string()).unwrap_or_default(), f_semi(13.0), WHITE);
        } else {
            self.img(ui, &img_url, 64, av, 16.0);
        }
        if aresp.hovered() || self.view == View::Profile {
            ui.painter().circle_stroke(av.center(), 17.5, egui::Stroke::new(1.5, Color32::from_white_alpha(160)));
        }
        if aresp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
            self.acts.push(Act::Pop(menus::Pop::Account(Pos2::new(av.left(), av.bottom()))));
        }
        if !uname.is_empty() {
            ui.painter().text(Pos2::new(av.right() + 10.0, av.center().y), Align2::LEFT_CENTER, &uname, f_semi(14.5), WHITE);
        }
        p.line_segment([Pos2::new(side.right() + 2.0, side.top() + 16.0), Pos2::new(side.right() + 2.0, side.bottom() - 8.0)], egui::Stroke::new(1.0, Color32::from_white_alpha(22)));

        let items: [(&str, &str, View); 5] = [(I_HOME, "Ana Sayfa", View::Home), (I_SEARCH, "Ara", View::Search), (I_LIBRARY, "Kütüphane", View::Library(self.lib_tab)), (menus::I_PEOPLE, "Jam", View::Jam), (I_LIST, "İstatistik", View::Stats)];
        let mut y = side.top() + 68.0;
        for (i, (g, label, v)) in items.into_iter().enumerate() {
            let r = Rect::from_min_size(Pos2::new(side.left() + 10.0, y), Vec2::new(side.width() - 20.0, 40.0));
            let sel = std::mem::discriminant(&self.view) == std::mem::discriminant(&v);
            let resp = ui.interact(r, ui.make_persistent_id(("nav", i)), Sense::click());
            if sel || resp.hovered() {
                p.rect_filled(r, 11.0, Color32::from_white_alpha(if sel { 34 } else { 16 }));
            }
            p.text(Pos2::new(r.left() + 18.0, r.center().y), Align2::CENTER_CENTER, g, f_icon(17.0), if sel { WHITE } else { dim() });
            p.text(Pos2::new(r.left() + 40.0, r.center().y), Align2::LEFT_CENTER, label, f_semi(15.0), if sel { WHITE } else { dim() });
            if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                self.acts.push(Act::Go(v));
            }
            y += 44.0;
        }
        y += 10.0;
        p.line_segment([Pos2::new(side.left() + 20.0, y), Pos2::new(side.right() - 20.0, y)], egui::Stroke::new(1.0, Color32::from_white_alpha(28)));
        y += 14.0;
        let g = kicker(ui, "ÇALMA LİSTELERİ", 10.5, faint());
        p.galley(Pos2::new(side.left() + 22.0, y + 8.0 - g.size().y / 2.0), g, WHITE);
        if icon_btn(ui, "new-pl", Pos2::new(side.right() - 30.0, y + 8.0), 13.0, menus::I_ADD, 12.0, dim()) {
            self.dialog = Some(menus::Dialog::Create(String::new(), false));
        }
        y += 24.0;

        let api = self.api.clone();
        let store = api.store.lock().unwrap();
        if !store.logged_in {
            let r = Rect::from_min_size(Pos2::new(side.left() + 16.0, y + 6.0), Vec2::new(side.width() - 32.0, 40.0));
            let resp = ui.interact(r, ui.make_persistent_id("login-side"), Sense::click());
            p.rect_filled(r, 20.0, if resp.hovered() { WHITE } else { Color32::from_white_alpha(230) });
            p.text(r.center(), Align2::CENTER_CENTER, if store.logging_in { "Tarayıcıda giriş bekleniyor…" } else { "Spotify ile bağlan" }, f_semi(14.0), Color32::from_rgb(16, 14, 22));
            if resp.clicked() {
                self.acts.push(Act::Login);
            }
            if let Some(e) = store.errors.get("login") {
                let g = wrapped(ui, e, f_reg(12.0), Color32::from_rgb(255, 140, 140), side.width() - 32.0, 4);
                p.galley(Pos2::new(side.left() + 16.0, y + 56.0), g, WHITE);
            }
            return;
        }
        let days = *self.soloist_days.lock().unwrap();
        let warn = days.filter(|d| *d <= 14);
        let mut list_bottom = if warn.is_some() { side.bottom() - 70.0 } else { side.bottom() - 10.0 };
        if store.need_reauth {
            let r = Rect::from_min_max(Pos2::new(side.left() + 12.0, list_bottom - 52.0), Pos2::new(side.right() - 12.0, list_bottom - 4.0));
            let resp = ui.interact(r, ui.make_persistent_id("reauth"), Sense::click());
            p.rect_filled(r, 12.0, accent.gamma_multiply(if resp.hovered() { 0.75 } else { 0.55 }));
            p.text(Pos2::new(r.left() + 14.0, r.top() + 15.0), Align2::LEFT_CENTER, "Yeni özellikler için bir kez", f_semi(12.5), WHITE);
            p.text(Pos2::new(r.left() + 14.0, r.top() + 33.0), Align2::LEFT_CENTER, "yeniden bağlan →", f_semi(12.5), WHITE);
            if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                self.acts.push(Act::Login);
            }
            list_bottom -= 58.0;
        }
        if let Some(d) = warn {
            let r = Rect::from_min_max(Pos2::new(side.left() + 12.0, side.bottom() - 62.0), Pos2::new(side.right() - 12.0, side.bottom() - 12.0));
            let resp = ui.interact(r, ui.make_persistent_id("soloist-exp"), Sense::click());
            p.rect_filled(r, 12.0, Color32::from_rgba_unmultiplied(200, 120, 40, if resp.hovered() { 120 } else { 80 }));
            p.text(Pos2::new(r.left() + 20.0, r.center().y), Align2::CENTER_CENTER, I_WARN, f_icon(15.0), WHITE);
            let msg = if d > 0 { format!("Soloist {d} gün sonra sona eriyor") } else { "Soloist süresi doldu".to_string() };
            p.text(Pos2::new(r.left() + 38.0, r.top() + 16.0), Align2::LEFT_CENTER, msg, f_semi(13.0), WHITE);
            p.text(Pos2::new(r.left() + 38.0, r.top() + 34.0), Align2::LEFT_CENTER, "Yeni sürümü indir →", f_reg(12.0), WHITE);
            if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                webapi::open_browser(extras::SOLOIST_DOWNLOADS);
            }
        }
        let list = Rect::from_min_max(Pos2::new(side.left() + 8.0, y), Pos2::new(side.right() - 8.0, list_bottom));
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(list));
        let liked_n = store.liked_total + crate::local_lists::like_rows().len();
        let uid = store.user_id.clone();
        let mut playlists = store.playlists.clone();
        drop(store);
        let pinned = self.settings.pinned.clone();
        playlists.sort_by_key(|c| pinned.iter().position(|p| *p == c.id).unwrap_or(usize::MAX));
        let own = self.own_pls.clone();
        egui::ScrollArea::vertical().id_salt("side-list").auto_shrink([false, false]).show(&mut child, |ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            let w = ui.available_width();
            // Liked Songs first
            let (r, resp) = ui.allocate_exact_size(Vec2::new(w, 54.0), Sense::click());
            let sel = self.view == View::Liked;
            if sel || resp.hovered() {
                ui.painter().rect_filled(r, 10.0, Color32::from_white_alpha(if sel { 30 } else { 14 }));
            }
            let a = Rect::from_min_size(r.min + Vec2::new(8.0, 7.0), Vec2::splat(40.0));
            ui.painter().rect_filled(a, 8.0, Color32::from_rgb(40, 39, 45));
            ui.painter().rect_stroke(a, 8.0, egui::Stroke::new(1.0, Color32::from_white_alpha(26)), egui::StrokeKind::Inside);
            ui.painter().text(a.center(), Align2::CENTER_CENTER, I_HEART, f_icon(16.0), accent.gamma_multiply(1.15));
            ui.painter().text(Pos2::new(a.right() + 12.0, r.top() + 18.0), Align2::LEFT_CENTER, "Beğenilen Şarkılar", f_semi(14.0), WHITE);
            ui.painter().text(Pos2::new(a.right() + 12.0, r.top() + 37.0), Align2::LEFT_CENTER, format!("Çalma listesi · {liked_n} şarkı"), f_reg(12.0), faint());
            if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                self.acts.push(Act::Go(View::Liked));
            }
            self.sidebar_mood_lists(ui, w);
            for pl in &playlists {
                let (r, resp) = ui.allocate_exact_size(Vec2::new(w, 54.0), Sense::click());
                if !ui.is_rect_visible(r) {
                    continue;
                }
                let sel = self.view == View::Open(Kind::Playlist, pl.id.clone());
                if sel || resp.hovered() {
                    ui.painter().rect_filled(r, 10.0, Color32::from_white_alpha(if sel { 30 } else { 14 }));
                }
                let a = Rect::from_min_size(r.min + Vec2::new(8.0, 7.0), Vec2::splat(40.0));
                let url = pl.image.clone();
                self.img(ui, &url, 96, a, 8.0);
                let tw = w - 72.0;
                let g = wrapped(ui, &pl.name, f_semi(14.0), WHITE, tw, 1);
                ui.painter().galley(Pos2::new(a.right() + 12.0, r.top() + 9.0), g, WHITE);
                let g = wrapped(ui, &pl.sub, f_reg(12.0), faint(), tw, 1);
                ui.painter().galley(Pos2::new(a.right() + 12.0, r.top() + 29.0), g, WHITE);
                let mut menu_acts = Vec::new();
                let is_pinned = pinned.contains(&pl.id);
                if is_pinned {
                    ui.painter().text(Pos2::new(r.right() - 14.0, r.top() + 14.0), Align2::CENTER_CENTER, "\u{E718}", f_icon(10.0), rgb(self.accent));
                }
                views::card_menu(&resp, pl, &uid, true, &own, is_pinned, &mut menu_acts);
                self.acts.extend(menu_acts);
                if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                    self.acts.push(Act::Go(View::Open(Kind::Playlist, pl.id.clone())));
                }
            }
        });
    }
}
