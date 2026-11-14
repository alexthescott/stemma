//! One round of syncing a linked folder up to the server.
//!
//! scan -> hash (cached) -> `declare` (the server adopts what it already has) -> upload only
//! what it still needs -> check the summary -> commit "exactly this folder" on the device's
//! own line, based on the version we last synced.
//!
//! Safety rules this module is built around:
//! * Nothing local is ever modified or deleted.
//! * A file that changed while being read or sent aborts the round; leaving it out would make
//!   the new version look like the file had been deleted.
//! * A folder that suddenly has far fewer files (an unplugged drive, a wrong path) is refused
//!   unless `--force` says it is intended.
//! * If the line moved on the server since our last sync, the commit goes to a new line
//!   instead of replacing the newer work.

use super::creds;
use super::down::Entry;
use super::error::{ClientError, ClientResult};
use super::host::{check_transport, parse_server_url};
use super::http::{enc, Http};
use super::links::{link_id, Link};
use super::progress::Progress;
use super::resume;
use super::scan::{self, Hashed};
use crate::ingest::IgnoreRules;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

const DECLARE_BATCH: usize = 2_000;
/// Files at least this big go up in pieces so a dropped connection resumes instead of restarting.
const PIECE_THRESHOLD: u64 = 32 * 1024 * 1024;
const PIECE_SIZE: u64 = 8 * 1024 * 1024;
// No request may carry more than a proxy lets through: Cloudflare refuses bodies over 100 MB.
const _: () = assert!(PIECE_THRESHOLD <= 64 * 1024 * 1024 && PIECE_SIZE <= 64 * 1024 * 1024);
const MAX_RETRIES: u32 = 6;
const UPLOAD_THREADS: usize = 3;
/// Removing at least this many files, and more than half of them, looks like a mistake.
const BIG_REMOVAL: u64 = 20;

#[derive(Default)]
pub struct Options {
    /// Allow a version that removes most of the files.
    pub force: bool,
    pub quiet: bool,
    /// Told how far the upload has got, when the page or a caller wants to show it.
    pub progress: Option<Arc<Progress>>,
}

#[derive(Debug, Default)]
pub struct Report {
    pub up_to_date: bool,
    /// Nothing to send, and the line has moved on since this folder last matched it: the newer
    /// work is on the server and `stemma sync --down` brings it here.
    pub behind: bool,
    pub snapshot: Option<String>,
    pub line: String,
    /// The line had moved, so this was saved to a new line (which the link now follows).
    pub branched: bool,
    pub files: usize,
    pub uploaded_files: usize,
    pub uploaded_bytes: u64,
    pub reused_bytes: u64,
    pub added: u64,
    pub modified: u64,
    pub removed: u64,
    /// The paths behind `removed` (the server caps the list; used by `sync --hard`).
    pub removed_paths: Vec<String>,
    pub unchanged: u64,
    pub warnings: Vec<String>,
}

fn field_u64(v: &Value, k: &str) -> u64 {
    v.get(k).and_then(Value::as_u64).unwrap_or(0)
}

fn strings(v: &Value, k: &str) -> Vec<String> {
    v.get(k)
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|s| s.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

/// Aborts the server-side upload when dropped, unless it was committed or is being kept so the
/// next push can carry on with what it already holds.
struct Session<'a> {
    http: &'a Http,
    id: String,
    done: bool,
}

impl Drop for Session<'_> {
    fn drop(&mut self) {
        if !self.done {
            let _ = self.http.delete(&format!("/api/uploads/{}", self.id));
        }
    }
}

/// Only one sync of a folder at a time (a manual run while `watch` is going, say).
/// Held by a sync of one linked folder: the sync lock, and a busy mark that other processes (the
/// tray, `watch`, the web page) can check. Both are released when this is dropped.
pub(super) struct LinkLock {
    _link: File,
    _busy: File,
}

fn busy_path(cfg: &Path, id: &str) -> PathBuf {
    cfg.join(format!("link-{id}.busy"))
}

/// How long a sync waits for another one of the same folder to finish before giving up. Long
/// enough to cover the tail of a sync that has just written its result (a plan page opened as a
/// bring-in finishes, say), short enough that nobody waits on a real long-running one.
const LOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

/// Takes the folder's sync lock for `what` ("a sync", "bringing in the node's version", ...),
/// waiting up to [`LOCK_WAIT`] for another holder to finish.
pub(super) fn lock_link(cfg: &Path, id: &str, what: &str) -> ClientResult<LinkLock> {
    lock_link_waiting(cfg, id, what, LOCK_WAIT)
}

