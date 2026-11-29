//! Extra surfaces: Ctrl+K command palette, mini player, dark title bar,
//! app icon and the Soloist 90-day expiry check.

use crate::webapi::Kind;
use crate::*;
use eframe::egui::{self, Align2, Color32, Key, Pos2, Rect, Sense, Vec2, ViewportCommand};

// ---------------------------------------------------------------- command palette

#[derive(Clone)]
pub enum PalKind {
    Go(View),
    Mini,
    PlayCtx(String),
    PlayTrack(String, String),
    SearchSpotify(String),
}

#[derive(Clone)]
pub struct PalItem {
    pub icon: &'static str,
    pub title: String,
    pub sub: String,
    pub kind: PalKind,
}

#[derive(Default)]
pub struct Palette {
    pub open: bool,
    pub q: String,
    pub sel: usize,
    pub focus: bool,
}

fn lc(s: &str) -> String {
    s.to_lowercase().replace('ı', "i").replace('İ', "i")
}

pub struct MiniAnim {
    pub t0: Instant,
    pub from: Vec2,
    pub to: Vec2,
    pub to_mini: bool,
    pub swapped: bool,
}

impl App {
    pub(crate) fn palette_items(&self) -> Vec<PalItem> {
        let q = lc(self.palette.q.trim());
        let hit = |s: &str| q.is_empty() || lc(s).contains(&q);
        let mut out = Vec::new();
        let cmds: [(&str, &str, PalKind); 5] = [
            (I_HOME, "Ana Sayfa", PalKind::Go(View::Home)),
            (I_LIBRARY, "Kütüphane", PalKind::Go(View::Library(0))),
            (I_HEART, "Beğenilen Şarkılar", PalKind::Go(View::Liked)),
            (I_EXPAND, "Şu an çalıyor", PalKind::Go(View::Now)),
            (I_MINI, "Mini oynatıcı", PalKind::Mini),
        ];
        for (i, t, k) in cmds {
            if hit(t) {
                out.push(PalItem { icon: i, title: t.into(), sub: "Komut".into(), kind: k });
            }
        }
        let store = self.api.store.lock().unwrap();
        if !q.is_empty() {
            for p in store.playlists.iter().filter(|p| hit(&p.name)).take(4) {
                out.push(PalItem { icon: I_LIST, title: p.name.clone(), sub: "Çalma listesi · Enter: çal".into(), kind: PalKind::PlayCtx(p.uri.clone()) });
            }
            let ctx = format!("spotify:user:{}:collection", store.user_id);
            for t in store.liked.iter().filter(|t| hit(&t.name) || hit(&t.artist_names())).take(6) {
                out.push(PalItem { icon: I_MUSIC, title: t.name.clone(), sub: format!("{} · Beğenilen", t.artist_names()), kind: PalKind::PlayTrack(ctx.clone(), t.uri.clone()) });
            }
            out.push(PalItem { icon: I_SEARCH, title: format!("Spotify'da ara: “{}”", self.palette.q.trim()), sub: "Arama sayfasında aç".into(), kind: PalKind::SearchSpotify(self.palette.q.trim().to_string()) });
        }
        out.truncate(9);
        out
    }

    pub(crate) fn palette_rect(&self, rect: Rect, n: usize) -> Rect {
        let w = (rect.width() - 80.0).min(640.0);
        Rect::from_min_size(Pos2::new(rect.center().x - w / 2.0, rect.top() + 90.0), Vec2::new(w, 66.0 + n as f32 * 52.0 + 14.0))
    }

    pub(crate) fn run_palette(&mut self, k: PalKind) {
        self.palette = Palette::default();
        match k {
            PalKind::Go(v) => self.go(v),
            PalKind::Mini => self.set_mini(true),
            PalKind::PlayCtx(c) => self.router.play_context(c, None),
            PalKind::PlayTrack(c, u) => self.router.play_context(c, Some(u)),
            PalKind::SearchSpotify(q) => {
                self.search_text = q;
                self.search_due = Some(Instant::now());
                self.go(View::Search);
            }
        }
    }

