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
