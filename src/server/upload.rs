//! Browser uploads: files are streamed into a per-user staging session, then
//! committed as one new snapshot. Nothing touches a line until `commit`.
//!
//! Staged files are already in the chunk store (content-addressed, so a
//! re-upload of unchanged data costs no extra disk); until committed they are
//! unreferenced objects that gc's grace period protects.

use super::error::{ApiError, ApiResult};
use super::session::Session;
use super::AppState;
use crate::ingest::{normalize_relative, validate_paths, windows_problem, IgnoreRules};
use crate::model::{Hash, Manifest, ManifestEntry};
use crate::repo::{Access, RepoError};
use crate::store::{ingest_reader, LooseFileStore, StoreError};
use axum::body::{Body, Bytes};
use axum::extract::{Path, Query, Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::fs::{File, OpenOptions};
use std::io::{self, BufReader, Read};
use std::path::Path as FsPath;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use tokio_stream::StreamExt;

const MAX_OPEN_UPLOADS: usize = 16;
const UPLOAD_TTL: Duration = Duration::from_secs(12 * 3600);
const MAX_FILES_PER_UPLOAD: usize = 200_000;
const EXAMPLES: usize = 20;

#[derive(Clone)]
struct Staged {
    size: u64,
    file_hash: Hash,
    chunks: Vec<Hash>,
}

/// A big file being uploaded in pieces. Lives in `tmp/`; the file is removed when the
/// last reference goes away (upload committed, cancelled, expired, or server restarted).
struct PartFile {
    file: std::path::PathBuf,
    /// Normalized project path this will become.
    path: String,
    declared: u64,
    len: AtomicU64,
    busy: AtomicBool,
}

impl Drop for PartFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.file);
    }
}

/// Only one request at a time may append to a part.
struct PartGuard(Arc<PartFile>);

impl PartGuard {
    fn acquire(part: &Arc<PartFile>) -> Option<Self> {
        part.busy
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok()
            .map(|_| Self(part.clone()))
    }
}

impl Drop for PartGuard {
    fn drop(&mut self) {
        self.0.busy.store(false, Ordering::Release);
    }
}

#[derive(Clone)]
pub struct Upload {
    user_id: i64,
    project: String,
    line: String,
    rules: IgnoreRules,
    files: BTreeMap<String, Staged>,
    problems: Vec<String>,
    warnings: Vec<String>,
    skipped: usize,
    stripped_root: Option<String>,
    parts: HashMap<String, Arc<PartFile>>,
    created: Instant,
}

#[derive(Default)]
pub struct Uploads(Mutex<HashMap<String, Upload>>);

impl Uploads {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, Upload>> {
        let mut map = self.0.lock().unwrap_or_else(|e| e.into_inner());
        map.retain(|_, u| u.created.elapsed() < UPLOAD_TTL);
        map
    }
}

fn not_found() -> ApiError {
    ApiError::not_found("no such upload (it may have expired)")
}

/// Runs `f` on the caller's own upload session.
fn with_upload<T>(
    state: &AppState,
    id: &str,
    user: i64,
    f: impl FnOnce(&mut Upload) -> ApiResult<T>,
) -> ApiResult<T> {
    let mut map = state.0.uploads.lock();
    match map.get_mut(id) {
        Some(u) if u.user_id == user => f(u),
        _ => Err(not_found()),
    }
}

// ---- path classification ----

enum Verdict {
    Keep(String),
    Ignored,
    Bad(String),
}

/// Same rules as folder ingest: ignore junk, normalize to NFC, reject names that
/// cannot exist on every platform. Ignore rules are checked on the raw name first
/// so Finder's `Icon\r` is skipped rather than flagged.
fn classify(rules: &IgnoreRules, raw: &str) -> Verdict {
    let junk = |c: &str| c == "__MACOSX" || c == ".stemma";
    if raw.split('/').any(junk) || rules.is_path_ignored(raw) {
        return Verdict::Ignored;
    }
    let norm = match normalize_relative(raw) {
        Ok(n) => n,
        Err(e) => return Verdict::Bad(e),
    };
    for comp in norm.split('/') {
        if let Some(reason) = windows_problem(comp) {
            return Verdict::Bad(format!(
                "{norm}: component {comp:?} {reason} (invalid on Windows; rename it)"
            ));
        }
    }
    Verdict::Keep(norm)
}

// ---- streaming bridge: async request body -> blocking reader ----

