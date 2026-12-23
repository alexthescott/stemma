//! Node-to-node sync: pairing, pull and push. Request signing is in `crate::identity`; the
//! protocol and its guarantees are in docs/sync.md.

pub mod announce;
pub mod arriving;
pub mod bind;
pub mod pairing;
pub mod pull;
pub mod push;
pub mod same_account;
pub mod signout;
#[cfg(test)]
mod testkit;
pub mod unpair;

/// Names from another node reach the database and terminals: no empty, long or control text.
pub(crate) fn usable_line_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= 200 && !name.chars().any(char::is_control)
}

/// Whether a peer's signature on version `id` is worth keeping: `false` for an algorithm newer
/// than this build knows (not evidence here, but not forged), an error when it does not verify.
/// why: docs/encoding.md, "Key and signature algorithms"
fn keep_signature(
    id: &crate::model::Hash,
    signer: &str,
    sig: &str,
) -> Result<bool, crate::failure::Failure> {
    match crate::identity::verify_snapshot(signer, &id.to_hex(), sig) {
        Ok(()) => Ok(true),
        Err(crate::identity::IdentityError::UnknownAlgorithm(_)) => Ok(false),
        Err(_) => {
            Err(format!("a signature on version {id} does not verify; nothing was recorded").into())
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct PeerRef<'a> {
    pub name: &'a str,
    pub pubkey: &'a crate::identity::PubKey,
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
