//! The node key and the request-signing scheme (pure: no clock, no network, no database).

pub mod export;
pub mod pq;
pub mod signin;

use crate::model::{from_hex as unhex_vec, to_hex as hex};
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use std::fmt;
use std::fs;
use std::io::Write;
use std::path::Path;

/// File in the data directory holding the node's secret seed (hex), mode 0600 on Unix.
pub const KEY_FILE: &str = "node.key";
/// The node's ML-DSA-87 seed (hex), beside [`KEY_FILE`] and kept the same way. Made at the first
/// start of a build that signs with ML-DSA; losing it later makes a new key peers do not trust.
pub const PQ_KEY_FILE: &str = "node.pq.key";
pub const MAX_SKEW_SECS: u64 = 300;
const SIGN_PREFIX: &str = "stemma-peer-v2";
/// The ML-DSA signature on a request signs the same fields under its own prefix.
const SIGN_PREFIX_PQ: &str = "stemma-peer-v3";
const BIND_PREFIX: &str = "stemma-key-bind-v1";
const NODE_ID_PREFIX: &str = "stemma-node-id-v1";
/// Audience before the nodes know each other's keys; a pairing proof is tied to a one-time code.
pub const PAIRING_AUDIENCE: &str = "pairing";

pub const HDR_NODE: &str = "x-stemma-node";
pub const HDR_TS: &str = "x-stemma-ts";
pub const HDR_NONCE: &str = "x-stemma-nonce";
pub const HDR_SIG: &str = "x-stemma-sig";
/// ML-DSA-87 over the same request (`docs/crypto.md`, "Node identity and binding").
/// Base64, unlike every other signature (hex), so it fits an 8 KB header line.
pub const HDR_SIG_PQ: &str = "x-stemma-sig-pq";

fn base64() -> base64::engine::GeneralPurpose {
    base64::engine::general_purpose::STANDARD
}
/// The hash of the body. Signed, so the signature can be checked before the body is read.
pub const HDR_BODY: &str = "x-stemma-body";

#[derive(Debug, PartialEq, Eq)]
pub enum IdentityError {
    Io(String),
    BadKey(String),
    BadSignature,
    Stale,
    /// A key tagged with an algorithm this build cannot verify (named, at most 16 characters).
    UnknownAlgorithm(String),
}

impl fmt::Display for IdentityError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "node key: {e}"),
            Self::BadKey(e) => write!(f, "node key is not valid: {e}"),
            Self::BadSignature => write!(f, "signature does not match"),
            Self::Stale => write!(f, "request time is too far from this node's clock"),
            Self::UnknownAlgorithm(a) => {
                write!(
                    f,
                    "signature algorithm {a:?} is not supported by this version"
                )
            }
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
    unhex_vec(s)?.try_into().ok()
}

/// The 64 hex digits a node is known by here: its Ed25519 public key or, once it has bound one, its
/// id (docs/crypto.md, "Node identity and binding"). Reads as `&str`, but a `&str` is never one:
/// text from outside goes through [`PubKey::parse`].
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize)]
pub struct PubKey(String);

impl PubKey {
    /// Keeps the text as it came: a key is compared and signed as written.
    pub fn parse(text: &str) -> Result<Self, IdentityError> {
        match unhex::<32>(text) {
            Some(_) => Ok(Self(text.to_owned())),
            None => Err(IdentityError::BadKey("public key".into())),
        }
    }

    /// One read back from the database, which takes only what was checked on its way in.
    pub(crate) fn stored(text: String) -> Self {
        Self(text)
    }

    #[cfg(test)]
    pub fn for_test(text: &str) -> Self {
        Self(text.to_owned())
    }
}

