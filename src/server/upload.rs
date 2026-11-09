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
use crate::repo::{Access, Repo, RepoError};
use crate::store::{ingest_reader, BlobStore, StoreError};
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
/// Most bytes one zip may expand to, and the most it may expand relative to its own size once
/// it is big enough for that to matter. Stops a few-megabyte zip of zeros from costing hours of
/// hashing and, with varied content, the whole disk.
const MAX_UNPACKED_BYTES: u64 = 4 << 40;
const MAX_EXPANSION_RATIO: u64 = 1000;
const RATIO_CHECK_FLOOR: u64 = 1 << 30;
/// Most problem messages kept per upload; the rest are only counted.
const MAX_PROBLEMS: usize = 1_000;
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
    /// The whole file's hash, when the client said: a later attempt at the same content carries on.
    file_hash: Option<String>,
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

impl Uploads {
    /// Every chunk that staged (not yet committed) uploads rely on. A permanent project delete
    /// must not remove these, even though no snapshot reaches them yet.
    pub(super) fn staged_chunks(&self) -> std::collections::HashSet<Hash> {
        self.lock()
            .values()
            .flat_map(|u| u.files.values())
            .flat_map(|f| f.chunks.iter().copied())
            .collect()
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
    let permit = state.try_stream_slot().ok_or_else(ApiError::busy)?;
    let (tx, rx) = mpsc::channel::<Bytes>(4);
    let st = state.clone();
    let worker = tokio::task::spawn_blocking(move || {
        let _permit = permit;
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

/// Removes a staging file when dropped, unless disarmed. A handler future is dropped when the
/// client disconnects, which skips any cleanup written after an `.await`.
struct RemoveOnDrop(Option<std::path::PathBuf>);

impl RemoveOnDrop {
    fn disarm(&mut self) {
        self.0 = None;
    }
}

impl Drop for RemoveOnDrop {
    fn drop(&mut self) {
        if let Some(p) = self.0.take() {
            let _ = std::fs::remove_file(p);
        }
    }
}

async fn spool_to_file(state: &AppState, body: Body, dest: std::path::PathBuf) -> ApiResult<()> {
    let permit = state.try_stream_slot().ok_or_else(ApiError::busy)?;
    let (tx, rx) = mpsc::channel::<Bytes>(4);
    let path = dest.clone();
    let mut cleanup = RemoveOnDrop(Some(dest.clone()));
    let worker = tokio::task::spawn_blocking(move || -> io::Result<()> {
        let _permit = permit;
        let mut f = File::create(&path)?;
        io::copy(
            &mut ChannelReader {
                rx,
                cur: Bytes::new(),
            },
            &mut f,
        )?;
        // No fsync: this is a scratch copy that is unpacked and deleted, and a crash just
        // discards it (stale temp files are swept at startup).
        Ok(())
    });
    let pumped = pump(body, tx).await;
    let written = worker.await.map_err(ApiError::internal)?;
    pumped?;
    written.map_err(ApiError::internal)?;
    cleanup.disarm();
    Ok(())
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
    /// Empty folders carried over from the version this upload is added to.
    dirs: Vec<String>,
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
    let dirs = match (mode, base) {
        (Mode::Merge, Some(b)) => crate::repo::fit_dirs(b.dirs().to_vec(), &entries),
        _ => Vec::new(),
    };
    Plan {
        entries,
        dirs,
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
    /// If `line` doesn't exist and there is nothing to start it from, make it empty.
    create_empty: Option<bool>,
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
    let create_empty = body.create_empty.unwrap_or(false);
    let (uid, role) = (sess.user_id, sess.role);
    let (rules, head) = state
        .with_repo(move |r| {
            let pid = r.require(&p, uid, role, Access::Editor)?;
            let exists = r.lines(pid)?.iter().any(|(n, _)| *n == l);
            if !exists {
                match &create_from {
                    Some(from) => {
                        r.fork_line(pid, from, &l)?;
                    }
                    None if create_empty => r.create_empty_line(pid, &l)?,
                    None => return Err(RepoError::NotFound(format!("line {l:?}"))),
                }
            }
            let head = r.line_head(pid, &l)?;
            Ok((r.ignore_rules(pid)?, head))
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
    // `head` is what the line stood at when this upload began: a sync client sends it back as
    // `base` when committing, so a line that moved in the meantime is noticed.
    Ok(Json(json!({
        "id": id,
        "line": line,
        "has_versions": head.is_some(),
        "head": head.map(|h| h.to_hex()),
    })))
}

#[derive(Deserialize)]
pub struct DeclaredFile {
    path: String,
    size: u64,
    file_hash: String,
}

#[derive(Deserialize)]
pub struct DeclareBody {
    files: Vec<DeclaredFile>,
}

/// Most files one `declare` call may carry (keeps requests small; clients send batches).
const MAX_DECLARED_PER_CALL: usize = 5_000;

/// What `declare` found: files adopted from the project as they are, and the rest.
struct Decision {
    adopted: Vec<(String, Staged)>,
    need: Vec<(String, Hash, u64)>,
    skipped: usize,
    rejected: Vec<String>,
}

/// The file lists to consult for what this project already has: `main` first, then the upload's
/// own line, so the line's entries win.
fn known_manifests(
    r: &Repo,
    pid: crate::repo::ProjectId,
    line: &str,
) -> Result<Vec<Hash>, RepoError> {
    let mut heads = Vec::new();
    if let Some(h) = r.line_head(pid, "main").ok().flatten() {
        heads.push(h);
    }
    if let Some(h) = r.line_head(pid, line)? {
        heads.push(h);
    }
    heads
        .iter()
        .map(|h| Ok(r.snapshot(h)?.snapshot.manifest_id))
        .collect()
}

/// The files in these lists, by content, later lists on top.
fn known_files(
    blobs: &dyn BlobStore,
    manifests: &[Hash],
) -> Result<HashMap<Hash, ManifestEntry>, RepoError> {
    let mut known: HashMap<Hash, ManifestEntry> = HashMap::new();
    for id in manifests {
        for e in Manifest::decode(&blobs.get(id)?)?.entries() {
            known.insert(e.file_hash, e.clone());
        }
    }
    Ok(known)
}

/// Sorts declared files into adopted (known, same size, every chunk present), needed, skipped
/// (ignored) and rejected (bad names).
fn sort_declared(
    blobs: &dyn BlobStore,
    rules: &IgnoreRules,
    files: Vec<DeclaredFile>,
    known: &HashMap<Hash, ManifestEntry>,
) -> Result<Decision, RepoError> {
    let mut d = Decision {
        adopted: Vec::new(),
        need: Vec::new(),
        skipped: 0,
        rejected: Vec::new(),
    };
    for f in files {
        let norm = match classify(rules, &f.path) {
            Verdict::Ignored => {
                d.skipped += 1;
                continue;
            }
            Verdict::Bad(msg) => {
                d.rejected.push(msg);
                continue;
            }
            Verdict::Keep(n) => n,
        };
        let Ok(hash) = f.file_hash.parse::<Hash>() else {
            return Err(RepoError::Invalid(format!(
                "{:?}: file_hash must be 64 lowercase hex characters",
                f.path
            )));
        };
        let usable = known
            .get(&hash)
            .filter(|e| e.size == f.size && e.chunks.iter().all(|c| blobs.has(c).unwrap_or(false)));
        match usable {
            Some(e) => d.adopted.push((
                norm,
                Staged {
                    size: e.size,
                    file_hash: e.file_hash,
                    chunks: e.chunks.clone(),
                },
            )),
            None => d.need.push((norm, hash, f.size)),
        }
    }
    Ok(d)
}

/// A sync client says what its folder holds (`path`, `size`, `file_hash`) before sending any
/// bytes. Files this project already has, at the head of the upload's line or of `main`, are
/// adopted into the upload on the spot (renames included, since matching is by content); the
/// answer lists only the files whose bytes the server still needs.
///
/// Only this project's own latest versions are consulted, so a hash can never be used to pull
/// in a file from a project the caller can't see.
pub async fn declare(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
    Path(id): Path<String>,
    Json(body): Json<DeclareBody>,
) -> ApiResult<Json<Value>> {
    if body.files.len() > MAX_DECLARED_PER_CALL {
        return Err(ApiError::bad_request(format!(
            "declare at most {MAX_DECLARED_PER_CALL} files per request"
        )));
    }
    let up = snapshot_of(&state, &id, sess.user_id)?;
    let (uid, role) = (sess.user_id, sess.role);
    let rules = up.rules.clone();
    let (project, line) = (up.project.clone(), up.line.clone());
    let files = body.files;
    let manifests = state
        .with_read(move |r| {
            let pid = r.require(&project, uid, role, Access::Editor)?;
            known_manifests(r, pid, &line)
        })
        .await?;
    // Reading file lists and checking thousands of chunks must not hold up the database.
    let store = state.0.blobs.clone();
    let d = tokio::task::spawn_blocking(move || {
        let known = known_files(&*store, &manifests)?;
        sort_declared(&*store, &rules, files, &known)
    })
    .await
    .map_err(ApiError::internal)?
    .map_err(ApiError::from)?;

    let (have, have_bytes) = (
        d.adopted.len(),
        d.adopted.iter().map(|(_, s)| s.size).sum::<u64>(),
    );
    with_upload(&state, &id, sess.user_id, move |u| {
        // Already received, in an attempt that was cut off: the same content needs no second send.
        let (staged, need): (Vec<_>, Vec<_>) = d.need.into_iter().partition(|(p, hash, size)| {
            u.files
                .get(p)
                .is_some_and(|s| s.file_hash == *hash && s.size == *size)
        });
        let need: Vec<String> = need.into_iter().map(|(p, _, _)| p).collect();
        let staged_bytes: u64 = staged.iter().map(|(_, _, size)| *size).sum();
        let new = d
            .adopted
            .iter()
            .filter(|(p, _)| !u.files.contains_key(p))
            .count()
            + need.iter().filter(|p| !u.files.contains_key(*p)).count();
        if u.files.len() + new > MAX_FILES_PER_UPLOAD {
            return Err(ApiError::bad_request("too many files in one upload"));
        }
        u.skipped += d.skipped;
        u.problems.extend(d.rejected.iter().cloned());
        // A file declared again as changed must not keep an earlier adoption of its old content.
        for p in &need {
            u.files.remove(p);
        }
        for (p, staged) in d.adopted {
            u.files.insert(p, staged);
        }
        Ok(Json(json!({
            "have": have,
            "have_bytes": have_bytes,
            "need": need,
            "staged": staged.len(),
            "staged_bytes": staged_bytes,
            "skipped": d.skipped,
            "rejected": d.rejected,
        })))
    })
}

#[derive(Deserialize)]
pub struct FileParams {
    path: String,
}

/// The size a client announced for a request body (0 when it didn't say).
fn announced_len(h: &axum::http::HeaderMap) -> u64 {
    h.get(axum::http::header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse().ok())
        .unwrap_or(0)
}

pub async fn put_file(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
    Path(id): Path<String>,
    Query(q): Query<FileParams>,
    req: Request,
) -> ApiResult<Json<Value>> {
    let rules = with_upload(&state, &id, sess.user_id, |u| Ok(u.rules.clone()))?;
    let announced = announced_len(req.headers());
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
                if u.problems.len() < MAX_PROBLEMS {
                    u.problems.push(m);
                }
                Ok(())
            })?;
            Err(ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, msg))
        }
        Verdict::Keep(path) => {
            // Refuse before a byte is stored when the file can't fit under the storage limit.
            if let Err(e) = state.reserve_room(announced).await {
                drain(body).await;
                return Err(e);
            }
            let staged = match ingest_stream(&state, body).await {
                Ok(s) => s,
                Err(e) => {
                    state.release_room(announced);
                    return Err(e);
                }
            };
            let size = staged.size;
            let file_hash = staged.file_hash.to_hex();
            let p = path.clone();
            with_upload(&state, &id, sess.user_id, move |u| {
                if u.files.len() >= MAX_FILES_PER_UPLOAD && !u.files.contains_key(&p) {
                    return Err(ApiError::bad_request("too many files in one upload"));
                }
                u.files.insert(p, staged);
                Ok(())
            })?;
            // The hash lets a sync client notice that a file changed while it was being sent.
            Ok(Json(
                json!({ "path": path, "size": size, "file_hash": file_hash }),
            ))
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

/// Why a zip could not be unpacked: it is not acceptable, or the store has no room for it.
enum UnpackError {
    Bad(String),
    NoRoom(ApiError),
}

impl From<String> for UnpackError {
    fn from(m: String) -> Self {
        Self::Bad(m)
    }
}

impl From<&str> for UnpackError {
    fn from(m: &str) -> Self {
        Self::Bad(m.to_owned())
    }
}

impl From<UnpackError> for ApiError {
    fn from(e: UnpackError) -> Self {
        match e {
            UnpackError::Bad(m) => ApiError::bad_request(m),
            UnpackError::NoRoom(e) => e,
        }
    }
}

/// Reads every entry of the zip at `path` into the store. Names are validated like
/// any other upload; entries that would escape the project (`../x`) are problems.
fn unpack_zip(
    blobs: &dyn crate::store::BlobStore,
    path: &FsPath,
    rules: &IgnoreRules,
    reserve: &dyn Fn(u64) -> Result<(), ApiError>,
) -> Result<Unpacked, UnpackError> {
    let file = File::open(path).map_err(|e| e.to_string())?;
    let file_len = file.metadata().map_err(|e| e.to_string())?.len();
    let mut archive = zip::ZipArchive::new(BufReader::new(file))
        .map_err(|e| format!("not a readable zip file: {e}"))?;
    if archive.len() > MAX_FILES_PER_UPLOAD {
        return Err("zip contains too many entries".into());
    }
    let compressed = file_len;

    let mut out = Unpacked {
        files: Vec::new(),
        problems: Vec::new(),
        warnings: Vec::new(),
        skipped: 0,
        stripped_root: None,
    };
    let mut items: Vec<(usize, String)> = Vec::new();
    let mut declared_total = 0u64;
    for i in 0..archive.len() {
        let entry = archive
            .by_index(i)
            .map_err(|e| format!("damaged zip entry: {e}"))?;
        if entry.is_dir() {
            continue;
        }
        declared_total = declared_total.saturating_add(entry.size());
        if declared_total > MAX_UNPACKED_BYTES
            || (declared_total > RATIO_CHECK_FLOOR
                && declared_total / MAX_EXPANSION_RATIO > compressed)
        {
            return Err(
                "this zip expands to far more than its size (or is simply too large); \
                 upload the folder's files directly instead"
                    .into(),
            );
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

    // The archive is charged for what it unpacks to, before a byte of it is hashed or written:
    // its own length (reserved on arrival) says little about a compressed archive.
    reserve(declared_total).map_err(UnpackError::NoRoom)?;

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
                // Never read past what the entry declared, whatever its stream claims.
                let limit = entry.size();
                let rec = ingest_reader(blobs, &mut (&mut entry).take(limit)).map_err(store_err)?;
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
    // The zip is unpacked into the store, so its size is a floor for what it will add.
    let compressed = announced_len(req.headers());
    if let Err(e) = state.reserve_room(compressed).await {
        drain(req.into_body()).await;
        return Err(e);
    }
    let tmp = state.0.tmp_dir.join(format!(
        "upload-{}.zip",
        &super::session::generate_token()[..16]
    ));
    spool_to_file(&state, req.into_body(), tmp.clone()).await?;

    let st = state.clone();
    let unpack_path = tmp.clone();
    let runtime = tokio::runtime::Handle::current();
    let reserved = Arc::new(AtomicU64::new(0));
    let counted = reserved.clone();
    let result = tokio::task::spawn_blocking(move || {
        let reserve = |n: u64| {
            runtime.block_on(st.reserve_room(n))?;
            counted.fetch_add(n, Ordering::Relaxed);
            Ok(())
        };
        let r = unpack_zip(st.blobs(), &unpack_path, &rules, &reserve);
        let _ = std::fs::remove_file(&unpack_path);
        r
    })
    .await
    .map_err(ApiError::internal)?;
    // The archive file is gone now; what it unpacked to is what counts.
    state.release_room(compressed);
    let unpacked = result.map_err(|e| {
        state.release_room(reserved.load(Ordering::Relaxed));
        ApiError::from(e)
    })?;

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
        // Every removed path (capped), so a client can offer to erase them from history too.
        "removed_paths": p.diff.removed.iter().take(20_000).collect::<Vec<_>>(),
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
    /// The version the line stood at when the client worked out its changes (`head` from
    /// creating the upload; empty if the line had no versions). If the line has moved since,
    /// replacing it would silently drop someone else's work, so the commit is refused (409) or,
    /// with `on_mismatch: "branch"`, saved on a new line that starts from `base`. Without
    /// `base` there is no check (a browser upload to the line being looked at).
    base: Option<String>,
    on_mismatch: Option<String>,
}

enum Outcome {
    Problems(Vec<String>),
    NoChanges,
    /// The line moved: its head now (None if the client thought it had versions and it has none).
    Moved(Option<Hash>),
    Done {
        snapshot: Hash,
        diff: Diff,
        line: String,
        branched: bool,
    },
}

/// A commit request, checked.
struct CommitRequest {
    mode: Mode,
    message: String,
    /// `None`: no check. `Some(None)`: the client saw an empty line. `Some(Some(h))`: it saw `h`.
    expected: Option<Option<Hash>>,
    branch_on_mismatch: bool,
}

impl CommitRequest {
    fn parse(body: CommitBody) -> ApiResult<Self> {
        let mode = Mode::parse(body.mode.as_deref())?;
        let message = body.message.unwrap_or_default().trim().to_owned();
        if message.len() > 10_000 {
            return Err(ApiError::bad_request("message is too long"));
        }
        let branch_on_mismatch = match body.on_mismatch.as_deref() {
            None | Some("fail") => false,
            Some("branch") => true,
            Some(other) => {
                return Err(ApiError::bad_request(format!(
                    "on_mismatch must be \"fail\" or \"branch\", not {other:?}"
                )))
            }
        };
        let expected = match body.base.as_deref() {
            None => None,
            Some("") => Some(None),
            Some(hex) => Some(Some(hex.parse::<Hash>().map_err(|_| {
                ApiError::bad_request(
                    "base must be a full snapshot id (64 lowercase hex characters)",
                )
            })?)),
        };
        Ok(Self {
            mode,
            message,
            expected,
            branch_on_mismatch,
        })
    }
}

pub async fn commit(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
    Path(id): Path<String>,
    Json(body): Json<CommitBody>,
) -> ApiResult<Response> {
    let req = CommitRequest::parse(body)?;
    // Claim the session so a double-click can't commit twice; put it back unless it succeeded.
    let up = {
        let mut map = state.0.uploads.lock();
        if !map.get(&id).is_some_and(|u| u.user_id == sess.user_id) {
            return Err(not_found());
        }
        map.remove(&id).ok_or_else(not_found)?
    };
    let up2 = up.clone();
    let outcome = state
        .with_repo(move |r| save_upload(r, &up2, req, &sess))
        .await;
    if !matches!(outcome, Ok(Outcome::Done { .. })) {
        state.0.uploads.lock().insert(id, up);
    }
    outcome_response(outcome?)
}

/// Saves the upload as a new version, unless it has problems, changes nothing, or its line
/// moved (then either refused or, if asked, saved on a new line from the version it was based
/// on).
fn save_upload(
    r: &mut Repo,
    up: &Upload,
    req: CommitRequest,
    sess: &Session,
) -> Result<Outcome, RepoError> {
    // Access may have changed since the upload began.
    let pid = r.require(&up.project, sess.user_id, sess.role, Access::Editor)?;
    let head = r.line_head(pid, &up.line)?;
    // A version the client remembers may have been rewritten by a purge since.
    let expected = match req.expected {
        Some(Some(h)) => Some(Some(r.resolve_alias(h)?)),
        other => other,
    };
    // Work out what the upload is based on, and whether it changes anything, before
    // touching any line. A branch is only created once there is something to save.
    let mut based_on = head;
    let mut branch_from = None;
    if let Some(exp) = expected {
        if exp != head {
            // The line moved since the client looked. Never write over the newer work.
            let (true, Some(from)) = (req.branch_on_mismatch, exp) else {
                return Ok(Outcome::Moved(head));
            };
            // `resolve_in` also proves `from` belongs to this project's history.
            let from = r.resolve_in(pid, &from.to_hex())?;
            based_on = Some(from);
            branch_from = Some(from);
        }
    }
    let base = match based_on {
        Some(head) => Some(r.manifest_of(&head)?),
        None => None,
    };
    let p = plan(base.as_ref(), up, req.mode);
    if !p.problems.is_empty() {
        return Ok(Outcome::Problems(p.problems));
    }
    if !p.diff.changed() {
        return Ok(Outcome::NoChanges);
    }
    let mut target = up.line.clone();
    let mut branched = false;
    if let Some(from) = branch_from {
        let name = diverged_line_name(r, pid, &up.line, &from)?;
        r.fork_line(pid, &from.to_hex(), &name)?;
        target = name;
        branched = true;
    }
    let message = if req.message.is_empty() {
        format!(
            "Uploaded {} file{}",
            up.files.len(),
            if up.files.len() == 1 { "" } else { "s" }
        )
    } else {
        req.message
    };
    let manifest = Manifest::with_dirs(p.entries, p.dirs).map_err(RepoError::from)?;
    let snapshot = r.commit(pid, &target, &manifest, &sess.name, &message)?;
    Ok(Outcome::Done {
        snapshot,
        diff: p.diff,
        line: target,
        branched,
    })
}

/// `<line>-diverged-<first 8 of from>`, with `-2`, `-3`, ... if that line exists already.
fn diverged_line_name(
    r: &Repo,
    pid: crate::repo::ProjectId,
    line: &str,
    from: &Hash,
) -> Result<String, RepoError> {
    let existing: Vec<String> = r.lines(pid)?.into_iter().map(|(n, _)| n).collect();
    let stem = format!("{line}-diverged-{}", &from.to_hex()[..8]);
    Ok((1..)
        .map(|n| {
            if n == 1 {
                stem.clone()
            } else {
                format!("{stem}-{n}")
            }
        })
        .find(|c| !existing.contains(c))
        .expect("an unused name exists"))
}

fn outcome_response(outcome: Outcome) -> ApiResult<Response> {
    match outcome {
        Outcome::Problems(problems) => Ok((
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({ "error": "this upload can't be saved as it is", "problems": problems })),
        )
            .into_response()),
        Outcome::NoChanges => Err(ApiError::new(
            StatusCode::CONFLICT,
            "no changes: this upload matches the current version",
        )),
        Outcome::Moved(head) => Ok((
            StatusCode::CONFLICT,
            Json(json!({
                "error": "the line has changed since this upload started; nothing was saved",
                "head": head.map(|h| h.to_hex()),
            })),
        )
            .into_response()),
        Outcome::Done {
            snapshot,
            diff,
            line,
            branched,
        } => Ok(Json(json!({
            "snapshot": snapshot.to_hex(),
            "line": line,
            "branched": branched,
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
    /// The whole file's hash. With it, a part left by an attempt that was cut off is carried on.
    file_hash: Option<String>,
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
                if u.problems.len() < MAX_PROBLEMS {
                    u.problems.push(m);
                }
                Ok(())
            })?;
            Err(ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, msg))
        }
        Verdict::Keep(path) => {
            let (wanted, size, hash) = (path.clone(), body.size, body.file_hash.clone());
            let earlier = with_upload(&state, &id, sess.user_id, move |u| {
                Ok(hash.as_ref().and_then(|h| {
                    u.parts.iter().find_map(|(id, p)| {
                        (p.path == wanted
                            && p.declared == size
                            && p.file_hash.as_ref() == Some(h)
                            && !p.busy.load(Ordering::SeqCst))
                        .then(|| (id.clone(), p.len.load(Ordering::SeqCst)))
                    })
                }))
            })?;
            if let Some((part, offset)) = earlier {
                return Ok(Json(
                    json!({ "part": part, "offset": offset, "path": path }),
                ));
            }
            state.reserve_room(body.size).await?;
            let part_id = super::session::generate_token()[..24].to_owned();
            let file = state.0.tmp_dir.join(format!("up-{part_id}.part"));
            File::create(&file).map_err(ApiError::internal)?;
            let part = Arc::new(PartFile {
                file,
                path: path.clone(),
                declared: body.size,
                file_hash: body.file_hash,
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

    let permit = state.try_stream_slot().ok_or_else(ApiError::busy)?;
    let (tx, rx) = mpsc::channel::<Bytes>(4);
    let part_file = p.clone();
    let worker = tokio::task::spawn_blocking(move || -> io::Result<u64> {
        let _permit = permit;
        // Write + seek rather than append mode: on Windows an append-only handle may not
        // truncate, and the rollback below needs to.
        let mut f = OpenOptions::new().write(true).open(&part_file.file)?;
        // Start exactly where the server's count says, dropping any stray bytes a failed or
        // abandoned earlier request left past it.
        f.set_len(start)?;
        io::Seek::seek(&mut f, io::SeekFrom::Start(start))?;
        let mut reader = ChannelReader {
            rx,
            cur: Bytes::new(),
        };
        let mut buf = vec![0u8; 256 * 1024];
        let mut written = 0u64;
        let result = (|| -> io::Result<u64> {
            loop {
                let n = reader.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                if start + written + n as u64 > part_file.declared {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "more data than the declared file size",
                    ));
                }
                io::Write::write_all(&mut f, &buf[..n])?;
                written += n as u64;
            }
            Ok(written)
        })();
        if result.is_err() {
            // Undo this request's bytes so a retry at the same offset starts clean.
            let _ = f.set_len(start);
        }
        result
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
    let (path, size, file_hash) = (p.path.clone(), staged.size, staged.file_hash.to_hex());
    with_upload(&state, &id, sess.user_id, move |u| {
        if u.files.len() >= MAX_FILES_PER_UPLOAD && !u.files.contains_key(&path) {
            return Err(ApiError::bad_request("too many files in one upload"));
        }
        u.files.insert(path.clone(), staged);
        u.parts.remove(&part); // the temp file goes with the last reference
        Ok(())
    })?;
    Ok(Json(json!({ "path": p.path, "size": size, "file_hash": file_hash })).into_response())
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