    /// The palette lives on egui's Foreground layer: page content (cards,
    /// text) is drawn by egui after the glass shader, so an in-page panel
    /// would be painted over by it. Here the panel covers the page with a
    /// dark frosted surface and keeps the glass rim.
    pub(crate) fn draw_palette(&mut self, ui: &mut egui::Ui, panel: Rect, items: &[PalItem]) {
        let ctx = ui.ctx().clone();
        let screen = ui.max_rect();
        egui::Area::new(egui::Id::new("palette-layer"))
            .order(egui::Order::Foreground)
            .fixed_pos(screen.min)
            .interactable(true)
            .show(&ctx, |ui| {
                ui.set_min_size(screen.size());
                self.draw_palette_inner(ui, screen, panel, items);
            });
    }

    fn draw_palette_inner(&mut self, ui: &mut egui::Ui, screen: Rect, panel: Rect, items: &[PalItem]) {
        let ctx = ui.ctx().clone();
        // dim the page behind
        ui.painter().rect_filled(screen, 0.0, Color32::from_black_alpha(120));
        // frosted surface tinted by the album accent, with a soft shadow and glass rim
        let a = self.accent;
        let tint = crate::panel_tint(a, 245);
        for k in 1..=6 {
            let k = k as f32;
            ui.painter().rect_filled(panel.expand(k * 3.0).translate(Vec2::new(0.0, 8.0)), 24.0 + k * 3.0, Color32::from_black_alpha((26.0 - k * 4.0).max(2.0) as u8));
        }
        ui.painter().rect_filled(panel, 24.0, tint);
        ui.painter().rect_stroke(panel, 24.0, egui::Stroke::new(1.0, Color32::from_white_alpha(38)), egui::StrokeKind::Inside);
        let hl = Rect::from_min_max(panel.min + Vec2::new(22.0, 1.0), Pos2::new(panel.right() - 22.0, panel.top() + 2.0));
        ui.painter().rect_filled(hl, 1.0, Color32::from_white_alpha(60));
        let input = Rect::from_min_max(panel.min + Vec2::new(52.0, 18.0), Pos2::new(panel.right() - 70.0, panel.top() + 48.0));
        ui.painter().text(Pos2::new(panel.left() + 28.0, panel.top() + 33.0), Align2::CENTER_CENTER, I_SEARCH, f_icon(16.0), dim());
        ui.painter().text(Pos2::new(panel.right() - 24.0, panel.top() + 33.0), Align2::RIGHT_CENTER, "Esc", f_semi(12.0), faint());
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(input));
        let resp = child.add(egui::TextEdit::singleline(&mut self.palette.q).hint_text("Ara veya komut yaz…").font(f_reg(18.0)).frame(egui::Frame::NONE).desired_width(f32::INFINITY));
        if !self.palette.focus {
            resp.request_focus();
            self.palette.focus = true;
        }
        if resp.changed() {
            self.palette.sel = 0;
        }
        ui.painter().line_segment([Pos2::new(panel.left() + 16.0, panel.top() + 62.0), Pos2::new(panel.right() - 16.0, panel.top() + 62.0)], egui::Stroke::new(1.0, Color32::from_white_alpha(30)));
        let n = items.len();
        if ctx.input(|i| i.key_pressed(Key::ArrowDown)) && n > 0 {
            self.palette.sel = (self.palette.sel + 1) % n;
        }
        if ctx.input(|i| i.key_pressed(Key::ArrowUp)) && n > 0 {
            self.palette.sel = (self.palette.sel + n - 1) % n;
        }
        let mut run = None;
        if ctx.input(|i| i.key_pressed(Key::Enter)) && n > 0 {
            run = Some(items[self.palette.sel.min(n - 1)].kind.clone());
        }
        for (i, it) in items.iter().enumerate() {
            let r = Rect::from_min_size(Pos2::new(panel.left() + 10.0, panel.top() + 70.0 + i as f32 * 52.0), Vec2::new(panel.width() - 20.0, 48.0));
            let resp = ui.interact(r, ui.make_persistent_id(("pal", i)), Sense::click());
            if resp.hovered() {
                self.palette.sel = i;
            }
            if i == self.palette.sel {
                ui.painter().rect_filled(r, 12.0, Color32::from_white_alpha(30));
            }
            let ic = Rect::from_min_size(r.min + Vec2::new(8.0, 9.0), Vec2::splat(30.0));
            ui.painter().rect_filled(ic, 8.0, Color32::from_white_alpha(22));
            ui.painter().text(ic.center(), Align2::CENTER_CENTER, it.icon, f_icon(14.0), WHITE);
            let tw = r.width() - 70.0;
            let g = wrapped(ui, &it.title, f_semi(15.0), WHITE, tw, 1);
            ui.painter().galley(Pos2::new(ic.right() + 14.0, r.top() + 6.0), g, WHITE);
            let g = wrapped(ui, &it.sub, f_reg(12.0), dim(), tw, 1);
            ui.painter().galley(Pos2::new(ic.right() + 14.0, r.top() + 26.0), g, WHITE);
            if resp.clicked() {
                run = Some(it.kind.clone());
            }
        }
        if n == 0 {
            ui.painter().text(Pos2::new(panel.center().x, panel.top() + 86.0), Align2::CENTER_CENTER, "Sonuç yok", f_reg(14.0), dim());
        }
        // click outside closes
        if ctx.input(|i| i.pointer.primary_clicked()) && !ctx.input(|i| i.pointer.interact_pos()).is_some_and(|p| panel.contains(p)) {
            self.palette = Palette::default();
        }
        if let Some(k) = run {
            self.run_palette(k);
        }
    }

    // ---------------------------------------------------------------- mini player

    /// Mini player on/off: the window resizes smoothly (see `tick_mini_anim`)
    /// and the content fades out, swaps at the midpoint and fades back in.
    pub(crate) fn set_mini(&mut self, on: bool) {
        let target = self.mini_anim.as_ref().map_or(self.mini, |a| a.to_mini);
        if target == on {
            return;
        }
        let ctx = self.ctx.clone();
        let from = ctx.input(|i| i.viewport().inner_rect.map(|r| r.size())).unwrap_or(if self.mini { Vec2::new(360.0, 520.0) } else { Vec2::new(1380.0, 860.0) });
        if !on {
            self.mini_restore = self.mini_restore.or(Some(Vec2::new(1380.0, 860.0)));
        } else {
            self.mini_restore = Some(from);
        }
        // (wider while a YouTube video is current: the player needs 356 px)
        let to = if on { Vec2::new(self.mini_width(), 520.0) } else { self.mini_restore.unwrap_or(Vec2::new(1380.0, 860.0)) };
        // allow every intermediate size during the animation
        ctx.send_viewport_cmd(ViewportCommand::MinInnerSize(Vec2::new(300.0, 440.0)));
        if !on {
            ctx.send_viewport_cmd(ViewportCommand::WindowLevel(egui::WindowLevel::Normal));
        }
        self.mini_anim = Some(MiniAnim { t0: Instant::now(), from, to, to_mini: on, swapped: false });
        ctx.request_repaint();
    }

    /// Called every frame: interpolates the window size and swaps the layout halfway.
    pub(crate) fn tick_mini_anim(&mut self) -> f32 {
        let Some(a) = self.mini_anim.as_mut() else { return 1.0 };
        const DUR: f32 = 0.32;
        let k = (a.t0.elapsed().as_secs_f32() / DUR).min(1.0);
        let e = k * k * (3.0 - 2.0 * k);
        let size = a.from + (a.to - a.from) * e;
        self.ctx.send_viewport_cmd(ViewportCommand::InnerSize(size));
        if !a.swapped && k >= 0.5 {
            a.swapped = true;
            self.mini = a.to_mini;
        }
        let alpha = if k < 0.5 { 1.0 - k * 2.0 } else { (k - 0.5) * 2.0 };
        if k >= 1.0 {
            let to_mini = a.to_mini;
            self.mini_anim = None;
            if to_mini {
                self.ctx.send_viewport_cmd(ViewportCommand::WindowLevel(egui::WindowLevel::AlwaysOnTop));
            } else {
                self.ctx.send_viewport_cmd(ViewportCommand::MinInnerSize(Vec2::new(1040.0, 660.0)));
            }
            return 1.0;
        }
        self.ctx.request_repaint();
        alpha.clamp(0.0, 1.0)
    }

    /// Layout of the mini player: (artwork, glass card).
    pub(crate) fn mini_layout(rect: Rect) -> (Rect, Rect) {
        let pad = 12.0;
        // compact control card under the artwork (never over it)
        let card_h = 150.0;
        let side = (rect.width() - 2.0 * pad).min(rect.height() - 2.0 * pad - 10.0 - card_h).max(120.0);
        let art = Rect::from_min_size(Pos2::new(rect.center().x - side / 2.0, rect.top() + pad), Vec2::splat(side));
        let card = Rect::from_min_max(Pos2::new(rect.left() + pad, art.bottom() + 10.0), Pos2::new(rect.right() - pad, (art.bottom() + 10.0 + card_h).max(rect.bottom() - pad)));
        (art, card)
    }

    pub(crate) fn mini_view(&mut self, ui: &mut egui::Ui, st: &soloist::State, art: Rect, card: Rect) {
        let yt = self.yt_now().is_some();
        if yt {
            // the video sits where the cover was; nothing may be drawn over it
            let screen = ui.max_rect();
            self.mini_video(ui, screen, art);
            if icon_btn(ui, "mini-exit", Pos2::new(screen.right() - 26.0, screen.top() + 22.0), 16.0, I_EXPAND, 13.0, WHITE) {
                self.set_mini(false);
            }
        } else {
            if st.track.is_none() || !self.has_cover {
                ui.painter().rect_filled(art, 18.0, Color32::from_white_alpha(14));
                ui.painter().text(art.center(), Align2::CENTER_CENTER, I_MUSIC, f_icon(art.width() * 0.22), faint());
            }
            if icon_btn(ui, "mini-exit", Pos2::new(art.right() - 22.0, art.top() + 22.0), 16.0, I_EXPAND, 13.0, WHITE) {
                self.set_mini(false);
            }
        }
        let x = card.left() + 20.0;
        let tw = card.width() - 40.0;
        let vol_w = 64.0;
        let title_w = tw - vol_w - 44.0;
        if let Some(t) = &st.track {
            let g = wrapped(ui, &t.name, f_semi(16.5), WHITE, title_w, 1);
            ui.painter().galley(Pos2::new(x, card.top() + 14.0), g, WHITE);
            let bw = if yt { crate::yt_ui::yt_badge(ui, Pos2::new(x, card.top() + 45.0), 9.5) + 6.0 } else { 0.0 };
            let g = wrapped(ui, &t.artists, f_reg(13.0), dim(), title_w - bw, 1);
            ui.painter().galley(Pos2::new(x + bw, card.top() + 37.0), g, WHITE);
        }
        let track_r = Rect::from_min_size(Pos2::new(x + 34.0, card.top() + 72.0), Vec2::new(tw - 68.0, 4.0));
        let vol_track = Rect::from_min_size(Pos2::new(card.right() - 20.0 - vol_w, card.top() + 25.0), Vec2::new(vol_w, 4.0));
        self.seek_and_volume(ui, st, track_r, vol_track);
        self.transport(ui, st, Pos2::new(card.center().x, card.top() + 113.0), false);
    }
}

