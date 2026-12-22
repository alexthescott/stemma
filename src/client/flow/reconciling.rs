use super::super::down::line_head;
use super::super::down::{self, ApplyOptions, Entry, HttpSource, TRASH_DIR};
use super::super::error::{ClientError, ClientResult};
use super::super::http::enc;
use super::super::links::{link_id, Link};
use super::super::lock::{lock_link_now, with_fresh_link};
use super::super::mergeapply::{apply_plan, PlanApplied, Target};
use super::super::progress::Progress;
use super::super::reconcile::{self, Choice, Conflict, FromFolder, Plan, PlanItem};
use super::super::resume;
use super::super::stash::{self, StashRecord, StashSource};
use super::super::sync::connect;
use super::inspecting::{base_dirs, base_entries, inspect, save_base_cache_with, scan_local};
use super::report::{conflicts_json, items_json};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Debug)]
pub struct ApplyReport {
    /// Everything that was (or, for a preview, would be) done.
    pub items: Vec<PlanItem>,
    pub conflicts: Vec<Conflict>,
    /// Only a preview can have any: applying needs every conflict settled.
    pub unresolved: Vec<String>,
    /// True when putting a stash back, where the folder's side is the node's version.
    pub swapped: bool,
    /// `None` for a preview.
    pub applied: Option<PlanApplied>,
    pub trash: Option<PathBuf>,
    /// What the folder already holds of the node's version and what must be downloaded; `None` when
    /// putting a stash back.
    pub here: Option<FromFolder>,
    /// Empty folders made and removed (or, for a preview, that would be). Why: docs/sync-model.md,
    /// "Empty folders".
    pub folders: down::FoldersPlan,
}

