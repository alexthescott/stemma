//! Changing the folder to match a version, safely and resumably.

use super::localfiles::{
    clear_stale_parts, current_hash, parts_for, prune_empty_parents, safe_join, sync_dir,
    temp_path, write_path,
};
use super::transfer::{announce, fetch_one};
use super::{failed, Applied, ApplyOptions, DownError, Entry, Source};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self};
use std::path::{Path, PathBuf};

fn describe(paths: &[String]) -> String {
    let shown: Vec<&str> = paths.iter().take(4).map(String::as_str).collect();
    let more = paths.len().saturating_sub(shown.len());
    if more > 0 {
        format!("{}, and {more} more", shown.join(", "))
    } else {
        shown.join(", ")
    }
}

/// Is the folder in a state this download may be applied to?
fn check_state(
    root: &Path,
    local: &BTreeMap<String, String>,
    base: &BTreeMap<&str, &Entry>,
    target: &BTreeMap<&str, &Entry>,
    resuming: bool,
) -> Result<(), DownError> {
    if resuming {
        // Mid-way is fine: each file may be old, new, or (if it is being added/removed) absent.
        let mut odd = Vec::new();
        for p in base.keys().chain(target.keys()) {
            let l = local.get(*p);
            let ok = [base.get(p), target.get(p)]
                .into_iter()
                .flatten()
                .any(|e| l == Some(&e.hash))
                || (l.is_none() && (!base.contains_key(p) || !target.contains_key(p)));
            if !ok {
                odd.push((*p).to_owned());
            }
        }
        odd.sort();
        odd.dedup();
        if !odd.is_empty() {
            return Err(DownError::Refused(format!(
                "an earlier download was interrupted, and these files have since been changed here, so \
                 they are neither the old nor the new version: {}. Nothing was touched. Put them back \
                 (or move them aside), then run again; or run `stemma sync` to save this folder as it is.",
                describe(&odd)
            )));
        }
    } else {
        let mut diffs = Vec::new();
        for (p, h) in local {
            match base.get(p.as_str()) {
                None => diffs.push(format!("{p} (new)")),
                Some(e) if &e.hash != h => diffs.push(format!("{p} (edited)")),
                _ => {}
            }
        }
        for p in base.keys() {
            if !local.contains_key(*p) {
                diffs.push(format!("{p} (missing)"));
            }
        }
        if !diffs.is_empty() {
            return Err(DownError::Refused(format!(
                "this folder has changes that are not synced yet: {}. Nothing was changed. \
                 Run `stemma sync` first to save them as a version (if the server's line has also \
                 moved, they go on their own line and the new work stays where it is; merge them \
                 in the web UI), then try again.",
                describe(&diffs)
            )));
        }
    }
    // A brand-new file must not land on something we don't know about (an ignored junk file,
    // say): the scan can't see those, so look at the disk.
    for (p, e) in target {
        if !base.contains_key(p) && local.get(*p) != Some(&e.hash) {
            let dest = safe_join(root, p)?;
            if fs::symlink_metadata(&dest).is_ok() {
                return Err(DownError::Refused(format!(
                    "{p} already exists here but is not part of any synced version, so it will not be \
                     overwritten. Move it away and run again. Nothing was changed."
                )));
            }
        }
    }
    Ok(())
}

/// The error for a file that could not be replaced or removed. On Windows a file open in another
/// program (a DAW playing it, say) cannot be; that gets its own message, after a few retries.
pub(in crate::client) fn in_use_or_failed(verb: &str, dest: &Path, x: std::io::Error) -> DownError {
    if crate::platform::is_in_use(&x) {
        DownError::Failed(format!(
            "cannot {verb} {}: it is open in another program (a DAW or media player?). Close it \
             and run the same command again; files already done stay done.",
            dest.display()
        ))
    } else {
        failed(&format!("cannot {verb} {}", dest.display()), x)
    }
}

/// Creates `dest` from `tmp` without ever replacing something that is already there.
pub(in crate::client) fn install_new(tmp: &Path, dest: &Path) -> Result<(), DownError> {
    match fs::hard_link(tmp, dest) {
        Ok(()) => {
            let _ = fs::remove_file(tmp);
            Ok(())
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            Err(DownError::Refused(format!(
                "{} appeared here while the download was applied, so it was not overwritten",
                dest.display()
            )))
        }
        Err(_) => {
            // A filesystem without hard links: a check and a rename is the best available.
            if fs::symlink_metadata(dest).is_ok() {
                return Err(DownError::Refused(format!(
                    "{} appeared here while the download was applied, so it was not overwritten",
                    dest.display()
                )));
            }
            fs::rename(tmp, dest)
                .map_err(|x| failed(&format!("cannot create {}", dest.display()), x))
        }
    }
}

/// Which version a folder is moving from and to.
#[derive(Clone, Copy)]
pub struct Transition<'a> {
    /// What the folder last synced to.
    pub base: &'a [Entry],
    /// What it should become.
    pub target: &'a [Entry],
    /// The id of the target version.
    pub target_snapshot: &'a str,
    /// True when finishing an interrupted move (some files may already be in place).
    pub resuming: bool,
}

