//! Reconciling a linked folder with its line, end to end (files-only mode).
//!
//! `inspect` is read-only: it compares the folder, the version it last matched and the node's
//! newest version, and returns a plan. `apply`, `stash_update`, `reapply` and `take_theirs`
//! change the folder, each only through the engines in `mergeapply`, `stash` and `down`, and
//! only on an explicit call. Pushing is `sync::sync_once`, unchanged.
//!
//! A small cache of the base version's file list is kept in the config directory so a folder's
//! changes can still be listed while the node is unreachable.

use super::creds;
use super::down::{self, ApplyOptions, Entry, HttpSource, TRASH_DIR};
use super::error::{ClientError, ClientResult};
use super::http::{enc, Http};
use super::links::{link_id, Link};
use super::mergeapply::{apply_plan, PlanApplied, Target};
use super::progress::Progress;
use super::reconcile::{self, Change, Choice, Conflict, Plan, PlanItem};
use super::resume;
use super::scan;
use super::stash::{self, StashRecord, StashSource};
use super::status::FolderState;
use super::sync::{connect, lock_link};
use crate::ingest::IgnoreRules;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

// ---------------------------------------------------------------------------------------------
// The base cache

#[derive(Serialize, Deserialize)]
struct BaseCache {
    snapshot: String,
    entries: Vec<Entry>,
}

fn cache_name(id: &str) -> String {
    format!("base-{id}.json")
}

/// The cached file list of `snapshot`, if that is the version cached.
pub fn load_base_cache(cfg: &Path, id: &str, snapshot: &str) -> Option<Vec<Entry>> {
    let text = fs::read_to_string(cfg.join(cache_name(id))).ok()?;
    let c: BaseCache = serde_json::from_str(&text).ok()?;
    (c.snapshot == snapshot).then_some(c.entries)
}

pub fn save_base_cache(cfg: &Path, id: &str, snapshot: &str, entries: &[Entry]) {
    let c = BaseCache {
        snapshot: snapshot.to_owned(),
        entries: entries.to_vec(),
    };
    if let Ok(text) = serde_json::to_string(&c) {
        let _ = creds::write_private(cfg, &cache_name(id), &text);
    }
}

// ---------------------------------------------------------------------------------------------
// Inspecting

#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct VersionInfo {
    pub id: String,
    pub message: String,
    pub author: String,
    pub timestamp: u64,
}

#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct StashInfo {
    pub base: String,
    pub taken_at: u64,
    pub files: usize,
    pub removed: usize,
}

impl From<&StashRecord> for StashInfo {
    fn from(r: &StashRecord) -> Self {
        StashInfo {
            base: r.base.clone(),
            taken_at: r.taken_at,
            files: r.files.len(),
            removed: r.removed.len(),
        }
    }
}

#[derive(Debug)]
pub struct Inspect {
    pub state: FolderState,
    /// The version the folder last matched.
    pub base: Option<String>,
    /// The line's newest version on the node.
    pub head: Option<String>,
    /// What changed in the folder since the base.
    pub mine: Vec<Change>,
    /// What bringing in the node's newer version would do. `None` unless the line moved.
    pub plan: Option<Plan>,
    /// The node's versions after the base, newest first.
    pub theirs: Vec<VersionInfo>,
    pub detail: Option<String>,
    pub stash: Option<StashInfo>,
    /// Another line whose history includes this folder's line: it was merged there.
    pub merged_into: Option<String>,
}

impl Inspect {
    fn bare(state: FolderState) -> Self {
        Inspect {
            state,
            base: None,
            head: None,
            mine: Vec::new(),
            plan: None,
            theirs: Vec::new(),
            detail: None,
            stash: None,
            merged_into: None,
        }
    }
}

fn line_exists(detail: &Value, line: &str) -> bool {
    detail["lines"]
        .as_array()
        .is_some_and(|a| a.iter().any(|l| l["name"].as_str() == Some(line)))
}

fn line_merged_into(detail: &Value, line: &str) -> Option<String> {
    detail["lines"].as_array().and_then(|a| {
        a.iter()
            .find(|l| l["name"].as_str() == Some(line))
            .and_then(|l| l["merged_into"].as_str().map(str::to_owned))
    })
}

fn line_head(detail: &Value, line: &str) -> Option<String> {
    detail["lines"].as_array().and_then(|a| {
        a.iter()
            .find(|l| l["name"].as_str() == Some(line))
            .and_then(|l| l["head"].as_str().map(str::to_owned))
    })
}