struct ChannelReader {
    rx: mpsc::Receiver<Bytes>,
    cur: Bytes,
}

impl Read for ChannelReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        while self.cur.is_empty() {
            match self.rx.blocking_recv() {
                Some(b) => self.cur = b,
                None => return Ok(0),
            }
        }
        let n = buf.len().min(self.cur.len());
        buf[..n].copy_from_slice(&self.cur.split_to(n));
        Ok(n)
    }
}

async fn pump(body: Body, tx: mpsc::Sender<Bytes>) -> ApiResult<()> {
    let mut stream = body.into_data_stream();
    while let Some(chunk) = stream.next().await {
        let bytes = chunk.map_err(|_| ApiError::bad_request("upload was interrupted"))?;
        if tx.send(bytes).await.is_err() {
            break; // the consumer failed; its error is reported by the caller
        }
    }
    Ok(())
}

async fn drain(body: Body) {
    let mut stream = body.into_data_stream();
    while stream.next().await.is_some() {}
}

async fn ingest_stream(state: &AppState, body: Body) -> ApiResult<Staged> {
    let (tx, rx) = mpsc::channel::<Bytes>(4);
    let st = state.clone();
    let worker = tokio::task::spawn_blocking(move || {
        ingest_reader(
            st.blobs(),
            ChannelReader {
                rx,
                cur: Bytes::new(),
            },
        )
    });
    let pumped = pump(body, tx).await;
    let rec = worker.await.map_err(ApiError::internal)??;
    pumped?;
    Ok(Staged {
        size: rec.size,
        file_hash: rec.file_hash,
        chunks: rec.chunks,
    })
}

async fn spool_to_file(body: Body, dest: std::path::PathBuf) -> ApiResult<()> {
    let (tx, rx) = mpsc::channel::<Bytes>(4);
    let path = dest.clone();
    let worker = tokio::task::spawn_blocking(move || -> io::Result<()> {
        let mut f = File::create(&path)?;
        io::copy(
            &mut ChannelReader {
                rx,
                cur: Bytes::new(),
            },
            &mut f,
        )?;
        f.sync_all()
    });
    let pumped = pump(body, tx).await;
    let written = worker.await.map_err(ApiError::internal)?;
    if let Err(e) = pumped {
        let _ = std::fs::remove_file(&dest);
        return Err(e);
    }
    written.map_err(|e| {
        let _ = std::fs::remove_file(&dest);
        ApiError::internal(e)
    })
}

// ---- plan: what a commit would do ----

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// The new version is exactly what was uploaded (like `stemma snapshot <folder>`).
    Replace,
    /// Uploaded files are added or overwritten; everything else is kept.
    Merge,
}

impl Mode {
    fn parse(s: Option<&str>) -> ApiResult<Self> {
        match s.unwrap_or("replace") {
            "replace" => Ok(Self::Replace),
            "merge" => Ok(Self::Merge),
            other => Err(ApiError::bad_request(format!("unknown mode {other:?}"))),
        }
    }
}

#[derive(Default)]
struct Diff {
    added: Vec<String>,
    modified: Vec<String>,
    removed: Vec<String>,
    unchanged: usize,
}

impl Diff {
    fn changed(&self) -> bool {
        !(self.added.is_empty() && self.modified.is_empty() && self.removed.is_empty())
    }
}

struct Plan {
    entries: Vec<ManifestEntry>,
    diff: Diff,
    problems: Vec<String>,
}

fn plan(base: Option<&Manifest>, up: &Upload, mode: Mode) -> Plan {
    let base_map: HashMap<&str, &ManifestEntry> = base
        .map(|m| m.entries().iter().map(|e| (e.path.as_str(), e)).collect())
        .unwrap_or_default();
    let mut diff = Diff::default();
    let mut entries = Vec::new();
    for (path, st) in &up.files {
        // Browsers can't tell us the executable bit, so keep it when the content is unchanged.
        let (executable, status) = match base_map.get(path.as_str()) {
            None => (false, 0),
            Some(b) if b.file_hash == st.file_hash => (b.executable, 1),
            Some(_) => (false, 2),
        };
        match status {
            0 => diff.added.push(path.clone()),
            1 => diff.unchanged += 1,
            _ => diff.modified.push(path.clone()),
        }
        entries.push(ManifestEntry {
            path: path.clone(),
            size: st.size,
            executable,
            file_hash: st.file_hash,
            chunks: st.chunks.clone(),
        });
    }
    for (path, e) in &base_map {
        if !up.files.contains_key(*path) {
            match mode {
                Mode::Replace => diff.removed.push((*path).to_owned()),
                Mode::Merge => entries.push((*e).clone()),
            }
        }
    }
    diff.removed.sort();
    let all_paths: Vec<String> = entries.iter().map(|e| e.path.clone()).collect();
    let mut problems = up.problems.clone();
    problems.extend(validate_paths(&all_paths).iter().map(ToString::to_string));
    Plan {
        entries,
        diff,
        problems,
    }
}

