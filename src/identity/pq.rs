//! ML-DSA-87 (FIPS 204, lattice-based) signatures through aws-lc-rs.
//! why: docs/decisions/2026-12-04-crypto-post-quantum.md
//!
//! A key is kept as its 32-byte seed, from which FIPS 204 derives the whole key pair, so the
//! seed is all that is ever stored or sealed.

use crate::model::to_hex as hex;
use aws_lc_rs::signature::{
    KeyPair, PqdsaKeyPair, UnparsedPublicKey, ML_DSA_87, ML_DSA_87_SIGNING,
};

pub const SEED_LEN: usize = 32;
pub const PUBLIC_LEN: usize = 2592;
pub const SIG_LEN: usize = 4627;
/// How a public key of this algorithm starts (`docs/encoding.md`, "Key and signature algorithms").
pub const TAG: &str = "mldsa87:";

pub struct PqKey {
    pair: PqdsaKeyPair,
    seed: [u8; SEED_LEN],
}

impl PqKey {
    pub fn from_seed(seed: [u8; SEED_LEN]) -> Self {
        // The only failure is a seed of the wrong length, which the type rules out.
        let pair = PqdsaKeyPair::from_seed(&ML_DSA_87_SIGNING, &seed)
            .expect("a 32-byte seed always makes an ML-DSA-87 key");
        Self { pair, seed }
    }

    pub fn generate() -> Self {
        let mut seed = [0u8; SEED_LEN];
        getrandom::fill(&mut seed).expect("OS randomness unavailable");
        Self::from_seed(seed)
    }

    pub fn seed(&self) -> &[u8; SEED_LEN] {
        &self.seed
    }

    /// `mldsa87:<hex>`.
    pub fn public_tagged(&self) -> String {
        format!("{TAG}{}", hex(self.pair.public_key().as_ref()))
    }

    /// Returns hex.
    pub fn sign(&self, msg: &[u8]) -> String {
        hex(&self.sign_bytes(msg))
    }

    pub fn sign_bytes(&self, msg: &[u8]) -> Vec<u8> {
        let mut sig = vec![0u8; SIG_LEN];
        let n = self
            .pair
            .sign(msg, &mut sig)
            .expect("the buffer is exactly ML-DSA-87's signature length");
        sig.truncate(n);
        sig
    }
}

/// `public` and `sig` are raw bytes; lengths are checked here.
pub fn verify(public: &[u8], msg: &[u8], sig: &[u8]) -> bool {
    public.len() == PUBLIC_LEN
        && sig.len() == SIG_LEN
        && UnparsedPublicKey::new(&ML_DSA_87, public)
            .verify(msg, sig)
            .is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unhex(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    #[test]
    fn a_signature_verifies_and_nothing_altered_does() {
        let k = PqKey::generate();
        let public = unhex(&k.public_tagged()[TAG.len()..]);
        assert_eq!(public.len(), PUBLIC_LEN);
        let sig = unhex(&k.sign(b"hello"));
        assert_eq!(sig.len(), SIG_LEN);
        assert!(verify(&public, b"hello", &sig));
        assert!(!verify(&public, b"hellO", &sig));
        let mut bent = sig.clone();
        bent[100] ^= 1;
        assert!(!verify(&public, b"hello", &bent));
        let other = unhex(&PqKey::generate().public_tagged()[TAG.len()..]);
        assert!(!verify(&other, b"hello", &sig));
        assert!(!verify(&public[1..], b"hello", &sig));
        assert!(!verify(&public, b"hello", &sig[1..]));
    }

    /// The node and user keys on disk are seeds: if the seed-to-key derivation ever changed,
    /// every stored key would turn into a different one. This pins it.
    #[test]
    fn a_seed_always_makes_the_same_key() {
        let k = PqKey::from_seed([7u8; SEED_LEN]);
        let id = blake3::hash(k.public_tagged().as_bytes()).to_hex();
        assert_eq!(id.as_str(), GOLDEN_PUBLIC_KEY_HASH);
        assert_eq!(
            PqKey::from_seed([7u8; SEED_LEN]).public_tagged(),
            k.public_tagged()
        );
    }

    /// blake3 of `mldsa87:<hex>` for seed [7; 32]. Checked against RustCrypto's independent
    /// `ml-dsa` 0.1.2 implementation of FIPS 204 KeyGen_internal (2026-12-04).
    const GOLDEN_PUBLIC_KEY_HASH: &str =
        "9451d6dac18f2a63bd20b0411aa79b53ce27e2db974c574397a6dddb46966b1f";
}
