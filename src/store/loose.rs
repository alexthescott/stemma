//! One file per object at `objects/ab/cdef…`, written atomically.

use super::{BlobStore, ObjectStat, Put, StoreError};
use crate::locks::LockOrRecover;
use crate::model::Hash;
use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

/// A deferred object is flushed on its own once this many are waiting, or this many bytes.
const FLUSH_COUNT: usize = 256;
const FLUSH_BYTES: u64 = 128 << 20;
/// Threads used to fsync a batch. A flush waits on the device, not the CPU, and drives (USB
/// ones especially) do better with several requests in flight.
const SYNC_THREADS: usize = 8;

/// A chunk written to `tmp/` and flushed, but not yet renamed to its final path.
struct Pending {
    tmp: PathBuf,
    dest: PathBuf,
}

#[derive(Default)]
struct Deferred {
    items: HashMap<Hash, Pending>,
    bytes: u64,
}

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
    deferred: Mutex<Deferred>,
    /// Held for the whole of a flush. A caller whose objects were taken by someone else's
    /// in-progress flush waits here, so "barrier returned" always means "my objects are durable".
    flushing: Mutex<()>,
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
            deferred: Mutex::default(),
            flushing: Mutex::new(()),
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

    /// A new temp file of our own. A name already taken is left by an earlier process that had
    /// the same pid and crashed (counting restarts at 0 in every process): skip it, never open it.
    fn new_tmp(&self) -> io::Result<(PathBuf, File)> {
        let mut tries = 0;
        loop {
            let n = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = self.tmp.join(format!("{}-{n}.tmp", std::process::id()));
            match OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(f) => return Ok((path, f)),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists && tries < 10_000 => tries += 1,
                Err(e) => return Err(e),
            }
        }
    }

    /// Flushes and publishes every waiting object: fsync the files (in parallel), rename each
    /// into place, then fsync each shard folder once. An object that fails stays queued so the
    /// next barrier retries it, and the first error is returned.
    fn flush(&self) -> Result<(), StoreError> {
        let _flushing = self.flushing.lock_or_recover();
        let batch: Vec<(Hash, Pending)> = {
            let mut d = self.deferred.lock_or_recover();
            d.bytes = 0;
            d.items.drain().collect()
        };
        if batch.is_empty() {
            return Ok(());
        }
        // 1. File contents to disk. This must precede the rename: a rename that reaches the disk
        //    before the data would leave a torn object at its final path after a crash.
        let synced: Vec<io::Result<()>> = {
            let per = batch.len().div_ceil(SYNC_THREADS).max(1);
            std::thread::scope(|s| {
                let handles: Vec<_> = batch
                    .chunks(per)
                    .map(|part| {
                        s.spawn(move || {
                            part.iter()
                                .map(|(_, p)| {
                                    OpenOptions::new().write(true).open(&p.tmp)?.sync_all()
                                })
                                .collect::<Vec<_>>()
                        })
                    })
                    .collect();
                handles
                    .into_iter()
                    .flat_map(|h| h.join().expect("sync thread"))
                    .collect()
            })
        };
        // 2. Publish.
        let mut first_err: Option<io::Error> = None;
        let mut shards: HashSet<PathBuf> = HashSet::new();
        let mut retry: Vec<(Hash, Pending)> = Vec::new();
        for ((id, p), synced) in batch.into_iter().zip(synced) {
            let res = synced.and_then(|()| {
                let shard = p.dest.parent().expect("object path has a shard dir");
                fs::create_dir_all(shard)?;
                match fs::rename(&p.tmp, &p.dest) {
                    Ok(()) => {
                        shards.insert(shard.to_owned());
                        Ok(())
                    }
                    // Windows refuses to rename over an existing file; identical bytes are
                    // already there.
                    Err(_) if p.dest.is_file() => {
                        let _ = fs::remove_file(&p.tmp);
                        Ok(())
                    }
                    Err(e) => Err(e),
                }
            });
            if let Err(e) = res {
                first_err.get_or_insert(e);
                if p.tmp.is_file() {
                    retry.push((id, p));
                }
            }
        }
        for shard in &shards {
            sync_dir(shard);
        }
        if !retry.is_empty() {
            let mut d = self.deferred.lock_or_recover();
            for (id, p) in retry {
                d.items.insert(id, p);
            }
        }
        match first_err {
            None => Ok(()),
            Some(e) => Err(e.into()),
        }
    }
}

use crate::platform::sync_dir;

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
            let end = super::clamp_to(end, all.len());
            return Ok(all[super::clamp_to(start, end)..end].to_vec());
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

        let (tmp_path, mut f) = self.new_tmp()?;
        let written = f.write_all(bytes).and_then(|()| f.sync_all());
        drop(f); // closed before the rename: Windows refuses to rename an open file
        if let Err(e) = written {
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

    fn put_deferred(&self, bytes: &[u8]) -> Result<Put, StoreError> {
        let id = Hash::of(bytes);
        let dest = self.path_for(&id);
        if dest.is_file() && (touch(&dest).is_ok() || dest.is_file()) {
            return Ok(Put { id, created: false });
        }
        {
            let d = self.deferred.lock_or_recover();
            if d.items.contains_key(&id) {
                return Ok(Put { id, created: false });
            }
        }
        let (tmp_path, mut f) = self.new_tmp()?;
        let written = f.write_all(bytes);
        drop(f);
        if let Err(e) = written {
            let _ = fs::remove_file(&tmp_path);
            return Err(e.into());
        }
        let full = {
            let mut d = self.deferred.lock_or_recover();
            match d.items.entry(id) {
                std::collections::hash_map::Entry::Occupied(_) => {
                    // A concurrent caller queued the same bytes first.
                    drop(d);
                    let _ = fs::remove_file(&tmp_path);
                    return Ok(Put { id, created: false });
                }
                std::collections::hash_map::Entry::Vacant(v) => {
                    v.insert(Pending {
                        tmp: tmp_path,
                        dest,
                    });
                }
            }
            d.bytes += bytes.len() as u64;
            d.items.len() >= FLUSH_COUNT || d.bytes >= FLUSH_BYTES
        };
        if full {
            self.flush()?;
        }
        Ok(Put { id, created: true })
    }

    fn sync_barrier(&self) -> Result<(), StoreError> {
        self.flush()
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

    #[test]
    fn a_temp_file_left_by_an_earlier_process_with_the_same_pid_does_not_fail_a_write() {
        let d = tempfile::tempdir().unwrap();
        let store = LooseFileStore::new(d.path().join("objects"), d.path().join("tmp")).unwrap();
        // A crash leaves `{pid}-{n}.tmp`; after a reboot (or in a container, where the pid is
        // often the same every run) the next process starts counting at the same numbers.
        let next = TMP_COUNTER.load(Ordering::Relaxed);
        for n in next..next + 64 {
            fs::write(
                store.tmp.join(format!("{}-{n}.tmp", std::process::id())),
                b"torn",
            )
            .unwrap();
        }
        assert!(store.put(b"first write").unwrap().created);
        assert!(store.put_deferred(b"queued write").unwrap().created);
        store.sync_barrier().unwrap();
        assert_eq!(
            store.get(&Hash::of(b"queued write")).unwrap(),
            b"queued write"
        );
    }
}
