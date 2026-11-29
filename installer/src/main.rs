//! Mood-Setup: tiny per-user installer / uninstaller for Mood (no admin needed).
//!
//! * `Mood-Setup.exe`                -> installs into %LOCALAPPDATA%\Programs\Mood
//! * `uninstall.exe --uninstall`     -> removes it again (registered in "Apps & features")
#![windows_subsystem = "windows"]

use std::ffi::{c_void, OsString};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};

use windows_sys::core::{GUID, PWSTR};
use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED,
};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteKeyValueW, RegDeleteTreeW, RegGetValueW, RegSetValueExW, HKEY, HKEY_CURRENT_USER,
    HKEY_LOCAL_MACHINE, KEY_WRITE, REG_DWORD, REG_OPTION_NON_VOLATILE, REG_SZ, RRF_RT_REG_SZ, RRF_SUBKEY_WOW6432KEY,
    RRF_SUBKEY_WOW6464KEY,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcessId, OpenProcess, QueryFullProcessImageNameW, TerminateProcess, WaitForSingleObject,
    PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
};
use windows_sys::Win32::UI::Shell::{
    FOLDERID_Desktop, FOLDERID_LocalAppData, FOLDERID_Programs, FOLDERID_RoamingAppData, SHGetKnownFolderPath, ShellExecuteW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    MessageBoxW, IDYES, MB_DEFBUTTON2, MB_ICONERROR, MB_ICONINFORMATION, MB_ICONQUESTION, MB_OK,
    MB_SETFOREGROUND, MB_YESNO, SW_SHOWNORMAL,
};

/// The app itself, embedded at build time (see build.rs / MUZIK_EXE).
static APP_EXE: &[u8] = include_bytes!(env!("MUZIK_EXE_PATH"));

const APP_VERSION: &str = "0.7.1";
const TITLE: &str = "Mood Kurulum";
const UNINST_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\Mood";
/// the app was called "Müzik" before 0.6: its install is replaced
const LEGACY_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\Muzik";
const LEGACY_LNK: &str = "Müzik.lnk";
const LNK_NAME: &str = "Mood.lnk";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

fn main() {
    unsafe {
        CoInitializeEx(null(), COINIT_APARTMENTTHREADED as _);
    }
    let uninstall_mode = std::env::args().skip(1).any(|a| a.eq_ignore_ascii_case("--uninstall"));
    let res = if uninstall_mode { uninstall() } else { install() };
    if let Err(e) = res {
        error(&e);
        std::process::exit(1);
    }
}

// ---------------------------------------------------------------- helpers