impl std::ops::Deref for PubKey {
    type Target = str;
    fn deref(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for PubKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Both of a node's keys: Ed25519, and ML-DSA-87 beside it (`docs/crypto.md`, "Signatures").
pub struct NodeKey {
    key: SigningKey,
    pq: pq::PqKey,
}

fn random_seed() -> [u8; 32] {
    let mut seed = [0u8; 32];
    getrandom::fill(&mut seed).expect("OS randomness unavailable");
    seed
}

/// Reads a 32-byte seed kept as hex in `root/file`, creating it the first time by write, sync
/// and rename from `tmp` (the store's staging directory), so a torn write never leaves half a key.
fn load_or_create_seed(root: &Path, tmp: &Path, file: &str) -> Result<[u8; 32], IdentityError> {
    let path = root.join(file);
    let parse = |t: &str| {
        unhex::<32>(t.trim())
            .ok_or_else(|| IdentityError::BadKey(format!("{file}: expected 64 hex digits")))
    };
    match fs::read_to_string(&path) {
        Ok(t) => return parse(&t),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(io(e)),
    }
    fs::create_dir_all(tmp).map_err(io)?;
    let staged = tmp.join(format!("{file}-{}", random_hex(6)));
    {
        let mut f = crate::platform::private_file(&staged, true).map_err(io)?;
        f.write_all(hex(&random_seed()).as_bytes()).map_err(io)?;
        f.write_all(b"\n").map_err(io)?;
        f.sync_all().map_err(io)?;
    }
    // Two processes racing to create the key: the first rename wins, both then read it.
    if path.exists() {
        let _ = fs::remove_file(&staged);
    } else {
        fs::rename(&staged, &path).map_err(io)?;
    }
    parse(&fs::read_to_string(&path).map_err(io)?)
}

/// The id of the node whose key files are in `root`, without creating any; `None` when either is
/// missing or unreadable.
pub fn stored_node_id(root: &Path) -> Option<String> {
    let seed = |file: &str| unhex::<32>(fs::read_to_string(root.join(file)).ok()?.trim());
    let (ed, pq) = (seed(KEY_FILE)?, seed(PQ_KEY_FILE)?);
    Some(
        NodeKey {
            key: SigningKey::from_bytes(&ed),
            pq: pq::PqKey::from_seed(pq),
        }
        .id(),
    )
}

impl NodeKey {
    #[cfg(test)]
    pub fn generate() -> Self {
        Self {
            key: SigningKey::from_bytes(&random_seed()),
            pq: pq::PqKey::generate(),
        }
    }

    /// Another node with `other`'s Ed25519 key and an ML-DSA key of its own: what someone who
    /// could forge Ed25519 would hold.
    #[cfg(test)]
    pub fn with_ed25519_of(other: &NodeKey) -> Self {
        Self {
            key: other.key.clone(),
            pq: pq::PqKey::generate(),
        }
    }

    /// `node.key` and `node.pq.key`, each made the first time it is missing.
    pub fn load_or_create(root: &Path, tmp: &Path) -> Result<Self, IdentityError> {
        let ed = load_or_create_seed(root, tmp, KEY_FILE)?;
        let pq = load_or_create_seed(root, tmp, PQ_KEY_FILE)?;
        Ok(Self {
            key: SigningKey::from_bytes(&ed),
            pq: pq::PqKey::from_seed(pq),
        })
    }

    /// `mldsa87:<hex>`.
    pub fn pq_public(&self) -> String {
        self.pq.public_tagged()
    }

    /// This node's name among nodes, from both its public keys; 64 hex digits.
    pub fn id(&self) -> String {
        node_id(&self.public_hex(), &self.pq_public())
    }

    /// Whether `s` names this node: its id, or its Ed25519 key, which named it before ids.
    pub fn is_me(&self, s: &str) -> bool {
        s == self.public_hex() || s == self.id()
    }

    /// The statement that ties this node's Ed25519 key to its ML-DSA key and id.
    pub fn binding(&self) -> Binding {
        let (ed, pq, id) = (self.public_hex(), self.pq_public(), self.id());
        let msg = binding_message(&ed, &pq, &id);
        Binding {
            sig: self.sign(msg.as_bytes()),
            sig_pq: self.sign_pq(msg.as_bytes()),
            id,
            ed25519: ed,
            mldsa87: pq,
        }
    }

    /// Returns hex.
    pub fn sign_pq(&self, msg: &[u8]) -> String {
        self.pq.sign(msg)
    }

    pub fn public_hex(&self) -> String {
        hex(self.key.verifying_key().as_bytes())
    }

    pub fn public_key(&self) -> PubKey {
        PubKey(self.public_hex())
    }

    /// Returns hex.
    pub fn sign(&self, msg: &[u8]) -> String {
        hex(&self.key.sign(msg).to_bytes())
    }

    /// Signs a snapshot id (64 hex digits) with the Ed25519 key; returns hex.
    pub fn sign_snapshot(&self, snapshot_hex: &str) -> String {
        self.sign(snapshot_signing_string(snapshot_hex).as_bytes())
    }

    /// Signs a snapshot id with the ML-DSA key; returns hex.
    pub fn sign_snapshot_pq(&self, snapshot_hex: &str) -> String {
        self.sign_pq(snapshot_message(Alg::MlDsa87, snapshot_hex).as_bytes())
    }

    /// Both signatures a node puts on a snapshot it vouches for, as `(signer, signature)`.
    pub fn snapshot_signatures(&self, snapshot_hex: &str) -> [(String, String); 2] {
        [
            (self.public_hex(), self.sign_snapshot(snapshot_hex)),
            (self.pq_public(), self.sign_snapshot_pq(snapshot_hex)),
        ]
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
        let fields = SignedFields {
            method,
            target,
            ts,
            nonce: &nonce,
            body_hash: &body,
            to,
        };
        let msg = fields.message(SIGN_PREFIX);
        let msg_pq = fields.message(SIGN_PREFIX_PQ);
        SignedHeaders {
            node: self.public_hex(),
            ts,
            sig: self.sign(msg.as_bytes()),
            sig_pq: Some(base64::Engine::encode(
                &base64(),
                self.pq.sign_bytes(msg_pq.as_bytes()),
            )),
            nonce,
            body,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignedHeaders {
    pub node: String,
    pub ts: u64,
    pub nonce: String,
    pub sig: String,
    /// ML-DSA-87 over the same fields, base64 ([`HDR_SIG_PQ`]); absent from a node older than
    /// ML-DSA.
    pub sig_pq: Option<String>,
    /// blake3 hex of the body.
    pub body: String,
}

pub struct SignFor<'a> {
    pub key: &'a NodeKey,
    pub to: &'a str,
}

/// The fields a request signature covers. Names the receiver (`to`), so a node cannot replay a
/// request it received to a third node.
struct SignedFields<'a> {
    method: &'a str,
    target: &'a str,
    ts: u64,
    nonce: &'a str,
    body_hash: &'a str,
    to: &'a str,
}

impl SignedFields<'_> {
    /// Wire format: changing a byte here breaks every peer that signs the old way.
    fn message(&self, prefix: &str) -> String {
        format!(
            "{prefix}\n{}\n{}\n{}\n{}\n{}\n{}",
            self.method.to_ascii_uppercase(),
            self.target,
            self.ts,
            self.nonce,
            self.body_hash,
            self.to,
        )
    }
}

/// A node's id: blake3 of `"stemma-node-id-v1\n<ed25519 hex>\n<mldsa87:hex>"`. Names no
/// algorithm, so a later change of key never has to rename a node.
pub fn node_id(ed25519: &str, mldsa87: &str) -> String {
    blake3::hash(format!("{NODE_ID_PREFIX}\n{ed25519}\n{mldsa87}").as_bytes())
        .to_hex()
        .to_string()
}

/// A node's statement that its Ed25519 key, ML-DSA key and id belong together, signed by both
/// keys. why: docs/crypto.md, "Node identity and binding"
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Binding {
    pub id: String,
    pub ed25519: String,
    pub mldsa87: String,
    pub sig: String,
    pub sig_pq: String,
}

fn binding_message(ed25519: &str, mldsa87: &str, id: &str) -> String {
    format!("{BIND_PREFIX}\n{ed25519}\n{mldsa87}\n{id}")
}

/// The statement is internally consistent and signed by both keys it names. Whether the
/// Ed25519 key is one this node trusts is the caller's question.
pub fn verify_binding(b: &Binding) -> Result<(), IdentityError> {
    if key_alg(&b.ed25519)? != Alg::Ed25519 || key_alg(&b.mldsa87)? != Alg::MlDsa87 {
        return Err(IdentityError::BadKey("binding keys".into()));
    }
    if node_id(&b.ed25519, &b.mldsa87) != b.id {
        return Err(IdentityError::BadKey("binding id".into()));
    }
    let msg = binding_message(&b.ed25519, &b.mldsa87, &b.id);
    verify(&b.ed25519, msg.as_bytes(), &b.sig)?;
    verify(&b.mldsa87, msg.as_bytes(), &b.sig_pq)
}

/// A signature algorithm. Keys name theirs; why: docs/encoding.md, "Key and signature algorithms"
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Alg {
    Ed25519,
    MlDsa87,
}

impl Alg {
    /// Every algorithm this build can verify.
    pub const SUPPORTED: &'static [Alg] = &[Alg::Ed25519, Alg::MlDsa87];

    pub fn name(self) -> &'static str {
        match self {
            Alg::Ed25519 => "ed25519",
            Alg::MlDsa87 => "mldsa87",
        }
    }

    pub fn from_name(name: &str) -> Option<Alg> {
        Alg::SUPPORTED.iter().copied().find(|a| a.name() == name)
    }

    /// What this build accepts, as sent to a peer.
    pub fn supported_names() -> Vec<String> {
        Alg::SUPPORTED.iter().map(|a| a.name().to_owned()).collect()
    }

    /// The algorithms a peer said it accepts, keeping only those this build knows. A peer that
    /// names none predates the list and accepts Ed25519 only.
    pub fn accepted_by(names: &[String]) -> Vec<Alg> {
        if names.is_empty() {
            return vec![Alg::Ed25519];
        }
        names.iter().filter_map(|n| Alg::from_name(n)).collect()
    }
}

/// The algorithm of a public key: 64 bare hex digits is Ed25519 (and is its only spelling, so a
/// key compares equal to itself everywhere it is stored); anything else is `<alg>:<hex>`.
pub fn key_alg(pubkey: &str) -> Result<Alg, IdentityError> {
    let Some((name, _)) = pubkey.split_once(':') else {
        return if pubkey.len() == 64 {
            Ok(Alg::Ed25519)
        } else {
            Err(IdentityError::BadKey("public key".into()))
        };
    };
    let plausible = !name.is_empty()
        && name.len() <= 16
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit());
    if !plausible {
        return Err(IdentityError::BadKey("public key".into()));
    }
    match Alg::from_name(name) {
        // Ed25519 is never tagged: `ed25519:<hex>` would be a second spelling of a bare key.
        Some(Alg::Ed25519) => Err(IdentityError::BadKey("public key".into())),
        Some(a) => Ok(a),
        None => Err(IdentityError::UnknownAlgorithm(name.to_owned())),
    }
}