/// Hashes the folder (using and updating the hash cache). The project's ignore rules decide
/// what is not part of it.
fn scan_local(link: &Link, cfg: &Path, ignore: Option<&Value>) -> ClientResult<scan::LocalFiles> {
    let rules = match ignore.and_then(Value::as_array) {
        Some(a) => IgnoreRules::new(a.iter().filter_map(|v| v.as_str().map(str::to_owned))),
        None => IgnoreRules::default(),
    };
    let id = link_id(&link.dir);
    let started = SystemTime::now();
    let sc = scan::scan(Path::new(&link.dir), &rules)?;
    let mut cache = scan::load_cache(cfg, &id);
    let hashed = scan::hash_files(&sc.files, &mut cache, started, |_, _| {})?;
    let _ = scan::save_cache(cfg, &id, &cache);
    let meta = sc
        .files
        .iter()
        .map(|f| {
            let m = scan::FileMeta {
                size: f.size,
                executable: is_executable(&f.abs),
            };
            (f.rel.clone(), m)
        })
        .collect();
    let hashes = hashed.into_iter().map(|h| (h.rel, h.hash)).collect();
    Ok(scan::LocalFiles { hashes, meta })
}

#[cfg(unix)]
fn is_executable(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    fs::metadata(p).is_ok_and(|m| m.permissions().mode() & 0o111 != 0)
}
#[cfg(not(unix))]
fn is_executable(_p: &Path) -> bool {
    false
}

fn versions_since(http: &Http, link: &Link, base: &str) -> Vec<VersionInfo> {
    let url = format!(
        "/api/projects/{}/log?line={}",
        enc(&link.project),
        enc(&link.line)
    );
    let Ok(r) = http.get(&url) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for s in r.body["snapshots"].as_array().into_iter().flatten() {
        let id = s["id"].as_str().unwrap_or("");
        if id == base {
            break;
        }
        out.push(VersionInfo {
            id: id.to_owned(),
            message: s["message"].as_str().unwrap_or("").to_owned(),
            author: s["author"].as_str().unwrap_or("").to_owned(),
            timestamp: s["timestamp"].as_u64().unwrap_or(0),
        });
    }
    out
}

fn base_entries(
    http: &Http,
    link: &Link,
    cfg: &Path,
    id: &str,
    last: &str,
) -> ClientResult<Vec<Entry>> {
    if let Some(e) = load_base_cache(cfg, id, last) {
        return Ok(e);
    }
    let e = down::fetch_manifest(http, &link.project, last)?;
    save_base_cache(cfg, id, last, &e);
    Ok(e)
}

/// Compares the folder with the node. Changes nothing but the config directory's caches.
pub fn inspect(link: &Link, cfg: &Path) -> ClientResult<Inspect> {
    let id = link_id(&link.dir);
    let stash = stash::load(cfg, &id).map(|r| StashInfo::from(&r));
    let finish = |mut i: Inspect| {
        i.stash = stash.clone();
        Ok(i)
    };
    if !Path::new(&link.dir).is_dir() {
        return finish(Inspect::bare(FolderState::FolderMissing));
    }
    let Some(last) = link.last_synced.clone() else {
        return finish(Inspect::bare(FolderState::NeverSynced));
    };

    let (http, detail) = match connect(link, cfg) {
        Ok((h, d, _)) => (h, d),
        Err(e) if e.is_unreachable() => {
            // Offline: the cached base still tells what changed here.
            let mut i = Inspect::bare(FolderState::Offline);
            i.base = Some(last.clone());
            i.detail = Some(e.to_string());
            if let Some(base) = load_base_cache(cfg, &id, &last) {
                let local = scan_local(link, cfg, None)?.hashes;
                i.mine = reconcile::changes_since(&base, &local);
            }
            return finish(i);
        }
        Err(e) => {
            let mut i = Inspect::bare(FolderState::Error);
            i.detail = Some(e.to_string());
            return finish(i);
        }
    };

    let head = line_head(&detail, &link.line);
    let merged_into = line_merged_into(&detail, &link.line);
    let base = base_entries(&http, link, cfg, &id, &last)?;
    let local = scan_local(link, cfg, Some(&detail["ignore"]))?.hashes;
    let mine = reconcile::changes_since(&base, &local);
    if !line_exists(&detail, &link.line) {
        // The line was deleted on the node. Nothing here changes; the person chooses what next.
        let mut out = Inspect::bare(FolderState::LineGone);
        out.base = Some(last.clone());
        out.mine = mine;
        return finish(out);
    }
    let moved = head.as_deref().is_some_and(|h| h != last);
    let state = match (moved, !mine.is_empty()) {
        (false, false) => FolderState::Synced,
        (false, true) => FolderState::Pending,
        (true, false) => FolderState::Behind,
        (true, true) => FolderState::Diverged,
    };
    let mut out = Inspect::bare(state);
    out.merged_into = merged_into;
    out.base = Some(last.clone());
    out.head = head.clone();
    out.mine = mine;
    if let (true, Some(h)) = (moved, head.as_deref()) {
        let theirs = down::fetch_manifest(&http, &link.project, h)?;
        out.plan = Some(reconcile::plan(&base, &theirs, &local));
        out.theirs = versions_since(&http, link, &last);
    }
    finish(out)
}

