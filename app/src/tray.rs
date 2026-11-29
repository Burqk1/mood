//! System tray icon (own thread, hidden window), main-window show/hide helpers
//! and the "start with Windows" autostart entry.
//!
//! The tray window is a hidden, never-shown top-level tool window rather than a
//! true message-only window: message-only windows do not receive broadcast
//! messages, so they would never see "TaskbarCreated" after an explorer restart.

use std::sync::atomic::{AtomicIsize, AtomicU32, Ordering};
use std::sync::Mutex;

use eframe::egui::Context;
use windows_sys::Win32::Foundation::{ERROR_SUCCESS, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Registry::{
    RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ,
};
use windows_sys::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY,
    NOTIFYICONDATAW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, ChangeWindowMessageFilterEx, CreateIconFromResourceEx, CreatePopupMenu,
    CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyMenu, DestroyWindow, DispatchMessageW,
    EnumWindows, GetCursorPos, GetMessageW, GetWindowTextW, GetWindowThreadProcessId, IsIconic,
    IsWindow, LoadIconW, PostMessageW, PostQuitMessage, RegisterClassW, RegisterWindowMessageW,
    SetForegroundWindow, ShowWindow, TrackPopupMenu, TranslateMessage, HICON, IDI_APPLICATION,
    LR_DEFAULTCOLOR, MF_CHECKED, MF_SEPARATOR, MF_STRING, MSG, MSGFLT_ALLOW, SW_HIDE, SW_RESTORE,
    SW_SHOW, TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON, WM_APP, WM_DESTROY, WM_LBUTTONUP,
    WM_NULL, WM_RBUTTONUP, WNDCLASSW, WS_EX_TOOLWINDOW, WS_POPUP,
};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TrayEvent {
    Show,
    Toggle,
    Next,
    Prev,
    Quit,
}

const WM_TRAY: u32 = WM_APP + 1;
const WM_TRAY_TIP: u32 = WM_APP + 2;
const WM_TRAY_EXIT: u32 = WM_APP + 3;
const TRAY_UID: u32 = 1;

const ID_TOGGLE: i32 = 1;
const ID_NEXT: i32 = 2;
const ID_PREV: i32 = 3;
const ID_SHOW: i32 = 4;
const ID_AUTOSTART: i32 = 5;
const ID_QUIT: i32 = 6;

const MAIN_TITLE: &str = "Mood";
const RUN_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
const RUN_VALUE: &str = "Mood";

struct Shared {
    events: Vec<TrayEvent>,
    tooltip: String,
    playing: bool,
    ctx: Option<Context>,
}

static SHARED: Mutex<Shared> =
    Mutex::new(Shared { events: Vec::new(), tooltip: String::new(), playing: false, ctx: None });
static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);
static TRAY_ICON: AtomicIsize = AtomicIsize::new(0);
static MAIN_HWND: AtomicIsize = AtomicIsize::new(0);

fn shared() -> std::sync::MutexGuard<'static, Shared> {
    SHARED.lock().unwrap_or_else(|e| e.into_inner())
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn push_event(ev: TrayEvent) {
    let ctx = {
        let mut s = shared();
        s.events.push(ev);
        s.ctx.clone()
    };
    if let Some(ctx) = ctx {
        ctx.request_repaint();
    }
}

pub struct Tray {
    hwnd: isize,
}

impl Tray {
    /// Starts the tray thread. Never panics; on failure the returned handle is inert.
    pub fn start(ctx: Context) -> Tray {
        shared().ctx = Some(ctx);
        let (tx, rx) = std::sync::mpsc::channel::<isize>();
        let spawned = std::thread::Builder::new().name("tray".into()).spawn(move || {
            let hwnd = unsafe { create_tray_window() };
            let _ = tx.send(hwnd as isize);
            if hwnd.is_null() {
                return;
            }
            unsafe { run_loop() };
        });
        let hwnd = match spawned {
            Ok(_) => rx.recv_timeout(std::time::Duration::from_secs(3)).unwrap_or(0),
            Err(_) => 0,
        };
        Tray { hwnd }
    }

