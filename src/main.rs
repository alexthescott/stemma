//! Stemma CLI entry point.

mod cli;
mod client;
mod db;
mod identity;
mod ingest;
mod model;
mod net;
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

fn main() {
    if let Err(e) = cli::run() {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}