// ---------------------------------------------------------------------------------------------
// Applying

#[derive(Debug)]
pub struct ApplyReport {
    /// Everything that was (or, for a preview, would be) done.
    pub items: Vec<PlanItem>,
    pub conflicts: Vec<Conflict>,
    /// Conflicts still waiting for a choice. Only a preview can have any: applying needs every
    /// one settled.
    pub unresolved: Vec<String>,
    /// True when putting a stash back, where the folder's side is the node's version.
    pub swapped: bool,
    /// `None` for a preview.
    pub applied: Option<PlanApplied>,
    pub trash: Option<PathBuf>,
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
        }
    }
}

fn stamp() -> String {
    down::utc_stamp(super::now_secs())
}

fn unresolved(e: reconcile::PlanError) -> ClientError {
    ClientError::Invalid(e.to_string())
}

/// Settles the conflicts in `p` with `choices`. A preview (`yes` false) may leave some open and
/// then reports them; applying needs every one decided.
fn settle(
    p: &Plan,
    choices: &BTreeMap<String, Choice>,
    label: &str,
    local: &BTreeMap<String, String>,
    incoming: &[Entry],
    yes: bool,
) -> ClientResult<(Vec<PlanItem>, Vec<String>)> {
    match reconcile::resolve(p, choices, label, local, incoming) {
        Ok(items) => Ok((items, Vec::new())),
        Err(reconcile::PlanError::Unresolved(open)) if !yes => Ok((p.apply.clone(), open)),
        Err(e) => Err(unresolved(e)),
    }
}

/// Brings the node's newer version into the folder without losing local changes. Every conflict
/// needs a choice. Without `yes` it only reports the plan. The folder then counts as being at
/// the node's version, so what remains different is exactly what was kept of this folder's own
/// work, ready to push.
pub fn apply(
    link: &mut Link,
    cfg: &Path,
    choices: &BTreeMap<String, Choice>,
    label: &str,
    yes: bool,
) -> ClientResult<ApplyReport> {
    apply_with(link, cfg, choices, label, yes, None)
}

