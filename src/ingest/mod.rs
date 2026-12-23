//! Validation happens before any content is read, so a rejected folder writes nothing.
//! Symlinks are never followed.

mod ignore;
mod path;
mod statcache;

pub use ignore::IgnoreRules;
pub use path::{
    beside_name, component_to_nfc, file_folder_clashes, nfc, normalize_relative, safe_join,
    validate_paths, windows_problem, Problem,
};
pub use statcache::{Reuse, StatCache};

use crate::model::{Manifest, ManifestEntry, ModelError};
use crate::store::{BlobStore, StoreError};
use std::collections::BTreeMap;
use std::fmt;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};

const ALWAYS_EXCLUDED_DIRS: &[&str] = &[".stemma", ".stemma-trash"];

/// Folders the system keeps at the top of a drive: deleted files, search indexes, restore points.
/// Nobody's work, and most cannot even be opened, which would stop a whole USB stick from being a
/// project.
pub fn is_system_folder(name: &str) -> bool {
    const NAMES: &[&str] = &[
        "$RECYCLE.BIN",
        "System Volume Information",
        ".Trashes",
        ".Spotlight-V100",
        ".fseventsd",
        ".TemporaryItems",
        ".DocumentRevisions-V100",
    ];
    NAMES.iter().any(|n| n.eq_ignore_ascii_case(name))
}

#[derive(Debug)]
pub enum IngestError {
    /// Nothing was written; lists every problem.
    Rejected(Vec<Problem>),
    NotADirectory(PathBuf),
    Store(StoreError),
    Model(ModelError),
    /// One file (its path in the folder) could not be opened.
    Unreadable(String, io::Error),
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
            Self::Unreadable(path, e) => {
                write!(f, "cannot read {path}: {}", crate::platform::io_text(e))
            }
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
    /// Files taken from the previous version without being read.
    pub reused: usize,
    /// Files stored as copy-on-write clones, sharing disk space with the folder.
    pub cloned: usize,
    /// Files read this time that were big enough to clone.
    pub clonable: usize,
    /// What to remember for the next snapshot of this folder.
    pub cache: StatCache,
}

struct Found {
    abs: PathBuf,
    rel: String,
    executable: bool,
    size: u64,
    mtime_ns: u64,
}

/// `exclude`: directories (e.g. the data dir) to skip if they sit inside `root`.
#[cfg(test)]
pub fn ingest_dir(
    blobs: &dyn BlobStore,
    root: &Path,
    rules: &IgnoreRules,
    exclude: &[PathBuf],
) -> Result<IngestOutput, IngestError> {
    ingest_dir_reusing(blobs, root, rules, exclude, &Reuse::nothing())
}

/// Reads `root` into a manifest, taking unchanged files' entries from `reuse` instead of reading
/// them. `exclude`: directories (e.g. the data dir) to skip if they sit inside `root`.
pub fn ingest_dir_reusing(
    blobs: &dyn BlobStore,
    root: &Path,
    rules: &IgnoreRules,
    exclude: &[PathBuf],
    reuse: &Reuse,
) -> Result<IngestOutput, IngestError> {
    if !root.is_dir() {
        return Err(IngestError::NotADirectory(root.to_owned()));
    }
    let exclude: Vec<PathBuf> = exclude
        .iter()
        .filter_map(|p| p.canonicalize().ok())
        .collect();

    let walked = Walk::run(root, rules, &exclude)?;
    reject_bad_paths(&walked.found, &walked.dirs, walked.problems)?;
    let (entries, bytes, reused, cloned) = store_files(blobs, &walked.found, reuse)?;
    let clonable = walked
        .found
        .iter()
        .filter(|f| {
            f.size >= u64::from(crate::store::MAX_CHUNK)
                && reuse.unchanged(&f.rel, f.size, f.mtime_ns).is_none()
        })
        .count();
    let cache = reuse.next(
        walked
            .found
            .iter()
            .zip(&entries)
            .map(|(f, e)| (f.rel.clone(), f.size, f.mtime_ns, e.file_hash)),
    );
    Ok(IngestOutput {
        files: entries.len(),
        // Every folder walked into: the manifest keeps only the ones nothing is under.
        manifest: Manifest::with_dirs(entries, walked.dirs)?,
        warnings: walked.warnings,
        bytes,
        reused,
        cloned,
        clonable,
        cache,
    })
}

fn reject_bad_paths(
    found: &[Found],
    dirs: &[String],
    mut problems: Vec<Problem>,
) -> Result<(), IngestError> {
    let mut seen: BTreeMap<&str, ()> = BTreeMap::new();
    for f in found {
        if seen.insert(&f.rel, ()).is_some() {
            problems.push(Problem::NormalizationCollision {
                path: f.rel.clone(),
            });
        }
    }
    problems.extend(path::validate_paths(
        &found
            .iter()
            .map(|f| f.rel.clone())
            .chain(dirs.iter().cloned())
            .collect::<Vec<_>>(),
    ));
    if problems.is_empty() {
        Ok(())
    } else {
        Err(IngestError::Rejected(problems))
    }
}

