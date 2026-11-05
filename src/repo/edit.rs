//! Desktop-style edits to one version: new folder, move/rename, copy, delete, write a text file.
//!
//! The web UI keeps these as a list of pending operations and sends them together; this module
//! applies the list to a manifest in order and returns the manifest of the new version. It never
//! touches a line or the store, so it can be tested on its own. Moving and copying move manifest
//! entries around: no file content is read or copied (copies share their chunks).
//!
//! Rules a desktop would also have: a move or copy never overwrites (the target must be free);
//! a folder can't go inside itself; nothing can be put under a file. Taking the last file out of
//! a folder leaves the folder behind, empty, instead of making it vanish.

use super::{RepoError, Result};
use crate::ingest::{normalize_relative, validate_paths};
use crate::model::{Hash, Manifest, ManifestEntry};
use std::collections::{BTreeMap, BTreeSet};

/// A file whose bytes are already in the chunk store.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredFile {
    pub size: u64,
    pub file_hash: Hash,
    pub chunks: Vec<Hash>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Op {
    Mkdir {
        path: String,
    },
    Move {
        from: String,
        to: String,
    },
    Copy {
        from: String,
        to: String,
    },
    Delete {
        path: String,
    },
    /// Create the file, or replace its content.
    Write {
        path: String,
        file: StoredFile,
    },
}

/// Most operations one save may carry.
pub const MAX_OPS: usize = 10_000;

fn bad(msg: impl Into<String>) -> RepoError {
    RepoError::Invalid(msg.into())
}

fn norm(raw: &str) -> Result<String> {
    let t = raw.trim_matches('/');
    normalize_relative(t).map_err(|e| bad(format!("bad path {raw:?}: {e}")))
}

fn parent(path: &str) -> Option<&str> {
    path.rsplit_once('/').map(|(p, _)| p)
}

fn within(path: &str, dir: &str) -> bool {
    path.strip_prefix(dir)
        .is_some_and(|rest| rest.starts_with('/'))
}

/// The tree while operations are applied: files by path, plus folders that exist on their own.
struct Tree {
    files: BTreeMap<String, ManifestEntry>,
    dirs: BTreeSet<String>,
}

impl Tree {
    fn has_under(&self, dir: &str) -> bool {
        let prefix = format!("{dir}/");
        self.files
            .range(prefix.clone()..)
            .next()
            .is_some_and(|(k, _)| k.starts_with(&prefix))
            || self
                .dirs
                .range(prefix.clone()..)
                .next()
                .is_some_and(|k| k.starts_with(&prefix))
    }

    fn is_dir(&self, path: &str) -> bool {
        self.dirs.contains(path) || self.has_under(path)
    }

    fn exists(&self, path: &str) -> bool {
        self.files.contains_key(path) || self.is_dir(path)
    }

    /// Fails if `path` would have to live inside a file.
    fn check_parents_free(&self, path: &str) -> Result<()> {
        let mut end = 0;
        for comp in path.split('/') {
            let here = end + comp.len();
            if here < path.len() && self.files.contains_key(&path[..here]) {
                return Err(bad(format!(
                    "{:?} is a file, so nothing can be put inside it",
                    &path[..here]
                )));
            }
            end = here + 1;
        }
        Ok(())
    }

    /// Keeps the folder a path sat in from disappearing when its last item leaves.
    fn keep_parent(&mut self, path: &str) {
        if let Some(p) = parent(path) {
            self.dirs.insert(p.to_owned());
        }
    }

    fn require(&self, path: &str) -> Result<()> {
        if self.exists(path) {
            Ok(())
        } else {
            Err(RepoError::NotFound(format!(
                "{path:?} is not in this version"
            )))
        }
    }

    fn free_target(&self, to: &str) -> Result<()> {
        if self.exists(to) {
            return Err(bad(format!("{to:?} already exists")));
        }
        self.check_parents_free(to)
    }

