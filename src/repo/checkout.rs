use super::{Repo, RepoError};
use crate::model::{Hash, Hasher};
use crate::store::write_file;
use std::fs::{self, File};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};

#[derive(Debug, PartialEq, Eq)]
pub struct CheckoutReport {
    pub files: usize,
    pub bytes: u64,
    /// Files restored as copy-on-write clones of the store's own (no extra disk space).
    pub cloned: usize,
}

/// Hashes everything written through it, so the finished file can be verified.
struct Tee<W> {
    inner: W,
    hasher: Hasher,
}

impl<W: Write> Write for Tee<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.inner.write(buf)?;
        self.hasher.update(&buf[..n]);
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

fn safe_join(dest: &Path, rel: &str) -> Result<PathBuf, RepoError> {
    crate::ingest::safe_join(dest, rel)
        .map_err(|path| RepoError::Invalid(format!("unsafe path in manifest: {path}")))
}

/// `dest` must not exist or be an empty directory. On error, already-written files stay in `dest`
/// (never in the data directory).
pub fn checkout(repo: &Repo, snapshot: &Hash, dest: &Path) -> Result<CheckoutReport, RepoError> {
    let manifest = repo.manifest_of(snapshot)?;
    match fs::read_dir(dest) {
        Ok(mut it) => {
            if it.next().is_some() {
                return Err(RepoError::Invalid(format!(
                    "{} is not empty",
                    dest.display()
                )));
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            fs::create_dir_all(dest).map_err(store_io)?;
        }
        Err(e) => return Err(store_io(e)),
    }

    let mut report = CheckoutReport {
        files: 0,
        bytes: 0,
        cloned: 0,
    };
    for dir in manifest.dirs() {
        fs::create_dir_all(safe_join(dest, dir)?).map_err(store_io)?;
    }
    for entry in manifest.entries() {
        let target = safe_join(dest, &entry.path)?;
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(store_io)?;
        }
        // A file the store keeps as a clone comes back as a clone of it: no extra space.
        let (written, hash) = if repo.blobs().clone_out(&entry.file_hash, &target)? {
            let mut h = Hasher::new();
            let n =
                io::copy(&mut File::open(&target).map_err(store_io)?, &mut h).map_err(store_io)?;
            report.cloned += 1;
            (n, h.finalize())
        } else {
            let file = File::create(&target).map_err(store_io)?;
            let mut tee = Tee {
                inner: BufWriter::new(file),
                hasher: Hasher::new(),
            };
            let written = write_file(repo.blobs(), &entry.chunks, &mut tee)?;
            tee.flush().map_err(store_io)?;
            (written, tee.hasher.finalize())
        };
        if written != entry.size || hash != entry.file_hash {
            return Err(RepoError::Invalid(format!(
                "{}: restored content does not match the recorded hash (store is corrupt; run `stemma verify`)",
                entry.path
            )));
        }
        set_executable(&target, entry.executable).map_err(store_io)?;
        report.files += 1;
        report.bytes += written;
    }
    Ok(report)
}

fn store_io(e: io::Error) -> RepoError {
    RepoError::Store(e.into())
}

#[cfg(unix)]
fn set_executable(path: &Path, exec: bool) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mode = if exec { 0o755 } else { 0o644 };
    fs::set_permissions(path, fs::Permissions::from_mode(mode))
}

#[cfg(not(unix))]
fn set_executable(_: &Path, _: bool) -> io::Result<()> {
    Ok(())
}
