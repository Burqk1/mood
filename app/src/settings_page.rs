//! Settings page: everything persistent lives here; the ⋯ menu keeps only
//! quick actions.

use crate::menus::PA;
use crate::*;
use eframe::egui::{self, Align2, Color32, Pos2, Rect, Sense, Vec2};

const W: f32 = 760.0;

fn section(ui: &mut egui::Ui, title: &str) {
    ui.add_space(26.0);
    let g = kicker(ui, title, 10.5, faint());
    let (r, _) = ui.allocate_exact_size(Vec2::new(W.min(ui.available_width()), g.size().y + 10.0), Sense::hover());
    ui.painter().galley(r.min, g, WHITE);
}

/// A full-width row with label, hint and a trailing control area.
/// Returns (row rect, response for the whole row).
fn row(ui: &mut egui::Ui, id: &str, label: &str, hint: &str) -> (Rect, egui::Response) {
    let w = W.min(ui.available_width());
    let h = if hint.is_empty() { 50.0 } else { 62.0 };
    let (r, resp) = ui.allocate_exact_size(Vec2::new(w, h), Sense::click());
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    let _ = id;
    if resp.hovered() {
        ui.painter().rect_filled(r, 12.0, Color32::from_white_alpha(10));
    }
    let tw = w - 200.0;
    let g = wrapped(ui, label, f_semi(15.0), WHITE, tw, 1);
    let ty = if hint.is_empty() { r.center().y - g.size().y / 2.0 } else { r.top() + 11.0 };
    ui.painter().galley(Pos2::new(r.left() + 14.0, ty), g, WHITE);
    if !hint.is_empty() {
        let g = wrapped(ui, hint, f_reg(12.5), dim(), tw, 1);
        ui.painter().galley(Pos2::new(r.left() + 14.0, r.top() + 34.0), g, WHITE);
    }
    ui.painter().line_segment([Pos2::new(r.left() + 14.0, r.bottom()), Pos2::new(r.right() - 14.0, r.bottom())], egui::Stroke::new(1.0, Color32::from_white_alpha(14)));
    (r, resp)
}

/// iOS-style switch at the right edge of `r`.
fn switch(ui: &egui::Ui, r: Rect, on: bool, accent: Color32, id: &str) {
    let t = ui.ctx().animate_bool_with_time(egui::Id::new(("sw", id)), on, 0.16);
    let track = Rect::from_center_size(Pos2::new(r.right() - 40.0, r.center().y), Vec2::new(46.0, 26.0));
    let off = Color32::from_white_alpha(70);
    let col = Color32::from_rgba_unmultiplied(
        (off.r() as f32 + (accent.r() as f32 - off.r() as f32) * t) as u8,
        (off.g() as f32 + (accent.g() as f32 - off.g() as f32) * t) as u8,
        (off.b() as f32 + (accent.b() as f32 - off.b() as f32) * t) as u8,
        (off.a() as f32 + (255.0 - off.a() as f32) * t) as u8,
    );
    ui.painter().rect_filled(track, 13.0, col);
    ui.painter().rect_stroke(track, 13.0, egui::Stroke::new(1.0, Color32::from_white_alpha((40.0 * (1.0 - t)) as u8)), egui::StrokeKind::Inside);
    let x = track.left() + 13.0 + (track.width() - 26.0) * t;
    ui.painter().circle_filled(Pos2::new(x, track.center().y + 1.0), 11.0, Color32::from_black_alpha(50));
    ui.painter().circle_filled(Pos2::new(x, track.center().y), 10.5, WHITE);
}

fn trailing(ui: &egui::Ui, r: Rect, text: &str) {
    ui.painter().text(Pos2::new(r.right() - 16.0, r.center().y), Align2::RIGHT_CENTER, format!("{text}  ›"), f_reg(13.5), dim());
}