    /// Cheap: only forwards to the tray thread when the text actually changed.
    pub fn set_tooltip(&self, text: &str) {
        if self.hwnd == 0 {
            return;
        }
        {
            let mut s = shared();
            if s.tooltip == text {
                return;
            }
            s.tooltip = text.to_owned();
        }
        unsafe {
            PostMessageW(self.hwnd as HWND, WM_TRAY_TIP, 0, 0);
        }
    }

    /// Chooses the menu label: playing -> "Duraklat", paused -> "Çal".
    pub fn set_playing(&self, playing: bool) {
        shared().playing = playing;
    }

    pub fn poll(&self) -> Vec<TrayEvent> {
        let mut s = shared();
        if s.events.is_empty() {
            Vec::new()
        } else {
            std::mem::take(&mut s.events)
        }
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        if self.hwnd == 0 {
            return;
        }
        unsafe {
            // Remove right away (works from any thread) so the icon never lingers
            // if the process exits before the tray thread processes the message.
            delete_icon(self.hwnd as HWND);
            PostMessageW(self.hwnd as HWND, WM_TRAY_EXIT, 0, 0);
        }
    }
}

// ---------------------------------------------------------------- tray thread

unsafe fn create_tray_window() -> HWND {
    let hinst = GetModuleHandleW(std::ptr::null());
    let class = wide("MuzikTrayWindow");
    let wc = WNDCLASSW {
        lpfnWndProc: Some(wnd_proc),
        hInstance: hinst,
        lpszClassName: class.as_ptr(),
        ..Default::default()
    };
    RegisterClassW(&wc); // failure (already registered) is fine
    let title = wide("MuzikTray");
    let hwnd = CreateWindowExW(
        WS_EX_TOOLWINDOW,
        class.as_ptr(),
        title.as_ptr(),
        WS_POPUP,
        0,
        0,
        0,
        0,
        std::ptr::null_mut(),
        std::ptr::null_mut(),
        hinst,
        std::ptr::null(),
    );
    if hwnd.is_null() {
        return hwnd;
    }
    let tc = wide("TaskbarCreated");
    let msg = RegisterWindowMessageW(tc.as_ptr());
    TASKBAR_CREATED.store(msg, Ordering::Relaxed);
    if msg != 0 {
        // Let the broadcast through UIPI if we happen to run elevated.
        ChangeWindowMessageFilterEx(hwnd, msg, MSGFLT_ALLOW, std::ptr::null_mut());
    }
    let icon = build_icon();
    TRAY_ICON.store(icon as isize, Ordering::Relaxed);
    add_icon(hwnd);
    hwnd
}

unsafe fn run_loop() {
    let mut msg: MSG = std::mem::zeroed();
    loop {
        let r = GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0);
        if r == 0 || r == -1 {
            break;
        }
        TranslateMessage(&msg);
        DispatchMessageW(&msg);
    }
    let icon = TRAY_ICON.swap(0, Ordering::Relaxed);
    if icon != 0 {
        DestroyIcon(icon as HICON);
    }
}

/// HICON from the app's 64x64 RGBA via an in-memory icon resource (BITMAPINFOHEADER
/// + bottom-up BGRA + empty AND mask), so per-pixel alpha is preserved.
unsafe fn build_icon() -> HICON {
    const N: usize = 64;
    let rgba = crate::extras::icon_rgba();
    if rgba.len() == N * N * 4 {
        let mut buf: Vec<u8> = Vec::with_capacity(40 + N * N * 4 + N * N / 8);
        let header: [u32; 10] = [40, N as u32, (N * 2) as u32, 1 | (32 << 16), 0, 0, 0, 0, 0, 0];
        for v in header {
            buf.extend_from_slice(&v.to_le_bytes());
        }
        for y in (0..N).rev() {
            for x in 0..N {
                let i = (y * N + x) * 4;
                buf.extend_from_slice(&[rgba[i + 2], rgba[i + 1], rgba[i], rgba[i + 3]]);
            }
        }
        buf.resize(buf.len() + N * N / 8, 0);
        let h = CreateIconFromResourceEx(
            buf.as_ptr(),
            buf.len() as u32,
            1,
            0x0003_0000,
            0,
            0,
            LR_DEFAULTCOLOR,
        );
        if !h.is_null() {
            return h;
        }
    }
    LoadIconW(std::ptr::null_mut(), IDI_APPLICATION)
}

