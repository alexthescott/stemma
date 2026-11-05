//! One file per object at `objects/ab/cdef…`, written atomically.

use super::{BlobStore, ObjectStat, Put, StoreError};
use crate::model::Hash;
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Sets a file's modified time to now.
fn touch(path: &Path) -> io::Result<()> {
    OpenOptions::new()
        .write(true)
        .open(path)?
        .set_modified(std::time::SystemTime::now())
}

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

pub struct LooseFileStore {
    objects: PathBuf,
    tmp: PathBuf,
    verify_on_read: bool,
}

impl LooseFileStore {
    /// `tmp` must be on the same filesystem as `objects` so `rename` is atomic.
    pub fn new(objects: impl Into<PathBuf>, tmp: impl Into<PathBuf>) -> io::Result<Self> {
        let (objects, tmp) = (objects.into(), tmp.into());
        fs::create_dir_all(&objects)?;
        fs::create_dir_all(&tmp)?;
        Ok(Self {
            objects,
            tmp,
            verify_on_read: false,
        })
    }

    pub fn with_verify_on_read(mut self, on: bool) -> Self {
        self.verify_on_read = on;
        self
    }

    pub(crate) fn path_for(&self, id: &Hash) -> PathBuf {
        let hex = id.to_hex();
        self.objects.join(&hex[..2]).join(&hex[2..])
    }
}

fn sync_dir(dir: &Path) {
    // Best effort: directories cannot be opened for fsync on Windows.
    #[cfg(unix)]
    if let Ok(d) = fs::File::open(dir) {
        let _ = d.sync_all();
    }
    #[cfg(not(unix))]
    let _ = dir;
}

impl BlobStore for LooseFileStore {
    fn has(&self, id: &Hash) -> Result<bool, StoreError> {
        Ok(self.path_for(id).is_file())
    }

    fn get(&self, id: &Hash) -> Result<Vec<u8>, StoreError> {
        let bytes = match fs::read(self.path_for(id)) {
            Ok(b) => b,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Err(StoreError::Missing(*id)),
            Err(e) => return Err(e.into()),
        };
        if self.verify_on_read && Hash::of(&bytes) != *id {
            return Err(StoreError::Corrupt(*id));
        }
        Ok(bytes)
    }

    fn get_range(&self, id: &Hash, start: u64, end: u64) -> Result<Vec<u8>, StoreError> {
        if self.verify_on_read {
            // Verifying needs the whole chunk anyway.
            let all = self.get(id)?;
            let end = (end as usize).min(all.len());
            return Ok(all[(start as usize).min(end)..end].to_vec());
        }
        let mut f = match fs::File::open(self.path_for(id)) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Err(StoreError::Missing(*id)),
            Err(e) => return Err(e.into()),
        };
        f.seek(SeekFrom::Start(start))?;
        let mut out = Vec::new();
        f.take(end.saturating_sub(start)).read_to_end(&mut out)?;
        Ok(out)
    }

    fn put(&self, bytes: &[u8]) -> Result<Put, StoreError> {
        let id = Hash::of(bytes);
        let dest = self.path_for(&id);
        if dest.is_file() {
            // Writing something that already exists counts as using it: refresh its age so a
            // reclaim/gc grace period protects it while a new snapshot is being assembled.
            // If it vanished since the check, fall through and store it again.
            if touch(&dest).is_ok() || dest.is_file() {
                return Ok(Put { id, created: false });
            }
        }

        let n = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp_path = self.tmp.join(format!("{}-{n}.tmp", std::process::id()));
        let write = || -> io::Result<()> {
            let mut f = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&tmp_path)?;
            f.write_all(bytes)?;
            f.sync_all()
        };
        if let Err(e) = write() {
            let _ = fs::remove_file(&tmp_path);
            return Err(e.into());
        }

        let shard = dest.parent().expect("object path has a shard dir");
        fs::create_dir_all(shard)?;
        match fs::rename(&tmp_path, &dest) {
            Ok(()) => {}
            // Windows refuses to rename over an existing file; a concurrent
            // writer already stored identical bytes, which is fine.
            Err(_) if dest.is_file() => {
                let _ = fs::remove_file(&tmp_path);
                return Ok(Put { id, created: false });
            }
            Err(e) => {
                let _ = fs::remove_file(&tmp_path);
                return Err(e.into());
            }
        }
        sync_dir(shard);
        Ok(Put { id, created: true })
    }

    fn delete(&self, id: &Hash) -> Result<bool, StoreError> {
        match fs::remove_file(self.path_for(id)) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e.into()),
        }
    }

    fn stat(&self, id: &Hash) -> Result<ObjectStat, StoreError> {
        match fs::metadata(self.path_for(id)) {
            Ok(m) => Ok(ObjectStat {
                size: m.len(),
                modified: m.modified()?,
            }),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Err(StoreError::Missing(*id)),
            Err(e) => Err(e.into()),
        }
    }

    fn list(&self) -> Result<Vec<Hash>, StoreError> {
        let mut out = Vec::new();
        for shard in fs::read_dir(&self.objects)? {
            let shard = shard?;
            let Some(prefix) = shard.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            if prefix.len() != 2 || !shard.file_type()?.is_dir() {
                continue;
            }
            for obj in fs::read_dir(shard.path())? {
                let name = obj?.file_name();
                if let Some(id) = name
                    .to_str()
                    .and_then(|rest| format!("{prefix}{rest}").parse::<Hash>().ok())
                {
                    out.push(id);
                }
            }
        }
        out.sort();
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, SystemTime};

    #[test]
    fn putting_an_existing_object_refreshes_its_age() {
        let d = tempfile::tempdir().unwrap();
        let store = LooseFileStore::new(d.path().join("objects"), d.path().join("tmp")).unwrap();
        let put = store.put(b"hello").unwrap();
        assert!(put.created);
        // Make it look old, as a chunk from long ago would.
        let path = store.path_for(&put.id);
        let old = SystemTime::now() - Duration::from_secs(7200);
        fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(old)
            .unwrap();

        let again = store.put(b"hello").unwrap();
        assert!(!again.created, "still deduplicated");
        let age = SystemTime::now()
            .duration_since(store.stat(&put.id).unwrap().modified)
            .unwrap();
        assert!(
            age < Duration::from_secs(60),
            "grace periods now protect it, got {age:?}"
        );
    }
}
