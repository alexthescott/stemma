//! Talking to a Stemma server over HTTP: addresses, the client itself, and what can go wrong.
//! Sits below `repo`, `peer` and `client`, which all need it.

pub mod error;
pub mod host;
pub mod http;
pub mod reach;
pub mod tailscale;
pub mod update;
