//! Immutable, content-addressed objects and their canonical encoding.
//!
//! See `docs/encoding.md` for the byte-level spec.

mod hash;

pub use hash::{to_hex, Hash, Hasher};

use serde_json::{json, Map, Value};
use std::fmt;

/// Version stamped into every encoded manifest and snapshot.
pub const FORMAT_VERSION: u64 = 1;

#[derive(Debug, PartialEq, Eq)]
pub enum ModelError {
    DuplicatePath(String),
    /// Bytes were valid JSON but not the exact canonical form of any object.
    NonCanonical,
    Malformed(&'static str),
    UnsupportedVersion(u64),
}

impl fmt::Display for ModelError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DuplicatePath(p) => write!(f, "duplicate path in manifest: {p}"),
            Self::NonCanonical => f.write_str("object is not in canonical encoding"),
            Self::Malformed(what) => write!(f, "malformed object: {what}"),
            Self::UnsupportedVersion(v) => write!(f, "unsupported format_version {v}"),
        }
    }
}

impl std::error::Error for ModelError {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ManifestEntry {
    /// Normalized: relative, `/`-separated, NFC (enforced by ingest).
    pub path: String,
    pub size: u64,
    pub executable: bool,
    pub file_hash: Hash,
    pub chunks: Vec<Hash>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Manifest {
    entries: Vec<ManifestEntry>,
    /// Directories that hold nothing at all (no file, no other directory), sorted by byte order.
    /// A directory with anything under it is implied by that path and never listed here.
    dirs: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub manifest_id: Hash,
    /// 0 for the first version, 1 normally, 2+ reserved for merges.
    pub parents: Vec<Hash>,
    pub author: String,
    /// Unix seconds, UTC.
    pub timestamp: u64,
    pub message: String,
}

impl Manifest {
    /// Sorts entries by path (byte order) and rejects duplicates.
    pub fn new(entries: Vec<ManifestEntry>) -> Result<Self, ModelError> {
        Self::with_dirs(entries, Vec::new())
    }

    /// Like `new`, plus directories that should exist even though they hold nothing. Directories
    /// already implied by a file (or by a deeper listed directory) are dropped, so the same
    /// logical tree always encodes to the same bytes. A directory may not share its path with a
    /// file, or sit inside one.
    pub fn with_dirs(
        mut entries: Vec<ManifestEntry>,
        mut dirs: Vec<String>,
    ) -> Result<Self, ModelError> {
        entries.sort_by(|a, b| a.path.as_bytes().cmp(b.path.as_bytes()));
        if let Some(w) = entries.windows(2).find(|w| w[0].path == w[1].path) {
            return Err(ModelError::DuplicatePath(w[0].path.clone()));
        }
        dirs.sort_by(|a, b| a.as_bytes().cmp(b.as_bytes()));
        dirs.dedup();
        let files: std::collections::HashSet<&str> =
            entries.iter().map(|e| e.path.as_str()).collect();
        // Every proper ancestor of a path, shortest first.
        let ancestors = |p: &str| -> Vec<String> {
            p.match_indices('/')
                .map(|(i, _)| p[..i].to_owned())
                .collect()
        };
        for d in &dirs {
            if files.contains(d.as_str()) {
                return Err(ModelError::DuplicatePath(d.clone()));
            }
        }
        for p in entries.iter().map(|e| &e.path).chain(dirs.iter()) {
            if let Some(a) = ancestors(p)
                .into_iter()
                .find(|a| files.contains(a.as_str()))
            {
                return Err(ModelError::DuplicatePath(a));
            }
        }
        let mut implied: std::collections::HashSet<String> = std::collections::HashSet::new();
        for p in entries.iter().map(|e| &e.path).chain(dirs.iter()) {
            implied.extend(ancestors(p));
        }
        dirs.retain(|d| !implied.contains(d));
        Ok(Self { entries, dirs })
    }

    pub fn entries(&self) -> &[ManifestEntry] {
        &self.entries
    }

    /// Directories that are empty in this version (see the field's docs).
    pub fn dirs(&self) -> &[String] {
        &self.dirs
    }

    /// The entries and empty directories, for building a changed manifest without copying them.
    pub fn into_parts(self) -> (Vec<ManifestEntry>, Vec<String>) {
        (self.entries, self.dirs)
    }

    pub fn encode(&self) -> Vec<u8> {
        let entries: Vec<Value> = self.entries.iter().map(ManifestEntry::to_value).collect();
        let mut v = json!({ "entries": entries, "format_version": FORMAT_VERSION });
        // Absent when there are none, so every manifest made before this field existed
        // keeps its exact bytes and id.
        if !self.dirs.is_empty() {
            v["dirs"] = json!(self.dirs);
        }
        to_bytes(&v)
    }

