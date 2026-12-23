//! The other place (with `down`) that writes into the person's folder, under the same rules
//! (docs/sync-model.md, "Files-only mode"): fetch and verify everything first; keep anything the
//! node has never seen in `.stemma-trash/` before it is replaced or deleted; re-check each file
//! right before it changes; safe to re-plan and run again after an interruption.

use super::down::{
    announce, changed_meanwhile, current_hash, failed, in_the_way, in_use_or_failed, install_new,
    is_folder, make_parent, make_way, pair_case_renames, prune_empty_parents, refuse_unless_clear,
    rename_case, staged_path, sync_dir, trash_slot, unseen_in_the_way, write_path, ApplyOptions,
    Changes, DownError, Entry, Fetcher, Got, Source,
};
use super::localcopy::InFolder;
use super::reconcile::{Op, PlanItem};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Default, PartialEq, Eq)]
pub struct PlanApplied {
    pub added: usize,
    pub replaced: usize,
    pub deleted: usize,
    /// Of those, files kept in the recovery folder first.
    pub kept: usize,
    /// Of those added or replaced, copied from a moved or renamed file instead of downloaded.
    pub moved: usize,
    pub bytes: u64,
}

/// Never replaces something already at `trash/<rel>`. A hard link where allowed (the bytes survive
/// the original being replaced, which then happens in one step), otherwise a copy.
fn keep_in_trash(trash: &Path, rel: &str, from: &Path) -> Result<(), DownError> {
    let to = trash_slot(trash, rel)?;
    if fs::hard_link(from, &to).is_err() {
        copy_flushed(from, &to)
            .map_err(|x| failed("cannot keep a copy in the recovery folder", x))?;
    }
    if let Some(parent) = to.parent() {
        sync_dir(parent);
    }
    Ok(())
}

/// On the disk before the original goes: this may be the only copy.
fn copy_flushed(from: &Path, to: &Path) -> std::io::Result<()> {
    crate::platform::copy_file(from, to)?;
    crate::platform::sync_file(to)
}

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

struct Staged<'a> {
    item: &'a PlanItem,
    dest: PathBuf,
    tmp: PathBuf,
    got: Got,
}

/// New name -> old name, for files renamed only in case.
type Renames = BTreeMap<String, String>;

/// Case-only renames on a drive that ignores case: the two names are one file here, so writing
/// the new and deleting the old would delete it. These are renamed in place instead.
fn case_renames(target: &Target, items: &[PlanItem]) -> Renames {
    let path = |op| {
        items
            .iter()
            .filter(move |i| i.op == op)
            .map(|i| i.path.as_str())
    };
    let olds = path(Op::Delete).filter(|p| target.local.contains_key(*p));
    pair_case_renames(target.root, path(Op::Add), olds)
        .into_iter()
        .map(|(new, old)| (new.to_owned(), old.to_owned()))
        .collect()
}

/// Looks before touching anything: names are safe and nothing unseen is in the way.
fn check_plan(target: &Target, items: &[PlanItem], renamed: &Renames) -> Result<(), DownError> {
    let Target { root, local, .. } = *target;
    for it in items {
        let dest = write_path(root, &it.path)?;
        let source_hash = it.source.as_ref().map(|s| s.hash.as_str());
        match it.op {
            Op::Add => {
                // A folder there has its own check, below.
                if local.get(&it.path).is_none()
                    && !is_folder(&dest)
                    && !renamed.contains_key(&it.path)
                    && fs::symlink_metadata(&dest).is_ok()
                    && current_hash(&dest)?.as_deref() != source_hash
                {
                    return Err(unseen_in_the_way(&it.path));
                }
            }
            Op::Replace | Op::Delete => {
                if current_hash(&dest)?.as_ref() != local.get(&it.path) {
                    return Err(changed_meanwhile(&it.path));
                }
            }
        }
    }
    let removes = paths_of(items, |op| op == Op::Delete).collect();
    let writes: Vec<&str> = paths_of(items, |op| op != Op::Delete).collect();
    refuse_unless_clear(root, &writes, &removes)
}

