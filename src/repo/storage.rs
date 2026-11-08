//! How much room the store takes, and whether there is room for more.
//!
//! Chunks are shared between versions, forks and (after a pull) projects, so a project's size
//! can't be a plain sum of its files. Each project is reported as the bytes **only it** keeps
//! alive (`unique`: deleting the project would free them) and the bytes it **shares** with at least
//! one other project (`shared`). Bytes no project refers to (`unreferenced`) are what `stemma gc`
//! would collect.
//!
//! The accounting is read-only. The limit never deletes anything; it only refuses new data.

use super::{ProjectId, Repo, Result};
use crate::model::{Hash, Manifest};
use crate::store::{BlobStore, StoreError};
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

/// Free space kept back on the drive no matter what the limit says, so the database, previews and
/// the operating system itself can't be starved by a transfer.
pub const FREE_FLOOR_BYTES: u64 = 1 << 30;

/// Sizes the way drives are sold and Finder shows them (1 GB = 1,000,000,000 bytes), so a
/// 500 GB limit reads "500 GB" everywhere instead of "466 GB".
pub fn human_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = bytes as f64;
    let mut i = 0;
    while v >= 1000.0 && i < UNITS.len() - 1 {
        v /= 1000.0;
        i += 1;
    }
    if i == 0 {
        format!("{bytes} B")
    } else if v >= 100.0 {
        format!("{v:.0} {}", UNITS[i])
    } else {
        format!("{v:.1} {}", UNITS[i])
    }
}

