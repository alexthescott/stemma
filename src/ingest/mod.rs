//! Folder ingest: walk, normalize, validate, then chunk into the store.
//!
//! Validation happens before any content is read, so a rejected folder writes
//! nothing. Symlinks are never followed.

mod ignore;
mod path;

pub use ignore::IgnoreRules;
pub use path::{
    component_to_nfc, nfc, normalize_relative, safe_join, validate_paths, windows_problem, Problem,
};

use crate::model::{Manifest, ManifestEntry, ModelError};
use crate::store::{BlobStore, StoreError};
use std::collections::BTreeMap;
use std::fmt;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};

/// Directory names that are never ingested, wherever they appear.
const ALWAYS_EXCLUDED_DIRS: &[&str] = &[".stemma", ".stemma-trash"];

#[derive(Debug)]
pub enum IngestError {
    /// The folder can't be stored as-is; nothing was written. Lists every problem.
    Rejected(Vec<Problem>),
    NotADirectory(PathBuf),
    Store(StoreError),
    Model(ModelError),
    Io(io::Error),
}

impl fmt::Display for IngestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Rejected(problems) => {
                writeln!(
                    f,
                    "cannot snapshot this folder ({} problem(s)):",
                    problems.len()
                )?;
                for p in problems {
                    writeln!(f, "  - {p}")?;
                }
                Ok(())
            }
            Self::NotADirectory(p) => write!(f, "{} is not a directory", p.display()),
            Self::Store(e) => e.fmt(f),
            Self::Model(e) => e.fmt(f),
            Self::Io(e) => write!(f, "I/O error: {e}"),
        }
    }
}

impl std::error::Error for IngestError {}

impl From<io::Error> for IngestError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}
impl From<StoreError> for IngestError {
    fn from(e: StoreError) -> Self {
        Self::Store(e)
    }
}
impl From<ModelError> for IngestError {
    fn from(e: ModelError) -> Self {
        Self::Model(e)
    }
}

/// Something skipped on purpose; reported to the user, never fatal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Warning {
    SkippedSymlink(String),
    SkippedSpecial(String),
}

impl fmt::Display for Warning {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SkippedSymlink(p) => write!(f, "skipped symlink (never followed): {p}"),
            Self::SkippedSpecial(p) => write!(f, "skipped non-regular file: {p}"),
        }
    }
}

#[derive(Debug)]
pub struct IngestOutput {
    pub manifest: Manifest,
    pub warnings: Vec<Warning>,
    pub files: usize,
    pub bytes: u64,
}

struct Found {
    abs: PathBuf,
    rel: String,
    executable: bool,
}

/// Ingests `root` into `blobs`. `exclude` lists directories (e.g. the data dir)
/// that must be skipped if they sit inside `root`.
pub fn ingest_dir(
    blobs: &dyn BlobStore,
    root: &Path,
    rules: &IgnoreRules,
    exclude: &[PathBuf],
) -> Result<IngestOutput, IngestError> {
    if !root.is_dir() {
        return Err(IngestError::NotADirectory(root.to_owned()));
    }
    let exclude: Vec<PathBuf> = exclude
        .iter()
        .filter_map(|p| p.canonicalize().ok())
        .collect();

    let walked = Walk::run(root, rules, &exclude)?;
    reject_bad_paths(&walked.found, walked.problems)?;
    let (entries, bytes) = store_files(blobs, &walked.found)?;
    Ok(IngestOutput {
        files: entries.len(),
        manifest: Manifest::new(entries)?,
        warnings: walked.warnings,
        bytes,
    })
}

/// Fails with every problem the walk met, plus any two files that became the same path once
/// normalized and any path that is not valid in a manifest.
fn reject_bad_paths(found: &[Found], mut problems: Vec<Problem>) -> Result<(), IngestError> {
    let mut seen: BTreeMap<&str, ()> = BTreeMap::new();
    for f in found {
        if seen.insert(&f.rel, ()).is_some() {
            problems.push(Problem::NormalizationCollision {
                path: f.rel.clone(),
            });
        }
    }
    problems.extend(path::validate_paths(
        &found.iter().map(|f| f.rel.clone()).collect::<Vec<_>>(),
    ));
    if problems.is_empty() {
        Ok(())
    } else {
        Err(IngestError::Rejected(problems))
    }
}