fn fill_tip(dst: &mut [u16; 128]) {
    let text = {
        let s = shared();
        if s.tooltip.trim().is_empty() { MAIN_TITLE.to_owned() } else { s.tooltip.clone() }
    };
    let mut units: Vec<u16> = text.encode_utf16().take(127).collect();
    if let Some(&last) = units.last() {
        if (0xD800..0xDC00).contains(&last) {
            units.pop(); // don't leave a dangling high surrogate
        }
    }
    dst.fill(0);
    dst[..units.len()].copy_from_slice(&units);
}

unsafe fn notify_data(hwnd: HWND) -> NOTIFYICONDATAW {
    let mut nid: NOTIFYICONDATAW = std::mem::zeroed();
    nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
    nid.hWnd = hwnd;
    nid.uID = TRAY_UID;
    nid
}

unsafe fn add_icon(hwnd: HWND) {
    let mut nid = notify_data(hwnd);
    nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
    nid.uCallbackMessage = WM_TRAY;
    nid.hIcon = TRAY_ICON.load(Ordering::Relaxed) as HICON;
    fill_tip(&mut nid.szTip);
    if Shell_NotifyIconW(NIM_ADD, &nid) == 0 {
        Shell_NotifyIconW(NIM_MODIFY, &nid);
    }
}

unsafe fn update_tip(hwnd: HWND) {
    let mut nid = notify_data(hwnd);
    nid.uFlags = NIF_TIP;
    fill_tip(&mut nid.szTip);
    Shell_NotifyIconW(NIM_MODIFY, &nid);
}

unsafe fn delete_icon(hwnd: HWND) {
    let nid = notify_data(hwnd);
    Shell_NotifyIconW(NIM_DELETE, &nid);
}

unsafe fn show_menu(hwnd: HWND) {
    let menu = CreatePopupMenu();
    if menu.is_null() {
        return;
    }
    let playing = shared().playing;
    let items: [(u32, i32, &str); 8] = [
        (MF_STRING, ID_TOGGLE, if playing { "Duraklat" } else { "Çal" }),
        (MF_STRING, ID_NEXT, "Sonraki"),
        (MF_STRING, ID_PREV, "Önceki"),
        (MF_SEPARATOR, 0, ""),
        (MF_STRING, ID_SHOW, "Mood'u göster"),
        (MF_STRING | if autostart_enabled() { MF_CHECKED } else { 0 }, ID_AUTOSTART, "Windows ile başlat"),
        (MF_SEPARATOR, 0, ""),
        (MF_STRING, ID_QUIT, "Çıkış"),
    ];
    for (flags, id, label) in items {
        let w = wide(label);
        let ptr = if flags & MF_SEPARATOR != 0 { std::ptr::null() } else { w.as_ptr() };
        AppendMenuW(menu, flags, id as usize, ptr);
    }
    let mut pt = POINT { x: 0, y: 0 };
    GetCursorPos(&mut pt);
    SetForegroundWindow(hwnd); // required, or the menu won't close on outside click
    let cmd = TrackPopupMenu(
        menu,
        TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_NONOTIFY,
        pt.x,
        pt.y,
        0,
        hwnd,
        std::ptr::null(),
    );
    PostMessageW(hwnd, WM_NULL, 0, 0);
    DestroyMenu(menu);
    match cmd {
        ID_TOGGLE => push_event(TrayEvent::Toggle),
        ID_NEXT => push_event(TrayEvent::Next),
        ID_PREV => push_event(TrayEvent::Prev),
        ID_SHOW => {
            show_window();
            push_event(TrayEvent::Show);
        }
        ID_AUTOSTART => set_autostart(!autostart_enabled()),
        ID_QUIT => push_event(TrayEvent::Quit),
        _ => {}
    }
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_TRAY => {
            match (lp as u32) & 0xFFFF {
                WM_LBUTTONUP => {
                    // Show directly from here too: a hidden eframe window may not
                    // run update() until it is visible again.
                    show_window();
                    push_event(TrayEvent::Show);
                }
                WM_RBUTTONUP => show_menu(hwnd),
                _ => {}
            }
            0
        }
        WM_TRAY_TIP => {
            update_tip(hwnd);
            0
        }
        WM_TRAY_EXIT => {
            delete_icon(hwnd);
            DestroyWindow(hwnd);
            0
        }
        WM_DESTROY => {
            delete_icon(hwnd);
            PostQuitMessage(0);
            0
        }
        _ => {
            let tc = TASKBAR_CREATED.load(Ordering::Relaxed);
            if tc != 0 && msg == tc {
                add_icon(hwnd);
                return 0;
            }
            DefWindowProcW(hwnd, msg, wp, lp)
        }
    }
}