    fn remove_subtree(&mut self, path: &str) -> (Vec<ManifestEntry>, Vec<String>) {
        let mut files = Vec::new();
        if let Some(e) = self.files.remove(path) {
            files.push(e);
        }
        let prefix = format!("{path}/");
        let keys: Vec<String> = self
            .files
            .range(prefix.clone()..)
            .map(|(k, _)| k.clone())
            .take_while(|k| k.starts_with(&prefix))
            .collect();
        for k in keys {
            files.extend(self.files.remove(&k));
        }
        let mut dirs = Vec::new();
        let was_dir = self.dirs.remove(path);
        if was_dir {
            dirs.push(path.to_owned());
        }
        let under: Vec<String> = self
            .dirs
            .range(prefix.clone()..)
            .cloned()
            .take_while(|k| k.starts_with(&prefix))
            .collect();
        for d in under {
            self.dirs.remove(&d);
            dirs.push(d);
        }
        (files, dirs)
    }

    fn apply(&mut self, op: &Op) -> Result<()> {
        match op {
            Op::Mkdir { path } => {
                let path = norm(path)?;
                self.free_target(&path)?;
                self.dirs.insert(path);
            }
            Op::Write { path, file } => {
                let path = norm(path)?;
                if self.is_dir(&path) {
                    return Err(bad(format!("{path:?} is a folder")));
                }
                self.check_parents_free(&path)?;
                let executable = self.files.get(&path).is_some_and(|e| e.executable);
                self.files.insert(
                    path.clone(),
                    ManifestEntry {
                        path,
                        size: file.size,
                        executable,
                        file_hash: file.file_hash,
                        chunks: file.chunks.clone(),
                    },
                );
            }
            Op::Delete { path } => {
                let path = norm(path)?;
                self.require(&path)?;
                self.remove_subtree(&path);
                self.keep_parent(&path);
            }
            Op::Move { from, to } | Op::Copy { from, to } => {
                let (from, to) = (norm(from)?, norm(to)?);
                self.require(&from)?;
                if from == to {
                    return Err(bad(format!("{from:?} is already there")));
                }
                if within(&to, &from) {
                    return Err(bad(format!("can't put {from:?} inside itself")));
                }
                self.free_target(&to)?;
                let moving = matches!(op, Op::Move { .. });
                let rebase = |p: &str| format!("{to}{}", &p[from.len()..]);
                let (files, dirs) = if moving {
                    self.remove_subtree(&from)
                } else {
                    // A copy leaves the original alone; take a snapshot of what it holds.
                    let prefix = format!("{from}/");
                    let files = self
                        .files
                        .iter()
                        .filter(|(k, _)| **k == from || k.starts_with(&prefix))
                        .map(|(_, e)| e.clone())
                        .collect();
                    let dirs = self
                        .dirs
                        .iter()
                        .filter(|k| **k == from || k.starts_with(&prefix))
                        .cloned()
                        .collect();
                    (files, dirs)
                };
                if moving {
                    self.keep_parent(&from);
                }
                for mut e in files {
                    e.path = rebase(&e.path);
                    self.files.insert(e.path.clone(), e);
                }
                for d in dirs {
                    self.dirs.insert(rebase(&d));
                }
            }
        }
        Ok(())
    }
}

/// Applies `ops` in order to `base` (`None`: a line with no versions yet) and returns the
/// manifest of the new version. Any failing operation fails the whole list.
pub fn apply(base: Option<&Manifest>, ops: &[Op]) -> Result<Manifest> {
    if ops.len() > MAX_OPS {
        return Err(bad(format!(
            "at most {MAX_OPS} changes can be saved at once"
        )));
    }
    let mut tree = Tree {
        files: base
            .map(|m| {
                m.entries()
                    .iter()
                    .map(|e| (e.path.clone(), e.clone()))
                    .collect()
            })
            .unwrap_or_default(),
        dirs: base
            .map(|m| m.dirs().iter().cloned().collect())
            .unwrap_or_default(),
    };
    for (i, op) in ops.iter().enumerate() {
        tree.apply(op)
            .map_err(|e| bad(format!("change {} of {}: {e}", i + 1, ops.len())))?;
    }
    let entries: Vec<ManifestEntry> = tree.files.into_values().collect();
    let dirs: Vec<String> = tree.dirs.into_iter().collect();
    let all: Vec<String> = entries
        .iter()
        .map(|e| e.path.clone())
        .chain(dirs.iter().cloned())
        .collect();
    let problems = validate_paths(&all);
    if !problems.is_empty() {
        return Err(bad(problems
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("; ")));
    }
    Ok(Manifest::with_dirs(entries, dirs)?)
}

