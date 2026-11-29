//! Small Windows helpers (focus, working set).
#![allow(unused_imports)]
use crate::*;
use crate::webapi::Kind;
use eframe::egui::{self, Align2, Color32, FontFamily, FontId, Key, Pos2, Rect, Sense, Vec2};
use serde_json::json;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Is the focused top-level window one of ours?
pub(crate) fn own_window_foreground() -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
    unsafe {
        let h = GetForegroundWindow();
        if h.is_null() {
            return false;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(h, &mut pid);
        pid == std::process::id()
    }
}

/// Ask Windows to trim this process's working set (Task Manager "Memory").
pub(crate) fn trim_working_set() {
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, SetProcessWorkingSetSize};
    unsafe {
        SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);
    }
}
