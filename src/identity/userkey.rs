//! Per-user signing keys (pure). Sealing and attestation: docs/sync-model.md, user keys.
//! A user's snapshot signature proves who made it, not that they may do anything.

use super::pq::{PqKey, SEED_LEN};
use super::{snapshot_signing_string, verify, IdentityError, NodeKey};
use crate::model::to_hex as hex;
use argon2::Argon2;
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
use ed25519_dalek::{Signer, SigningKey};

/// v2 seals both seeds, Ed25519 then ML-DSA-87. No v1 key was ever stored: user keys were not
/// wired into anything before ML-DSA (`docs/sync-model.md`).
const SEAL_VERSION: &str = "v2";
const ATTEST_PREFIX: &str = "stemma-user-attest-v1";
/// Names both halves of the user's key; signed by the node's ML-DSA key.
const ATTEST_PREFIX_PQ: &str = "stemma-user-attest-v2";

#[derive(Debug, PartialEq, Eq)]
pub enum UserKeyError {
    /// Or the sealed key was altered, or belongs to another account.
    WrongPassword,
    BadFormat(String),
    Crypto(String),
}

impl std::fmt::Display for UserKeyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::WrongPassword => write!(f, "password does not open this account's signing key"),
            Self::BadFormat(e) => write!(f, "sealed signing key is not valid: {e}"),
            Self::Crypto(e) => write!(f, "signing key: {e}"),
        }
    }
}

impl std::error::Error for UserKeyError {}

/// Unlocked; never written to disk in this form. Ed25519 and ML-DSA-87, like a node's key; the
/// Ed25519 public key names the account's key.
pub struct UserKey {
    key: SigningKey,
    pq: PqKey,
}

impl UserKey {
    pub fn generate() -> Self {
        Self {
            key: SigningKey::from_bytes(&random_bytes::<32>()),
            pq: PqKey::generate(),
        }
    }

    /// `mldsa87:<hex>`.
    pub fn pq_public(&self) -> String {
        self.pq.public_tagged()
    }

    /// Both signatures this key puts on a snapshot, as `(signer, signature)`.
    pub fn snapshot_signatures(&self, snapshot_hex: &str) -> [(String, String); 2] {
        let pq_msg = super::snapshot_message(super::Alg::MlDsa87, snapshot_hex);
        [
            (self.public_hex(), self.sign_snapshot(snapshot_hex)),
            (self.pq_public(), self.pq.sign(pq_msg.as_bytes())),
        ]
    }

    pub fn public_hex(&self) -> String {
        hex(self.key.verifying_key().as_bytes())
    }

    /// Same signing string a node uses.
    pub fn sign_snapshot(&self, snapshot_hex: &str) -> String {
        let msg = snapshot_signing_string(snapshot_hex);
        hex(&self.key.sign(msg.as_bytes()).to_bytes())
    }

    /// The public key is bound in as associated data.
    pub fn seal(&self, password: &str) -> Result<String, UserKeyError> {
        let salt = random_bytes::<16>();
        let nonce = random_bytes::<12>();
        let public = self.public_hex();
        let aead = ChaCha20Poly1305::new(&derive(password, &salt)?);
        let mut seeds = self.key.to_bytes().to_vec();
        seeds.extend_from_slice(self.pq.seed());
        let ct = aead
            .encrypt(
                &Nonce::from(nonce),
                Payload {
                    msg: &seeds,
                    aad: public.as_bytes(),
                },
            )
            .map_err(|_| UserKeyError::Crypto("encryption failed".into()))?;
        Ok(format!(
            "{SEAL_VERSION}${}${}${}",
            hex(&salt),
            hex(&nonce),
            hex(&ct)
        ))
    }

    /// `public_hex` is the account's recorded key; a sealed key moved to another account fails.
    pub fn open(password: &str, sealed: &str, public_hex: &str) -> Result<Self, UserKeyError> {
        let parts: Vec<&str> = sealed.split('$').collect();
        let [ver, salt, nonce, ct] = parts[..] else {
            return Err(UserKeyError::BadFormat("wrong number of fields".into()));
        };
        if ver != SEAL_VERSION {
            return Err(UserKeyError::BadFormat(format!("unknown version {ver}")));
        }
        let salt: [u8; 16] = unhex(salt).ok_or_else(|| bad("salt"))?;
        let nonce: [u8; 12] = unhex(nonce).ok_or_else(|| bad("nonce"))?;
        let ct = unhex_vec(ct).ok_or_else(|| bad("ciphertext"))?;
        let aead = ChaCha20Poly1305::new(&derive(password, &salt)?);
        let seed = aead
            .decrypt(
                &Nonce::from(nonce),
                Payload {
                    msg: &ct,
                    aad: public_hex.as_bytes(),
                },
            )
            .map_err(|_| UserKeyError::WrongPassword)?;
        let seeds: [u8; 32 + SEED_LEN] = seed
            .try_into()
            .map_err(|_| UserKeyError::BadFormat("secret has the wrong length".into()))?;
        let (mut ed, mut pq) = ([0u8; 32], [0u8; SEED_LEN]);
        ed.copy_from_slice(&seeds[..32]);
        pq.copy_from_slice(&seeds[32..]);
        let key = SigningKey::from_bytes(&ed);
        if hex(key.verifying_key().as_bytes()) != public_hex {
            return Err(UserKeyError::WrongPassword);
        }
        let pq = PqKey::from_seed(pq);
        Ok(Self { key, pq })
    }
}

fn bad(what: &str) -> UserKeyError {
    UserKeyError::BadFormat(format!("bad {what}"))
}

