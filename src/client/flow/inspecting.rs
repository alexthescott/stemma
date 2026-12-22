use super::super::creds;
use super::super::down::{self, line_head, Entry};
use super::super::error::ClientResult;
use super::super::http::{enc, Http};
use super::super::links::{link_id, Link};
use super::super::reconcile::{self, Change, Plan};
use super::super::scan;
use super::super::stash::{self, StashRecord};
use super::super::status::FolderState;
use super::super::sync::connect;
use super::report::{changes_json, conflicts_json, items_json};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

#[derive(Serialize, Deserialize)]
struct BaseCache {
    snapshot: String,
    entries: Vec<Entry>,
    /// The version's empty folders; `None` in a cache written before folders were synced.
    #[serde(default)]
    dirs: Option<Vec<String>>,
}

pub(super) fn cache_name(id: &str) -> String {
    format!("base-{id}.json")
}

/// The cached file list of `snapshot`, if that is the version cached.
pub fn load_base_cache(cfg: &Path, id: &str, snapshot: &str) -> Option<Vec<Entry>> {
    let text = fs::read_to_string(cfg.join(cache_name(id))).ok()?;
    let c: BaseCache = serde_json::from_str(&text).ok()?;
    (c.snapshot == snapshot).then_some(c.entries)
}

pub fn save_base_cache_with(
    cfg: &Path,
    id: &str,
    snapshot: &str,
    entries: &[Entry],
    dirs: Option<&[String]>,
) {
    let c = BaseCache {
        snapshot: snapshot.to_owned(),
        entries: entries.to_vec(),
        dirs: dirs.map(<[String]>::to_vec),
    };
    if let Ok(text) = serde_json::to_string(&c) {
        if let Err(e) = creds::write_private(cfg, &cache_name(id), &text) {
            log_warn_once!("sync", "could not save the base cache ({e})");
        }
    }
}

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
    /// Empty folders the folder gained and lost since the base.
    pub folders_added: Vec<String>,
    pub folders_removed: Vec<String>,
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
    /// Whether the folder differs from its base: files, or empty folders.
    pub fn has_changes(&self) -> bool {
        !(self.mine.is_empty() && self.folders_added.is_empty() && self.folders_removed.is_empty())
    }

    fn bare(state: FolderState) -> Self {
        Inspect {
            state,
            base: None,
            head: None,
            mine: Vec::new(),
            folders_added: Vec::new(),
            folders_removed: Vec::new(),
            plan: None,
            theirs: Vec::new(),
            detail: None,
            stash: None,
            merged_into: None,
        }
    }
}

