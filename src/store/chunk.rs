//! Streaming content-defined chunking and reassembly. Never holds a whole file in memory.

use super::{BlobStore, StoreError};
use crate::model::{Hash, Hasher};
use fastcdc::v2020::{Error as CdcError, StreamCDC};
use std::io::{Read, Write};

pub const MIN_CHUNK: u32 = 256 * 1024;
pub const AVG_CHUNK: u32 = 1024 * 1024;
pub const MAX_CHUNK: u32 = 4 * 1024 * 1024;

/// What a manifest entry needs to know about one stored file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileRecord {
    pub size: u64,
    pub file_hash: Hash,
    pub chunks: Vec<Hash>,
}

/// Chunks `reader`, stores every chunk, and returns the file's record.
/// An empty file has zero chunks.
pub fn ingest_reader(store: &dyn BlobStore, reader: impl Read) -> Result<FileRecord, StoreError> {
    let rec = ingest_reader_unsynced(store, reader)?;
    // Everything this file refers to must be durable before the record is returned: callers go
    // on to write a manifest that names these chunks.
    store.sync_barrier()?;
    Ok(rec)
}

/// Like [`ingest_reader`], but the chunks may not be durable yet. The caller must call
/// `store.sync_barrier()` before recording anything that refers to them. For ingesting many
/// files, where one barrier at the end replaces one per file.
pub fn ingest_reader_unsynced(
    store: &dyn BlobStore,
    reader: impl Read,
) -> Result<FileRecord, StoreError> {
    let mut file_hasher = Hasher::new();
    let mut chunks = Vec::new();
    let mut size = 0u64;
    for chunk in StreamCDC::new(reader, MIN_CHUNK, AVG_CHUNK, MAX_CHUNK) {
        let chunk = match chunk {
            Ok(c) => c,
            Err(CdcError::Empty) => break,
            Err(e) => return Err(std::io::Error::from(e).into()),
        };
        file_hasher.update(&chunk.data);
        size += chunk.data.len() as u64;
        chunks.push(store.put_deferred(&chunk.data)?.id);
    }
    Ok(FileRecord {
        size,
        file_hash: file_hasher.finalize(),
        chunks,
    })
}

/// Streams the chunks, in order, to `out`. Returns bytes written.
/// A missing chunk surfaces as `StoreError::Missing` (the caller decides what to do).
pub fn write_file(
    store: &dyn BlobStore,
    chunks: &[Hash],
    mut out: impl Write,
) -> Result<u64, StoreError> {
    let mut total = 0u64;
    for id in chunks {
        let bytes = store.get(id)?;
        out.write_all(&bytes)?;
        total += bytes.len() as u64;
    }
    Ok(total)
}
