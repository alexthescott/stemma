//! Safe paths, partial-download files and folder housekeeping on this computer.

use super::super::scan;
use super::mirror::TRASH_DIR;
use super::{failed, DownError, Entry, PART_SUFFIX};
use std::collections::HashSet;
use std::fs::{self};
use std::path::{Path, PathBuf};

/// Joins a name from the server onto the folder, refusing anything that could escape it.
pub fn safe_join(root: &Path, rel: &str) -> Result<PathBuf, DownError> {
    crate::ingest::safe_join(root, rel).map_err(|path| {
        DownError::Failed(format!(
            "the server sent a file name that is not safe to write: {path}"
        ))
    })
}

/// Where a file from the server may be written or removed: inside the folder, and not by way of a
/// symlink in the folder, which could lead anywhere (a linked sample library, say). Scanning never
/// follows symlinks, so a file behind one would look missing here and be fetched every time.
pub fn write_path(root: &Path, rel: &str) -> Result<PathBuf, DownError> {
    let dest = safe_join(root, rel)?;
    let mut at = root.to_path_buf();
    let mut parts = rel.split('/').peekable();
    while let Some(part) = parts.next() {
        if parts.peek().is_none() {
            break; // the file's own name: replacing a link replaces only the link
        }
        at.push(part);
        match fs::symlink_metadata(&at) {
            Ok(m) if m.file_type().is_symlink() => {
                return Err(DownError::Refused(format!(
                    "{rel} is inside {}, which is a symbolic link. Stemma does not follow links, \
                     so nothing was changed; replace the link with a real folder to sync this file.",
                    at.display()
                )))
            }
            Ok(_) => {}
            Err(_) => break, // not there yet, so nothing below it can be a link
        }
    }
    Ok(dest)
}

/// Whether `old` and `new` (folder-relative, differing only in case, in any part of the path)
/// are one file on this drive: APFS and NTFS by default ignore case, so writing `new` and then
/// removing `old` would remove the only copy. Read from the folders' listings, which keep names
/// as they were written, so it needs no inode numbers and works the same on every system.
pub(in crate::client) fn same_file_by_case(root: &Path, old: &str, new: &str) -> bool {
    if old == new || old.to_lowercase() != new.to_lowercase() {
        return false;
    }
    let Ok(new_path) = safe_join(root, new) else {
        return false;
    };
    // `new` reaches a file, and the names on the way there are spelled as `old` is: on a drive
    // that tells case apart, `new` is missing or spelled as itself.
    fs::symlink_metadata(new_path).is_ok() && spelled_here(root, new).as_deref() == Some(old)
}

/// How the folder's listings spell `rel`, part by part: the exact name where one is there,
/// otherwise the one name that differs only in case. `None` if a part is missing or ambiguous.
fn spelled_here(root: &Path, rel: &str) -> Option<String> {
    let mut at = root.to_path_buf();
    let mut out = Vec::new();
    for part in rel.split('/') {
        let name = listed_as(&at, part)?;
        at.push(&name);
        out.push(name);
    }
    Some(out.join("/"))
}

/// The name in `dir`'s listing that is `want`, or that differs from it only in case.
fn listed_as(dir: &Path, want: &str) -> Option<String> {
    let lower = want.to_lowercase();
    let mut found = None;
    for e in fs::read_dir(dir).ok()?.filter_map(Result::ok) {
        let name = e.file_name().to_string_lossy().into_owned();
        if name == want {
            return Some(name);
        }
        if name.to_lowercase() == lower {
            if found.is_some() {
                return None; // two spellings side by side: not a case-insensitive drive
            }
            found = Some(name);
        }
    }
    found
}

/// Gives `old` the name `new`, which differs only in case (see [`same_file_by_case`]): each
/// folder on the way, then the file. A folder already spelled as `new` (renamed for another file
/// in it) is left as it is, so renaming several files from one folder works in any order.
pub(in crate::client) fn rename_case(root: &Path, old: &str, new: &str) -> Result<(), DownError> {
    write_path(root, old)?;
    write_path(root, new)?;
    let mut at = root.to_path_buf();
    for part in new.split('/') {
        let here = listed_as(&at, part).unwrap_or_else(|| part.to_string());
        if here != part {
            let (from, to) = (at.join(&here), at.join(part));
            crate::platform::retry_in_use(|| fs::rename(&from, &to))
                .map_err(|x| super::applying::in_use_or_failed("rename", &from, x))?;
            sync_dir(&at);
        }
        at.push(part);
    }
    Ok(())
}

pub(in crate::client) fn temp_path(dest: &Path, e: &Entry) -> PathBuf {
    let path_id = &blake3::hash(e.path.as_bytes()).to_hex()[..8];
    let name = format!(
        "{path_id}-{}{PART_SUFFIX}",
        crate::platform::short12(&e.hash)
    );
    dest.with_file_name(name)
}

/// True for a name only [`temp_path`] makes, so nothing a person named is ever mistaken for one.
fn is_part_name(name: &str) -> bool {
    name.strip_suffix(PART_SUFFIX)
        .and_then(|stem| stem.split_once('-'))
        .is_some_and(|(id, hash)| {
            id.len() == 8
                && !hash.is_empty()
                && id
                    .bytes()
                    .chain(hash.bytes())
                    .all(|b| b.is_ascii_hexdigit())
        })
}

/// Removes temporary downloads from earlier runs that this one will not use: the version moved
/// on, or the file is no longer wanted. Without this they would sit in the folder for good.
pub(in crate::client) fn clear_stale_parts(root: &Path, keep: &HashSet<PathBuf>) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        let name = entry.file_name();
        if kind.is_dir() {
            if name != TRASH_DIR && name != ".stemma" {
                clear_stale_parts(&entry.path(), keep);
            }
        } else if kind.is_file()
            && is_part_name(&name.to_string_lossy())
            && !keep.contains(&entry.path())
        {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// The temporary downloads a run over `entries` will use.
pub(in crate::client) fn parts_for<'a>(
    root: &Path,
    entries: impl Iterator<Item = &'a Entry>,
) -> HashSet<PathBuf> {
    entries
        .filter_map(|e| Some(temp_path(&safe_join(root, &e.path).ok()?, e)))
        .collect()
}

/// `None` if the file does not exist.
pub(in crate::client) fn current_hash(p: &Path) -> Result<Option<String>, DownError> {
    match fs::symlink_metadata(p) {
        Ok(m) if m.is_file() => scan::hash_file(p).map(Some).map_err(|e| {
            failed(
                &format!("cannot read {}", p.display()),
                crate::platform::io_text(&e),
            )
        }),
        Ok(_) => Err(DownError::Refused(format!(
            "{} is not a regular file (a folder or link is in the way); nothing was changed",
            p.display()
        ))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(failed(&format!("cannot read {}", p.display()), e)),
    }
}

pub(in crate::client) use crate::platform::sync_dir;

pub(in crate::client) fn prune_empty_parents(root: &Path, file: &Path) {
    let mut dir = file.parent();
    while let Some(d) = dir {
        if d == root || !d.starts_with(root) || fs::remove_dir(d).is_err() {
            break; // not empty (or not ours to remove): stop, never recurse
        }
        dir = d.parent();
    }
}
