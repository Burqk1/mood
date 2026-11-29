//! Player bar, transport, seek/volume and the Now Playing screen.
#![allow(unused_imports)]
use crate::*;
use crate::webapi::Kind;
use eframe::egui::{self, Align2, Color32, FontFamily, FontId, Key, Pos2, Rect, Sense, Vec2};
use serde_json::json;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

impl App {
    pub(crate) fn seek_and_volume(&mut self, ui: &mut egui::Ui, st: &soloist::State, track_r: Rect, vol_track: Rect) {
        let dur = st.track.as_ref().map_or(0.0, |t| t.duration_ms);
        let pos = st.position_ms();
        let frac = if dur > 0.0 { (pos / dur) as f32 } else { 0.0 };
        let (live, released) = glass_slider(ui, "seek", track_r, self.seek_drag.unwrap_or(frac));
        if let Some(v) = live {
            self.seek_drag = Some(v);
        }
        if released {
            if let (Some(v), true) = (self.seek_drag.or(live), dur > 0.0) {
                let ms = (v as f64 * dur).round();
                self.engine.cmd_with("seek", json!({"position_ms": ms}));
                let mut s = self.engine.state.lock().unwrap();
                s.pos_ms = ms;
                s.pos_ts = soloist::now_ms();
            }
            self.seek_drag = None;
        }
        let shown = self.seek_drag.map_or(pos, |v| v as f64 * dur);
        ui.painter().text(Pos2::new(track_r.left() - 10.0, track_r.center().y), Align2::RIGHT_CENTER, fmt_ms(shown), f_mono(11.0), dim());
        ui.painter().text(Pos2::new(track_r.right() + 10.0, track_r.center().y), Align2::LEFT_CENTER, fmt_ms(dur), f_mono(11.0), dim());

        let bp = self.settings.bitperfect;
        let dev = self.settings.audio_device.clone();
        let vol = self.vol_drag.unwrap_or(if bp { self.sys_vol } else { self.dj.user_volume() as f32 / 100.0 });
        if icon_btn(ui, "mute", Pos2::new(vol_track.left() - 22.0, vol_track.center().y), 15.0, if vol <= 0.001 { I_MUTE } else { I_VOLUME }, 15.0, if bp { rgb(self.accent) } else { dim() }) {
            if bp {
                self.sys_vol = if self.sys_vol <= 0.001 { 0.4 } else { 0.0 };
                audio::set_volume(dev.as_deref(), self.sys_vol);
            } else {
                let uv = self.dj.user_volume();
                self.dj.set_user_volume(if uv == 0 { 40 } else { 0 });
            }
        }
        let (vlive, vrel) = glass_slider(ui, "vol", vol_track, vol);
        if bp {
            if let Some(v) = vlive {
                self.vol_drag = Some(v);
                self.sys_vol = v;
                audio::set_volume(dev.as_deref(), v);
            }
            if vrel {
                if let Some(v) = self.vol_drag.or(vlive) {
                    self.sys_vol = v;
                    audio::set_volume(dev.as_deref(), v);
                }
                self.vol_drag = None;
            }
            return;
        }
        if let Some(v) = vlive {
            self.vol_drag = Some(v);
            self.dj.set_user_volume((v * 100.0).round() as u8);
        }
        if vrel {
            if let Some(v) = self.vol_drag.or(vlive) {
                self.dj.set_user_volume((v * 100.0).round() as u8);
            }
            self.vol_drag = None;
        }
    }