fn paths_of(items: &[PlanItem], wanted: impl Fn(Op) -> bool) -> impl Iterator<Item = &str> {
    items
        .iter()
        .filter(move |i| wanted(i.op))
        .map(|i| i.path.as_str())
}

/// Nothing real is touched, sources included, so none is gone before every copy is made. What was
/// fetched stays for the next run if this fails part way.
fn fetch_all<'a>(target: &Target, items: &'a [PlanItem]) -> Result<Vec<Staged<'a>>, DownError> {
    let Target {
        root,
        local,
        snapshot,
        src,
        opts,
        ..
    } = *target;
    let fetcher = Fetcher {
        src,
        snapshot,
        progress: opts.progress.as_deref(),
    };
    let to_write = || {
        items
            .iter()
            .filter(|i| i.op != Op::Delete)
            .filter_map(|i| i.source.as_ref())
    };
    announce(fetcher.progress, to_write());
    let staged_at: Vec<PathBuf> = items
        .iter()
        .filter_map(|i| {
            let dest = write_path(root, &i.path).ok()?;
            Some(staged_path(root, &i.path, &dest, i.source.as_ref()?))
        })
        .collect();
    super::down::clear_stale_parts(root, &staged_at.into_iter().collect());
    let leaving = items
        .iter()
        .filter(|i| i.op != Op::Add)
        .map(|i| i.path.as_str());
    let mut near = InFolder::new(root, local, leaving);
    let mut staged = Vec::new();
    for it in items.iter().filter(|i| i.op != Op::Delete) {
        let Some(entry) = &it.source else { continue };
        let dest = write_path(root, &it.path)?;
        let tmp = staged_path(root, &it.path, &dest, entry);
        make_parent(&tmp)?;
        let got = fetcher.fetch_one(entry, &tmp, Some(&mut near))?;
        staged.push(Staged {
            item: it,
            dest,
            tmp,
            got,
        });
    }
    Ok(staged)
}

/// The only part that changes the folder: each file is checked again just before it is touched,
/// and anything the node has never seen goes to the trash first.
struct Applying<'a, 't> {
    target: &'t Target<'a>,
    renamed: &'t Renames,
    base: BTreeMap<&'t str, &'t str>,
    done: PlanApplied,
    changes: Changes,
}

impl<'a, 't> Applying<'a, 't> {
    fn new(target: &'t Target<'a>, renamed: &'t Renames) -> Self {
        let base = target
            .base
            .iter()
            .map(|e| (e.path.as_str(), e.hash.as_str()))
            .collect();
        Applying {
            target,
            renamed,
            base,
            done: PlanApplied::default(),
            changes: Changes::new(target.opts),
        }
    }

    fn unsynced(&self, path: &str, cur: &str) -> bool {
        self.base.get(path).is_none_or(|b| *b != cur)
    }