async fn base_manifest(
    state: &AppState,
    who: super::session::Who,
    up: &Upload,
) -> ApiResult<Option<Manifest>> {
    let (project, line) = (up.project.clone(), up.line.clone());
    state
        .with_repo(move |r| {
            let pid = r.require(&project, who.user_id, who.role, Access::Editor)?;
            match r.line_head(pid, &line)? {
                Some(head) => Ok(Some(r.manifest_of(&head)?)),
                None => Ok(None),
            }
        })
        .await
}

fn snapshot_of(state: &AppState, id: &str, user: i64) -> ApiResult<Upload> {
    with_upload(state, id, user, |u| Ok(u.clone()))
}

// ---- handlers ----

#[derive(Deserialize)]
pub struct CreateBody {
    line: Option<String>,
    /// If `line` doesn't exist yet, start it from this line or snapshot (an editor's
    /// own line is created from `main` the first time they upload).
    create_from: Option<String>,
}

pub async fn create(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
    Path(project): Path<String>,
    Json(body): Json<CreateBody>,
) -> ApiResult<Json<Value>> {
    let line = body.line.unwrap_or_else(|| "main".to_owned());
    let (p, l) = (project.clone(), line.clone());
    let create_from = body.create_from.clone();
    let (uid, role) = (sess.user_id, sess.role);
    let (rules, has_versions) = state
        .with_repo(move |r| {
            let pid = r.require(&p, uid, role, Access::Editor)?;
            let exists = r.lines(pid)?.iter().any(|(n, _)| *n == l);
            if !exists {
                match &create_from {
                    Some(from) => {
                        r.fork_line(pid, from, &l)?;
                    }
                    None => return Err(RepoError::NotFound(format!("line {l:?}"))),
                }
            }
            let head = r.line_head(pid, &l)?;
            Ok((r.ignore_rules(pid)?, head.is_some()))
        })
        .await?;

    let id = super::session::generate_token()[..32].to_owned();
    let mut map = state.0.uploads.lock();
    if map.values().filter(|u| u.user_id == sess.user_id).count() >= MAX_OPEN_UPLOADS {
        return Err(ApiError::new(
            StatusCode::TOO_MANY_REQUESTS,
            "too many unfinished uploads; cancel or finish one first",
        ));
    }
    map.insert(
        id.clone(),
        Upload {
            user_id: sess.user_id,
            project,
            line: line.clone(),
            rules,
            files: BTreeMap::new(),
            problems: Vec::new(),
            warnings: Vec::new(),
            skipped: 0,
            stripped_root: None,
            parts: HashMap::new(),
            created: Instant::now(),
        },
    );
    Ok(Json(
        json!({ "id": id, "line": line, "has_versions": has_versions }),
    ))
}

#[derive(Deserialize)]
pub struct FileParams {
    path: String,
}

pub async fn put_file(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
    Path(id): Path<String>,
    Query(q): Query<FileParams>,
    req: Request,
) -> ApiResult<Json<Value>> {
    let rules = with_upload(&state, &id, sess.user_id, |u| Ok(u.rules.clone()))?;
    let body = req.into_body();
    match classify(&rules, &q.path) {
        Verdict::Ignored => {
            drain(body).await;
            with_upload(&state, &id, sess.user_id, |u| {
                u.skipped += 1;
                Ok(())
            })?;
            Ok(Json(json!({ "skipped": true })))
        }
        Verdict::Bad(msg) => {
            drain(body).await;
            let m = msg.clone();
            with_upload(&state, &id, sess.user_id, move |u| {
                u.problems.push(m);
                Ok(())
            })?;
            Err(ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, msg))
        }
        Verdict::Keep(path) => {
            let staged = ingest_stream(&state, body).await?;
            let size = staged.size;
            let p = path.clone();
            with_upload(&state, &id, sess.user_id, move |u| {
                if u.files.len() >= MAX_FILES_PER_UPLOAD && !u.files.contains_key(&p) {
                    return Err(ApiError::bad_request("too many files in one upload"));
                }
                u.files.insert(p, staged);
                Ok(())
            })?;
            Ok(Json(json!({ "path": path, "size": size })))
        }
    }
}