// ---------------------------------------------------------------- custom title bar

pub const I_MIN: &str = "\u{E921}";
pub const I_MAX: &str = "\u{E922}";
pub const I_RESTORE: &str = "\u{E923}";
pub const I_CLOSE: &str = "\u{E8BB}";

impl App {
    /// Drag strip at the top (registered before the page so page widgets win).
    pub(crate) fn chrome_drag(&mut self, ui: &mut egui::Ui, rect: Rect) {
        let ctx = ui.ctx().clone();
        let h = if self.mini { 40.0 } else { 44.0 };
        let strip = Rect::from_min_max(rect.min, Pos2::new(rect.right(), rect.top() + h));
        let resp = ui.interact(strip, egui::Id::new("chrome-drag"), Sense::click_and_drag());
        if resp.drag_started() {
            ctx.send_viewport_cmd(ViewportCommand::StartDrag);
        }
        if resp.double_clicked() && !self.mini {
            let max = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
            ctx.send_viewport_cmd(ViewportCommand::Maximized(!max));
        }
    }

    /// Window buttons and resize edges (registered last so they win).
    pub(crate) fn chrome_controls(&mut self, ui: &mut egui::Ui, rect: Rect) {
        let ctx = ui.ctx().clone();
        let max = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
        let (bw, bh) = (44.0, 30.0);
        let buttons: Vec<(&str, &str)> = if self.mini { vec![("min", I_MIN), ("close", I_CLOSE)] } else { vec![("min", I_MIN), ("max", if max { I_RESTORE } else { I_MAX }), ("close", I_CLOSE)] };
        let n = buttons.len() as f32;
        let x0 = if self.mini { rect.left() + 18.0 } else { rect.right() - 10.0 - n * bw };
        for (i, (k, g)) in buttons.iter().enumerate() {
            let r = Rect::from_min_size(Pos2::new(x0 + i as f32 * bw, rect.top() + 8.0), Vec2::new(bw - 4.0, bh));
            let resp = ui.interact(r, egui::Id::new(("chrome", *k)), Sense::click());
            if resp.hovered() {
                let bg = if *k == "close" { Color32::from_rgb(220, 50, 60) } else { Color32::from_white_alpha(34) };
                ui.painter().rect_filled(r, 9.0, bg);
            }
            ui.painter().text(r.center(), Align2::CENTER_CENTER, *g, f_icon(10.0), if resp.hovered() { WHITE } else { dim() });
            if resp.clicked() {
                match *k {
                    "min" => {
                        // no YouTube audio without its video on screen
                        self.yt_window_hidden();
                        ctx.send_viewport_cmd(ViewportCommand::Minimized(true));
                    }
                    "max" => ctx.send_viewport_cmd(ViewportCommand::Maximized(!max)),
                    _ => ctx.send_viewport_cmd(ViewportCommand::Close),
                }
            }
        }
        if max {
            return;
        }
        // resize edges and corners
        use egui::{CursorIcon as C, ResizeDirection as D};
        let e = 6.0;
        let (l, t, r, b) = (rect.left(), rect.top(), rect.right(), rect.bottom());
        let zones = [
            (Rect::from_min_max(Pos2::new(l + e, t), Pos2::new(r - e, t + e)), D::North, C::ResizeNorth),
            (Rect::from_min_max(Pos2::new(l + e, b - e), Pos2::new(r - e, b)), D::South, C::ResizeSouth),
            (Rect::from_min_max(Pos2::new(l, t + e), Pos2::new(l + e, b - e)), D::West, C::ResizeWest),
            (Rect::from_min_max(Pos2::new(r - e, t + e), Pos2::new(r, b - e)), D::East, C::ResizeEast),
            (Rect::from_min_max(Pos2::new(l, t), Pos2::new(l + e * 2.0, t + e * 2.0)), D::NorthWest, C::ResizeNorthWest),
            (Rect::from_min_max(Pos2::new(r - e * 2.0, t), Pos2::new(r, t + e * 2.0)), D::NorthEast, C::ResizeNorthEast),
            (Rect::from_min_max(Pos2::new(l, b - e * 2.0), Pos2::new(l + e * 2.0, b)), D::SouthWest, C::ResizeSouthWest),
            (Rect::from_min_max(Pos2::new(r - e * 2.0, b - e * 2.0), Pos2::new(r, b)), D::SouthEast, C::ResizeSouthEast),
        ];
        for (i, (z, d, c)) in zones.into_iter().enumerate() {
            let resp = ui.interact(z, egui::Id::new(("resize", i)), Sense::drag());
            if resp.hovered() || resp.dragged() {
                ctx.set_cursor_icon(c);
            }
            if resp.drag_started() {
                ctx.send_viewport_cmd(ViewportCommand::BeginResize(d));
            }
        }
    }
}