/// [`apply`], telling `progress` how far it has got.
pub fn apply_with(
    link: &mut Link,
    cfg: &Path,
    choices: &BTreeMap<String, Choice>,
    label: &str,
    yes: bool,
    progress: Option<std::sync::Arc<Progress>>,
) -> ClientResult<ApplyReport> {
    let id = link_id(&link.dir);
    let _lock = lock_link(cfg, &id)?;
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
    let theirs = down::fetch_manifest(&http, &link.project, &head)?;
    let local = scan_local(link, cfg, Some(&detail["ignore"]))?.hashes;
    let p = reconcile::plan(&base, &theirs, &local);
    let (items, open) = settle(&p, choices, label, &local, &theirs, yes)?;
    let mut report = ApplyReport::preview(items.clone(), p.conflicts.clone(), open, false);
    if !yes {
        return Ok(report);
    }
    let root = Path::new(&link.dir);
    let trash = root.join(TRASH_DIR).join(stamp());
    let src = HttpSource {
        http: &http,
        project: &link.project,
    };
    let progress = progress.unwrap_or_default();
    let op = resume::Op::Apply {
        choices: choices.clone(),
        label: label.to_owned(),
    };
    let done = resume::track(cfg, &id, op, &progress, || {
        apply_plan(
            &Target {
                root,
                local: &local,
                base: &base,
                snapshot: &head,
                src: &src,
                trash: &trash,
                opts: &ApplyOptions {
                    progress: Some(std::sync::Arc::clone(&progress)),
                    ..ApplyOptions::default()
                },
            },
            &items,
        )
        .map_err(ClientError::from)
    })?;
    save_base_cache(cfg, &id, &head, &theirs);
    link.last_synced = Some(head);
    link.last_synced_at = Some(super::now_secs());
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

/// Sets this folder's changes aside and brings it to the node's newest version.
pub fn stash_update(link: &mut Link, cfg: &Path) -> ClientResult<StashRecord> {
    let id = link_id(&link.dir);
    let rec = {
        let _lock = lock_link(cfg, &id)?;
        let last = link.last_synced.clone().ok_or_else(|| {
            ClientError::Refused(
                "this folder has never been synced, so there is nothing to stash".into(),
            )
        })?;
        let (http, detail, _) = connect(link, cfg)?;
        let base = base_entries(&http, link, cfg, &id, &last)?;
        let files = scan_local(link, cfg, Some(&detail["ignore"]))?;
        stash::take(
            Path::new(&link.dir),
            cfg,
            &id,
            &last,
            &base,
            &files,
            &stamp(),
        )?
    };
    // The folder is moved to the node's version by the existing hard pull, which keeps anything
    // it replaces in the recovery folder too.
    down::mirror_once(link, cfg, true, true)?;
    Ok(rec)
}

/// The user-facing choices for a reapply say "mine" for the stashed file; the engine sees the
/// folder (the node's version) as "mine", so they are swapped.
fn flip(c: Choice) -> Choice {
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
    yes: bool,
) -> ClientResult<ApplyReport> {
    let id = link_id(&link.dir);
    let _lock = lock_link(cfg, &id)?;
    let rec = stash::load(cfg, &id)
        .ok_or_else(|| ClientError::Refused("there is no stash waiting for this folder".into()))?;
    let (http, detail, _) = connect(link, cfg)?;
    let base = base_entries(&http, link, cfg, &id, &rec.base)?;
    let local = scan_local(link, cfg, Some(&detail["ignore"]))?.hashes;
    let p = stash::plan(&rec, &base, &local);
    let flipped: BTreeMap<String, Choice> =
        choices.iter().map(|(k, v)| (k.clone(), flip(*v))).collect();
    let incoming = stash::incoming(&rec, &base);
    let (items, open) = settle(&p, &flipped, "mine", &local, &incoming, yes)?;
    let mut report = ApplyReport::preview(items.clone(), p.conflicts.clone(), open, true);
    if !yes {
        return Ok(report);
    }
    let root = Path::new(&link.dir);
    let trash = root.join(TRASH_DIR).join(stamp());
    // What the folder holds now is the node's version, so that is the "base" for what is replaced.
    let current_base: Vec<Entry> = match link.last_synced.as_deref() {
        Some(l) => base_entries(&http, link, cfg, &id, l).unwrap_or_default(),
        None => Vec::new(),
    };
    let src = StashSource {
        root: root.join(&rec.dir),
    };
    let done = apply_plan(
        &Target {
            root,
            local: &local,
            base: &current_base,
            snapshot: "stash",
            src: &src,
            trash: &trash,
            opts: &ApplyOptions::default(),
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
        if !before.mine.is_empty() {
            let original_line = link.line.clone();
            let head = before.head.clone();
            let r = super::sync::sync_once(link, cfg, &super::sync::Options::default())?;
            if r.branched {
                // The push went to its own line; the folder goes on following the original.
                link.line = original_line;
                link.last_synced = head;
            }
        }
    }
    down::mirror_once(link, cfg, true, true)
}

/// The per-folder files kept in the config directory, named by the folder's id: the hash cache,
/// the base version's file list, a waiting stash, and an unfinished download's journal.
fn state_files(id: &str) -> [String; 6] {
    [
        scan::cache_name(id),
        cache_name(id),
        stash::record_name(id),
        down::journal_name(id),
        resume::record_name(id),
        resume::upload_name(id),
    ]
}

/// Forgets a folder's saved state (it is no longer followed). The folder itself is not touched.
pub fn forget(cfg: &Path, link: &Link) {
    for name in state_files(&link_id(&link.dir)) {
        let _ = fs::remove_file(cfg.join(name));
    }
}

/// Carries a folder's saved state over to its new id after the folder moved.
fn move_state(cfg: &Path, from: &str, to: &str) {
    for (old, new) in state_files(from).into_iter().zip(state_files(to)) {
        let _ = fs::rename(cfg.join(old), cfg.join(new));
    }
}

/// Points a followed folder that was moved at its new place. The folder must exist and hold files:
/// an empty one would look like every file had been deleted, so starting over is "stop
/// following" and bringing the project in again.
/// Makes a folder follow another line of its project, keeping the version it last matched. Because
/// that version is in both lines' history (the old line was merged into the new one, or both grew
/// from it), the usual three-way rules then apply: nothing is lost, and what differs is shown
/// before any file changes. Changes no file.
pub fn follow_line(cfg: &Path, dir: &str, line: &str) -> ClientResult<Link> {
    use super::links;
    let all = links::load(cfg)?;
    let link = all
        .links
        .iter()
        .find(|l| l.dir == dir)
        .cloned()
        .ok_or_else(|| ClientError::Invalid(format!("{dir} is not a followed folder")))?;
    let (_, detail, _) = connect(&link, cfg)?;
    if !line_exists(&detail, line) {
        return Err(ClientError::Refused(format!(
            "the project has no line {line:?} on the node"
        )));
    }
    links::update(cfg, |all| {
        let l = all
            .links
            .iter_mut()
            .find(|l| l.dir == dir)
            .ok_or_else(|| ClientError::Invalid(format!("{dir} is not a followed folder")))?;
        l.line = line.to_owned();
        Ok(l.clone())
    })
}

/// Asks the node to bring back this folder's deleted line (allowed for 14 days).
pub fn restore_deleted_line(cfg: &Path, dir: &str) -> ClientResult<()> {
    use super::links;
    let all = links::load(cfg)?;
    let link = all
        .links
        .iter()
        .find(|l| l.dir == dir)
        .cloned()
        .ok_or_else(|| ClientError::Invalid(format!("{dir} is not a followed folder")))?;
    let (http, _, _) = connect(&link, cfg)?;
    let r = http.post_json(
        &format!("/api/projects/{}/restore-line", enc(&link.project)),
        &serde_json::json!({ "line": link.line }),
    )?;
    if r.ok() {
        Ok(())
    } else {
        Err(r.error())
    }
}

pub fn relink(cfg: &Path, old_dir: &str, new_dir: &Path) -> ClientResult<Link> {
    use super::links;
    let new = crate::platform::canonicalize(new_dir)
        .map_err(|e| ClientError::local(format!("cannot use {}", new_dir.display()), e))?;
    if !new.is_dir() {
        return Err(ClientError::Invalid(format!(
            "{} is not a folder",
            new.display()
        )));
    }
    let holds_files = fs::read_dir(&new)
        .map_err(|e| ClientError::local(format!("cannot read {}", new.display()), e))?
        .flatten()
        .any(|e| e.file_name() != TRASH_DIR);
    if !holds_files {
        return Err(ClientError::Refused(format!(
            "{} is empty, so it would look as if every file had been deleted. Choose the folder that \
             holds the files, or stop following and bring the project in again to start over.",
            new.display()
        )));
    }
    let new_str = new
        .to_str()
        .ok_or_else(|| ClientError::Invalid("the folder's path is not valid UTF-8".into()))?
        .to_owned();
    let relinked = links::update(cfg, |all| {
        all.relink(old_dir, &new_str)?;
        all.links
            .iter()
            .find(|l| l.dir == new_str)
            .cloned()
            .ok_or_else(|| ClientError::Local("the link was lost while saving".into()))
    })?;
    move_state(cfg, &link_id(old_dir), &link_id(&new_str));
    Ok(relinked)
}

/// What a folder that is not followed yet has against a line on the node. Read-only.
pub struct NewComparison {
    /// The line's newest version on the node.
    pub head: String,
    pub theirs: Vec<Entry>,
    /// This folder's files: path to hash. Empty when the folder does not exist yet.
    pub local: BTreeMap<String, String>,
}

/// Compares a folder with a line on the node before following it. Changes nothing.
pub fn compare_new(
    cfg: &Path,
    server: &str,
    project: &str,
    dir: &Path,
    line: &str,
) -> ClientResult<NewComparison> {
    let server_url = super::parse_server_url(server)?;
    let link = Link {
        dir: dir.to_string_lossy().into_owned(),
        server: server_url.base,
        project: project.to_owned(),
        line: line.to_owned(),
        last_synced: None,
        last_synced_at: None,
    };
    let (http, detail, _) = connect(&link, cfg)?;
    let head = line_head(&detail, line)
        .ok_or_else(|| ClientError::Refused(format!("the line {line:?} has no versions yet")))?;
    let theirs = down::fetch_manifest(&http, project, &head)?;
    let local = if dir.is_dir() {
        scan_local(&link, cfg, Some(&detail["ignore"]))?.hashes
    } else {
        BTreeMap::new()
    };
    Ok(NewComparison {
        head,
        theirs,
        local,
    })
}

/// Brings the node's line into a folder that already has files, judged against nothing: files
/// the node has and this folder lacks come in, identical files are simply matched, files only
/// here stay as this folder's own work (ready to push), and files that differ need a choice in
/// `choices`. Afterwards the folder counts as being at the node's version. `progress` is told
/// what the transfer will move, so a page can show a bar instead of "preparing…".
pub fn adopt(
    link: &mut Link,
    cfg: &Path,
    choices: &BTreeMap<String, Choice>,
    progress: Option<std::sync::Arc<Progress>>,
) -> ClientResult<()> {
    let id = link_id(&link.dir);
    let _lock = lock_link(cfg, &id)?;
    let progress = progress.unwrap_or_default();
    let _mirror = super::progress::mirror(
        super::progress::mirror_path(cfg, &id),
        "down",
        std::sync::Arc::clone(&progress),
    );
    let (http, detail, _) = connect(link, cfg)?;
    let head = line_head(&detail, &link.line).ok_or_else(|| {
        ClientError::Refused(format!("the line {:?} has no versions yet", link.line))
    })?;
    let theirs = down::fetch_manifest(&http, &link.project, &head)?;
    let local = scan_local(link, cfg, Some(&detail["ignore"]))?.hashes;
    let p = reconcile::plan(&[], &theirs, &local);
    let (items, _open) = settle(&p, choices, "node", &local, &theirs, true)?;
    let root = Path::new(&link.dir);
    let trash = root.join(TRASH_DIR).join(stamp());
    let src = HttpSource {
        http: &http,
        project: &link.project,
    };
    let op = resume::Op::Adopt {
        choices: choices.clone(),
    };
    resume::track(cfg, &id, op, &progress, || {
        apply_plan(
            &Target {
                root,
                local: &local,
                base: &[],
                snapshot: &head,
                src: &src,
                trash: &trash,
                opts: &ApplyOptions {
                    progress: Some(std::sync::Arc::clone(&progress)),
                    ..ApplyOptions::default()
                },
            },
            &items,
        )
        .map_err(ClientError::from)
    })?;
    save_base_cache(cfg, &id, &head, &theirs);
    link.last_synced = Some(head);
    link.last_synced_at = Some(super::now_secs());
    Ok(())
}

/// Starts following a project on the node in a folder, then brings it in. An empty or new folder
/// is simply downloaded. A folder with files is reconciled with `choices` (see `compare_new`).
pub fn follow(
    cfg: &Path,
    server: &str,
    project: &str,
    dir: &Path,
    line: &str,
    choices: &BTreeMap<String, Choice>,
    progress: Option<std::sync::Arc<Progress>>,
) -> ClientResult<Link> {
    use super::links;
    let server_url = super::parse_server_url(server)?;
    let folder = if dir.exists() {
        crate::platform::canonicalize(dir)
            .map_err(|e| ClientError::local(format!("cannot use {}", dir.display()), e))?
    } else {
        fs::create_dir_all(dir)
            .map_err(|e| ClientError::local(format!("cannot create {}", dir.display()), e))?;
        crate::platform::canonicalize(dir)
            .map_err(|e| ClientError::local(format!("cannot use {}", dir.display()), e))?
    };
    let nonempty = fs::read_dir(&folder)
        .map_err(|e| ClientError::local(format!("cannot read {}", folder.display()), e))?
        .next()
        .is_some();
    let folder_str = folder
        .to_str()
        .ok_or_else(|| ClientError::Invalid("the folder's path is not valid UTF-8".into()))?
        .to_owned();
    let mut link = Link {
        dir: folder_str,
        server: server_url.base,
        project: project.to_owned(),
        line: line.to_owned(),
        last_synced: None,
        last_synced_at: None,
    };
    links::update(cfg, |all| all.add(link.clone()))?;
    let done = if nonempty {
        adopt(&mut link, cfg, choices, progress)
    } else {
        down::pull_with(&mut link, cfg, true, progress).map(|_| ())
    };
    match done {
        Ok(_) => {
            links::store_one(cfg, &link)?;
            Ok(link)
        }
        Err(e) => {
            // A transfer that was cut off keeps its link, so the folder shows what it has and can
            // carry on. Anything else leaves no half-made link behind.
            if resume::load(cfg, &link_id(&link.dir)).is_none() {
                let _ = links::update(cfg, |all| {
                    all.links.retain(|l| l.dir != link.dir);
                    Ok(())
                });
            }
            Err(e)
        }
    }
}

// ---------------------------------------------------------------------------------------------
// JSON views (the CLI's `--json` and the local web API share these)

fn op_name(o: reconcile::Op) -> &'static str {
    match o {
        reconcile::Op::Add => "add",
        reconcile::Op::Replace => "replace",
        reconcile::Op::Delete => "delete",
    }
}

fn change_name(k: reconcile::ChangeKind) -> &'static str {
    match k {
        reconcile::ChangeKind::Added => "added",
        reconcile::ChangeKind::Modified => "modified",
        reconcile::ChangeKind::Deleted => "deleted",
    }
}