/// Whether a signature by `pubkey` may be sent to a peer that accepts `accepted`.
pub fn sendable(pubkey: &str, accepted: &[Alg]) -> bool {
    key_alg(pubkey).is_ok_and(|a| accepted.contains(&a))
}

pub fn verify(pubkey: &str, msg: &[u8], sig_hex: &str) -> Result<(), IdentityError> {
    match key_alg(pubkey)? {
        Alg::Ed25519 => verify_ed25519(pubkey, msg, sig_hex),
        Alg::MlDsa87 => {
            let public = unhex_vec(&pubkey[pq::TAG.len()..])
                .ok_or_else(|| IdentityError::BadKey("public key".into()))?;
            let sig = unhex_vec(sig_hex).ok_or(IdentityError::BadSignature)?;
            if pq::verify(&public, msg, &sig) {
                Ok(())
            } else {
                Err(IdentityError::BadSignature)
            }
        }
    }
}

fn verify_ed25519(pubkey_hex: &str, msg: &[u8], sig_hex: &str) -> Result<(), IdentityError> {
    let pk = unhex::<32>(pubkey_hex).ok_or_else(|| IdentityError::BadKey("public key".into()))?;
    let pk = VerifyingKey::from_bytes(&pk).map_err(|e| IdentityError::BadKey(e.to_string()))?;
    let sig = unhex::<64>(sig_hex).ok_or(IdentityError::BadSignature)?;
    pk.verify(msg, &Signature::from_bytes(&sig))
        .map_err(|_| IdentityError::BadSignature)
}

