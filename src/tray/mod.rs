//! `stemma tray`: a status icon (the macOS menu bar, the Windows notification area). A thin view
//! over `stemma status --json --remote`; it runs that command on a timer and shows the answer. No
//! sync logic lives here: "Sync now" just runs `stemma sync`.

// Off macOS and Windows only the launchd text is used; the rest is shared with (and tested for)
// the tray.
#[cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]
pub mod model;

#[cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]
pub mod page;

#[cfg(any(target_os = "macos", windows))]
mod shell;

/// The tray exits with this after "Restart Stemma"; the Windows login-task supervisor starts it
/// again at once instead of treating it as a crash (or, for exit 0, as Quit).
#[cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]
pub const RESTART_EXIT_CODE: i32 = 75;

#[cfg(any(target_os = "macos", windows))]
pub use shell::run;

#[cfg(not(any(target_os = "macos", windows)))]
pub fn run() -> Result<(), Box<dyn std::error::Error>> {
    Err("the tray is only available on macOS and Windows for now (see docs/ideas.md)".into())
}
