//! Remembered `(size, mtime) -> file_hash` for a folder snapshotted into a store, so an unchanged
//! file is not read again. Losing the cache only costs time. Rules:
//! docs/decisions/2026-12-01-ingest-snapshot-stat-cache.md

use crate::model::{Hash, Manifest, ManifestEntry};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io::Write;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// A file modified this recently may change again within the same timestamp tick, so it is not
/// remembered (git's "racily clean" rule, as in `client::scan`).
const RACY_WINDOW: Duration = Duration::from_secs(2);

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
struct Stat {
    size: u64,
    mtime_ns: u64,
    /// Hex, as everywhere outside the model.
    file_hash: String,
}

#[derive(Serialize, Deserialize, Default, Debug, PartialEq, Eq)]
pub struct StatCache {
    #[serde(default)]
    files: BTreeMap<String, Stat>,
}

impl StatCache {
    /// Empty when the file is missing or unreadable.
    pub fn load(path: &Path) -> Self {
        fs::read(path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    /// Written to a temporary name and renamed, so a crash leaves the old cache or the new one.
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        let dir = path.parent().unwrap_or(Path::new("."));
        fs::create_dir_all(dir)?;
        let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
        let written = serde_json::to_vec(self)
            .map_err(std::io::Error::other)
            .and_then(|bytes| {
                let mut f = fs::File::create(&tmp)?;
                f.write_all(&bytes)?;
                f.sync_all()
            })
            .and_then(|()| fs::rename(&tmp, path));
        if written.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        written
    }

    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }
}

/// What a snapshot may reuse instead of reading a file: the cache, checked against the line's
/// current head, whose chunks are known to be in the store.
pub struct Reuse<'a> {
    cache: &'a StatCache,
    previous: HashMap<&'a str, &'a ManifestEntry>,
    started: SystemTime,
}

impl<'a> Reuse<'a> {
    pub fn new(cache: &'a StatCache, previous: Option<&'a Manifest>, started: SystemTime) -> Self {
        let previous = previous
            .map(|m| m.entries().iter().map(|e| (e.path.as_str(), e)).collect())
            .unwrap_or_default();
        Self {
            cache,
            previous,
            started,
        }
    }

    #[cfg(test)]
    pub fn nothing() -> Self {
        static EMPTY: StatCache = StatCache {
            files: BTreeMap::new(),
        };
        Self::new(&EMPTY, None, SystemTime::now())
    }

    /// The previous entry for `rel`, when the file still has the size and mtime it had when that
    /// content was read.
    pub(super) fn unchanged(&self, rel: &str, size: u64, mtime_ns: u64) -> Option<&ManifestEntry> {
        let stat = self.cache.files.get(rel)?;
        if stat.size != size || stat.mtime_ns != mtime_ns {
            return None;
        }
        self.previous
            .get(rel)
            .copied()
            .filter(|e| e.size == size && e.file_hash.to_hex() == stat.file_hash)
    }

    /// The cache to save after this snapshot: every file in it, minus racily recent ones.
    pub(super) fn next(
        &self,
        files: impl IntoIterator<Item = (String, u64, u64, Hash)>,
    ) -> StatCache {
        let racy_after = self
            .started
            .checked_sub(RACY_WINDOW)
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |d| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX));
        StatCache {
            files: files
                .into_iter()
                .filter(|(_, _, mtime_ns, _)| *mtime_ns < racy_after)
                .map(|(rel, size, mtime_ns, file_hash)| {
                    (
                        rel,
                        Stat {
                            size,
                            mtime_ns,
                            file_hash: file_hash.to_hex(),
                        },
                    )
                })
                .collect(),
        }
    }
}