struct Unpacked {
    files: Vec<(String, Staged)>,
    problems: Vec<String>,
    warnings: Vec<String>,
    skipped: usize,
    stripped_root: Option<String>,
}

fn store_err(e: StoreError) -> String {
    e.to_string()
}

/// Reads every entry of the zip at `path` into the store. Names are validated like
/// any other upload; entries that would escape the project (`../x`) are problems.
fn unpack_zip(
    blobs: &LooseFileStore,
    path: &FsPath,
    rules: &IgnoreRules,
) -> Result<Unpacked, String> {
    let file = File::open(path).map_err(|e| e.to_string())?;
    let mut archive = zip::ZipArchive::new(BufReader::new(file))
        .map_err(|e| format!("not a readable zip file: {e}"))?;
    if archive.len() > MAX_FILES_PER_UPLOAD {
        return Err("zip contains too many entries".into());
    }

    let mut out = Unpacked {
        files: Vec::new(),
        problems: Vec::new(),
        warnings: Vec::new(),
        skipped: 0,
        stripped_root: None,
    };
    let mut items: Vec<(usize, String)> = Vec::new();
    for i in 0..archive.len() {
        let entry = archive
            .by_index(i)
            .map_err(|e| format!("damaged zip entry: {e}"))?;
        if entry.is_dir() {
            continue;
        }
        let raw = entry.name().map_or_else(
            |_| "<name is not valid text>".to_owned(),
            |n| n.into_owned(),
        );
        if entry.encrypted() {
            out.problems
                .push(format!("{raw}: encrypted entries are not supported"));
            continue;
        }
        if entry.unix_mode().is_some_and(|m| m & 0o170000 == 0o120000) {
            out.warnings.push(format!("skipped symlink in zip: {raw}"));
            continue;
        }
        let Some(safe) = entry.enclosed_name() else {
            out.problems.push(format!("unsafe path in zip: {raw:?}"));
            continue;
        };
        let parts: Option<Vec<&str>> = safe.components().map(|c| c.as_os_str().to_str()).collect();
        match parts {
            Some(p) if !p.is_empty() => items.push((i, p.join("/"))),
            _ => out
                .problems
                .push(format!("{raw:?}: name is not valid UTF-8")),
        }
    }

    // Like `stemma snapshot <folder>`, the folder a zip was made from is not part of the paths.
    let is_junk =
        |name: &str| name.split('/').any(|c| c == "__MACOSX") || rules.is_path_ignored(name);
    let roots: std::collections::BTreeSet<&str> = items
        .iter()
        .filter(|(_, n)| !is_junk(n))
        .map(|(_, n)| n.split('/').next().unwrap_or(""))
        .collect();
    let strip = roots.len() == 1
        && items
            .iter()
            .filter(|(_, n)| !is_junk(n))
            .all(|(_, n)| n.contains('/'));
    let root = strip.then(|| roots.iter().next().unwrap().to_string());

    for (i, name) in items {
        let rel = match &root {
            Some(r) => name
                .strip_prefix(&format!("{r}/"))
                .map_or(name.as_str(), |s| s),
            None => name.as_str(),
        };
        match classify(rules, rel) {
            Verdict::Ignored => out.skipped += 1,
            Verdict::Bad(msg) => out.problems.push(msg),
            Verdict::Keep(p) => {
                let mut entry = archive.by_index(i).map_err(|e| e.to_string())?;
                let rec = ingest_reader(blobs, &mut entry).map_err(store_err)?;
                out.files.push((
                    p,
                    Staged {
                        size: rec.size,
                        file_hash: rec.file_hash,
                        chunks: rec.chunks,
                    },
                ));
            }
        }
    }
    out.stripped_root = root;
    Ok(out)
}

