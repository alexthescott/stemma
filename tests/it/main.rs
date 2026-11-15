//! The end-to-end tests, built as one target so they share a single link step.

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
