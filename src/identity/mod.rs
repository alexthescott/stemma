//! The node key and the request-signing scheme (pure: no clock, no network, no database).

pub mod signin;
pub mod userkey;

use crate::model::to_hex as hex;
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use std::fmt;
use std::fs;
use std::io::Write;
use std::path::Path;

/// File in the data directory holding the node's secret seed (hex), mode 0600 on Unix.
pub const KEY_FILE: &str = "node.key";
/// How far a request's timestamp may be from the receiver's clock.
pub const MAX_SKEW_SECS: u64 = 300;
const SIGN_PREFIX: &str = "stemma-peer-v2";
/// What a request is addressed to before the two nodes know each other's keys. A pairing request
/// needs no more: its proof is tied to a code that only one node holds.
pub const PAIRING_AUDIENCE: &str = "pairing";

pub const HDR_NODE: &str = "x-stemma-node";
pub const HDR_TS: &str = "x-stemma-ts";
pub const HDR_NONCE: &str = "x-stemma-nonce";
pub const HDR_SIG: &str = "x-stemma-sig";
/// The hash of the body. Signed, so the signature can be checked before the body is read.
pub const HDR_BODY: &str = "x-stemma-body";

#[derive(Debug, PartialEq, Eq)]
pub enum IdentityError {
    Io(String),
    BadKey(String),
    BadSignature,
    Stale,
}

impl fmt::Display for IdentityError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "node key: {e}"),
            Self::BadKey(e) => write!(f, "node key is not valid: {e}"),
            Self::BadSignature => write!(f, "signature does not match"),
            Self::Stale => write!(f, "request time is too far from this node's clock"),
        }
    }
}

impl std::error::Error for IdentityError {}

fn io(e: std::io::Error) -> IdentityError {
    IdentityError::Io(e.to_string())
}

pub fn random_hex(bytes: usize) -> String {
    let mut b = vec![0u8; bytes];
    getrandom::fill(&mut b).expect("OS randomness unavailable");
    hex(&b)
}

