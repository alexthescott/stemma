//! Merging one line into another, and undoing it.

use super::super::error::{ApiError, ApiResult};
use super::super::session::Session;
use super::super::AppState;
use super::hex;
use crate::repo::Access;
use crate::repo::CommitInfo;
use axum::extract::{Path, Query, State};
use axum::{Extension, Json};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;

// ---- merging lines ----

/// Owners may merge into any line; editors only into the line named after them
/// (so they can pull in updates from `main` but can't push their work into it).
fn require_merge_into(
    r: &crate::repo::Repo,
    sess: &Session,
    project: &str,
    into: &str,
) -> Result<crate::repo::ProjectId, crate::repo::RepoError> {
    let pid = r.require(project, sess.user_id, sess.role, Access::Editor)?;
    if r.access(pid, sess.user_id, sess.role)? < Access::Owner && into != sess.name {
        return Err(crate::repo::RepoError::Forbidden(format!(
            "you can merge into your own line ({:?}); ask an owner to merge into {into:?}",
            sess.name
        )));
    }
    Ok(pid)
}

fn side(e: &Option<crate::model::ManifestEntry>) -> Value {
    match e {
        Some(e) => json!({ "size": e.size, "hash": hex(&e.file_hash), "executable": e.executable }),
        None => Value::Null,
    }
}

#[derive(Deserialize)]
pub struct MergePreviewQuery {
    from: String,
    into: String,
}

pub async fn merge_preview(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
    Path(project): Path<String>,
    Query(q): Query<MergePreviewQuery>,
) -> ApiResult<Json<Value>> {
    use crate::repo::{AutoKind, MergeState};
    let pv = state
        .with_read(move |r| {
            let pid = require_merge_into(r, &sess, &project, &q.into)?;
            r.merge_preview(pid, &q.into, &q.from)
        })
        .await?;
    Ok(Json(json!({
        "state": match pv.state {
            MergeState::UpToDate => "up_to_date",
            MergeState::FastForward => "fast_forward",
            MergeState::Diverged => "diverged",
        },
        "ours": pv.ours.as_ref().map(hex),
        "theirs": hex(&pv.theirs),
        "base": pv.base.as_ref().map(hex),
        "auto": pv.auto.iter().map(|c| json!({
            "path": c.path,
            "kind": match c.kind { AutoKind::Added => "added", AutoKind::Modified => "modified", AutoKind::Deleted => "deleted" },
        })).collect::<Vec<_>>(),
        "conflicts": pv.conflicts.iter().map(|c| json!({
            "path": c.path, "ours": side(&c.ours), "theirs": side(&c.theirs),
        })).collect::<Vec<_>>(),
    })))
}

#[derive(Deserialize)]
pub struct MergeBody {
    from: String,
    into: String,
    message: Option<String>,
    #[serde(default)]
    resolutions: HashMap<String, String>,
}

pub async fn merge(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
    Path(project): Path<String>,
    Json(body): Json<MergeBody>,
) -> ApiResult<Json<Value>> {
    use crate::repo::Resolution;
    let mut resolutions = HashMap::new();
    for (path, choice) in &body.resolutions {
        let r = match choice.as_str() {
            "ours" => Resolution::Ours,
            "theirs" => Resolution::Theirs,
            "both" => Resolution::Both,
            other => {
                return Err(ApiError::bad_request(format!(
                    "unknown resolution {other:?}"
                )))
            }
        };
        resolutions.insert(path.clone(), r);
    }
    let message = body.message.clone().unwrap_or_default().trim().to_owned();
    if message.len() > 10_000 {
        return Err(ApiError::bad_request("message is too long"));
    }
    let message = if message.is_empty() {
        format!("Merge {} into {}", body.from, body.into)
    } else {
        message
    };
    let author = sess.name.clone();
    let (outcome, previous) = state
        .with_repo(move |r| {
            let pid = require_merge_into(r, &sess, &project, &body.into)?;
            let previous = r.line_head(pid, &body.into)?;
            let out = r.apply_merge(
                pid,
                &body.into,
                &body.from,
                &resolutions,
                CommitInfo {
                    author: &author,
                    message: &message,
                },
            )?;
            Ok((out, previous))
        })
        .await?;
    Ok(Json(json!({
        "snapshot": hex(&outcome.snapshot),
        "fast_forward": outcome.fast_forward,
        // Where the line was before, so the merge can be undone.
        "previous": previous.as_ref().map(hex),
    })))
}

#[derive(Deserialize)]
pub struct UndoMergeBody {
    line: String,
    /// The version to put the line back at (the `previous` a merge reported).
    to: String,
}

/// Puts a line back at an earlier version, e.g. just after a merge. The version it leaves is kept
/// on a new `undo-...` line. Same permission as merging into that line.
pub async fn undo_merge(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
    Path(project): Path<String>,
    Json(body): Json<UndoMergeBody>,
) -> ApiResult<Json<Value>> {
    let saved = state
        .with_repo(move |r| {
            let pid = require_merge_into(r, &sess, &project, &body.line)?;
            let to = r.resolve_in(pid, &body.to)?;
            r.rewind_line(pid, &body.line, &to)
        })
        .await?;
    Ok(Json(json!({ "ok": true, "saved_as": saved })))
}