pub async fn zip(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
    Path(id): Path<String>,
    req: Request,
) -> ApiResult<Json<Value>> {
    let rules = with_upload(&state, &id, sess.user_id, |u| Ok(u.rules.clone()))?;
    let tmp = state.0.tmp_dir.join(format!(
        "upload-{}.zip",
        &super::session::generate_token()[..16]
    ));
    spool_to_file(req.into_body(), tmp.clone()).await?;

    let st = state.clone();
    let unpack_path = tmp.clone();
    let result = tokio::task::spawn_blocking(move || {
        let r = unpack_zip(st.blobs(), &unpack_path, &rules);
        let _ = std::fs::remove_file(&unpack_path);
        r
    })
    .await
    .map_err(ApiError::internal)?;
    let unpacked = result.map_err(ApiError::bad_request)?;

    let (added, root) = (unpacked.files.len(), unpacked.stripped_root.clone());
    with_upload(&state, &id, sess.user_id, move |u| {
        for (path, staged) in unpacked.files {
            u.files.insert(path, staged);
        }
        u.problems.extend(unpacked.problems);
        u.warnings.extend(unpacked.warnings);
        u.skipped += unpacked.skipped;
        if unpacked.stripped_root.is_some() {
            u.stripped_root = unpacked.stripped_root;
        }
        Ok(())
    })?;
    Ok(Json(json!({ "files": added, "stripped_root": root })))
}

#[derive(Deserialize)]
pub struct ModeParam {
    mode: Option<String>,
}

fn examples(v: &[String]) -> Vec<&String> {
    v.iter().take(EXAMPLES).collect()
}

pub async fn summary(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
    Path(id): Path<String>,
    Query(q): Query<ModeParam>,
) -> ApiResult<Json<Value>> {
    let mode = Mode::parse(q.mode.as_deref())?;
    let up = snapshot_of(&state, &id, sess.user_id)?;
    let base = base_manifest(&state, sess.who(), &up).await?;
    let p = plan(base.as_ref(), &up, mode);
    Ok(Json(json!({
        "files": up.files.len(),
        "bytes": up.files.values().map(|f| f.size).sum::<u64>(),
        "skipped": up.skipped,
        "warnings": up.warnings,
        "stripped_root": up.stripped_root,
        "line": up.line,
        "added": p.diff.added.len(),
        "modified": p.diff.modified.len(),
        "unchanged": p.diff.unchanged,
        "removed": p.diff.removed.len(),
        "examples": {
            "added": examples(&p.diff.added),
            "modified": examples(&p.diff.modified),
            "removed": examples(&p.diff.removed),
        },
        "problems": p.problems,
        "can_commit": p.problems.is_empty() && p.diff.changed(),
    })))
}

