//! Empty folders on the way down. Why: docs/sync-model.md, "Empty folders".
//!
//! Files move first; this runs after. It only ever makes folders and removes ones that are empty,
//! so it can't lose anything a person made.

use super::localfiles::{sync_dir, write_path};
use super::{failed, DownError};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

/// What [`apply_folders`] would do, changing nothing: the folders it would make and remove.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct FoldersPlan {
    pub made: Vec<String>,
    pub removed: Vec<String>,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct FoldersApplied {
    pub made: usize,
    pub removed: usize,
}

/// Names the operating system scatters into folders the person never looked at. A folder holding
/// only these is empty as far as syncing goes (the scan skips them too), so it may be removed.
/// Never a project's own ignore patterns: those can match real work.
pub(super) fn is_os_junk(name: &str) -> bool {
    matches!(name, ".DS_Store" | "Thumbs.db" | "desktop.ini" | "Icon\r") || name.starts_with("._")
}

/// The OS junk in `dir` when that is all it holds; `None` when it holds anything else (or is gone).
fn only_junk(dir: &Path) -> Option<Vec<PathBuf>> {
    let mut junk = Vec::new();
    for entry in fs::read_dir(dir).ok()? {
        let entry = entry.ok()?;
        let is_file = entry.file_type().is_ok_and(|t| t.is_file());
        if !is_file || !is_os_junk(&entry.file_name().to_string_lossy()) {
            return None;
        }
        junk.push(entry.path());
    }
    Some(junk)
}

/// Removes `dir` if nothing but OS junk is in it. False when it holds anything else (or is gone).
pub(super) fn remove_if_empty(dir: &Path) -> bool {
    let Some(junk) = only_junk(dir) else {
        return false;
    };
    junk.iter().all(|p| crate::platform::remove_file(p).is_ok())
        && crate::platform::remove_dir(dir).is_ok()
}

/// The folders [`apply_folders`] would make and remove, for a plan shown before anything changes.
/// A name that cannot be written here is left out; applying refuses it.
pub fn plan_folders(root: &Path, base: &[String], target: &[String]) -> FoldersPlan {
    let mut plan = FoldersPlan::default();
    for d in target {
        let Ok(dest) = write_path(root, d) else {
            continue;
        };
        // A file where the folder goes wins (see apply_folders), so nothing is made.
        if fs::symlink_metadata(&dest).is_err() {
            plan.made.push(d.clone());
        }
    }
    let keep: HashSet<&str> = target.iter().map(String::as_str).collect();
    for d in base.iter().filter(|d| !keep.contains(d.as_str())) {
        let Ok(dest) = write_path(root, d) else {
            continue;
        };
        if only_junk(&dest).is_some() {
            plan.removed.push(d.clone());
        }
    }
    plan
}

/// Makes the folders of `target` and removes those the version left behind: in `base`, not in
/// `target`, and empty here. A folder with anything in it stays.
pub fn apply_folders(
    root: &Path,
    base: &[String],
    target: &[String],
) -> Result<FoldersApplied, DownError> {
    let mut done = FoldersApplied::default();
    for d in target {
        let dest = write_path(root, d)?;
        if fs::symlink_metadata(&dest).is_ok_and(|m| m.is_dir()) {
            continue;
        }
        match fs::create_dir_all(&dest) {
            Ok(()) => {
                done.made += 1;
                if let Some(parent) = dest.parent() {
                    sync_dir(parent);
                }
            }
            // A file where the folder goes: the file wins, and the next push settles it.
            Err(_) if dest.exists() && !dest.is_dir() => {}
            Err(e) => return Err(failed(&format!("cannot create {}", dest.display()), e)),
        }
    }
    let keep: HashSet<&str> = target.iter().map(String::as_str).collect();
    for d in base.iter().filter(|d| !keep.contains(d.as_str())) {
        let dest = write_path(root, d)?;
        if !remove_if_empty(&dest) {
            continue;
        }
        done.removed += 1;
        // The folders above it existed only to hold it; they go too if that leaves them empty.
        let mut up = dest.parent();
        while let Some(p) = up {
            let rel = p.strip_prefix(root).ok().and_then(Path::to_str);
            let kept = rel.is_none_or(|r| r.is_empty() || holds_any(r, target));
            if kept || !remove_if_empty(p) {
                break;
            }
            up = p.parent();
        }
    }
    Ok(done)
}

/// Whether `dir` is one of `dirs` or above one.
fn holds_any(dir: &str, dirs: &[String]) -> bool {
    dirs.iter()
        .any(|d| d == dir || d.strip_prefix(dir).is_some_and(|r| r.starts_with('/')))
}