pub(super) fn lock_link_waiting(
    cfg: &Path,
    id: &str,
    what: &str,
    wait: std::time::Duration,
) -> ClientResult<LinkLock> {
    fs::create_dir_all(cfg)
        .map_err(|e| ClientError::local(format!("cannot create {}", cfg.display()), e))?;
    let open = |path: PathBuf, what: &str| {
        fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&path)
            .map_err(|e| ClientError::local(format!("cannot open the {what}"), e))
    };
    let lock_path = cfg.join(format!("link-{id}.lock"));
    let mut f = open(lock_path.clone(), "sync lock")?;
    let deadline = std::time::Instant::now() + wait;
    let mut waited = false;
    loop {
        match f.try_lock() {
            Ok(()) => break,
            Err(fs::TryLockError::WouldBlock) if std::time::Instant::now() < deadline => {
                if !waited {
                    log_info!("sync", "{what} is waiting for {}", holder_text(&lock_path));
                    waited = true;
                }
                std::thread::sleep(std::time::Duration::from_millis(200));
            }
            Err(fs::TryLockError::WouldBlock) => {
                let msg = format!(
                    "another sync of this folder is already running ({})",
                    holder_text(&lock_path)
                );
                log_warn!("sync", "{what} refused: {msg}");
                return Err(ClientError::Refused(msg));
            }
            Err(fs::TryLockError::Error(e)) => {
                return Err(ClientError::local("cannot lock this folder's sync", e))
            }
        }
    }
    // Say who holds it, for anyone refused while it is held. Only this holder writes it.
    let note = Holder {
        what: what.to_owned(),
        process: crate::logging::process_label(),
        pid: std::process::id(),
        started: crate::platform::now_secs(),
    };
    {
        use std::io::{Seek, Write};
        let _ = f
            .set_len(0)
            .and_then(|()| f.seek(std::io::SeekFrom::Start(0)))
            .and_then(|_| f.write_all(note.to_line().as_bytes()));
    }
    // Blocking, not try: a status check may hold a shared lock for a moment, and that must not
    // refuse a sync that is starting.
    let busy = open(busy_path(cfg, id), "busy mark")?;
    busy.lock()
        .map_err(|e| ClientError::local("cannot mark this folder as syncing", e))?;
    Ok(LinkLock {
        _link: f,
        _busy: busy,
    })
}

/// Who holds a folder's sync lock, as written into the lock file by the holder.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Holder {
    what: String,
    process: String,
    pid: u32,
    started: u64,
}

impl Holder {
    fn to_line(&self) -> String {
        // Tabs separate the fields; none of them can hold one (they are our own labels).
        format!(
            "{}\t{}\t{}\t{}\n",
            self.what.replace('\t', " "),
            self.process.replace('\t', " "),
            self.pid,
            self.started
        )
    }

    fn parse(text: &str) -> Option<Holder> {
        let mut f = text.trim_end().split('\t');
        Some(Holder {
            what: f.next()?.to_owned(),
            process: f.next()?.to_owned(),
            pid: f.next()?.parse().ok()?,
            started: f.next()?.parse().ok()?,
        })
    }
}

/// "bringing in the node's version, started 19:44:58 by `stemma serve`, process 57784", or a
/// plain note when the holder (an older stemma) left nothing to read.
fn holder_text(lock_path: &Path) -> String {
    match fs::read_to_string(lock_path)
        .ok()
        .as_deref()
        .and_then(Holder::parse)
    {
        Some(h) => format!(
            "{}, started {} by `{}`, process {}",
            h.what,
            crate::logging::clock_time(h.started),
            h.process,
            h.pid
        ),
        None => "started by another stemma process".to_owned(),
    }
}

/// Whether a sync of this linked folder is running in any process right now. Read-only: it only
/// asks the OS whether the busy mark is held, and a folder that was never synced has no mark.
pub fn is_busy(cfg: &Path, id: &str) -> bool {
    let Ok(f) = fs::File::open(busy_path(cfg, id)) else {
        return false;
    };
    match f.try_lock_shared() {
        Ok(()) => {
            let _ = f.unlock();
            false
        }
        Err(fs::TryLockError::WouldBlock) => true,
        Err(fs::TryLockError::Error(_)) => false,
    }
}

/// Signs in with the stored token and loads the project (checking it exists and is readable).
/// Returns the client, the project detail, and this device's name.
pub(super) fn connect(link: &Link, cfg: &Path) -> ClientResult<(Http, Value, String)> {
    let creds = creds::load(cfg)?;
    let entry = creds.servers.get(&link.server).ok_or_else(|| {
        ClientError::SignIn(format!(
            "not signed in to {}; run: stemma login {}",
            link.server, link.server
        ))
    })?;
    let server = parse_server_url(&link.server)?;
    check_transport(&server, false)?;
    let http = Http::new(&server, Some(entry.token.clone()));
    let project_url = format!("/api/projects/{}", enc(&link.project));

    // The project must exist and be visible to us.
    let detail = http.get(&project_url)?;
    match detail.status {
        401 => {
            return Err(ClientError::SignIn(format!(
                "the token for {} is no longer valid; run: stemma login {}",
                link.server, link.server
            )))
        }
        404 => {
            return Err(ClientError::Server {
                status: 404,
                message: format!(
                    "project {:?} does not exist on {} (or you no longer have access to it)",
                    link.project, link.server
                ),
            })
        }
        _ if !detail.ok() => return Err(detail.error()),
        _ => {}
    }
    Ok((http, detail.body, entry.device.clone()))
}

