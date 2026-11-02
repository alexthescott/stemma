//! Stemma CLI entry point.

#![allow(dead_code)] // scaffolding: modules are wired up milestone by milestone

mod cli;
mod db;
mod ingest;
mod model;
mod preview;
mod repo;
mod server;
mod store;
mod web;

/// The one place the application name lives (besides `Cargo.toml`).
pub const APP_NAME: &str = "stemma";

fn main() {
    println!("{APP_NAME} {}", env!("CARGO_PKG_VERSION"));
}
