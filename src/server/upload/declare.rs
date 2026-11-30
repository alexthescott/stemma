//! Learning which announced files the store already holds, so they aren't sent.

use super::super::error::{ApiError, ApiResult};
use super::super::session::Session;
use super::super::AppState;
use super::{classify, snapshot_of, with_upload, Staged, Verdict, MAX_FILES_PER_UPLOAD};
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