fn unhex<const N: usize>(s: &str) -> Option<[u8; N]> {
    if s.len() != N * 2 || !s.is_ascii() {
        return None;
    }
    let mut out = [0u8; N];
    for (i, o) in out.iter_mut().enumerate() {
        *o = u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(out)
}

/// This node's long-lived identity.
pub struct NodeKey {
    key: SigningKey,
}

impl NodeKey {
    pub fn generate() -> Self {
        let mut seed = [0u8; 32];
        getrandom::fill(&mut seed).expect("OS randomness unavailable");
        Self {
            key: SigningKey::from_bytes(&seed),
        }
    }

    /// Reads `node.key` from the data directory, creating it the first time. `tmp` is the
    /// store's staging directory: the file is written there, synced, then renamed into place,
    /// so a torn write can never leave a half-written key.
    pub fn load_or_create(root: &Path, tmp: &Path) -> Result<Self, IdentityError> {
        let path = root.join(KEY_FILE);
        match fs::read_to_string(&path) {
            Ok(t) => return Self::from_hex(t.trim()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(io(e)),
        }
        let me = Self::generate();
        fs::create_dir_all(tmp).map_err(io)?;
        let staged = tmp.join(format!("node-key-{}", random_hex(6)));
        {
            let mut f = private_file(&staged).map_err(io)?;
            f.write_all(hex(&me.key.to_bytes()).as_bytes())
                .map_err(io)?;
            f.write_all(b"\n").map_err(io)?;
            f.sync_all().map_err(io)?;
        }
        // Two processes racing to create the key: the first rename wins, both then read it.
        if path.exists() {
            let _ = fs::remove_file(&staged);
        } else {
            fs::rename(&staged, &path).map_err(io)?;
        }
        Self::from_hex(fs::read_to_string(&path).map_err(io)?.trim())
    }

    pub fn from_hex(s: &str) -> Result<Self, IdentityError> {
        let seed =
            unhex::<32>(s).ok_or_else(|| IdentityError::BadKey("expected 64 hex digits".into()))?;
        Ok(Self {
            key: SigningKey::from_bytes(&seed),
        })
    }

    pub fn public_hex(&self) -> String {
        hex(self.key.verifying_key().as_bytes())
    }

    /// Signs `msg`; returns hex.
    pub fn sign(&self, msg: &[u8]) -> String {
        hex(&self.key.sign(msg).to_bytes())
    }

    /// Signs a snapshot id (64 hex digits); returns hex.
    pub fn sign_snapshot(&self, snapshot_hex: &str) -> String {
        self.sign(snapshot_signing_string(snapshot_hex).as_bytes())
    }

    /// Signs one request to the node with public key `to`. `target` is the path plus query
    /// exactly as sent.
    pub fn sign_request(
        &self,
        method: &str,
        target: &str,
        body: &[u8],
        ts: u64,
        to: &str,
    ) -> SignedHeaders {
        let nonce = random_hex(16);
        let body = blake3::hash(body).to_hex().to_string();
        let msg = signing_string(method, target, ts, &nonce, &body, to);
        SignedHeaders {
            node: self.public_hex(),
            ts,
            sig: self.sign(msg.as_bytes()),
            nonce,
            body,
        }
    }
}

#[cfg(unix)]
fn private_file(path: &Path) -> std::io::Result<fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
}

/// Windows: created, then locked to its owner before the key is written into it.
#[cfg(not(unix))]
fn private_file(path: &Path) -> std::io::Result<fs::File> {
    let f = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?;
    crate::platform::restrict_to_owner(path)?;
    Ok(f)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignedHeaders {
    pub node: String,
    pub ts: u64,
    pub nonce: String,
    pub sig: String,
    /// Hex hash of the body this request says it carries.
    pub body: String,
}

/// Who a request is signed by and who it is for.
pub struct SignFor<'a> {
    pub key: &'a NodeKey,
    pub to: &'a str,
}

/// What is signed. Every part that changes the meaning of a request is in it, including who it
/// is for: a node that receives a signed request cannot pass it on to a third node as its own.
pub fn signing_string(
    method: &str,
    target: &str,
    ts: u64,
    nonce: &str,
    body_hash: &str,
    to: &str,
) -> String {
    format!(
        "{SIGN_PREFIX}\n{}\n{target}\n{ts}\n{nonce}\n{body_hash}\n{to}",
        method.to_ascii_uppercase(),
    )
}

/// Checks a signature made with `pubkey_hex` over `msg`.
pub fn verify(pubkey_hex: &str, msg: &[u8], sig_hex: &str) -> Result<(), IdentityError> {
    let pk = unhex::<32>(pubkey_hex).ok_or_else(|| IdentityError::BadKey("public key".into()))?;
    let pk = VerifyingKey::from_bytes(&pk).map_err(|e| IdentityError::BadKey(e.to_string()))?;
    let sig = unhex::<64>(sig_hex).ok_or(IdentityError::BadSignature)?;
    pk.verify(msg, &Signature::from_bytes(&sig))
        .map_err(|_| IdentityError::BadSignature)
}

/// What a node signs to vouch for a snapshot: only the snapshot's id, so the signature is
/// detached (stored beside the snapshot) and adding signing never changes any id.
pub fn snapshot_signing_string(snapshot_hex: &str) -> String {
    format!("stemma-snapshot-v1\n{snapshot_hex}")
}

/// Checks a node's signature over a snapshot id.
pub fn verify_snapshot(
    pubkey_hex: &str,
    snapshot_hex: &str,
    sig_hex: &str,
) -> Result<(), IdentityError> {
    verify(
        pubkey_hex,
        snapshot_signing_string(snapshot_hex).as_bytes(),
        sig_hex,
    )
}

/// True when `body` is the body the signed headers promised.
pub fn body_matches(h: &SignedHeaders, body: &[u8]) -> bool {
    blake3::hash(body).to_hex().as_str() == h.body
}

/// Verifies a signed request addressed to `to`, without needing its body: the body's hash is
/// signed, and [`body_matches`] checks the body once it has been read.
pub fn verify_request(
    h: &SignedHeaders,
    method: &str,
    target: &str,
    to: &str,
    now: u64,
) -> Result<(), IdentityError> {
    if h.ts.abs_diff(now) > MAX_SKEW_SECS {
        return Err(IdentityError::Stale);
    }
    if h.nonce.len() < 16 || h.nonce.len() > 64 {
        return Err(IdentityError::BadSignature);
    }
    let msg = signing_string(method, target, h.ts, &h.nonce, &h.body, to);
    verify(&h.node, msg.as_bytes(), &h.sig)
}

/// A short, readable form of a public key for people to compare: `ab12-cd34-ef56-7890`.
pub fn fingerprint(pubkey_hex: &str) -> String {
    let h = blake3::hash(pubkey_hex.as_bytes()).to_hex();
    h[..16]
        .as_bytes()
        .chunks(4)
        .map(|c| std::str::from_utf8(c).unwrap_or(""))
        .collect::<Vec<_>>()
        .join("-")
}

#[cfg(test)]
mod tests {
    use super::*;

    const ME: &str = "receiver-key";

    #[test]
    fn a_signed_request_verifies_and_anything_changed_does_not() {
        let k = NodeKey::generate();
        let h = k.sign_request("get", "/api/peer/x?a=1", b"", 1000, ME);
        assert!(verify_request(&h, "GET", "/api/peer/x?a=1", ME, 1000).is_ok());
        // Other path, query, method: all rejected.
        assert_eq!(
            verify_request(&h, "GET", "/api/peer/y?a=1", ME, 1000),
            Err(IdentityError::BadSignature)
        );
        assert!(verify_request(&h, "GET", "/api/peer/x?a=2", ME, 1000).is_err());
        assert!(verify_request(&h, "POST", "/api/peer/x?a=1", ME, 1000).is_err());
        // Another key's signature, or a swapped nonce, time or body hash.
        let other = NodeKey::generate().sign_request("get", "/api/peer/x?a=1", b"", 1000, ME);
        let forged = SignedHeaders {
            sig: other.sig,
            ..h.clone()
        };
        assert!(verify_request(&forged, "GET", "/api/peer/x?a=1", ME, 1000).is_err());
        let n = SignedHeaders {
            nonce: "0".repeat(32),
            ..h.clone()
        };
        assert!(verify_request(&n, "GET", "/api/peer/x?a=1", ME, 1000).is_err());
        let b = SignedHeaders {
            body: "0".repeat(64),
            ..h.clone()
        };
        assert!(verify_request(&b, "GET", "/api/peer/x?a=1", ME, 1000).is_err());
        let t = SignedHeaders { ts: 1001, ..h };
        assert!(verify_request(&t, "GET", "/api/peer/x?a=1", ME, 1001).is_err());
    }

    #[test]
    fn a_request_is_good_only_at_the_node_it_was_signed_for() {
        let k = NodeKey::generate();
        let h = k.sign_request("GET", "/p", b"", 1000, "node-b");
        assert!(verify_request(&h, "GET", "/p", "node-b", 1000).is_ok());
        assert_eq!(
            verify_request(&h, "GET", "/p", "node-c", 1000),
            Err(IdentityError::BadSignature)
        );
    }

    #[test]
    fn the_body_is_checked_against_what_was_signed() {
        let h = NodeKey::generate().sign_request("PUT", "/p", b"real", 1000, ME);
        assert!(body_matches(&h, b"real"));
        assert!(!body_matches(&h, b"fake"));
    }

    #[test]
    fn stale_and_future_requests_are_refused() {
        let k = NodeKey::generate();
        let h = k.sign_request("GET", "/p", b"", 10_000, ME);
        assert!(verify_request(&h, "GET", "/p", ME, 10_000 + MAX_SKEW_SECS).is_ok());
        assert_eq!(
            verify_request(&h, "GET", "/p", ME, 10_000 + MAX_SKEW_SECS + 1),
            Err(IdentityError::Stale)
        );
        assert_eq!(
            verify_request(&h, "GET", "/p", ME, 10_000 - MAX_SKEW_SECS - 1),
            Err(IdentityError::Stale)
        );
    }

    #[test]
    fn garbage_keys_and_signatures_are_errors_not_panics() {
        assert!(verify("zz", b"m", "00").is_err());
        assert!(verify(&"00".repeat(32), b"m", &"00".repeat(64)).is_err());
        assert!(NodeKey::from_hex("nope").is_err());
        assert!(NodeKey::from_hex(&"é".repeat(32)).is_err());
    }

    #[test]
    fn the_key_is_created_once_and_private() {
        let d = tempfile::tempdir().unwrap();
        let tmp = d.path().join("tmp");
        let a = NodeKey::load_or_create(d.path(), &tmp).unwrap();
        let b = NodeKey::load_or_create(d.path(), &tmp).unwrap();
        assert_eq!(a.public_hex(), b.public_hex());
        assert_eq!(a.public_hex().len(), 64);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(d.path().join(KEY_FILE))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        // Nothing left behind in staging.
        assert_eq!(fs::read_dir(&tmp).unwrap().count(), 0);
        // A damaged key file is an error, never silently replaced.
        fs::write(d.path().join(KEY_FILE), "garbage").unwrap();
        assert!(NodeKey::load_or_create(d.path(), &tmp).is_err());
    }

    #[test]
    fn snapshot_signatures_are_bound_to_the_id_and_the_key() {
        let k = NodeKey::generate();
        let id = "ab".repeat(32);
        let sig = k.sign_snapshot(&id);
        assert!(verify_snapshot(&k.public_hex(), &id, &sig).is_ok());
        assert!(verify_snapshot(&k.public_hex(), &"cd".repeat(32), &sig).is_err());
        assert!(verify_snapshot(&NodeKey::generate().public_hex(), &id, &sig).is_err());
        // A request signature can never pass as a snapshot signature, or the other way round.
        let req = k.sign_request("GET", "/x", b"", 1, ME);
        assert!(verify_snapshot(&k.public_hex(), &id, &req.sig).is_err());
    }

    #[test]
    fn fingerprints_are_stable_and_readable() {
        let f = fingerprint(&"ab".repeat(32));
        assert_eq!(f.len(), 19);
        assert_eq!(f, fingerprint(&"ab".repeat(32)));
        assert_ne!(f, fingerprint(&"cd".repeat(32)));
    }
}
