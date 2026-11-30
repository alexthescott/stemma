//! Changing the folder to match a version, safely and resumably.

use super::super::localcopy::InFolder;
use super::localfiles::{
    current_hash, prune_empty_parents, rename_case, safe_join, same_file_by_case, sync_dir,
    write_path,
};
use super::transfer::{stage_all, Got};
use super::{failed, Applied, ApplyOptions, Changes, DownError, Entry, Source};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self};
use std::path::Path;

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
    case_renamed: &BTreeMap<&str, &Entry>,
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
        if !base.contains_key(p) && !case_renamed.contains_key(p) && local.get(*p) != Some(&e.hash)
        {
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
    let appeared = || {
        DownError::Refused(format!(
            "{} appeared here while the download was applied, so it was not overwritten",
            dest.display()
        ))
    };
    match fs::hard_link(tmp, dest) {
        Ok(()) => {
            let _ = fs::remove_file(tmp);
            Ok(())
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Err(appeared()),
        Err(_) => {
            // A filesystem without hard links: a check and a rename is the best available.
            if fs::symlink_metadata(dest).is_ok() {
                return Err(appeared());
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
    let base = by_path(step.base);
    let target = by_path(step.target);
    let case_renamed = case_renames(root, local, &base, &target);
    check_state(root, local, &base, &target, step.resuming, &case_renamed)?;
    let writes = files_to_write(local, &target);
    let deletes = files_to_remove(local, &base, &target, &case_renamed);

    // 1. Fetch and verify everything. Nothing real is touched yet. A file the folder already has
    //    under another name (moved) is copied from there instead of downloaded.
    let leaving = writes
        .iter()
        .chain(&deletes)
        .map(|e| e.path.as_str())
        .filter(|p| local.contains_key(*p));
    let mut near = InFolder::new(root, local, leaving);
    let progress = opts.progress.as_deref();
    let temps = stage_all(
        root,
        &writes,
        src,
        step.target_snapshot,
        progress,
        &mut near,
    )?;

    before_commit().map_err(DownError::Failed)?;

    // 2. Commit, one file at a time, re-checking each file right before changing it.
    let mut done = Applied::default();
    let mut changes = Changes::new(opts);
    for (new, old) in &case_renamed {
        rename_case(root, &old.path, new)?;
        done.moved += 1;
    }
    for (e, dest, tmp, got) in &temps {
        let expected = base
            .get(e.path.as_str())
            .or_else(|| case_renamed.get(e.path.as_str()))
            .map(|x| x.hash.as_str());
        if !commit_write(e, dest, tmp, expected)? {
            continue;
        }
        done.written += 1;
        done.moved += usize::from(*got == Got::Local);
        done.bytes += e.size;
        changes.count()?;
    }
    for e in &deletes {
        if !commit_remove(root, e)? {
            continue;
        }
        done.removed += 1;
        changes.count()?;
    }
    Ok(done)
}

fn by_path(entries: &[Entry]) -> BTreeMap<&str, &Entry> {
    entries.iter().map(|e| (e.path.as_str(), e)).collect()
}

/// Files renamed only in case (`Kick.wav` -> `kick.wav`) on a drive that ignores case: both names
/// are the one file here, so it is renamed in place, never written and then removed.
/// New name -> the old entry.
fn case_renames<'a>(
    root: &Path,
    local: &BTreeMap<String, String>,
    base: &BTreeMap<&'a str, &'a Entry>,
    target: &BTreeMap<&'a str, &'a Entry>,
) -> BTreeMap<&'a str, &'a Entry> {
    target
        .keys()
        .filter(|p| !base.contains_key(*p))
        .filter_map(|new| {
            base.values()
                .find(|old| {
                    !target.contains_key(old.path.as_str())
                        && local.get(&old.path) == Some(&old.hash)
                        && same_file_by_case(root, &old.path, new)
                })
                .map(|old| (*new, *old))
        })
        .collect()
}

/// The target's files the folder does not already have, byte for byte.
fn files_to_write<'a>(
    local: &BTreeMap<String, String>,
    target: &BTreeMap<&str, &'a Entry>,
) -> Vec<&'a Entry> {
    target
        .values()
        .filter(|e| local.get(&e.path) != Some(&e.hash))
        .copied()
        .collect()
}

/// The base's files the target no longer has, that are still in the folder (a case-only rename
/// is a move, not a removal).
fn files_to_remove<'a>(
    local: &BTreeMap<String, String>,
    base: &BTreeMap<&str, &'a Entry>,
    target: &BTreeMap<&str, &Entry>,
    case_renamed: &BTreeMap<&str, &Entry>,
) -> Vec<&'a Entry> {
    base.values()
        .filter(|e| !target.contains_key(e.path.as_str()) && local.contains_key(&e.path))
        .filter(|e| !case_renamed.values().any(|old| old.path == e.path))
        .copied()
        .collect()
}

/// Puts one verified download in place, if `dest` still holds what it held when the move was
/// planned (`expected`; `None` for a file that is new). Returns false when it was already there.
fn commit_write(
    e: &Entry,
    dest: &Path,
    tmp: &Path,
    expected: Option<&str>,
) -> Result<bool, DownError> {
    let cur = current_hash(dest)?;
    if cur.as_deref() == Some(e.hash.as_str()) {
        let _ = fs::remove_file(tmp); // already in place
        return Ok(false);
    }
    if cur.as_deref() != expected {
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
    Ok(true)
}

/// Removes one file the target no longer has, if it still holds the synced content. Returns
/// false when it was already gone.
fn commit_remove(root: &Path, e: &Entry) -> Result<bool, DownError> {
    let dest = write_path(root, &e.path)?;
    match current_hash(&dest)? {
        None => return Ok(false),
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
    Ok(true)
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

/// Notes, before the first file changes, which move is under way, so a crash is finished by
/// running again.
pub(super) fn write_journal(cfg: &Path, id: &str, journal: &Journal) -> Result<(), String> {
    let text = serde_json::to_string(journal).map_err(|e| e.to_string())?;
    Ok(super::super::creds::write_private(
        cfg,
        &journal_name(id),
        &text,
    )?)
}

/// Forgets the move once it is done (or no longer applies).
pub(super) fn clear_journal(cfg: &Path, id: &str) {
    let _ = fs::remove_file(cfg.join(journal_name(id)));
}

pub(super) fn read_journal(cfg: &Path, id: &str) -> Option<Journal> {
    fs::read_to_string(cfg.join(journal_name(id)))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
}