fn derive(password: &str, salt: &[u8; 16]) -> Result<Key, UserKeyError> {
    let mut out = [0u8; 32];
    Argon2::default()
        .hash_password_into(password.as_bytes(), salt, &mut out)
        .map_err(|e| UserKeyError::Crypto(format!("key derivation: {e}")))?;
    Ok(Key::from(out))
}

pub fn attestation_message(node_pubkey: &str, user_pubkey: &str) -> String {
    format!("{ATTEST_PREFIX}\n{node_pubkey}\n{user_pubkey}\n")
}

pub fn attest(node: &NodeKey, user_pubkey: &str) -> String {
    let node_pub = node.public_hex();
    node.sign(attestation_message(&node_pub, user_pubkey).as_bytes())
}

pub fn attestation_message_pq(node_pubkey: &str, user_pubkey: &str, user_pq: &str) -> String {
    format!("{ATTEST_PREFIX_PQ}\n{node_pubkey}\n{user_pubkey}\n{user_pq}\n")
}

/// The node's ML-DSA attestation that both halves of a user's key are its user's.
pub fn attest_pq(node: &NodeKey, user_pubkey: &str, user_pq: &str) -> String {
    node.sign_pq(attestation_message_pq(&node.public_hex(), user_pubkey, user_pq).as_bytes())
}

pub fn verify_attestation_pq(
    node_pubkey: &str,
    node_pq: &str,
    user_pubkey: &str,
    user_pq: &str,
    sig: &str,
) -> Result<(), IdentityError> {
    verify(
        node_pq,
        attestation_message_pq(node_pubkey, user_pubkey, user_pq).as_bytes(),
        sig,
    )
}

pub fn verify_attestation(
    node_pubkey: &str,
    user_pubkey: &str,
    sig: &str,
) -> Result<(), IdentityError> {
    verify(
        node_pubkey,
        attestation_message(node_pubkey, user_pubkey).as_bytes(),
        sig,
    )
}

fn random_bytes<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    getrandom::fill(&mut b).expect("OS randomness unavailable");
    b
}

fn unhex<const N: usize>(s: &str) -> Option<[u8; N]> {
    unhex_vec(s)?.try_into().ok()
}

fn unhex_vec(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) || !s.bytes().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::verify_snapshot;

    #[test]
    fn seal_then_open_with_right_password() {
        let k = UserKey::generate();
        let sealed = k.seal("correct horse").unwrap();
        let back = UserKey::open("correct horse", &sealed, &k.public_hex()).unwrap();
        assert_eq!(back.public_hex(), k.public_hex());
        assert_eq!(
            back.pq_public(),
            k.pq_public(),
            "the ML-DSA key is sealed too"
        );
        assert_eq!(back.sign_snapshot("ab"), k.sign_snapshot("ab"));
        assert!(sealed.starts_with("v2$"));
    }

    #[test]
    fn wrong_password_is_refused() {
        let k = UserKey::generate();
        let sealed = k.seal("one").unwrap();
        assert_eq!(
            UserKey::open("two", &sealed, &k.public_hex()).err(),
            Some(UserKeyError::WrongPassword)
        );
    }

    #[test]
    fn sealed_key_cannot_be_moved_to_another_account() {
        let a = UserKey::generate();
        let b = UserKey::generate();
        let sealed = a.seal("pw").unwrap();
        assert_eq!(
            UserKey::open("pw", &sealed, &b.public_hex()).err(),
            Some(UserKeyError::WrongPassword)
        );
    }

    #[test]
    fn tampered_ciphertext_is_refused() {
        let k = UserKey::generate();
        let sealed = k.seal("pw").unwrap();
        let mut parts: Vec<String> = sealed.split('$').map(String::from).collect();
        let last = parts[3].pop().unwrap();
        parts[3].push(if last == '0' { '1' } else { '0' });
        let tampered = parts.join("$");
        assert_eq!(
            UserKey::open("pw", &tampered, &k.public_hex()).err(),
            Some(UserKeyError::WrongPassword)
        );
    }

    #[test]
    fn malformed_sealed_text_is_a_format_error() {
        let k = UserKey::generate();
        // v1 (Ed25519 only) was never written; it is refused like any unknown version.
        for bad_text in ["", "v2$aa", "v9$00$00$00", "v2$zz$00$00", "v1$00$00$00"] {
            assert!(matches!(
                UserKey::open("pw", bad_text, &k.public_hex()),
                Err(UserKeyError::BadFormat(_))
            ));
        }
    }

    #[test]
    fn attestation_holds_only_for_its_node_and_user() {
        let node = NodeKey::generate();
        let other_node = NodeKey::generate();
        let user = UserKey::generate().public_hex();
        let sig = attest(&node, &user);
        assert!(verify_attestation(&node.public_hex(), &user, &sig).is_ok());
        assert!(verify_attestation(&other_node.public_hex(), &user, &sig).is_err());
        let someone_else = UserKey::generate().public_hex();
        assert!(verify_attestation(&node.public_hex(), &someone_else, &sig).is_err());
    }

    #[test]
    fn user_signature_verifies_for_its_snapshot_only() {
        let k = UserKey::generate();
        let id = "11".repeat(32);
        let sig = k.sign_snapshot(&id);
        assert!(verify_snapshot(&k.public_hex(), &id, &sig).is_ok());
        assert!(verify_snapshot(&k.public_hex(), &"22".repeat(32), &sig).is_err());
        let other = UserKey::generate().public_hex();
        assert!(verify_snapshot(&other, &id, &sig).is_err());
        for (signer, sig) in k.snapshot_signatures(&id) {
            assert!(
                verify_snapshot(&signer, &id, &sig).is_ok(),
                "{}",
                &signer[..8]
            );
            assert!(verify_snapshot(&signer, &"22".repeat(32), &sig).is_err());
        }
    }
}
