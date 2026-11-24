//! Node-to-node sync: pairing, and pulling from and pushing to another node. The key and signing
//! scheme these rest on are in `crate::identity`.
//!
//! A node is identified by an ed25519 public key. Requests between nodes carry a signature over
//! the method, the path and query, a timestamp, a random nonce and the body's hash, so a request
//! can't be altered, redirected to another path, or replayed later. Pairing (exchanging keys) is
//! done once with a one-time code; see `docs/sync.md`.

pub mod announce;
pub mod arriving;
pub mod pairing;
pub mod pull;
pub mod push;
pub mod same_account;
pub mod signout;
#[cfg(test)]
mod testkit;

/// The other node in a pull or push: the name it is known by here and the key it signs with.
#[derive(Clone, Copy, Debug)]
pub struct PeerRef<'a> {
    pub name: &'a str,
    pub pubkey: &'a str,
    /// Whether this pairing is the same person's nodes (their access is kept in step).
    pub kind: crate::repo::PeerKind,
}

impl<'a> PeerRef<'a> {
    pub fn of(peer: &'a crate::repo::Peer) -> Self {
        PeerRef {
            name: &peer.name,
            pubkey: &peer.pubkey,
            kind: peer.kind,
        }
    }
}
