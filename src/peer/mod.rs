//! Node-to-node trust: this node's identity key, and the signed requests nodes send each other.
//!
//! A node is identified by an ed25519 public key. Requests between nodes carry a signature over
//! the method, the path and query, a timestamp, a random nonce and the body's hash, so a request
//! can't be altered, redirected to another path, or replayed later. Pairing (exchanging keys) is
//! done once with a one-time code; see `docs/sync.md`.

pub mod identity;
pub mod pairing;
pub mod pull;
pub mod push;
pub mod userkey;
