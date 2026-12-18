//! A thin view over `stemma status --json --remote`: nothing here changes a folder.

// Off macOS and Windows only the launchd text is used.
#[cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]
pub mod model;

#[cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]
mod mark;

#[cfg(any(target_os = "macos", windows))]
mod shell;

/// After "Restart Stemma"; the Windows supervisor starts the tray again at once.
#[cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]
pub const RESTART_EXIT_CODE: i32 = 75;

#[cfg(any(target_os = "macos", windows))]
pub use shell::run;

#[cfg(target_os = "macos")]
mod native_panels;
#[cfg(any(target_os = "macos", windows))]
mod native_window;

#[cfg(any(target_os = "macos", windows))]
pub use native_window::{run as window, Source as WindowSource};

/// Where the window's address comes from (the real one is `native_window::Source`).
#[cfg(not(any(target_os = "macos", windows)))]
pub enum WindowSource {
    Url(String),
    Stdin,
}

#[cfg(not(any(target_os = "macos", windows)))]
pub fn window(source: WindowSource) -> Result<(), Box<dyn std::error::Error>> {
    let open = match source {
        WindowSource::Url(url) => format!("; open {url} in a browser"),
        WindowSource::Stdin => String::new(),
    };
    Err(format!("the window is only available on macOS and Windows for now{open}").into())
}

#[cfg(not(any(target_os = "macos", windows)))]
pub fn run() -> Result<(), Box<dyn std::error::Error>> {
    Err("the tray is only available on macOS and Windows for now (see docs/ideas.md)".into())
}