    pub fn id(&self) -> Hash {
        Hash::of(&self.encode())
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, ModelError> {
        let v = parse(bytes)?;
        check_version(&v)?;
        let entries = field(&v, "entries")?
            .as_array()
            .ok_or(ModelError::Malformed("entries"))?
            .iter()
            .map(ManifestEntry::from_value)
            .collect::<Result<Vec<_>, _>>()?;
        let dirs = match v.get("dirs") {
            None => Vec::new(),
            Some(d) => d
                .as_array()
                .ok_or(ModelError::Malformed("dirs"))?
                .iter()
                .map(|x| {
                    x.as_str()
                        .map(str::to_owned)
                        .ok_or(ModelError::Malformed("dirs"))
                })
                .collect::<Result<_, _>>()?,
        };
        // `with_dirs` sorts and drops implied directories, so unsorted or non-minimal input
        // re-encodes differently and is rejected below; the same check rejects unknown keys
        // and stray whitespace.
        let m = Self::with_dirs(entries, dirs)?;
        if m.encode() != bytes {
            return Err(ModelError::NonCanonical);
        }
        Ok(m)
    }
}

impl ManifestEntry {
    fn to_value(&self) -> Value {
        json!({
            "chunks": self.chunks.iter().map(|c| c.to_hex()).collect::<Vec<_>>(),
            "executable": self.executable,
            "file_hash": self.file_hash.to_hex(),
            "path": self.path,
            "size": self.size,
        })
    }

    fn from_value(v: &Value) -> Result<Self, ModelError> {
        Ok(Self {
            path: str_field(v, "path")?.to_owned(),
            size: field(v, "size")?
                .as_u64()
                .ok_or(ModelError::Malformed("size"))?,
            executable: field(v, "executable")?
                .as_bool()
                .ok_or(ModelError::Malformed("executable"))?,
            file_hash: hash_field(v, "file_hash")?,
            chunks: field(v, "chunks")?
                .as_array()
                .ok_or(ModelError::Malformed("chunks"))?
                .iter()
                .map(|c| {
                    c.as_str()
                        .and_then(|s| s.parse().ok())
                        .ok_or(ModelError::Malformed("chunk id"))
                })
                .collect::<Result<_, _>>()?,
        })
    }
}

impl Snapshot {
    pub fn encode(&self) -> Vec<u8> {
        to_bytes(&json!({
            "author": self.author,
            "format_version": FORMAT_VERSION,
            "manifest_id": self.manifest_id.to_hex(),
            "message": self.message,
            "parents": self.parents.iter().map(|p| p.to_hex()).collect::<Vec<_>>(),
            "timestamp": self.timestamp,
        }))
    }

    #[cfg(test)]
    pub fn id(&self) -> Hash {
        Hash::of(&self.encode())
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, ModelError> {
        let v = parse(bytes)?;
        check_version(&v)?;
        let s = Self {
            manifest_id: hash_field(&v, "manifest_id")?,
            parents: field(&v, "parents")?
                .as_array()
                .ok_or(ModelError::Malformed("parents"))?
                .iter()
                .map(|p| {
                    p.as_str()
                        .and_then(|s| s.parse().ok())
                        .ok_or(ModelError::Malformed("parent id"))
                })
                .collect::<Result<_, _>>()?,
            author: str_field(&v, "author")?.to_owned(),
            timestamp: field(&v, "timestamp")?
                .as_u64()
                .ok_or(ModelError::Malformed("timestamp"))?,
            message: str_field(&v, "message")?.to_owned(),
        };
        if s.encode() != bytes {
            return Err(ModelError::NonCanonical);
        }
        Ok(s)
    }
}

/// `Value` objects are `BTreeMap`-backed (we never enable serde_json's
/// `preserve_order`), so keys serialize sorted; `to_vec` emits no whitespace.
fn to_bytes(v: &Value) -> Vec<u8> {
    serde_json::to_vec(v).expect("serializing a Value cannot fail")
}

fn parse(bytes: &[u8]) -> Result<Value, ModelError> {
    serde_json::from_slice(bytes).map_err(|_| ModelError::Malformed("not valid JSON"))
}

fn field<'a>(v: &'a Value, key: &'static str) -> Result<&'a Value, ModelError> {
    v.as_object()
        .and_then(|o: &Map<String, Value>| o.get(key))
        .ok_or(ModelError::Malformed(key))
}

fn str_field<'a>(v: &'a Value, key: &'static str) -> Result<&'a str, ModelError> {
    field(v, key)?.as_str().ok_or(ModelError::Malformed(key))
}

fn hash_field(v: &Value, key: &'static str) -> Result<Hash, ModelError> {
    str_field(v, key)?
        .parse()
        .map_err(|_| ModelError::Malformed(key))
}

fn check_version(v: &Value) -> Result<(), ModelError> {
    match field(v, "format_version")?.as_u64() {
        Some(FORMAT_VERSION) => Ok(()),
        Some(other) => Err(ModelError::UnsupportedVersion(other)),
        None => Err(ModelError::Malformed("format_version")),
    }
}

#[cfg(test)]
mod tests;