fn w(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn wp(p: &Path) -> Vec<u16> {
    p.as_os_str().encode_wide().chain(Some(0)).collect()
}

fn msg(text: &str, flags: u32) -> i32 {
    unsafe { MessageBoxW(null_mut(), w(text).as_ptr(), w(TITLE).as_ptr(), flags | MB_SETFOREGROUND) }
}

fn ask(text: &str) -> bool {
    msg(text, MB_YESNO | MB_ICONQUESTION) == IDYES
}

fn ask_default_no(text: &str) -> bool {
    msg(text, MB_YESNO | MB_ICONQUESTION | MB_DEFBUTTON2) == IDYES
}

fn error(text: &str) {
    msg(text, MB_OK | MB_ICONERROR);
}

fn known_folder(id: &GUID) -> Option<PathBuf> {
    unsafe {
        let mut p: PWSTR = null_mut();
        let hr = SHGetKnownFolderPath(id, 0 as _, null_mut(), &mut p);
        if hr < 0 || p.is_null() {
            if !p.is_null() {
                CoTaskMemFree(p as *const c_void);
            }
            return None;
        }
        let mut len = 0;
        while *p.add(len) != 0 {
            len += 1;
        }
        let s = OsString::from_wide(std::slice::from_raw_parts(p, len));
        CoTaskMemFree(p as *const c_void);
        Some(PathBuf::from(s))
    }
}

fn env_dir(var: &str) -> Option<PathBuf> {
    std::env::var_os(var).filter(|v| !v.is_empty()).map(PathBuf::from)
}

fn local_appdata() -> PathBuf {
    known_folder(&FOLDERID_LocalAppData)
        .or_else(|| env_dir("LOCALAPPDATA"))
        .unwrap_or_else(|| PathBuf::from(r"C:\Users\Public"))
}

fn roaming_appdata() -> PathBuf {
    known_folder(&FOLDERID_RoamingAppData)
        .or_else(|| env_dir("APPDATA"))
        .unwrap_or_else(|| local_appdata())
}

fn install_dir() -> PathBuf {
    local_appdata().join("Programs").join("Mood")
}

/// Remove an older "Müzik" install (shortcuts, Apps entry, program files).
/// Settings in %APPDATA%\muzik and Soloist in %LOCALAPPDATA%\Muzik are kept.
fn cleanup_legacy() {
    let old = local_appdata().join("Programs").join("Muzik");
    kill_in(&["muzik.exe"], &[old.clone()]);
    for d in [known_folder(&FOLDERID_Programs), known_folder(&FOLDERID_Desktop)].into_iter().flatten() {
        let _ = std::fs::remove_file(d.join(LEGACY_LNK));
    }
    unsafe {
        RegDeleteTreeW(HKEY_CURRENT_USER, w(LEGACY_KEY).as_ptr());
        // old "start with Windows" entry pointed at the removed exe
        RegDeleteKeyValueW(HKEY_CURRENT_USER, w(r"Software\Microsoft\Windows\CurrentVersion\Run").as_ptr(), w("Muzik").as_ptr());
    }
    let _ = std::fs::remove_dir_all(&old);
}

fn start_menu_lnk() -> Option<PathBuf> {
    known_folder(&FOLDERID_Programs)
        .or_else(|| Some(roaming_appdata().join(r"Microsoft\Windows\Start Menu\Programs")))
        .map(|d| d.join(LNK_NAME))
}

fn desktop_lnk() -> Option<PathBuf> {
    known_folder(&FOLDERID_Desktop).map(|d| d.join(LNK_NAME))
}

fn norm(p: &Path) -> String {
    let s = p.to_string_lossy().replace('/', "\\").to_lowercase();
    s.strip_prefix(r"\\?\").map(str::to_string).unwrap_or(s)
}

fn same_path(a: &Path, b: &Path) -> bool {
    let ca = a.canonicalize().unwrap_or_else(|_| a.to_path_buf());
    let cb = b.canonicalize().unwrap_or_else(|_| b.to_path_buf());
    norm(&ca) == norm(&cb)
}

fn sleep_ms(ms: u64) {
    std::thread::sleep(std::time::Duration::from_millis(ms));
}

/// Terminates processes named one of `names` (lowercase) whose image lives under one of `dirs`.
fn kill_in(names: &[&str], dirs: &[PathBuf]) {
    let prefixes: Vec<String> = dirs.iter().map(|d| norm(d).trim_end_matches('\\').to_string() + "\\").collect();
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap == INVALID_HANDLE_VALUE || snap.is_null() {
            return;
        }
        let me = GetCurrentProcessId();
        let mut pe: PROCESSENTRY32W = std::mem::zeroed();
        pe.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        let mut ok = Process32FirstW(snap, &mut pe);
        while ok != 0 {
            let len = pe.szExeFile.iter().position(|&c| c == 0).unwrap_or(pe.szExeFile.len());
            let name = String::from_utf16_lossy(&pe.szExeFile[..len]).to_lowercase();
            if pe.th32ProcessID != me && names.contains(&name.as_str()) {
                let h = OpenProcess(
                    PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE | PROCESS_SYNCHRONIZE,
                    0,
                    pe.th32ProcessID,
                );
                if !h.is_null() {
                    let mut buf = [0u16; 1024];
                    let mut n = buf.len() as u32;
                    if QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, buf.as_mut_ptr(), &mut n) != 0 {
                        let path = norm(Path::new(&String::from_utf16_lossy(&buf[..n as usize])));
                        if prefixes.iter().any(|p| path.starts_with(p.as_str())) {
                            TerminateProcess(h, 1);
                            WaitForSingleObject(h, 5000);
                        }
                    }
                    CloseHandle(h);
                }
            }
            ok = Process32NextW(snap, &mut pe);
        }
        CloseHandle(snap);
    }
}

/// Writes `data` to `path`, retrying (file may still be locked right after a kill)
/// and finally moving a locked old file out of the way.
fn write_file(path: &Path, data: &[u8]) -> std::io::Result<()> {
    let mut last = None;
    for i in 0..10 {
        match std::fs::write(path, data) {
            Ok(()) => return Ok(()),
            Err(e) => last = Some(e),
        }
        if i == 4 && path.exists() {
            let old = path.with_extension(format!("old{}.exe", std::process::id()));
            let _ = std::fs::rename(path, old);
        }
        sleep_ms(300);
    }
    Err(last.unwrap())
}

