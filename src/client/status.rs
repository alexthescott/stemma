//! `stemma status`. Read-only: nothing here changes anything on disk.

use super::down::Entry;
use super::error::{ClientError, ClientResult};
use super::links::{link_id, Link, Links};
use super::{creds, http::enc, scan};
use crate::ingest::IgnoreRules;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;
use std::time::SystemTime;

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum HostState {
    NotConfigured,
    /// The configured data directory is not an initialized store (drive unplugged, wrong path).
    DriveMissing,
    Stopped,
    /// A `stemma serve` process holds the store's lock.
    Serving,
    /// The store exists but could not be checked.
    Unknown,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct Host {
    pub state: HostState,
    pub data_dir: Option<String>,
    pub message: String,
    /// Where this computer's local web UI is, while a server is serving the store. Lets the tray
    /// open the right address whatever port or interface the server was started on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub web_url: Option<String>,
    /// (`--remote`) How full the store is. Measuring walks every object, so a plain `status`
    /// leaves it out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage: Option<StoreUsage>,
}

/// Bytes the store holds against its configured limit, and what the drive has left.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub struct StoreUsage {
    pub used_bytes: u64,
    pub limit_bytes: Option<u64>,
    pub drive_free_bytes: Option<u64>,
    /// Some stored files are copy-on-write clones sharing disk space with their folders, so
    /// `used_bytes` (logical) can be more than the store adds to the drive.
    #[serde(default)]
    pub shares_space: bool,
}

impl StoreUsage {
    pub fn percent_of_limit(&self) -> Option<u64> {
        self.limit_bytes
            .map(|l| self.used_bytes.saturating_mul(100) / l.max(1))
    }
}