pub fn sync_once(link: &mut Link, cfg: &Path, opts: &Options) -> ClientResult<Report> {
    let say = |msg: String| {
        if !opts.quiet {
            eprintln!("{msg}");
        }
    };
    let id = link_id(&link.dir);
    let _lock = lock_link(cfg, &id, "a sync")?;
    let progress = opts.progress.clone().unwrap_or_default();
    let _mirror = super::progress::mirror(
        super::progress::mirror_path(cfg, &id),
        "up",
        Arc::clone(&progress),
    );

    let (http, detail, device) = connect(link, cfg)?;
    follow_purges(&http, link);
    require_edit_access(&detail, link)?;
    let lines = project_lines(&detail);

    let FolderScan {
        hashed,
        files,
        warnings,
    } = scan_folder(link, cfg, &id, &say)?;
    let mut report = Report {
        files,
        line: link.line.clone(),
        warnings,
        ..Default::default()
    };

    let op = resume::Op::Push { force: opts.force };
    resume::track(cfg, &id, op, &progress, || {
        let (mut session, line_head) =
            match reusable_session(&http, cfg, &id, link, &lines, &hashed) {
                Some(found) => found,
                None => open_upload(&http, link, &lines)?,
            };
        let session_id = session.id.clone();
        let outcome: ClientResult<Report> = (|| {
            // What we believe the line looked like. If it differs from the server's idea, it moved.
            let base = link
                .last_synced
                .clone()
                .or_else(|| line_head.clone())
                .unwrap_or_default();

            send_files(
                &Push {
                    http: &http,
                    cfg,
                    id: &id,
                    hashed: &hashed,
                    opts,
                    progress: &progress,
                    say: &say,
                },
                link,
                &session_id,
                &mut report,
            )?;

            if !summarize_upload(&http, &session_id, &mut report)? {
                report.up_to_date = true;
                report.behind = line_moved(link, line_head.as_deref());
                if link.last_synced.is_none() {
                    link.last_synced = line_head.clone();
                    link.last_synced_at = Some(super::now_secs());
                }
                return Ok(std::mem::take(&mut report));
            }
            if !opts.force {
                let lost = files_lost(&http, link, &base, &hashed, &report);
                refuse_mass_removal(&report, lost, hashed.is_empty())?;
            }
            match commit_upload(&http, &session_id, &base, &device, &report)? {
                Some(body) => {
                    session.done = true;
                    record_commit(link, &body, &mut report);
                }
                None => {
                    report.up_to_date = true;
                    report.behind = line_moved(link, line_head.as_deref());
                }
            }
            Ok(std::mem::take(&mut report))
        })();
        match &outcome {
            // Cut off: the node keeps what it has received, for the next push.
            Err(e) if !e.needs_attention() => session.done = true,
            _ => resume::clear_upload(cfg, &id),
        }
        outcome
    })
}

/// What a push needs besides the link: where it talks, what it found in the folder, and how to say so.
struct Push<'a> {
    http: &'a Http,
    cfg: &'a Path,
    id: &'a str,
    hashed: &'a [Hashed],
    opts: &'a Options,
    progress: &'a Progress,
    say: &'a dyn Fn(String),
}

/// Tells the node what the folder holds, remembers the upload (so a cut-off push can carry on),
/// then sends the files the node does not have yet.
fn send_files(push: &Push, link: &Link, session_id: &str, report: &mut Report) -> ClientResult<()> {
    let Push {
        http,
        cfg,
        id,
        hashed,
        opts,
        progress,
        say,
    } = push;
    let declared = declare_all(http, session_id, hashed, report)?;
    resume::save_upload(
        cfg,
        id,
        &resume::UploadState {
            server: link.server.clone(),
            project: link.project.clone(),
            line: link.line.clone(),
            session: session_id.to_owned(),
            paths: hashed.iter().map(|h| h.rel.clone()).collect(),
        },
    );
    let to_send: Vec<&Hashed> = hashed
        .iter()
        .filter(|h| declared.need.contains(&h.rel))
        .collect();
    let send_bytes: u64 = to_send.iter().map(|h| h.size).sum();
    if !to_send.is_empty() {
        say(format!(
            "Uploading {} file{} ({}) ...",
            to_send.len(),
            if to_send.len() == 1 { "" } else { "s" },
            human(send_bytes)
        ));
    }
    progress.resume_files(declared.staged, declared.staged_bytes);
    upload_all(
        http,
        session_id,
        &to_send,
        (declared.staged, declared.staged_bytes),
        opts.quiet,
        progress,
    )?;
    report.uploaded_files = to_send.len();
    report.uploaded_bytes = send_bytes;
    Ok(())
}

