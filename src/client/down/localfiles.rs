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

/// A file the person changed while a sync was running: it is left as it is, nothing further is
/// touched, and nothing is lost. One text for every flow that writes into a folder.
pub(in crate::client) fn changed_meanwhile(p: &str) -> DownError {
    DownError::Refused(format!(
        "{p} was changed on this computer while this was running, so it was left as it is and \
         nothing further was touched. Nothing is lost; check the folder and try again."
    ))
}

/// A new file's name is taken by something no synced version has (an ignored junk file, say).
pub(in crate::client) fn unseen_in_the_way(p: &str) -> DownError {
    DownError::Refused(format!(
        "{p} already exists here but is not part of any synced version, so it will not be \
         overwritten. Move it away and try again. Nothing was changed."
    ))
}

/// Pairs each new name with an old one that is the same file on a drive that ignores case, so a
/// case-only rename is done in place and never as a write followed by a delete (which would
/// delete the file). Each old name is used once. Returns `(new, old)` in the order of `news`.
pub(in crate::client) fn pair_case_renames<'a>(
    root: &Path,
    news: impl IntoIterator<Item = &'a str>,
    olds: impl IntoIterator<Item = &'a str>,
) -> Vec<(&'a str, &'a str)> {
    let olds: Vec<&str> = olds.into_iter().collect();
    let mut out: Vec<(&str, &str)> = Vec::new();
    for new in news {
        let old = olds
            .iter()
            .find(|o| !out.iter().any(|(_, used)| used == *o) && same_file_by_case(root, o, new));
        if let Some(old) = old {
            out.push((new, old));
        }
    }
    out
}

/// `trash/<rel>`, or `trash/<rel>.<n>` when that is taken, with its folder made: nothing already
/// in the trash is ever replaced.
pub(in crate::client) fn trash_slot(trash: &Path, rel: &str) -> Result<PathBuf, DownError> {
    let base = safe_join(trash, rel)?;
    if let Some(parent) = base.parent() {
        fs::create_dir_all(parent)
            .map_err(|x| failed(&format!("cannot create {}", parent.display()), x))?;
    }
    let mut to = base.clone();
    let mut n = 0u32;
    while fs::symlink_metadata(&to).is_ok() {
        n += 1;
        to = PathBuf::from(format!("{}.{n}", base.display()));
    }
    Ok(to)
}

/// Where a server file may be written or removed: inside the folder and never through a symlink
/// in it. Scanning never follows symlinks, so a file behind one looks missing and is refetched.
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

/// Whether `old` and `new` (differing only in case) are one file here: APFS and NTFS ignore case
/// by default, so writing `new` then removing `old` would remove the only copy.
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
        // As every path here is spelled; the drive may keep an accent as a letter of its own.
        let name = crate::ingest::nfc(&e.file_name().to_string_lossy());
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

/// Renames each folder on the way, then the file. A folder already spelled as `new` is left as
/// it is, so several renames out of one folder work in any order.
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

/// Removes temporary downloads from earlier runs that this run won't use.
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
            crate::client::remove_logged(&entry.path());
        }
    }
}

pub(in crate::client) fn parts_for<'a>(
    root: &Path,
    entries: impl Iterator<Item = &'a Entry>,
) -> HashSet<PathBuf> {
    entries
        .filter_map(|e| {
            let dest = safe_join(root, &e.path).ok()?;
            Some(super::staged_path(root, &e.path, &dest, e))
        })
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
        // Not a directory: a file stands where a folder above it goes, so it is not there either.
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(None)
        }
        Err(e) => Err(failed(&format!("cannot read {}", p.display()), e)),
    }
}

pub(in crate::client) use crate::platform::sync_dir;

pub(in crate::client) fn prune_empty_parents(root: &Path, file: &Path) {
    let mut dir = file.parent();
    while let Some(d) = dir {
        if d == root || !d.starts_with(root) || crate::platform::remove_dir(d).is_err() {
            break; // not empty (or not ours to remove): stop, never recurse
        }
        dir = d.parent();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trash_slot_never_reuses_a_name_and_makes_its_folder() {
        let d = tempfile::tempdir().unwrap();
        let first = trash_slot(d.path(), "a/b.wav").unwrap();
        assert_eq!(first, d.path().join("a/b.wav"));
        fs::write(&first, b"1").unwrap();
        let second = trash_slot(d.path(), "a/b.wav").unwrap();
        assert_eq!(second, d.path().join("a/b.wav.1"));
        assert!(trash_slot(d.path(), "../x").is_err());
    }

    /// "é" as one letter in the listing's version, as "e" and an accent on the drive.
    #[test]
    fn a_name_is_found_however_the_drive_spells_its_accents() {
        let d = tempfile::tempdir().unwrap();
        fs::write(d.path().join("Cafe\u{301}.wav"), b"k").unwrap();
        assert_eq!(
            listed_as(d.path(), "caf\u{e9}.wav").as_deref(),
            Some("Caf\u{e9}.wav")
        );
    }

    #[test]
    fn case_renames_pair_each_old_name_once() {
        let d = tempfile::tempdir().unwrap();
        fs::write(d.path().join("Kick.wav"), b"k").unwrap();
        let ignores_case = d.path().join("KICK.WAV").exists();
        let pairs = pair_case_renames(
            d.path(),
            ["kick.wav", "KICK.wav", "snare.wav"],
            ["Kick.wav"],
        );
        let expected: &[(&str, &str)] = if ignores_case {
            &[("kick.wav", "Kick.wav")]
        } else {
            &[]
        };
        assert_eq!(pairs, expected);
    }
}