/// A hard pull makes the folder identical to the node's version: also removes every empty folder
/// in `local` that `target` does not list.
pub fn match_folders(
    root: &Path,
    local: &[String],
    target: &[String],
) -> Result<FoldersApplied, DownError> {
    let extra: Vec<String> = local
        .iter()
        .filter(|d| !target.contains(d))
        .cloned()
        .collect();
    apply_folders(root, &extra, target)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dirs(root: &Path) -> Vec<String> {
        let mut out = Vec::new();
        let mut stack = vec![root.to_path_buf()];
        while let Some(d) = stack.pop() {
            for e in fs::read_dir(&d).unwrap().flatten() {
                if e.path().is_dir() {
                    out.push(
                        e.path()
                            .strip_prefix(root)
                            .unwrap()
                            .to_string_lossy()
                            .replace('\\', "/"),
                    );
                    stack.push(e.path());
                }
            }
        }
        out.sort();
        out
    }

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| (*x).to_owned()).collect()
    }

    #[test]
    fn makes_the_versions_folders_and_nothing_more() {
        let d = tempfile::tempdir().unwrap();
        fs::create_dir(d.path().join("mine")).unwrap();
        let want = s(&["Ableton Project Info", "a/b"]);
        let done = apply_folders(d.path(), &[], &want).unwrap();
        assert_eq!(done.made, 2);
        assert_eq!(dirs(d.path()), ["Ableton Project Info", "a", "a/b", "mine"]);
        assert_eq!(
            apply_folders(d.path(), &[], &want).unwrap(),
            FoldersApplied::default(),
            "nothing to do the second time"
        );
    }

    #[test]
    fn a_folder_the_version_dropped_goes_only_while_it_is_empty() {
        let d = tempfile::tempdir().unwrap();
        for p in ["gone", "kept", "deep/er", "junky"] {
            fs::create_dir_all(d.path().join(p)).unwrap();
        }
        fs::write(d.path().join("kept/song.wav"), b"work").unwrap();
        fs::write(d.path().join("junky/.DS_Store"), b"x").unwrap();
        let base = s(&["gone", "kept", "deep/er", "junky"]);
        let done = apply_folders(d.path(), &base, &[]).unwrap();
        assert_eq!(done.removed, 3);
        assert_eq!(dirs(d.path()), ["kept"]);
        assert!(d.path().join("kept/song.wav").exists());
    }

    #[test]
    fn a_folder_with_a_real_file_or_a_project_ignored_file_stays() {
        let d = tempfile::tempdir().unwrap();
        fs::create_dir(d.path().join("gone")).unwrap();
        fs::write(d.path().join("gone/notes.tmp"), b"mine").unwrap();
        let done = apply_folders(d.path(), &s(&["gone"]), &[]).unwrap();
        assert_eq!(done.removed, 0);
        assert!(d.path().join("gone/notes.tmp").exists());
    }

    #[test]
    fn a_folder_above_one_the_version_still_has_stays() {
        let d = tempfile::tempdir().unwrap();
        fs::create_dir_all(d.path().join("a/b")).unwrap();
        fs::create_dir(d.path().join("a/c")).unwrap();
        fs::create_dir(d.path().join("mine")).unwrap();
        let done = apply_folders(d.path(), &s(&["a/b", "a/c"]), &s(&["a/b"])).unwrap();
        assert_eq!(done.removed, 1);
        assert_eq!(dirs(d.path()), ["a", "a/b", "mine"]);
    }

    #[test]
    fn the_plan_names_what_applying_then_does() {
        let d = tempfile::tempdir().unwrap();
        for p in ["gone", "kept", "here"] {
            fs::create_dir(d.path().join(p)).unwrap();
        }
        fs::write(d.path().join("kept/song.wav"), b"work").unwrap();
        fs::write(d.path().join("blocked"), b"a file").unwrap();
        let base = s(&["gone", "kept"]);
        let target = s(&["new/inner", "here", "blocked"]);
        let plan = plan_folders(d.path(), &base, &target);
        assert_eq!(plan.made, ["new/inner"]);
        assert_eq!(plan.removed, ["gone"]);
        assert_eq!(
            dirs(d.path()),
            ["gone", "here", "kept"],
            "a plan changes nothing"
        );
        let done = apply_folders(d.path(), &base, &target).unwrap();
        assert_eq!((done.made, done.removed), (1, 1));
    }

    #[test]
    fn a_name_that_climbs_out_is_refused() {
        let d = tempfile::tempdir().unwrap();
        assert!(apply_folders(d.path(), &[], &s(&["../outside"])).is_err());
        assert!(apply_folders(d.path(), &[], &s(&["/abs"])).is_err());
    }

    #[test]
    fn a_hard_pull_clears_empty_folders_the_version_lacks() {
        let d = tempfile::tempdir().unwrap();
        for p in ["stray", "keep/inner", "full"] {
            fs::create_dir_all(d.path().join(p)).unwrap();
        }
        fs::write(d.path().join("full/x"), b"x").unwrap();
        let done =
            match_folders(d.path(), &s(&["stray", "keep/inner"]), &s(&["keep/inner"])).unwrap();
        assert_eq!(done.removed, 1);
        assert_eq!(dirs(d.path()), ["full", "keep", "keep/inner"]);
    }
}
