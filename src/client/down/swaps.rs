//! A name that was a file and is now a folder, or the other way round. The old one has to go
//! before the new one can arrive, which is the reverse of the usual order.
//! why: docs/sync-model.md, "A file that became a folder"

use super::folders::remove_if_empty;
use super::localfiles::{safe_join, temp_path};
use super::mirror::TRASH_DIR;
use super::transfer::make_parent;
use super::{DownError, Entry, PART_SUFFIX};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

/// `a/b/c` -> `a/b`, `a`.
fn above(path: &str) -> impl Iterator<Item = &str> {
    path.rmatch_indices('/').map(|(i, _)| &path[..i])
}

/// Of the files a transfer removes, those standing where one it writes goes. Compared without
/// case, as the drives where it matters are.
pub(in crate::client) fn in_the_way<'a>(
    writes: &[&str],
    removes: impl IntoIterator<Item = &'a str>,
) -> BTreeSet<&'a str> {
    let writes: Vec<String> = writes.iter().map(|w| w.to_lowercase()).collect();
    let files: BTreeSet<&str> = writes.iter().map(String::as_str).collect();
    let folders: BTreeSet<&str> = writes.iter().flat_map(|w| above(w)).collect();
    removes
        .into_iter()
        .filter(|r| {
            let r = r.to_lowercase();
            folders.contains(r.as_str()) || above(&r).any(|a| files.contains(a))
        })
        .collect()
}

/// The file standing where a folder above `rel` goes, if any.
fn file_above(root: &Path, rel: &str) -> Option<PathBuf> {
    let mut at = root.to_path_buf();
    for part in rel.split('/') {
        at.push(part);
        match fs::symlink_metadata(&at) {
            Ok(m) if m.is_dir() => {}
            Ok(_) if at.as_path() != root.join(rel) => return Some(at),
            _ => return None,
        }
    }
    None
}

/// Where the download for `rel` waits: beside where it goes or, while a file stands in for one of
/// the folders above it, beside that file.
pub(in crate::client) fn staged_path(root: &Path, rel: &str, dest: &Path, e: &Entry) -> PathBuf {
    match file_above(root, rel) {
        Some(file) => temp_path(&file, e),
        None => temp_path(dest, e),
    }
}

/// Whether `rel` names a folder here now.
pub(in crate::client) fn is_folder(dest: &Path) -> bool {
    fs::symlink_metadata(dest).is_ok_and(|m| m.is_dir())
}

/// Before anything changes: every file under a folder that has to make way, and every file where
/// a folder goes, must be one the transfer removes anyway.
pub(in crate::client) fn refuse_unless_clear(
    root: &Path,
    writes: &[&str],
    removes: &BTreeSet<&str>,
) -> Result<(), DownError> {
    let going: BTreeSet<String> = removes.iter().map(|r| r.to_lowercase()).collect();
    for w in writes {
        let dest = safe_join(root, w)?;
        let stays = if is_folder(&dest) {
            staying_under(&dest, w, &going)
        } else {
            file_above(root, w)
                .and_then(|f| relative(root, &f))
                .filter(|f| !going.contains(&f.to_lowercase()))
        };
        if let Some(stays) = stays {
            return Err(DownError::Refused(format!(
                "the new version's {w} cannot be put in place: {stays} is in its way here, and one \
                 name cannot be both a file and a folder. Move {stays} away (or rename it) and try \
                 again. Nothing was changed."
            )));
        }
    }
    Ok(())
}

fn relative(root: &Path, path: &Path) -> Option<String> {
    let rel = path.strip_prefix(root).ok()?;
    Some(crate::ingest::nfc(
        &rel.to_string_lossy().replace('\\', "/"),
    ))
}

