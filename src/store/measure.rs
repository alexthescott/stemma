//! A store that writes nothing: it answers what storing a batch *would* add to another store.

use super::{BlobStore, ObjectStat, Put, StoreError};
use crate::model::Hash;
use std::collections::HashSet;
use std::sync::Mutex;

/// Wraps a store for a dry run. Puts are hashed and counted, never written: an object the inner
/// store lacks (and this run has not counted yet) adds its length to [`new_bytes`](Self::new_bytes).
/// Reads go to the inner store, so an object only this run has "stored" reads as missing.
pub struct Measure<'a> {
    inner: &'a dyn BlobStore,
    counted: Mutex<(HashSet<Hash>, u64)>,
}

impl<'a> Measure<'a> {
    pub fn new(inner: &'a dyn BlobStore) -> Self {
        Self {
            inner,
            counted: Mutex::new((HashSet::new(), 0)),
        }
    }

    /// Bytes the puts so far would add to the inner store (each distinct new object once).
    pub fn new_bytes(&self) -> u64 {
        self.counted.lock().map_or(0, |c| c.1)
    }
}

impl BlobStore for Measure<'_> {
    fn has(&self, id: &Hash) -> Result<bool, StoreError> {
        self.inner.has(id)
    }
    fn get(&self, id: &Hash) -> Result<Vec<u8>, StoreError> {
        self.inner.get(id)
    }
    fn put(&self, bytes: &[u8]) -> Result<Put, StoreError> {
        let id = Hash::of(bytes);
        if self.inner.has(&id)? {
            return Ok(Put { id, created: false });
        }
        let mut c = self
            .counted
            .lock()
            .map_err(|_| StoreError::Io(std::io::Error::other("measuring store poisoned")))?;
        let created = c.0.insert(id);
        if created {
            c.1 += bytes.len() as u64;
        }
        Ok(Put { id, created })
    }
    /// A dry run never removes anything.
    fn delete(&self, _: &Hash) -> Result<bool, StoreError> {
        Ok(false)
    }
    fn list(&self) -> Result<Vec<Hash>, StoreError> {
        self.inner.list()
    }
    fn stat(&self, id: &Hash) -> Result<ObjectStat, StoreError> {
        self.inner.stat(id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::LooseFileStore;

    #[test]
    fn counts_only_new_distinct_objects_and_writes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let store =
            LooseFileStore::new(dir.path().join("objects"), dir.path().join("tmp")).unwrap();
        store.put(b"already here").unwrap();
        let before = store.list().unwrap();

        let m = Measure::new(&store);
        assert!(!m.put(b"already here").unwrap().created);
        assert!(m.put(b"new one").unwrap().created);
        assert!(!m.put(b"new one").unwrap().created, "counted once");
        m.put_deferred(b"another").unwrap();
        m.sync_barrier().unwrap();
        assert_eq!(m.new_bytes(), (b"new one".len() + b"another".len()) as u64);

        assert_eq!(store.list().unwrap(), before, "nothing was written");
        assert!(!m.delete(&Hash::of(b"already here")).unwrap());
        assert!(store.has(&Hash::of(b"already here")).unwrap());
    }
}