fn conflict_name(k: reconcile::ConflictKind) -> &'static str {
    match k {
        reconcile::ConflictKind::BothModified => "both_modified",
        reconcile::ConflictKind::BothAdded => "both_added",
        reconcile::ConflictKind::TheirsDeleted => "theirs_deleted",
        reconcile::ConflictKind::MineDeleted => "mine_deleted",
    }
}

fn changes_json(c: &[Change]) -> Value {
    c.iter()
        .map(|c| serde_json::json!({ "path": c.path, "kind": change_name(c.kind) }))
        .collect()
}

fn items_json(items: &[PlanItem]) -> Value {
    items
        .iter()
        .map(|i| {
            serde_json::json!({
                "path": i.path,
                "op": op_name(i.op),
                "size": i.source.as_ref().map(|s| s.size),
            })
        })
        .collect()
}

/// Conflicts as the person sees them. When a stash is being put back the engine's sides are the
/// other way round (the folder holds the node's version), so `swapped` turns them over.
fn conflicts_json(c: &[Conflict], swapped: bool) -> Value {
    use reconcile::ConflictKind as K;
    c.iter()
        .map(|c| {
            let kind = match (c.kind, swapped) {
                (K::TheirsDeleted, true) => K::MineDeleted,
                (K::MineDeleted, true) => K::TheirsDeleted,
                (k, _) => k,
            };
            serde_json::json!({ "path": c.path, "kind": conflict_name(kind) })
        })
        .collect()
}