    pub(crate) fn transport(&mut self, ui: &mut egui::Ui, st: &soloist::State, c: Pos2, big: bool) {
        let accent = rgb(self.accent);
        let pr = if big { 26.0 } else { 19.0 };
        let gap = if big { 76.0 } else { 52.0 };
        let rect = Rect::from_center_size(c, Vec2::splat(pr * 2.0));
        let resp = ui.interact(rect, ui.make_persistent_id(("transport-play", big)), Sense::click());
        ui.painter().circle_filled(c, if resp.hovered() { pr + 1.0 } else { pr }, WHITE);
        ui.painter().text(c + Vec2::new(if st.playing() { 0.0 } else { 1.5 }, 0.0), Align2::CENTER_CENTER, if st.playing() { I_PAUSE } else { I_PLAY }, f_icon(pr * 0.75), Color32::from_rgb(18, 16, 24));
        if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
            self.toggle_play(st);
        }
        let s = if big { 22.0 } else { 17.0 };
        if icon_btn(ui, "prev", c - Vec2::new(gap, 0.0), s, I_PREV, s, WHITE) {
            self.engine.cmd("skip_prev");
        }
        if icon_btn(ui, "next", c + Vec2::new(gap, 0.0), s, I_NEXT, s, WHITE) {
            self.engine.cmd("skip_next");
        }
        if icon_btn(ui, "shuffle", c - Vec2::new(gap * 1.95, 0.0), 16.0, I_SHUFFLE, 15.0, if st.shuffle { accent } else { dim() }) {
            self.engine.cmd_with("set_shuffle", json!({"enabled": !st.shuffle}));
        }
        let (g, col) = match st.repeat.as_str() {
            "track" => (I_REPEAT_ONE, accent),
            "context" => (I_REPEAT, accent),
            _ => (I_REPEAT, dim()),
        };
        if icon_btn(ui, "repeat", c + Vec2::new(gap * 1.95, 0.0), 16.0, g, 15.0, col) {
            self.engine.set_repeat(match st.repeat.as_str() {
                "off" => "context",
                "context" => "track",
                _ => "off",
            });
        }
    }

    /// The glass player bar shown on every library page.
    pub(crate) fn player_bar(&mut self, ui: &mut egui::Ui, st: &soloist::State, bar: Rect) {
        // now playing (left)
        let art = Rect::from_min_size(Pos2::new(bar.left() + 16.0, bar.center().y - 30.0), Vec2::splat(60.0));
        self.bar_art = art;
        if let Some(t) = &st.track {
            let url = if t.cover_large.is_empty() { t.cover_small.clone() } else { t.cover_large.clone() };
            self.img(ui, &url, 160, art, 10.0);
            let t_now = self.t0.elapsed().as_secs_f32();
            if self.levels.active {
                vu_bands(ui.painter(), Pos2::new(art.right() + 15.0, art.bottom() - 4.0), &self.levels.bands, rgb(self.accent).gamma_multiply(1.2));
            } else {
                vu(ui.painter(), Pos2::new(art.right() + 15.0, art.bottom() - 4.0), t_now, false, rgb(self.accent).gamma_multiply(1.2));
            }
            let tw = bar.width() * 0.28 - 110.0;
            let g = wrapped(ui, &t.name, f_semi(15.0), WHITE, tw, 1);
            let title_w = g.size().x;
            ui.painter().galley(Pos2::new(art.right() + 14.0, art.top() + 4.0), g, WHITE);
            match st.current_row.as_ref().filter(|r| r.artists.iter().any(|a| !a.1.is_empty())) {
                Some(row) => {
                    if let Some(id) = artist_links(ui, Pos2::new(art.right() + 14.0, art.top() + 25.0), &row.artists, f_reg(13.0), dim(), tw, "bar") {
                        self.acts.push(Act::Go(View::Open(Kind::Artist, id)));
                    }
                }
                None => {
                    let g = wrapped(ui, &t.artists, f_reg(13.0), dim(), tw, 1);
                    ui.painter().galley(Pos2::new(art.right() + 14.0, art.top() + 25.0), g, WHITE);
                }
            }
            let hit = Rect::from_min_max(art.min, Pos2::new(art.right() + 14.0 + tw, art.bottom()));
            if ui.interact(hit, ui.make_persistent_id("bar-now"), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                self.acts.push(Act::Go(View::Now));
            }
            if let Some(row) = st.current_row.clone() {
                let liked = self.api.store.lock().unwrap().liked_set.contains(&row.uri);
                let hp = Pos2::new(art.right() + 14.0 + title_w + 20.0, art.top() + 14.0);
                if icon_btn(ui, "bar-heart", hp, 15.0, if liked { I_HEART } else { menus::I_HEART_OUT }, 15.0, if liked { rgb(self.accent) } else { dim() }) {
                    self.acts.push(Act::Like(row, !liked));
                }
            }
        } else {
            ui.painter().rect_filled(art, 10.0, Color32::from_white_alpha(14));
            ui.painter().text(art.center(), Align2::CENTER_CENTER, I_MUSIC, f_icon(22.0), faint());
            let msg = if !st.connected { "Soloist'e bağlanılıyor…" } else { "Çalan bir şey yok" };
            ui.painter().text(Pos2::new(art.right() + 14.0, art.center().y), Align2::LEFT_CENTER, msg, f_reg(14.0), dim());
        }
        // transport + seek (centre)
        let cx = bar.center().x;
        self.transport(ui, st, Pos2::new(cx, bar.top() + 32.0), false);
        let tw = (bar.width() * 0.36).clamp(260.0, 560.0);
        let track_r = Rect::from_center_size(Pos2::new(cx, bar.bottom() - 22.0), Vec2::new(tw, 6.0));
        // right: device, now playing, volume
        let vol_track = Rect::from_min_size(Pos2::new(bar.right() - 140.0, bar.center().y - 3.0), Vec2::new(110.0, 6.0));
        self.seek_and_volume(ui, st, track_r, vol_track);
        if icon_btn(ui, "to-now", Pos2::new(vol_track.left() - 62.0, bar.center().y), 16.0, I_EXPAND, 14.0, dim()) {
            self.acts.push(Act::Go(View::Now));
        }
        if icon_btn(ui, "to-mini", Pos2::new(vol_track.left() - 96.0, bar.center().y), 16.0, I_MINI, 14.0, dim()) {
            self.set_mini(true);
        }
        let mp = Pos2::new(vol_track.left() - 130.0, bar.center().y);
        if icon_btn(ui, "bar-more", mp, 16.0, menus::I_MORE, 15.0, if self.sleep.is_some() { rgb(self.accent) } else { dim() }) {
            self.acts.push(Act::Pop(menus::Pop::More(Pos2::new(mp.x, bar.top()))));
        }
        let dvp = Pos2::new(vol_track.left() - 164.0, bar.center().y);
        if icon_btn(ui, "bar-dev", dvp, 16.0, menus::I_DEVICES, 15.0, if st.is_active { dim() } else { rgb(self.accent) }) {
            self.acts.push(Act::Pop(menus::Pop::Devices(Pos2::new(dvp.x, bar.top()))));
        }
        let dot = if st.is_active { Color32::from_rgb(80, 220, 120) } else { faint() };
        let dp = Pos2::new(vol_track.left() - 290.0, bar.center().y);
        // device name lives in the devices menu; keep only a status dot on its icon
        let _ = dp;
        ui.painter().circle_filled(dvp + Vec2::new(9.0, -8.0), 3.0, dot);
    }

    pub(crate) fn now_playing(&mut self, ui: &mut egui::Ui, st: &soloist::State, rect: Rect, bar: Rect, queue: Option<Rect>, art: Rect) {
        let ca_right = queue.map_or(rect.right(), |q| q.left());
        if icon_btn(ui, "np-back", Pos2::new(rect.left() + 40.0, rect.top() + 36.0), 18.0, I_DOWN, 16.0, WHITE) && self.np_leave.is_none() {
            self.np_leave = Some(Instant::now());
        }
        if icon_btn(ui, "np-mini", Pos2::new(ca_right - 40.0, rect.top() + 36.0), 18.0, I_MINI, 15.0, WHITE) {
            self.set_mini(true);
        }
        let (dot, status) = if !st.connected {
            (Color32::from_rgb(255, 170, 60), if st.note.is_empty() { "Soloist'e bağlanılıyor…".to_string() } else { st.note.clone() })
        } else {
            let s = match st.status.as_str() {
                "playing" => "Çalıyor",
                "paused" => "Duraklatıldı",
                "buffering" => "Yükleniyor…",
                _ => "Hazır",
            };
            (if st.is_active { Color32::from_rgb(80, 220, 120) } else { dim() }, format!("{} · {}", soloist::device_name(), s))
        };
        let sp = Pos2::new(rect.left() + 70.0, rect.top() + 36.0);
        ui.painter().circle_filled(sp + Vec2::new(4.0, 0.0), 4.0, dot);
        ui.painter().text(sp + Vec2::new(16.0, 0.0), Align2::LEFT_CENTER, status, f_mono(12.0), dim());

        if st.track.is_none() || !self.has_cover {
            ui.painter().rect_filled(art, 18.0, Color32::from_white_alpha(14));
            ui.painter().text(art.center(), Align2::CENTER_CENTER, I_MUSIC, f_icon(art.width() * 0.22), Color32::from_white_alpha(90));
        }
        let tx = art.right() + 48.0;
        let tw = ca_right - 48.0 - tx;
        let mut y = art.top() + art.height() * 0.30;
        let op0 = ui.opacity();
        let lt = self.lyr_t;
        let fade = if lt >= 0.5 { ((lt - 0.5) * 2.0).min(1.0) } else { 1.0 - lt * 2.0 };
        ui.set_opacity(op0 * fade);
        if lt >= 0.5 {
            self.full_lyrics(ui, st, art, ca_right, bar);
        } else if let Some(t) = &st.track {
            if !st.context.is_empty() {
                let mut g = kicker(ui, &st.context.to_uppercase(), 11.0, Color32::from_white_alpha(160));
                if g.size().x > tw {
                    g = wrapped(ui, &st.context.to_uppercase(), f_mono(11.0), Color32::from_white_alpha(160), tw, 1);
                }
                ui.painter().galley(Pos2::new(tx, y), g, WHITE);
                y += 26.0;
            }
            let g = wrapped(ui, &t.name, f_serif(46.0), WHITE, tw, 2);
            let h = g.size().y;
            ui.painter().galley(Pos2::new(tx, y), g, WHITE);
            y += h + 8.0;
            let g = wrapped(ui, &t.artists, f_reg(21.0), Color32::from_white_alpha(215), tw, 1);
            let h = g.size().y;
            match st.current_row.as_ref().filter(|r| r.artists.iter().any(|a| !a.1.is_empty())) {
                Some(row) => {
                    if let Some(id) = artist_links(ui, Pos2::new(tx, y), &row.artists, f_reg(21.0), Color32::from_white_alpha(215), tw, "np") {
                        self.acts.push(Act::Go(View::Open(Kind::Artist, id)));
                    }
                }
                None => {
                    ui.painter().galley(Pos2::new(tx, y), g, WHITE);
                }
            }
            y += h + 4.0;
            let g = wrapped(ui, &t.album, f_reg(16.0), Color32::from_white_alpha(150), tw, 1);
            ui.painter().galley(Pos2::new(tx, y), g, WHITE);
            if let Some(row) = st.current_row.clone() {
                let liked = self.api.store.lock().unwrap().liked_set.contains(&row.uri);
                if icon_btn(ui, "np-heart", Pos2::new(tx + 18.0, y + 48.0), 18.0, if liked { I_HEART } else { menus::I_HEART_OUT }, 18.0, if liked { rgb(self.accent) } else { WHITE }) {
                    self.acts.push(Act::Like(row.clone(), !liked));
                }
                let lr = Rect::from_min_size(Pos2::new(tx + 92.0, y + 30.0), Vec2::new(108.0, 36.0));
                if pill_btn(ui, "np-lyr", lr, I_EXPAND, "Sözler", None) {
                    self.lyrics_full = true;
                }
                if row.artists.first().is_some_and(|a| !a.1.is_empty()) {
                    let mr = Rect::from_min_size(Pos2::new(lr.right() + 10.0, y + 30.0), Vec2::new(120.0, 36.0));
                    if pill_btn(ui, "np-mix", mr, I_SHUFFLE, "Karışım", None) {
                        self.acts.push(Act::Pop(menus::Pop::Mix(mr.left_bottom(), crate::genre_mix::Seed::from_row(&row))));
                    }
                }
                if self.levels.active {
                    let sr = Rect::from_min_size(Pos2::new(tx, y + 92.0), Vec2::new(tw.min(420.0), 46.0));
                    spectrum(ui.painter(), sr, &self.levels.bands, rgb(self.accent).gamma_multiply(1.25));
                }
                let mp = Pos2::new(tx + 62.0, y + 48.0);
                if icon_btn(ui, "np-more", mp, 18.0, menus::I_MORE, 17.0, if self.sleep.is_some() { rgb(self.accent) } else { WHITE }) {
                    self.acts.push(Act::Pop(menus::Pop::More(Pos2::new(bar.center().x, bar.top()))));
                }
            }
        } else {
            let g = wrapped(ui, "Henüz bir şey çalmıyor", f_serif(40.0), WHITE, tw, 2);
            ui.painter().galley(Pos2::new(tx, y), g, WHITE);
        }
        ui.set_opacity(op0);

        // big glass control capsule
        let track_r = Rect::from_min_size(Pos2::new(bar.left() + 70.0, bar.top() + 28.0), Vec2::new(bar.width() - 140.0, 6.0));
        let vol_track = Rect::from_min_size(Pos2::new(bar.right() - 150.0, bar.top() + 69.0), Vec2::new(110.0, 6.0));
        self.seek_and_volume(ui, st, track_r, vol_track);
        self.transport(ui, st, Pos2::new(bar.center().x, bar.top() + 72.0), true);

        if let Some(q) = queue {
            // tabs: queue | lyrics
            let tabs = [("Sıradakiler", false), ("Sözler", true)];
            let mut x = q.left() + 26.0;
            for (label, lyr) in tabs {
                let on = self.show_lyrics == lyr;
                let g = wrapped(ui, label, f_serif(22.0), if on { WHITE } else { faint() }, 200.0, 1);
                let r = Rect::from_min_size(Pos2::new(x, q.top() + 34.0 - g.size().y / 2.0), g.size());
                let resp = ui.interact(r.expand(4.0), ui.make_persistent_id(("np-tab", label)), Sense::click());
                ui.painter().galley(r.min, g, WHITE);
                if on {
                    ui.painter().rect_filled(Rect::from_min_size(Pos2::new(r.left(), r.bottom() + 4.0), Vec2::new(r.width(), 2.0)), 1.0, rgb(self.accent));
                }
                if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                    self.show_lyrics = lyr;
                }
                x = r.right() + 22.0;
            }
            if self.show_lyrics {
                if let Some(t) = &st.track {
                    self.lyrics.want(&t.uri, &t.name, &t.artists, &t.album, t.duration_ms);
                    let state = self.lyrics.state(&t.uri).unwrap_or(lyrics::LyricsState::Loading);
                    let lr = Rect::from_min_max(Pos2::new(q.left() + 18.0, q.top() + 64.0), Pos2::new(q.right() - 18.0, q.bottom() - 18.0));
                    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(lr));
                    child.set_clip_rect(lr);
                    if let Some(ms) = lyrics::draw(&mut child, lr, &state, st.position_ms(), self.accent) {
                        self.engine.cmd_with("seek", json!({"position_ms": ms.round()}));
                        let mut s = self.engine.state.lock().unwrap();
                        s.pos_ms = ms.round();
                        s.pos_ts = soloist::now_ms();
                    }
                } else {
                    ui.painter().text(q.center(), Align2::CENTER_CENTER, "Çalan şarkı yok", f_reg(14.0), dim());
                }
                return;
            }
            let p = ui.painter();
            if !st.context.is_empty() {
                let g = wrapped(ui, &format!("Çalınan yer: {}", st.context), f_reg(13.0), dim(), q.width() - 52.0, 1);
                ui.painter().galley(Pos2::new(q.left() + 26.0, q.top() + 52.0), g, WHITE);
            }
            let mut yy = q.top() + 90.0;
            if st.upcoming.is_empty() {
                ui.painter().text(Pos2::new(q.left() + 26.0, yy), Align2::LEFT_TOP, "Sırada şarkı yok", f_reg(14.0), dim());
            }
            let mut jump: Option<usize> = None;
            for (qi, it) in st.upcoming.iter().enumerate() {
                if yy + 48.0 > q.bottom() - 16.0 {
                    break;
                }
                let hit = Rect::from_min_max(Pos2::new(q.left() + 10.0, yy - 4.0), Pos2::new(q.right() - 10.0, yy + 50.0));
                let hresp = ui.interact(hit, ui.make_persistent_id(("q-row", qi)), Sense::click());
                if hresp.hovered() {
                    ui.painter().rect_filled(hit, 10.0, Color32::from_white_alpha(18));
                }
                if hresp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                    jump = Some(qi);
                }
                let art = Rect::from_min_size(Pos2::new(q.left() + 22.0, yy), Vec2::splat(44.0));
                // undecorated queue entries: fill in from the Web API
                let meta = if it.name.is_empty() || it.row.as_ref().is_none_or(|r| r.image.is_empty()) {
                    let u = if it.uri.is_empty() { it.row.as_ref().map(|r| r.uri.clone()).unwrap_or_default() } else { it.uri.clone() };
                    self.api.track_meta(&u)
                } else {
                    None
                };
                let (name, artists) = match &meta {
                    Some(m) if it.name.is_empty() => (m.name.clone(), m.artist_names()),
                    _ => (it.name.clone(), it.artists.clone()),
                };
                match it.row.as_ref().map(|r| r.image.clone()).filter(|u| !u.is_empty()).or_else(|| meta.as_ref().map(|m| m.image.clone()).filter(|u| !u.is_empty())) {
                    Some(u) => self.img(ui, &u, 96, art, 7.0),
                    None => {
                        ui.painter().rect_filled(art, 7.0, Color32::from_white_alpha(16));
                        ui.painter().text(art.center(), Align2::CENTER_CENTER, I_MUSIC, f_icon(14.0), faint());
                    }
                }
                let tx = art.right() + 12.0;
                let tw = q.right() - 22.0 - tx;
                let g = wrapped(ui, if name.is_empty() { "Yükleniyor…" } else { &name }, f_semi(14.5), if name.is_empty() { faint() } else { WHITE }, tw, 1);
                ui.painter().galley(Pos2::new(tx, yy + 3.0), g, WHITE);
                let g = wrapped(ui, &artists, f_reg(12.5), dim(), tw, 1);
                ui.painter().galley(Pos2::new(tx, yy + 24.0), g, WHITE);
                if it.source == "queue" {
                    ui.painter().circle_filled(Pos2::new(q.left() + 13.0, art.center().y), 3.0, rgb(self.accent));
                }
                yy += 56.0;
            }
            if let Some(qi) = jump {
                // context items: start the context at that track (keeps the rest of the list);
                // queue items: skip forward to it
                let it = &st.upcoming[qi];
                let uri = it.row.as_ref().map(|r| r.uri.clone()).filter(|u| !u.is_empty()).unwrap_or_else(|| it.uri.clone());
                // Spotify only accepts a start offset for album and playlist contexts;
                // anything else (artist, collection, station, ad-hoc list) answers
                // "400 Invalid context uri", so skip forward instead.
                let offset_ok = st.context_uri.starts_with("spotify:album:") || st.context_uri.starts_with("spotify:playlist:");
                if it.source != "queue" && offset_ok && !uri.is_empty() {
                    self.acts.push(Act::PlayCtx(st.context_uri.clone(), Some(uri)));
                } else {
                    for _ in 0..=qi {
                        self.engine.cmd("skip_next");
                    }
                }
            }
        }
    }
}