pub async fn abort(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let mut map = state.0.uploads.lock();
    if map.get(&id).is_some_and(|u| u.user_id == sess.user_id) {
        map.remove(&id);
    }
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
pub struct CommitBody {
    message: Option<String>,
    mode: Option<String>,
}

enum Outcome {
    Problems(Vec<String>),
    NoChanges,
    Done { snapshot: Hash, diff: Diff },
}

pub async fn commit(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
    Path(id): Path<String>,
    Json(body): Json<CommitBody>,
) -> ApiResult<Response> {
    let mode = Mode::parse(body.mode.as_deref())?;
    let message = body.message.unwrap_or_default().trim().to_owned();
    if message.len() > 10_000 {
        return Err(ApiError::bad_request("message is too long"));
    }

    // Claim the session so a double-click can't commit twice; put it back unless it succeeded.
    let up = {
        let mut map = state.0.uploads.lock();
        match map.get(&id) {
            Some(u) if u.user_id == sess.user_id => map.remove(&id).unwrap(),
            _ => return Err(not_found()),
        }
    };
    let author = sess.name.clone();
    let up2 = up.clone();
    let (uid, role) = (sess.user_id, sess.role);
    let outcome = state
        .with_repo(move |r| {
            // Access may have changed since the upload began.
            let pid = r.require(&up2.project, uid, role, Access::Editor)?;
            let base = match r.line_head(pid, &up2.line)? {
                Some(head) => Some(r.manifest_of(&head)?),
                None => None,
            };
            let p = plan(base.as_ref(), &up2, mode);
            if !p.problems.is_empty() {
                return Ok(Outcome::Problems(p.problems));
            }
            if !p.diff.changed() {
                return Ok(Outcome::NoChanges);
            }
            let message = if message.is_empty() {
                format!(
                    "Uploaded {} file{}",
                    up2.files.len(),
                    if up2.files.len() == 1 { "" } else { "s" }
                )
            } else {
                message
            };
            let manifest = Manifest::new(p.entries).map_err(RepoError::from)?;
            let snapshot = r.commit(pid, &up2.line, &manifest, &author, &message)?;
            Ok(Outcome::Done {
                snapshot,
                diff: p.diff,
            })
        })
        .await;

    let restore = |state: &AppState, id: &str, up: Upload| {
        state.0.uploads.lock().insert(id.to_owned(), up);
    };
    match outcome {
        Err(e) => {
            restore(&state, &id, up);
            Err(e)
        }
        Ok(Outcome::Problems(problems)) => {
            restore(&state, &id, up);
            Ok((
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(
                    json!({ "error": "this upload can't be saved as it is", "problems": problems }),
                ),
            )
                .into_response())
        }
        Ok(Outcome::NoChanges) => {
            restore(&state, &id, up);
            Err(ApiError::new(
                StatusCode::CONFLICT,
                "no changes: this upload matches the current version",
            ))
        }
        Ok(Outcome::Done { snapshot, diff }) => Ok(Json(json!({
            "snapshot": snapshot.to_hex(),
            "added": diff.added.len(),
            "modified": diff.modified.len(),
            "removed": diff.removed.len(),
            "unchanged": diff.unchanged,
        }))
        .into_response()),
    }
}

// ---- resumable uploads: a big file arrives in pieces and survives dropped connections ----

#[derive(Deserialize)]
pub struct PartInit {
    path: String,
    size: u64,
}

pub async fn part_create(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
    Path(id): Path<String>,
    Json(body): Json<PartInit>,
) -> ApiResult<Json<Value>> {
    let rules = with_upload(&state, &id, sess.user_id, |u| Ok(u.rules.clone()))?;
    match classify(&rules, &body.path) {
        Verdict::Ignored => {
            with_upload(&state, &id, sess.user_id, |u| {
                u.skipped += 1;
                Ok(())
            })?;
            Ok(Json(json!({ "skipped": true })))
        }
        Verdict::Bad(msg) => {
            let m = msg.clone();
            with_upload(&state, &id, sess.user_id, move |u| {
                u.problems.push(m);
                Ok(())
            })?;
            Err(ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, msg))
        }
        Verdict::Keep(path) => {
            let part_id = super::session::generate_token()[..24].to_owned();
            let file = state.0.tmp_dir.join(format!("up-{part_id}.part"));
            File::create(&file).map_err(ApiError::internal)?;
            let part = Arc::new(PartFile {
                file,
                path: path.clone(),
                declared: body.size,
                len: AtomicU64::new(0),
                busy: AtomicBool::new(false),
            });
            let pid = part_id.clone();
            with_upload(&state, &id, sess.user_id, move |u| {
                if u.parts.len() >= 64 {
                    return Err(ApiError::bad_request(
                        "too many unfinished files in this upload",
                    ));
                }
                u.parts.insert(pid, part);
                Ok(())
            })?;
            Ok(Json(json!({ "part": part_id, "offset": 0, "path": path })))
        }
    }
}

fn find_part(state: &AppState, id: &str, user: i64, part: &str) -> ApiResult<Arc<PartFile>> {
    with_upload(state, id, user, |u| {
        u.parts
            .get(part)
            .cloned()
            .ok_or_else(|| ApiError::not_found("no such partial upload"))
    })
}

