use std::path::PathBuf;

const MANIFEST: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <assemblyIdentity type="win32" name="Burak.Muzik.Setup" version="0.3.0.0" processorArchitecture="amd64"/>
  <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3">
    <security><requestedPrivileges>
      <requestedExecutionLevel level="asInvoker" uiAccess="false"/>
    </requestedPrivileges></security>
  </trustInfo>
  <dependency><dependentAssembly>
    <assemblyIdentity type="win32" name="Microsoft.Windows.Common-Controls" version="6.0.0.0"
      processorArchitecture="*" publicKeyToken="6595b64144ccf1df" language="*"/>
  </dependentAssembly></dependency>
  <application xmlns="urn:schemas-microsoft-com:asm.v3"><windowsSettings>
    <dpiAware xmlns="http://schemas.microsoft.com/SMI/2005/WindowsSettings">true/pm</dpiAware>
    <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2</dpiAwareness>
  </windowsSettings></application>
  <compatibility xmlns="urn:schemas-microsoft-com:compatibility.v1"><application>
    <supportedOS Id="{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}"/>
  </application></compatibility>
</assembly>
"#;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=../app/icon.ico");
    println!("cargo:rerun-if-env-changed=MUZIK_EXE");

    // App exe to embed: $MUZIK_EXE or ../app/target/release/muzik.exe
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let exe = match std::env::var("MUZIK_EXE") {
        Ok(p) if !p.trim().is_empty() => PathBuf::from(p.trim()),
        _ => manifest.join("../app/target/release/muzik.exe"),
    };
    let exe = exe.canonicalize().unwrap_or_else(|_| {
        panic!("app exe not found: {} (build app first or set MUZIK_EXE)", exe.display())
    });
    println!("cargo:rerun-if-changed={}", exe.display());
    println!("cargo:rustc-env=MUZIK_EXE_PATH={}", exe.display());

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let mut res = winresource::WindowsResource::new();
    for kit in ["C:\\Program Files (x86)\\Windows Kits\\10\\bin\\10.0.26100.0\\x64"] {
        if std::path::Path::new(kit).join("rc.exe").exists() {
            res.set_toolkit_path(kit);
            break;
        }
    }
    // asInvoker is essential: without it Windows' installer-detection heuristic
    // ("Setup" in the name) would force a UAC prompt. comctl v6 = modern dialogs.
    res.set_manifest(MANIFEST);
    res.set_icon("../app/icon.ico")
        .set("ProductName", "Müzik")
        .set("FileDescription", "Müzik Kurulum")
        .set("CompanyName", "Burak")
        .set("LegalCopyright", "Burak")
        .set("OriginalFilename", "Muzik-Setup.exe")
        .set("InternalName", "Muzik-Setup");
    if let Err(e) = res.compile() {
        panic!("winresource failed: {e}");
    }
}
