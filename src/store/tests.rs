use super::chunk::{FileRecord, AVG_CHUNK, MIN_CHUNK};
use super::*;
use crate::model::Hash;
use std::io::Read;
use tempfile::TempDir;

fn store() -> (TempDir, LooseFileStore) {
    let dir = TempDir::new().unwrap();
    let s = LooseFileStore::new(dir.path().join("objects"), dir.path().join("tmp")).unwrap();
    (dir, s)
}

/// Deterministic pseudo-random bytes (xorshift64*), so tests need no rand crate.
fn pseudo_random(len: usize, mut seed: u64) -> Vec<u8> {
    let mut v = Vec::with_capacity(len);
    while v.len() < len {
        seed ^= seed >> 12;
        seed ^= seed << 25;
        seed ^= seed >> 27;
        v.extend_from_slice(&seed.wrapping_mul(0x2545F4914F6CDD1D).to_le_bytes());
    }
    v.truncate(len);
    v
}

fn round_trip(s: &LooseFileStore, data: &[u8]) -> FileRecord {
    let rec = ingest_reader(s, data).unwrap();
    assert_eq!(rec.size, data.len() as u64);
    assert_eq!(rec.file_hash, Hash::of(data));
    let mut out = Vec::new();
    let n = write_file(s, &rec.chunks, &mut out).unwrap();
    assert_eq!(n, data.len() as u64);
    assert!(
        out == data,
        "reassembled bytes differ for len {}",
        data.len()
    );
    rec
}

#[test]
fn round_trips_at_size_boundaries() {
    let (_d, s) = store();
    let (min, avg, max) = (MIN_CHUNK as usize, AVG_CHUNK as usize, MAX_CHUNK as usize);
    for len in [
        0,
        1,
        min - 1,
        min,
        min + 1,
        avg - 1,
        avg,
        avg + 1,
        max - 1,
        max,
        max + 1,
        2 * max,
        3 * max + 7,
    ] {
        round_trip(&s, &pseudo_random(len, len as u64 + 1));
    }
}

#[test]
fn empty_file_has_no_chunks() {
    let (_d, s) = store();
    let rec = round_trip(&s, b"");
    assert_empty!(rec.chunks);
    assert_eq!(rec.file_hash, Hash::of(b""));
}

#[test]
fn small_file_is_a_single_chunk() {
    let (_d, s) = store();
    let rec = round_trip(&s, &pseudo_random(1000, 9));
    assert_eq!(rec.chunks.len(), 1);
}

#[test]
fn small_edit_in_large_file_adds_few_chunks() {
    let (_d, s) = store();
    let mut data = pseudo_random(24 * 1024 * 1024, 42);
    let first = ingest_reader(&s, &data[..]).unwrap();
    let before = s.list().unwrap().len();
    assert!(before >= 10, "expected many chunks, got {before}");

    for b in &mut data[12_000_000..12_000_064] {
        *b ^= 0xff;
    }
    let second = ingest_reader(&s, &data[..]).unwrap();
    let added = s.list().unwrap().len() - before;

    assert_ne!(first.file_hash, second.file_hash);
    assert!(added <= 3, "edit stored {added} new chunks of {before}");
}

#[test]
fn put_is_idempotent() {
    let (_d, s) = store();
    let a = s.put(b"hello").unwrap();
    let b = s.put(b"hello").unwrap();
    assert!(a.created && !b.created);
    assert_eq!(a.id, b.id);
    assert_eq!(s.get(&a.id).unwrap(), b"hello");
    assert!(s.has(&a.id).unwrap());
}

#[test]
fn get_missing_is_distinct_error() {
    let (_d, s) = store();
    let id = Hash::of(b"nope");
    assert!(!s.has(&id).unwrap());
    assert!(matches!(s.get(&id), Err(StoreError::Missing(m)) if m == id));
}

#[test]
fn delete_and_list() {
    let (_d, s) = store();
    let ids: Vec<_> = (0..5u8).map(|i| s.put(&[i]).unwrap().id).collect();
    let mut expect = ids.clone();
    expect.sort();
    assert_eq!(s.list().unwrap(), expect);
    assert!(s.delete(&ids[0]).unwrap());
    assert!(!s.delete(&ids[0]).unwrap());
    assert_eq!(s.list().unwrap().len(), 4);
}

#[test]
fn verify_on_read_detects_corruption() {
    let dir = TempDir::new().unwrap();
    let objects = dir.path().join("objects");
    let s = LooseFileStore::new(&objects, dir.path().join("tmp"))
        .unwrap()
        .with_verify_on_read(true);
    let id = s.put(b"precious").unwrap().id;
    let hex = id.to_hex();
    std::fs::write(objects.join(&hex[..2]).join(&hex[2..]), b"tampered").unwrap();
    assert!(matches!(s.get(&id), Err(StoreError::Corrupt(_))));
}

