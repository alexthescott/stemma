//! Making a folder an exact copy of a version, keeping what it replaces in the trash.

use super::super::error::{ClientError, ClientResult};
use super::super::links::{link_id, Link};
use super::super::localcopy::InFolder;
use super::super::lock::lock_link;
use super::super::scan;
use super::super::sync::connect;
use super::applying::{in_use_or_failed, install_new, journal_name};
use super::localfiles::{
    current_hash, prune_empty_parents, rename_case, safe_join, same_file_by_case, sync_dir,
    write_path,
};
use super::transfer::{fetch_manifest, line_head, stage_all, Got, HttpSource};
use super::{failed, ApplyOptions, Changes, DownError, Entry, Source, Voice};
use std::collections::BTreeMap;
use std::fs::{self};
use std::path::{Path, PathBuf};

// ---------------------------------------------------------------------------------------------
// Hard pull: make the folder match the server exactly

/// Where a hard pull puts everything it replaces or removes, inside the folder (so a rename
/// never crosses a filesystem). Never synced, never scanned, never deleted by us.
pub const TRASH_DIR: &str = ".stemma-trash";

/// What making a folder match a version would change.
#[derive(Debug, Default)]
pub struct MirrorPlan {
    /// In the version, not in the folder.
    pub new_files: Vec<Entry>,
    /// In both, with different bytes: the folder's copy goes to the trash.
    pub overwrites: Vec<Entry>,
    /// In the folder, not in the version: moved to the trash.
    pub extras: Vec<String>,
    /// Among `overwrites` and `extras`, those whose bytes are not the last synced version's. The
    /// server may never have seen them, so the trash will hold the only copy.
    pub unsynced: Vec<String>,
    pub bytes_down: u64,
}

