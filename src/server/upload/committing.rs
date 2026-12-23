use super::super::error::{ApiError, ApiResult};
use super::super::session::Session;
use super::super::AppState;
use super::diffing::{plan, Diff, Mode};
use super::{not_found, Upload};
use crate::model::{Hash, Manifest};
use crate::repo::CommitInfo;
use crate::repo::{Access, Repo, RepoError};
use crate::server::error::{blocking, NO_CHANGES};
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use serde::Deserialize;
use serde_json::json;
use std::collections::HashSet;

#[derive(Deserialize)]
pub struct CommitBody {
    message: Option<String>,
    mode: Option<String>,
    /// The line head the client worked from (empty: no versions). If the line moved, replacing it
    /// would drop someone's work: refused (409), or with `on_mismatch: "branch"` saved on a new
    /// line from `base`. Without `base`, no check.
    base: Option<String>,
    on_mismatch: Option<String>,
}

enum Outcome {
    Problems(Vec<String>),
    NoChanges,
    /// Received files whose content has since left the store: they must be sent again.
    Gone(HashSet<String>),
    /// The line moved: its head now (None if the client thought it had versions and it has none).
    Moved(Option<Hash>),
    Done {
        snapshot: Hash,
        diff: Diff,
        line: String,
        branched: bool,
    },
}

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
    // One flush for every file received, before the database is held.
    let st = state.clone();
    blocking(move || st.blobs().sync_barrier()).await??;
    // Claim the session so a double-click can't commit twice; put it back unless it succeeded.
    let up = state
        .0
        .uploads
        .claim(&id, sess.user_id)
        .ok_or_else(not_found)?;
    // The put-back runs in the blocking task, which finishes even if this request is dropped
    // (the client gave up mid-commit): a failed commit must leave the upload there to retry.
    let st = state.clone();
    let outcome = state
        .with_repo(move |r| {
            // What arrived since; usually nothing.
            let out = match st.blobs().sync_barrier() {
                Ok(()) => save_upload(r, &up, req, &sess),
                Err(e) => Err(e.into()),
            };
            let put_back = match &out {
                Ok(Outcome::Done { .. }) => None,
                Ok(Outcome::Gone(paths)) => {
                    let mut left = (*up).clone();
                    left.files.retain(|p, _| !paths.contains(p));
                    Some(left)
                }
                _ => Some((*up).clone()),
            };
            st.0.uploads.unclaim(&id, put_back);
            out
        })
        .await;
    outcome_response(outcome?)
}

fn save_upload(
    r: &mut Repo,
    up: &Upload,
    req: CommitRequest,
    sess: &Session,
) -> Result<Outcome, RepoError> {
    // Access may have changed since the upload began.
    let pid = r.require(&up.project, sess.who(), Access::Editor)?;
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
    let gone = gone_files(r, up, &p.diff)?;
    if !gone.is_empty() {
        return Ok(Outcome::Gone(gone));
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
    let snapshot = r.commit_onto(
        pid,
        &target,
        based_on,
        &manifest,
        CommitInfo {
            author: &sess.name,
            message: &message,
        },
    )?;
    Ok(Outcome::Done {
        snapshot,
        diff: p.diff,
        line: target,
        branched,
    })
}

/// New or changed files whose content is not in the store after all: a purge or `gc` can take a
/// chunk between the moment an upload adopted it and this save. (Unchanged files are held by the
/// version being replaced.)
fn gone_files(r: &Repo, up: &Upload, diff: &Diff) -> Result<HashSet<String>, RepoError> {
    let mut gone = HashSet::new();
    for path in diff.added.iter().chain(&diff.modified) {
        let Some(f) = up.files.get(path) else {
            continue;
        };
        for c in &f.chunks {
            if !r.blobs().has(c)? {
                gone.insert(path.clone());
                break;
            }
        }
    }
    Ok(gone)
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
        Outcome::NoChanges => Err(ApiError::conflict(
            "no changes: this upload matches the current version",
        )
        .with_fields(json!({ "code": NO_CHANGES }))),
        Outcome::Gone(paths) => Err(ApiError::conflict(format!(
            "{} of the uploaded files are no longer on this node, so nothing was saved; upload \
             them again",
            paths.len()
        ))),
        Outcome::Moved(head) => Ok((
            StatusCode::CONFLICT,
            Json(json!({
                "error": "the line has changed since this upload started; nothing was saved",
                "head": head.map(crate::model::Hash::to_hex),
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
            "folders_added": diff.dirs_added.len(),
            "folders_removed": diff.dirs_removed.len(),
            "unchanged": diff.unchanged,
        }))
        .into_response()),
    }
}