    fn write(&mut self, staged: &[Staged]) -> Result<(), DownError> {
        let local = self.target.local;
        for (new, old) in self.renamed {
            if current_hash(&write_path(self.target.root, old)?)?.as_ref() != local.get(old) {
                return Err(changed_meanwhile(old));
            }
            rename_case(self.target.root, old, new)?;
        }
        for Staged {
            item: it,
            dest,
            tmp,
            got,
        } in staged
        {
            let Some(entry) = &it.source else { continue };
            make_way(dest)?;
            let cur = current_hash(dest)?;
            if cur.as_deref() == Some(entry.hash.as_str()) {
                crate::client::remove_logged(tmp); // already in place
                continue;
            }
            // A case-only rename was just done: the file here is the old name's.
            let was = self.renamed.get(&it.path).unwrap_or(&it.path);
            if cur.as_ref() != local.get(was) {
                return Err(changed_meanwhile(&it.path));
            }
            match (it.op, &cur) {
                (Op::Replace | Op::Add, Some(h)) if was != &it.path || it.op == Op::Replace => {
                    if self.unsynced(was, h) {
                        keep_in_trash(self.target.trash, &it.path, dest)?;
                        self.done.kept += 1;
                    }
                    crate::platform::retry_in_use(|| crate::platform::rename_over(tmp, dest))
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
            self.done.moved += usize::from(*got == Got::Local);
            self.done.bytes += entry.size;
            self.changes.count()?;
        }
        Ok(())
    }

    fn remove<'i>(
        &mut self,
        items: impl IntoIterator<Item = &'i PlanItem>,
    ) -> Result<(), DownError> {
        let (root, local) = (self.target.root, self.target.local);
        for it in items.into_iter().filter(|i| i.op == Op::Delete) {
            if self.renamed.values().any(|old| *old == it.path) {
                continue; // renamed in place: the same file is under its new name now
            }
            let dest = write_path(root, &it.path)?;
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
            crate::platform::retry_in_use(|| crate::platform::remove_file(&dest))
                .map_err(|x| in_use_or_failed("remove", &dest, x))?;
            prune_empty_parents(root, &dest);
            self.done.deleted += 1;
            self.changes.count()?;
        }
        Ok(())
    }
}

pub fn apply_plan(target: &Target, items: &[PlanItem]) -> Result<PlanApplied, DownError> {
    let renamed = case_renames(target, items);
    check_plan(target, items, &renamed)?;
    let staged = fetch_all(target, items)?;
    let writes: Vec<&str> = paths_of(items, |op| op != Op::Delete).collect();
    let first = in_the_way(&writes, paths_of(items, |op| op == Op::Delete));
    let mut applying = Applying::new(target, &renamed);
    applying.remove(items.iter().filter(|i| first.contains(i.path.as_str())))?;
    applying.write(&staged)?;
    applying.remove(items.iter().filter(|i| !first.contains(i.path.as_str())))?;
    Ok(applying.done)
}

#[cfg(test)]
mod tests {
    use super::super::reconcile::{plan, resolve, Choice};

    use super::super::testkit::*;
    use super::*;

