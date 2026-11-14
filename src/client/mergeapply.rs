//! Applies a reconcile plan to a folder (files-only mode).
//!
//! The plan comes from [`super::reconcile`]: some files to add, replace or delete, each already
//! decided. This is the other place (with `down.rs`) the client writes into the person's folder,
//! so it keeps the same rules:
//!
//! * **Fetch everything first.** Every file to write is downloaded to a temporary file beside
//!   its destination and checked against its hash before anything real is touched.
//! * **Nothing the person made is lost.** Before a file whose bytes the node has never seen (it
//!   differs from the base version) is replaced or deleted, it is kept in the recovery folder
//!   (`.stemma-trash/<time>/`). It is linked, not moved, so the destination is replaced in one
//!   step and there is never a moment when the file is missing.
//! * **Each file is re-checked right before it changes.** A file that changed since the scan
//!   stops the run, and nothing further is touched.
//! * **Safe to run again.** Interrupted, it can be re-planned from the folder as it is: files
//!   already in place no longer differ, so only the rest is left to do.

use super::down::{
    announce, current_hash, failed, fetch_one, in_use_or_failed, install_new, prune_empty_parents,
    safe_join, sync_dir, temp_path, ApplyOptions, DownError, Entry, Source,
};
use super::reconcile::{Op, PlanItem};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Default, PartialEq, Eq)]
pub struct PlanApplied {
    /// New files created.
    pub added: usize,
    /// Existing files replaced by their version.
    pub replaced: usize,
    /// Files removed.
    pub deleted: usize,
    /// Of those, files kept in the recovery folder first.
    pub kept: usize,
    pub bytes: u64,
}

/// Keeps a copy of `from` at `trash/<rel>` without ever replacing something already there. A
/// hard link where the filesystem allows (no space used, and the bytes survive the original
/// being replaced), otherwise a copy.
fn keep_in_trash(trash: &Path, rel: &str, from: &Path) -> Result<(), DownError> {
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
    if fs::hard_link(from, &to).is_err() {
        fs::copy(from, &to).map_err(|x| failed("cannot keep a copy in the recovery folder", x))?;
    }
    if let Some(parent) = to.parent() {
        sync_dir(parent);
    }
    Ok(())
}

fn changed_meanwhile(p: &str) -> DownError {
    DownError::Refused(format!(
        "{p} was changed on this computer while this was running, so it was left as it is and \
         nothing further was touched. Nothing is lost; check again."
    ))
}

/// Where a plan is applied and what it came from.
#[derive(Clone, Copy)]
pub struct Target<'a> {
    pub root: &'a Path,
    /// The folder as it was scanned (path -> hash).
    pub local: &'a BTreeMap<String, String>,
    /// The version the folder last matched.
    pub base: &'a [Entry],
    /// The version the files to write come from.
    pub snapshot: &'a str,
    pub src: &'a dyn Source,
    /// Where copies of files the node has never seen are kept before they are replaced.
    pub trash: &'a Path,
    pub opts: &'a ApplyOptions,
}

/// A file fetched and checked, waiting beside its destination to be moved into place.
struct Staged<'a> {
    item: &'a PlanItem,
    dest: PathBuf,
    tmp: PathBuf,
}

/// Step 0. Looks before touching anything: names are safe and nothing unseen is in the way.
fn check_plan(target: &Target, items: &[PlanItem]) -> Result<(), DownError> {
    let Target { root, local, .. } = *target;
    for it in items {
        let dest = super::down::write_path(root, &it.path)?;
        let source_hash = it.source.as_ref().map(|s| s.hash.as_str());
        match it.op {
            Op::Add => {
                if local.get(&it.path).is_none()
                    && fs::symlink_metadata(&dest).is_ok()
                    && current_hash(&dest)?.as_deref() != source_hash
                {
                    return Err(DownError::Refused(format!(
                        "{} already exists here but is not part of any synced version, so it will \
                         not be overwritten. Move it away and check again. Nothing was changed.",
                        it.path
                    )));
                }
            }
            Op::Replace | Op::Delete => {
                if current_hash(&dest)?.as_ref() != local.get(&it.path) {
                    return Err(changed_meanwhile(&it.path));
                }
            }
        }
    }
    Ok(())
}

