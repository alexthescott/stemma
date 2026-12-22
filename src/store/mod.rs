mod chunk;
pub mod extent;
mod loose;
mod measure;

pub use chunk::{ingest_reader, ingest_reader_unsynced, write_file, FileRecord, MAX_CHUNK};
pub use loose::{Located, LooseFileStore, Sharing};
pub use measure::Measure;

use crate::model::Hash;
use std::fmt;
use std::io;

#[derive(Debug)]
pub enum StoreError {
    Missing(Hash),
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Put {
    pub id: Hash,
    /// False on a dedup hit: nothing new was written.
    pub created: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct ObjectStat {
    pub size: u64,
    pub modified: std::time::SystemTime,
}

/// Clamps, never truncates: on 32-bit an offset past 4 GiB must not wrap to a small index.
pub(crate) fn clamp_to(offset: u64, len: usize) -> usize {
    usize::try_from(offset).map_or(len, |o| o.min(len))
}

/// Callers see only ids, never paths, so a pack-file or S3 backend can slot in.
pub trait BlobStore: Send + Sync {
    fn has(&self, id: &Hash) -> Result<bool, StoreError>;
    fn get(&self, id: &Hash) -> Result<Vec<u8>, StoreError>;
    /// Clamped to the object's length. The default reads the whole object; override to seek.
    fn get_range(&self, id: &Hash, start: u64, end: u64) -> Result<Vec<u8>, StoreError> {
        let all = self.get(id)?;
        let end = clamp_to(end, all.len());
        let start = clamp_to(start, end);
        Ok(all[start..end].to_vec())
    }
    /// Stores `bytes` under `blake3(bytes)`. Idempotent: existing objects are skipped.
    /// Durable when it returns.
    fn put(&self, bytes: &[u8]) -> Result<Put, StoreError>;
    /// Like `put`, but visible and durable only after the next
    /// [`sync_barrier`](Self::sync_barrier), so a bulk writer pays one flush per batch.
    fn put_deferred(&self, bytes: &[u8]) -> Result<Put, StoreError> {
        self.put(bytes)
    }
    /// Covers every caller's `put_deferred`. Call before recording a reference to them.
    fn sync_barrier(&self) -> Result<(), StoreError> {
        Ok(())
    }
    /// Returns whether an object was removed. Only gc may call this.
    fn delete(&self, id: &Hash) -> Result<bool, StoreError>;
    fn list(&self) -> Result<Vec<Hash>, StoreError>;
    fn stat(&self, id: &Hash) -> Result<ObjectStat, StoreError>;
    /// Stores the file at `src` as a copy-on-write clone, if this store and that file can share
    /// disk blocks; `None` means read it into chunks instead. The record names the same chunks the
    /// chunked path would. Durable only after [`sync_barrier`](Self::sync_barrier).
    fn ingest_clone(&self, _src: &std::path::Path) -> Result<Option<FileRecord>, StoreError> {
        Ok(None)
    }
    /// Puts a whole stored file at `dest` (which must not exist) as a copy-on-write clone of the
    /// store's own clone of it. `false` when there is none or it cannot be cloned there; the
    /// caller then writes the chunks. The caller still checks what it got.
    fn clone_out(&self, _file_hash: &Hash, _dest: &std::path::Path) -> Result<bool, StoreError> {
        Ok(false)
    }
    /// Frees clones that no stored chunk refers to any more and older than `grace`: (count,
    /// bytes). Only gc may call this, after its deletes.
    fn release_unused(&self, _grace: std::time::Duration) -> Result<(usize, u64), StoreError> {
        Ok((0, 0))
    }
    /// An object removed between listing and measuring (a concurrent gc) is left out.
    fn list_sized(&self) -> Result<Vec<(Hash, u64)>, StoreError> {
        let mut out = Vec::new();
        for id in self.list()? {
            match self.stat(&id) {
                Ok(st) => out.push((id, st.size)),
                // Damage is for `verify` to report; it must not stop the store being measured.
                Err(StoreError::Missing(_) | StoreError::Corrupt(_)) => {}
                Err(e) => return Err(e),
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests;