    /// A power cut right after the original is replaced must not take the kept copy with it.
    #[test]
    fn a_copy_kept_in_the_trash_is_flushed_with_its_folder() {
        use crate::platform::synced;
        let d = tempfile::tempdir().unwrap();
        let (from, trash) = (d.path().join("mix.wav"), d.path().join("trash"));
        fs::write(&from, b"only copy").unwrap();
        synced::take();
        keep_in_trash(&trash, "takes/mix.wav", &from).unwrap();
        assert_eq!(synced::take(), [trash.join("takes")]);
        assert_eq!(fs::read(trash.join("takes/mix.wav")).unwrap(), b"only copy");

        // Where the drive has no hard links.
        let copy = trash.join("copy.wav");
        copy_flushed(&from, &copy).unwrap();
        assert_eq!(synced::take(), std::slice::from_ref(&copy));
        assert_eq!(fs::read(copy).unwrap(), b"only copy");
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

    #[cfg(unix)]
    #[test]
    fn nothing_is_written_through_a_symlinked_folder() {
        let c = case();
        let outside = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(outside.path(), c.dir.path().join("new")).unwrap();
        let err = run(&c, &[("both.wav", Choice::Mine)], &ApplyOptions::default()).unwrap_err();
        assert!(matches!(err, DownError::Refused(_)), "{err}");
        assert_eq!(fs::read_dir(outside.path()).unwrap().count(), 0);
        // Refused before anything changed, so the other files are still as they were.
        assert_eq!(fs::read(c.dir.path().join("edit.txt")).unwrap(), b"edit-v1");
    }

    #[test]
    fn a_name_taken_by_an_unseen_file_and_a_file_changed_meanwhile_read_the_same_everywhere() {
        let msg = |e: DownError| e.to_string();
        assert!(msg(unseen_in_the_way("a.wav")).contains("a.wav already exists here"));
        assert!(msg(changed_meanwhile("a.wav")).contains("a.wav was changed on this computer"));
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
        assert!(trashed(c.dir.path()).is_empty());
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
        assert_eq!(trashed(c.dir.path()), s(&[("both.wav", b"both-mine")]));
    }

    #[test]
    fn choosing_both_keeps_mine_in_place_and_theirs_beside_it() {
        let c = case();
        run(&c, &[("both.wav", Choice::Both)], &ApplyOptions::default()).unwrap();
        let t = tree(c.dir.path());
        assert_eq!(t["both.wav"], b"both-mine");
        assert_eq!(t["both (sam).wav"], b"both-theirs");
        assert!(trashed(c.dir.path()).is_empty());
    }

    fn case_insensitive(dir: &Path) -> bool {
        write(dir, "CaseProbe", b"");
        let same = dir.join("caseprobe").exists();
        fs::remove_file(dir.join("CaseProbe")).unwrap();
        same
    }

    /// They renamed `Kick.wav` to `kick.wav` (and, the second time, also changed it). On a drive
    /// that ignores case both names are one file here: it must end up under the new name.
    #[test]
    fn a_case_only_rename_is_renamed_in_place_never_deleted() {
        for theirs in [&b"kick"[..], &b"kick v2"[..]] {
            let dir = tempfile::tempdir().unwrap();
            let r = dir.path().to_path_buf();
            let r = r.as_path();
            if !case_insensitive(r) {
                return; // a drive that tells the names apart takes the ordinary path
            }
            write(r, "Kick.wav", b"kick");
            let base = vec![entry("Kick.wav", b"kick")];
            let after = vec![entry("kick.wav", theirs)];
            let c = Case {
                dir,
                base,
                theirs: after,
                src: fake(&[theirs]),
            };
            let done = run(&c, &[], &ApplyOptions::default()).unwrap();
            let names: Vec<String> = fs::read_dir(r)
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .filter(|n| !n.starts_with('.'))
                .collect();
            assert_eq!(names, ["kick.wav"]);
            assert_eq!(fs::read(r.join("kick.wav")).unwrap(), theirs);
            assert_eq!(done.kept, 0, "the old content was synced: nothing to keep");
        }
    }

    /// They renamed the folder `Samples/` to `samples/` (one file in it also renamed and one
    /// changed) while I added a file of my own. The folder here takes the new spelling, so the
    /// next scan does not report it as moved back.
    #[test]
    fn a_case_only_folder_rename_is_followed() {
        let dir = tempfile::tempdir().unwrap();
        let r = dir.path().to_path_buf();
        let r = r.as_path();
        if !case_insensitive(r) {
            return;
        }
        write(r, "Samples/Kick.wav", b"kick");
        write(r, "Samples/hat.wav", b"hat");
        write(r, "mine.txt", b"mine");
        let base = vec![
            entry("Samples/Kick.wav", b"kick"),
            entry("Samples/hat.wav", b"hat"),
        ];
        let theirs = vec![
            entry("samples/kick.wav", b"kick"),
            entry("samples/hat.wav", b"hat v2"),
        ];
        let c = Case {
            dir,
            base,
            theirs,
            src: fake(&[b"hat v2"]),
        };
        let done = run(&c, &[], &ApplyOptions::default()).unwrap();
        let names = |d: &Path| -> Vec<String> {
            let mut v: Vec<String> = fs::read_dir(d)
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .filter(|n| !n.starts_with('.'))
                .collect();
            v.sort();
            v
        };
        assert_eq!(names(r), ["mine.txt", "samples"]);
        assert_eq!(names(&r.join("samples")), ["hat.wav", "kick.wav"]);
        assert_eq!(fs::read(r.join("samples/kick.wav")).unwrap(), b"kick");
        assert_eq!(fs::read(r.join("samples/hat.wav")).unwrap(), b"hat v2");
        assert_eq!(
            done.kept, 0,
            "everything replaced was synced: nothing to keep"
        );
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
        assert_eq!(trashed(r), s(&[("x.txt", b"my edit")]));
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
        assert!(trashed(c.dir.path()).is_empty());
    }

    #[test]
    fn an_unseen_file_where_a_new_file_goes_is_never_overwritten() {
        let c = case();
        // An ignored junk file the scan cannot see, sitting where a new file would go.
        write(c.dir.path(), "new/n.txt", b"something else");
        // So the plan does not know of it.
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
                trashed(c.dir.path()).get("both.wav").map(Vec::as_slice),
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
        assert_empty!(p.apply);
        assert_eq!(tree(c.dir.path()), after);
    }

    /// The folder at `r` against `base`, brought to `theirs` by a plan, with nothing to choose.
    fn bring_in(r: &Path, base: &[Entry], theirs: &[Entry], src: &Fake) -> PlanApplied {
        let local = local_of(r);
        bring_in_scanned(r, &local, base, theirs, src)
    }

    /// The same, with the folder as it was scanned earlier (it may have changed since).
    fn bring_in_scanned(
        r: &Path,
        local: &BTreeMap<String, String>,
        base: &[Entry],
        theirs: &[Entry],
        src: &Fake,
    ) -> PlanApplied {
        let p = plan(base, theirs, local);
        assert!(p.conflicts.is_empty(), "{:?}", p.conflicts);
        let items = resolve(&p, &BTreeMap::new(), "sam", local, theirs).unwrap();
        apply_plan(
            &Target {
                root: r,
                local,
                base,
                snapshot: "snap",
                src,
                trash: &r.join(super::super::down::TRASH_DIR).join("t1"),
                opts: &ApplyOptions::default(),
            },
            &items,
        )
        .unwrap()
    }

    #[cfg(unix)]
    fn names(p: &Path) -> u64 {
        std::os::unix::fs::MetadataExt::nlink(&fs::metadata(p).unwrap())
    }

    #[test]
    fn a_moved_file_is_copied_here_not_downloaded() {
        let d = tempfile::tempdir().unwrap();
        let r = d.path();
        let kick = vec![3u8; 4096];
        write(r, "drums/kick.wav", &kick);
        let base = vec![entry("drums/kick.wav", &kick)];
        let theirs = vec![entry("samples/drums/kick-01.wav", &kick)];
        let src = fake(&[&kick]);
        let done = bring_in(r, &base, &theirs, &src);
        assert_eq!(src.served(), 0, "nothing was asked of the node");
        assert_eq!(tree(r), s(&[("samples/drums/kick-01.wav", &kick)]));
        assert_eq!((done.added, done.deleted, done.moved), (1, 1, 1));
        assert!(trashed(r).is_empty(), "the node has the old file");
        #[cfg(unix)]
        assert_eq!(names(&r.join("samples/drums/kick-01.wav")), 1);
        assert_eq!(every_file(r).len(), 1, "{:?}", every_file(r).keys());
    }

    #[test]
    fn a_file_moved_and_edited_is_downloaded() {
        let d = tempfile::tempdir().unwrap();
        let r = d.path();
        write(r, "take.wav", b"take one");
        let base = vec![entry("take.wav", b"take one")];
        let theirs = vec![entry("mix/take.wav", b"take one, edited")];
        let src = fake(&[b"take one, edited"]);
        let done = bring_in(r, &base, &theirs, &src);
        assert_eq!(src.served(), 16);
        assert_eq!(tree(r), s(&[("mix/take.wav", b"take one, edited")]));
        assert_eq!(done.moved, 0);
    }

    #[test]
    fn a_source_changed_since_the_scan_is_downloaded_instead() {
        let d = tempfile::tempdir().unwrap();
        let r = d.path();
        write(r, "loop.wav", b"loop v1!");
        let base = vec![entry("loop.wav", b"loop v1!")];
        // The node keeps the loop and adds a copy of it under another name.
        let theirs = vec![
            entry("loop.wav", b"loop v1!"),
            entry("copy.wav", b"loop v1!"),
        ];
        let src = fake(&[b"loop v1!"]);
        let scanned = local_of(r);
        write(r, "loop.wav", b"loop v2?"); // same size, other bytes, after the scan
        let done = bring_in_scanned(r, &scanned, &base, &theirs, &src);
        assert_eq!(src.served(), 8, "fell back to the node");
        assert_eq!(done.moved, 0);
        assert_eq!(fs::read(r.join("copy.wav")).unwrap(), b"loop v1!");
        assert_eq!(
            fs::read(r.join("loop.wav")).unwrap(),
            b"loop v2?",
            "left alone"
        );
    }

    #[test]
    fn a_file_copied_to_a_new_name_and_kept_at_the_old_one_is_in_both() {
        let d = tempfile::tempdir().unwrap();
        let r = d.path();
        write(r, "vox.wav", b"vocal take");
        let base = vec![entry("vox.wav", b"vocal take")];
        let theirs = vec![
            entry("vox.wav", b"vocal take"),
            entry("bounces/vox.wav", b"vocal take"),
        ];
        let src = fake(&[b"vocal take"]);
        let done = bring_in(r, &base, &theirs, &src);
        assert_eq!(src.served(), 0);
        assert_eq!(done.moved, 1);
        assert_eq!(
            tree(r),
            s(&[
                ("vox.wav", b"vocal take"),
                ("bounces/vox.wav", b"vocal take")
            ])
        );
        // Two files, not two names for one: editing one in place leaves the other alone.
        fs::OpenOptions::new()
            .write(true)
            .open(r.join("vox.wav"))
            .and_then(|mut f| std::io::Write::write_all(&mut f, b"VOCAL"))
            .unwrap();
        assert_eq!(fs::read(r.join("bounces/vox.wav")).unwrap(), b"vocal take");
    }

    /// One file moved to two places: the copies never share bytes with each other.
    #[cfg(unix)]
    #[test]
    fn a_file_moved_to_two_places_makes_two_separate_files() {
        let d = tempfile::tempdir().unwrap();
        let r = d.path();
        write(r, "snare.wav", b"snare");
        let base = vec![entry("snare.wav", b"snare")];
        let theirs = vec![
            entry("a/snare.wav", b"snare"),
            entry("b/snare.wav", b"snare"),
        ];
        let src = fake(&[b"snare"]);
        let done = bring_in(r, &base, &theirs, &src);
        assert_eq!((src.served(), done.moved, done.deleted), (0, 2, 1));
        assert_eq!(names(&r.join("a/snare.wav")), 1);
        assert_eq!(names(&r.join("b/snare.wav")), 1);
    }

    /// A moved file whose old name held something the node never saw (a local edit since) is
    /// still kept in the recovery folder when its name goes.
    #[test]
    fn a_moved_file_shares_bytes_but_the_recovery_rules_still_hold() {
        let d = tempfile::tempdir().unwrap();
        let r = d.path();
        write(r, "a.wav", b"same bytes");
        // Base had other bytes at a.wav: the folder's a.wav is unseen at that path.
        let base = vec![entry("a.wav", b"older!")];
        let theirs = vec![entry("b.wav", b"same bytes")];
        let local = local_of(r);
        let p = plan(&base, &theirs, &local);
        let mut ch = BTreeMap::new();
        for c in &p.conflicts {
            ch.insert(c.path.clone(), Choice::Theirs);
        }
        let items = resolve(&p, &ch, "sam", &local, &theirs).unwrap();
        let src = fake(&[b"same bytes"]);
        let done = apply_plan(
            &Target {
                root: r,
                local: &local,
                base: &base,
                snapshot: "snap",
                src: &src,
                trash: &r.join(super::super::down::TRASH_DIR).join("t1"),
                opts: &ApplyOptions::default(),
            },
            &items,
        )
        .unwrap();
        assert_eq!(src.served(), 0);
        assert_eq!(done.kept, 1);
        assert_eq!(trashed(r), s(&[("a.wav", b"same bytes")]));
        assert_eq!(tree(r), s(&[("b.wav", b"same bytes")]));
    }
}
