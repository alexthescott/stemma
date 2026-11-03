//! Integrity check: rehash everything reachable and report, never repair.

use super::{ProjectId, Repo, RepoError};
use crate::model::{Hash, Hasher, Manifest, Snapshot};
use crate::store::StoreError;
use std::collections::HashSet;
use std::fmt;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Issue {
    MissingSnapshotObject(Hash),
    CorruptSnapshotObject(Hash),
    /// The SQLite index disagrees with the snapshot object on disk.
    IndexMismatch(Hash),
    MissingManifest {
        snapshot: Hash,
        manifest: Hash,
    },
    CorruptManifest {
        snapshot: Hash,
        manifest: Hash,
    },
    MissingChunk {
        snapshot: Hash,
        path: String,
        chunk: Hash,
    },
    CorruptChunk {
        snapshot: Hash,
        path: String,
        chunk: Hash,
    },
    /// A stored signature does not verify for its snapshot (damage or tampering).
    BadSignature {
        snapshot: Hash,
        signer: String,
    },
    /// Chunks are individually fine but don't add up to the recorded file.
    FileMismatch {
        snapshot: Hash,
        path: String,
    },
}

impl fmt::Display for Issue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingSnapshotObject(s) => write!(f, "snapshot {s}: object file is missing"),
            Self::CorruptSnapshotObject(s) => write!(f, "snapshot {s}: object file is corrupt"),
            Self::IndexMismatch(s) => {
                write!(f, "snapshot {s}: database index disagrees with the object")
            }
            Self::MissingManifest { snapshot, manifest } => {
                write!(f, "snapshot {snapshot}: manifest {manifest} is missing")
            }
            Self::CorruptManifest { snapshot, manifest } => {
                write!(f, "snapshot {snapshot}: manifest {manifest} is corrupt")
            }
            Self::MissingChunk {
                snapshot,
                path,
                chunk,
            } => {
                write!(f, "snapshot {snapshot}: {path}: chunk {chunk} is missing")
            }
            Self::CorruptChunk {
                snapshot,
                path,
                chunk,
            } => {
                write!(f, "snapshot {snapshot}: {path}: chunk {chunk} is corrupt")
            }
            Self::BadSignature { snapshot, signer } => write!(
                f,
                "snapshot {snapshot}: a stored signature by {} does not verify",
                &signer[..signer.len().min(12)]
            ),
            Self::FileMismatch { snapshot, path } => {
                write!(
                    f,
                    "snapshot {snapshot}: {path}: chunks do not reassemble to the recorded file"
                )
            }
        }
    }
}

#[derive(Debug, Default)]
pub struct VerifyReport {
    pub snapshots: usize,
    pub chunks_checked: usize,
    pub issues: Vec<Issue>,
}

impl VerifyReport {
    pub fn is_ok(&self) -> bool {
        self.issues.is_empty()
    }
}

/// Verifies one project's history, or every snapshot when `project` is `None`.
pub fn verify(repo: &Repo, project: Option<ProjectId>) -> Result<VerifyReport, RepoError> {
    let ids = match project {
        Some(p) => repo.project_snapshot_ids(p)?,
        None => repo.all_snapshot_ids()?,
    };
    let blobs = repo.blobs();
    let mut report = VerifyReport {
        snapshots: ids.len(),
        ..Default::default()
    };
    for (snapshot, signer) in repo.bad_signatures(&ids)? {
        report.issues.push(Issue::BadSignature { snapshot, signer });
    }
    let mut manifests_done = HashSet::new();
    let mut files_done = HashSet::new();
    let mut bad_chunks = HashSet::new();

    for sid in ids {
        match blobs.get(&sid) {
            Err(StoreError::Missing(_)) => report.issues.push(Issue::MissingSnapshotObject(sid)),
            Err(e) => return Err(e.into()),
            Ok(bytes) => {
                let ok = Hash::of(&bytes) == sid;
                match (ok, Snapshot::decode(&bytes)) {
                    (true, Ok(on_disk)) => {
                        if on_disk != repo.snapshot(&sid)?.snapshot {
                            report.issues.push(Issue::IndexMismatch(sid));
                        }
                    }
                    _ => report.issues.push(Issue::CorruptSnapshotObject(sid)),
                }
            }
        }

        let mid = repo.snapshot(&sid)?.snapshot.manifest_id;
        if !manifests_done.insert(mid) {
            continue;
        }
        let manifest = match blobs.get(&mid) {
            Err(StoreError::Missing(_)) => {
                report.issues.push(Issue::MissingManifest {
                    snapshot: sid,
                    manifest: mid,
                });
                continue;
            }
            Err(e) => return Err(e.into()),
            Ok(bytes) => match (Hash::of(&bytes) == mid, Manifest::decode(&bytes)) {
                (true, Ok(m)) => m,
                _ => {
                    report.issues.push(Issue::CorruptManifest {
                        snapshot: sid,
                        manifest: mid,
                    });
                    continue;
                }
            },
        };

        for entry in manifest.entries() {
            if !files_done.insert(entry.file_hash) {
                continue;
            }
            let mut hasher = Hasher::new();
            let mut size = 0u64;
            let mut intact = true;
            for chunk in &entry.chunks {
                report.chunks_checked += 1;
                match blobs.get(chunk) {
                    Err(StoreError::Missing(_)) => {
                        intact = false;
                        if bad_chunks.insert(*chunk) {
                            report.issues.push(Issue::MissingChunk {
                                snapshot: sid,
                                path: entry.path.clone(),
                                chunk: *chunk,
                            });
                        }
                    }
                    Err(e) => return Err(e.into()),
                    Ok(bytes) if Hash::of(&bytes) != *chunk => {
                        intact = false;
                        if bad_chunks.insert(*chunk) {
                            report.issues.push(Issue::CorruptChunk {
                                snapshot: sid,
                                path: entry.path.clone(),
                                chunk: *chunk,
                            });
                        }
                    }
                    Ok(bytes) => {
                        hasher.update(&bytes);
                        size += bytes.len() as u64;
                    }
                }
            }
            if intact && (hasher.finalize() != entry.file_hash || size != entry.size) {
                report.issues.push(Issue::FileMismatch {
                    snapshot: sid,
                    path: entry.path.clone(),
                });
            }
        }
    }
    Ok(report)
}