/// Reads, chunks and stores every file, returning their manifest entries (in `found` order) and
/// the total bytes.
fn store_files(
    blobs: &dyn BlobStore,
    found: &[Found],
) -> Result<(Vec<ManifestEntry>, u64), IngestError> {
    // Files are independent, so several are read, chunked and hashed at once. Hashing is CPU
    // bound and the store's flushes wait on the disk; doing both for different files overlaps
    // them. Results are collected by position, so the output order does not depend on timing.
    let workers = std::thread::available_parallelism()
        .map_or(2, std::num::NonZero::get)
        .clamp(2, 6)
        .min(found.len().max(1));
    let slots = crate::parallel::try_map(found, workers, |f| {
        File::open(&f.abs)
            .map_err(IngestError::from)
            .and_then(|file| {
                crate::store::ingest_reader_unsynced(blobs, file).map_err(IngestError::from)
            })
    });
    // One flush for the whole folder, before any manifest can name these chunks.
    blobs.sync_barrier()?;
    let mut entries = Vec::with_capacity(found.len());
    let mut bytes = 0;
    for (f, slot) in found.iter().zip(slots) {
        let rec = match slot {
            Some(r) => r?,
            // Skipped after another file failed; that error is returned when reached below.
            None => continue,
        };
        bytes += rec.size;
        entries.push(ManifestEntry {
            path: f.rel.clone(),
            size: rec.size,
            executable: f.executable,
            file_hash: rec.file_hash,
            chunks: rec.chunks,
        });
    }
    Ok((entries, bytes))
}

/// One pass over a folder tree: what to store, what was skipped, and what makes it unstorable.
struct Walk<'a> {
    rules: &'a IgnoreRules,
    exclude: &'a [PathBuf],
    found: Vec<Found>,
    warnings: Vec<Warning>,
    problems: Vec<Problem>,
}

impl<'a> Walk<'a> {
    fn run(
        root: &Path,
        rules: &'a IgnoreRules,
        exclude: &'a [PathBuf],
    ) -> Result<Self, IngestError> {
        let mut walk = Walk {
            rules,
            exclude,
            found: Vec::new(),
            warnings: Vec::new(),
            problems: Vec::new(),
        };
        walk.visit(root, "")?;
        Ok(walk)
    }

    /// Visits `dir`, whose files are named `rel_prefix` + their name, in name order.
    fn visit(&mut self, dir: &Path, rel_prefix: &str) -> Result<(), IngestError> {
        let mut children: Vec<_> = fs::read_dir(dir)?.collect::<io::Result<_>>()?;
        children.sort_by_key(std::fs::DirEntry::file_name);

        for entry in children {
            let name = match path::component_to_nfc(&entry.file_name()) {
                Ok(n) => n,
                Err(display) => {
                    self.problems.push(Problem::NonUtf8 {
                        display: format!("{rel_prefix}{display}"),
                    });
                    continue;
                }
            };
            let rel = format!("{rel_prefix}{name}");
            // file_type() does not follow symlinks.
            let ft = entry.file_type()?;

            if ft.is_symlink() {
                self.warnings.push(Warning::SkippedSymlink(rel));
            } else if ft.is_dir() {
                if !self.skips_dir(&name, &entry.path()) {
                    self.visit(&entry.path(), &format!("{rel}/"))?;
                }
            } else if ft.is_file() {
                if !self.rules.is_ignored(&name, false) {
                    self.found.push(Found {
                        executable: is_executable(&entry.metadata()?),
                        abs: entry.path(),
                        rel,
                    });
                }
            } else {
                self.warnings.push(Warning::SkippedSpecial(rel));
            }
        }
        Ok(())
    }

    /// An ignored folder, one never stored, or one of the excluded folders (e.g. the data dir).
    fn skips_dir(&self, name: &str, path: &Path) -> bool {
        self.rules.is_ignored(name, true)
            || ALWAYS_EXCLUDED_DIRS.contains(&name)
            || path
                .canonicalize()
                .is_ok_and(|canon| self.exclude.contains(&canon))
    }
}

/// Whether this OS records the executable bit. Where it does not (Windows), a scan reports every
/// file as not executable, so [`inherit_executable`] keeps the bit a file already had.
pub const TRACKS_EXECUTABLE: bool = cfg!(unix);

/// For a scan made where the executable bit does not exist: a file whose path and contents are
/// unchanged since `previous` keeps the bit it had there, so re-saving a folder on Windows that
/// came from a Mac does not record "every script lost its executable bit" as a change. New or
/// edited files stay non-executable.
pub fn inherit_executable(scanned: Manifest, previous: &Manifest) -> Result<Manifest, ModelError> {
    let before: BTreeMap<&str, &ManifestEntry> = previous
        .entries()
        .iter()
        .map(|e| (e.path.as_str(), e))
        .collect();
    let entries = scanned
        .entries()
        .iter()
        .map(|e| {
            let mut e = e.clone();
            if let Some(old) = before.get(e.path.as_str()) {
                if old.file_hash == e.file_hash {
                    e.executable = old.executable;
                }
            }
            e
        })
        .collect();
    Manifest::with_dirs(entries, scanned.dirs().to_vec())
}

#[cfg(unix)]
fn is_executable(meta: &fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    meta.permissions().mode() & 0o100 != 0
}

#[cfg(not(unix))]
fn is_executable(_: &fs::Metadata) -> bool {
    false
}

#[cfg(test)]
mod tests;
