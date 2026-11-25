//! Folders, files and a fake node for the client's tests.

use super::down::{Entry, Source, TRASH_DIR};
use super::scan;
use crate::ingest::IgnoreRules;
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io::{Cursor, Read};
use std::path::Path;

/// A node that serves file contents by hash.
pub struct Fake {
    /// hash -> content
    pub blobs: HashMap<String, Vec<u8>>,
    /// Serve wrong bytes for these hashes.
    pub corrupt: Vec<String>,
    /// How many bytes it has been asked for, so a test can tell a download from a local copy.
    pub served: std::sync::atomic::AtomicU64,
}

impl Fake {
    pub fn served(&self) -> u64 {
        self.served.load(std::sync::atomic::Ordering::Relaxed)
    }
}

impl Source for Fake {
    fn open(&self, _snapshot: &str, e: &Entry) -> Result<Box<dyn Read + Send>, String> {
        let mut data = self.blobs.get(&e.hash).cloned().ok_or("not found")?;
        if self.corrupt.contains(&e.hash) {
            data[0] ^= 0xff;
        }
        self.served
            .fetch_add(data.len() as u64, std::sync::atomic::Ordering::Relaxed);
        Ok(Box::new(Cursor::new(data)))
    }
}

/// A node holding `files`.
pub fn fake(files: &[&[u8]]) -> Fake {
    Fake {
        blobs: files.iter().map(|d| (hash(d), d.to_vec())).collect(),
        corrupt: vec![],
        served: Default::default(),
    }
}

pub fn hash(b: &[u8]) -> String {
    blake3::hash(b).to_hex().to_string()
}

/// A manifest entry for `data` at `path`.
pub fn entry(path: &str, data: &[u8]) -> Entry {
    Entry {
        path: path.into(),
        size: data.len() as u64,
        hash: hash(data),
        executable: false,
    }
}

pub fn write(root: &Path, rel: &str, data: &[u8]) {
    let p = root.join(rel);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, data).unwrap();
}

/// The folder as a sync sees it: path -> content hash.
pub fn local_of(root: &Path) -> BTreeMap<String, String> {
    let sc = scan::scan(root, &IgnoreRules::default()).unwrap();
    sc.files
        .iter()
        .map(|f| (f.rel.clone(), scan::hash_file(&f.abs).unwrap()))
        .collect()
}

/// The folder's contents as a sync sees them (no temporary or hidden files).
pub fn tree(root: &Path) -> BTreeMap<String, Vec<u8>> {
    local_of(root)
        .keys()
        .map(|k| (k.clone(), fs::read(root.join(k)).unwrap()))
        .collect()
}

/// Every file under `root`, temporary and hidden ones included.
pub fn every_file(root: &Path) -> BTreeMap<String, Vec<u8>> {
    let mut out = BTreeMap::new();
    walk(root, "", &mut out);
    out
}

/// What was moved into the folder's trash, by the path it had (the timestamp folder level is
/// skipped so tests can ask for plain relative paths).
pub fn trashed(root: &Path) -> BTreeMap<String, Vec<u8>> {
    let mut out = BTreeMap::new();
    for stamp in fs::read_dir(root.join(TRASH_DIR))
        .into_iter()
        .flatten()
        .flatten()
    {
        walk(&stamp.path(), "", &mut out);
    }
    out
}

fn walk(d: &Path, prefix: &str, out: &mut BTreeMap<String, Vec<u8>>) {
    for e in fs::read_dir(d).into_iter().flatten().flatten() {
        let name = format!("{prefix}{}", e.file_name().to_string_lossy());
        if e.path().is_dir() {
            walk(&e.path(), &format!("{name}/"), out);
        } else {
            out.insert(name, fs::read(e.path()).unwrap());
        }
    }
}
