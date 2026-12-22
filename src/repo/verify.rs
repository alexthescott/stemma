//! Integrity check: rehash everything reachable and report. The one repair is `quarantine`,
//! asked for separately (`stemma verify --repair`): it moves damaged objects aside, never deletes.

use super::{DataDir, ProjectId, Repo, RepoError};
use crate::model::{Hash, Hasher, Manifest, ManifestEntry, Snapshot};
use crate::store::{BlobStore, Located, LooseFileStore, StoreError};
use std::collections::HashSet;
use std::{fmt, fs, io};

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
    /// SQLite's own integrity check found damage in `meta.db` (its first lines).
    Database(String),
}

impl fmt::Display for Issue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Database(what) => write!(
                f,
                "meta.db is damaged: {what} (restore it from a backup: `stemma restore-store`)"
            ),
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

    /// Objects whose bytes no longer match their name, each once: what `quarantine` sets aside.
    pub fn damaged(&self) -> Vec<Hash> {
        let mut out: Vec<Hash> = self
            .issues
            .iter()
            .filter_map(|i| match i {
                Issue::CorruptSnapshotObject(id)
                | Issue::CorruptManifest { manifest: id, .. }
                | Issue::CorruptChunk { chunk: id, .. } => Some(*id),
                _ => None,
            })
            .collect();
        out.sort();
        out.dedup();
        out
    }
}

/// Where `quarantine` puts damaged objects, inside the data directory.
pub const QUARANTINE: &str = "quarantine";

/// Moves each of `ids` that still fails its hash into `<data_dir>/quarantine/`. A store never
/// rewrites an object that is there, so damage stays until it is moved aside. Nothing is deleted.
/// Returns the ids moved.
pub fn quarantine(dd: &DataDir, ids: &[Hash]) -> Result<Vec<Hash>, RepoError> {
    let store = LooseFileStore::new(dd.objects_dir(), dd.tmp_dir()).map_err(StoreError::from)?;
    let dir = dd.root().join(QUARANTINE);
    let mut moved = Vec::new();
    for id in ids {
        let path = match store.locate(id).map_err(StoreError::from)? {
            None => continue,
            Some(Located::Loose(path)) => path,
            Some(Located::BadPointer(pointer)) => {
                move_aside(&dir, &pointer, &format!("{}.extent", id.to_hex()))?;
                moved.push(*id);
                continue;
            }
            Some(Located::Extent {
                pointer,
                file,
                extent,
            }) => {
                // A range of a clone. The pointer goes aside (so the chunk can be stored again);
                // the clone itself too when its own bytes no longer match its name.
                if store.get(id).is_ok_and(|b| Hash::of(&b) == *id) {
                    continue;
                }
                if !hashes_to(&file, &extent.file)? {
                    move_aside(&dir, &file, &format!("{}.file", extent.file.to_hex()))?;
                }
                move_aside(&dir, &pointer, &format!("{}.extent", id.to_hex()))?;
                moved.push(*id);
                continue;
            }
        };
        if hashes_to(&path, id)? {
            continue;
        }
        move_aside(&dir, &path, &id.to_hex())?;
        moved.push(*id);
    }
    Ok(moved)
}

/// Whether the file at `path` hashes to `id`; a file already gone counts as matching (nothing to
/// move).
fn hashes_to(path: &std::path::Path, id: &Hash) -> Result<bool, RepoError> {
    let mut f = match fs::File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(true),
        Err(e) => return Err(StoreError::from(e).into()),
    };
    let mut h = Hasher::new();
    io::copy(&mut f, &mut h).map_err(StoreError::from)?;
    Ok(h.finalize() == *id)
}

/// Renames `path` into the quarantine folder as `name` (or `name.N` if taken). Never deletes.
fn move_aside(dir: &std::path::Path, path: &std::path::Path, name: &str) -> Result<(), RepoError> {
    fs::create_dir_all(dir).map_err(StoreError::from)?;
    let mut dest = dir.join(name);
    let mut n = 1;
    while fs::symlink_metadata(&dest).is_ok() {
        dest = dir.join(format!("{name}.{n}"));
        n += 1;
    }
    fs::rename(path, &dest).map_err(StoreError::from)?;
    Ok(())
}