pub(super) fn line_exists(detail: &Value, line: &str) -> bool {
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

/// Hashes the folder (using and updating the hash cache). The project's ignore rules decide
/// what is not part of it.
pub(super) fn scan_local(
    link: &Link,
    cfg: &Path,
    ignore: Option<&Value>,
) -> ClientResult<scan::LocalFiles> {
    let rules = scan::project_rules(ignore);
    let (sc, hashes) = scan::scan_and_hash(Path::new(&link.dir), &rules, cfg, &link_id(&link.dir))?;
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
    Ok(scan::LocalFiles {
        hashes,
        meta,
        dirs: sc.dirs,
    })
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

pub(super) fn base_entries(
    http: &Http,
    link: &Link,
    cfg: &Path,
    id: &str,
    last: &str,
) -> ClientResult<Vec<Entry>> {
    if let Some(e) = load_base_cache(cfg, id, last) {
        return Ok(e);
    }
    let (e, dirs) = down::fetch_tree(http, &link.project, last)?;
    save_base_cache_with(cfg, id, last, &e, Some(&dirs));
    Ok(e)
}

/// The empty folders of `last`, from the cache when it holds them.
pub(super) fn base_dirs(
    http: &Http,
    link: &Link,
    cfg: &Path,
    id: &str,
    last: &str,
) -> ClientResult<Vec<String>> {
    let cached = fs::read_to_string(cfg.join(cache_name(id)))
        .ok()
        .and_then(|t| serde_json::from_str::<BaseCache>(&t).ok())
        .filter(|c| c.snapshot == last);
    if let Some(dirs) = cached.and_then(|c| c.dirs) {
        return Ok(dirs);
    }
    let (e, dirs) = down::fetch_tree(http, &link.project, last)?;
    save_base_cache_with(cfg, id, last, &e, Some(&dirs));
    Ok(dirs)
}

/// Empty folders in `now` and not in `base` (gained), and the other way round (lost).
fn folder_changes(base: &[String], now: &[String]) -> (Vec<String>, Vec<String>) {
    let missing_from = |of: &[String], list: &[String]| -> Vec<String> {
        list.iter().filter(|d| !of.contains(d)).cloned().collect()
    };
    (missing_from(base, now), missing_from(now, base))
}

/// What the folder and its line look like against the version the folder last matched.
pub struct Look {
    pub line_gone: bool,
    /// The line's head on the node (`None`: no versions yet).
    pub head: Option<String>,
    pub merged_into: Option<String>,
    base: Vec<Entry>,
    local: BTreeMap<String, String>,
    mine: Vec<reconcile::Change>,
    folders_added: Vec<String>,
    folders_removed: Vec<String>,
}

impl Look {
    /// Files and empty folders added, edited or removed here.
    pub fn changes(&self) -> usize {
        self.mine.len() + self.folders_added.len() + self.folders_removed.len()
    }
}

/// The one comparison behind the page, the tray and `status --remote`, so they cannot disagree:
/// the project's ignore rules, its empty folders, and the hash and version caches.
pub fn look(
    link: &Link,
    cfg: &Path,
    http: &Http,
    detail: &Value,
    last: &str,
) -> ClientResult<Look> {
    let id = link_id(&link.dir);
    let base = base_entries(http, link, cfg, &id, last)?;
    let here = scan_local(link, cfg, Some(&detail["ignore"]))?;
    let (folders_added, folders_removed) =
        folder_changes(&base_dirs(http, link, cfg, &id, last)?, &here.dirs);
    Ok(Look {
        line_gone: !line_exists(detail, &link.line),
        head: line_head(detail, &link.line),
        merged_into: line_merged_into(detail, &link.line),
        mine: reconcile::changes_since(&base, &here.hashes),
        base,
        local: here.hashes,
        folders_added,
        folders_removed,
    })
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

    let Look {
        line_gone,
        head,
        merged_into,
        base,
        local,
        mine,
        folders_added,
        folders_removed,
    } = look(link, cfg, &http, &detail, &last)?;
    if line_gone {
        // The line was deleted on the node. Nothing here changes; the person chooses what next.
        let mut out = Inspect::bare(FolderState::LineGone);
        out.base = Some(last);
        out.mine = mine;
        out.folders_added = folders_added;
        out.folders_removed = folders_removed;
        return finish(out);
    }
    let moved = head.as_deref().is_some_and(|h| h != last);
    let changed = !(mine.is_empty() && folders_added.is_empty() && folders_removed.is_empty());
    let state = match (moved, changed) {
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
    out.folders_added = folders_added;
    out.folders_removed = folders_removed;
    if let (true, Some(h)) = (moved, head.as_deref()) {
        let theirs = down::fetch_manifest(&http, &link.project, h)?;
        out.plan = Some(reconcile::plan(&base, &theirs, &local));
        out.theirs = versions_since(&http, link, &last);
    }
    finish(out)
}

impl Inspect {
    pub fn to_json(&self) -> Value {
        serde_json::json!({
            "state": self.state,
            "base": self.base,
            "head": self.head,
            "detail": self.detail,
            "mine": changes_json(&self.mine),
            "folders": serde_json::json!({
                "added": self.folders_added,
                "removed": self.folders_removed,
            }),
            "theirs": self.theirs,
            "stash": self.stash,
            "merged_into": self.merged_into,
            "plan": self.plan.as_ref().map(|p| serde_json::json!({
                "apply": items_json(&p.apply, None),
                "conflicts": conflicts_json(&p.conflicts, false),
                "mine_only": changes_json(&p.mine_only),
            })),
        })
    }
}
