//! `stemma tray`: a menu-bar status icon (macOS). A thin view over `stemma status --json
//! --remote`; it runs that command on a timer and shows the answer. No sync logic lives here:
//! "Sync now" just runs `stemma sync`.

// Off macOS only the launchd text is used; the rest is shared with (and tested for) the tray.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub mod model;

#[cfg(target_os = "macos")]
mod mac;

#[cfg(target_os = "macos")]
pub use mac::run;

#[cfg(not(target_os = "macos"))]
pub fn run() -> Result<(), Box<dyn std::error::Error>> {
    Err("the tray is only available on macOS for now (see docs/ideas.md)".into())
}