fn cleanup_old_files(dir: &Path) {
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().to_lowercase();
            if n.contains(".old") && n.ends_with(".exe") {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
}

// ---------------------------------------------------------------- shortcut (raw COM)

const CLSID_SHELL_LINK: GUID = GUID::from_u128(0x00021401_0000_0000_c000_000000000046);
const IID_ISHELL_LINK_W: GUID = GUID::from_u128(0x000214f9_0000_0000_c000_000000000046);
const IID_IPERSIST_FILE: GUID = GUID::from_u128(0x0000010b_0000_0000_c000_000000000046);

type FnRelease = unsafe extern "system" fn(*mut c_void) -> u32;
type FnQi = unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> i32;
type FnSetStr = unsafe extern "system" fn(*mut c_void, *const u16) -> i32;
type FnSetIcon = unsafe extern "system" fn(*mut c_void, *const u16, i32) -> i32;
type FnSave = unsafe extern "system" fn(*mut c_void, *const u16, i32) -> i32;

unsafe fn vslot(obj: *mut c_void, idx: usize) -> *const c_void {
    let vtbl = *(obj as *const *const *const c_void);
    *vtbl.add(idx)
}

fn create_shortcut(lnk: &Path, target: &Path, workdir: &Path, desc: &str) -> Result<(), String> {
    unsafe {
        let mut sl: *mut c_void = null_mut();
        let hr = CoCreateInstance(&CLSID_SHELL_LINK, null_mut(), CLSCTX_INPROC_SERVER, &IID_ISHELL_LINK_W, &mut sl);
        if hr < 0 || sl.is_null() {
            return Err(format!("ShellLink oluşturulamadı (0x{hr:08X})"));
        }
        // IShellLinkW vtable: 7 SetDescription, 9 SetWorkingDirectory, 17 SetIconLocation, 20 SetPath
        let set_desc: FnSetStr = std::mem::transmute(vslot(sl, 7));
        let set_wd: FnSetStr = std::mem::transmute(vslot(sl, 9));
        let set_icon: FnSetIcon = std::mem::transmute(vslot(sl, 17));
        let set_path: FnSetStr = std::mem::transmute(vslot(sl, 20));
        let qi: FnQi = std::mem::transmute(vslot(sl, 0));
        let release_sl: FnRelease = std::mem::transmute(vslot(sl, 2));

        set_path(sl, wp(target).as_ptr());
        set_wd(sl, wp(workdir).as_ptr());
        set_desc(sl, w(desc).as_ptr());
        set_icon(sl, wp(target).as_ptr(), 0);

        let mut pf: *mut c_void = null_mut();
        let hr = qi(sl, &IID_IPERSIST_FILE, &mut pf);
        let res = if hr < 0 || pf.is_null() {
            Err(format!("IPersistFile alınamadı (0x{hr:08X})"))
        } else {
            // IPersistFile vtable: 6 Save
            let save: FnSave = std::mem::transmute(vslot(pf, 6));
            let release_pf: FnRelease = std::mem::transmute(vslot(pf, 2));
            let hr = save(pf, wp(lnk).as_ptr(), 1);
            release_pf(pf);
            if hr < 0 {
                Err(format!("Kısayol kaydedilemedi (0x{hr:08X})"))
            } else {
                Ok(())
            }
        };
        release_sl(sl);
        res
    }
}

// ---------------------------------------------------------------- registry

struct Key(HKEY);

impl Key {
    fn create_hkcu(sub: &str) -> Result<Key, String> {
        let mut hk: HKEY = null_mut();
        let rc = unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                w(sub).as_ptr(),
                0,
                null(),
                REG_OPTION_NON_VOLATILE,
                KEY_WRITE,
                null(),
                &mut hk,
                null_mut(),
            )
        };
        if rc != 0 {
            return Err(format!("Kayıt defteri anahtarı oluşturulamadı (hata {rc})"));
        }
        Ok(Key(hk))
    }

    fn set_str(&self, name: &str, val: &str) {
        let data = w(val);
        unsafe {
            RegSetValueExW(self.0, w(name).as_ptr(), 0, REG_SZ, data.as_ptr() as *const u8, (data.len() * 2) as u32);
        }
    }

    fn set_dword(&self, name: &str, val: u32) {
        let b = val.to_le_bytes();
        unsafe {
            RegSetValueExW(self.0, w(name).as_ptr(), 0, REG_DWORD, b.as_ptr(), 4);
        }
    }
}

impl Drop for Key {
    fn drop(&mut self) {
        unsafe {
            RegCloseKey(self.0);
        }
    }
}

