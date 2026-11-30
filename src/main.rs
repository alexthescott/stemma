//! Stemma CLI entry point.

/// `assert!(x.is_empty())` that shows what was there when it was not.
#[cfg(test)]
macro_rules! assert_empty {
    ($e:expr $(,)?) => {
        // A match, as `assert_eq!` does, so temporaries in `$e` live through the check.
        match &$e {
            found => assert!(found.is_empty(), "expected nothing, found {found:?}"),
        }
    };
}

/// `assert!(!x.is_empty())` that names what came up empty.
#[cfg(test)]
macro_rules! assert_not_empty {
    ($e:expr $(,)?) => {{
        assert!(!$e.is_empty(), "{} is empty", stringify!($e));
    }};
}

// First, so its macros (`log_info!` and friends) are in scope in every module below.
#[macro_use]
mod logging;
mod cli;
mod client;
mod db;
mod failure;
mod human;
mod identity;
mod ingest;
mod locks;
mod model;
mod net;
mod parallel;
mod peer;
mod platform;
mod preview;
mod repo;
mod server;
mod service;
mod store;
mod tray;

/// The one place the application name lives (besides `Cargo.toml`).
pub const APP_NAME: &str = "stemma";

/// Where `stemma serve` listens when nobody chose an address: this computer only.
pub const DEFAULT_BIND: &str = "127.0.0.1:8080";
/// This computer's own page at that address, spelled as a person types it (passkeys only work at
/// `localhost`, not `127.0.0.1`).
pub const DEFAULT_WEB_URL: &str = "http://localhost:8080";

/// The stack the command line runs on. Windows gives the main thread 1 MB, which a debug build
/// (large, unoptimized frames in argument parsing and the server's setup) runs past before doing
/// anything; Linux and macOS give 8 MB, so this matches them.
#[cfg(windows)]
const MAIN_STACK: usize = 8 * 1024 * 1024;

fn run_cli() -> i32 {
    match cli::run() {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("error: {e}");
            1
        }
    }
}

fn main() {
    // On Windows the work moves to a thread with a full-size stack. Not on macOS, where the
    // status icon must run on the main thread.
    #[cfg(windows)]
    let code = std::thread::Builder::new()
        .name("main".into())
        .stack_size(MAIN_STACK)
        .spawn(run_cli)
        .map_or(1, |t| t.join().unwrap_or(101));
    #[cfg(not(windows))]
    let code = run_cli();
    if code != 0 {
        std::process::exit(code);
    }
}

#[cfg(test)]
mod default_address_tests {
    #[test]
    fn the_default_page_is_the_default_address_spelled_for_a_person() {
        let port = super::DEFAULT_BIND.rsplit(':').next().unwrap();
        assert_eq!(super::DEFAULT_WEB_URL, format!("http://localhost:{port}"));
        assert!(super::DEFAULT_BIND
            .parse::<std::net::SocketAddr>()
            .unwrap()
            .ip()
            .is_loopback());
    }
}