impl MirrorPlan {
    pub fn is_empty(&self) -> bool {
        self.new_files.is_empty() && self.overwrites.is_empty() && self.extras.is_empty()
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Mirrored {
    pub written: usize,
    /// Of those written, files copied from another file in the folder instead of downloaded.
    pub moved: usize,
    pub trashed: usize,
    pub bytes: u64,
}

/// `local` and `synced` are path -> hash (the folder now, and the version it last matched).
pub fn plan_mirror(
    local: &BTreeMap<String, String>,
    synced: &BTreeMap<String, String>,
    target: &[Entry],
) -> MirrorPlan {
    let mut plan = MirrorPlan::default();
    let wanted: BTreeMap<&str, &Entry> = target.iter().map(|e| (e.path.as_str(), e)).collect();
    for e in target {
        match local.get(&e.path) {
            None => plan.new_files.push(e.clone()),
            Some(h) if *h != e.hash => plan.overwrites.push(e.clone()),
            Some(_) => {}
        }
    }
    for p in local.keys() {
        if !wanted.contains_key(p.as_str()) {
            plan.extras.push(p.clone());
        }
    }
    let touched = plan
        .overwrites
        .iter()
        .map(|e| &e.path)
        .chain(plan.extras.iter());
    plan.unsynced = touched
        .filter(|p| synced.get(*p) != local.get(*p))
        .cloned()
        .collect();
    plan.bytes_down = plan
        .new_files
        .iter()
        .chain(&plan.overwrites)
        .map(|e| e.size)
        .sum();
    plan
}

/// Moves `from` (a file in `root`) to `trash/<rel>`, never replacing anything already there.
pub(in crate::client) fn move_to_trash(
    trash: &Path,
    rel: &str,
    from: &Path,
) -> Result<(), DownError> {
    let mut to = safe_join(trash, rel)?;
    if let Some(parent) = to.parent() {
        fs::create_dir_all(parent)
            .map_err(|x| failed(&format!("cannot create {}", parent.display()), x))?;
    }
    let mut n = 0u32;
    while fs::symlink_metadata(&to).is_ok() {
        n += 1;
        let name = format!("{}.{n}", safe_join(trash, rel)?.display());
        to = PathBuf::from(name);
    }
    crate::platform::retry_in_use(|| fs::rename(from, &to))
        .map_err(|x| in_use_or_failed("move to the trash", from, x))?;
    if let Some(parent) = to.parent() {
        sync_dir(parent);
    }
    Ok(())
}

/// Makes `root` match the version: fetch and verify everything first, then (file by file, each
/// re-checked right before it is touched) move what is replaced or extra into `trash` and put
/// the version's files in place. Nothing is ever deleted, and a file that changed since the
/// scan stops the run untouched. Safe to run again after an interruption: it re-plans from the
/// folder as it is.
pub fn mirror_apply(
    root: &Path,
    local: &BTreeMap<String, String>,
    plan: &MirrorPlan,
    target_snapshot: &str,
    src: &dyn Source,
    trash: &Path,
    opts: &ApplyOptions,
) -> Result<Mirrored, DownError> {
    // 1. Fetch and verify every needed file. Nothing real is touched yet.
    let progress = opts.progress.as_deref();
    let wanted: Vec<&Entry> = plan.new_files.iter().chain(&plan.overwrites).collect();
    // What is replaced or extra leaves the folder (for the trash), so its bytes may be shared.
    let leaving = plan
        .overwrites
        .iter()
        .map(|e| e.path.as_str())
        .chain(plan.extras.iter().map(String::as_str));
    let mut near = InFolder::new(root, local, leaving);
    let temps = stage_all(root, &wanted, src, target_snapshot, progress, &mut near)?;

    let mut done = Mirrored::default();
    let case_renamed = rename_cases_in_place(root, local, plan)?;
    done.moved += case_renamed.len();
    let mut changes = Changes::new(opts);
    // 2. Put the version's files in place; a differing local copy goes to the trash first.
    for (e, dest, tmp, got) in &temps {
        let was = case_renamed
            .get(e.path.as_str())
            .copied()
            .unwrap_or(&e.path);
        let Placed::Written { trashed } = place(trash, e, dest, tmp, local.get(was))? else {
            continue;
        };
        done.trashed += usize::from(trashed);
        done.written += 1;
        done.moved += usize::from(*got == Got::Local);
        done.bytes += e.size;
        changes.count()?;
    }
    // 3. Move what the version does not have out of the way.
    for p in &plan.extras {
        if case_renamed.values().any(|o| o == p) {
            continue; // it is the new name now
        }
        if trash_extra(root, trash, p, local.get(p))? {
            done.trashed += 1;
            changes.count()?;
        }
    }
    Ok(done)
}

fn changed_meanwhile(p: &str) -> DownError {
    DownError::Refused(format!(
        "{p} was changed on this computer while this was running, so it was left as it is and \
         nothing further was touched. Nothing is lost; run again."
    ))
}

/// Files renamed only in case (`Kick.wav` -> `kick.wav`) on a drive that ignores case: the extra
/// old name and the new one are the same file here, so each is renamed in place rather than
/// counted as present under the new name and then moved to the trash under the old.
/// Returns new name -> old name.
fn rename_cases_in_place<'a>(
    root: &Path,
    local: &BTreeMap<String, String>,
    plan: &'a MirrorPlan,
) -> Result<BTreeMap<&'a str, &'a str>, DownError> {
    let mut case_renamed: BTreeMap<&str, &str> = BTreeMap::new();
    for e in &plan.new_files {
        let old = plan.extras.iter().find(|p| {
            !case_renamed.values().any(|o| o == p) && same_file_by_case(root, p, &e.path)
        });
        if let Some(old) = old {
            if current_hash(&write_path(root, old)?)?.as_ref() != local.get(old) {
                return Err(changed_meanwhile(old));
            }
            rename_case(root, old, &e.path)?;
            case_renamed.insert(&e.path, old);
        }
    }
    Ok(case_renamed)
}

enum Placed {
    AlreadyThere,
    Written { trashed: bool },
}

/// Puts one verified download at `dest`, if `dest` still holds what the scan saw there
/// (`scanned`; `None` for nothing). A local copy that differs goes to the trash first.
fn place(
    trash: &Path,
    e: &Entry,
    dest: &Path,
    tmp: &Path,
    scanned: Option<&String>,
) -> Result<Placed, DownError> {
    let cur = current_hash(dest)?;
    if cur.as_deref() == Some(e.hash.as_str()) {
        let _ = fs::remove_file(tmp);
        return Ok(Placed::AlreadyThere);
    }
    if cur.as_ref() != scanned {
        return Err(changed_meanwhile(&e.path));
    }
    let trashed = cur.is_some();
    if trashed {
        move_to_trash(trash, &e.path, dest)?;
    }
    install_new(tmp, dest)?;
    if let Some(parent) = dest.parent() {
        sync_dir(parent);
    }
    Ok(Placed::Written { trashed })
}

/// Moves `p`, which the version does not have, to the trash, if it still holds what the scan saw.
/// Returns false when it is already gone.
fn trash_extra(
    root: &Path,
    trash: &Path,
    p: &str,
    scanned: Option<&String>,
) -> Result<bool, DownError> {
    let dest = write_path(root, p)?;
    match current_hash(&dest)? {
        None => return Ok(false),
        Some(h) if Some(&h) == scanned => {}
        Some(_) => return Err(changed_meanwhile(p)),
    }
    move_to_trash(trash, p, &dest)?;
    prune_empty_parents(root, &dest);
    Ok(true)
}

#[derive(Debug)]
pub struct MirrorReport {
    pub line: String,
    pub snapshot: String,
    pub plan: MirrorPlan,
    /// `None` for a preview (nothing was changed).
    pub applied: Option<Mirrored>,
    pub trash: Option<PathBuf>,
}

/// `YYYYMMDD-HHMMSS` in UTC, for naming a trash folder.
pub(in crate::client) fn utc_stamp(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}{m:02}{d:02}-{:02}{:02}{:02}",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

/// Whether a hard pull only reports what it would change or goes ahead and does it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mirror {
    Preview,
    Apply,
}