// ---------------------------------------------------------------- WebView2

/// Microsoft Edge WebView2 Evergreen Runtime client id (EdgeUpdate).
const WEBVIEW2_CLIENT: &str = "{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}";
/// Microsoft's official Evergreen bootstrapper link. Only opened in the
/// browser on request; the installer never downloads or runs anything.
const WEBVIEW2_URL: &str = "https://go.microsoft.com/fwlink/p/?LinkId=2124703";

/// A `pv` value that means "installed": not empty and not 0.0.0.0.
fn webview2_pv_ok(pv: &str) -> bool {
    let pv = pv.trim();
    !pv.is_empty() && pv != "0.0.0.0"
}

/// REG_SZ value, or None when the key / value is missing.
fn reg_str(root: HKEY, sub: &str, name: &str, flags: u32) -> Option<String> {
    let (sub, name) = (w(sub), w(name));
    let mut buf = vec![0u16; 128];
    let mut size = (buf.len() * 2) as u32;
    let rc = unsafe { RegGetValueW(root, sub.as_ptr(), name.as_ptr(), RRF_RT_REG_SZ | flags, null_mut(), buf.as_mut_ptr() as *mut c_void, &mut size) };
    if rc != 0 {
        return None;
    }
    let n = (size as usize / 2).min(buf.len());
    let s = String::from_utf16_lossy(&buf[..n]);
    Some(s.trim_end_matches(char::from(0)).to_string())
}

/// Is the WebView2 runtime installed (per machine, either registry view, or per user)?
fn webview2_installed() -> bool {
    let wow = format!(r"SOFTWARE\WOW6432Node\Microsoft\EdgeUpdate\Clients\{WEBVIEW2_CLIENT}");
    let native = format!(r"SOFTWARE\Microsoft\EdgeUpdate\Clients\{WEBVIEW2_CLIENT}");
    let user = format!(r"Software\Microsoft\EdgeUpdate\Clients\{WEBVIEW2_CLIENT}");
    let checks: [(HKEY, &str, u32); 5] = [
        (HKEY_LOCAL_MACHINE, &wow, 0),
        (HKEY_LOCAL_MACHINE, &native, RRF_SUBKEY_WOW6432KEY),
        (HKEY_LOCAL_MACHINE, &native, RRF_SUBKEY_WOW6464KEY),
        (HKEY_CURRENT_USER, &user, RRF_SUBKEY_WOW6432KEY),
        (HKEY_CURRENT_USER, &user, RRF_SUBKEY_WOW6464KEY),
    ];
    checks.iter().any(|(root, sub, flags)| reg_str(*root, sub, "pv", *flags).is_some_and(|pv| webview2_pv_ok(&pv)))
}

fn open_url(url: &str) {
    unsafe {
        ShellExecuteW(null_mut(), w("open").as_ptr(), w(url).as_ptr(), null(), null(), SW_SHOWNORMAL);
    }
}

/// No WebView2: a short note, and on "Yes" the official page in the browser.
/// Spotify works without it, so the install goes on either way.
fn webview2_note() {
    if webview2_installed() {
        return;
    }
    let note = [
        "YouTube şarkıları için Microsoft Edge WebView2 Runtime gerekir ve bu bilgisayarda bulunamadı. Spotify bunsuz da çalışır.",
        "Microsoft'un resmi indirme sayfası tarayıcıda açılsın mı? Kurulum her durumda sürer.",
    ];
    if ask(&note.join("\n\n")) {
        open_url(WEBVIEW2_URL);
    }
}

// ---------------------------------------------------------------- install

