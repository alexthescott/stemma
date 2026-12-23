//! Browser uploads: streamed into a per-user staging session, committed as one snapshot; nothing
//! touches a line until `commit`. Staged chunks are unreferenced objects until then; gc's grace
//! period protects them.

use super::error::{ApiError, ApiResult};
use super::session::Session;
use super::AppState;
use crate::ingest::{normalize_relative, windows_problem, IgnoreRules};
use crate::locks::LockOrRecover;
use crate::model::Hash;
use crate::repo::Who;
use crate::repo::{Access, RepoError, UserId};
use crate::server::error::ok_reply;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::{Extension, Json};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::path::Path as FsPath;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

mod committing;
mod declare;
mod diffing;
mod drop;
mod parts;
mod transfer;
mod zipfile;
pub use committing::*;
pub use declare::*;
pub use diffing::*;
pub use drop::{clone_out, clone_out_done, drop_create, drop_finish, Lent};
pub use parts::*;
pub use transfer::*;
pub use zipfile::*;

const MAX_OPEN_UPLOADS: usize = 16;

const UPLOAD_TTL: Duration = Duration::from_secs(12 * 3600);

const MAX_FILES_PER_UPLOAD: usize = 200_000;

/// Absolute and relative to the zip's size, so a few-megabyte zip of zeros can't cost hours of
/// hashing or the disk.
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
    path: String,
    declared: u64,
    /// The whole file's hash, when the client said: a later attempt at the same content carries on.
    file_hash: Option<String>,
    len: AtomicU64,
    busy: AtomicBool,
    /// A `.zip` to unpack when complete. It arrives in pieces because proxies such as Cloudflare
    /// refuse bodies over 100 MB.
    zip: bool,
    /// The room reserved for `declared` bytes is handed back when the part goes without its
    /// bytes being staged (given up, expired, refused). Weak: the part lives inside the state.
    room: std::sync::Weak<super::state::Inner>,
    staged: AtomicBool,
}

impl Drop for PartFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.file);
        if !self.staged.load(Ordering::Acquire) {
            if let Some(inner) = self.room.upgrade() {
                AppState(inner).release_room(self.declared);
            }
        }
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
    user_id: UserId,
    project: String,
    line: String,
    rules: IgnoreRules,
    files: BTreeMap<String, Staged>,
    /// Empty folders a client declared (`declare`'s `dirs`); the latest declaration replaces them.
    dirs: Vec<String>,
    problems: Vec<String>,
    warnings: Vec<String>,
    skipped: usize,
    stripped_root: Option<String>,
    parts: HashMap<String, Arc<PartFile>>,
    /// What finishing each complete part answered, for a client whose reply was lost.
    done_parts: HashMap<String, Value>,
    /// Slots for clones from a sync client on this computer (`drop.rs`).
    drops: HashMap<String, Arc<drop::DropSlot>>,
    created: Instant,
}

impl Upload {
    /// Keeps a received file, unless that would pass the per-upload file limit.
    fn stage(&mut self, path: String, staged: Staged) -> ApiResult<()> {
        self.room_for(std::iter::once(&path))?;
        self.files.insert(path, staged);
        Ok(())
    }

    /// Refuses `paths` when keeping them would pass the per-upload file limit.
    fn room_for<'a>(&self, paths: impl Iterator<Item = &'a String>) -> ApiResult<()> {
        let new = paths.filter(|p| !self.files.contains_key(*p)).count();
        if new > 0 && self.files.len() + new > MAX_FILES_PER_UPLOAD {
            return Err(ApiError::bad_request("too many files in one upload"));
        }
        Ok(())
    }
}

#[derive(Default)]
pub struct Uploads {
    open: Mutex<HashMap<String, Upload>>,
    /// Uploads a commit has claimed and is waiting to save: not open to changes, but their chunks
    /// are still needed.
    saving: Mutex<HashMap<String, Arc<Upload>>>,
}

impl Uploads {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, Upload>> {
        let mut map = self.open.lock_or_recover();
        map.retain(|_, u| u.created.elapsed() < UPLOAD_TTL);
        map
    }
}

impl Uploads {
    /// Every chunk that staged (not yet committed) uploads rely on. A permanent project delete
    /// must not remove these, even though no snapshot reaches them yet. Ask while holding the
    /// database writer: a list taken before waiting for it misses what arrived meanwhile.
    pub(super) fn staged_chunks(&self) -> std::collections::HashSet<Hash> {
        let open = self.lock();
        let saving = self.saving.lock_or_recover();
        open.values()
            .chain(saving.values().map(AsRef::as_ref))
            .flat_map(|u| u.files.values())
            .flat_map(|f| f.chunks.iter().copied())
            .collect()
    }

    /// Takes the upload out of reach of other requests, so a double-click can't save it twice.
    fn claim(&self, id: &str, user: UserId) -> Option<Arc<Upload>> {
        let mut open = self.lock();
        if open.get(id)?.user_id != user {
            return None;
        }
        let up = Arc::new(open.remove(id)?);
        self.saving
            .lock_or_recover()
            .insert(id.to_owned(), up.clone());
        Some(up)
    }