/// Commits the upload as the line's next version and returns the node's answer. `None` when the
/// node found nothing new in it.
fn commit_upload(
    http: &Http,
    session_id: &str,
    base: &str,
    device: &str,
    report: &Report,
) -> ClientResult<Option<Value>> {
    let message = format!(
        "sync: {} new, {} changed, {} removed ({})",
        report.added, report.modified, report.removed, device
    );
    let r = http.post_json(
        &format!("/api/uploads/{session_id}/commit"),
        &json!({ "mode": "replace", "base": base, "on_mismatch": "branch", "message": message }),
    )?;
    let nothing_new = r.status == 409
        && r.body["error"]
            .as_str()
            .is_some_and(|e| e.contains("no changes"));
    if nothing_new {
        return Ok(None);
    }
    if !r.ok() {
        return Err(r.error());
    }
    Ok(Some(r.body))
}

/// The upload session a push that was cut off left on the node, if it can be carried on with: the
/// same line, every file it was told about still in the folder (one that is gone would otherwise
/// come back in the new version), and the node still has it.
fn reusable_session<'a>(
    http: &'a Http,
    cfg: &Path,
    id: &str,
    link: &Link,
    lines: &[(String, Option<String>)],
    hashed: &[Hashed],
) -> Option<(Session<'a>, Option<String>)> {
    let saved = resume::load_upload(cfg, id)?;
    let here: HashSet<&str> = hashed.iter().map(|h| h.rel.as_str()).collect();
    let usable = saved.server == link.server
        && saved.project == link.project
        && saved.line == link.line
        && saved.paths.iter().all(|p| here.contains(p.as_str()));
    let url = format!("/api/uploads/{}", saved.session);
    if !usable {
        let _ = http.delete(&url);
        resume::clear_upload(cfg, id);
        return None;
    }
    if !http.get(&format!("{url}?mode=replace")).ok()?.ok() {
        resume::clear_upload(cfg, id);
        return None;
    }
    let head = lines
        .iter()
        .find(|(n, _)| *n == link.line)
        .and_then(|(_, h)| h.clone());
    Some((
        Session {
            http,
            id: saved.session,
            done: false,
        },
        head,
    ))
}

fn require_edit_access(detail: &Value, link: &Link) -> ClientResult<()> {
    let access = detail["access"].as_str().unwrap_or("");
    if access != "editor" && access != "owner" {
        return Err(ClientError::Refused(format!(
            "you only have view access to {:?}, so this folder can't be synced up to it",
            link.project
        )));
    }
    Ok(())
}

/// The project's lines from its detail: (name, head snapshot if it has versions).
fn project_lines(detail: &Value) -> Vec<(String, Option<String>)> {
    detail["lines"]
        .as_array()
        .map(|a| {
            a.iter()
                .map(|l| {
                    (
                        l["name"].as_str().unwrap_or("").to_owned(),
                        l["head"].as_str().map(str::to_owned),
                    )
                })
                .collect()
        })
        .unwrap_or_default()
}

/// What is in the folder.
struct FolderScan {
    hashed: Vec<Hashed>,
    /// Files found by the scan.
    files: usize,
    warnings: Vec<String>,
}

/// Scans and hashes the folder, reusing cached hashes.
fn scan_folder(
    link: &Link,
    cfg: &Path,
    id: &str,
    say: &dyn Fn(String),
) -> ClientResult<FolderScan> {
    let started = SystemTime::now();
    say(format!("Scanning {} ...", link.dir));
    let sc = scan::scan(Path::new(&link.dir), &IgnoreRules::default())?;
    let mut cache = scan::load_cache(cfg, id);
    let hashed = scan::hash_files(&sc.files, &mut cache, started, |i, n| {
        if i > 0 && i % 500 == 0 {
            say(format!("  hashed {i} of {n} files"));
        }
    })?;
    // Even if the rest fails, the hashes are still right.
    let _ = scan::save_cache(cfg, id, &cache);
    Ok(FolderScan {
        hashed,
        files: sc.files.len(),
        warnings: sc.warnings,
    })
}

/// Opens an upload on the folder's line (creating the line the first time). Returns the
/// session and the line's head as the server sees it.
fn open_upload<'a>(
    http: &'a Http,
    link: &Link,
    lines: &[(String, Option<String>)],
) -> ClientResult<(Session<'a>, Option<String>)> {
    let line_exists = lines.iter().any(|(n, _)| *n == link.line);
    let main_has_versions = lines.iter().any(|(n, h)| n == "main" && h.is_some());
    let mut body = json!({ "line": link.line });
    if !line_exists {
        if main_has_versions && link.line != "main" {
            body["create_from"] = json!("main");
        } else {
            body["create_empty"] = json!(true);
        }
    }
    let project_url = format!("/api/projects/{}", enc(&link.project));
    let r = http.post_json(&format!("{project_url}/uploads"), &body)?;
    if !r.ok() {
        return Err(r.error());
    }
    let session = Session {
        http,
        id: r.body["id"]
            .as_str()
            .ok_or_else(|| ClientError::Server {
                status: r.status,
                message: "the server gave no upload id".into(),
            })?
            .to_owned(),
        done: false,
    };
    Ok((session, r.body["head"].as_str().map(str::to_owned)))
}

/// What the server said about the folder's files.
struct Declared {
    /// Paths still to send.
    need: HashSet<String>,
    /// Files this session already received, in an attempt that was cut off.
    staged: u64,
    staged_bytes: u64,
}

