use super::super::error::{ClientError, ClientResult};
use super::super::links::{link_id, Link};
use super::super::localcopy::InFolder;
use super::super::lock::with_fresh_link;
use super::super::progress::Progress;
use super::super::scan;
use super::super::sync::connect;
use super::super::Voice;
use super::applying::{clear_journal, in_use_or_failed, install_new};
use super::localfiles::{
    changed_meanwhile, current_hash, pair_case_renames, prune_empty_parents, rename_case, sync_dir,
    trash_slot, write_path,
};
use super::match_folders;
use super::swaps::{in_the_way, make_way, refuse_unless_clear};
use super::transfer::{fetch_manifest, fetch_tree, line_head, Fetcher, Got, HttpSource};
use super::{ApplyOptions, Changes, DownError, Entry, Source};
use std::collections::BTreeMap;
use std::fs::{self};
use std::path::{Path, PathBuf};

/// Where a hard pull puts everything it replaces or removes, inside the folder (so a rename
/// never crosses a filesystem). Never synced, never scanned, never deleted by us.
pub const TRASH_DIR: &str = ".stemma-trash";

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
    /// Empty folders made and removed.
    pub folders_made: usize,
    pub folders_removed: usize,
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
    let to = trash_slot(trash, rel)?;
    crate::platform::retry_in_use(|| fs::rename(from, &to))
        .map_err(|x| in_use_or_failed("move to the trash", from, x))?;
    if let Some(parent) = to.parent() {
        sync_dir(parent);
    }
    Ok(())
}

/// Fetches and verifies everything first, then file by file (each re-checked right before it is
/// touched) moves what is replaced or extra into `trash` and puts the version's files in place.
/// Nothing is deleted, and a file changed since the scan stops the run. Safe to run again: it
/// re-plans from the folder as it is.
#[expect(
    clippy::too_many_arguments,
    reason = "each is distinct; a struct would copy mergeapply::Target, which sits a layer up"
)]
pub fn mirror_apply(
    root: &Path,
    local: &BTreeMap<String, String>,
    plan: &MirrorPlan,
    target_snapshot: &str,
    src: &dyn Source,
    trash: &Path,
    opts: &ApplyOptions,
) -> Result<Mirrored, DownError> {
    // Nothing real is touched until every needed file is fetched and verified.
    let wanted: Vec<&Entry> = plan.new_files.iter().chain(&plan.overwrites).collect();
    let writing: Vec<&str> = wanted.iter().map(|e| e.path.as_str()).collect();
    let extras = || plan.extras.iter().map(String::as_str);
    refuse_unless_clear(root, &writing, &extras().collect())?;
    let first = in_the_way(&writing, extras());
    // What is replaced or extra leaves the folder (for the trash), so its bytes may be shared.
    let leaving = plan
        .overwrites
        .iter()
        .map(|e| e.path.as_str())
        .chain(plan.extras.iter().map(String::as_str));
    let mut near = InFolder::new(root, local, leaving);
    let fetcher = Fetcher {
        src,
        snapshot: target_snapshot,
        progress: opts.progress.as_deref(),
    };
    let temps = fetcher.stage_all(root, &wanted, &mut near)?;

    let mut done = Mirrored::default();
    let case_renamed = rename_cases_in_place(root, local, plan)?;
    done.moved += case_renamed.len();
    let mut changes = Changes::new(opts);
    let take_out = |p: &str, done: &mut Mirrored, changes: &mut Changes| {
        if trash_extra(root, trash, p, local.get(p))? {
            done.trashed += 1;
            changes.count()?;
        }
        Ok::<(), DownError>(())
    };
    for p in &first {
        take_out(p, &mut done, &mut changes)?;
    }
    // A differing local copy goes to the trash first.
    for (e, dest, tmp, got) in &temps {
        make_way(dest)?;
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
    for p in &plan.extras {
        if case_renamed.values().any(|o| o == p) {
            continue; // it is the new name now
        }
        if !first.contains(p.as_str()) {
            take_out(p, &mut done, &mut changes)?;
        }
    }
    Ok(done)
}

/// Case-only renames on a drive that ignores case: the old and new names are one file here, so
/// each is renamed in place rather than trashed under the old name. Returns new name -> old name.
fn rename_cases_in_place<'a>(
    root: &Path,
    local: &BTreeMap<String, String>,
    plan: &'a MirrorPlan,
) -> Result<BTreeMap<&'a str, &'a str>, DownError> {
    // Every pair is found before anything is renamed: renaming a folder changes how the next
    // pair's old name is spelled here.
    let case_renamed: BTreeMap<&str, &str> = pair_case_renames(
        root,
        plan.new_files.iter().map(|e| e.path.as_str()),
        plan.extras.iter().map(String::as_str),
    )
    .into_iter()
    .collect();
    for (new, old) in &case_renamed {
        if current_hash(&write_path(root, old)?)?.as_ref() != local.get(*old) {
            return Err(changed_meanwhile(old));
        }
        rename_case(root, old, new)?;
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
    let (y, m, d, h, mi, s) = crate::logging::utc_parts(secs);
    format!("{y:04}{m:02}{d:02}-{h:02}{mi:02}{s:02}")
}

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
    with_fresh_link(cfg, link, "bringing in the node's version", |link| {
        mirror_once_held(link, cfg, mode, voice)
    })
}