// ---------------------------------------------------------------- window chrome

/// Our top-level window (by process id and title).
fn own_window() -> Option<windows_sys::Win32::Foundation::HWND> {
    use windows_sys::Win32::Foundation::{HWND, LPARAM};
    use windows_sys::Win32::UI::WindowsAndMessaging::{EnumWindows, GetWindowTextW, GetWindowThreadProcessId};
    unsafe extern "system" fn each(h: HWND, out: LPARAM) -> i32 {
        let mut pid = 0u32;
        unsafe {
            GetWindowThreadProcessId(h, &mut pid);
            if pid == std::process::id() {
                let mut t = [0u16; 32];
                let n = GetWindowTextW(h, t.as_mut_ptr(), t.len() as i32);
                let n = (n.max(0) as usize).min(t.len());
                if String::from_utf16_lossy(&t[..n]) == "Mood" {
                    *(out as *mut HWND) = h;
                    return 0;
                }
            }
        }
        1
    }
    let mut h: HWND = std::ptr::null_mut();
    unsafe { EnumWindows(Some(each), &mut h as *mut HWND as LPARAM) };
    (!h.is_null()).then_some(h)
}

/// Dark immersive title bar matching the app. Returns true once applied.
pub fn dark_titlebar() -> bool {
    use windows_sys::Win32::Graphics::Dwm::DwmSetWindowAttribute;
    let Some(h) = own_window() else { return false };
    unsafe {
        let on: i32 = 1;
        DwmSetWindowAttribute(h, 20, &on as *const i32 as *const _, 4); // DWMWA_USE_IMMERSIVE_DARK_MODE
        let caption: u32 = 0x0018_1214; // COLORREF 0x00BBGGRR
        DwmSetWindowAttribute(h, 35, &caption as *const u32 as *const _, 4); // DWMWA_CAPTION_COLOR
        // frameless window: keep Windows 11 rounded corners and the drop shadow
        let round: i32 = 2; // DWMWCP_ROUND
        DwmSetWindowAttribute(h, 33, &round as *const i32 as *const _, 4); // DWMWA_WINDOW_CORNER_PREFERENCE
        let m = windows_sys::Win32::UI::Controls::MARGINS { cxLeftWidth: 1, cxRightWidth: 1, cyTopHeight: 1, cyBottomHeight: 1 };
        windows_sys::Win32::Graphics::Dwm::DwmExtendFrameIntoClientArea(h, &m);
        set_native_icons(h);
    }
    true
}