// ---------------------------------------------------------------- main window helpers

unsafe fn title_matches(hwnd: HWND) -> bool {
    let mut buf = [0u16; 64];
    let n = GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32);
    if n <= 0 {
        return false;
    }
    let want: Vec<u16> = MAIN_TITLE.encode_utf16().collect();
    buf[..n as usize] == want[..]
}

unsafe extern "system" fn enum_proc(hwnd: HWND, lp: LPARAM) -> windows_sys::core::BOOL {
    let mut pid = 0u32;
    GetWindowThreadProcessId(hwnd, &mut pid);
    if pid == std::process::id() && title_matches(hwnd) {
        *(lp as *mut isize) = hwnd as isize;
        return 0; // stop
    }
    1
}

fn main_hwnd() -> HWND {
    unsafe {
        let cached = MAIN_HWND.load(Ordering::Relaxed);
        if cached != 0 && IsWindow(cached as HWND) != 0 {
            return cached as HWND;
        }
        let mut found: isize = 0;
        EnumWindows(Some(enum_proc), &mut found as *mut isize as LPARAM);
        MAIN_HWND.store(found, Ordering::Relaxed);
        found as HWND
    }
}

pub fn hide_window() {
    let h = main_hwnd();
    if !h.is_null() {
        unsafe {
            ShowWindow(h, SW_HIDE);
        }
    }
}

/// Is the main window on screen (not hidden to the tray, not minimized)?
pub fn window_shown() -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::IsWindowVisible;
    let h = main_hwnd();
    !h.is_null() && unsafe { IsWindowVisible(h) != 0 && IsIconic(h) == 0 }
}

pub fn show_window() {
    let h = main_hwnd();
    if h.is_null() {
        return;
    }
    unsafe {
        ShowWindow(h, SW_SHOW);
        if IsIconic(h) != 0 {
            ShowWindow(h, SW_RESTORE);
        }
        SetForegroundWindow(h);
    }
}

// ---------------------------------------------------------------- autostart

pub fn autostart_enabled() -> bool {
    let key = wide(RUN_KEY);
    let name = wide(RUN_VALUE);
    let mut size = 0u32;
    unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            name.as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut size,
        ) == ERROR_SUCCESS
    }
}

pub fn set_autostart(on: bool) {
    let key = wide(RUN_KEY);
    let name = wide(RUN_VALUE);
    unsafe {
        if on {
            let Ok(exe) = std::env::current_exe() else { return };
            let value = wide(&format!("\"{}\" --tray", exe.display()));
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                key.as_ptr(),
                name.as_ptr(),
                REG_SZ,
                value.as_ptr() as *const core::ffi::c_void,
                (value.len() * 2) as u32,
            );
        } else {
            RegDeleteKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr());
        }
    }
}

pub fn started_with_tray_flag() -> bool {
    std::env::args().any(|a| a == "--tray")
}