fn mirror_once_held(
    link: &mut Link,
    cfg: &Path,
    mode: Mirror,
    voice: Voice,
) -> ClientResult<MirrorReport> {
    let id = link_id(&link.dir);
    let (http, detail, _) = connect(link, cfg)?;
    super::super::sync::follow_purges(&http, link);

    let target = line_head(&detail, &link.line).ok_or_else(|| {
        ClientError::Refused(format!(
            "the line {:?} has no versions on the server yet, so there is nothing to mirror",
            link.line
        ))
    })?;
    let (target_entries, target_dirs) = fetch_tree(&http, &link.project, &target)?;
    // What the folder last matched, to tell the person which of their files the server has never seen.
    let synced: BTreeMap<String, String> = match link.last_synced.as_deref() {
        Some(last) => fetch_manifest(&http, &link.project, last)
            .map(|v| v.into_iter().map(|e| (e.path, e.hash)).collect())
            .unwrap_or_else(|e| {
                // Empty is the safe side (every local file counts as unseen and is kept), but the
                // report would then say the server has never seen any of them.
                log_warn!("mirror", "{}: could not read the last-synced version: {e}", link.dir);
                voice.say("Could not read the version this folder last matched; treating every local file as new.");
                BTreeMap::new()
            }),
        None => BTreeMap::new(),
    };

    let rules = scan::project_rules(detail.get("ignore"));
    let root = Path::new(&link.dir);
    voice.say(&format!("Checking {} ...", link.dir));
    let (scanned, local) = scan::scan_and_hash(root, &rules, cfg, &id)?;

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
        let folders = match_folders(root, &scanned.dirs, &target_dirs)?;
        link.mark_synced(target);
        report.applied = Some(Mirrored {
            folders_made: folders.made,
            folders_removed: folders.removed,
            ..Mirrored::default()
        });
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
    // As an ordinary pull: written for the page, `status` and the tray while it runs.
    let progress = std::sync::Arc::new(Progress::default());
    let _progress_file = super::super::progress::mirror_for(cfg, &id, "down", &progress);
    let mut applied = mirror_apply(
        root,
        &local,
        &report.plan,
        &target,
        &source,
        &trash,
        &ApplyOptions::reporting_to(&progress),
    )?;
    let folders = match_folders(root, &scanned.dirs, &target_dirs)?;
    applied.folders_made = folders.made;
    applied.folders_removed = folders.removed;
    clear_journal(cfg, &id);
    link.mark_synced(target);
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
    print_plan_lists(p);
    print_outcome(r);
}

/// What a hard pull moves, a few paths of each kind.
fn print_plan_lists(p: &MirrorPlan) {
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
}

fn print_outcome(r: &MirrorReport) {
    match (&r.applied, &r.trash) {
        (None, _) => println!(
            "\ndry run: nothing changed. Files are moved to {}/<time>/, never deleted; add --yes to do it.",
            TRASH_DIR
        ),
        (Some(a), t) => {
            println!(
                "\nDone: {} file(s) written{}, {} moved to the trash{}.",
                a.written,
                super::pulling::moved_note(a.moved),
                a.trashed,
                match (a.folders_made, a.folders_removed) {
                    (0, 0) => String::new(),
                    (m, r) => format!(", empty folders: {m} made, {r} removed"),
                }
            );
            if let Some(t) = t {
                println!("Trash: {} (delete it yourself once you are sure)", t.display());
            }
        }
    }
}
