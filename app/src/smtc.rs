//! Windows System Media Transport Controls (media keys + volume-flyout overlay).
//!
//! All WinRT work happens on a dedicated background thread; the UI thread only
//! pushes state changes through a channel and drains button presses.

use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::Mutex;
use std::time::Duration;

use eframe::egui;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum MediaCmd {
    Play,
    Pause,
    Toggle,
    Next,
    Prev,
}

#[derive(Clone, Debug, PartialEq, Default)]
struct State {
    title: String,
    artist: String,
    album: String,
    cover_url: String,
    playing: bool,
    has_track: bool,
}

pub struct Smtc {
    tx: Option<Sender<State>>,
    rx: Mutex<Receiver<MediaCmd>>,
    last: Mutex<Option<State>>,
}

impl Smtc {
    pub fn start(ctx: egui::Context) -> Smtc {
        let (state_tx, state_rx) = channel::<State>();
        let (cmd_tx, cmd_rx) = channel::<MediaCmd>();
        let spawned = std::thread::Builder::new()
            .name("smtc".into())
            .spawn(move || worker(ctx, state_rx, cmd_tx));
        let tx = match spawned {
            Ok(_) => Some(state_tx),
            Err(e) => {
                eprintln!("[smtc] thread spawn failed: {e}");
                None
            }
        };
        Smtc { tx, rx: Mutex::new(cmd_rx), last: Mutex::new(None) }
    }

    /// Called every frame; only forwards to the worker when something changed.
    pub fn update(&self, title: &str, artist: &str, album: &str, cover_url: &str, playing: bool, has_track: bool) {
        let Some(tx) = &self.tx else { return };
        let Ok(mut last) = self.last.lock() else { return };
        if let Some(l) = last.as_ref() {
            if l.playing == playing
                && l.has_track == has_track
                && l.title == title
                && l.artist == artist
                && l.album == album
                && l.cover_url == cover_url
            {
                return;
            }
        }
        let s = State {
            title: title.to_owned(),
            artist: artist.to_owned(),
            album: album.to_owned(),
            cover_url: cover_url.to_owned(),
            playing,
            has_track,
        };
        let _ = tx.send(s.clone());
        *last = Some(s);
    }

    /// Drained button presses since the last call.
    pub fn poll(&self) -> Vec<MediaCmd> {
        match self.rx.lock() {
            Ok(rx) => rx.try_iter().collect(),
            Err(_) => Vec::new(),
        }
    }
}

// ---------------------------------------------------------------- window finder

/// Our top-level window (by process id and title), as an isize so it can cross threads.
fn find_own_window() -> Option<isize> {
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
                if String::from_utf16_lossy(&t[..n]) == "Müzik" {
                    *(out as *mut HWND) = h;
                    return 0;
                }
            }
        }
        1
    }
    let mut h: HWND = std::ptr::null_mut();
    unsafe { EnumWindows(Some(each), &mut h as *mut HWND as LPARAM) };
    (!h.is_null()).then_some(h as isize)
}

// ---------------------------------------------------------------- worker

fn worker(ctx: egui::Context, state_rx: Receiver<State>, cmd_tx: Sender<MediaCmd>) {
    use windows::Win32::System::WinRT::{RoInitialize, RO_INIT_MULTITHREADED};
    unsafe {
        if let Err(e) = RoInitialize(RO_INIT_MULTITHREADED) {
            // already initialised is fine; a mode clash is reported but we still try.
            eprintln!("[smtc] RoInitialize: {e}");
        }
    }

    // Wait for the window (retry every 500 ms), remembering the latest state meanwhile.
    let mut pending: Option<State> = None;
    let hwnd = loop {
        if let Some(h) = find_own_window() {
            break h;
        }
        match state_rx.recv_timeout(Duration::from_millis(500)) {
            Ok(s) => pending = Some(s),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
    };

    let smtc = match setup(hwnd, ctx.clone(), cmd_tx.clone()) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("[smtc] GetForWindow failed ({e}); falling back to media-key hotkeys");
            hotkey_fallback(ctx, cmd_tx);
            while state_rx.recv().is_ok() {}
            return;
        }
    };

    let mut shown_cover = String::new();
    if let Some(s) = pending.take() {
        apply(&smtc, &s, &mut shown_cover);
    }
    while let Ok(mut s) = state_rx.recv() {
        // coalesce bursts: only the newest state matters
        while let Ok(n) = state_rx.try_recv() {
            s = n;
        }
        apply(&smtc, &s, &mut shown_cover);
    }
}

