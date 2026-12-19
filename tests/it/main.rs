//! The end-to-end tests, built as one target so they share a single link step.

/// `assert!(x.is_empty())` that shows what was there when it was not.
#[cfg_attr(
    windows,
    expect(
        unused_macros,
        reason = "its only use is in a test that does not run on Windows"
    )
)]
macro_rules! assert_empty {
    ($e:expr $(,)?) => {
        // A match, as `assert_eq!` does, so temporaries in `$e` live through the check.
        match &$e {
            found => assert!(found.is_empty(), "expected nothing, found {found:?}"),
        }
    };
}

/// `assert!(!x.is_empty())` that names what came up empty.
macro_rules! assert_not_empty {
    ($e:expr $(,)?) => {{
        assert!(!$e.is_empty(), "{} is empty", stringify!($e));
    }};
}

mod cli;
mod client_login;
mod client_sync;
mod common;
mod files_only;
mod hygiene;
mod layers;
mod local_api;
mod peer_pairing;
mod ui;
#[cfg(any(target_os = "macos", windows))]
mod window;