    /// Ends a claim. `put_back` is the upload to leave open for another try.
    fn unclaim(&self, id: &str, put_back: Option<Upload>) {
        let mut open = self.lock();
        self.saving.lock_or_recover().remove(id);
        if let Some(up) = put_back {
            open.insert(id.to_owned(), up);
        }
    }
}

fn not_found() -> ApiError {
    ApiError::not_found("no such upload (it may have expired)")
}

fn skip_ignored(state: &AppState, id: &str, user: UserId) -> ApiResult<Json<Value>> {
    with_upload(state, id, user, |u| {
        u.skipped += 1;
        Ok(())
    })?;
    Ok(Json(json!({ "skipped": true })))
}

fn refuse_bad_name(
    state: &AppState,
    id: &str,
    user: UserId,
    msg: String,
) -> ApiResult<Json<Value>> {
    let noted = msg.clone();
    with_upload(state, id, user, move |u| {
        if u.problems.len() < MAX_PROBLEMS {
            u.problems.push(noted);
        }
        Ok(())
    })?;
    Err(ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, msg))
}

fn with_upload<T>(
    state: &AppState,
    id: &str,
    user: UserId,
    f: impl FnOnce(&mut Upload) -> ApiResult<T>,
) -> ApiResult<T> {
    let mut map = state.0.uploads.lock();
    match map.get_mut(id) {
        Some(u) if u.user_id == user => f(u),
        _ => Err(not_found()),
    }
}

enum Verdict {
    Keep(String),
    Ignored,
    Bad(String),
}

/// Same rules as folder ingest. Ignore rules see the raw name first, so Finder's `Icon\r` is
/// skipped rather than flagged.
fn classify(rules: &IgnoreRules, raw: &str) -> Verdict {
    // The folders a snapshot and a folder sync never read (`ALWAYS_EXCLUDED_DIRS` there), so a synced
    // folder dropped here doesn't bring the copies its syncs set aside.
    let junk = |c: &str| {
        matches!(c, "__MACOSX" | ".stemma" | ".stemma-trash") || crate::ingest::is_system_folder(c)
    };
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

fn snapshot_of(state: &AppState, id: &str, user: UserId) -> ApiResult<Upload> {
    with_upload(state, id, user, |u| Ok(u.clone()))
}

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
            let pid = r.require(&p, Who { user_id: uid, role }, Access::Editor)?;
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
            dirs: Vec::new(),
            parts: HashMap::new(),
            done_parts: HashMap::new(),
            drops: HashMap::new(),
            created: Instant::now(),
        },
    );
    // `head` is what the line stood at when this upload began: a sync client sends it back as
    // `base` when committing, so a line that moved in the meantime is noticed.
    Ok(Json(json!({
        "id": id,
        "line": line,
        "has_versions": head.is_some(),
        "head": head.map(crate::model::Hash::to_hex),
    })))
}

impl From<UnpackError> for ApiError {
    fn from(e: UnpackError) -> Self {
        match e {
            UnpackError::Bad(m) => ApiError::bad_request(m),
            UnpackError::NoRoom(e) => e,
        }
    }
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
    ok_reply()
}

/// Names only the server writes in `tmp/`. What they belong to lives in memory, so nothing can
/// refer to them once it has stopped.
const SERVER_TEMP: [&str; 7] = ["up-", "upload-", "pv-", "drop-", "out-", "cv-", "job-"];

/// A half-written object, clone or backup may belong to a command that is still running.
const ABANDONED_AFTER: Duration = Duration::from_secs(24 * 3600);

/// Clears out what earlier runs left in `tmp/`. Only while no server is running on the store.
pub fn clean_stale_temp_files(tmp: &FsPath) {
    let Ok(entries) = std::fs::read_dir(tmp) else {
        return;
    };
    for e in entries.flatten() {
        let name = e.file_name();
        let name = name.to_string_lossy();
        let old = || {
            let modified = e.metadata().and_then(|m| m.modified()).ok();
            modified
                .and_then(|t| t.elapsed().ok())
                .is_some_and(|age| age > ABANDONED_AFTER)
        };
        if SERVER_TEMP.iter().any(|p| name.starts_with(p)) || (half_written(&name) && old()) {
            if let Err(err) = std::fs::remove_file(e.path()) {
                log_warn!("store", "could not remove the leftover {name}: {err}");
            }
        }
    }
}

/// `<pid>-<n>.tmp` and `.clone` (the blob store), `backup-<pid>-<name>.part`.
fn half_written(name: &str) -> bool {
    if name.starts_with("backup-") {
        return name.ends_with(".part");
    }
    let stem = name
        .strip_suffix(".tmp")
        .or_else(|| name.strip_suffix(".clone"));
    stem.and_then(|s| s.split_once('-'))
        .is_some_and(|(pid, n)| {
            let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
            digits(pid) && digits(n)
        })
}
