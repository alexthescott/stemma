//! Content-addressed object storage: the `BlobStore` trait, the loose-file
//! implementation, and streaming chunking/reassembly.

mod chunk;
mod loose;
mod measure;

pub use chunk::{ingest_reader, ingest_reader_unsynced, write_file, MAX_CHUNK};
pub use loose::LooseFileStore;
pub use measure::Measure;

use crate::model::Hash;
use std::fmt;
use std::io;

#[derive(Debug)]
pub enum StoreError {
    /// Not present locally. With a future remote backend this means "fetchable later".
    Missing(Hash),
    /// Present but the bytes no longer hash to their id.
    Corrupt(Hash),
    Io(io::Error),
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing(h) => write!(f, "object {h} is missing"),
            Self::Corrupt(h) => {
                write!(f, "object {h} is corrupt (content does not match its hash)")
            }
            Self::Io(e) => write!(f, "store I/O error: {e}"),
        }
    }
}

impl std::error::Error for StoreError {}

impl From<StoreError> for crate::failure::Failure {
    fn from(e: StoreError) -> Self {
        Self::new(e.to_string())
    }
}

impl From<io::Error> for StoreError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

/// Result of a `put`: the id, and whether new bytes were written (false = dedup hit).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Put {
    pub id: Hash,
    pub created: bool,
}

/// Size and last-modified time of a stored object (gc uses these).
#[derive(Clone, Copy, Debug)]
pub struct ObjectStat {
    pub size: u64,
    pub modified: std::time::SystemTime,
}

/// A byte offset as an index into something `len` long, clamped to it. Never truncates: on a
/// 32-bit computer an offset past 4 GiB clamps instead of wrapping to a small number.
pub(crate) fn clamp_to(offset: u64, len: usize) -> usize {
    usize::try_from(offset).map_or(len, |o| o.min(len))
}

/// Content-addressed blob storage. Callers never see paths, only ids, so a
/// pack-file or S3 backend can slot in behind this trait.
pub trait BlobStore: Send + Sync {
    fn has(&self, id: &Hash) -> Result<bool, StoreError>;
    fn get(&self, id: &Hash) -> Result<Vec<u8>, StoreError>;
    /// Bytes `start..end` of an object (clamped to its length). Backends that can seek or
    /// issue ranged requests should override this; the default reads the whole object.
    fn get_range(&self, id: &Hash, start: u64, end: u64) -> Result<Vec<u8>, StoreError> {
        let all = self.get(id)?;
        let end = clamp_to(end, all.len());
        let start = clamp_to(start, end);
        Ok(all[start..end].to_vec())
    }
    /// Stores `bytes` under `blake3(bytes)`. Idempotent: existing objects are skipped.
    /// Durable when it returns.
    fn put(&self, bytes: &[u8]) -> Result<Put, StoreError>;
    /// Like `put`, but the object may only become visible and durable at the next
    /// [`sync_barrier`](Self::sync_barrier). For bulk writers: they store many objects, then
    /// call the barrier once before anything refers to them, which lets the backend flush the
    /// batch together instead of paying a full flush per object.
    fn put_deferred(&self, bytes: &[u8]) -> Result<Put, StoreError> {
        self.put(bytes)
    }
    /// Makes every object stored with `put_deferred` (by any caller) durable and visible. Call
    /// it before recording a reference to them (a manifest, a snapshot row).
    fn sync_barrier(&self) -> Result<(), StoreError> {
        Ok(())
    }
    /// Returns whether an object was removed. Only gc may call this.
    fn delete(&self, id: &Hash) -> Result<bool, StoreError>;
    fn list(&self) -> Result<Vec<Hash>, StoreError>;
    fn stat(&self, id: &Hash) -> Result<ObjectStat, StoreError>;
    /// Every object with its stored size, for the storage report. An object that vanishes
    /// between listing and measuring (a concurrent gc) is simply left out.
    fn list_sized(&self) -> Result<Vec<(Hash, u64)>, StoreError> {
        let mut out = Vec::new();
        for id in self.list()? {
            match self.stat(&id) {
                Ok(st) => out.push((id, st.size)),
                Err(StoreError::Missing(_)) => {}
                Err(e) => return Err(e),
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests;
