//! Nodes and project contents for the pull and push tests.

use crate::model::{Manifest, ManifestEntry};
use crate::repo::{DataDir, Repo};
use crate::store::ingest_reader;
use tempfile::TempDir;

/// A fresh node called `name`, with a fixed clock.
pub fn node(name: &str) -> (TempDir, Repo) {
    let dir = TempDir::new().unwrap();
    let dd = DataDir::init(&dir.path().join(name)).unwrap();
    let repo = Repo::open(&dd).unwrap().with_clock(|| 1_700_000_000);
    (dir, repo)
}

/// A manifest of `files`, their contents stored in `repo`.
pub fn manifest(repo: &Repo, files: &[(&str, Vec<u8>)]) -> Manifest {
    let entries = files
        .iter()
        .map(|(path, data)| {
            let rec = ingest_reader(repo.blobs(), &data[..]).unwrap();
            ManifestEntry {
                path: (*path).into(),
                size: rec.size,
                executable: false,
                file_hash: rec.file_hash,
                chunks: rec.chunks,
            }
        })
        .collect();
    Manifest::new(entries).unwrap()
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
