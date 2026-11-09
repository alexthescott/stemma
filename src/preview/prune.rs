//! Retention for `previews/`: evict the oldest derived files until the cache
//! fits a size budget. Safe because previews are regenerable; the matching
//! `previews` rows are cleared so they get rebuilt on next view.

use crate::model::Hash;
use crate::repo::Repo;
use std::fs;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::time::SystemTime;

#[derive(Debug)]
pub struct Entry {
    pub path: PathBuf,
    pub content: Hash,
    pub kind: String,
    pub size: u64,
    pub modified: SystemTime,
}

#[derive(Debug, Default)]
pub struct PrunePlan {
    pub total_bytes: u64,
    pub total_files: usize,
    pub evict: Vec<Entry>,
}

impl PrunePlan {
    pub fn evict_bytes(&self) -> u64 {
        self.evict.iter().map(|e| e.size).sum()
    }
}

/// `<hex>.<kind>.<ext>` -> (content hash, kind). Anything else is not ours: leave it alone.
fn parse_name(name: &str) -> Option<(Hash, String)> {
    let mut parts = name.splitn(3, '.');
    let content = Hash::from_str(parts.next()?).ok()?;
    let kind = parts.next()?;
    parts.next()?;
    super::KINDS
        .contains(&kind)
        .then(|| (content, kind.to_owned()))
}

fn scan(dir: &Path) -> Vec<Entry> {
    let mut out = Vec::new();
    let Ok(shards) = fs::read_dir(dir) else {
        return out;
    };
    for shard in shards.flatten() {
        let Ok(ft) = shard.file_type() else { continue };
        if !ft.is_dir() {
            continue;
        }
        let Ok(files) = fs::read_dir(shard.path()) else {
            continue;
        };
        for f in files.flatten() {
            let Ok(meta) = f.metadata() else { continue };
            if !meta.is_file() {
                continue;
            }
            let name = f.file_name();
            let Some((content, kind)) = name.to_str().and_then(parse_name) else {
                continue;
            };
            out.push(Entry {
                path: f.path(),
                content,
                kind,
                size: meta.len(),
                modified: meta.modified().unwrap_or(SystemTime::UNIX_EPOCH),
            });
        }
    }
    out
}

/// What the cache holds for one kind of preview.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KindTotal {
    pub kind: String,
    pub files: usize,
    pub bytes: u64,
}

/// File counts and sizes per kind, in the order of [`super::KINDS`]; kinds with nothing are left out.
pub fn summarize(dir: &Path) -> Vec<KindTotal> {
    let entries = scan(dir);
    super::KINDS
        .iter()
        .filter_map(|kind| {
            let mine = entries.iter().filter(|e| e.kind == *kind);
            let (files, bytes) = mine.fold((0, 0), |(n, b), e| (n + 1, b + e.size));
            (files > 0).then(|| KindTotal {
                kind: (*kind).to_owned(),
                files,
                bytes,
            })
        })
        .collect()
}