/// What a node signs to vouch for a snapshot: only the snapshot's id, so the signature is
/// detached (stored beside the snapshot) and adding signing never changes any id.
pub fn snapshot_signing_string(snapshot_hex: &str) -> String {
    snapshot_message(Alg::Ed25519, snapshot_hex)
}

/// Each algorithm signs its own versioned message (`docs/encoding.md`, "Signatures").
pub fn snapshot_message(alg: Alg, snapshot_hex: &str) -> String {
    match alg {
        Alg::Ed25519 => format!("stemma-snapshot-v1\n{snapshot_hex}"),
        Alg::MlDsa87 => format!("stemma-snapshot-v2\n{snapshot_hex}"),
    }
}

pub fn verify_snapshot(
    pubkey: &str,
    snapshot_hex: &str,
    sig_hex: &str,
) -> Result<(), IdentityError> {
    let alg = key_alg(pubkey)?;
    verify(
        pubkey,
        snapshot_message(alg, snapshot_hex).as_bytes(),
        sig_hex,
    )
}

pub fn body_matches(h: &SignedHeaders, body: &[u8]) -> bool {
    blake3::hash(body).to_hex().as_str() == h.body
}

/// Does not see the body: call [`body_matches`] once it has been read.
pub fn verify_request(
    h: &SignedHeaders,
    method: &str,
    target: &str,
    to: &str,
    now: u64,
) -> Result<(), IdentityError> {
    verify_request_by(h, method, target, &[to], now, None)
}