fn trailing_plain(ui: &egui::Ui, r: Rect, text: &str, col: Color32) {
    ui.painter().text(Pos2::new(r.right() - 16.0, r.center().y), Align2::RIGHT_CENTER, text, f_reg(13.5), col);
}

/// A row that only shows information (no hover, no click).
fn info_row(ui: &mut egui::Ui, label: &str, hint: &str) -> Rect {
    let w = W.min(ui.available_width());
    let h = if hint.is_empty() { 50.0 } else { 62.0 };
    let (r, _) = ui.allocate_exact_size(Vec2::new(w, h), Sense::hover());
    let g = wrapped(ui, label, f_semi(15.0), WHITE, w - 200.0, 1);
    let ty = if hint.is_empty() { r.center().y - g.size().y / 2.0 } else { r.top() + 11.0 };
    ui.painter().galley(Pos2::new(r.left() + 14.0, ty), g, WHITE);
    if !hint.is_empty() {
        let g = wrapped(ui, hint, f_reg(12.5), dim(), w - 28.0, 1);
        ui.painter().galley(Pos2::new(r.left() + 14.0, r.top() + 34.0), g, WHITE);
    }
    ui.painter().line_segment([Pos2::new(r.left() + 14.0, r.bottom()), Pos2::new(r.right() - 14.0, r.bottom())], egui::Stroke::new(1.0, Color32::from_white_alpha(14)));
    r
}

/// Clipboard text (Win32). eframe is built without clipboard support, so
/// this also feeds Ctrl+V into text fields (see `App::raw_input_hook`).
pub(crate) fn clipboard_text() -> Option<String> {
    use windows_sys::Win32::System::DataExchange::{CloseClipboard, GetClipboardData, OpenClipboard};
    use windows_sys::Win32::System::Memory::{GlobalLock, GlobalUnlock};
    unsafe {
        if OpenClipboard(std::ptr::null_mut()) == 0 {
            return None;
        }
        let h = GetClipboardData(13); // CF_UNICODETEXT
        let mut out = None;
        if !h.is_null() {
            let p = GlobalLock(h as _) as *const u16;
            if !p.is_null() {
                let mut n = 0usize;
                while n < 512 && *p.add(n) != 0 {
                    n += 1;
                }
                out = Some(String::from_utf16_lossy(std::slice::from_raw_parts(p, n)));
                GlobalUnlock(h as _);
            }
        }
        CloseClipboard();
        out
    }
}

type TestSlot = std::sync::Arc<std::sync::Mutex<Option<Option<Result<(), String>>>>>;

/// UI state of the YouTube key row, kept in egui's temp memory (never saved).
#[derive(Clone, Default)]
struct YtKeyUi {
    draft: String,
    editing: bool,
    /// None = not tested; Some(None) = running; Some(Some(result)) = done
    test: TestSlot,
    msg: String,
    /// last time the clipboard was checked for a key
    last_peek: f64,
    /// the clipboard key was taken once; don't put it back after the user clears it
    peeked: bool,
}

/// UI state of the Last.fm key row (egui temp memory, never saved).
#[derive(Clone, Default)]
struct LfmKeyUi {
    draft: String,
    editing: bool,
    test: TestSlot,
    msg: String,
}