/// Tells the server what we have; it adopts what it already holds and names what it lacks.
fn declare_all(
    http: &Http,
    sid: &str,
    hashed: &[Hashed],
    report: &mut Report,
) -> ClientResult<Declared> {
    let mut declared = Declared {
        need: HashSet::new(),
        staged: 0,
        staged_bytes: 0,
    };
    for batch in hashed.chunks(DECLARE_BATCH) {
        let files: Vec<Value> = batch
            .iter()
            .map(|h| json!({ "path": h.rel, "size": h.size, "file_hash": h.hash }))
            .collect();
        let r = http.post_json(
            &format!("/api/uploads/{sid}/declare"),
            &json!({ "files": files }),
        )?;
        if !r.ok() {
            return Err(r.error());
        }
        let rejected = strings(&r.body, "rejected");
        if !rejected.is_empty() {
            return Err(ClientError::Invalid(format!(
                "the server refused some names:\n  {}",
                rejected.join("\n  ")
            )));
        }
        report.reused_bytes += field_u64(&r.body, "have_bytes");
        declared.need.extend(strings(&r.body, "need"));
        declared.staged += field_u64(&r.body, "staged");
        declared.staged_bytes += field_u64(&r.body, "staged_bytes");
    }
    Ok(declared)
}

/// Asks what the version would look like, records the counts in `report`, and says whether
/// there is anything to commit. Errors if the server sees problems.
fn summarize_upload(http: &Http, sid: &str, report: &mut Report) -> ClientResult<bool> {
    let sum = http.get(&format!("/api/uploads/{sid}?mode=replace"))?;
    if !sum.ok() {
        return Err(sum.error());
    }
    let problems = strings(&sum.body, "problems");
    if !problems.is_empty() {
        return Err(ClientError::Invalid(format!(
            "this folder can't be saved yet:\n  {}",
            problems.join("\n  ")
        )));
    }
    report.added = field_u64(&sum.body, "added");
    report.modified = field_u64(&sum.body, "modified");
    report.removed = field_u64(&sum.body, "removed");
    report.removed_paths = strings(&sum.body, "removed_paths");
    report.unchanged = field_u64(&sum.body, "unchanged");
    Ok(sum.body["can_commit"] == json!(true))
}

/// Refuses a sync that would lose most of the files: usually an unplugged drive or a wrong path
/// rather than an intended deletion. `lost` counts files whose content is really gone; a file that
/// only moved or was renamed is not lost (see [`files_lost`]).
fn refuse_mass_removal(report: &Report, lost: u64, folder_empty: bool) -> ClientResult<()> {
    let before = report.unchanged + report.modified + report.removed;
    if lost > 0 && (folder_empty || (lost >= BIG_REMOVAL && lost * 2 > before)) {
        return Err(ClientError::Refused(format!(
            "this would remove {lost} of {before} files from the synced version. That looks like a missing or \
             emptied folder (is a drive unplugged, or is the folder path wrong?). Files that were only moved \
             or renamed are not counted. Nothing was changed. If it is really what you want, run again with \
             --force."
        )));
    }
    Ok(())
}

/// How many files of the version being replaced have really gone: not at their old path, and not
/// anywhere else in the folder under the same content. A moved or renamed file is still here.
fn count_lost(base: &[Entry], local: &[Hashed]) -> u64 {
    let paths: HashSet<&str> = local.iter().map(|h| h.rel.as_str()).collect();
    let contents: HashSet<&str> = local.iter().map(|h| h.hash.as_str()).collect();
    base.iter()
        .filter(|e| !paths.contains(e.path.as_str()) && !contents.contains(e.hash.as_str()))
        .count() as u64
}

/// The number the removal guard should judge. By path, reorganizing a folder looks like removing
/// every file, so when the guard could trip it looks at what the previous version held and counts
/// only content that is gone. If that version can't be read, the path count stands (the cautious
/// answer).
fn files_lost(http: &Http, link: &Link, base: &str, local: &[Hashed], report: &Report) -> u64 {
    if report.removed < BIG_REMOVAL || base.is_empty() || local.is_empty() {
        return report.removed;
    }
    match super::down::fetch_manifest(http, &link.project, base) {
        Ok(previous) => count_lost(&previous, local),
        Err(_) => report.removed,
    }
}

/// Remembers the new version (and the line, if the server branched) after a commit.
fn record_commit(link: &mut Link, body: &Value, report: &mut Report) {
    let snapshot = body["snapshot"].as_str().map(str::to_owned);
    let line = body["line"].as_str().unwrap_or(&link.line).to_owned();
    report.branched = body["branched"] == json!(true);
    if report.branched {
        // The line had moved on. From here this folder follows its own new line, so the other
        // work stays exactly where it is and the next sync's base matches again.
        link.line = line.clone();
    }
    report.line = line;
    link.last_synced = snapshot.clone();
    link.last_synced_at = Some(super::now_secs());
    report.snapshot = snapshot;
}

