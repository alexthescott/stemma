//! Stemma CLI entry point.

// First, so its macros (`log_info!` and friends) are in scope in every module below.
#[macro_use]
mod logging;
mod cli;
mod client;
mod db;
mod identity;
mod ingest;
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

fn main() {
    if let Err(e) = cli::run() {
        eprintln!("error: {e}");
        std::process::exit(1);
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