/// Step 1. Fetches and verifies every file to write, beside where it will go. Nothing real is
/// touched; what was fetched stays for the next run if this fails part way.
fn fetch_all<'a>(target: &Target, items: &'a [PlanItem]) -> Result<Vec<Staged<'a>>, DownError> {
    let Target {
        root,
        snapshot,
        src,
        opts,
        ..
    } = *target;
    let progress = opts.progress.as_deref();
    let to_write = || {
        items
            .iter()
            .filter(|i| i.op != Op::Delete)
            .filter_map(|i| i.source.as_ref())
    };
    announce(progress, to_write());
    super::down::clear_stale_parts(root, &super::down::parts_for(root, to_write()));
    let mut staged = Vec::new();
    for it in items.iter().filter(|i| i.op != Op::Delete) {
        let Some(entry) = &it.source else { continue };
        let dest = safe_join(root, &it.path)?;
        let tmp = temp_path(&dest, entry);
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)
                .map_err(|x| failed(&format!("cannot create {}", parent.display()), x))?;
        }
        fetch_one(src, snapshot, entry, &tmp, progress)?;
        staged.push(Staged {
            item: it,
            dest,
            tmp,
        });
    }
    Ok(staged)
}

/// Steps 2 and 3: the only ones that change the folder. Each file is checked again just before it
/// is touched, and anything the node has never seen goes to the trash first.
struct Applying<'a, 't> {
    target: &'t Target<'a>,
    base: BTreeMap<&'t str, &'t str>,
    done: PlanApplied,
    ops: usize,
}

impl<'a, 't> Applying<'a, 't> {
    fn new(target: &'t Target<'a>) -> Self {
        let base = target
            .base
            .iter()
            .map(|e| (e.path.as_str(), e.hash.as_str()))
            .collect();
        Applying {
            target,
            base,
            done: PlanApplied::default(),
            ops: 0,
        }
    }

    /// Counts one change, and stops there if the caller asked to be interrupted after it.
    fn step(&mut self) -> Result<(), DownError> {
        self.ops += 1;
        if self.target.opts.stop_after == Some(self.ops) {
            return Err(DownError::Interrupted);
        }
        Ok(())
    }

    /// Is this file's content something the node has never seen?
    fn unsynced(&self, path: &str, cur: &str) -> bool {
        self.base.get(path).is_none_or(|b| *b != cur)
    }

    /// Step 2.
    fn write(&mut self, staged: &[Staged]) -> Result<(), DownError> {
        let local = self.target.local;
        for Staged {
            item: it,
            dest,
            tmp,
        } in staged
        {
            let Some(entry) = &it.source else { continue };
            let cur = current_hash(dest)?;
            if cur.as_deref() == Some(entry.hash.as_str()) {
                let _ = fs::remove_file(tmp); // already in place
                continue;
            }
            if cur.as_ref() != local.get(&it.path) {
                return Err(changed_meanwhile(&it.path));
            }
            match (it.op, &cur) {
                (Op::Replace, Some(h)) => {
                    if self.unsynced(&it.path, h) {
                        keep_in_trash(self.target.trash, &it.path, dest)?;
                        self.done.kept += 1;
                    }
                    crate::platform::retry_in_use(|| fs::rename(tmp, dest))
                        .map_err(|x| in_use_or_failed("replace", dest, x))?;
                    self.done.replaced += 1;
                }
                _ => {
                    install_new(tmp, dest)?;
                    self.done.added += 1;
                }
            }
            if let Some(parent) = dest.parent() {
                sync_dir(parent);
            }
            self.done.bytes += entry.size;
            self.step()?;
        }
        Ok(())
    }

    /// Step 3.
    fn remove(&mut self, items: &[PlanItem]) -> Result<(), DownError> {
        let (root, local) = (self.target.root, self.target.local);
        for it in items.iter().filter(|i| i.op == Op::Delete) {
            let dest = safe_join(root, &it.path)?;
            let Some(cur) = current_hash(&dest)? else {
                continue;
            };
            if local.get(&it.path) != Some(&cur) {
                return Err(changed_meanwhile(&it.path));
            }
            if self.unsynced(&it.path, &cur) {
                keep_in_trash(self.target.trash, &it.path, &dest)?;
                self.done.kept += 1;
            }
            crate::platform::retry_in_use(|| fs::remove_file(&dest))
                .map_err(|x| in_use_or_failed("remove", &dest, x))?;
            prune_empty_parents(root, &dest);
            self.done.deleted += 1;
            self.step()?;
        }
        Ok(())
    }
}

