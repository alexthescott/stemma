//! Line routes: forking, deleting, restoring and purging lines.

use super::super::error::ApiResult;
use super::super::session::Session;
use super::super::AppState;
use super::hex;
use crate::repo::{Access, LineRemoval};
use axum::extract::{Path, State};
use axum::{Extension, Json};
use serde::Deserialize;
use serde_json::{json, Value};

#[derive(Deserialize)]
pub struct ForkLineBody {
    from: String,
    line: String,
}

pub async fn fork_line(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
    Path(project): Path<String>,
    Json(body): Json<ForkLineBody>,
) -> ApiResult<Json<Value>> {
    let line = body.line.clone();
    state
        .with_repo(move |r| {
            let pid = r.require(&project, sess.user_id, sess.role, Access::Editor)?;
            r.fork_line(pid, &body.from, &body.line)
        })
        .await?;
    Ok(Json(json!({ "ok": true, "line": line })))
}

#[derive(Deserialize)]
pub struct LineBody {
    line: String,
    /// Restore under this name instead.
    #[serde(rename = "as")]
    as_name: Option<String>,
    /// The line's name again, required when deleting a line that holds versions no other line has.
    confirm: Option<String>,
}

/// Hides a line for 14 days. Owners: any line but main. Editors: their own, once merged.
pub async fn delete_line(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
    Path(project): Path<String>,
    Json(body): Json<LineBody>,
) -> ApiResult<Json<Value>> {
    state
        .with_repo(move |r| {
            let pid = r.require(&project, sess.user_id, sess.role, Access::Editor)?;
            r.require_line_removal(
                pid,
                sess.user_id,
                sess.role,
                &sess.name,
                &body.line,
                LineRemoval::Delete,
            )?;
            let only_here = r
                .line_standings(pid)?
                .into_iter()
                .find(|l| l.name == body.line)
                .map_or(0, |l| l.only_here);
            if only_here > 0 && body.confirm.as_deref() != Some(body.line.as_str()) {
                return Err(crate::repo::RepoError::Invalid(format!(
                    "{:?} holds {only_here} version(s) no other line has; type its name to confirm",
                    body.line
                )));
            }
            r.purge_expired_lines()?;
            r.delete_line(pid, &body.line, &sess.name)?;
            Ok(json!({ "ok": true, "only_here": only_here }))
        })
        .await
        .map(Json)
}

pub async fn deleted_lines(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
    Path(project): Path<String>,
) -> ApiResult<Json<Value>> {
    state
        .with_repo(move |r| {
            let pid = r.require(&project, sess.user_id, sess.role, Access::Viewer)?;
            r.purge_expired_lines()?;
            let items: Vec<Value> = r
                .deleted_lines(pid)?
                .into_iter()
                .map(|d| {
                    json!({
                        "name": d.name, "head": d.head.as_ref().map(hex),
                        "deleted_at": d.deleted_at, "deleted_by": d.deleted_by,
                        "seconds_left": d.seconds_left, "only_here": d.only_here,
                        "merged_into": d.merged_into,
                    })
                })
                .collect();
            Ok(json!({ "lines": items }))
        })
        .await
        .map(Json)
}

pub async fn restore_line(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
    Path(project): Path<String>,
    Json(body): Json<LineBody>,
) -> ApiResult<Json<Value>> {
    state
        .with_repo(move |r| {
            let pid = r.require(&project, sess.user_id, sess.role, Access::Editor)?;
            r.require_line_removal(
                pid,
                sess.user_id,
                sess.role,
                &sess.name,
                &body.line,
                LineRemoval::RestoreOrPurge,
            )?;
            let name = r.restore_line(pid, &body.line, body.as_name.as_deref())?;
            Ok(json!({ "ok": true, "line": name }))
        })
        .await
        .map(Json)
}

/// Removes a deleted line now instead of after 14 days. Deletes no versions or files.
pub async fn purge_line(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
    Path(project): Path<String>,
    Json(body): Json<LineBody>,
) -> ApiResult<Json<Value>> {
    state
        .with_repo(move |r| {
            let pid = r.require(&project, sess.user_id, sess.role, Access::Editor)?;
            r.require_line_removal(
                pid,
                sess.user_id,
                sess.role,
                &sess.name,
                &body.line,
                LineRemoval::RestoreOrPurge,
            )?;
            r.purge_deleted_line(pid, &body.line)?;
            Ok(json!({ "ok": true }))
        })
        .await
        .map(Json)
}