/// A purge on the server rewrites versions and so changes their ids. If the version this folder
/// last matched was one of them, move the memory to its replacement so the folder is not
/// mistaken for out of date. Best effort: on any problem the old id is kept (and the server
/// still recognises it when a commit names it as its base).
pub(super) fn follow_purges(http: &Http, link: &mut Link) {
    let Some(last) = link.last_synced.clone() else {
        return;
    };
    let url = format!("/api/projects/{}/alias?id={last}", enc(&link.project));
    if let Ok(r) = http.get(&url) {
        if let Some(now) = r.ok().then(|| r.body["id"].as_str()).flatten() {
            if now != last {
                link.last_synced = Some(now.to_owned());
            }
        }
    }
}

/// True when the line's head is not the version this folder last matched.
fn line_moved(link: &Link, head: Option<&str>) -> bool {
    link.last_synced
        .as_deref()
        .is_some_and(|synced| head.is_some_and(|h| h != synced))
}

fn human(bytes: u64) -> String {
    let mut v = bytes as f64;
    for unit in ["B", "KB", "MB", "GB", "TB"] {
        if v < 1024.0 || unit == "TB" {
            return if unit == "B" {
                format!("{bytes} B")
            } else {
                format!("{v:.1} {unit}")
            };
        }
        v /= 1024.0;
    }
    unreachable!()
}

pub fn human_bytes(bytes: u64) -> String {
    human(bytes)
}

fn backoff(attempt: u32) -> Duration {
    Duration::from_millis((500u64 << attempt.min(5)).min(15_000))
}

fn upload_all(
    http: &Http,
    sid: &str,
    files: &[&Hashed],
    already: (u64, u64),
    quiet: bool,
    progress: &Progress,
) -> ClientResult<()> {
    if files.is_empty() {
        return Ok(());
    }
    progress.set_total(
        files.len() as u64 + already.0,
        files.iter().map(|f| f.size).sum::<u64>() + already.1,
    );
    let next = AtomicUsize::new(0);
    let done = AtomicUsize::new(0);
    let sent = AtomicU64::new(0);
    let errors: Mutex<Vec<ClientError>> = Mutex::new(Vec::new());
    let failed =
        |errs: &Mutex<Vec<ClientError>>| !errs.lock().unwrap_or_else(|e| e.into_inner()).is_empty();
    std::thread::scope(|s| {
        for _ in 0..UPLOAD_THREADS.min(files.len()) {
            s.spawn(|| loop {
                let i = next.fetch_add(1, Ordering::SeqCst);
                if i >= files.len() || failed(&errors) {
                    break;
                }
                let f = files[i];
                progress.start_file(&f.rel);
                match upload_one(http, sid, f) {
                    Ok(()) => {
                        progress.add_bytes(f.size);
                        progress.finish_file(&f.rel);
                        sent.fetch_add(f.size, Ordering::Relaxed);
                        let n = done.fetch_add(1, Ordering::SeqCst) + 1;
                        if !quiet
                            && (n.is_multiple_of(25)
                                || f.size >= PIECE_THRESHOLD
                                || n == files.len())
                        {
                            eprintln!(
                                "  {n} of {} files sent ({})",
                                files.len(),
                                human(sent.load(Ordering::Relaxed))
                            );
                        }
                    }
                    Err(e) => errors.lock().unwrap_or_else(|e| e.into_inner()).push(e),
                }
            });
        }
    });
    let mut errs = errors.into_inner().unwrap_or_else(|e| e.into_inner());
    if errs.is_empty() {
        return Ok(());
    }
    // One error, of the first one's kind, listing them all.
    let all: Vec<String> = errs.iter().map(ToString::to_string).collect();
    Err(errs.swap_remove(0).map_message(|_| all.join("\n")))
}

enum Sent {
    /// The server's project rules ignore this file.
    Skipped,
    /// The hash the server computed, if the reply that carried it arrived.
    Hash(Option<String>),
}

fn changed(rel: &str) -> ClientError {
    ClientError::Local(format!(
        "{rel} changed while it was being synced; it will be picked up next time (nothing was saved)"
    ))
}

fn cannot_read(f: &Hashed, e: std::io::Error) -> ClientError {
    ClientError::local(
        format!("cannot read {}", f.rel),
        crate::platform::io_text(&e),
    )
}

fn unchanged_since_hashing(f: &Hashed) -> ClientResult<()> {
    let meta = fs::metadata(&f.abs).map_err(|e| cannot_read(f, e))?;
    if meta.len() != f.size || scan::mtime_ns(&meta) != f.mtime_ns {
        return Err(changed(&f.rel));
    }
    Ok(())
}

fn upload_one(http: &Http, sid: &str, f: &Hashed) -> ClientResult<()> {
    unchanged_since_hashing(f)?;
    let sent = if f.size >= PIECE_THRESHOLD {
        upload_in_pieces(http, sid, f)?
    } else {
        upload_whole(http, sid, f)?
    };
    // Neither the bytes the server counted nor the file on disk may differ from what we hashed.
    match sent {
        Sent::Skipped => return Ok(()),
        Sent::Hash(Some(h)) if h != f.hash => return Err(changed(&f.rel)),
        Sent::Hash(_) => {}
    }
    unchanged_since_hashing(f)
}

