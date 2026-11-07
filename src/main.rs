//! Stemma CLI entry point.

#![allow(dead_code)] // scaffolding: modules are wired up milestone by milestone

mod cli;
mod client;
mod db;
mod ingest;
mod model;
mod peer;
mod platform;
mod preview;
mod repo;
mod server;
mod service;
mod store;
mod tray;
mod web;

/// The one place the application name lives (besides `Cargo.toml`).
pub const APP_NAME: &str = "stemma";

fn main() {
    if let Err(e) = cli::run() {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}