fn install() -> Result<(), String> {
    let dir = install_dir();
    let app = dir.join("Mood.exe");
    let update = app.exists();

    let question = format!(
        "{}\n\n\
         Not: Mood'u kullanmak için Spotify Premium hesabı gerekir. \
         İlk açılışta uygulama, Spotify'ın resmi Soloist bileşenini indirmeniz için size adım adım yol gösterecek.\n\n\
         Kurulum yeri:\n{}",
        if update { "Mood güncellensin mi?" } else { "Mood kurulsun mu?" },
        dir.display()
    );
    if !ask(&question) {
        return Ok(());
    }
    webview2_note();

    kill_in(&["Mood.exe"], &[dir.clone()]);
    cleanup_legacy();
    std::fs::create_dir_all(&dir).map_err(|e| format!("Klasör oluşturulamadı:\n{}\n\n{e}", dir.display()))?;
    cleanup_old_files(&dir);

    write_file(&app, APP_EXE).map_err(|e| {
        format!("Mood dosyası yazılamadı:\n{}\n\n{e}\n\nMood açıksa kapatıp tekrar deneyin.", app.display())
    })?;

    let uninst = dir.join("uninstall.exe");
    let me = std::env::current_exe().map_err(|e| format!("Kurulum dosyası bulunamadı: {e}"))?;
    if !same_path(&me, &uninst) {
        let data = std::fs::read(&me).map_err(|e| format!("Kurulum dosyası okunamadı: {e}"))?;
        write_file(&uninst, &data).map_err(|e| format!("Kaldırıcı yazılamadı:\n{}\n\n{e}", uninst.display()))?;
    }

    // Shortcuts (non-fatal if one fails).
    let mut warn = Vec::new();
    for lnk in [start_menu_lnk(), desktop_lnk()].into_iter().flatten() {
        if let Some(parent) = lnk.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Err(e) = create_shortcut(&lnk, &app, &dir, "Mood") {
            warn.push(format!("{}: {e}", lnk.display()));
        }
    }

    // "Apps & features" entry.
    let size_kb = ((APP_EXE.len() as u64 + std::fs::metadata(&uninst).map(|m| m.len()).unwrap_or(0)) / 1024) as u32;
    let key = Key::create_hkcu(UNINST_KEY)?;
    key.set_str("DisplayName", "Mood");
    key.set_str("DisplayIcon", &format!("{},0", app.display()));
    key.set_str("DisplayVersion", APP_VERSION);
    key.set_str("Publisher", "Burak");
    key.set_str("InstallLocation", &dir.display().to_string());
    key.set_str("UninstallString", &format!("\"{}\" --uninstall", uninst.display()));
    key.set_str("QuietUninstallString", &format!("\"{}\" --uninstall", uninst.display()));
    key.set_dword("NoModify", 1);
    key.set_dword("NoRepair", 1);
    key.set_dword("EstimatedSize", size_kb);
    drop(key);

    let mut done = String::from("Kurulum tamam.");
    if !warn.is_empty() {
        done.push_str("\n\nBazı kısayollar oluşturulamadı:\n");
        done.push_str(&warn.join("\n"));
    }
    done.push_str("\n\nMood şimdi açılsın mı?");
    if ask(&done) {
        std::process::Command::new(&app)
            .current_dir(&dir)
            .spawn()
            .map_err(|e| format!("Mood başlatılamadı: {e}"))?;
    }
    Ok(())
}

// ---------------------------------------------------------------- uninstall

fn uninstall() -> Result<(), String> {
    let dir = install_dir();
    if !ask("Mood bilgisayarınızdan kaldırılsın mı?") {
        return Ok(());
    }

    let data_local = local_appdata().join("Muzik");
    let data_roaming = roaming_appdata().join("muzik");
    kill_in(&["Mood.exe", "muzik.exe", "soloist.exe"], &[dir.clone(), data_local.clone()]);

    let del_data = ask_default_no(&format!(
        "Ayarlarınız ve indirilen Spotify Soloist bileşeni de silinsin mi?\n\n{}\n{}\n\n\
         \"Hayır\" derseniz yeniden kurduğunuzda kaldığınız yerden devam edersiniz.",
        data_roaming.display(),
        data_local.display()
    ));

    for lnk in [start_menu_lnk(), desktop_lnk()].into_iter().flatten() {
        let _ = std::fs::remove_file(lnk);
    }
    unsafe {
        RegDeleteTreeW(HKEY_CURRENT_USER, w(UNINST_KEY).as_ptr());
    }
    if del_data {
        let _ = std::fs::remove_dir_all(&data_roaming);
        let _ = std::fs::remove_dir_all(&data_local);
    }

    // Remove everything we can now; the rest (incl. this exe) is deleted by a
    // detached cmd once we have exited.
    if let Ok(rd) = std::fs::read_dir(&dir) {
        for e in rd.flatten() {
            let _ = std::fs::remove_file(e.path());
        }
    }

    msg("Mood kaldırıldı.", MB_OK | MB_ICONINFORMATION);

    let tmp = std::env::temp_dir();
    let _ = std::env::set_current_dir(&tmp);
    if dir.exists() {
        let _ = std::process::Command::new("cmd")
            .raw_arg(format!("/c ping -n 3 127.0.0.1 >nul & rmdir /s /q \"{}\"", dir.display()))
            .current_dir(&tmp)
            .creation_flags(CREATE_NO_WINDOW)
            .spawn();
    }
    Ok(())
}