/// `stemma sync --down --hard`: make the folder identical to the latest version of its line.
/// Unlike a soft pull this does not need a clean folder: local edits and extra files are moved
/// into `.stemma-trash/<time>/` (never deleted). `Mirror::Preview` only reports what it would do.
pub fn mirror_once(
    link: &mut Link,
    cfg: &Path,
    mode: Mirror,
    voice: Voice,
) -> ClientResult<MirrorReport> {
    let id = link_id(&link.dir);
    let _lock = lock_link(cfg, &id, "bringing in the node's version")?;
    let (http, detail, _) = connect(link, cfg)?;
    super::super::sync::follow_purges(&http, link);

    let target = line_head(&detail, &link.line).ok_or_else(|| {
        ClientError::Refused(format!(
            "the line {:?} has no versions on the server yet, so there is nothing to mirror",
            link.line
        ))
    })?;
    let target_entries = fetch_manifest(&http, &link.project, &target)?;
    // What the folder last matched, to tell the person which of their files the server has never seen.
    let synced: BTreeMap<String, String> = match link.last_synced.as_deref() {
        Some(last) => fetch_manifest(&http, &link.project, last)
            .map(|v| v.into_iter().map(|e| (e.path, e.hash)).collect())
            .unwrap_or_default(),
        None => BTreeMap::new(),
    };

    let rules = scan::project_rules(detail.get("ignore"));
    let root = Path::new(&link.dir);
    voice.say(&format!("Checking {} ...", link.dir));
    let (_, local) = scan::scan_and_hash(root, &rules, cfg, &id)?;

    let plan = plan_mirror(&local, &synced, &target_entries);
    let mut report = MirrorReport {
        line: link.line.clone(),
        snapshot: target.clone(),
        plan,
        applied: None,
        trash: None,
    };
    if mode == Mirror::Preview {
        return Ok(report);
    }
    if report.plan.is_empty() {
        link.last_synced = Some(target);
        link.last_synced_at = Some(super::super::now_secs());
        report.applied = Some(Mirrored::default());
        return Ok(report);
    }
    let trash = root
        .join(TRASH_DIR)
        .join(utc_stamp(super::super::now_secs()));
    voice.say(&format!(
        "Making {} match {} ...",
        link.dir,
        crate::platform::short12(&target)
    ));
    let source = HttpSource {
        http: &http,
        project: &link.project,
    };
    let applied = mirror_apply(
        root,
        &local,
        &report.plan,
        &target,
        &source,
        &trash,
        &ApplyOptions::default(),
    )?;
    let _ = fs::remove_file(cfg.join(journal_name(&id)));
    link.last_synced = Some(target);
    link.last_synced_at = Some(super::super::now_secs());
    report.trash = trash.exists().then_some(trash);
    report.applied = Some(applied);
    Ok(report)
}

pub fn print_mirror_report(link: &Link, r: &MirrorReport) {
    let p = &r.plan;
    if p.is_empty() {
        println!(
            "Already identical: {} matches {:?} (version {}).",
            link.dir,
            r.line,
            crate::platform::short12(&r.snapshot)
        );
        return;
    }
    let verb = if r.applied.is_some() {
        "Hard pull"
    } else {
        "Hard pull would"
    };
    println!(
        "{verb} make {} identical to {:?} (version {}):",
        link.dir,
        r.line,
        crate::platform::short12(&r.snapshot)
    );
    let list = |title: String, paths: Vec<&str>| {
        println!("  {title}");
        for p in paths.iter().take(6) {
            println!("      {p}");
        }
        if paths.len() > 6 {
            println!("      ... and {} more", paths.len() - 6);
        }
    };
    if !p.new_files.is_empty() {
        list(
            format!(
                "download {} file(s) the server has ({})",
                p.new_files.len(),
                crate::human::bytes(p.new_files.iter().map(|e| e.size).sum())
            ),
            p.new_files.iter().map(|e| e.path.as_str()).collect(),
        );
    }
    if !p.overwrites.is_empty() {
        list(
            format!(
                "replace {} file(s) that differ from the server's (old copies go to the trash)",
                p.overwrites.len()
            ),
            p.overwrites.iter().map(|e| e.path.as_str()).collect(),
        );
    }
    if !p.extras.is_empty() {
        list(
            format!(
                "move {} file(s) the server does not have to the trash",
                p.extras.len()
            ),
            p.extras.iter().map(String::as_str).collect(),
        );
    }
    if !p.unsynced.is_empty() {
        println!(
            "  WARNING: {} of those file(s) changed or appeared since the last sync, so the server may never have had them; the trash will hold the only copy.",
            p.unsynced.len()
        );
    }
    match (&r.applied, &r.trash) {
        (None, _) => println!(
            "\ndry run: nothing changed. Files are moved to {}/<time>/, never deleted; add --yes to do it.",
            TRASH_DIR
        ),
        (Some(a), t) => {
            println!(
                "\nDone: {} file(s) written{}, {} moved to the trash.",
                a.written,
                super::pulling::moved_note(a.moved),
                a.trashed
            );
            if let Some(t) = t {
                println!("Trash: {} (delete it yourself once you are sure)", t.display());
            }
        }
    }
}