/// Applies `items` to the folder in `target`: look first, fetch everything, then write and remove.
pub fn apply_plan(target: &Target, items: &[PlanItem]) -> Result<PlanApplied, DownError> {
    check_plan(target, items)?;
    let staged = fetch_all(target, items)?;
    let mut applying = Applying::new(target);
    applying.write(&staged)?;
    applying.remove(items)?;
    Ok(applying.done)
}

#[cfg(test)]
mod tests {
    use super::super::reconcile::{plan, resolve, Choice};
    use super::super::scan;
    use super::*;
    use crate::ingest::IgnoreRules;
    use std::collections::HashMap;
    use std::io::{Cursor, Read};

    struct Fake {
        blobs: HashMap<String, Vec<u8>>,
        corrupt: Vec<String>,
    }
    impl Source for Fake {
        fn open(&self, _s: &str, e: &Entry) -> Result<Box<dyn Read + Send>, String> {
            let mut data = self.blobs.get(&e.hash).cloned().ok_or("not found")?;
            if self.corrupt.contains(&e.hash) {
                data[0] ^= 0xff;
            }
            Ok(Box::new(Cursor::new(data)))
        }
    }
    fn hash(b: &[u8]) -> String {
        blake3::hash(b).to_hex().to_string()
    }
    fn entry(path: &str, data: &[u8]) -> Entry {
        Entry {
            path: path.into(),
            size: data.len() as u64,
            hash: hash(data),
            executable: false,
        }
    }
    fn fake(files: &[&[u8]]) -> Fake {
        Fake {
            blobs: files.iter().map(|d| (hash(d), d.to_vec())).collect(),
            corrupt: vec![],
        }
    }
    fn write(root: &Path, rel: &str, data: &[u8]) {
        let p = root.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, data).unwrap();
    }
    fn local_of(root: &Path) -> BTreeMap<String, String> {
        let sc = scan::scan(root, &IgnoreRules::default()).unwrap();
        sc.files
            .iter()
            .map(|f| (f.rel.clone(), scan::hash_file(&f.abs).unwrap()))
            .collect()
    }
    fn tree(root: &Path) -> BTreeMap<String, Vec<u8>> {
        local_of(root)
            .keys()
            .map(|k| (k.clone(), fs::read(root.join(k)).unwrap()))
            .collect()
    }
    fn kept(root: &Path) -> BTreeMap<String, Vec<u8>> {
        fn walk(d: &Path, prefix: &str, out: &mut BTreeMap<String, Vec<u8>>) {
            for e in fs::read_dir(d).into_iter().flatten().flatten() {
                let name = format!("{prefix}{}", e.file_name().to_string_lossy());
                if e.path().is_dir() {
                    walk(&e.path(), &format!("{name}/"), out);
                } else {
                    out.insert(name, fs::read(e.path()).unwrap());
                }
            }
        }
        let mut out = BTreeMap::new();
        for stamp in fs::read_dir(root.join(super::super::down::TRASH_DIR))
            .into_iter()
            .flatten()
            .flatten()
        {
            walk(&stamp.path(), "", &mut out);
        }
        out
    }
    fn s(v: &[(&str, &[u8])]) -> BTreeMap<String, Vec<u8>> {
        v.iter().map(|(k, d)| ((*k).into(), d.to_vec())).collect()
    }

    /// base: keep, edit, gone, both, mine-del | theirs changed edit, gone, both, mine-del, + new
    /// folder: keep, edit, gone as base; `both` edited; `mine-del` edited; `mine-only` added.
    struct Case {
        dir: tempfile::TempDir,
        base: Vec<Entry>,
        theirs: Vec<Entry>,
        src: Fake,
    }
    fn case() -> Case {
        let dir = tempfile::tempdir().unwrap();
        let r = dir.path();
        write(r, "keep.txt", b"keep");
        write(r, "edit.txt", b"edit-v1");
        write(r, "gone.txt", b"gone");
        write(r, "both.wav", b"both-mine");
        write(r, "mine-only.txt", b"mine only");
        let base = vec![
            entry("keep.txt", b"keep"),
            entry("edit.txt", b"edit-v1"),
            entry("gone.txt", b"gone"),
            entry("both.wav", b"both-v1"),
        ];
        let theirs = vec![
            entry("keep.txt", b"keep"),
            entry("edit.txt", b"edit-v2"),
            entry("both.wav", b"both-theirs"),
            entry("new/n.txt", b"new"),
        ];
        let src = fake(&[b"edit-v2", b"both-theirs", b"new"]);
        Case {
            dir,
            base,
            theirs,
            src,
        }
    }
    fn run(
        c: &Case,
        choices: &[(&str, Choice)],
        opts: &ApplyOptions,
    ) -> Result<PlanApplied, DownError> {
        let root = c.dir.path();
        let local = local_of(root);
        let p = plan(&c.base, &c.theirs, &local);
        // After an interruption a conflict may already be settled; only answer live ones.
        let ch: BTreeMap<String, Choice> = choices
            .iter()
            .filter(|(k, _)| p.conflicts.iter().any(|c| c.path == *k))
            .map(|(k, v)| ((*k).into(), *v))
            .collect();
        let items = resolve(&p, &ch, "sam", &local, &c.theirs).unwrap();
        let trash = root.join(super::super::down::TRASH_DIR).join("t1");
        apply_plan(
            &Target {
                root,
                local: &local,
                base: &c.base,
                snapshot: "snap",
                src: &c.src,
                trash: &trash,
                opts,
            },
            &items,
        )
    }

    #[test]
    fn brings_in_theirs_only_changes_and_leaves_mine_alone() {
        let c = case();
        let done = run(&c, &[("both.wav", Choice::Mine)], &ApplyOptions::default()).unwrap();
        assert_eq!(
            tree(c.dir.path()),
            s(&[
                ("keep.txt", b"keep"),
                ("edit.txt", b"edit-v2"),
                ("both.wav", b"both-mine"),
                ("mine-only.txt", b"mine only"),
                ("new/n.txt", b"new"),
            ])
        );
        assert_eq!((done.added, done.replaced, done.deleted), (1, 1, 1));
        // Everything replaced or removed matched the base, so there was nothing to keep.
        assert_eq!(done.kept, 0);
        assert!(kept(c.dir.path()).is_empty());
    }

    #[test]
    fn choosing_theirs_keeps_my_version_in_the_recovery_folder() {
        let c = case();
        let done = run(
            &c,
            &[("both.wav", Choice::Theirs)],
            &ApplyOptions::default(),
        )
        .unwrap();
        assert_eq!(
            fs::read(c.dir.path().join("both.wav")).unwrap(),
            b"both-theirs"
        );
        assert_eq!(done.kept, 1);
        assert_eq!(kept(c.dir.path()), s(&[("both.wav", b"both-mine")]));
    }

    #[test]
    fn choosing_both_keeps_mine_in_place_and_theirs_beside_it() {
        let c = case();
        run(&c, &[("both.wav", Choice::Both)], &ApplyOptions::default()).unwrap();
        let t = tree(c.dir.path());
        assert_eq!(t["both.wav"], b"both-mine");
        assert_eq!(t["both (sam).wav"], b"both-theirs");
        assert!(kept(c.dir.path()).is_empty());
    }

    #[test]
    fn deleting_a_file_i_changed_keeps_it_first() {
        let dir = tempfile::tempdir().unwrap();
        let r = dir.path();
        write(r, "x.txt", b"my edit");
        let base = vec![entry("x.txt", b"orig")];
        let local = local_of(r);
        let p = plan(&base, &[], &local); // they deleted what I edited: a conflict
        let mut ch = BTreeMap::new();
        ch.insert("x.txt".to_owned(), Choice::Theirs);
        let items = resolve(&p, &ch, "sam", &local, &[]).unwrap();
        let trash = r.join(super::super::down::TRASH_DIR).join("t1");
        let done = apply_plan(
            &Target {
                root: r,
                local: &local,
                base: &base,
                snapshot: "snap",
                src: &fake(&[]),
                trash: &trash,
                opts: &ApplyOptions::default(),
            },
            &items,
        )
        .unwrap();
        assert_eq!((done.deleted, done.kept), (1, 1));
        assert!(!r.join("x.txt").exists());
        assert_eq!(kept(r), s(&[("x.txt", b"my edit")]));
    }

    #[test]
    fn a_corrupt_download_changes_nothing() {
        let mut c = case();
        c.src.corrupt.push(hash(b"new"));
        let before = tree(c.dir.path());
        let r = run(
            &c,
            &[("both.wav", Choice::Theirs)],
            &ApplyOptions::default(),
        );
        assert!(matches!(r, Err(DownError::Failed(_))));
        assert_eq!(tree(c.dir.path()), before);
        assert!(kept(c.dir.path()).is_empty());
    }

    #[test]
    fn an_unseen_file_where_a_new_file_goes_is_never_overwritten() {
        let c = case();
        // An ignored junk file the scan cannot see, sitting where a new file would go.
        write(c.dir.path(), "new/n.txt", b"something else");
        // The scan could not see it (an ignored junk file, say), so the plan does not know of it.
        let mut blind = local_of(c.dir.path());
        blind.remove("new/n.txt");
        let p = plan(&c.base, &c.theirs, &blind);
        let mut ch = BTreeMap::new();
        ch.insert("both.wav".to_owned(), Choice::Mine);
        let items = resolve(&p, &ch, "sam", &blind, &c.theirs).unwrap();
        let trash = c.dir.path().join(super::super::down::TRASH_DIR).join("t1");
        let r = apply_plan(
            &Target {
                root: c.dir.path(),
                local: &blind,
                base: &c.base,
                snapshot: "snap",
                src: &c.src,
                trash: &trash,
                opts: &ApplyOptions::default(),
            },
            &items,
        );
        assert!(matches!(r, Err(DownError::Refused(_))));
        assert_eq!(
            fs::read(c.dir.path().join("new/n.txt")).unwrap(),
            b"something else"
        );
        assert_eq!(fs::read(c.dir.path().join("edit.txt")).unwrap(), b"edit-v1");
    }

    #[test]
    fn a_file_edited_after_the_scan_is_left_alone() {
        let c = case();
        let root = c.dir.path();
        let local = local_of(root);
        let p = plan(&c.base, &c.theirs, &local);
        let mut ch = BTreeMap::new();
        ch.insert("both.wav".to_owned(), Choice::Theirs);
        let items = resolve(&p, &ch, "sam", &local, &c.theirs).unwrap();
        write(root, "both.wav", b"edited again after the scan");
        let trash = root.join(super::super::down::TRASH_DIR).join("t1");
        let r = apply_plan(
            &Target {
                root,
                local: &local,
                base: &c.base,
                snapshot: "snap",
                src: &c.src,
                trash: &trash,
                opts: &ApplyOptions::default(),
            },
            &items,
        );
        assert!(matches!(r, Err(DownError::Refused(_))));
        assert_eq!(
            fs::read(root.join("both.wav")).unwrap(),
            b"edited again after the scan"
        );
        assert_eq!(fs::read(root.join("edit.txt")).unwrap(), b"edit-v1");
    }

    #[test]
    fn a_crash_midway_is_finished_by_planning_again() {
        let c = case();
        let choices = [("both.wav", Choice::Theirs)];
        for stop in 1..=4 {
            let c = case();
            let first = run(
                &c,
                &choices,
                &ApplyOptions {
                    stop_after: Some(stop),
                    ..Default::default()
                },
            );
            assert!(matches!(first, Err(DownError::Interrupted)), "stop {stop}");
            // Plan again from the folder as the crash left it, choosing the same way.
            run(&c, &choices, &ApplyOptions::default()).unwrap();
            assert_eq!(
                tree(c.dir.path()),
                s(&[
                    ("keep.txt", b"keep"),
                    ("edit.txt", b"edit-v2"),
                    ("both.wav", b"both-theirs"),
                    ("mine-only.txt", b"mine only"),
                    ("new/n.txt", b"new"),
                ]),
                "stop {stop}"
            );
            // My version of the conflicting file is still recoverable.
            assert_eq!(
                kept(c.dir.path()).get("both.wav").map(Vec::as_slice),
                Some(&b"both-mine"[..]),
                "stop {stop}"
            );
        }
        drop(c);
    }

    #[test]
    fn running_the_same_plan_twice_changes_nothing_more() {
        let c = case();
        run(&c, &[("both.wav", Choice::Both)], &ApplyOptions::default()).unwrap();
        let after = tree(c.dir.path());
        // Folder now has theirs' changes; planning again finds nothing left except my own edits.
        let local = local_of(c.dir.path());
        let p = plan(&c.base, &c.theirs, &local);
        assert!(p.apply.is_empty());
        assert_eq!(tree(c.dir.path()), after);
    }
}
