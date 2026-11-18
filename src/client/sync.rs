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
use super::lock::lock_link;
use super::progress::Progress;
use super::resume;
use super::scan::{self, Hashed};
use super::upload::upload_all;
use crate::ingest::IgnoreRules;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;
use std::time::SystemTime;

const DECLARE_BATCH: usize = 2_000;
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

pub(super) fn field_u64(v: &Value, k: &str) -> u64 {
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

pub(super) fn human(bytes: u64) -> String {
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
}