/// Measures the store at `dir` without creating or changing anything. `None` if it can't be read.
pub fn store_usage(dir: &Path) -> Option<StoreUsage> {
    let dd = crate::repo::DataDir::open(dir).ok()?;
    let blobs = crate::store::LooseFileStore::new(dd.objects_dir(), dd.tmp_dir()).ok()?;
    let used_bytes = crate::repo::storage::used_bytes(&blobs).ok()?;
    Some(StoreUsage {
        used_bytes,
        limit_bytes: dd.config.storage_limit_bytes,
        drive_free_bytes: crate::platform::disk_space(dd.root()).map(|d| d.free),
        shares_space: blobs.has_file_objects(),
    })
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum FolderState {
    FolderMissing,
    NeverSynced,
    /// Last synced at the time recorded. With `--remote` this also means the folder matches the
    /// server and has no local changes.
    Synced,
    /// (`--remote`) Files here changed since the last sync; the server has not moved.
    Pending,
    /// (`--remote`) The server's line moved on; this folder has no local changes.
    Behind,
    /// (`--remote`) Both changed: local work and a newer server version.
    Diverged,
    /// (`--remote`) The line was deleted on the server; the folder's files are untouched.
    LineGone,
    /// (`--remote`) The server could not be reached.
    Offline,
    /// (`--remote`) Something else stopped the check (not signed in, no access, unreadable folder).
    Error,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct FolderStatus {
    pub dir: String,
    pub project: String,
    pub server: String,
    pub line: String,
    pub state: FolderState,
    /// Short version id of the last synced version.
    pub last_synced: Option<String>,
    /// Unix seconds of the last sync, when recorded.
    pub last_synced_at: Option<u64>,
    /// Seconds since the last sync, relative to the `now` the status was built with.
    pub age_secs: Option<u64>,
    /// (`--remote`) Number of files added, edited or removed here since the last sync.
    pub changes: Option<usize>,
    /// (`--remote`) Why the state is `offline` or `error`.
    pub detail: Option<String>,
    /// A sync of this folder is running right now, in any process (the page, `watch`, the CLI).
    #[serde(default)]
    pub syncing: bool,
    /// The live transfer of this folder, while one is running: direction, files, bytes, speed.
    #[serde(default)]
    pub transfer: Option<super::progress::Snapshot>,
    /// (`--remote`) Another line whose history includes this folder's line: it was merged there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merged_into: Option<String>,
    /// (`--remote`) The head of the folder's line on its node when it was checked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_head: Option<String>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct Status {
    pub host: Host,
    pub folders: Vec<FolderStatus>,
}

/// Builds the status. `folder_exists` is injected so tests need no real folders.
pub fn build(host: Host, links: &Links, now: u64, folder_exists: impl Fn(&Path) -> bool) -> Status {
    let folders = links
        .links
        .iter()
        .map(|l| {
            let state = if !folder_exists(Path::new(&l.dir)) {
                FolderState::FolderMissing
            } else if l.last_synced.is_none() {
                FolderState::NeverSynced
            } else {
                FolderState::Synced
            };
            FolderStatus {
                dir: l.dir.clone(),
                project: l.project.clone(),
                server: l.server.clone(),
                line: l.line.clone(),
                state,
                last_synced: l
                    .last_synced
                    .as_deref()
                    .map(|h| h[..h.len().min(12)].to_owned()),
                last_synced_at: l.last_synced_at,
                age_secs: l.last_synced_at.map(|t| now.saturating_sub(t)),
                changes: None,
                detail: None,
                syncing: false,
                transfer: None,
                merged_into: None,
                node_head: None,
            }
        })
        .collect();
    Status { host, folders }
}

/// The URL a browser on this computer should use for a server bound to `addr`. A server on
/// loopback, or on all interfaces, is opened at `localhost`: passkeys only work there, and the
/// sign-in cookie belongs to the name, so `127.0.0.1` would be a second, signed-out site.
pub fn local_web_url(addr: std::net::SocketAddr) -> String {
    let ip = addr.ip();
    let host = if ip.is_loopback() || ip.is_unspecified() {
        "localhost".to_owned()
    } else {
        match ip {
            std::net::IpAddr::V6(v6) => format!("[{v6}]"),
            std::net::IpAddr::V4(v4) => v4.to_string(),
        }
    };
    format!("http://{host}:{}", addr.port())
}

/// Changes nothing. `serving` is true when another process holds the store's lock.
pub fn probe_host(data_dir: Option<&Path>, serving: impl Fn(&Path) -> Option<bool>) -> Host {
    let Some(dir) = data_dir else {
        return Host {
            state: HostState::NotConfigured,
            data_dir: None,
            message: "no data directory configured on this computer".into(),
            web_url: None,
            storage: None,
        };
    };
    let shown = Some(dir.display().to_string());
    match serving(dir) {
        None => Host {
            state: HostState::DriveMissing,
            data_dir: shown,
            message: "not found or not an initialized store (is the drive plugged in?)".into(),
            web_url: None,
            storage: None,
        },
        Some(true) => Host {
            state: HostState::Serving,
            data_dir: shown,
            message: "serving".into(),
            web_url: None,
            storage: None,
        },
        Some(false) => Host {
            state: HostState::Stopped,
            data_dir: shown,
            message: "store present, server not running".into(),
            web_url: None,
            storage: None,
        },
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteCheck {
    Checked {
        /// The head of the folder's line on the server (`None`: the line does not exist yet).
        head: Option<String>,
        /// Files added, edited or removed here compared with the last synced version.
        changes: usize,
        /// Another line whose history includes this folder's line (it was merged there).
        merged_into: Option<String>,
    },
    LineGone {
        changes: usize,
    },
    Offline(String),
    Error(String),
}

/// Files in `local` (path -> hash) that differ from `base`: new, edited or missing.
pub fn count_changes(base: &[Entry], local: &BTreeMap<String, String>) -> usize {
    let base: BTreeMap<&str, &str> = base
        .iter()
        .map(|e| (e.path.as_str(), e.hash.as_str()))
        .collect();
    let changed = local
        .iter()
        .filter(|(p, h)| base.get(p.as_str()).is_none_or(|b| b != &h.as_str()))
        .count();
    let missing = base.keys().filter(|p| !local.contains_key(**p)).count();
    changed + missing
}

/// `last` is the version this folder last matched.
pub fn classify(last: &str, check: &RemoteCheck) -> (FolderState, Option<usize>, Option<String>) {
    match check {
        RemoteCheck::Offline(m) => (FolderState::Offline, None, Some(m.clone())),
        RemoteCheck::Error(m) => (FolderState::Error, None, Some(m.clone())),
        RemoteCheck::LineGone { changes } => (FolderState::LineGone, Some(*changes), None),
        RemoteCheck::Checked { head, changes, .. } => {
            let moved = head.as_deref().is_some_and(|h| h != last);
            let state = match (moved, *changes > 0) {
                (false, false) => FolderState::Synced,
                (false, true) => FolderState::Pending,
                (true, false) => FolderState::Behind,
                (true, true) => FolderState::Diverged,
            };
            (state, Some(*changes), None)
        }
    }
}

/// Folds checks into the status. `checks[i]` belongs to `status.folders[i]`; only folders that
/// have synced before and still exist were checked, the rest stay as they are.
pub fn apply_remote(status: &mut Status, links: &Links, checks: &[Option<RemoteCheck>]) {
    for ((f, l), c) in status.folders.iter_mut().zip(&links.links).zip(checks) {
        if let (Some(c), Some(last)) = (c, l.last_synced.as_deref()) {
            let (state, changes, detail) = classify(last, c);
            f.state = state;
            f.changes = changes;
            f.detail = detail;
            (f.merged_into, f.node_head) = match c {
                RemoteCheck::Checked {
                    merged_into, head, ..
                } => (merged_into.clone(), head.clone()),
                _ => (None, None),
            };
        }
    }
}

/// Read-only: hashes the folder using the cache but never writes it. An unreachable server is
/// `Offline`; anything else that stops the check is an `Error`.
pub fn check_folder(link: &Link, last: &str, cfg: &Path) -> RemoteCheck {
    match compare_with_server(link, last, cfg) {
        Ok(check) => check,
        Err(e) if e.is_unreachable() => RemoteCheck::Offline(e.to_string()),
        Err(e) => RemoteCheck::Error(e.to_string()),
    }
}

/// The head of the folder's line on its node (`None`: the line is gone). One request; the folder
/// is not read. Only the tray asks, so only where there is one.
#[cfg(any(target_os = "macos", windows))]
pub fn line_head(link: &Link, cfg: &Path) -> ClientResult<Option<String>> {
    let (_, entry) = line_on_server(link, cfg)?;
    Ok(entry.and_then(|l| l["head"].as_str().map(str::to_owned)))
}

/// The folder's line as the node's project detail lists it.
fn line_on_server(
    link: &Link,
    cfg: &Path,
) -> ClientResult<(super::http::Http, Option<serde_json::Value>)> {
    let creds = creds::load(cfg)?;
    let entry = creds.servers.get(&link.server).ok_or_else(|| {
        ClientError::SignIn(format!("not signed in; run: stemma login {}", link.server))
    })?;
    let http = super::nodes::http_for(&link.server, entry)?;
    let detail = http.get(&format!("/api/projects/{}", enc(&link.project)))?;
    match detail.status {
        401 => {
            return Err(ClientError::SignIn(format!(
                "sign-in expired; run: stemma login {}",
                link.server
            )))
        }
        404 => {
            return Err(ClientError::Server {
                status: 404,
                message: "the project no longer exists, or you lost access".into(),
            })
        }
        _ if !detail.ok() => return Err(detail.error()),
        _ => {}
    }
    let entry = detail.body["lines"].as_array().and_then(|a| {
        a.iter()
            .find(|l| l["name"].as_str() == Some(link.line.as_str()))
            .cloned()
    });
    Ok((http, entry))
}

fn compare_with_server(link: &Link, last: &str, cfg: &Path) -> ClientResult<RemoteCheck> {
    let (http, entry) = line_on_server(link, cfg)?;
    let entry = entry.as_ref();
    let head = entry.and_then(|l| l["head"].as_str().map(str::to_owned));
    let merged_into = entry.and_then(|l| l["merged_into"].as_str().map(str::to_owned));
    let line_gone = entry.is_none();
    let base = super::down::fetch_manifest(&http, &link.project, last)?;
    let id = link_id(&link.dir);
    let started = SystemTime::now();
    let sc = scan::scan(Path::new(&link.dir), &IgnoreRules::default())?;
    let mut cache = scan::load_cache(cfg, &id);
    let hashed = scan::hash_files(&sc.files, &mut cache, started, |_, _| {})?;
    let local: BTreeMap<String, String> = hashed.into_iter().map(|h| (h.rel, h.hash)).collect();
    let changes = count_changes(&base, &local);
    if line_gone {
        return Ok(RemoteCheck::LineGone { changes });
    }
    Ok(RemoteCheck::Checked {
        head,
        changes,
        merged_into,
    })
}

pub fn ago(secs: u64) -> String {
    match secs {
        0..=59 => "just now".into(),
        60..=3599 => format!("{} min ago", secs / 60),
        3600..=86_399 => format!("{} h ago", secs / 3600),
        _ => format!("{} d ago", secs / 86_400),
    }
}

pub fn render_text(s: &Status) -> String {
    let mut out = String::new();
    let host_line = match &s.host.data_dir {
        Some(d) => format!("Server: {} ({d})", s.host.message),
        None => format!("Server: {}", s.host.message),
    };
    out.push_str(&host_line);
    out.push('\n');
    if let Some(u) = &s.host.storage {
        let hb = crate::human::bytes;
        out.push_str(&match (u.limit_bytes, u.percent_of_limit()) {
            (Some(l), Some(pct)) => format!(
                "Store: {} of {} limit ({pct}% used)\n",
                hb(u.used_bytes),
                hb(l)
            ),
            _ => format!("Store: {} (no limit set)\n", hb(u.used_bytes)),
        });
    }
    if s.folders.is_empty() {
        out.push_str("Folders: none linked. Use: stemma link <project> --dir <folder>\n");
        return out;
    }
    out.push_str("Folders:\n");
    for f in &s.folders {
        let state = match f.state {
            FolderState::FolderMissing => "folder missing".to_owned(),
            FolderState::NeverSynced => "never synced".to_owned(),
            FolderState::Synced => match (f.age_secs, &f.last_synced) {
                (Some(age), Some(v)) => format!("synced {} (version {v})", ago(age)),
                _ => "synced".to_owned(),
            },
            FolderState::Pending => format!("{} unsynced change(s); run: stemma sync", f.changes.unwrap_or(0)),
            FolderState::Behind => "the server has newer work; run: stemma sync --down".to_owned(),
            FolderState::Diverged => format!(
                "diverged: {} local change(s) and newer work on the server; run: stemma sync, then merge in the web UI",
                f.changes.unwrap_or(0)
            ),
            FolderState::LineGone => "its line was deleted on the server; files are untouched. Follow another line or restore it in the web UI".to_owned(),
            FolderState::Offline => format!("offline ({})", f.detail.as_deref().unwrap_or("unreachable")),
            FolderState::Error => format!("error ({})", f.detail.as_deref().unwrap_or("unknown")),
        };
        out.push_str(&format!(
            "  {}\n    -> {:?} on {} (line {:?}): {state}\n",
            f.dir, f.project, f.server, f.line
        ));
    }
    out
}

/// Read-only. `data_dir` is the store on this computer, if any; only `remote` uses the network.
pub fn run(
    data_dir: Option<&Path>,
    json: bool,
    remote: bool,
    config: &Path,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut host = probe_host(data_dir, crate::repo::DataDir::probe_serving);
    if let (HostState::Serving, Some(dir)) = (host.state, data_dir) {
        host.web_url = crate::repo::DataDir::serving_addr(dir).map(local_web_url);
    }
    if let (true, HostState::Serving | HostState::Stopped, Some(dir)) =
        (remote, host.state, data_dir)
    {
        host.storage = store_usage(dir);
    }
    let links = super::links::load(config)?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let mut status = build(host, &links, now, std::path::Path::is_dir);
    let now_ms = now * 1000;
    for (f, l) in status.folders.iter_mut().zip(&links.links) {
        let id = link_id(&l.dir);
        f.syncing = super::lock::is_busy(config, &id);
        if f.syncing {
            let path = super::progress::mirror_path(config, &id);
            f.transfer = super::progress::read_live(&path, now_ms);
        }
    }
    if remote {
        let checks: Vec<Option<RemoteCheck>> = status
            .folders
            .iter()
            .zip(&links.links)
            .map(|(f, l)| match (f.state, l.last_synced.as_deref()) {
                (FolderState::Synced, Some(last)) => Some(check_folder(l, last, config)),
                _ => None,
            })
            .collect();
        apply_remote(&mut status, &links, &checks);
    }
    if json {
        println!("{}", serde_json::to_string_pretty(&status)?);
    } else {
        print!("{}", render_text(&status));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn local_web_url_opens_loopback_and_wildcard_binds_at_localhost() {
        let url = |a: &str| local_web_url(a.parse().unwrap());
        assert_eq!(url("127.0.0.1:8080"), "http://localhost:8080");
        assert_eq!(url("0.0.0.0:8080"), "http://localhost:8080");
        assert_eq!(url("[::]:8080"), "http://localhost:8080");
        assert_eq!(url("[::1]:9000"), "http://localhost:9000");
        // A server bound to one other address is only reached there.
        assert_eq!(url("100.101.102.103:9000"), "http://100.101.102.103:9000");
        assert_eq!(url("[fd7a::1]:9000"), "http://[fd7a::1]:9000");
    }

    use super::super::links::Link;
    use super::*;

    fn link(dir: &str, synced: Option<(&str, u64)>) -> Link {
        Link {
            dir: dir.into(),
            server: "http://stemma.local:8090".into(),
            project: "album".into(),
            line: "alex@laptop".into(),
            last_synced: synced.map(|(h, _)| h.to_owned()),
            last_synced_at: synced.map(|(_, t)| t),
        }
    }

    fn host(state: HostState) -> Host {
        Host {
            state,
            data_dir: Some("/x".into()),
            message: "m".into(),
            web_url: None,
            storage: None,
        }
    }

    #[test]
    fn folder_states() {
        let links = Links {
            links: vec![
                link("/gone", Some(("ab".repeat(32).as_str(), 100))),
                link("/new", None),
                link("/ok", Some(("cd".repeat(32).as_str(), 1000))),
            ],
        };
        let s = build(host(HostState::Stopped), &links, 1600, |p| {
            p != Path::new("/gone")
        });
        let states: Vec<_> = s.folders.iter().map(|f| f.state).collect();
        assert_eq!(
            states,
            [
                FolderState::FolderMissing,
                FolderState::NeverSynced,
                FolderState::Synced
            ]
        );
        assert_eq!(s.folders[2].age_secs, Some(600));
        assert_eq!(s.folders[2].last_synced.as_deref(), Some("cdcdcdcdcdcd"));
        assert_eq!(s.folders[1].age_secs, None);
    }

    #[test]
    fn synced_without_timestamp_has_no_age() {
        // Links saved before last_synced_at existed.
        let mut l = link("/old", Some(("ef".repeat(32).as_str(), 0)));
        l.last_synced_at = None;
        let s = build(
            host(HostState::Stopped),
            &Links { links: vec![l] },
            5000,
            |_| true,
        );
        assert_eq!(s.folders[0].state, FolderState::Synced);
        assert_eq!(s.folders[0].age_secs, None);
        let text = render_text(&s);
        assert!(text.contains(": synced"));
        assert!(!text.contains("ago"));
    }

    #[test]
    fn host_probe_maps_each_case() {
        assert_eq!(probe_host(None, |_| None).state, HostState::NotConfigured);
        let p = Path::new("/d");
        assert_eq!(probe_host(Some(p), |_| None).state, HostState::DriveMissing);
        assert_eq!(
            probe_host(Some(p), |_| Some(false)).state,
            HostState::Stopped
        );
        assert_eq!(
            probe_host(Some(p), |_| Some(true)).state,
            HostState::Serving
        );
    }

    #[test]
    fn ages_read_naturally() {
        assert_eq!(ago(5), "just now");
        assert_eq!(ago(120), "2 min ago");
        assert_eq!(ago(7200), "2 h ago");
        assert_eq!(ago(3 * 86_400), "3 d ago");
    }

    #[test]
    fn text_output_names_each_state() {
        let links = Links {
            links: vec![link("/gone", Some(("ab".repeat(32).as_str(), 0)))],
        };
        let s = build(host(HostState::Serving), &links, 7200, |_| false);
        let text = render_text(&s);
        assert!(text.starts_with("Server: m (/x)"));
        assert!(text.contains("folder missing"));
        let empty = build(host(HostState::Stopped), &Links::default(), 0, |_| true);
        assert!(render_text(&empty).contains("none linked"));
    }

    #[test]
    fn storage_percent_and_json_shape() {
        let u = StoreUsage {
            used_bytes: 920,
            limit_bytes: Some(1000),
            drive_free_bytes: None,
            shares_space: false,
        };
        assert_eq!(u.percent_of_limit(), Some(92));
        assert_eq!(
            StoreUsage {
                limit_bytes: None,
                ..u
            }
            .percent_of_limit(),
            None
        );
        let mut h = host(HostState::Serving);
        h.storage = Some(u);
        let j = serde_json::to_value(build(h, &Links::default(), 0, |_| true)).unwrap();
        assert_eq!(j["host"]["storage"]["used_bytes"], 920);
        assert_eq!(j["host"]["storage"]["limit_bytes"], 1000);
        // Absent unless measured, so plain `status --json` is unchanged.
        let plain = serde_json::to_value(build(
            host(HostState::Serving),
            &Links::default(),
            0,
            |_| true,
        ))
        .unwrap();
        assert!(plain["host"].get("storage").is_none());
    }

    #[test]
    fn store_usage_ignores_a_missing_store() {
        let dir = tempfile::tempdir().unwrap();
        assert!(store_usage(&dir.path().join("nope")).is_none());
    }

    #[test]
    fn json_is_stable_snake_case() {
        let s = build(host(HostState::DriveMissing), &Links::default(), 0, |_| {
            true
        });
        let j = serde_json::to_value(&s).unwrap();
        assert_eq!(j["host"]["state"], "drive_missing");
        assert_eq!(j["folders"], serde_json::json!([]));
    }

    fn entry(p: &str, h: &str) -> Entry {
        Entry {
            path: p.into(),
            size: 1,
            hash: h.into(),
            executable: false,
        }
    }

    #[test]
    fn counts_new_edited_and_missing_files() {
        let base = [entry("a", "1"), entry("b", "2"), entry("c", "3")];
        let local: BTreeMap<String, String> = [("a", "1"), ("b", "X"), ("d", "4")]
            .into_iter()
            .map(|(p, h)| (p.to_owned(), h.to_owned()))
            .collect();
        // b edited, d new, c missing.
        assert_eq!(count_changes(&base, &local), 3);
        assert_eq!(count_changes(&[], &BTreeMap::new()), 0);
    }

    #[test]
    fn classifies_every_combination() {
        let c = |head: Option<&str>, changes| RemoteCheck::Checked {
            head: head.map(str::to_owned),
            changes,
            merged_into: None,
        };
        let st = |h, n| classify("v1", &c(h, n)).0;
        assert_eq!(st(Some("v1"), 0), FolderState::Synced);
        assert_eq!(st(Some("v1"), 2), FolderState::Pending);
        assert_eq!(st(Some("v2"), 0), FolderState::Behind);
        assert_eq!(st(Some("v2"), 2), FolderState::Diverged);
        // A line the server does not have yet cannot be ahead of us.
        assert_eq!(st(None, 0), FolderState::Synced);
        assert_eq!(st(None, 1), FolderState::Pending);
        // A line that was deleted is its own state, whatever changed here.
        assert_eq!(
            classify("v1", &RemoteCheck::LineGone { changes: 3 }),
            (FolderState::LineGone, Some(3), None)
        );
        let (s, n, d) = classify("v1", &RemoteCheck::Offline("down".into()));
        assert_eq!(
            (s, n, d.as_deref()),
            (FolderState::Offline, None, Some("down"))
        );
        assert_eq!(
            classify("v1", &RemoteCheck::Error("x".into())).0,
            FolderState::Error
        );
    }

    #[test]
    fn remote_only_changes_folders_that_were_checked() {
        let links = Links {
            links: vec![
                link("/new", None),
                link("/ok", Some(("cd".repeat(32).as_str(), 10))),
            ],
        };
        let mut s = build(host(HostState::Stopped), &links, 20, |_| true);
        let checks = [
            None,
            Some(RemoteCheck::Checked {
                head: Some("other".into()),
                changes: 0,
                merged_into: Some("main".into()),
            }),
        ];
        apply_remote(&mut s, &links, &checks);
        assert_eq!(s.folders[0].state, FolderState::NeverSynced);
        assert_eq!(s.folders[1].state, FolderState::Behind);
        assert_eq!(s.folders[1].merged_into.as_deref(), Some("main"));
        assert_eq!(s.folders[1].node_head.as_deref(), Some("other"));
        assert_eq!(s.folders[0].node_head, None);
        assert!(render_text(&s).contains("sync --down"));
    }

    #[test]
    fn an_unreachable_server_is_offline_not_a_crash() {
        let dir = tempfile::tempdir().unwrap();
        let mut l = link(dir.path().to_str().unwrap(), Some(("ab", 1)));
        l.server = "http://127.0.0.1:1".into();
        let cfg = tempfile::tempdir().unwrap();
        let mut creds = creds::Credentials::default();
        creds.servers.insert(
            l.server.clone(),
            creds::Entry {
                user: "u".into(),
                token: "t".into(),
                device: "d".into(),
                expires_at: u64::MAX,
                ..Default::default()
            },
        );
        creds::save(cfg.path(), &creds).unwrap();
        assert!(matches!(
            check_folder(&l, "ab", cfg.path()),
            RemoteCheck::Offline(_)
        ));
        // Not signed in is an error, not offline.
        let other = tempfile::tempdir().unwrap();
        assert!(matches!(
            check_folder(&l, "ab", other.path()),
            RemoteCheck::Error(_)
        ));
    }
}
