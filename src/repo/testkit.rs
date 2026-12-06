//! Stores and versions for tests.

use crate::model::{Hash, Manifest, ManifestEntry};
use crate::repo::{CommitInfo, DataDir, Repo};
use crate::store::ingest_reader;
use tempfile::TempDir;

/// A fresh store in a temp dir, its clock fixed.
pub fn repo() -> (TempDir, Repo) {
    repo_named("store")
}

/// [`repo`] with the store's folder named `name`.
pub fn repo_named(name: &str) -> (TempDir, Repo) {
    let dir = TempDir::new().unwrap();
    let dd = DataDir::init(&dir.path().join(name)).unwrap();
    let repo = Repo::open(&dd).unwrap().with_clock(|| 1_700_000_000);
    (dir, repo)
}

/// Stores `files` and returns the manifest that lists them.
pub fn manifest(repo: &Repo, files: &[(&str, &[u8])]) -> Manifest {
    let entries = files
        .iter()
        .map(|(path, data)| {
            let rec = ingest_reader(repo.blobs(), *data).unwrap();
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

/// A version's author and message: `by("Alex", "first")`.
pub fn by<'a>(author: &'a str, message: &'a str) -> CommitInfo<'a> {
    CommitInfo { author, message }
}

/// Commits `files` as the next version of `line`.
pub fn commit_files(r: &mut Repo, pid: i64, line: &str, files: &[(&str, &[u8])]) -> Hash {
    let m = manifest(r, files);
    r.commit(pid, line, &m, by("t", "m")).unwrap()
}
