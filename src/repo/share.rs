//! `stemma share-space`: for a store kept as separate copies, makes the big files of a folder
//! that still match stored content into clones and frees the loose copies (a dry run unless
//! applied). Why: docs/decisions/2026-12-13-store-clone-file-objects.md, "Reclaiming space".

use super::{DataDir, Repo, RepoError};
use crate::model::Hash;
use crate::store::{LooseFileStore, Sharing, StoreError, MAX_CHUNK};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Default, PartialEq, Eq)]
pub struct ShareReport {
    /// Big files whose content the store keeps.
    pub matched: usize,
    /// Big files the store does not keep (new or changed since): left alone.
    pub not_stored: usize,
    /// Matched, but this drive (or the folder and store together) cannot clone.
    pub cannot_clone: usize,
    /// Loose chunks replaced (or, in a dry run, that would be) and their bytes.
    pub chunks: usize,
    pub bytes: u64,
}

/// Never follows symlinks and never enters the data directory. The store must not be serving
/// (the caller holds its exclusive lock).
pub fn share_space(
    dd: &DataDir,
    repo: &Repo,
    folder: &Path,
    apply: bool,
) -> Result<ShareReport, RepoError> {
    if !folder.is_dir() {
        return Err(RepoError::Invalid(format!(
            "{} is not a folder",
            folder.display()
        )));
    }
    let mut stored: HashSet<Hash> = HashSet::new();
    for sid in repo.all_snapshot_ids()? {
        for e in repo.manifest_of(&sid)?.entries() {
            if e.size >= u64::from(MAX_CHUNK) {
                stored.insert(e.file_hash);
            }
        }
    }
    let store = LooseFileStore::new(dd.objects_dir(), dd.tmp_dir())
        .map_err(StoreError::from)?
        .with_clones(dd.config.clone_files);
    let skip = crate::platform::canonicalize(dd.root()).ok();
    let mut files = Vec::new();
    walk(folder, skip.as_deref(), &mut files).map_err(StoreError::from)?;
    let wanted = |h: &Hash| stored.contains(h);
    let mut report = ShareReport::default();
    for path in files {
        match store.share_space_with(&path, &wanted, apply)? {
            Sharing::NotStored => report.not_stored += 1,
            Sharing::CannotClone => {
                report.matched += 1;
                report.cannot_clone += 1;
            }
            Sharing::Would { chunks, bytes } | Sharing::Done { chunks, bytes } => {
                report.matched += 1;
                report.chunks += chunks;
                report.bytes += bytes;
            }
        }
    }
    if apply && report.matched > report.cannot_clone {
        repo.note_store_feature(super::FILE_OBJECTS)?;
    }
    Ok(report)
}

/// Regular files of at least `MAX_CHUNK` bytes under `dir`.
fn walk(dir: &Path, skip: Option<&Path>, out: &mut Vec<PathBuf>) -> std::io::Result<()> {
    if skip.is_some_and(|s| crate::platform::canonicalize(dir).is_ok_and(|d| d == s)) {
        return Ok(());
    }
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        if kind.is_dir() {
            walk(&entry.path(), skip, out)?;
        } else if kind.is_file() && entry.metadata()?.len() >= u64::from(MAX_CHUNK) {
            out.push(entry.path());
        }
    }
    Ok(())
}
