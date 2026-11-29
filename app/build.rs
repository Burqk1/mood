// Embeds the exe icon + version info (Windows only).
fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=icon.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let mut res = winresource::WindowsResource::new();
    // Help winresource find rc.exe if registry detection fails.
    for kit in ["C:\\Program Files (x86)\\Windows Kits\\10\\bin\\10.0.26100.0\\x64"] {
        if std::path::Path::new(kit).join("rc.exe").exists() {
            res.set_toolkit_path(kit);
            break;
        }
    }
    res.set_icon("icon.ico")
        .set("ProductName", "Müzik")
        .set("FileDescription", "Müzik")
        .set("CompanyName", "Burak")
        .set("LegalCopyright", "Burak")
        .set("OriginalFilename", "muzik.exe")
        .set("InternalName", "muzik");
    if let Err(e) = res.compile() {
        panic!("winresource failed: {e}");
    }
}