/// Entries in `found` order. An error stops the folder: a file left out would read as deleted.
fn store_files(
    blobs: &dyn BlobStore,
    found: &[Found],
    reuse: &Reuse,
) -> Result<(Vec<ManifestEntry>, u64, usize, usize), IngestError> {
    let known: Vec<Option<&ManifestEntry>> = found
        .iter()
        .map(|f| reuse.unchanged(&f.rel, f.size, f.mtime_ns))
        .collect();
    let to_read: Vec<&Found> = found
        .iter()
        .zip(&known)
        .filter(|(_, k)| k.is_none())
        .map(|(f, _)| f)
        .collect();
    // Overlaps CPU-bound hashing with disk-bound flushes; results keep `to_read` order.
    let workers = std::thread::available_parallelism()
        .map_or(2, std::num::NonZero::get)
        .clamp(2, 6)
        .min(to_read.len().max(1));
    let cloned = std::sync::atomic::AtomicUsize::new(0);
    let slots = crate::parallel::try_map(&to_read, workers, |f| {
        // Opened first, so a file nobody else may read (a DAW has it) is named.
        let file = File::open(&f.abs).map_err(|e| IngestError::Unreadable(f.rel.clone(), e))?;
        // Big files first try to share disk space with the folder (docs/spec.md §5, "File
        // objects"); small ones gain nothing and stay plain chunks.
        if f.size >= u64::from(crate::store::MAX_CHUNK) {
            if let Some(rec) = blobs.ingest_clone(&f.abs)? {
                cloned.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                return Ok(rec);
            }
        }
        crate::store::ingest_reader_unsynced(blobs, file).map_err(IngestError::from)
    });
    // One flush for the whole folder, before any manifest can name these chunks.
    blobs.sync_barrier()?;
    let mut read = slots.into_iter();
    let mut entries = Vec::with_capacity(found.len());
    let (mut bytes, mut reused) = (0, 0);
    for (f, k) in found.iter().zip(known) {
        let (size, file_hash, chunks) = if let Some(e) = k {
            reused += 1;
            (e.size, e.file_hash, e.chunks.clone())
        } else {
            match read.next().flatten() {
                Some(r) => {
                    let rec = r?;
                    (rec.size, rec.file_hash, rec.chunks)
                }
                // Skipped after another file failed; that error is returned when reached.
                None => continue,
            }
        };
        bytes += size;
        entries.push(ManifestEntry {
            path: f.rel.clone(),
            size,
            executable: f.executable,
            file_hash,
            chunks,
        });
    }
    Ok((entries, bytes, reused, cloned.into_inner()))
}

struct Walk<'a> {
    rules: &'a IgnoreRules,
    exclude: &'a [PathBuf],
    found: Vec<Found>,
    /// Every folder entered, `/`-separated without a trailing slash.
    dirs: Vec<String>,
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
            dirs: Vec::new(),
            warnings: Vec::new(),
            problems: Vec::new(),
        };
        walk.visit(root, "")?;
        Ok(walk)
    }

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
                    self.dirs.push(rel.clone());
                    self.visit(&entry.path(), &format!("{rel}/"))?;
                }
            } else if ft.is_file() {
                if !self.rules.is_ignored(&name, false) {
                    let meta = entry.metadata()?;
                    self.found.push(Found {
                        executable: is_executable(&meta),
                        size: meta.len(),
                        mtime_ns: crate::platform::mtime_ns(&meta),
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

    fn skips_dir(&self, name: &str, path: &Path) -> bool {
        self.rules.is_ignored(name, true)
            || ALWAYS_EXCLUDED_DIRS.contains(&name)
            || is_system_folder(name)
            || path
                .canonicalize()
                .is_ok_and(|canon| self.exclude.contains(&canon))
    }
}

/// Where false (Windows), a scan reports every file non-executable; see [`inherit_executable`].
pub const TRACKS_EXECUTABLE: bool = cfg!(unix);

/// Files unchanged since `previous` keep its executable bit, so re-saving a Mac folder on Windows
/// doesn't record every script losing it. New or edited files stay non-executable.
pub fn inherit_executable(scanned: Manifest, previous: &Manifest) -> Result<Manifest, ModelError> {
    let before: BTreeMap<&str, &ManifestEntry> = previous
        .entries()
        .iter()
        .map(|e| (e.path.as_str(), e))
        .collect();
    let (mut entries, dirs) = scanned.into_parts();
    for e in &mut entries {
        if let Some(old) = before.get(e.path.as_str()) {
            if old.file_hash == e.file_hash {
                e.executable = old.executable;
            }
        }
    }
    Manifest::with_dirs(entries, dirs)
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
