//! Windows only: gives stemma.exe its icon, its Details tab (name, version, publisher) and a
//! manifest, so Explorer, the taskbar, Task Manager and SmartScreen show "Stemma" instead of a bare
//! file. Nothing happens on other systems. why: docs/windows.md, "What is inside stemma.exe".

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=packaging/windows/stemma.ico");
    println!("cargo:rerun-if-changed=packaging/windows/stemma.manifest");
    windows_resources();
}

#[cfg(windows)]
fn windows_resources() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let mut res = winresource::WindowsResource::new();
    res.set_icon("packaging/windows/stemma.ico")
        .set("ProductName", "Stemma")
        .set("FileDescription", "Stemma")
        .set("CompanyName", "Stemma")
        .set("LegalCopyright", "AGPL-3.0-only")
        .set("OriginalFilename", "stemma.exe");
    if let Err(e) = res.compile() {
        // Without it Stemma still works; it only looks anonymous. Fail the build rather than ship that.
        panic!("could not embed the Windows resources: {e}");
    }
    // The manifest goes in through the linker, which is how Rust embeds one for MSVC.
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        let dir = std::env::var("CARGO_MANIFEST_DIR").unwrap_or_default();
        println!("cargo:rustc-link-arg-bins=/MANIFEST:EMBED");
        println!(
            "cargo:rustc-link-arg-bins=/MANIFESTINPUT:{dir}/packaging/windows/stemma.manifest"
        );
    }
}

#[cfg(not(windows))]
fn windows_resources() {}
