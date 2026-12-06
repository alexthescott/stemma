use crate::model::Manifest;
pub use crate::repo::testkit::repo_named as node;
use crate::repo::Repo;

pub fn manifest(repo: &Repo, files: &[(&str, Vec<u8>)]) -> Manifest {
    let files: Vec<(&str, &[u8])> = files.iter().map(|(p, d)| (*p, &d[..])).collect();
    crate::repo::testkit::manifest(repo, &files)
}

/// `len` bytes that don't compress or chunk alike, different for each `seed`.
pub fn noise(len: usize, seed: u64) -> Vec<u8> {
    let mut x = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    (0..len)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 24).to_le_bytes()[0]
        })
        .collect()
}