/// [`verify_request`] for a known peer: `audiences` are the names this node answers to (its id
/// and its Ed25519 key), and once the peer's ML-DSA key is pinned (`pq`), the request must carry
/// a good ML-DSA signature too, so a forged Ed25519 signature alone gets nowhere.
pub fn verify_request_by(
    h: &SignedHeaders,
    method: &str,
    target: &str,
    audiences: &[&str],
    now: u64,
    pq: Option<&str>,
) -> Result<(), IdentityError> {
    if h.ts.abs_diff(now) > MAX_SKEW_SECS {
        return Err(IdentityError::Stale);
    }
    if h.nonce.len() < 16 || h.nonce.len() > 64 {
        return Err(IdentityError::BadSignature);
    }
    let fields_for = |to| SignedFields {
        method,
        target,
        ts: h.ts,
        nonce: &h.nonce,
        body_hash: &h.body,
        to,
    };
    let to = audiences
        .iter()
        .find(|to| {
            let msg = fields_for(to).message(SIGN_PREFIX);
            verify(&h.node, msg.as_bytes(), &h.sig).is_ok()
        })
        .ok_or(IdentityError::BadSignature)?;
    let Some(pq) = pq else {
        return Ok(());
    };
    let sig = h.sig_pq.as_deref().ok_or(IdentityError::BadSignature)?;
    let sig = base64::Engine::decode(&base64(), sig).map_err(|_| IdentityError::BadSignature)?;
    let msg = fields_for(to).message(SIGN_PREFIX_PQ);
    verify(pq, msg.as_bytes(), &hex(&sig))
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
    fn a_public_key_is_64_hex_digits_kept_as_written() {
        let own = NodeKey::generate().public_key();
        assert_eq!(PubKey::parse(&own).unwrap(), own);
        let upper = "AB".repeat(32);
        assert_eq!(&*PubKey::parse(&upper).unwrap(), upper);
        assert_eq!(serde_json::to_value(&own).unwrap(), own.to_string());
        for bad in [
            "",
            "alice",
            &"a".repeat(63),
            &"a".repeat(66),
            &"g".repeat(64),
        ] {
            assert!(PubKey::parse(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn the_signed_request_message_is_byte_for_byte_the_wire_format() {
        let fields = SignedFields {
            method: "get",
            target: "/api/peer/x?a=1",
            ts: 1000,
            nonce: "n0nce",
            body_hash: "b0dy",
            to: ME,
        };
        assert_eq!(
            fields.message(SIGN_PREFIX),
            "stemma-peer-v2\nGET\n/api/peer/x?a=1\n1000\nn0nce\nb0dy\nreceiver-key"
        );
        assert_eq!(
            fields.message(SIGN_PREFIX_PQ),
            "stemma-peer-v3\nGET\n/api/peer/x?a=1\n1000\nn0nce\nb0dy\nreceiver-key"
        );
    }

    #[test]
    fn a_signed_request_verifies_and_anything_changed_does_not() {
        let k = NodeKey::generate();
        let h = k.sign_request("get", "/api/peer/x?a=1", b"", 1000, ME);
        assert!(verify_request(&h, "GET", "/api/peer/x?a=1", ME, 1000).is_ok());
        assert_eq!(
            verify_request(&h, "GET", "/api/peer/y?a=1", ME, 1000),
            Err(IdentityError::BadSignature)
        );
        assert!(verify_request(&h, "GET", "/api/peer/x?a=2", ME, 1000).is_err());
        assert!(verify_request(&h, "POST", "/api/peer/x?a=1", ME, 1000).is_err());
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
    fn a_bare_key_is_ed25519_and_a_tagged_one_names_its_algorithm() {
        let k = NodeKey::generate().public_hex();
        assert_eq!(key_alg(&k), Ok(Alg::Ed25519));
        // One spelling per key: a tagged Ed25519 key would be a second one.
        assert!(matches!(
            key_alg(&format!("ed25519:{k}")),
            Err(IdentityError::BadKey(_))
        ));
        assert_eq!(key_alg("mldsa87:00ff"), Ok(Alg::MlDsa87));
        assert_eq!(
            key_alg("future9:00ff"),
            Err(IdentityError::UnknownAlgorithm("future9".into()))
        );
        for junk in [
            "",
            "abc",
            ":00",
            "ML-DSA:00",
            &format!("{}:00", "a".repeat(17)),
        ] {
            assert!(
                matches!(key_alg(junk), Err(IdentityError::BadKey(_))),
                "{junk}"
            );
        }
    }

    #[test]
    fn a_signature_by_an_unknown_algorithm_is_named_not_called_forged() {
        let k = NodeKey::generate();
        let sig = k.sign_snapshot(&"a".repeat(64));
        assert!(verify_snapshot(&k.public_hex(), &"a".repeat(64), &sig).is_ok());
        assert_eq!(
            verify_snapshot("future9:abcd", &"a".repeat(64), &sig),
            Err(IdentityError::UnknownAlgorithm("future9".into()))
        );
    }

    #[test]
    fn an_ml_dsa_signature_verifies_under_its_tagged_key_and_nowhere_else() {
        let k = NodeKey::generate();
        let sig = k.sign_pq(b"msg");
        assert!(verify(&k.pq_public(), b"msg", &sig).is_ok());
        assert_eq!(
            verify(&k.pq_public(), b"msh", &sig),
            Err(IdentityError::BadSignature)
        );
        let short = &k.pq_public()[..100];
        assert!(verify(short, b"msg", &sig).is_err());
        assert!(verify(&k.pq_public(), b"msg", "zz").is_err());
        // Neither key's signature passes for the other.
        assert!(verify(&k.public_hex(), b"msg", &sig).is_err());
        assert!(verify(&k.pq_public(), b"msg", &k.sign(b"msg")).is_err());
    }

    #[test]
    fn both_key_files_are_made_once_and_read_back_the_same() {
        let d = tempfile::tempdir().unwrap();
        let tmp = d.path().join("tmp");
        let a = NodeKey::load_or_create(d.path(), &tmp).unwrap();
        let b = NodeKey::load_or_create(d.path(), &tmp).unwrap();
        assert_eq!(a.public_hex(), b.public_hex());
        assert_eq!(a.pq_public(), b.pq_public());
        // A store from before ML-DSA has only node.key: it keeps that key and gains the other.
        std::fs::remove_file(d.path().join(PQ_KEY_FILE)).unwrap();
        let c = NodeKey::load_or_create(d.path(), &tmp).unwrap();
        assert_eq!(c.public_hex(), a.public_hex());
        assert_ne!(c.pq_public(), a.pq_public());
        assert!(d.path().join(PQ_KEY_FILE).exists());
    }

    #[test]
    fn a_peer_that_names_no_algorithms_accepts_ed25519_only() {
        assert_eq!(Alg::accepted_by(&[]), vec![Alg::Ed25519]);
        let named = vec!["future9".to_owned(), "ed25519".to_owned()];
        assert_eq!(Alg::accepted_by(&named), vec![Alg::Ed25519]);
        assert_eq!(Alg::accepted_by(&["future9".to_owned()]), Vec::<Alg>::new());
        let k = NodeKey::generate().public_hex();
        assert!(sendable(&k, &[Alg::Ed25519]));
        assert!(!sendable(&k, &[]));
        assert!(!sendable("future9:abcd", &[Alg::Ed25519]));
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
        assert!(verify(&format!("mldsa87:{}", "é".repeat(8)), b"m", "00").is_err());
        let d = tempfile::tempdir().unwrap();
        for bad in ["nope", &"é".repeat(32)] {
            std::fs::write(d.path().join(KEY_FILE), bad).unwrap();
            assert!(NodeKey::load_or_create(d.path(), &d.path().join("tmp")).is_err());
        }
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

    /// Made by ed25519-dalek 2.2.0 from the seed `[7; 32]`: keys and snapshot signatures already
    /// on disk must survive a library upgrade unchanged.
    #[test]
    fn keys_and_snapshot_signatures_match_those_made_by_earlier_releases() {
        const PUBLIC: &str = "ea4a6c63e29c520abef5507b132ec5f9954776aebebe7b92421eea691446d22c";
        const SIG: &str = "a37bc62c157b359873642a88051cf52c270864e90303c4fcacb0b1ba43bb926d\
                           5a273dfc94d394153ad4b9a9160f8a46faa161f9049825a3ca2a965253f88b09";
        let k = NodeKey {
            key: SigningKey::from_bytes(&[7; 32]),
            pq: pq::PqKey::generate(),
        };
        let id = "ab".repeat(32);
        assert_eq!(k.public_hex(), PUBLIC);
        assert_eq!(k.sign_snapshot(&id), SIG);
        assert!(verify_snapshot(PUBLIC, &id, SIG).is_ok());
    }

    #[test]
    fn fingerprints_are_stable_and_readable() {
        let f = fingerprint(&"ab".repeat(32));
        assert_eq!(f.len(), 19);
        assert_eq!(f, fingerprint(&"ab".repeat(32)));
        assert_ne!(f, fingerprint(&"cd".repeat(32)));
    }
}