/// Moves `root` from `step.base` to `step.target`. `local` is the folder's current content
/// (path -> hash). `before_commit` runs after every download is verified and before the first
/// real file is touched (the journal is written there).
pub fn apply(
    root: &Path,
    local: &BTreeMap<String, String>,
    step: Transition,
    src: &dyn Source,
    opts: &ApplyOptions,
    before_commit: &mut dyn FnMut() -> Result<(), String>,
) -> Result<Applied, DownError> {
    let Transition {
        base,
        target,
        target_snapshot,
        resuming,
    } = step;
    let b: BTreeMap<&str, &Entry> = base.iter().map(|e| (e.path.as_str(), e)).collect();
    let t: BTreeMap<&str, &Entry> = target.iter().map(|e| (e.path.as_str(), e)).collect();
    check_state(root, local, &b, &t, resuming)?;

    let writes: Vec<&Entry> = t
        .values()
        .filter(|e| local.get(&e.path) != Some(&e.hash))
        .copied()
        .collect();
    let deletes: Vec<&Entry> = b
        .values()
        .filter(|e| !t.contains_key(e.path.as_str()) && local.contains_key(&e.path))
        .copied()
        .collect();

    // 1. Fetch and verify everything. Nothing real is touched yet.
    let progress = opts.progress.as_deref();
    announce(progress, writes.iter().copied());
    clear_stale_parts(root, &parts_for(root, writes.iter().copied()));
    let mut temps: Vec<(&Entry, PathBuf, PathBuf)> = Vec::new();
    let mut fetched = Ok(());
    for e in &writes {
        let dest = write_path(root, &e.path)?;
        let tmp = temp_path(&dest, e);
        if let Some(parent) = dest.parent() {
            if let Err(x) = fs::create_dir_all(parent) {
                fetched = Err(failed(&format!("cannot create {}", parent.display()), x));
                break;
            }
        }
        if let Err(x) = fetch_one(src, target_snapshot, e, &tmp, progress) {
            fetched = Err(x);
            break;
        }
        temps.push((e, dest, tmp));
    }
    // What was fetched stays for the next run; nothing real has been touched.
    fetched?;

    before_commit().map_err(DownError::Failed)?;

    // 2. Commit, one file at a time, re-checking each file right before changing it.
    let mut done = Applied::default();
    let mut ops = 0usize;
    let after_op = |done_ops: &mut usize| -> Result<(), DownError> {
        *done_ops += 1;
        if opts.stop_after == Some(*done_ops) {
            return Err(DownError::Interrupted);
        }
        Ok(())
    };
    for (e, dest, tmp) in &temps {
        let cur = current_hash(dest)?;
        if cur.as_deref() == Some(e.hash.as_str()) {
            let _ = fs::remove_file(tmp); // already in place
            continue;
        }
        let expected = b.get(e.path.as_str()).map(|x| x.hash.clone());
        if cur != expected {
            return Err(DownError::Refused(format!(
                "{} was changed on this computer while the download was being applied, so it was not \
                 overwritten and no further files were touched. Nothing is lost; resolve it and run \
                 again.",
                e.path
            )));
        }
        if expected.is_none() {
            install_new(tmp, dest)?;
        } else {
            crate::platform::retry_in_use(|| fs::rename(tmp, dest))
                .map_err(|x| in_use_or_failed("replace", dest, x))?;
        }
        if let Some(parent) = dest.parent() {
            sync_dir(parent);
        }
        done.written += 1;
        done.bytes += e.size;
        after_op(&mut ops)?;
    }
    for e in &deletes {
        let dest = write_path(root, &e.path)?;
        match current_hash(&dest)? {
            None => continue,
            Some(h) if h == e.hash => {}
            Some(_) => {
                return Err(DownError::Refused(format!(
                "{} was changed on this computer while the download was being applied, so it was \
                     not removed and no further files were touched.",
                e.path
            )))
            }
        }
        crate::platform::retry_in_use(|| fs::remove_file(&dest))
            .map_err(|x| in_use_or_failed("remove", &dest, x))?;
        if let Some(parent) = dest.parent() {
            sync_dir(parent);
        }
        prune_empty_parents(root, &dest);
        done.removed += 1;
        after_op(&mut ops)?;
    }
    Ok(done)
}

// ---------------------------------------------------------------------------------------------
// Talking to the server

#[derive(Serialize, Deserialize, Debug)]
pub(super) struct Journal {
    /// The version the folder was on when the download began ("" = a never-synced, empty folder).
    pub(super) base: String,
    pub(super) target: String,
}

pub(in crate::client) fn journal_name(id: &str) -> String {
    format!("down-{id}.json")
}

pub(super) fn read_journal(cfg: &Path, id: &str) -> Option<Journal> {
    fs::read_to_string(cfg.join(journal_name(id)))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
}