impl Inspect {
    pub fn to_json(&self) -> Value {
        serde_json::json!({
            "state": self.state,
            "base": self.base,
            "head": self.head,
            "detail": self.detail,
            "mine": changes_json(&self.mine),
            "theirs": self.theirs,
            "stash": self.stash,
            "merged_into": self.merged_into,
            "plan": self.plan.as_ref().map(|p| serde_json::json!({
                "apply": items_json(&p.apply),
                "conflicts": conflicts_json(&p.conflicts, false),
                "mine_only": changes_json(&p.mine_only),
            })),
        })
    }
}

impl ApplyReport {
    pub fn to_json(&self) -> Value {
        serde_json::json!({
            "items": items_json(&self.items),
            "conflicts": conflicts_json(&self.conflicts, self.swapped),
            "unresolved": self.unresolved,
            "applied": self.applied.as_ref().map(|a| serde_json::json!({
                "added": a.added, "replaced": a.replaced, "deleted": a.deleted,
                "kept": a.kept, "bytes": a.bytes,
            })),
            "trash": self.trash.as_ref().map(|p| p.display().to_string()),
        })
    }
}

/// Parses `path=mine|theirs|both`.
pub fn parse_choice(s: &str) -> Result<(String, Choice), String> {
    let (path, what) = s
        .rsplit_once('=')
        .ok_or_else(|| format!("{s:?}: use path=mine, path=theirs or path=both"))?;
    let choice = match what {
        "mine" => Choice::Mine,
        "theirs" => Choice::Theirs,
        "both" => Choice::Both,
        other => return Err(format!("{other:?} is not mine, theirs or both")),
    };
    Ok((path.to_owned(), choice))
}