pub async fn part_status(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
    Path((id, part)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    let p = find_part(&state, &id, sess.user_id, &part)?;
    Ok(Json(
        json!({ "offset": p.len.load(Ordering::Acquire), "size": p.declared }),
    ))
}

#[derive(Deserialize)]
pub struct AppendParams {
    offset: u64,
}

fn out_of_step(offset: u64, message: &str) -> Response {
    (
        StatusCode::CONFLICT,
        Json(json!({ "error": message, "offset": offset })),
    )
        .into_response()
}

/// Appends the request body at `offset`. If the client's idea of the offset is stale
/// (a retry after a dropped connection), the answer says where to resume from.
pub async fn part_append(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
    Path((id, part)): Path<(String, String)>,
    Query(q): Query<AppendParams>,
    req: Request,
) -> ApiResult<Response> {
    let p = find_part(&state, &id, sess.user_id, &part)?;
    let Some(_guard) = PartGuard::acquire(&p) else {
        return Ok(out_of_step(
            p.len.load(Ordering::Acquire),
            "another request is still writing this file",
        ));
    };
    let start = p.len.load(Ordering::Acquire);
    if q.offset != start {
        return Ok(out_of_step(
            start,
            "offset does not match what the server has",
        ));
    }

    let (tx, rx) = mpsc::channel::<Bytes>(4);
    let part_file = p.clone();
    let worker = tokio::task::spawn_blocking(move || -> io::Result<u64> {
        let mut f = OpenOptions::new().append(true).open(&part_file.file)?;
        let mut reader = ChannelReader {
            rx,
            cur: Bytes::new(),
        };
        let mut buf = vec![0u8; 256 * 1024];
        let mut written = 0u64;
        loop {
            let n = reader.read(&mut buf)?;
            if n == 0 {
                break;
            }
            if start + written + n as u64 > part_file.declared {
                // Undo this request's bytes so a corrected retry starts clean.
                f.set_len(start)?;
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "more data than the declared file size",
                ));
            }
            io::Write::write_all(&mut f, &buf[..n])?;
            written += n as u64;
        }
        Ok(written)
    });
    let pumped = pump(req.into_body(), tx).await;
    let written = worker.await.map_err(ApiError::internal)?;
    let written = match written {
        Ok(n) => n,
        Err(e) if e.kind() == io::ErrorKind::InvalidData => {
            return Err(ApiError::bad_request(e.to_string()))
        }
        Err(e) if e.kind() == io::ErrorKind::StorageFull => {
            return Err(ApiError::new(
                StatusCode::INSUFFICIENT_STORAGE,
                "the server's disk is full",
            ))
        }
        Err(e) => return Err(ApiError::internal(e)),
    };
    if let Err(e) = pumped {
        // The connection dropped mid-request: keep what arrived, tell nobody (nobody is listening).
        p.len.fetch_add(written, Ordering::AcqRel);
        return Err(e);
    }
    let new_len = p.len.fetch_add(written, Ordering::AcqRel) + written;
    Ok(Json(json!({ "offset": new_len })).into_response())
}

pub async fn part_finish(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
    Path((id, part)): Path<(String, String)>,
) -> ApiResult<Response> {
    let p = find_part(&state, &id, sess.user_id, &part)?;
    let Some(_guard) = PartGuard::acquire(&p) else {
        return Ok(out_of_step(
            p.len.load(Ordering::Acquire),
            "another request is still writing this file",
        ));
    };
    let have = p.len.load(Ordering::Acquire);
    if have != p.declared {
        return Ok(out_of_step(have, "the file is not complete yet"));
    }
    let st = state.clone();
    let part_file = p.clone();
    let rec = tokio::task::spawn_blocking(move || {
        let f = File::open(&part_file.file).map_err(ApiError::internal)?;
        ingest_reader(st.blobs(), BufReader::new(f)).map_err(ApiError::from)
    })
    .await
    .map_err(ApiError::internal)?
    .map_err(|e: ApiError| e)?;
    let staged = Staged {
        size: rec.size,
        file_hash: rec.file_hash,
        chunks: rec.chunks,
    };
    let (path, size) = (p.path.clone(), staged.size);
    with_upload(&state, &id, sess.user_id, move |u| {
        if u.files.len() >= MAX_FILES_PER_UPLOAD && !u.files.contains_key(&path) {
            return Err(ApiError::bad_request("too many files in one upload"));
        }
        u.files.insert(path.clone(), staged);
        u.parts.remove(&part); // the temp file goes with the last reference
        Ok(())
    })?;
    Ok(Json(json!({ "path": p.path, "size": size })).into_response())
}

pub async fn part_abort(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
    Path((id, part)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    with_upload(&state, &id, sess.user_id, |u| {
        u.parts.remove(&part);
        Ok(())
    })?;
    Ok(Json(json!({ "ok": true })))
}

/// Temp files from uploads that were in flight when the server last stopped. Sessions
/// live in memory only, so nothing can still refer to them.
pub fn clean_stale_temp_files(tmp: &FsPath) {
    let Ok(entries) = std::fs::read_dir(tmp) else {
        return;
    };
    for e in entries.flatten() {
        let name = e.file_name();
        let name = name.to_string_lossy();
        if name.starts_with("up-") || name.starts_with("upload-") || name.starts_with("pv-") {
            let _ = std::fs::remove_file(e.path());
        }
    }
}