impl ApplyReport {
    /// A report of what would be done; applying fills in `applied` and `trash`.
    fn preview(
        items: Vec<PlanItem>,
        conflicts: Vec<Conflict>,
        unresolved: Vec<String>,
        swapped: bool,
    ) -> Self {
        ApplyReport {
            items,
            conflicts,
            unresolved,
            swapped,
            applied: None,
            trash: None,
            here: None,
            folders: down::FoldersPlan::default(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Report what would be done; change nothing and never wait for another sync.
    Preview,
    /// Do it. Every conflict needs a choice.
    Apply,
}

impl Mode {
    /// The `--yes` flag (or a page's `yes`) applies; without it, only a preview.
    pub fn from_yes(yes: bool) -> Self {
        if yes {
            Mode::Apply
        } else {
            Mode::Preview
        }
    }
}

pub(super) fn stamp() -> String {
    down::utc_stamp(super::super::now_secs())
}

fn unresolved(e: reconcile::PlanError) -> ClientError {
    ClientError::Invalid(e.to_string())
}

/// A preview may leave conflicts open and reports them; applying needs every one decided.
pub(super) fn settle(
    p: &Plan,
    choices: &BTreeMap<String, Choice>,
    label: &str,
    local: &BTreeMap<String, String>,
    incoming: &[Entry],
    mode: Mode,
) -> ClientResult<(Vec<PlanItem>, Vec<String>)> {
    match reconcile::resolve(p, choices, label, local, incoming) {
        Ok(items) => Ok((items, Vec::new())),
        Err(reconcile::PlanError::Unresolved(open)) if mode == Mode::Preview => {
            Ok((p.apply.clone(), open))
        }
        Err(e) => Err(unresolved(e)),
    }
}

/// Never loses local changes; every conflict needs a choice. Afterwards the folder counts as at
/// the node's version (docs/sync-model.md, "Files-only mode").
pub fn apply(
    link: &mut Link,
    cfg: &Path,
    choices: &BTreeMap<String, Choice>,
    label: &str,
    mode: Mode,
) -> ClientResult<ApplyReport> {
    apply_with(link, cfg, choices, label, mode, None)
}

pub fn apply_with(
    link: &mut Link,
    cfg: &Path,
    choices: &BTreeMap<String, Choice>,
    label: &str,
    mode: Mode,
    progress: Option<std::sync::Arc<Progress>>,
) -> ClientResult<ApplyReport> {
    // A preview never waits: a page asking while another sync runs is told so at once, and
    // follows that one instead.
    if mode == Mode::Preview {
        let _lock = lock_link_now(cfg, &link_id(&link.dir), "a plan preview")?;
        return apply_held(link, cfg, choices, label, mode, progress);
    }
    with_fresh_link(cfg, link, "applying a plan", |link| {
        apply_held(link, cfg, choices, label, mode, progress)
    })
}

fn apply_held(
    link: &mut Link,
    cfg: &Path,
    choices: &BTreeMap<String, Choice>,
    label: &str,
    mode: Mode,
    progress: Option<std::sync::Arc<Progress>>,
) -> ClientResult<ApplyReport> {
    let id = link_id(&link.dir);
    let last = link.last_synced.clone().ok_or_else(|| {
        ClientError::Refused(
            "this folder has never been synced, so there is nothing to merge".into(),
        )
    })?;
    let (http, detail, _) = connect(link, cfg)?;
    let head = line_head(&detail, &link.line).ok_or_else(|| {
        ClientError::Refused(format!("the line {:?} has no versions yet", link.line))
    })?;
    if head == last {
        return Err(ClientError::Refused(
            "the node has nothing newer than this folder's version".into(),
        ));
    }
    let base = base_entries(&http, link, cfg, &id, &last)?;
    let (theirs, theirs_dirs) = down::fetch_tree(&http, &link.project, &head)?;
    let local = scan_local(link, cfg, Some(&detail["ignore"]))?.hashes;
    let p = reconcile::plan(&base, &theirs, &local);
    let (items, open) = settle(&p, choices, label, &local, &theirs, mode)?;
    let mut report = ApplyReport::preview(items.clone(), p.conflicts, open, false);
    report.here = Some(reconcile::from_folder(&items, &local));
    let root = Path::new(&link.dir);
    let last_dirs = base_dirs(&http, link, cfg, &id, &last)?;
    report.folders = down::plan_folders(root, &last_dirs, &theirs_dirs);
    if mode == Mode::Preview {
        return Ok(report);
    }
    let trash = root.join(TRASH_DIR).join(stamp());
    let src = HttpSource {
        http: &http,
        project: &link.project,
    };
    let progress = progress.unwrap_or_default();
    // Written for other windows, the tray and `status`, which show it as the folder's activity.
    let _mirror = super::super::progress::mirror_for(cfg, &id, "down", &progress);
    let op = resume::Op::Apply {
        choices: choices.clone(),
        label: label.to_owned(),
    };
    let done = resume::track(cfg, &id, op, &progress, || {
        let done = apply_plan(
            &Target {
                root,
                local: &local,
                base: &base,
                snapshot: &head,
                src: &src,
                trash: &trash,
                opts: &ApplyOptions::reporting_to(&progress),
            },
            &items,
        )
        .map_err(ClientError::from)?;
        // Folders merge as a union (docs/sync-model.md, "Empty folders"): the node's arrive, the
        // ones it dropped go if still empty, and this folder's own stay for the next push.
        down::apply_folders(root, &last_dirs, &theirs_dirs).map_err(ClientError::from)?;
        Ok(done)
    })?;
    save_base_cache_with(cfg, &id, &head, &theirs, Some(&theirs_dirs));
    link.mark_synced(head);
    report.trash = trash.exists().then_some(trash);
    report.applied = Some(done);
    Ok(report)
}

/// Opens the node's newest copy of one file for reading (for previews next to the folder's own).
pub fn open_theirs(
    link: &Link,
    cfg: &Path,
    path: &str,
) -> ClientResult<Box<dyn std::io::Read + Send>> {
    let (http, _, _) = connect(link, cfg)?;
    http.open(&format!(
        "/api/projects/{}/file?path={}&ref={}&download=1",
        enc(&link.project),
        enc(path),
        enc(&link.line)
    ))
}

pub fn stash_update(link: &mut Link, cfg: &Path) -> ClientResult<StashRecord> {
    let id = link_id(&link.dir);
    let rec = with_fresh_link(cfg, link, "setting changes aside", |link| {
        let last = link.last_synced.clone().ok_or_else(|| {
            ClientError::Refused(
                "this folder has never been synced, so there is nothing to stash".into(),
            )
        })?;
        let (http, detail, _) = connect(link, cfg)?;
        let base = base_entries(&http, link, cfg, &id, &last)?;
        let files = scan_local(link, cfg, Some(&detail["ignore"]))?;
        let base = stash::Base {
            id: &last,
            files: &base,
        };
        stash::take(Path::new(&link.dir), cfg, &id, base, &files)
    })?;
    // The folder is moved to the node's version by the existing hard pull, which keeps anything
    // it replaces in the recovery folder too.
    down::mirror_once(link, cfg, down::Mirror::Apply, crate::client::Voice::Quiet)?;
    Ok(rec)
}

/// The user-facing choices for a reapply say "mine" for the stashed file; the engine sees the
/// folder (the node's version) as "mine", so they are swapped.
pub(super) fn flip(c: Choice) -> Choice {
    match c {
        Choice::Mine => Choice::Theirs,
        Choice::Theirs => Choice::Mine,
        Choice::Both => Choice::Both,
    }
}

/// Puts a stash back on top of the folder's current content.
pub fn reapply(
    link: &mut Link,
    cfg: &Path,
    choices: &BTreeMap<String, Choice>,
    mode: Mode,
) -> ClientResult<ApplyReport> {
    if mode == Mode::Preview {
        let _lock = lock_link_now(
            cfg,
            &link_id(&link.dir),
            "a preview of putting changes back",
        )?;
        return reapply_held(link, cfg, choices, mode);
    }
    with_fresh_link(cfg, link, "putting changes back", |link| {
        reapply_held(link, cfg, choices, mode)
    })
}

fn reapply_held(
    link: &mut Link,
    cfg: &Path,
    choices: &BTreeMap<String, Choice>,
    mode: Mode,
) -> ClientResult<ApplyReport> {
    let id = link_id(&link.dir);
    let rec = stash::load(cfg, &id)
        .ok_or_else(|| ClientError::Refused("there is no stash waiting for this folder".into()))?;
    let (http, detail, _) = connect(link, cfg)?;
    let base = base_entries(&http, link, cfg, &id, &rec.base)?;
    let local = scan_local(link, cfg, Some(&detail["ignore"]))?.hashes;
    let p = stash::plan(&rec, &base, &local);
    let flipped: BTreeMap<String, Choice> =
        choices.iter().map(|(k, v)| (k.clone(), flip(*v))).collect();
    let incoming = stash::incoming(&rec, &base);
    let (items, open) = settle(&p, &flipped, "mine", &local, &incoming, mode)?;
    let mut report = ApplyReport::preview(items.clone(), p.conflicts, open, true);
    if mode == Mode::Preview {
        return Ok(report);
    }
    let root = Path::new(&link.dir);
    let trash = root.join(TRASH_DIR).join(stamp());
    // What the folder holds now is the node's version, so that is the "base" for what is replaced.
    let current_base: Vec<Entry> = match link.last_synced.as_deref() {
        // Empty is the safe side: every replaced file is then kept in the trash first.
        Some(l) => base_entries(&http, link, cfg, &id, l).unwrap_or_else(|e| {
            log_warn!(
                "reconcile",
                "{}: could not read the last-synced version: {e}",
                link.dir
            );
            Vec::new()
        }),
        None => Vec::new(),
    };
    let src = StashSource {
        root: root.join(&rec.dir),
    };
    // Written for the page that asked (it shows the transfer while it waits), other windows and the tray.
    let progress = std::sync::Arc::new(Progress::default());
    let _mirror = super::super::progress::mirror_for(cfg, &id, "down", &progress);
    let done = apply_plan(
        &Target {
            root,
            local: &local,
            base: &current_base,
            snapshot: "stash",
            src: &src,
            trash: &trash,
            opts: &ApplyOptions::reporting_to(&progress),
        },
        &items,
    )?;
    stash::clear(cfg, &id);
    report.trash = trash.exists().then_some(trash);
    report.applied = Some(done);
    Ok(report)
}

/// Throws the stash away. The copies stay in the recovery folder; only the record goes.
pub fn discard_stash(link: &Link, cfg: &Path) {
    stash::clear(cfg, &link_id(&link.dir));
}

/// Makes the folder match the node's newest version. If the folder has changes the node has
/// never seen, they are pushed first (to their own line) unless `push_first` is false, so the
/// default loses nothing.
pub fn take_theirs(
    link: &mut Link,
    cfg: &Path,
    push_first: bool,
) -> ClientResult<down::MirrorReport> {
    if push_first {
        let before = inspect(link, cfg)?;
        if before.has_changes() {
            let original_line = link.line.clone();
            let head = before.head;
            let r =
                super::super::sync::sync_once(link, cfg, &super::super::sync::Options::default())?;
            if r.branched {
                // The push went to its own line; the folder goes on following the original.
                link.line = original_line;
                link.last_synced = head;
                super::super::links::store_one(cfg, link)?;
            }
        }
    }
    down::mirror_once(link, cfg, down::Mirror::Apply, crate::client::Voice::Quiet)
}

impl ApplyReport {
    pub fn to_json(&self) -> Value {
        serde_json::json!({
            "items": items_json(&self.items, self.here.as_ref()),
            "download_bytes": self.here.as_ref().map(|f| f.download_bytes),
            "conflicts": conflicts_json(&self.conflicts, self.swapped),
            "unresolved": self.unresolved,
            "applied": self.applied.as_ref().map(|a| serde_json::json!({
                "added": a.added, "replaced": a.replaced, "deleted": a.deleted,
                "kept": a.kept, "moved": a.moved, "bytes": a.bytes,
            })),
            "folders": { "made": self.folders.made, "removed": self.folders.removed },
            "trash": self.trash.as_ref().map(|p| p.display().to_string()),
        })
    }
}
