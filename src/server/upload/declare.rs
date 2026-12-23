use super::super::error::{ApiError, ApiResult};
use super::super::session::Session;
use super::super::AppState;
use super::{classify, with_upload, Staged, Verdict, MAX_FILES_PER_UPLOAD};
use crate::ingest::IgnoreRules;
use crate::model::{Hash, Manifest, ManifestEntry};
use crate::repo::Who;
use crate::repo::{Access, Repo, RepoError};
use crate::server::error::blocking;
use crate::store::BlobStore;
use axum::extract::{Path, State};
use axum::{Extension, Json};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;

#[derive(Deserialize)]
pub struct DeclaredFile {
    path: String,
    size: u64,
    file_hash: String,
}

#[derive(Deserialize)]
pub struct DeclareBody {
    files: Option<Vec<DeclaredFile>>,
    /// The folder's empty folders, whole: sending it replaces any earlier list, and leaving it out
    /// leaves the list alone. Why: docs/encoding.md, "Empty folders".
    dirs: Option<Vec<String>>,
}

/// Most files one `declare` call may carry (keeps requests small; clients send batches).
const MAX_DECLARED_PER_CALL: usize = 5_000;

/// Empty folders arrive in one call, because each list replaces the last.
const MAX_DECLARED_DIRS: usize = 50_000;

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

/// By content; later lists win.
fn known_files(
    blobs: &dyn BlobStore,
    manifests: &[Hash],
) -> Result<HashMap<Hash, ManifestEntry>, RepoError> {
    let mut known: HashMap<Hash, ManifestEntry> = HashMap::new();
    for id in manifests {
        for e in Manifest::decode_stored(&blobs.get(id)?, id)?.entries() {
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

fn check_declare_size(body: &DeclareBody) -> ApiResult<()> {
    if body.files.is_none() && body.dirs.is_none() {
        return Err(ApiError::bad_request(
            "declare needs `files`, `dirs` or both",
        ));
    }
    if body
        .files
        .as_ref()
        .is_some_and(|f| f.len() > MAX_DECLARED_PER_CALL)
        || body
            .dirs
            .as_ref()
            .is_some_and(|d| d.len() > MAX_DECLARED_DIRS)
    {
        return Err(ApiError::bad_request(format!(
            "declare at most {MAX_DECLARED_PER_CALL} files per request"
        )));
    }
    Ok(())
}

/// Declared empty folders that are kept, and why each refused one was refused; ignored ones are
/// dropped.
fn sort_dirs(rules: &IgnoreRules, list: Vec<String>) -> (Vec<String>, Vec<String>) {
    let mut kept = Vec::new();
    let mut bad = Vec::new();
    for raw in list {
        match classify(rules, &raw) {
            Verdict::Ignored => {}
            Verdict::Bad(msg) => bad.push(msg),
            Verdict::Keep(norm) => kept.push(norm),
        }
    }
    (kept, bad)
}

/// Files this project already has (head of the upload's line or `main`) are adopted by content,
/// renames included. Only this project's own versions are consulted, so a hash can't pull in a file
/// the caller can't see.
pub async fn declare(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
    Path(id): Path<String>,
    Json(body): Json<DeclareBody>,
) -> ApiResult<Json<Value>> {
    check_declare_size(&body)?;
    let files = body.files.unwrap_or_default();
    // Only these three: a whole copy of the upload would carry every file received so far.
    let (rules, project, line) = with_upload(&state, &id, sess.user_id, |u| {
        Ok((u.rules.clone(), u.project.clone(), u.line.clone()))
    })?;
    let (uid, role) = (sess.user_id, sess.role);
    let dir_rules = rules.clone();
    let declared_dirs = body.dirs;
    let manifests = state
        .with_read(move |r| {
            let pid = r.require(&project, Who { user_id: uid, role }, Access::Editor)?;
            known_manifests(r, pid, &line)
        })
        .await?;
    // Reading file lists and checking thousands of chunks must not hold up the database.
    let store = state.0.blobs.clone();
    let d = blocking(move || {
        let known = known_files(&*store, &manifests)?;
        sort_declared(&*store, &rules, files, &known)
    })
    .await?
    .map_err(ApiError::from)?;

    let (dirs, bad_dirs) = match declared_dirs {
        Some(list) => {
            let (kept, bad) = sort_dirs(&dir_rules, list);
            (Some(kept), bad)
        }
        None => (None, Vec::new()),
    };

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
        u.problems.extend(bad_dirs);
        if let Some(dirs) = dirs {
            u.dirs = dirs;
        }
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