/// A short default message for a save that had none, e.g. "Renamed kick.wav" or "3 changes".
pub fn describe(ops: &[Op]) -> String {
    let name = |p: &str| {
        p.trim_matches('/')
            .rsplit('/')
            .next()
            .unwrap_or(p)
            .to_owned()
    };
    match ops {
        [Op::Mkdir { path }] => format!("New folder {}", name(path)),
        [Op::Delete { path }] => format!("Deleted {}", name(path)),
        [Op::Write { path, .. }] => format!("Saved {}", name(path)),
        [Op::Copy { to, .. }] => format!("Copied to {}", name(to)),
        [Op::Move { from, to }]
            if parent(from.trim_matches('/')) == parent(to.trim_matches('/')) =>
        {
            format!("Renamed {} to {}", name(from), name(to))
        }
        [Op::Move { from, to }] => format!("Moved {} to {}", name(from), to.trim_matches('/')),
        _ => format!("{} changes", ops.len()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(path: &str, data: &[u8]) -> ManifestEntry {
        let h = Hash::of(data);
        ManifestEntry {
            path: path.into(),
            size: data.len() as u64,
            executable: false,
            file_hash: h,
            chunks: vec![h],
        }
    }

    fn stored(data: &[u8]) -> StoredFile {
        let h = Hash::of(data);
        StoredFile {
            size: data.len() as u64,
            file_hash: h,
            chunks: vec![h],
        }
    }

    fn base() -> Manifest {
        Manifest::with_dirs(
            vec![
                file("song/mix.wav", b"mix"),
                file("song/stems/kick.wav", b"kick"),
                file("README.txt", b"hi"),
            ],
            vec!["art".into()],
        )
        .unwrap()
    }

    fn paths(m: &Manifest) -> Vec<&str> {
        m.entries().iter().map(|e| e.path.as_str()).collect()
    }

    fn mv(from: &str, to: &str) -> Op {
        Op::Move {
            from: from.into(),
            to: to.into(),
        }
    }

    #[test]
    fn rename_and_move_keep_content_and_chunks() {
        let b = base();
        let m = apply(Some(&b), &[mv("README.txt", "song/notes.txt")]).unwrap();
        assert_eq!(
            paths(&m),
            ["song/mix.wav", "song/notes.txt", "song/stems/kick.wav"]
        );
        let before = b.entries().iter().find(|e| e.path == "README.txt").unwrap();
        let after = m
            .entries()
            .iter()
            .find(|e| e.path == "song/notes.txt")
            .unwrap();
        assert_eq!(
            (&before.file_hash, &before.chunks),
            (&after.file_hash, &after.chunks)
        );
    }

    #[test]
    fn moving_a_folder_takes_everything_under_it_including_empty_folders() {
        let b = Manifest::with_dirs(vec![file("a/x.txt", b"x")], vec!["a/empty".into()]).unwrap();
        let m = apply(Some(&b), &[mv("a", "b/c")]).unwrap();
        assert_eq!(paths(&m), ["b/c/x.txt"]);
        assert_eq!(m.dirs(), ["b/c/empty"]);
    }

    #[test]
    fn taking_the_last_file_out_leaves_an_empty_folder() {
        let b = base();
        let m = apply(
            Some(&b),
            &[Op::Delete {
                path: "song/stems/kick.wav".into(),
            }],
        )
        .unwrap();
        assert_eq!(m.dirs(), ["art", "song/stems"]);
        let m = apply(Some(&b), &[mv("song/stems/kick.wav", "kick.wav")]).unwrap();
        assert_eq!(m.dirs(), ["art", "song/stems"]);
        // Only a folder that is not otherwise populated is listed.
        let m = apply(
            Some(&b),
            &[Op::Delete {
                path: "song/mix.wav".into(),
            }],
        )
        .unwrap();
        assert_eq!(m.dirs(), ["art"], "song still holds stems/kick.wav");
    }

    #[test]
    fn mkdir_then_write_into_it_makes_it_implied() {
        let m = apply(
            None,
            &[
                Op::Mkdir { path: "new".into() },
                Op::Write {
                    path: "new/a.txt".into(),
                    file: stored(b"a"),
                },
            ],
        )
        .unwrap();
        assert_eq!(paths(&m), ["new/a.txt"]);
        assert!(m.dirs().is_empty());
    }

    #[test]
    fn copy_shares_chunks_and_leaves_the_original() {
        let b = base();
        let m = apply(
            Some(&b),
            &[Op::Copy {
                from: "song".into(),
                to: "song2".into(),
            }],
        )
        .unwrap();
        assert_eq!(m.entries().len(), 5);
        let a = m
            .entries()
            .iter()
            .find(|e| e.path == "song/mix.wav")
            .unwrap();
        let c = m
            .entries()
            .iter()
            .find(|e| e.path == "song2/mix.wav")
            .unwrap();
        assert_eq!(a.chunks, c.chunks);
    }

    #[test]
    fn write_replaces_content_and_keeps_the_executable_bit() {
        let mut e = file("run.sh", b"old");
        e.executable = true;
        let b = Manifest::new(vec![e]).unwrap();
        let m = apply(
            Some(&b),
            &[Op::Write {
                path: "run.sh".into(),
                file: stored(b"new"),
            }],
        )
        .unwrap();
        assert!(m.entries()[0].executable);
        assert_eq!(m.entries()[0].file_hash, Hash::of(b"new"));
    }

    #[test]
    fn nothing_is_overwritten_or_put_somewhere_impossible() {
        let b = base();
        let err = |ops: &[Op]| apply(Some(&b), ops).unwrap_err().to_string();
        assert!(err(&[mv("README.txt", "song/mix.wav")]).contains("already exists"));
        assert!(err(&[mv("song", "song/stems/x")]).contains("inside itself"));
        assert!(err(&[Op::Mkdir {
            path: "README.txt/sub".into()
        }])
        .contains("is a file"));
        assert!(err(&[Op::Mkdir { path: "art".into() }]).contains("already exists"));
        assert!(err(&[Op::Delete {
            path: "nope".into()
        }])
        .contains("not in this version"));
        assert!(err(&[Op::Write {
            path: "song".into(),
            file: stored(b"x")
        }])
        .contains("is a folder"));
        assert!(err(&[Op::Mkdir {
            path: "../x".into()
        }])
        .contains("bad path"));
        // One bad change fails the whole list and says which.
        assert!(err(&[
            Op::Mkdir { path: "ok".into() },
            Op::Delete {
                path: "nope".into()
            }
        ])
        .contains("change 2 of 2"));
    }

    #[test]
    fn windows_names_and_case_collisions_are_refused() {
        let b = base();
        assert!(apply(Some(&b), &[Op::Mkdir { path: "con".into() }]).is_err());
        assert!(apply(
            Some(&b),
            &[Op::Mkdir {
                path: "Song".into()
            }]
        )
        .is_err());
        assert!(apply(
            Some(&b),
            &[Op::Mkdir {
                path: "bad?".into()
            }]
        )
        .is_err());
        // Renaming only the case of a name is fine: the old one is gone.
        assert!(apply(Some(&b), &[mv("README.txt", "readme.txt")]).is_ok());
    }

    #[test]
    fn names_are_normalized_to_nfc() {
        let m = apply(
            None,
            &[Op::Mkdir {
                path: "Cafe\u{301}".into(),
            }],
        )
        .unwrap();
        assert_eq!(m.dirs(), ["Caf\u{e9}"]);
    }

    #[test]
    fn describe_reads_naturally() {
        assert_eq!(
            describe(&[mv("a/x.wav", "a/y.wav")]),
            "Renamed x.wav to y.wav"
        );
        assert_eq!(
            describe(&[mv("x.wav", "b/x.wav")]),
            "Moved x.wav to b/x.wav"
        );
        assert_eq!(
            describe(&[Op::Mkdir {
                path: "a/New".into()
            }]),
            "New folder New"
        );
        assert_eq!(
            describe(&[
                Op::Delete { path: "a".into() },
                Op::Delete { path: "b".into() }
            ]),
            "2 changes"
        );
    }
}
