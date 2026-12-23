use super::super::localcopy::InFolder;
use super::localfiles::{
    changed_meanwhile, current_hash, pair_case_renames, prune_empty_parents, rename_case,
    safe_join, sync_dir, unseen_in_the_way, write_path,
};
use super::swaps::{in_the_way, make_way, refuse_unless_clear};
use super::transfer::{Fetcher, Got};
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

/// Finishing an interrupted move: each file may be old, new, or (if it is being added or removed)
/// absent, but nothing else.
fn refuse_changed_mid_way(
    local: &BTreeMap<String, String>,
    base: &BTreeMap<&str, &Entry>,
    target: &BTreeMap<&str, &Entry>,
) -> Result<(), DownError> {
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
    if odd.is_empty() {
        return Ok(());
    }
    Err(DownError::Refused(format!(
        "an earlier download was interrupted, and these files have since been changed here, so \
         they are neither the old nor the new version: {}. Nothing was touched. Put them back \
         (or move them aside), then run again; or run `stemma sync` to save this folder as it is.",
        describe(&odd)
    )))
}

/// A fresh move needs the folder exactly at `base`.
fn refuse_unsynced_changes(
    local: &BTreeMap<String, String>,
    base: &BTreeMap<&str, &Entry>,
) -> Result<(), DownError> {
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
    if diffs.is_empty() {
        return Ok(());
    }
    Err(DownError::Refused(format!(
        "this folder has changes that are not synced yet: {}. Nothing was changed. \
         Run `stemma sync` first to save them as a version (if the server's line has also \
         moved, they go on their own line and the new work stays where it is; merge them \
         in the web UI), then try again.",
        describe(&diffs)
    )))
}

/// A brand-new file must not land on something we don't know about (an ignored junk file, say):
/// the scan can't see those, so look at the disk.
fn refuse_unseen_in_the_way(
    root: &Path,
    local: &BTreeMap<String, String>,
    base: &BTreeMap<&str, &Entry>,
    target: &BTreeMap<&str, &Entry>,
    case_renamed: &BTreeMap<&str, &Entry>,
) -> Result<(), DownError> {
    for (p, e) in target {
        if !base.contains_key(p) && !case_renamed.contains_key(p) && local.get(*p) != Some(&e.hash)
        {
            let dest = safe_join(root, p)?;
            // A folder there has its own check (`refuse_unless_clear`).
            if fs::symlink_metadata(&dest).is_ok_and(|m| !m.is_dir()) {
                return Err(unseen_in_the_way(p));
            }
        }
    }
    Ok(())
}

/// The error for a file that could not be replaced or removed. On Windows a file open in another
/// program (a DAW playing it, say) cannot be; that gets its own message, after a few retries.
/// "Access denied" can also mean the account may not change it, so that one says both.
pub(in crate::client) fn in_use_or_failed(verb: &str, dest: &Path, x: std::io::Error) -> DownError {
    if cfg!(windows) && x.kind() == std::io::ErrorKind::PermissionDenied {
        DownError::Failed(format!(
            "cannot {verb} {}: it is open in another program (a DAW or media player?), or this \
             account may not change it. Close it (or check its Security tab) and run the same \
             command again; files already done stay done.",
            dest.display()
        ))
    } else if crate::platform::is_in_use(&x) {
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
            // The file is in place; a leftover temporary would show up as a local addition.
            crate::client::remove_logged(tmp);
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

#[derive(Clone, Copy)]
pub struct Transition<'a> {
    /// What the folder last synced to.
    pub base: &'a [Entry],
    pub target: &'a [Entry],
    pub target_snapshot: &'a str,
    /// True when finishing an interrupted move (some files may already be in place).
    pub resuming: bool,
}

/// `local` is path -> hash. `before_commit` runs after every download is verified and before the
/// first real file is touched (the journal is written there).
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
    if step.resuming {
        refuse_changed_mid_way(local, &base, &target)?;
    } else {
        refuse_unsynced_changes(local, &base)?;
    }
    refuse_unseen_in_the_way(root, local, &base, &target, &case_renamed)?;
    let writes = files_to_write(local, &target);
    let deletes = files_to_remove(local, &base, &target, &case_renamed);
    let writing: Vec<&str> = writes.iter().map(|e| e.path.as_str()).collect();
    let deleting = deletes.iter().map(|e| e.path.as_str());
    refuse_unless_clear(root, &writing, &deleting.clone().collect())?;
    let first = in_the_way(&writing, deleting);
    let (blocking, deletes): (Vec<&Entry>, Vec<&Entry>) = deletes
        .into_iter()
        .partition(|e| first.contains(e.path.as_str()));

    // Nothing real is touched until every file is fetched and verified. A file the folder already
    // has under another name is copied from there instead of downloaded.
    let leaving = writes
        .iter()
        .chain(&blocking)
        .chain(&deletes)
        .map(|e| e.path.as_str())
        .filter(|p| local.contains_key(*p));
    let mut near = InFolder::new(root, local, leaving);
    let fetcher = Fetcher {
        src,
        snapshot: step.target_snapshot,
        progress: opts.progress.as_deref(),
    };
    let temps = fetcher.stage_all(root, &writes, &mut near)?;

    before_commit().map_err(DownError::Failed)?;

    // One file at a time, each re-checked right before it changes.
    let mut done = Applied::default();
    let mut changes = Changes::new(opts);
    for (new, old) in &case_renamed {
        rename_case(root, &old.path, new)?;
        done.moved += 1;
    }
    let remove = |e: &Entry, done: &mut Applied, changes: &mut Changes| {
        if commit_remove(root, e)? {
            done.removed += 1;
            changes.count()?;
        }
        Ok::<(), DownError>(())
    };
    for e in &blocking {
        remove(e, &mut done, &mut changes)?;
    }
    for (e, dest, tmp, got) in &temps {
        make_way(dest)?;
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
        remove(e, &mut done, &mut changes)?;
    }
    Ok(done)
}

fn by_path(entries: &[Entry]) -> BTreeMap<&str, &Entry> {
    entries.iter().map(|e| (e.path.as_str(), e)).collect()
}

/// New name -> the old entry, for files renamed only in case (see `pair_case_renames`). Only an
/// old file the folder still has, unchanged, can be renamed in place.
fn case_renames<'a>(
    root: &Path,
    local: &BTreeMap<String, String>,
    base: &BTreeMap<&'a str, &'a Entry>,
    target: &BTreeMap<&'a str, &'a Entry>,
) -> BTreeMap<&'a str, &'a Entry> {
    let olds = base
        .values()
        .filter(|old| {
            !target.contains_key(old.path.as_str()) && local.get(&old.path) == Some(&old.hash)
        })
        .map(|old| old.path.as_str());
    let news = target.keys().copied().filter(|p| !base.contains_key(p));
    pair_case_renames(root, news, olds)
        .into_iter()
        .map(|(new, old)| (new, base[old]))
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
        return Err(changed_meanwhile(&e.path));
    }
    if expected.is_none() {
        install_new(tmp, dest)?;
    } else {
        crate::platform::retry_in_use(|| crate::platform::rename_over(tmp, dest))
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
        Some(_) => return Err(changed_meanwhile(&e.path)),
    }
    crate::platform::retry_in_use(|| crate::platform::remove_file(&dest))
        .map_err(|x| in_use_or_failed("remove", &dest, x))?;
    if let Some(parent) = dest.parent() {
        sync_dir(parent);
    }
    prune_empty_parents(root, &dest);
    Ok(true)
}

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
