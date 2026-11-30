//! Turning a finished upload into a version.

use super::super::error::{ApiError, ApiResult};
use super::super::session::Session;
use super::super::AppState;
use super::diffing::{plan, Diff, Mode};
use super::{not_found, Upload};
use crate::model::{Hash, Manifest};
use crate::repo::CommitInfo;
use crate::repo::{Access, Repo, RepoError};
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use serde::Deserialize;
use serde_json::json;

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
    let snapshot = r.commit(
        pid,
        &target,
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
            "unchanged": diff.unchanged,
        }))
        .into_response()),
    }
}