/// The taskbar/Alt-Tab use the window's own icons, which winit builds from a
/// single 64 px bitmap and Windows then rescales (blurry). Load the exact sizes
/// for the current DPI from the exe's multi-size icon resource instead.
unsafe fn set_native_icons(h: windows_sys::Win32::Foundation::HWND) {
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::WindowsAndMessaging::{LoadImageW, SendMessageW, GetSystemMetrics, IMAGE_ICON, LR_DEFAULTCOLOR, SM_CXICON, SM_CXSMICON, WM_SETICON, ICON_BIG, ICON_SMALL};
    unsafe {
        let inst = GetModuleHandleW(std::ptr::null());
        let dpi = windows_sys::Win32::UI::HiDpi::GetDpiForWindow(h).max(96);
        let m = |i| windows_sys::Win32::UI::HiDpi::GetSystemMetricsForDpi(i, dpi);
        let big = m(SM_CXICON).max(GetSystemMetrics(SM_CXICON)).max(32);
        let small = m(SM_CXSMICON).max(16);
        let id = 1usize as *const u16; // MAKEINTRESOURCE(1): winresource's application icon
        let hb = LoadImageW(inst, id, IMAGE_ICON, big, big, LR_DEFAULTCOLOR);
        let hs = LoadImageW(inst, id, IMAGE_ICON, small, small, LR_DEFAULTCOLOR);
        if !hb.is_null() {
            SendMessageW(h, WM_SETICON, ICON_BIG as usize, hb as isize);
        }
        if !hs.is_null() {
            SendMessageW(h, WM_SETICON, ICON_SMALL as usize, hs as isize);
        }
    }
}