/// What `stemma reconcile` should do with the folder.
pub enum Action {
    /// Only look: what changed here, what the node has, and the plan.
    Inspect,
    /// Bring the node's newer version in (a preview unless `yes`).
    Apply,
    /// Set this folder's changes aside and bring it to the node's newest version.
    Stash,
    /// Put a stash back (a preview unless `yes`).
    Reapply,
    DiscardStash,
    /// Make the folder match the node, pushing local changes first unless told not to.
    TakeTheirs {
        push_first: bool,
    },
}

pub struct CliRequest {
    pub target: String,
    pub action: Action,
    pub yes: bool,
    /// Name for the node's file kept beside mine ("both").
    pub label: String,
    /// `path=mine|theirs|both`, one per conflict.
    pub choices: Vec<String>,
}

fn parse_choices(raw: &[String]) -> Result<BTreeMap<String, Choice>, String> {
    raw.iter().map(|c| parse_choice(c)).collect()
}

/// Runs the requested action on the one link `target` names and returns what to print.
fn run_action(
    req: &CliRequest,
    link: &mut Link,
    cfg: &Path,
) -> Result<Value, Box<dyn std::error::Error>> {
    let choices = parse_choices(&req.choices)?;
    Ok(match req.action {
        Action::Inspect => inspect(link, cfg)?.to_json(),
        Action::Apply => apply(link, cfg, &choices, &req.label, req.yes)?.to_json(),
        Action::Reapply => reapply(link, cfg, &choices, req.yes)?.to_json(),
        Action::Stash => {
            let rec = stash_update(link, cfg)?;
            serde_json::json!({ "stashed": rec.files.len() + rec.removed.len(), "dir": rec.dir })
        }
        Action::DiscardStash => {
            discard_stash(link, cfg);
            serde_json::json!({ "discarded": true })
        }
        Action::TakeTheirs { push_first } => {
            if !req.yes {
                return Err(
                    "taking theirs replaces this folder's contents; add --yes to do it".into(),
                );
            }
            let r = take_theirs(link, cfg, push_first)?;
            serde_json::json!({ "snapshot": r.snapshot, "kept": r.trash.map(|p| p.display().to_string()) })
        }
    })
}