fn setup(
    hwnd: isize,
    ctx: egui::Context,
    cmd_tx: Sender<MediaCmd>,
) -> windows::core::Result<windows::Media::SystemMediaTransportControls> {
    use windows::Foundation::TypedEventHandler;
    use windows::Media::{
        SystemMediaTransportControls, SystemMediaTransportControlsButton as B,
        SystemMediaTransportControlsButtonPressedEventArgs,
    };
    use windows::Win32::Foundation::HWND;
    use windows::Win32::System::WinRT::ISystemMediaTransportControlsInterop;

    let interop = windows::core::factory::<SystemMediaTransportControls, ISystemMediaTransportControlsInterop>()?;
    let smtc: SystemMediaTransportControls = unsafe { interop.GetForWindow(HWND(hwnd as *mut _))? };
    smtc.SetIsEnabled(true)?;
    smtc.SetIsPlayEnabled(true)?;
    smtc.SetIsPauseEnabled(true)?;
    smtc.SetIsNextEnabled(true)?;
    smtc.SetIsPreviousEnabled(true)?;
    let _ = smtc.SetIsStopEnabled(false);

    let tx = Mutex::new(cmd_tx);
    let handler = TypedEventHandler::<SystemMediaTransportControls, SystemMediaTransportControlsButtonPressedEventArgs>::new(
        move |_sender, args| {
            let Some(args) = args.as_ref() else { return Ok(()) };
            let cmd = match args.Button()? {
                B::Play => MediaCmd::Play,
                B::Pause => MediaCmd::Pause,
                B::Next => MediaCmd::Next,
                B::Previous => MediaCmd::Prev,
                _ => return Ok(()),
            };
            if let Ok(tx) = tx.lock() {
                let _ = tx.send(cmd);
            }
            ctx.request_repaint();
            Ok(())
        },
    );
    smtc.ButtonPressed(&handler)?;
    Ok(smtc)
}

fn apply(smtc: &windows::Media::SystemMediaTransportControls, s: &State, shown_cover: &mut String) {
    if let Err(e) = try_apply(smtc, s, shown_cover) {
        eprintln!("[smtc] update failed: {e}");
    }
}

fn try_apply(
    smtc: &windows::Media::SystemMediaTransportControls,
    s: &State,
    shown_cover: &mut String,
) -> windows::core::Result<()> {
    use windows::core::HSTRING;
    use windows::Foundation::Uri;
    use windows::Media::{MediaPlaybackStatus, MediaPlaybackType};
    use windows::Storage::Streams::RandomAccessStreamReference;

    let du = smtc.DisplayUpdater()?;
    if !s.has_track {
        smtc.SetPlaybackStatus(MediaPlaybackStatus::Closed)?;
        du.ClearAll()?;
        du.Update()?;
        shown_cover.clear();
        return Ok(());
    }
    smtc.SetPlaybackStatus(if s.playing { MediaPlaybackStatus::Playing } else { MediaPlaybackStatus::Paused })?;
    du.SetType(MediaPlaybackType::Music)?;
    let mp = du.MusicProperties()?;
    mp.SetTitle(&HSTRING::from(s.title.as_str()))?;
    mp.SetArtist(&HSTRING::from(s.artist.as_str()))?;
    mp.SetAlbumTitle(&HSTRING::from(s.album.as_str()))?;
    if *shown_cover != s.cover_url {
        if s.cover_url.starts_with("http") {
            match Uri::CreateUri(&HSTRING::from(s.cover_url.as_str()))
                .and_then(|u| RandomAccessStreamReference::CreateFromUri(&u))
            {
                Ok(r) => du.SetThumbnail(&r)?,
                Err(e) => eprintln!("[smtc] cover uri: {e}"),
            }
        } else {
            du.SetThumbnail(None::<&RandomAccessStreamReference>)?;
        }
        *shown_cover = s.cover_url.clone();
    }
    du.Update()?;
    Ok(())
}

// ---------------------------------------------------------------- hotkey fallback

/// Registers the media keys as thread hotkeys on a dedicated message-loop thread.
fn hotkey_fallback(ctx: egui::Context, cmd_tx: Sender<MediaCmd>) {
    let r = std::thread::Builder::new().name("smtc-hotkeys".into()).spawn(move || {
        use windows::Win32::UI::Input::KeyboardAndMouse::{
            RegisterHotKey, HOT_KEY_MODIFIERS, VK_MEDIA_NEXT_TRACK, VK_MEDIA_PLAY_PAUSE, VK_MEDIA_PREV_TRACK,
        };
        use windows::Win32::UI::WindowsAndMessaging::{GetMessageW, MSG, WM_HOTKEY};
        let keys = [
            (1, VK_MEDIA_PLAY_PAUSE, MediaCmd::Toggle),
            (2, VK_MEDIA_NEXT_TRACK, MediaCmd::Next),
            (3, VK_MEDIA_PREV_TRACK, MediaCmd::Prev),
        ];
        let mut any = false;
        for (id, vk, _) in keys {
            match unsafe { RegisterHotKey(None, id, HOT_KEY_MODIFIERS(0), vk.0 as u32) } {
                Ok(()) => any = true,
                Err(e) => eprintln!("[smtc] RegisterHotKey {}: {e}", vk.0),
            }
        }
        if !any {
            return;
        }
        let mut msg = MSG::default();
        while unsafe { GetMessageW(&mut msg, None, 0, 0) }.0 > 0 {
            if msg.message == WM_HOTKEY {
                if let Some((_, _, cmd)) = keys.iter().find(|(id, _, _)| *id as usize == msg.wParam.0) {
                    if cmd_tx.send(*cmd).is_err() {
                        return;
                    }
                    ctx.request_repaint();
                }
            }
        }
    });
    if let Err(e) = r {
        eprintln!("[smtc] hotkey thread spawn failed: {e}");
    }
}
