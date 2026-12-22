//! One file per object at `objects/ab/cdef…`, written atomically. A chunk may instead be a range
//! of a file object (`files/ab/…`, a copy-on-write clone of a whole file) named by an extent
//! pointer (`extents/ab/…`); callers see the same ids either way.
//! Why: docs/decisions/2026-12-13-store-clone-file-objects.md.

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
/// fsync waits on the device; drives (USB especially) do better with several requests in flight.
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

fn touch(path: &Path) -> io::Result<()> {
    OpenOptions::new()
        .write(true)
        .open(path)?
        .set_modified(std::time::SystemTime::now())
}

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

pub struct LooseFileStore {
    objects: PathBuf,
    /// Siblings of `objects`: clones of whole files, and the pointers into them.
    files: PathBuf,
    extents: PathBuf,
    tmp: PathBuf,
    verify_on_read: bool,
    clones: bool,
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
        let root = objects
            .parent()
            .map_or_else(PathBuf::new, Path::to_path_buf);
        Ok(Self {
            files: root.join(super::extent::FILES_DIR),
            extents: root.join(super::extent::EXTENTS_DIR),
            objects,
            tmp,
            verify_on_read: false,
            clones: true,
            deferred: Mutex::default(),
            flushing: Mutex::new(()),
        })
    }

    pub fn with_verify_on_read(mut self, on: bool) -> Self {
        self.verify_on_read = on;
        self
    }

    /// Off: never clone, every file is stored as chunks (`clone_files = false` in config.toml).
    pub fn with_clones(mut self, on: bool) -> Self {
        self.clones = on;
        self
    }

    pub(crate) fn path_for(&self, id: &Hash) -> PathBuf {
        sharded(&self.objects, id)
    }

    pub(crate) fn extent_path(&self, id: &Hash) -> PathBuf {
        sharded(&self.extents, id)
    }

    pub(crate) fn file_path(&self, file_hash: &Hash) -> PathBuf {
        sharded(&self.files, file_hash)
    }

    /// Where `id` lives, or `None` when this store does not hold it.
    pub fn locate(&self, id: &Hash) -> io::Result<Option<Located>> {
        let loose = self.path_for(id);
        if loose.is_file() {
            return Ok(Some(Located::Loose(loose)));
        }
        let pointer = self.extent_path(id);
        match fs::read(&pointer) {
            Ok(bytes) => {
                let Some(extent) = Extent::decode(&bytes) else {
                    return Ok(Some(Located::BadPointer(pointer)));
                };
                Ok(Some(Located::Extent {
                    file: self.file_path(&extent.file),
                    pointer,
                    extent,
                }))
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// The bytes of an extent, `[start, end)` within it, clamped to its length.
    fn read_extent(
        &self,
        id: &Hash,
        x: &Extent,
        start: u64,
        end: u64,
    ) -> Result<Vec<u8>, StoreError> {
        let mut f = match File::open(self.file_path(&x.file)) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Err(StoreError::Missing(*id)),
            Err(e) => return Err(e.into()),
        };
        let end = end.min(x.len);
        let start = start.min(end);
        f.seek(SeekFrom::Start(x.offset + start))?;
        let mut out = Vec::with_capacity(super::clamp_to(end - start, usize::MAX));
        f.take(end - start).read_to_end(&mut out)?;
        if out.len() as u64 != end - start {
            // The file object is shorter than its pointers say: damaged.
            return Err(StoreError::Corrupt(*id));
        }
        Ok(out)
    }

    /// Every file object, with its size and when it last changed (gc's grace period).
    pub fn file_objects(&self) -> io::Result<Vec<(Hash, u64, std::time::SystemTime)>> {
        let mut out = Vec::new();
        for id in list_sharded(&self.files)? {
            match fs::metadata(self.file_path(&id)) {
                Ok(m) => out.push((id, m.len(), m.modified()?)),
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
        }
        Ok(out)
    }

    /// The file objects some extent pointer names.
    fn referenced_files(&self) -> io::Result<HashSet<Hash>> {
        let mut out = HashSet::new();
        for id in list_sharded(&self.extents)? {
            match fs::read(self.extent_path(&id)) {
                // A damaged pointer protects nothing it can name; verify reports it.
                Ok(b) => out.extend(Extent::decode(&b).map(|x| x.file)),
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
        }
        Ok(out)
    }

    /// Stores `src` as a clone when this store and `src` can share blocks: chunked and hashed from
    /// the clone (so a file still being written cannot change under us), with an extent pointer
    /// for each chunk the store did not already hold. `None` when cloning is off or impossible
    /// here; the caller then reads the file into chunks as before. Pointers are durable only after
    /// [`BlobStore::sync_barrier`].
    pub fn ingest_clone(&self, src: &Path) -> Result<Option<super::FileRecord>, StoreError> {
        if !self.clones {
            return Ok(None);
        }
        let (staged, _) = self.new_tmp_name("clone")?;
        match crate::platform::clone::clone_file(src, &staged)? {
            crate::platform::clone::Cloned::Unsupported => return Ok(None),
            crate::platform::clone::Cloned::Yes => {}
        }
        let res = self.adopt_clone(&staged);
        if res.is_err() {
            let _ = make_writable(&staged);
            let _ = fs::remove_file(&staged);
        }
        res.map(Some)
    }

    fn adopt_clone(&self, staged: &Path) -> Result<super::FileRecord, StoreError> {
        let (file_hash, parts, size) = self.prepare_clone(staged)?;
        self.place_file_object(staged, &file_hash)?;
        // The file object is durable before any pointer names it.
        for &(id, offset, len) in &parts {
            if self.path_for(&id).is_file() {
                let _ = touch(&self.path_for(&id));
                continue;
            }
            let pointer = self.extent_path(&id);
            if pointer.is_file() && touch(&pointer).is_ok() {
                continue;
            }
            let x = Extent {
                file: file_hash,
                offset,
                len,
            };
            self.queue(id, &x.encode(), pointer)?;
        }
        Ok(super::FileRecord {
            size,
            file_hash,
            chunks: parts.into_iter().map(|p| p.0).collect(),
        })
    }

    /// Starts gc's grace period on a fresh clone and chunks it: (file hash, (chunk, offset, len)
    /// in order, size).
    fn prepare_clone(&self, staged: &Path) -> Result<Chunked, StoreError> {
        let meta = fs::symlink_metadata(staged)?;
        if !meta.file_type().is_file() {
            return Err(StoreError::Io(io::Error::new(
                io::ErrorKind::InvalidData,
                "a clone that is not a regular file",
            )));
        }
        // A clone keeps the source's modified time (and, on a Mac, its permissions, so it may be
        // read-only); ours starts gc's grace period now.
        touch_any(staged)?;
        File::open(staged)?.sync_all()?;
        let (file_hash, parts, size) = chunk_ranges(File::open(staged)?)?;
        if size != meta.len() {
            return Err(StoreError::Io(io::Error::other(
                "the clone changed while it was being read",
            )));
        }
        Ok((file_hash, parts, size))
    }

    /// Moves a prepared clone to `files/` (or drops it when that file object exists already).
    fn place_file_object(&self, staged: &Path, file_hash: &Hash) -> Result<(), StoreError> {
        let dest = self.file_path(file_hash);
        let Some(shard) = dest.parent() else {
            return Err(StoreError::Io(io::Error::other(
                "file object path has no shard",
            )));
        };
        fs::create_dir_all(shard)?;
        if dest.is_file() {
            // Identical bytes are already a file object; refresh its age so a sweep running now
            // cannot take it before our pointers land.
            touch_any(&dest)?;
            let _ = make_writable(staged);
            fs::remove_file(staged)?;
        } else {
            read_only(staged)?;
            match fs::rename(staged, &dest) {
                Ok(()) => sync_dir(shard),
                Err(_) if dest.is_file() => {
                    let _ = make_writable(staged);
                    let _ = fs::remove_file(staged);
                }
                Err(e) => return Err(e.into()),
            }
        }
        Ok(())
    }

    /// Reclaim: when the file at `src` holds content `wanted` says the store keeps, makes it a
    /// clone and replaces each loose chunk of it by a pointer into that clone, freeing the loose
    /// copies. With `apply` false, only reads `src` and reports what would be freed. A pointer is
    /// durable and read back before its loose chunk goes, so a crash leaves both, never neither.
    /// Why: docs/decisions/2026-12-13-store-clone-file-objects.md, "Reclaiming space".
    pub fn share_space_with(
        &self,
        src: &Path,
        wanted: &dyn Fn(&Hash) -> bool,
        apply: bool,
    ) -> Result<Sharing, StoreError> {
        if !apply {
            let (file_hash, parts, _) = chunk_ranges(File::open(src)?)?;
            if !wanted(&file_hash) {
                return Ok(Sharing::NotStored);
            }
            let (n, bytes) = self.loose_among(&parts);
            return Ok(Sharing::Would { chunks: n, bytes });
        }
        if !self.clones {
            return Ok(Sharing::CannotClone);
        }
        let (staged, _) = self.new_tmp_name("clone")?;
        if crate::platform::clone::clone_file(src, &staged)?
            == crate::platform::clone::Cloned::Unsupported
        {
            return Ok(Sharing::CannotClone);
        }
        let prepared = self.prepare_clone(&staged);
        let (file_hash, parts, _) = match prepared {
            Ok(p) => p,
            Err(e) => {
                let _ = make_writable(&staged);
                let _ = fs::remove_file(&staged);
                return Err(e);
            }
        };
        if !wanted(&file_hash) {
            let _ = make_writable(&staged);
            let _ = fs::remove_file(&staged);
            return Ok(Sharing::NotStored);
        }
        self.place_file_object(&staged, &file_hash)?;
        let mut swapped: Vec<(Hash, Extent)> = Vec::new();
        for &(id, offset, len) in &parts {
            if !self.path_for(&id).is_file() || swapped.iter().any(|(s, _)| *s == id) {
                continue;
            }
            let x = Extent {
                file: file_hash,
                offset,
                len,
            };
            let pointer = self.extent_path(&id);
            if !pointer.is_file() {
                self.queue(id, &x.encode(), pointer)?;
            }
            swapped.push((id, x));
        }
        self.flush()?;
        let (mut chunks, mut bytes) = (0, 0);
        for (id, _) in swapped {
            // Whatever pointer is there now (ours, or one from an earlier run) must serve the
            // exact bytes before the loose copy goes.
            let Some(x) = self.extent_of(&id)? else {
                continue;
            };
            let good = self
                .read_extent(&id, &x, 0, u64::MAX)
                .is_ok_and(|b| Hash::of(&b) == id);
            if !good {
                continue;
            }
            match fs::remove_file(self.path_for(&id)) {
                Ok(()) => {
                    chunks += 1;
                    bytes += x.len;
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
        }
        Ok(Sharing::Done { chunks, bytes })
    }

    /// Distinct chunks among `parts` held loose, and their bytes.
    fn loose_among(&self, parts: &[(Hash, u64, u64)]) -> (usize, u64) {
        let mut seen = HashSet::new();
        let (mut n, mut bytes) = (0, 0);
        for &(id, _, len) in parts {
            if seen.insert(id) && self.path_for(&id).is_file() {
                n += 1;
                bytes += len;
            }
        }
        (n, bytes)
    }

    /// Removes file objects no extent pointer names and older than `grace`. Returns how many and
    /// their bytes. Only gc may call this, after deleting the pointers it planned to.
    pub fn release_unused(&self, grace: std::time::Duration) -> Result<(usize, u64), StoreError> {
        let used = self.referenced_files()?;
        let now = std::time::SystemTime::now();
        let (mut n, mut bytes) = (0, 0);
        for (id, size, modified) in self.file_objects()? {
            if used.contains(&id) || now.duration_since(modified).unwrap_or_default() < grace {
                continue;
            }
            let path = self.file_path(&id);
            let _ = make_writable(&path);
            match fs::remove_file(&path) {
                Ok(()) => {
                    n += 1;
                    bytes += size;
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
        }
        Ok((n, bytes))
    }

    /// Whether this store holds any file object (status: "space sharing is in use").
    pub fn has_file_objects(&self) -> bool {
        list_sharded(&self.files).is_ok_and(|l| !l.is_empty())
    }

    /// A free name in `tmp/` for something another call creates (a clone).
    fn new_tmp_name(&self, ext: &str) -> io::Result<(PathBuf, u64)> {
        loop {
            let n = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = self.tmp.join(format!("{}-{n}.{ext}", std::process::id()));
            if fs::symlink_metadata(&path).is_err() {
                return Ok((path, n));
            }
        }
    }

    /// Writes `bytes` to `tmp/` and queues its rename to `dest` for the next flush.
    fn queue(&self, id: Hash, bytes: &[u8], dest: PathBuf) -> Result<bool, StoreError> {
        {
            let d = self.deferred.lock_or_recover();
            if d.items.contains_key(&id) {
                return Ok(false);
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
                    // A concurrent caller queued the same object first.
                    drop(d);
                    let _ = fs::remove_file(&tmp_path);
                    return Ok(false);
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
        Ok(true)
    }

    /// A taken name was left by a crashed process with the same pid: skip it, never open it.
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

    /// An object that fails stays queued for the next barrier; the first error is returned.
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
        // Data before rename: a rename reaching the disk first leaves a torn object after a crash.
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
        Ok(self.path_for(id).is_file() || self.extent_path(id).is_file())
    }

    fn get(&self, id: &Hash) -> Result<Vec<u8>, StoreError> {
        let bytes = match fs::read(self.path_for(id)) {
            Ok(b) => b,
            Err(e) if e.kind() == io::ErrorKind::NotFound => match self.extent_of(id)? {
                Some(x) => self.read_extent(id, &x, 0, u64::MAX)?,
                None => return Err(StoreError::Missing(*id)),
            },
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
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return match self.extent_of(id)? {
                    Some(x) => self.read_extent(id, &x, start, end),
                    None => Err(StoreError::Missing(*id)),
                };
            }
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
            // Refresh its age so gc's grace period covers a snapshot being assembled.
            // If it vanished since the check, fall through and store it again.
            if touch(&dest).is_ok() || dest.is_file() {
                return Ok(Put { id, created: false });
            }
        }
        if self.extent_held(&id) {
            return Ok(Put { id, created: false });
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
            // Windows refuses to rename over an existing file; identical bytes are already there.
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
        if self.extent_held(&id) {
            return Ok(Put { id, created: false });
        }
        let created = self.queue(id, bytes, dest)?;
        Ok(Put { id, created })
    }

    fn sync_barrier(&self) -> Result<(), StoreError> {
        self.flush()
    }

    /// Removes the chunk and its extent pointer; the file object behind it goes later, in
    /// [`LooseFileStore::release_unused`], once nothing points into it.
    fn delete(&self, id: &Hash) -> Result<bool, StoreError> {
        let mut removed = false;
        for path in [self.path_for(id), self.extent_path(id)] {
            match fs::remove_file(path) {
                Ok(()) => removed = true,
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
        }
        Ok(removed)
    }

    fn stat(&self, id: &Hash) -> Result<ObjectStat, StoreError> {
        match fs::metadata(self.path_for(id)) {
            Ok(m) => Ok(ObjectStat {
                size: m.len(),
                modified: m.modified()?,
            }),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                let pointer = self.extent_path(id);
                let modified = match fs::metadata(&pointer) {
                    Ok(m) => m.modified()?,
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {
                        return Err(StoreError::Missing(*id))
                    }
                    Err(e) => return Err(e.into()),
                };
                match self.extent_of(id)? {
                    Some(x) => Ok(ObjectStat {
                        size: x.len,
                        modified,
                    }),
                    None => Err(StoreError::Missing(*id)),
                }
            }
            Err(e) => Err(e.into()),
        }
    }

    fn list(&self) -> Result<Vec<Hash>, StoreError> {
        let mut out = list_sharded(&self.objects)?;
        out.extend(list_sharded(&self.extents)?);
        out.sort();
        out.dedup();
        Ok(out)
    }

    fn ingest_clone(&self, src: &Path) -> Result<Option<super::FileRecord>, StoreError> {
        LooseFileStore::ingest_clone(self, src)
    }

    fn release_unused(&self, grace: std::time::Duration) -> Result<(usize, u64), StoreError> {
        LooseFileStore::release_unused(self, grace)
    }

    fn clone_out(&self, file_hash: &Hash, dest: &Path) -> Result<bool, StoreError> {
        let file = self.file_path(file_hash);
        if !self.clones || !file.is_file() {
            return Ok(false);
        }
        Ok(crate::platform::clone::clone_file(&file, dest)? == crate::platform::clone::Cloned::Yes)
    }
}

impl LooseFileStore {
    fn extent_of(&self, id: &Hash) -> Result<Option<Extent>, StoreError> {
        match fs::read(self.extent_path(id)) {
            Ok(b) => Extent::decode(&b).map(Some).ok_or(StoreError::Corrupt(*id)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    /// The chunk is already held as an extent; its pointer's age is refreshed for gc's grace.
    fn extent_held(&self, id: &Hash) -> bool {
        let pointer = self.extent_path(id);
        // A damaged pointer holds nothing: the chunk is stored again, loose.
        fs::read(&pointer).is_ok_and(|b| Extent::decode(&b).is_some())
            && (touch(&pointer).is_ok() || pointer.is_file())
    }
}

/// What [`LooseFileStore::share_space_with`] did, or would do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sharing {
    /// The file's content is not something the store keeps: left alone.
    NotStored,
    /// This drive, or this pair of places, cannot clone.
    CannotClone,
    /// Dry run: loose chunks that would be replaced, and their bytes.
    Would { chunks: usize, bytes: u64 },
    /// Loose chunks replaced by pointers into the clone, and the bytes freed.
    Done { chunks: usize, bytes: u64 },
}

/// A file's hash, its chunks as (id, offset, len) in order, and its size.
type Chunked = (Hash, Vec<(Hash, u64, u64)>, u64);

/// Chunks a reader as ingest does.
fn chunk_ranges(reader: impl Read) -> Result<Chunked, StoreError> {
    let mut file_hasher = crate::model::Hasher::new();
    let mut parts = Vec::new();
    let mut size = 0u64;
    for chunk in fastcdc::v2020::StreamCDC::new(
        reader,
        super::chunk::MIN_CHUNK,
        super::chunk::AVG_CHUNK,
        super::chunk::MAX_CHUNK,
    ) {
        let chunk = match chunk {
            Ok(c) => c,
            Err(fastcdc::v2020::Error::Empty) => break,
            Err(e) => return Err(io::Error::from(e).into()),
        };
        file_hasher.update(&chunk.data);
        parts.push((Hash::of(&chunk.data), chunk.offset, chunk.length as u64));
        size += chunk.length as u64;
    }
    Ok((file_hasher.finalize(), parts, size))
}

/// Where a held object lives.
pub enum Located {
    /// A pointer whose own bytes are damaged, so what it named is unknown.
    BadPointer(PathBuf),
    Loose(PathBuf),
    Extent {
        pointer: PathBuf,
        file: PathBuf,
        extent: Extent,
    },
}

use super::extent::Extent;

fn sharded(dir: &Path, id: &Hash) -> PathBuf {
    let hex = id.to_hex();
    dir.join(&hex[..2]).join(&hex[2..])
}

/// Ids under a sharded folder (`ab/cdef…`); a folder that does not exist holds none.
fn list_sharded(dir: &Path) -> io::Result<Vec<Hash>> {
    let mut out = Vec::new();
    let shards = match fs::read_dir(dir) {
        Ok(s) => s,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(out),
        Err(e) => return Err(e),
    };
    for shard in shards {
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

/// Refreshes a file's modified time even when it is read-only (file objects are).
fn touch_any(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        File::open(path)?.set_modified(std::time::SystemTime::now())
    }
    #[cfg(not(unix))]
    {
        touch(path)
    }
}

/// File objects are read-only on Unix so nothing edits history by accident. On Windows the
/// read-only attribute would also block refreshing their age, so they are left writable.
fn read_only(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o444))
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        Ok(())
    }
}

fn make_writable(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o644))
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        Ok(())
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

    /// Pseudo-random bytes, so content-defined chunking cuts several chunks.
    fn noise(len: usize, seed: u64) -> Vec<u8> {
        let mut x = seed | 1;
        (0..len)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                x.to_le_bytes()[0]
            })
            .collect()
    }

    fn two_stores() -> (tempfile::TempDir, LooseFileStore, LooseFileStore) {
        let d = tempfile::tempdir().unwrap();
        let cloning =
            LooseFileStore::new(d.path().join("a/objects"), d.path().join("a/tmp")).unwrap();
        let chunking = LooseFileStore::new(d.path().join("b/objects"), d.path().join("b/tmp"))
            .unwrap()
            .with_clones(false);
        (d, cloning, chunking)
    }

    /// `None` where the test machine's temp folder cannot clone (ext4, NTFS): nothing to check.
    fn cloned(store: &LooseFileStore, src: &Path) -> Option<crate::store::FileRecord> {
        let rec = store.ingest_clone(src).unwrap();
        // Every supported Mac's temp folder is APFS: there a clone must happen.
        if cfg!(target_os = "macos")
            && std::env::var_os(crate::platform::clone::DISABLE_ENV).is_none()
        {
            assert!(rec.is_some(), "APFS should clone");
        }
        let rec = rec?;
        store.sync_barrier().unwrap();
        Some(rec)
    }

    #[test]
    fn a_clone_names_the_same_chunks_as_reading_the_file_and_serves_their_bytes() {
        let (d, cloning, chunking) = two_stores();
        let src = d.path().join("take 1.wav");
        let data = noise(9 << 20, 7);
        fs::write(&src, &data).unwrap();
        let Some(rec) = cloned(&cloning, &src) else {
            return;
        };
        let read = crate::store::ingest_reader(&chunking, File::open(&src).unwrap()).unwrap();
        assert_eq!(rec, read, "ids never depend on how the bytes are kept");
        assert!(rec.chunks.len() > 2);
        let mut at = 0usize;
        for id in &rec.chunks {
            assert!(cloning.has(id).unwrap());
            assert!(!cloning.path_for(id).exists(), "no loose copy was written");
            let bytes = cloning.get(id).unwrap();
            assert_eq!(bytes, data[at..at + bytes.len()]);
            assert_eq!(cloning.stat(id).unwrap().size, bytes.len() as u64);
            assert_eq!(
                cloning.get_range(id, 10, 20).unwrap(),
                data[at + 10..at + 20]
            );
            at += bytes.len();
        }
        assert_eq!(at, data.len());
        let mut listed = cloning.list().unwrap();
        listed.sort();
        let mut want = rec.chunks.clone();
        want.sort();
        want.dedup();
        assert_eq!(listed, want);
    }

    #[test]
    fn editing_the_folder_after_a_clone_never_changes_the_stored_version() {
        let (d, cloning, _) = two_stores();
        let src = d.path().join("vox.wav");
        let data = noise(5 << 20, 3);
        fs::write(&src, &data).unwrap();
        let Some(rec) = cloned(&cloning, &src) else {
            return;
        };
        // A DAW writing into the file in place.
        let mut f = OpenOptions::new().write(true).open(&src).unwrap();
        f.seek(SeekFrom::Start(1000)).unwrap();
        f.write_all(&[0u8; 4096]).unwrap();
        f.sync_all().unwrap();
        drop(f);
        let mut back = Vec::new();
        crate::store::write_file(&cloning, &rec.chunks, &mut back).unwrap();
        assert_eq!(back, data);
    }

    #[test]
    fn a_clone_is_freed_only_when_no_chunk_points_into_it_and_it_is_old_enough() {
        let (d, cloning, _) = two_stores();
        let src = d.path().join("bass.wav");
        fs::write(&src, noise(6 << 20, 11)).unwrap();
        let Some(rec) = cloned(&cloning, &src) else {
            return;
        };
        let file = cloning.file_path(&rec.file_hash);
        assert!(file.is_file());
        assert_eq!(
            cloning.release_unused(Duration::ZERO).unwrap().0,
            0,
            "still used"
        );
        for id in &rec.chunks[1..] {
            assert!(cloning.delete(id).unwrap());
        }
        assert_eq!(
            cloning.release_unused(Duration::ZERO).unwrap().0,
            0,
            "one chunk left"
        );
        assert!(cloning.delete(&rec.chunks[0]).unwrap());
        assert_eq!(
            cloning.release_unused(Duration::from_secs(3600)).unwrap().0,
            0,
            "too young: it may belong to a snapshot being stored"
        );
        assert_eq!(cloning.release_unused(Duration::ZERO).unwrap().0, 1);
        assert!(!file.exists());
        assert_empty!(cloning.list().unwrap());
    }

    #[test]
    fn a_second_clone_of_the_same_bytes_reuses_the_first_and_loose_chunks_win() {
        let (d, cloning, _) = two_stores();
        let data = noise(5 << 20, 5);
        let (a, b) = (d.path().join("a.wav"), d.path().join("b.wav"));
        fs::write(&a, &data).unwrap();
        fs::write(&b, &data).unwrap();
        // The first chunk is already stored loose: it stays loose, no pointer is made for it.
        let scratch =
            LooseFileStore::new(d.path().join("x/objects"), d.path().join("x/tmp")).unwrap();
        let first = crate::store::ingest_reader(&scratch, &data[..])
            .unwrap()
            .chunks[0];
        cloning.put(&scratch.get(&first).unwrap()).unwrap();
        let Some(one) = cloned(&cloning, &a) else {
            return;
        };
        assert!(cloning.path_for(&first).is_file());
        assert!(!cloning.extent_path(&first).exists());
        assert!(cloning.extent_path(&one.chunks[1]).is_file());
        let Some(two) = cloned(&cloning, &b) else {
            return;
        };
        assert_eq!(one, two);
        assert_eq!(cloning.file_objects().unwrap().len(), 1);
        let leftovers: Vec<_> = fs::read_dir(&cloning.tmp)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_empty!(leftovers);
    }

    #[test]
    fn with_clones_off_nothing_is_cloned() {
        let (d, _, chunking) = two_stores();
        let src = d.path().join("a.wav");
        fs::write(&src, noise(5 << 20, 9)).unwrap();
        assert!(chunking.ingest_clone(&src).unwrap().is_none());
        assert_empty!(chunking.file_objects().unwrap());
    }

    #[test]
    fn a_damaged_pointer_or_a_short_clone_reads_as_corrupt_not_as_other_bytes() {
        let (d, cloning, _) = two_stores();
        let src = d.path().join("a.wav");
        fs::write(&src, noise(5 << 20, 13)).unwrap();
        let Some(rec) = cloned(&cloning, &src) else {
            return;
        };
        let last = *rec.chunks.last().unwrap();
        let file = cloning.file_path(&rec.file_hash);
        let _ = make_writable(&file);
        let f = OpenOptions::new().write(true).open(&file).unwrap();
        f.set_len(1024).unwrap();
        drop(f);
        assert!(matches!(cloning.get(&last), Err(StoreError::Corrupt(_))));
        fs::write(cloning.extent_path(&rec.chunks[0]), b"not a pointer").unwrap();
        assert!(matches!(
            cloning.get(&rec.chunks[0]),
            Err(StoreError::Corrupt(_))
        ));
    }

    #[test]
    fn a_temp_file_left_by_an_earlier_process_with_the_same_pid_does_not_fail_a_write() {
        let d = tempfile::tempdir().unwrap();
        let store = LooseFileStore::new(d.path().join("objects"), d.path().join("tmp")).unwrap();
        // After a reboot or in a container the pid repeats, and counting restarts at 0.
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