/// `stemma reconcile`: prints the result as JSON.
pub fn cli(req: CliRequest, cfg: &Path) -> Result<(), Box<dyn std::error::Error>> {
    use super::links;
    let mut all = links::load(cfg)?;
    let hits = all.select(&req.target);
    let [i] = hits[..] else {
        return Err(format!(
            "{:?} matches {} linked folders; give a folder path (see: stemma links)",
            req.target,
            hits.len()
        )
        .into());
    };
    let out = run_action(&req, &mut all.links[i], cfg)?;
    links::store_one(cfg, &all.links[i])?;
    println!("{}", serde_json::to_string_pretty(&out)?);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::links;

    #[test]
    fn base_cache_round_trips_and_only_answers_for_its_own_version() {
        let cfg = tempfile::tempdir().unwrap();
        let e = vec![Entry {
            path: "a".into(),
            size: 1,
            hash: "h".into(),
            executable: false,
        }];
        save_base_cache(cfg.path(), "id", "v1", &e);
        assert_eq!(load_base_cache(cfg.path(), "id", "v1"), Some(e));
        assert_eq!(load_base_cache(cfg.path(), "id", "v2"), None);
        assert_eq!(load_base_cache(cfg.path(), "other", "v1"), None);
    }

    fn link_at(dir: &str) -> Link {
        Link {
            dir: dir.into(),
            server: "http://127.0.0.1:1".into(),
            project: "p".into(),
            line: "main".into(),
            last_synced: Some("v1".into()),
            last_synced_at: None,
        }
    }

    #[test]
    fn a_moved_folders_saved_state_follows_it_and_forgetting_removes_it() {
        let cfg = tempfile::tempdir().unwrap();
        let (old, new) = (link_id("/old/place"), link_id("/new/place"));
        fs::create_dir_all(cfg.path().join("transfers")).unwrap();
        for name in state_files(&old) {
            fs::write(cfg.path().join(name), "x").unwrap();
        }
        move_state(cfg.path(), &old, &new);
        for (o, n) in state_files(&old).iter().zip(state_files(&new)) {
            assert!(!cfg.path().join(o).exists(), "{o} should have moved");
            assert!(cfg.path().join(n).exists());
        }
        forget(cfg.path(), &link_at("/new/place"));
        assert!(state_files(&new)
            .iter()
            .all(|n| !cfg.path().join(n).exists()));
    }

    #[test]
    fn relinking_needs_a_folder_that_holds_files() {
        let cfg = tempfile::tempdir().unwrap();
        links::save(
            cfg.path(),
            &links::Links {
                links: vec![link_at("/gone")],
            },
        )
        .unwrap();
        let empty = tempfile::tempdir().unwrap();
        let e = relink(cfg.path(), "/gone", empty.path()).unwrap_err();
        assert!(
            matches!(e, ClientError::Refused(_)) && e.to_string().contains("empty"),
            "{e}"
        );
        // Only the recovery folder inside is still "empty".
        fs::create_dir_all(empty.path().join(TRASH_DIR)).unwrap();
        assert!(relink(cfg.path(), "/gone", empty.path()).is_err());
        let missing = relink(cfg.path(), "/gone", Path::new("/definitely/not/here")).unwrap_err();
        assert!(matches!(missing, ClientError::Local(_)), "{missing}");

        let moved = tempfile::tempdir().unwrap();
        fs::write(moved.path().join("song.als"), "x").unwrap();
        let l = relink(cfg.path(), "/gone", moved.path()).unwrap();
        assert_eq!(l.last_synced.as_deref(), Some("v1"));
        assert_eq!(links::load(cfg.path()).unwrap().links[0].dir, l.dir);
    }

    #[test]
    fn flip_swaps_mine_and_theirs_only() {
        assert_eq!(flip(Choice::Mine), Choice::Theirs);
        assert_eq!(flip(Choice::Theirs), Choice::Mine);
        assert_eq!(flip(Choice::Both), Choice::Both);
    }

    #[test]
    fn a_missing_folder_and_a_never_synced_link_need_no_network() {
        let cfg = tempfile::tempdir().unwrap();
        let mut link = Link {
            dir: "/definitely/not/here".into(),
            server: "http://127.0.0.1:1".into(),
            project: "p".into(),
            line: "main".into(),
            last_synced: Some("v1".into()),
            last_synced_at: None,
        };
        assert_eq!(
            inspect(&link, cfg.path()).unwrap().state,
            FolderState::FolderMissing
        );
        let here = tempfile::tempdir().unwrap();
        link.dir = here.path().to_string_lossy().into_owned();
        link.last_synced = None;
        assert_eq!(
            inspect(&link, cfg.path()).unwrap().state,
            FolderState::NeverSynced
        );
    }
}