impl App {
    /// Last.fm in KAYNAKLAR: one API key is enough for genre and similar-song
    /// mixes (no secret, no browser step). Scrobbling stays an optional
    /// second step on the Kurulum page.
    fn lastfm_rows(&mut self, ui: &mut egui::Ui, accent: Color32) {
        let id = egui::Id::new("lfm-key-ui");
        let mut k: LfmKeyUi = ui.data_mut(|d| d.get_temp::<LfmKeyUi>(id)).unwrap_or_default();
        let has_key = self.lastfm.api_key().is_some();
        let editing = k.editing || !has_key;
        let test = k.test.lock().unwrap().clone();
        let hint = match &test {
            Some(None) => "Deneniyor…".to_string(),
            Some(Some(Ok(()))) => "Anahtar çalışıyor · türe göre karışımlar açık".to_string(),
            Some(Some(Err(e))) => e.clone(),
            None if !k.msg.is_empty() => k.msg.clone(),
            None if has_key && !editing => "Türe göre ve benzer şarkı karışımları açık".to_string(),
            None => "Türe göre karışımlar için ücretsiz bir API anahtarı yeter".to_string(),
        };
        let r = info_row(ui, "Last.fm", &hint);
        if matches!(test, Some(Some(Ok(())))) {
            let hw = wrapped(ui, &hint, f_reg(12.5), dim(), 400.0, 1).size().x;
            ui.painter().text(Pos2::new(r.left() + 14.0 + hw + 10.0, r.top() + 41.0), Align2::LEFT_CENTER, crate::menus::I_CHECK, f_icon(11.0), accent);
        }
        let by = r.top() + 4.0;
        let mut run_test: Option<String> = None;
        if !editing {
            let b3 = Rect::from_min_size(Pos2::new(r.right() - 14.0 - 84.0, by), Vec2::new(84.0, 30.0));
            let b2 = Rect::from_min_size(Pos2::new(b3.left() - 8.0 - 110.0, by), Vec2::new(110.0, 30.0));
            let b1 = Rect::from_min_size(Pos2::new(b2.left() - 8.0 - 88.0, by), Vec2::new(88.0, 30.0));
            ui.painter().text(Pos2::new(b1.left() - 12.0, b1.center().y), Align2::RIGHT_CENTER, "••••••••", f_mono(13.0), dim());
            if pill_btn(ui, "lfm-test", b1, crate::menus::I_REFRESH, "Dene", None) && !matches!(test, Some(None)) {
                run_test = self.lastfm.api_key();
            }
            if pill_btn(ui, "lfm-edit", b2, crate::menus::I_EDIT, "Değiştir", None) {
                k = LfmKeyUi { editing: true, ..Default::default() };
            }
            if pill_btn(ui, "lfm-del", b3, crate::menus::I_DELETE, "Sil", None) {
                // (also ends scrobbling: the login belongs to this key)
                self.lastfm.set_api_key("");
                k = LfmKeyUi { msg: "Anahtar silindi".into(), ..Default::default() };
            }
        } else {
            let b2 = Rect::from_min_size(Pos2::new(r.right() - 14.0 - 96.0, by), Vec2::new(96.0, 30.0));
            let b1 = Rect::from_min_size(Pos2::new(b2.left() - 8.0 - 128.0, by), Vec2::new(128.0, 30.0));
            let field = Rect::from_min_max(Pos2::new(b1.left() - 8.0 - 230.0, by), Pos2::new(b1.left() - 8.0, by + 30.0));
            ui.painter().rect_filled(field, 16.0, Color32::from_white_alpha(24));
            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(field.shrink2(Vec2::new(14.0, 6.0))));
            let resp = child.add(egui::TextEdit::singleline(&mut k.draft).hint_text("API key (Ctrl+V)").password(true).font(f_mono(13.0)).frame(egui::Frame::NONE).desired_width(f32::INFINITY));
            let enter = resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if pill_btn(ui, "lfm-get", b1, crate::menus::I_LINK, "Anahtar al ↗", None) {
                crate::webapi::open_browser("https://www.last.fm/api/account/create");
                k.msg = "Last.fm'de giriş yap, formu doldur, “API key”i kopyalayıp buraya yapıştır".into();
            }
            if pill_btn(ui, "lfm-save", b2, crate::menus::I_CHECK, "Kaydet", Some(accent)) || enter {
                let d = k.draft.trim().to_string();
                if d.is_empty() {
                    k.msg = "Önce anahtarı yapıştır".into();
                } else if !crate::lastfm::looks_like_key(&d) {
                    k.msg = "Last.fm API anahtarı 32 karakterlik bir kod olur (“Shared secret” değil)".into();
                } else {
                    self.lastfm.set_api_key(&d);
                    k = LfmKeyUi::default();
                    // saved: check it right away (one cheap read call)
                    run_test = Some(d);
                }
            }
        }
        if let Some(key) = run_test {
            let slot = k.test.clone();
            *slot.lock().unwrap() = Some(None);
            let ctx = ui.ctx().clone();
            std::thread::spawn(move || {
                let res = crate::lastfm::test_key(&key);
                *slot.lock().unwrap() = Some(Some(res));
                ctx.request_repaint();
            });
        }
        ui.data_mut(|d| d.insert_temp(id, k));

