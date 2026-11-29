//! First-run / settings page: Soloist (downloaded by the user from Spotify's
//! official page, never bundled), its API key, Connect pairing and the Web
//! API login (with an optional own Client ID).

use crate::*;
use eframe::egui::{self, Align2, Color32, Pos2, Rect, Sense, Vec2};

const DEV_DASHBOARD: &str = "https://developer.spotify.com/dashboard";

fn button(ui: &mut egui::Ui, id: &str, rect: Rect, label: &str, primary: bool, enabled: bool) -> bool {
    let resp = ui.interact(rect, ui.make_persistent_id(("setup-btn", id)), Sense::click());
    let (bg, fg) = if !enabled {
        (Color32::from_white_alpha(12), faint())
    } else if primary {
        (if resp.hovered() { WHITE } else { Color32::from_white_alpha(228) }, Color32::from_rgb(16, 14, 22))
    } else {
        (Color32::from_white_alpha(if resp.hovered() { 44 } else { 26 }), WHITE)
    };
    ui.painter().rect_filled(rect, rect.height() / 2.0, bg);
    ui.painter().text(rect.center(), Align2::CENTER_CENTER, label, f_semi(13.5), fg);
    enabled && resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked()
}

/// Clipboard text (Win32), used only on this page to pick up a copied spak_ key.
fn clipboard_text() -> Option<String> {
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

fn looks_like_key(s: &str) -> bool {
    let s = s.trim();
    s.starts_with("spak_") && s.len() >= 20 && s.len() <= 200 && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

fn step_head(ui: &mut egui::Ui, n: &str, title: &str, done: bool, accent: Color32) {
    step_head2(ui, n, title, done, false, accent)
}

fn step_head2(ui: &mut egui::Ui, n: &str, title: &str, done: bool, current: bool, accent: Color32) {
    ui.add_space(22.0);
    let (r, _) = ui.allocate_exact_size(Vec2::new(ui.available_width().min(760.0), 34.0), Sense::hover());
    let c = Pos2::new(r.left() + 14.0, r.center().y);
    if done {
        ui.painter().circle_filled(c, 13.0, Color32::from_rgb(70, 190, 110));
        ui.painter().text(c, Align2::CENTER_CENTER, menus::I_CHECK, f_icon(12.0), WHITE);
    } else if current {
        let t = ui.ctx().input(|i| i.time) as f32;
        ui.painter().circle_stroke(c, 16.0 + 2.0 * (t * 3.0).sin().abs(), egui::Stroke::new(1.5, accent.gamma_multiply(0.7)));
        ui.painter().circle_filled(c, 13.0, accent);
        ui.painter().text(c, Align2::CENTER_CENTER, n, f_bold(13.0), Color32::from_rgb(16, 14, 22));
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(50));
    } else {
        ui.painter().circle_filled(c, 13.0, Color32::from_white_alpha(40));
        ui.painter().text(c, Align2::CENTER_CENTER, n, f_bold(13.0), WHITE);
    }
    ui.painter().text(Pos2::new(r.left() + 38.0, r.center().y), Align2::LEFT_CENTER, title, f_serif(24.0), if done || current { WHITE } else { dim() });
}

fn para(ui: &mut egui::Ui, text: &str) {
    let w = ui.available_width().min(760.0) - 38.0;
    let g = wrapped(ui, text, f_reg(14.0), dim(), w, 6);
    let (r, _) = ui.allocate_exact_size(Vec2::new(w + 38.0, g.size().y + 8.0), Sense::hover());
    ui.painter().galley(Pos2::new(r.left() + 38.0, r.top() + 4.0), g, WHITE);
}

impl App {
    pub(crate) fn setup_page(&mut self, ui: &mut egui::Ui, st: &soloist::State) {
        let accent = rgb(self.accent);
        let logged_in = self.api.store.lock().unwrap().logged_in;
        let dev = soloist::device_name().to_string();
        // background helpers: install the zip as soon as it lands in Downloads,
        // and take a copied spak_ key from the clipboard
        if self.setup_tick.elapsed() > std::time::Duration::from_millis(1500) {
            self.setup_tick = std::time::Instant::now();
            if let Some(z) = soloist::find_zip() {
                let mtime = std::fs::metadata(&z).and_then(|m| m.modified()).ok();
                let exe_time = std::fs::metadata(soloist::soloist_path()).and_then(|m| m.modified()).ok();
                let newer = match (mtime, exe_time) {
                    (Some(a), Some(b)) => a > b,
                    (Some(_), None) => true,
                    _ => false,
                };
                if newer && self.setup_zip.as_ref() != Some(&z) {
                    self.setup_zip = Some(z.clone());
                    soloist::restart();
                    self.setup_msg = match soloist::install_zip(&z) {
                        Ok(()) => {
                            self.soloist_ok = true;
                            "Soloist indirildi ve kuruldu.".into()
                        }
                        Err(e) => e,
                    };
                }
            }
            if self.soloist_ok && !st.connected {
                if let Some(t) = clipboard_text().filter(|t| looks_like_key(t)) {
                    let t = t.trim().to_string();
                    if self.setup_clip.as_deref() != Some(t.as_str()) {
                        self.setup_clip = Some(t.clone());
                        self.setup_msg = match soloist::set_api_key(&t) {
                            Ok(()) => {
                                soloist::restart();
                                "Anahtar panodan alındı ve kaydedildi · Soloist başlıyor".into()
                            }
                            Err(e) => e,
                        };
                    }
                }
            }
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(1500));
        }
        let steps_done = [self.soloist_ok, self.soloist_ok && st.connected, st.logged_in || st.is_active, logged_in];
        let current = steps_done.iter().position(|d| !d).unwrap_or(9);
        egui::ScrollArea::vertical().id_salt("setup").auto_shrink([false, false]).show(ui, |ui| {
            ui.label(egui::RichText::new("KURULUM").font(f_mono(11.5)).color(dim()));
            ui.label(egui::RichText::new("Mood'u hazırlayalım").font(f_serif(46.0)).color(WHITE));
            ui.add_space(4.0);
            para(ui, "Mood, sesi Spotify'ın resmi Soloist bileşeniyle çalar ve Spotify Premium gerektirir. Aşağıdaki adımlar bir kez yapılır.");

            // 1 — Soloist
            step_head2(ui, "1", "Ses motoru: Soloist", steps_done[0], current == 0, accent);
            if self.soloist_ok {
                para(ui, &format!("Kurulu: {}", soloist::soloist_path().display()));
            } else {
                para(ui, "Soloist'in lisansı onu başka bir programın içinde dağıtmaya izin vermiyor, bu yüzden Spotify'ın sayfasından bir kez indirmen gerekiyor. Sayfada Windows x86_64 zip dosyasını indir — indirme bitince Mood onu kendisi kurar.");
            }
            let (r, _) = ui.allocate_exact_size(Vec2::new(760.0f32.min(ui.available_width()), 44.0), Sense::hover());
            let b1 = Rect::from_min_size(Pos2::new(r.left() + 38.0, r.top() + 4.0), Vec2::new(200.0, 38.0));
            let b2 = Rect::from_min_size(Pos2::new(b1.right() + 10.0, r.top() + 4.0), Vec2::new(200.0, 38.0));
            if button(ui, "dl", b1, "İndirme sayfasını aç", !self.soloist_ok, true) {
                webapi::open_browser(extras::SOLOIST_DOWNLOADS);
            }
            if button(ui, "inst", b2, if self.soloist_ok { "Güncellemeyi kur" } else { "İndirilenlerden kur" }, false, true) {
                self.setup_msg = match soloist::find_zip() {
                    None => "İndirilenler klasöründe soloist…windows…zip bulunamadı.".into(),
                    Some(z) => {
                        soloist::restart();
                        match soloist::install_zip(&z) {
                            Ok(()) => {
                                self.soloist_ok = true;
                                format!("Soloist kuruldu ({}).", z.file_name().unwrap_or_default().to_string_lossy())
                            }
                            Err(e) => e,
                        }
                    }
                };
            }

            // 2 — API key
            let connected = st.connected;
            step_head2(ui, "2", "Soloist API anahtarı", steps_done[1], current == 1, accent);
            para(ui, "Soloist kişisel bir API anahtarı ister (spak_ ile başlar). Spotify Developer sitesinde Soloist bölümünden bir anahtar oluştur ve kopyala — Mood panodan kendisi alır. İstersen buraya da yapıştırabilirsin.");
            let (r, _) = ui.allocate_exact_size(Vec2::new(760.0f32.min(ui.available_width()), 46.0), Sense::hover());
            let field = Rect::from_min_size(Pos2::new(r.left() + 38.0, r.top() + 4.0), Vec2::new((r.width() - 38.0 - 330.0).max(200.0), 38.0));
            ui.painter().rect_filled(field, 19.0, Color32::from_white_alpha(24));
            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(field.shrink2(Vec2::new(16.0, 10.0))));
            child.add(egui::TextEdit::singleline(&mut self.setup_key).hint_text("spak_…").password(true).font(f_mono(13.5)).frame(egui::Frame::NONE).desired_width(f32::INFINITY));
            let b1 = Rect::from_min_size(Pos2::new(field.right() + 10.0, field.top()), Vec2::new(110.0, 38.0));
            let b2 = Rect::from_min_size(Pos2::new(b1.right() + 10.0, field.top()), Vec2::new(200.0, 38.0));
            let key_ok = self.setup_key.trim().starts_with("spak_");
            if button(ui, "key", b1, "Kaydet", true, self.soloist_ok && key_ok) {
                self.setup_msg = match soloist::set_api_key(&self.setup_key) {
                    Ok(()) => {
                        self.setup_key.clear();
                        soloist::restart();
                        "Anahtar kaydedildi, Soloist yeniden başlatılıyor.".into()
                    }
                    Err(e) => e,
                };
            }
            if button(ui, "dev", b2, "Spotify Developer'ı aç", false, true) {
                webapi::open_browser(DEV_DASHBOARD);
            }

            // 3 — pair
            step_head2(ui, "3", "Bu bilgisayarı seç", steps_done[2], current == 2, accent);
            para(ui, &format!("Telefonundaki Spotify'da cihaz simgesine dokun ve “{dev}” seç (aynı Wi‑Fi ağında olmalısınız). Bir kez seçmen yeterli; sonra her şeyi buradan yönetirsin."));

            // 4 — library
            step_head2(ui, "4", "Spotify kütüphanesi", steps_done[3], current == 3, accent);
            para(ui, "Beğenilenler, çalma listeleri ve arama için Spotify hesabınla bağlan. Uygulama Spotify'ın geliştirici modunda: uygulamanın sahibi seni izinli kullanıcılara eklemeli (Spotify hesabının e‑postasıyla) ya da kendi Client ID'ni girebilirsin. Kendi uygulamanda Redirect URI olarak http://127.0.0.1:8898/callback ekle.");
            let (r, _) = ui.allocate_exact_size(Vec2::new(760.0f32.min(ui.available_width()), 46.0), Sense::hover());
            let b0 = Rect::from_min_size(Pos2::new(r.left() + 38.0, r.top() + 4.0), Vec2::new(190.0, 38.0));
            if button(ui, "login", b0, if logged_in { "Yeniden bağlan" } else { "Spotify ile bağlan" }, !logged_in, true) {
                self.acts.push(Act::Login);
            }
            let field = Rect::from_min_size(Pos2::new(b0.right() + 10.0, b0.top()), Vec2::new((r.right() - b0.right() - 10.0 - 120.0).max(180.0), 38.0));
            ui.painter().rect_filled(field, 19.0, Color32::from_white_alpha(24));
            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(field.shrink2(Vec2::new(16.0, 10.0))));
            child.add(egui::TextEdit::singleline(&mut self.setup_client).hint_text("Kendi Client ID'n (isteğe bağlı)").font(f_mono(13.0)).frame(egui::Frame::NONE).desired_width(f32::INFINITY));
            let b3 = Rect::from_min_size(Pos2::new(field.right() + 10.0, b0.top()), Vec2::new(110.0, 38.0));
            if button(ui, "cid", b3, "Kaydet", false, true) {
                self.setup_msg = if webapi::set_client_id(&self.setup_client) {
                    self.setup_client.clear();
                    "Client ID kaydedildi. Şimdi “Spotify ile bağlan”a bas.".into()
                } else {
                    "Client ID 32 karakterlik bir kod olmalı.".into()
                };
            }

            // 5 — Last.fm (optional)
            let st_l = self.lastfm.status();
            let connected = matches!(st_l, crate::lastfm::LfmStatus::Connected(_));
            step_head(ui, "5", "Last.fm (isteğe bağlı)", connected, accent);
            let line = match &st_l {
                crate::lastfm::LfmStatus::Connected(u) => format!("Bağlı: {u} · dinlediklerin Last.fm'e işleniyor{}", if self.lastfm.enabled() { "" } else { " (duraklatıldı)" }),
                crate::lastfm::LfmStatus::Authorizing => "Tarayıcıda Last.fm iznini onayla…".to_string(),
                crate::lastfm::LfmStatus::Error(e) => format!("Hata: {e}"),
                _ if self.lastfm.api_key().is_some() => "Türe göre karışımlar için kayıtlı anahtarın yeter. Dinlediklerini Last.fm'e de işlemek istersen aynı API hesabının shared secret'ını gir ve tarayıcıda onayla.".to_string(),
                _ => "Türe göre karışımlar için Ayarlar → Kaynaklar'daki API anahtarı yeter. Dinlediklerini Last.fm'e de işlemek istersen last.fm/api/account/create adresinden aldığın API key ve shared secret'ı buraya gir.".to_string(),
            };
            para(ui, &line);
            let (r, _) = ui.allocate_exact_size(Vec2::new(760.0f32.min(ui.available_width()), 46.0), Sense::hover());
            if connected {
                let b = Rect::from_min_size(Pos2::new(r.left() + 38.0, r.top() + 4.0), Vec2::new(170.0, 38.0));
                if button(ui, "lfm-off", b, "Bağlantıyı kes", false, true) {
                    self.lastfm.disconnect();
                }
                let b2 = Rect::from_min_size(Pos2::new(b.right() + 10.0, b.top()), Vec2::new(200.0, 38.0));
                let on = self.lastfm.enabled();
                if button(ui, "lfm-en", b2, if on { "İşlemeyi duraklat" } else { "İşlemeyi sürdür" }, false, true) {
                    self.lastfm.set_enabled(!on);
                }
            } else {
                // the key saved in Settings → Kaynaklar fills in once: only the secret is new
                let pre = egui::Id::new("lfm-key-prefill");
                if !ui.data(|d| d.get_temp::<bool>(pre).unwrap_or(false)) {
                    ui.data_mut(|d| d.insert_temp(pre, true));
                    if self.lfm_key.is_empty() {
                        if let Some(k) = self.lastfm.api_key() {
                            self.lfm_key = k;
                        }
                    }
                }
                let fw = ((r.width() - 38.0 - 130.0 - 20.0) / 2.0).max(150.0);
                let f1 = Rect::from_min_size(Pos2::new(r.left() + 38.0, r.top() + 4.0), Vec2::new(fw, 38.0));
                let f2 = Rect::from_min_size(Pos2::new(f1.right() + 10.0, f1.top()), Vec2::new(fw, 38.0));
                for (f, text, hint) in [(f1, &mut self.lfm_key, "API key"), (f2, &mut self.lfm_secret, "Shared secret")] {
                    ui.painter().rect_filled(f, 19.0, Color32::from_white_alpha(24));
                    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(f.shrink2(Vec2::new(16.0, 10.0))));
                    child.add(egui::TextEdit::singleline(text).hint_text(hint).password(true).font(f_mono(13.0)).frame(egui::Frame::NONE).desired_width(f32::INFINITY));
                }
                let b = Rect::from_min_size(Pos2::new(f2.right() + 10.0, f1.top()), Vec2::new(130.0, 38.0));
                let ok = self.lfm_key.trim().len() == 32 && self.lfm_secret.trim().len() == 32;
                if button(ui, "lfm-go", b, "Bağlan", true, ok) {
                    self.lastfm.connect(self.lfm_key.trim(), self.lfm_secret.trim());
                    self.lfm_secret.clear();
                }
            }

            if !self.setup_msg.is_empty() {
                ui.add_space(14.0);
                let g = wrapped(ui, &self.setup_msg, f_semi(14.0), accent.gamma_multiply(1.2), 720.0, 3);
                let (r, _) = ui.allocate_exact_size(g.size() + Vec2::new(38.0, 6.0), Sense::hover());
                ui.painter().galley(Pos2::new(r.left() + 38.0, r.top()), g, WHITE);
            }
            ui.add_space(26.0);
            if self.soloist_ok {
                let (r, _) = ui.allocate_exact_size(Vec2::new(300.0, 46.0), Sense::hover());
                let b = Rect::from_min_size(Pos2::new(r.left() + 38.0, r.top()), Vec2::new(180.0, 42.0));
                if button(ui, "done", b, "Bitti, müziğe geç", true, true) {
                    self.acts.push(Act::Go(View::Home));
                }
            }
            ui.add_space(30.0);
        });
    }
}