/// 64x64 app icon: accent disc with a vinyl groove and a light centre.
/// 64×64 RGBA window icon (same artwork as icon.ico).
pub fn icon_rgba() -> Vec<u8> {
    include_bytes!("../icon64.rgba").to_vec()
}

// ---------------------------------------------------------------- Soloist expiry

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

/// Days until the installed Soloist build expires (builds live 90 days).
pub fn soloist_days_left() -> Option<i64> {
    use std::os::windows::process::CommandExt;
    let out = std::process::Command::new(soloist::soloist_path()).arg("--version").creation_flags(0x0800_0000).output().ok()?;
    let s = String::from_utf8_lossy(&out.stdout).to_string() + &String::from_utf8_lossy(&out.stderr);
    // "... (20261127) ..."
    let date = s.split(['(', ')']).find(|p| p.len() == 8 && p.chars().all(|c| c.is_ascii_digit()))?;
    let (y, m, d) = (date[..4].parse().ok()?, date[4..6].parse().ok()?, date[6..].parse().ok()?);
    let built = days_from_civil(y, m, d);
    let today = (soloist::now_ms() / 86_400_000.0).floor() as i64;
    Some(built + 90 - today)
}

pub const SOLOIST_DOWNLOADS: &str = "https://developer.spotify.com/documentation/soloist/reference/downloads-and-updates";

#[allow(dead_code)]
fn _kind_used(_: Kind) {}