/// Deletes the derived files (all of them, or one kind) without touching the database, so the
/// writer lock is not held while thousands of files go. Returns (files removed, bytes freed).
/// Only files named like previews are touched.
pub fn clear_files(dir: &Path, kind: Option<&str>) -> std::io::Result<(usize, u64)> {
    let (mut files, mut bytes) = (0, 0);
    for e in scan(dir)
        .into_iter()
        .filter(|e| kind.is_none_or(|k| e.kind == k))
    {
        match fs::remove_file(&e.path) {
            Ok(()) => {
                files += 1;
                bytes += e.size;
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(err),
        }
    }
    Ok((files, bytes))
}

/// Oldest-first eviction until the total is at most `max_bytes`.
pub fn plan(dir: &Path, max_bytes: u64) -> PrunePlan {
    let mut entries = scan(dir);
    let total_bytes = entries.iter().map(|e| e.size).sum();
    let total_files = entries.len();
    entries.sort_by(|a, b| a.modified.cmp(&b.modified).then(a.path.cmp(&b.path)));
    let mut remaining: u64 = total_bytes;
    let mut evict = Vec::new();
    for e in entries {
        if remaining <= max_bytes {
            break;
        }
        remaining -= e.size;
        evict.push(e);
    }
    PrunePlan {
        total_bytes,
        total_files,
        evict,
    }
}

/// Deletes the planned files and forgets their DB rows. Returns how many files were removed.
pub fn execute(repo: &mut Repo, plan: &PrunePlan) -> Result<usize, Box<dyn std::error::Error>> {
    let mut removed = 0;
    for e in &plan.evict {
        match fs::remove_file(&e.path) {
            Ok(()) => removed += 1,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(err.into()),
        }
        repo.preview_clear(&e.content, &e.kind)?;
    }
    Ok(removed)
}

/// Removes every derived preview of the given file contents (thumbnails, waveforms, proxies) and
/// forgets their DB rows. Used after a purge so nothing derived from erased files lingers.
/// Returns how many files were removed.
pub fn remove_contents(
    dir: &Path,
    repo: &mut Repo,
    contents: &std::collections::HashSet<Hash>,
) -> Result<usize, Box<dyn std::error::Error>> {
    let mut removed = 0;
    for e in scan(dir)
        .into_iter()
        .filter(|e| contents.contains(&e.content))
    {
        match fs::remove_file(&e.path) {
            Ok(()) => removed += 1,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(err.into()),
        }
    }
    for c in contents {
        for kind in super::KINDS {
            repo.preview_clear(c, kind)?;
        }
    }
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn put(dir: &Path, seed: u8, kind: &str, size: usize, age_secs: u64) -> PathBuf {
        let hex = Hash::of(&[seed]).to_hex();
        let shard = dir.join(&hex[..2]);
        fs::create_dir_all(&shard).unwrap();
        let path = shard.join(format!("{hex}.{kind}.jpg"));
        let f = fs::File::create(&path).unwrap();
        f.set_len(size as u64).unwrap();
        f.set_modified(SystemTime::now() - Duration::from_secs(age_secs))
            .unwrap();
        path
    }

    #[test]
    fn evicts_oldest_first_until_under_budget() {
        let tmp = tempfile::tempdir().unwrap();
        let old = put(tmp.path(), 1, "thumb256", 100, 300);
        let mid = put(tmp.path(), 2, "thumb256", 100, 200);
        let new = put(tmp.path(), 3, "thumb1024", 100, 100);
        let p = plan(tmp.path(), 150);
        assert_eq!((p.total_files, p.total_bytes), (3, 300));
        let paths: Vec<_> = p.evict.iter().map(|e| e.path.clone()).collect();
        assert_eq!(paths, vec![old, mid]);
        assert!(new.exists());
    }

    #[test]
    fn summarizes_and_clears_by_kind_leaving_foreign_files() {
        let tmp = tempfile::tempdir().unwrap();
        let wave = put(tmp.path(), 1, "waveform", 10, 5);
        let thumb = put(tmp.path(), 2, "thumb256", 100, 5);
        put(tmp.path(), 3, "thumb256", 50, 5);
        fs::write(tmp.path().join("stray.bin"), vec![0u8; 1000]).unwrap();
        let s = summarize(tmp.path());
        assert_eq!(
            s.iter()
                .map(|k| (k.kind.as_str(), k.files, k.bytes))
                .collect::<Vec<_>>(),
            vec![("thumb256", 2, 150), ("waveform", 1, 10)]
        );
        assert_eq!(clear_files(tmp.path(), Some("waveform")).unwrap(), (1, 10));
        assert!(!wave.exists() && thumb.exists());
        assert_eq!(clear_files(tmp.path(), None).unwrap(), (2, 150));
        assert!(tmp.path().join("stray.bin").exists());
    }

    #[test]
    fn nothing_to_do_when_under_budget_and_foreign_files_ignored() {
        let tmp = tempfile::tempdir().unwrap();
        put(tmp.path(), 1, "waveform", 10, 5);
        fs::create_dir_all(tmp.path().join("zz")).unwrap();
        fs::write(tmp.path().join("zz/notes.txt"), vec![0u8; 1000]).unwrap();
        fs::write(tmp.path().join("stray.bin"), vec![0u8; 1000]).unwrap();
        let p = plan(tmp.path(), 10);
        assert_eq!((p.total_files, p.evict.len()), (1, 0));
        assert_eq!(plan(tmp.path(), 0).evict.len(), 1);
    }
}