fn retryable(status: u16) -> bool {
    status >= 500 || status == 408 || status == 429
}

fn upload_whole(http: &Http, sid: &str, f: &Hashed) -> ClientResult<Sent> {
    let url = format!("/api/uploads/{sid}/file?path={}", enc(&f.rel));
    let mut failures = 0;
    loop {
        let file = File::open(&f.abs).map_err(|e| cannot_read(f, e))?;
        let outcome = http.put_file(&url, &file);
        match outcome {
            Ok(r) if r.ok() => {
                if r.body["skipped"] == json!(true) {
                    return Ok(Sent::Skipped);
                }
                return Ok(Sent::Hash(r.body["file_hash"].as_str().map(str::to_owned)));
            }
            Ok(r) if !retryable(r.status) => return Err(r.error().about(&f.rel)),
            Ok(r) => {
                failures += 1;
                if failures > MAX_RETRIES {
                    return Err(r.error().about(&f.rel));
                }
            }
            Err(e) => {
                failures += 1;
                if failures > MAX_RETRIES {
                    return Err(e.about(&f.rel));
                }
            }
        }
        std::thread::sleep(backoff(failures));
    }
}

/// Appends the file piece by piece; after a failure asks the server how much it has and carries on.
fn upload_in_pieces(http: &Http, sid: &str, f: &Hashed) -> ClientResult<Sent> {
    let r = http.post_json(
        &format!("/api/uploads/{sid}/parts"),
        &json!({ "path": f.rel, "size": f.size, "file_hash": f.hash }),
    )?;
    if !r.ok() {
        return Err(r.error().about(&f.rel));
    }
    if r.body["skipped"] == json!(true) {
        return Ok(Sent::Skipped);
    }
    let part = r.body["part"]
        .as_str()
        .ok_or_else(|| ClientError::Server {
            status: r.status,
            message: "the server gave no part id".into(),
        })?
        .to_owned();
    let mut offset = field_u64(&r.body, "offset");
    let mut file = File::open(&f.abs).map_err(|e| cannot_read(f, e))?;
    let mut failures = 0;
    while offset < f.size {
        let end = (offset + PIECE_SIZE).min(f.size);
        let mut buf = vec![
            0u8;
            usize::try_from(end - offset)
                .map_err(|e| ClientError::Local(e.to_string()))?
        ];
        file.seek(SeekFrom::Start(offset))
            .and_then(|_| file.read_exact(&mut buf))
            .map_err(|e| cannot_read(f, e))?;
        let url = format!("/api/uploads/{sid}/parts/{part}?offset={offset}");
        match http.patch_bytes(&url, &buf) {
            Ok(r) if r.ok() => {
                offset = r.body["offset"].as_u64().unwrap_or(end);
                failures = 0;
                continue;
            }
            // The server knows better where we are (a retry after a lost reply).
            Ok(r) if r.status == 409 && r.body["offset"].is_u64() => {
                offset = field_u64(&r.body, "offset");
                continue;
            }
            Ok(r) if !retryable(r.status) => return Err(r.error().about(&f.rel)),
            _ => {}
        }
        failures += 1;
        if failures > MAX_RETRIES {
            return Err(ClientError::Unreachable(format!(
                "{}: the connection keeps failing",
                f.rel
            )));
        }
        std::thread::sleep(backoff(failures));
        if let Ok(s) = http.get(&format!("/api/uploads/{sid}/parts/{part}")) {
            if s.ok() {
                offset = field_u64(&s.body, "offset");
            }
        }
    }
    finish_part(http, sid, &part, &f.rel)
}