/// The first thing at or under `dir` that would be left there: a file not on its way out (and
/// not junk), or a folder holding none that is. A folder that was only ever empty may be the
/// person's own.
fn staying_under(dir: &Path, rel: &str, going: &BTreeSet<String>) -> Option<String> {
    let entries = match fs::read_dir(dir) {
        Ok(e) => e,
        Err(_) => return Some(rel.to_owned()),
    };
    let mut held_synced_files = false;
    for entry in entries.flatten() {
        let name = crate::ingest::nfc(&entry.file_name().to_string_lossy());
        let at = format!("{rel}/{name}");
        let kind = entry.file_type().ok();
        if kind.is_some_and(|k| k.is_dir()) && name != TRASH_DIR {
            if let Some(found) = staying_under(&entry.path(), &at, going) {
                return Some(found);
            }
            held_synced_files = true;
        } else if going.contains(&at.to_lowercase()) {
            held_synced_files = true;
        } else if !super::folders::is_os_junk(&name) && !name.ends_with(PART_SUFFIX) {
            return Some(at);
        }
    }
    (!held_synced_files).then(|| rel.to_owned())
}

/// After the files in the way are gone: takes away what is left of a folder standing at `dest`
/// (only empty folders and the system's junk; [`refuse_unless_clear`] made sure), and makes the
/// folder `dest` goes in.
pub(in crate::client) fn make_way(dest: &Path) -> Result<(), DownError> {
    if is_folder(dest) {
        remove_empty_tree(dest);
    }
    make_parent(dest)
}

fn remove_empty_tree(dir: &Path) {
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        if entry.file_type().is_ok_and(|t| t.is_dir()) {
            remove_empty_tree(&entry.path());
        }
    }
    remove_if_empty(dir);
}

#[cfg(test)]
mod tests {
    use super::super::super::testkit::{entry, write};
    use super::*;

    #[test]
    fn what_is_in_the_way_is_found_in_both_directions_and_any_case() {
        let got = in_the_way(
            &["stems/kick.wav", "dir", "other.wav", "Vox/a/b.wav"],
            [
                "Stems",
                "dir/a.wav",
                "DIR/deep/b.wav",
                "dir2/x",
                "vox/a",
                "gone",
            ],
        );
        assert_eq!(
            got.into_iter().collect::<Vec<_>>(),
            ["DIR/deep/b.wav", "Stems", "dir/a.wav", "vox/a"]
        );
    }

    #[test]
    fn a_download_waits_beside_the_file_that_blocks_its_folder() {
        let d = tempfile::tempdir().unwrap();
        write(d.path(), "a/stems", b"file");
        let e = entry("a/stems/deep/kick.wav", b"k");
        let dest = d.path().join("a/stems/deep/kick.wav");
        let staged = staged_path(d.path(), &e.path, &dest, &e);
        assert_eq!(staged.parent().unwrap(), d.path().join("a"));
        let e = entry("new/kick.wav", b"k");
        let dest = d.path().join("new/kick.wav");
        let staged = staged_path(d.path(), &e.path, &dest, &e);
        assert_eq!(staged.parent().unwrap(), d.path().join("new"));
    }

    #[test]
    fn a_folder_holding_something_that_stays_is_named_before_anything_changes() {
        let d = tempfile::tempdir().unwrap();
        write(d.path(), "dir/a.wav", b"a");
        write(d.path(), "dir/Thumbs.db", b"junk");
        write(d.path(), "stems", b"file");
        let check = |writes: &[&str], removes: &[&str]| {
            refuse_unless_clear(d.path(), writes, &removes.iter().copied().collect())
        };
        check(&["dir"], &["dir/a.wav"]).unwrap();
        check(&["stems/kick.wav"], &["stems"]).unwrap();
        let err = check(&["dir"], &[]).unwrap_err().to_string();
        assert!(err.contains("dir/a.wav"), "{err}");
        fs::create_dir(d.path().join("dir/made here")).unwrap();
        let err = check(&["dir"], &["dir/a.wav"]).unwrap_err().to_string();
        assert!(err.contains("dir/made here"), "{err}");
        fs::remove_dir(d.path().join("dir/made here")).unwrap();
        let err = check(&["stems/kick.wav"], &[]).unwrap_err().to_string();
        assert!(
            err.contains("stems/kick.wav") && err.contains("Move stems away"),
            "{err}"
        );

        fs::remove_file(d.path().join("dir/a.wav")).unwrap();
        make_way(&d.path().join("dir")).unwrap();
        assert!(!d.path().join("dir").exists());
    }
}