/// Verifies one project's history, or every snapshot when `project` is `None`.
pub fn verify(repo: &Repo, project: Option<ProjectId>) -> Result<VerifyReport, RepoError> {
    let ids = match project {
        Some(p) => repo.project_snapshot_ids(p)?,
        None => repo.all_snapshot_ids()?,
    };
    let mut v = Verifier {
        repo,
        report: VerifyReport {
            snapshots: ids.len(),
            ..Default::default()
        },
        manifests_done: HashSet::new(),
        files_done: HashSet::new(),
        bad_chunks: HashSet::new(),
    };
    if project.is_none() {
        if let Some(damage) = repo.database_damage()? {
            v.report.issues.push(Issue::Database(damage));
        }
    }
    for (snapshot, signer) in repo.bad_signatures(&ids)? {
        v.report
            .issues
            .push(Issue::BadSignature { snapshot, signer });
    }
    for sid in ids {
        v.check_snapshot(&sid)?;
        let mid = repo.snapshot(&sid)?.snapshot.manifest_id;
        if !v.manifests_done.insert(mid) {
            continue;
        }
        let Some(manifest) = v.manifest(sid, mid)? else {
            continue;
        };
        for entry in manifest.entries() {
            if v.files_done.insert(entry.file_hash) {
                v.check_file(sid, entry)?;
            }
        }
    }
    Ok(v.report)
}

/// Walks the history once: each manifest and each file is checked the first time it is reached,
/// and each bad chunk is reported once.
struct Verifier<'r> {
    repo: &'r Repo,
    report: VerifyReport,
    manifests_done: HashSet<Hash>,
    files_done: HashSet<Hash>,
    bad_chunks: HashSet<Hash>,
}

impl Verifier<'_> {
    /// The snapshot object is there, hashes to its id, and says what the index says.
    fn check_snapshot(&mut self, sid: &Hash) -> Result<(), RepoError> {
        match self.repo.blobs().get(sid) {
            Err(StoreError::Missing(_)) => {
                self.report.issues.push(Issue::MissingSnapshotObject(*sid));
            }
            Err(StoreError::Corrupt(_)) => {
                self.report.issues.push(Issue::CorruptSnapshotObject(*sid));
            }
            Err(e) => return Err(e.into()),
            Ok(bytes) => match (Hash::of(&bytes) == *sid, Snapshot::decode(&bytes)) {
                (true, Ok(on_disk)) => {
                    if on_disk != self.repo.snapshot(sid)?.snapshot {
                        self.report.issues.push(Issue::IndexMismatch(*sid));
                    }
                }
                _ => self.report.issues.push(Issue::CorruptSnapshotObject(*sid)),
            },
        }
        Ok(())
    }

    /// The manifest `mid` of snapshot `sid`, or `None` (with the issue noted) when it is missing
    /// or damaged.
    fn manifest(&mut self, sid: Hash, mid: Hash) -> Result<Option<Manifest>, RepoError> {
        let bytes = match self.repo.blobs().get(&mid) {
            Err(StoreError::Missing(_)) => {
                self.report.issues.push(Issue::MissingManifest {
                    snapshot: sid,
                    manifest: mid,
                });
                return Ok(None);
            }
            // No bytes hash to a manifest id by accident, so this lands in the damaged arm below.
            Err(StoreError::Corrupt(_)) => Vec::new(),
            Err(e) => return Err(e.into()),
            Ok(bytes) => bytes,
        };
        if let (true, Ok(m)) = (Hash::of(&bytes) == mid, Manifest::decode(&bytes)) {
            Ok(Some(m))
        } else {
            self.report.issues.push(Issue::CorruptManifest {
                snapshot: sid,
                manifest: mid,
            });
            Ok(None)
        }
    }

    /// Every chunk of the file is there and intact, and together they make the recorded file.
    fn check_file(&mut self, sid: Hash, entry: &ManifestEntry) -> Result<(), RepoError> {
        let mut hasher = Hasher::new();
        let mut size = 0u64;
        let mut intact = true;
        for chunk in &entry.chunks {
            self.report.chunks_checked += 1;
            let problem = match self.repo.blobs().get(chunk) {
                Err(StoreError::Missing(_)) => Some(Issue::MissingChunk {
                    snapshot: sid,
                    path: entry.path.clone(),
                    chunk: *chunk,
                }),
                Err(StoreError::Corrupt(_)) => Some(corrupt(sid, entry, chunk)),
                Err(e) => return Err(e.into()),
                Ok(bytes) if Hash::of(&bytes) != *chunk => Some(corrupt(sid, entry, chunk)),
                Ok(bytes) => {
                    hasher.update(&bytes);
                    size += bytes.len() as u64;
                    None
                }
            };
            if let Some(issue) = problem {
                intact = false;
                if self.bad_chunks.insert(*chunk) {
                    self.report.issues.push(issue);
                }
            }
        }
        if intact && (hasher.finalize() != entry.file_hash || size != entry.size) {
            self.report.issues.push(Issue::FileMismatch {
                snapshot: sid,
                path: entry.path.clone(),
            });
        }
        Ok(())
    }
}

fn corrupt(snapshot: Hash, entry: &ManifestEntry, chunk: &Hash) -> Issue {
    Issue::CorruptChunk {
        snapshot,
        path: entry.path.clone(),
        chunk: *chunk,
    }
}