/// Safe to repeat: if an earlier attempt succeeded and only its reply was lost, the part is gone
/// (404), which means it is done.
fn finish_part(http: &Http, sid: &str, part: &str, rel: &str) -> ClientResult<Sent> {
    let mut failures = 0;
    loop {
        match http.post_json(
            &format!("/api/uploads/{sid}/parts/{part}/finish"),
            &json!({}),
        ) {
            Ok(r) if r.ok() => {
                return Ok(Sent::Hash(r.body["file_hash"].as_str().map(str::to_owned)))
            }
            Ok(r) if r.status == 404 && failures > 0 => return Ok(Sent::Hash(None)),
            Ok(r) if !retryable(r.status) => return Err(r.error().about(rel)),
            _ => {}
        }
        failures += 1;
        if failures > MAX_RETRIES {
            return Err(ClientError::Unreachable(format!(
                "{rel}: could not finish the upload"
            )));
        }
        std::thread::sleep(backoff(failures));
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn behind_only_when_the_line_moved_past_what_this_folder_matched() {
        let mut link = Link {
            dir: "/x".into(),
            server: "s".into(),
            project: "p".into(),
            line: "l".into(),
            last_synced: Some("aa".into()),
            last_synced_at: None,
        };
        assert!(!line_moved(&link, Some("aa")), "same head: up to date");
        assert!(line_moved(&link, Some("bb")), "head moved on");
        assert!(!line_moved(&link, None), "no head to compare");
        link.last_synced = None;
        assert!(
            !line_moved(&link, Some("bb")),
            "never synced: nothing to be behind"
        );
    }

    use super::*;

    fn entry(path: &str, hash: &str) -> Entry {
        Entry {
            path: path.into(),
            size: 1,
            hash: hash.into(),
            executable: false,
        }
    }

    fn here(rel: &str, hash: &str) -> Hashed {
        Hashed {
            rel: rel.into(),
            abs: rel.into(),
            size: 1,
            mtime_ns: 0,
            hash: hash.into(),
        }
    }

    #[test]
    fn moved_and_renamed_files_are_not_lost_but_missing_content_is() {
        let base = [
            entry("a.mp3", "h1"),
            entry("b.mp3", "h2"),
            entry("c.mp3", "h3"),
        ];
        // a moved, b renamed, c gone.
        let local = [here("sorted/a.mp3", "h1"), here("b-final.mp3", "h2")];
        assert_eq!(count_lost(&base, &local), 1);
        // Everything where it was: nothing lost.
        let same = [
            here("a.mp3", "h1"),
            here("b.mp3", "h2"),
            here("c.mp3", "h3"),
        ];
        assert_eq!(count_lost(&base, &same), 0);
        // An emptied folder loses everything.
        assert_eq!(count_lost(&base, &[]), 3);
    }

    #[test]
    fn sizes_read_naturally() {
        assert_eq!(human(0), "0 B");
        assert_eq!(human(1023), "1023 B");
        assert_eq!(human(1024), "1.0 KB");
        assert_eq!(human(5 * 1024 * 1024 + 512 * 1024), "5.5 MB");
        assert_eq!(human(3 * 1024 * 1024 * 1024), "3.0 GB");
    }

    #[test]
    fn retries_back_off_but_never_wait_long() {
        let waits: Vec<_> = (1..10).map(|n| backoff(n).as_millis()).collect();
        assert!(waits.windows(2).all(|w| w[0] <= w[1]));
        assert_eq!(*waits.last().unwrap(), 15_000);
        assert!(retryable(500) && retryable(503) && retryable(429) && retryable(408));
        assert!(!retryable(400) && !retryable(404) && !retryable(409) && !retryable(422));
    }

    #[test]
    fn a_held_sync_lock_shows_busy_to_other_processes_until_released() {
        let d = tempfile::tempdir().unwrap();
        let cfg = d.path();
        assert!(!is_busy(cfg, "abc"), "a folder never synced has no mark");
        let held = lock_link(cfg, "abc", "a sync").unwrap();
        assert!(is_busy(cfg, "abc"));
        assert!(!is_busy(cfg, "other"), "only this folder");
        // A second sync of the same folder is still refused, as before.
        assert!(matches!(
            lock_link_waiting(cfg, "abc", "a sync", Duration::ZERO),
            Err(ClientError::Refused(_))
        ));
        drop(held);
        assert!(!is_busy(cfg, "abc"));
    }

    #[test]
    fn a_refused_sync_says_who_holds_the_folder() {
        let d = tempfile::tempdir().unwrap();
        let cfg = d.path();
        let _held = lock_link(cfg, "abc", "bringing in the node's version").unwrap();
        let Err(ClientError::Refused(msg)) =
            lock_link_waiting(cfg, "abc", "a plan preview", Duration::from_millis(300))
        else {
            panic!("the second lock is refused");
        };
        assert!(msg.contains("bringing in the node's version"), "{msg}");
        assert!(
            msg.contains(&format!("process {}", std::process::id())),
            "{msg}"
        );
    }

    /// The plan page used to fail when opened while a bring-in was writing its last files.
    #[test]
    fn a_sync_waits_for_one_that_is_just_finishing() {
        let d = tempfile::tempdir().unwrap();
        let cfg = d.path().to_owned();
        let held = lock_link(&cfg, "abc", "a sync").unwrap();
        let t = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(400));
            drop(held);
        });
        let started = std::time::Instant::now();
        let got = lock_link_waiting(&cfg, "abc", "a plan preview", Duration::from_secs(5));
        assert!(got.is_ok(), "waited instead of refusing");
        assert!(started.elapsed() >= Duration::from_millis(300));
        t.join().unwrap();
    }

    #[test]
    fn holder_notes_read_back_and_old_lock_files_are_tolerated() {
        let h = Holder {
            what: "a sync".into(),
            process: "stemma watch".into(),
            pid: 42,
            started: 1_794_455_098,
        };
        assert_eq!(Holder::parse(&h.to_line()), Some(h));
        assert_eq!(Holder::parse(""), None);
        let d = tempfile::tempdir().unwrap();
        let empty = d.path().join("link-x.lock");
        std::fs::write(&empty, "").unwrap();
        assert_eq!(holder_text(&empty), "started by another stemma process");
    }
}