        // step two, optional: scrobbling (needs the shared secret + a browser login)
        if self.lastfm.api_key().is_some() {
            let (txt, hint) = match self.lastfm.status() {
                crate::lastfm::LfmStatus::Connected(u) => (format!("Bağlı: {u}"), "Dinlediklerin Last.fm profiline işleniyor".to_string()),
                crate::lastfm::LfmStatus::Off if self.lastfm.has_session() => ("Duraklatıldı".into(), "Dinlediklerin şu an işlenmiyor".to_string()),
                crate::lastfm::LfmStatus::Authorizing => ("Onay bekleniyor".into(), "Tarayıcıda Last.fm iznini onayla".to_string()),
                crate::lastfm::LfmStatus::Error(e) => ("Hata".into(), e),
                _ => ("Kur".into(), "İsteğe bağlı · shared secret ve tarayıcıda bir onay gerekir".to_string()),
            };
            let (r, resp) = row(ui, "lfm-scrobble", "Dinlediklerini Last.fm'e işle", &hint);
            trailing(ui, r, &txt);
            if resp.clicked() {
                self.acts.push(Act::Go(View::Setup));
            }
        }
    }

    fn sources_section(&mut self, ui: &mut egui::Ui, st: &soloist::State, accent: Color32) {
        section(ui, "KAYNAKLAR");
        // Spotify: status only
        let r = info_row(ui, "Spotify", if st.connected { "Soloist ile çalar" } else { "Soloist'e bağlanılamıyor" });
        let (txt, col) = if st.logged_in { ("Bağlı", accent) } else { ("Bağlı değil", dim()) };
        let tw = wrapped(ui, txt, f_reg(13.5), col, 200.0, 1).size().x;
        ui.painter().circle_filled(Pos2::new(r.right() - 28.0 - tw, r.center().y), 3.5, col);
        trailing_plain(ui, r, txt, col);

        // YouTube on/off
        let (r, resp) = row(ui, "yt-on", "YouTube", "Arama YouTube Data API ile yapılır, şarkılar resmi YouTube oynatıcısında çalar");
        switch(ui, r, self.settings.youtube_enabled, accent, "yt-on");
        if resp.clicked() {
            self.settings.youtube_enabled = !self.settings.youtube_enabled;
            self.settings.save();
        }
        if !self.settings.youtube_enabled {
            return;
        }

        let id = egui::Id::new("yt-key-ui");
        let mut k: YtKeyUi = ui.data_mut(|d| d.get_temp::<YtKeyUi>(id)).unwrap_or_default();
        let has_key = !self.settings.youtube_key.is_empty();
        let editing = k.editing || !has_key;
        let test = k.test.lock().unwrap().clone();
        let hint = match &test {
            Some(None) => "Deneniyor…".to_string(),
            Some(Some(Ok(()))) => "Anahtar çalışıyor".to_string(),
            Some(Some(Err(e))) => e.clone(),
            None if !k.msg.is_empty() => k.msg.clone(),
            None if has_key && !editing => {
                let used = crate::youtube::quota_used();
                format!("Bugün {used} / {} birim kullanıldı · yaklaşık {} arama kaldı", crate::youtube::DAILY_QUOTA, crate::youtube::searches_left())
            }
            None => "Google Cloud Console'da YouTube Data API v3 için bir anahtar oluştur".to_string(),
        };
        let r = info_row(ui, "YouTube API anahtarı", &hint);
        if matches!(test, Some(Some(Ok(())))) {
            let hw = wrapped(ui, &hint, f_reg(12.5), dim(), 400.0, 1).size().x;
            ui.painter().text(Pos2::new(r.left() + 14.0 + hw + 10.0, r.top() + 41.0), Align2::LEFT_CENTER, crate::menus::I_CHECK, f_icon(11.0), accent);
        }
        let by = r.top() + 4.0;
        if !editing {
            // saved: the key itself is never shown again
            let b3 = Rect::from_min_size(Pos2::new(r.right() - 14.0 - 84.0, by), Vec2::new(84.0, 30.0));
            let b2 = Rect::from_min_size(Pos2::new(b3.left() - 8.0 - 110.0, by), Vec2::new(110.0, 30.0));
            let b1 = Rect::from_min_size(Pos2::new(b2.left() - 8.0 - 88.0, by), Vec2::new(88.0, 30.0));
            ui.painter().text(Pos2::new(b1.left() - 12.0, b1.center().y), Align2::RIGHT_CENTER, "••••••••", f_mono(13.0), dim());
            if pill_btn(ui, "yt-test", b1, crate::menus::I_REFRESH, "Dene", None) && !matches!(test, Some(None)) {
                let slot = k.test.clone();
                *slot.lock().unwrap() = Some(None);
                let key = self.settings.youtube_key.clone();
                let ctx = ui.ctx().clone();
                std::thread::spawn(move || {
                    let res = crate::youtube::test_key(&key);
                    *slot.lock().unwrap() = Some(Some(res));
                    ctx.request_repaint();
                });
            }
            if pill_btn(ui, "yt-edit", b2, crate::menus::I_EDIT, "Değiştir", None) {
                k = YtKeyUi { editing: true, ..Default::default() };
            }
            if pill_btn(ui, "yt-del", b3, crate::menus::I_DELETE, "Sil", None) {
                self.settings.youtube_key.clear();
                self.settings.save();
                k = YtKeyUi { msg: "Anahtar silindi".into(), ..Default::default() };
            }
        } else {
            let b2 = Rect::from_min_size(Pos2::new(r.right() - 14.0 - 96.0, by), Vec2::new(96.0, 30.0));
            let b1 = Rect::from_min_size(Pos2::new(b2.left() - 8.0 - 110.0, by), Vec2::new(110.0, 30.0));
            let field = Rect::from_min_max(Pos2::new(b1.left() - 8.0 - 230.0, by), Pos2::new(b1.left() - 8.0, by + 30.0));
            ui.painter().rect_filled(field, 16.0, Color32::from_white_alpha(24));
            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(field.shrink2(Vec2::new(14.0, 6.0))));
            child.add(egui::TextEdit::singleline(&mut k.draft).hint_text("AIza…").password(true).font(f_mono(13.0)).frame(egui::Frame::NONE).desired_width(f32::INFINITY));
            // A copied Google key is picked up on its own (checked once a second).
            let now = ui.input(|i| i.time);
            let auto = !k.peeked && k.draft.is_empty() && now - k.last_peek > 1.0;
            if auto {
                k.last_peek = now;
                ui.ctx().request_repaint_after(std::time::Duration::from_secs(1));
            }
            if auto {
                if let Some(t) = clipboard_text().map(|t| t.trim().to_string()).filter(|t| crate::youtube::looks_like_key(t)) {
                    k.draft = t;
                    k.peeked = true;
                    k.msg = "Anahtar panodan alındı, “Kaydet”e bas".into();
                }
            }
            if pill_btn(ui, "yt-paste", b1, "\u{E77F}", "Yapıştır", None) {
                match clipboard_text().map(|t| t.trim().to_string()).filter(|t| !t.is_empty()) {
                    Some(t) => {
                        k.draft = t;
                        k.msg.clear();
                    }
                    None => k.msg = "Panoda metin yok".into(),
                }
            }
            if pill_btn(ui, "yt-save", b2, crate::menus::I_CHECK, "Kaydet", Some(accent)) {
                let d = k.draft.trim().to_string();
                if d.is_empty() {
                    k.msg = "Önce anahtarı yapıştır".into();
                } else {
                    let odd = !crate::youtube::looks_like_key(&d);
                    self.settings.youtube_key = d;
                    self.settings.save();
                    let msg = if odd { "Kaydedildi ama Google anahtarına benzemiyor, “Dene” ile kontrol et" } else { "Kaydedildi, “Dene” ile kontrol edebilirsin" };
                    k = YtKeyUi { msg: msg.into(), ..Default::default() };
                }
            }
        }
        ui.data_mut(|d| d.insert_temp(id, k));

        let (r, resp) = row(ui, "yt-prefer-sp", "Mümkünse Spotify'dan çal", "YouTube'dan seçilen şarkı Spotify'da da varsa oradan çalar");
        switch(ui, r, self.settings.yt_prefer_spotify, accent, "yt-prefer-sp");
        if resp.clicked() {
            self.settings.yt_prefer_spotify = !self.settings.yt_prefer_spotify;
            self.settings.save();
        }
    }
}