#[test]
fn torn_write_never_appears_at_final_path() {
    let (d, s) = store();
    // A crash mid-write leaves only a partial file in tmp/.
    std::fs::write(d.path().join("tmp").join("999-0.tmp"), b"half a chu").unwrap();
    assert_empty!(s.list().unwrap());
    assert!(!s.has(&Hash::of(b"half a chu")).unwrap());

    // Successful puts leave tmp/ clean.
    s.put(b"complete").unwrap();
    let leftovers: Vec<_> = std::fs::read_dir(d.path().join("tmp"))
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(leftovers.len(), 1, "only the simulated torn file remains");
}

/// Yields `len` zero bytes without allocating them.
struct Zeros(u64);
impl Read for Zeros {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = buf.len().min(usize::try_from(self.0).unwrap_or(usize::MAX));
        buf[..n].fill(0);
        self.0 -= n as u64;
        Ok(n)
    }
}

#[test]
#[ignore = "streams 5 GiB; run with --ignored"]
fn files_over_4_gib_stream_correctly() {
    let (_d, s) = store();
    let len = 5 * 1024 * 1024 * 1024u64;
    let rec = ingest_reader(&s, Zeros(len)).unwrap();
    assert_eq!(rec.size, len);
    assert!(rec.size > u64::from(u32::MAX));
}

#[test]
fn the_store_is_usable_as_a_shared_trait_object() {
    // Callers hold `Arc<dyn BlobStore>` so a pack or S3 backend can replace the loose files.
    let (_d, s) = store();
    let shared: std::sync::Arc<dyn BlobStore> = std::sync::Arc::new(s);
    let id = shared.put(b"hello").unwrap().id;
    let again = shared.clone();
    let got = std::thread::spawn(move || again.get(&id).unwrap())
        .join()
        .unwrap();
    assert_eq!(got, b"hello");
}

#[test]
fn get_range_reads_only_the_slice_and_clamps() {
    let (_d, s) = store();
    let data = pseudo_random(10_000, 7);
    let id = s.put(&data).unwrap().id;
    assert_eq!(s.get_range(&id, 100, 200).unwrap(), &data[100..200]);
    assert_eq!(s.get_range(&id, 0, 10_000).unwrap(), data);
    assert_eq!(s.get_range(&id, 9_990, 50_000).unwrap(), &data[9_990..]);
    assert_empty!(s.get_range(&id, 20_000, 30_000).unwrap());
    assert_empty!(s.get_range(&id, 5, 5).unwrap());
    let missing = Hash::of(b"absent");
    assert!(matches!(
        s.get_range(&missing, 0, 1),
        Err(StoreError::Missing(m)) if m == missing
    ));

    // With verify_on_read the whole chunk is hashed first, and the slice is the same.
    let dir = TempDir::new().unwrap();
    let v = LooseFileStore::new(dir.path().join("o"), dir.path().join("t"))
        .unwrap()
        .with_verify_on_read(true);
    let vid = v.put(&data).unwrap().id;
    assert_eq!(v.get_range(&vid, 100, 200).unwrap(), &data[100..200]);
}

/// Chunk boundaries decide chunk ids, and chunk ids are how versions and nodes share storage:
/// changing the chunker's settings (or the `fastcdc` version under it) would silently stop new
/// copies of a file from deduplicating against old ones. Pin where the cuts fall.
#[test]
fn chunk_boundaries_are_pinned() {
    let (_d, s) = store();
    let data = pseudo_random(10 * 1024 * 1024, 1);
    let rec = ingest_reader(&s, &data[..]).unwrap();
    let sizes: Vec<usize> = rec.chunks.iter().map(|c| s.get(c).unwrap().len()).collect();
    let (last, rest) = sizes.split_last().unwrap();
    assert!(rest
        .iter()
        .all(|n| (MIN_CHUNK as usize..=chunk::MAX_CHUNK as usize).contains(n)));
    assert!(*last <= chunk::MAX_CHUNK as usize);
    let mut all = crate::model::Hasher::new();
    for c in &rec.chunks {
        all.update(c.to_hex().as_bytes());
    }
    assert_eq!(
        sizes,
        [362_950, 2_149_465, 1_548_734, 1_167_288, 1_463_489, 1_286_690, 2_507_144]
    );
    assert_eq!(
        all.finalize().to_hex(),
        "e21b7797e314e454e237f7d475233a621dd5f2860e1da537b9e542dea3333e2b"
    );
}

#[test]
fn a_range_past_the_end_clamps_instead_of_wrapping() {
    use crate::store::clamp_to;
    assert_eq!(clamp_to(3, 10), 3);
    assert_eq!(clamp_to(10, 10), 10);
    assert_eq!(clamp_to(11, 10), 10);
    // Past usize::MAX on a 32-bit computer; must never come back as a small index.
    assert_eq!(clamp_to(u64::MAX, 10), 10);
    assert_eq!(clamp_to((1 << 32) + 1, 10), 10);
}