/// What one project needs to be measured: its versions and the manifests they point at.
pub struct ProjectInputs {
    pub id: ProjectId,
    pub name: String,
    pub snapshots: Vec<Hash>,
    pub manifests: Vec<Hash>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct ProjectStorage {
    pub id: ProjectId,
    pub name: String,
    pub versions: usize,
    /// Everything the project refers to: `unique_bytes + shared_bytes`.
    pub total_bytes: u64,
    /// Bytes no other project refers to; deleting this project would free them.
    pub unique_bytes: u64,
    /// Bytes at least one other project (a fork, or a copy from a peer) also refers to.
    pub shared_bytes: u64,
    /// Objects the project refers to that this node does not hold (a partial copy).
    pub missing_objects: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct StorageReport {
    pub objects: usize,
    /// Every stored object.
    pub bytes: u64,
    /// Stored but referred to by no project: what `stemma gc` would remove.
    pub unreferenced_bytes: u64,
    pub projects: Vec<ProjectStorage>,
}

impl Repo {
    /// Every project with its versions, for [`compute`]. Quick (database only), so the repo lock
    /// is held briefly; the slow part (reading manifests and sizes off the drive) happens after.
    pub fn storage_inputs(&self) -> Result<Vec<ProjectInputs>> {
        let mut st = self
            .conn
            .prepare("SELECT id, name FROM projects ORDER BY name")?;
        let rows = st
            .query_map([], |r| {
                Ok((r.get::<_, ProjectId>(0)?, r.get::<_, String>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut projects = Vec::with_capacity(rows.len());
        for (id, name) in rows {
            // Reachable from the project's lines, so a fork counts the history it started from
            // even though those versions are filed under the project it was forked from.
            let snapshots = self.project_snapshot_ids(id)?;
            let mut manifests = Vec::with_capacity(snapshots.len());
            for s in &snapshots {
                manifests.push(self.snapshot(s)?.snapshot.manifest_id);
            }
            manifests.sort();
            manifests.dedup();
            projects.push(ProjectInputs {
                id,
                name,
                snapshots,
                manifests,
            });
        }
        Ok(projects)
    }
}

/// Measures the store. Reads every distinct manifest once and lists object sizes once.
pub fn compute(
    inputs: &[ProjectInputs],
    blobs: &dyn BlobStore,
) -> std::result::Result<StorageReport, StoreError> {
    let sizes: HashMap<Hash, u64> = blobs.list_sized()?.into_iter().collect();
    let mut chunk_lists: HashMap<Hash, Option<Arc<Vec<Hash>>>> = HashMap::new();
    let mut per_project: Vec<(HashSet<Hash>, usize)> = Vec::with_capacity(inputs.len());
    for p in inputs {
        let mut set: HashSet<Hash> = p.snapshots.iter().copied().collect();
        let mut missing = 0usize;
        for m in &p.manifests {
            let chunks = chunk_lists.entry(*m).or_insert_with(|| {
                let bytes = blobs.get(m).ok()?;
                let manifest = Manifest::decode(&bytes).ok()?;
                Some(Arc::new(
                    manifest
                        .entries()
                        .iter()
                        .flat_map(|e| e.chunks.iter().copied())
                        .collect(),
                ))
            });
            set.insert(*m);
            match chunks {
                Some(list) => set.extend(list.iter().copied()),
                None => missing += 1,
            }
        }
        missing += set.iter().filter(|h| !sizes.contains_key(*h)).count();
        per_project.push((set, missing));
    }
    let mut refs: HashMap<Hash, u32> = HashMap::new();
    for (set, _) in &per_project {
        for h in set {
            *refs.entry(*h).or_default() += 1;
        }
    }
    let size_of = |h: &Hash| sizes.get(h).copied().unwrap_or(0);
    let bytes: u64 = sizes.values().sum();
    let referenced: u64 = refs.keys().map(size_of).sum();
    let projects = inputs
        .iter()
        .zip(&per_project)
        .map(|(p, (set, missing))| {
            let (mut unique, mut shared) = (0u64, 0u64);
            for h in set {
                if refs.get(h).copied().unwrap_or(0) > 1 {
                    shared += size_of(h);
                } else {
                    unique += size_of(h);
                }
            }
            ProjectStorage {
                id: p.id,
                name: p.name.clone(),
                versions: p.snapshots.len(),
                total_bytes: unique + shared,
                unique_bytes: unique,
                shared_bytes: shared,
                missing_objects: *missing,
            }
        })
        .collect();
    Ok(StorageReport {
        objects: sizes.len(),
        bytes,
        unreferenced_bytes: bytes.saturating_sub(referenced),
        projects,
    })
}

/// The room left for new data: the configured limit, bytes in use, and the drive's free space.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Capacity {
    pub used: u64,
    pub limit: Option<u64>,
    pub drive_free: Option<u64>,
}

impl Capacity {
    /// Whether `incoming` more bytes fit. The message is shown to people, so it names the numbers
    /// and what to do about it.
    pub fn check(&self, incoming: u64) -> std::result::Result<(), String> {
        if let Some(limit) = self.limit {
            if self.used.saturating_add(incoming) > limit {
                return Err(format!(
                    "Not enough room: this needs {}, the store holds {} of its {} limit. Free space by \
                     deleting a project you no longer need (then `stemma gc --delete`), or raise the \
                     limit with `stemma storage --limit`.",
                    human_bytes(incoming),
                    human_bytes(self.used),
                    human_bytes(limit),
                ));
            }
        }
        if let Some(free) = self.drive_free {
            if incoming.saturating_add(FREE_FLOOR_BYTES) > free {
                return Err(format!(
                    "Not enough room on the drive: this needs {} and only {} is free (Stemma keeps {} back).",
                    human_bytes(incoming),
                    human_bytes(free),
                    human_bytes(FREE_FLOOR_BYTES),
                ));
            }
        }
        Ok(())
    }

    /// Bytes still available under the limit and the free-space floor (`None`: nothing limits it).
    pub fn room(&self) -> Option<u64> {
        let by_limit = self.limit.map(|l| l.saturating_sub(self.used));
        let by_drive = self.drive_free.map(|f| f.saturating_sub(FREE_FLOOR_BYTES));
        match (by_limit, by_drive) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }
}

/// Bytes the objects of a store take right now (a directory listing; slow on a huge drive, so
/// long-running callers cache it).
pub fn used_bytes(blobs: &dyn BlobStore) -> std::result::Result<u64, StoreError> {
    Ok(blobs.list_sized()?.iter().map(|(_, s)| s).sum())
}

/// Capacity as the CLI sees it: measured now.
pub fn capacity_now(
    blobs: &dyn BlobStore,
    limit: Option<u64>,
    data_dir: &std::path::Path,
) -> std::result::Result<Capacity, StoreError> {
    Ok(Capacity {
        used: used_bytes(blobs)?,
        limit,
        drive_free: crate::platform::disk_space(data_dir).map(|d| d.free),
    })
}

/// Reads a size such as `500GB`, `1.5 TB`, `200GiB`, `750000000` (bytes) or a bare `500`
/// (gigabytes, the unit drives are sold in). `GB` is decimal; `GiB` is binary.
pub fn parse_size(text: &str) -> std::result::Result<u64, String> {
    let t = text.trim();
    let split = t
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(t.len());
    let (num, unit) = t.split_at(split);
    let value: f64 = num
        .parse()
        .map_err(|_| format!("{text:?} is not a size; try 500GB or 1.5TB"))?;
    let unit = unit.trim().to_ascii_lowercase();
    let mult: f64 = match unit.as_str() {
        "" if num.contains('.') => 1e9,
        "" => {
            // A long bare number is bytes; a short one is gigabytes.
            if num.len() >= 7 {
                1.0
            } else {
                1e9
            }
        }
        "b" => 1.0,
        "kb" => 1e3,
        "mb" => 1e6,
        "gb" | "g" => 1e9,
        "tb" | "t" => 1e12,
        "kib" => 1024.0,
        "mib" => 1024.0 * 1024.0,
        "gib" => 1024.0 * 1024.0 * 1024.0,
        "tib" => 1024.0 * 1024.0 * 1024.0 * 1024.0,
        _ => {
            return Err(format!(
                "unknown unit {unit:?}; use KB, MB, GB, TB (or KiB, MiB, GiB, TiB)"
            ))
        }
    };
    let bytes = value * mult;
    if !bytes.is_finite() || bytes < 1.0 || bytes >= u64::MAX as f64 {
        return Err(format!("{text:?} is not a usable size"));
    }
    Ok(bytes as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_print_the_way_drives_are_sold() {
        assert_eq!(human_bytes(500_000_000_000), "500 GB");
        assert_eq!(human_bytes(1_500_000), "1.5 MB");
        assert_eq!(human_bytes(999), "999 B");
        assert_eq!(human_bytes(0), "0 B");
        assert_eq!(human_bytes(1_000_000_000_000), "1.0 TB");
    }

    #[test]
    fn sizes_are_read_in_the_units_people_type() {
        assert_eq!(parse_size("500GB"), Ok(500_000_000_000));
        assert_eq!(
            parse_size("500"),
            Ok(500_000_000_000),
            "a bare short number is GB"
        );
        assert_eq!(parse_size("1.5 TB"), Ok(1_500_000_000_000));
        assert_eq!(parse_size("200GiB"), Ok(200 * 1024 * 1024 * 1024));
        assert_eq!(
            parse_size("750000000"),
            Ok(750_000_000),
            "a long bare number is bytes"
        );
        assert!(parse_size("lots").is_err());
        assert!(parse_size("5 parsecs").is_err());
        assert!(parse_size("0GB").is_err());
        assert!(parse_size("").is_err());
    }

    use crate::model::ManifestEntry;
    use crate::repo::DataDir;
    use crate::store::ingest_reader;

    fn repo() -> (tempfile::TempDir, Repo) {
        let d = tempfile::tempdir().unwrap();
        let dd = DataDir::init(&d.path().join("s")).unwrap();
        (d, Repo::open(&dd).unwrap().with_clock(|| 1_700_000_000))
    }

    fn commit(r: &mut Repo, project: &str, line: &str, files: &[(&str, Vec<u8>)]) {
        let pid = r.project_id(project).unwrap();
        let entries = files
            .iter()
            .map(|(p, data)| {
                let rec = ingest_reader(r.blobs(), &data[..]).unwrap();
                ManifestEntry {
                    path: (*p).into(),
                    size: rec.size,
                    executable: false,
                    file_hash: rec.file_hash,
                    chunks: rec.chunks,
                }
            })
            .collect();
        let m = crate::model::Manifest::new(entries).unwrap();
        r.commit(pid, line, &m, "t", "m").unwrap();
    }

    fn measure(r: &Repo) -> StorageReport {
        compute(&r.storage_inputs().unwrap(), r.blobs()).unwrap()
    }

    #[test]
    fn unreferenced_bytes_are_what_gc_would_remove_and_projects_add_up() {
        let (_d, mut r) = repo();
        r.create_project("a").unwrap();
        commit(&mut r, "a", "main", &[("x.bin", vec![1u8; 100_000])]);
        let before = measure(&r);
        assert_eq!(before.unreferenced_bytes, 0);
        let p = &before.projects[0];
        assert_eq!((p.shared_bytes, p.unique_bytes), (0, p.total_bytes));
        assert_eq!(before.bytes, p.total_bytes);
        // A stray object nothing refers to (an abandoned upload) shows up as unreferenced only.
        r.blobs().put(&vec![9u8; 5000]).unwrap();
        let after = measure(&r);
        assert_eq!(after.unreferenced_bytes, 5000);
        assert_eq!(
            after.projects[0].total_bytes, p.total_bytes,
            "the project did not grow"
        );
        assert_eq!(after.bytes, before.bytes + 5000);
    }

    #[test]
    fn a_new_version_that_reuses_chunks_costs_only_its_new_bytes() {
        let (_d, mut r) = repo();
        r.create_project("a").unwrap();
        commit(&mut r, "a", "main", &[("song.bin", vec![5u8; 3_000_000])]);
        let one = measure(&r).projects[0].total_bytes;
        commit(
            &mut r,
            "a",
            "main",
            &[
                ("song.bin", vec![5u8; 3_000_000]),
                ("n.txt", b"hi".to_vec()),
            ],
        );
        let two = measure(&r);
        assert!(
            two.projects[0].total_bytes < one + 5000,
            "{} vs {one}",
            two.projects[0].total_bytes
        );
        assert_eq!(two.projects[0].versions, 2);
    }

    #[test]
    fn a_fork_shares_its_origins_history_and_a_missing_object_is_counted_not_fatal() {
        let (_d, mut r) = repo();
        let pid = r.create_project("a").unwrap();
        commit(&mut r, "a", "main", &[("x.bin", vec![1u8; 50_000])]);
        r.fork_project(pid, "main", "b").unwrap();
        let rep = measure(&r);
        let (a, b) = (&rep.projects[0], &rep.projects[1]);
        assert_eq!((a.unique_bytes, b.unique_bytes), (0, 0));
        assert_eq!(a.shared_bytes, b.shared_bytes);
        // Remove a chunk from under the store (a partial copy): it is reported, not a crash.
        let chunk = r
            .manifest_of(&r.line_head(pid, "main").unwrap().unwrap())
            .unwrap()
            .entries()[0]
            .chunks[0];
        r.blobs().delete(&chunk).unwrap();
        let rep = measure(&r);
        assert_eq!(rep.projects[0].missing_objects, 1);
    }

    #[test]
    fn the_limit_is_checked_with_the_numbers_in_the_message() {
        let c = Capacity {
            used: 400,
            limit: Some(500),
            drive_free: None,
        };
        assert!(c.check(100).is_ok(), "exactly at the limit fits");
        let err = c.check(101).unwrap_err();
        assert!(err.contains("limit"), "{err}");
        assert_eq!(c.room(), Some(100));
    }

    #[test]
    fn the_drive_floor_applies_even_without_a_limit() {
        let c = Capacity {
            used: 0,
            limit: None,
            drive_free: Some(FREE_FLOOR_BYTES + 10),
        };
        assert!(c.check(10).is_ok());
        assert!(c.check(11).unwrap_err().contains("drive"));
        assert_eq!(c.room(), Some(10));
        let unlimited = Capacity {
            used: 0,
            limit: None,
            drive_free: None,
        };
        assert!(unlimited.check(u64::MAX).is_ok());
        assert_eq!(unlimited.room(), None);
    }

    #[test]
    fn the_smaller_of_limit_and_drive_decides() {
        let c = Capacity {
            used: 0,
            limit: Some(10 * FREE_FLOOR_BYTES),
            drive_free: Some(3 * FREE_FLOOR_BYTES),
        };
        assert_eq!(c.room(), Some(2 * FREE_FLOOR_BYTES));
    }
}