impl App {
    pub(crate) fn settings_page(&mut self, ui: &mut egui::Ui, st: &soloist::State) {
        if !self.out_loaded {
            self.out_loaded = true;
            self.out_devices = crate::audio::devices();
        }
        let accent = rgb(self.accent);
        let mut acts: Vec<PA> = Vec::new();
        egui::ScrollArea::vertical().id_salt("settings").auto_shrink([false, false]).show(ui, |ui| {
            ui.label(egui::RichText::new("Ayarlar").font(f_serif(42.0)).color(WHITE));

            // ---------------------------------------------------------- sources
            self.sources_section(ui, st, accent);
            self.lastfm_rows(ui, accent);

            // ---------------------------------------------------------- look
            section(ui, "GÖRÜNÜM");
            let auto = self.settings.accent.is_none();
            let (r, resp) = row(ui, "acc-auto", "Rengi kapak fotoğrafından al", "Şarkı değişince uygulamanın rengi de değişir");
            switch(ui, r, auto, accent, "acc-auto");
            if resp.clicked() {
                acts.push(if auto { PA::AccentPin } else { PA::AccentAuto });
            }
            // profiles as chips + actions
            let w = W.min(ui.available_width());
            let (r, _) = ui.allocate_exact_size(Vec2::new(w, 58.0), Sense::hover());
            let mut x = r.left() + 14.0;
            let cy = r.center().y;
            for (i, (name, c)) in self.settings.profiles.iter().enumerate() {
                let g = wrapped(ui, name, f_semi(13.0), WHITE, 140.0, 1);
                let cw = 34.0 + g.size().x + 14.0;
                if x + cw > r.right() - 150.0 {
                    break;
                }
                let chip = Rect::from_min_size(Pos2::new(x, cy - 17.0), Vec2::new(cw, 34.0));
                let resp = ui.interact(chip, egui::Id::new(("set-prof", i)), Sense::click());
                let on = self.settings.accent.is_some_and(|a| (0..3).all(|k| (a[k] - c[k]).abs() < 0.01));
                ui.painter().rect_filled(chip, 17.0, Color32::from_white_alpha(if on { 40 } else if resp.hovered() { 28 } else { 16 }));
                if on {
                    ui.painter().rect_stroke(chip, 17.0, egui::Stroke::new(1.0, Color32::from_white_alpha(130)), egui::StrokeKind::Inside);
                }
                ui.painter().circle_filled(Pos2::new(chip.left() + 18.0, cy), 7.5, rgb(*c));
                ui.painter().galley(Pos2::new(chip.left() + 32.0, cy - g.size().y / 2.0), g, WHITE);
                if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                    acts.push(PA::Profile(*c));
                }
                x += cw + 8.0;
            }
            if self.settings.profiles.is_empty() {
                ui.painter().text(Pos2::new(x, cy), Align2::LEFT_CENTER, "Kayıtlı renk profili yok", f_reg(13.5), faint());
            }
            let pick = Rect::from_min_size(Pos2::new(r.right() - 150.0, cy - 18.0), Vec2::new(136.0, 36.0));
            if pill_btn(ui, "set-pick", pick, crate::menus::I_EDIT, "Renk seç…", None) {
                acts.push(PA::AccentPick);
            }
            let (r, resp) = row(ui, "viz", "Görselleştirici", "Windows ses çıkışından gerçek spektrum ve seviye göstergesi");
            switch(ui, r, self.settings.visualizer, accent, "viz");
            if resp.clicked() {
                acts.push(PA::Visualizer);
            }

            // ---------------------------------------------------------- playback
            section(ui, "ÇALMA");
            let (r, resp) = row(ui, "fade", "Yumuşak geçiş", "Şarkı sonu kısılarak biter, boşluk beklenmeden yenisi alçaktan yükselerek başlar");
            switch(ui, r, self.settings.fade, accent, "fade");
            if resp.clicked() {
                acts.push(PA::Fade);
            }
            if self.settings.fade {
                let w = W.min(ui.available_width());
                let (r, _) = ui.allocate_exact_size(Vec2::new(w, 50.0), Sense::hover());
                ui.painter().text(Pos2::new(r.left() + 14.0, r.center().y), Align2::LEFT_CENTER, "Geçiş süresi", f_semi(14.5), WHITE);
                let sr = Rect::from_min_max(Pos2::new(r.right() - 300.0, r.top() + 12.0), Pos2::new(r.right() - 70.0, r.bottom() - 12.0));
                let mut child = ui.new_child(egui::UiBuilder::new().max_rect(sr));
                child.spacing_mut().slider_width = sr.width();
                let mut v = self.settings.xfade;
                if child.add(egui::Slider::new(&mut v, 1.0..=12.0).step_by(0.5).show_value(false)).changed() {
                    self.settings.xfade = v;
                    self.settings.save();
                }
                ui.painter().text(Pos2::new(r.right() - 16.0, r.center().y), Align2::RIGHT_CENTER, format!("{:.1} sn", self.settings.xfade), f_mono(13.0), dim());
            }
            let gain = self.dj.current_gain_db();
            let (r, resp) = row(ui, "level", "Ses dengeleme", &format!("Şarkılar arası ses yüksekliği eşitlenir · şu an {gain:+.1} dB"));
            switch(ui, r, self.settings.level, accent, "level");
            if resp.clicked() {
                acts.push(PA::Level);
            }
            let (r, resp) = row(ui, "analyze", "Tempo ve enerji öğrenme", &format!("Dinlediğin şarkıları ölçer, karışımları akıcı sıralar · {} şarkı öğrenildi", self.dj.known_tracks()));
            switch(ui, r, self.settings.analyze, accent, "analyze");
            if resp.clicked() {
                acts.push(PA::Analyze);
            }
            let (r, resp) = row(ui, "endless", "Sonsuz çalma", "Sıra bitince benzer şarkılarla devam eder");
            switch(ui, r, self.mixes.endless(), accent, "endless");
            if resp.clicked() {
                acts.push(PA::Endless);
            }
            let (r, resp) = row(ui, "bp", "Kayıpsız ses seviyesi", "Soloist %100'de kalır, sesi Windows ayarlar (sayısal kayıp olmaz)");
            switch(ui, r, self.settings.bitperfect, accent, "bp");
            if resp.clicked() {
                acts.push(PA::BitPerfect);
            }
            let cur = self.settings.audio_device.clone();
            let cur_name = cur.as_ref().and_then(|id| self.out_devices.iter().find(|d| &d.id == id).map(|d| d.name.clone())).unwrap_or_else(|| "Windows varsayılanı".into());
            let (r, resp) = row(ui, "out", "Ses çıkışı", &format!("Şu an: {cur_name}"));
            trailing(ui, r, if self.out_open { "Gizle" } else { "Değiştir" });
            if resp.clicked() {
                self.out_open = !self.out_open;
                if self.out_open {
                    self.out_devices = crate::audio::devices();
                }
            }
            if self.out_open {
                let mut list: Vec<(Option<String>, String)> = vec![(None, "Windows varsayılanı".into())];
                list.extend(self.out_devices.iter().map(|d| (Some(d.id.clone()), d.name.clone())));
                for (i, (id, name)) in list.into_iter().enumerate() {
                    let w = W.min(ui.available_width());
                    let (r, resp) = ui.allocate_exact_size(Vec2::new(w, 40.0), Sense::click());
                    let on = id == cur;
                    if resp.hovered() {
                        ui.painter().rect_filled(r.shrink2(Vec2::new(24.0, 2.0)), 10.0, Color32::from_white_alpha(14));
                    }
                    ui.painter().text(Pos2::new(r.left() + 46.0, r.center().y), Align2::CENTER_CENTER, I_VOLUME, f_icon(13.0), if on { accent } else { dim() });
                    ui.painter().text(Pos2::new(r.left() + 66.0, r.center().y), Align2::LEFT_CENTER, &name, f_semi(14.0), if on { accent } else { WHITE });
                    if on {
                        ui.painter().text(Pos2::new(r.right() - 40.0, r.center().y), Align2::CENTER_CENTER, crate::menus::I_CHECK, f_icon(12.0), accent);
                    }
                    let _ = i;
                    if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() && !on {
                        acts.push(PA::Out(id));
                    }
                }
            }

            // ---------------------------------------------------------- app
            section(ui, "UYGULAMA");
            let (r, resp) = row(ui, "tray", "Kapatınca tepside çalmaya devam et", "Pencere kapanır, müzik ve tepsi simgesi kalır");
            switch(ui, r, self.settings.close_to_tray, accent, "tray");
            if resp.clicked() {
                acts.push(PA::TrayClose);
            }
            let auto_on = crate::tray::autostart_enabled();
            let (r, resp) = row(ui, "auto", "Windows ile başlat", "Açılışta tepside sessizce başlar");
            switch(ui, r, auto_on, accent, "auto");
            if resp.clicked() {
                acts.push(PA::Autostart);
            }

            // ---------------------------------------------------------- accounts
            section(ui, "BAĞLANTILAR");
            let dc = if !self.discord.enabled() {
                "Kurulmadı"
            } else if self.discord.connected() {
                "Bağlı"
            } else {
                "Discord kapalı"
            };
            let (r, resp) = row(ui, "dc", "Discord “Dinliyor” durumu", "");
            trailing(ui, r, dc);
            if resp.clicked() {
                acts.push(PA::Discord);
            }
            // (Last.fm is under KAYNAKLAR)
            let (r, resp) = row(ui, "setup", "Soloist, API anahtarı ve Spotify hesabı", if st.connected { "Soloist çalışıyor" } else { "Soloist'e bağlanılamıyor" });
            trailing(ui, r, "Kurulum");
            if resp.clicked() {
                acts.push(PA::Go(View::Setup));
            }

            // ---------------------------------------------------------- about
            section(ui, "HAKKINDA");
            let (r, resp) = row(ui, "about", &format!("Mood {}", env!("CARGO_PKG_VERSION")), "github.com/Burqk1/mood");
            trailing(ui, r, "GitHub");
            if resp.clicked() {
                crate::webapi::open_browser("https://github.com/Burqk1/mood/releases");
            }
            ui.add_space(40.0);
        });
        for a in acts {
            self.run_pa(a, st);
        }
    }
}
