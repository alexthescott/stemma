//! Desktop-style edits from the web UI: the browser keeps a list of pending changes (new folder,
//! rename, move, copy, delete, edited text) and sends them together; they become one new version.
//! Applying them is pure manifest work (`repo::edit`), so moving and copying cost no disk.

use super::error::{ApiError, ApiResult};
use super::session::Session;
use super::AppState;
use crate::model::Hash;
use crate::repo::{apply_edits, describe_edits, Access, EditOp, StoredFile, MAX_EDIT_OPS};
use crate::store::ingest_reader;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use serde::Deserialize;
use serde_json::json;

/// Largest text file the browser may write in one go, and the most text one save may carry.
pub const MAX_TEXT_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_TOTAL_TEXT_BYTES: usize = 32 * 1024 * 1024;

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "lowercase")]
enum OpBody {
    Mkdir { path: String },
    Move { from: String, to: String },
    Copy { from: String, to: String },
    Delete { path: String },
    Write { path: String, content: String },
}

#[derive(Deserialize)]
pub struct EditBody {
    line: String,
    /// The version the client was looking at: `""` for a line with no versions, otherwise a
    /// full snapshot id. If the line has moved on, nothing is saved.
    base: String,
    /// When `line` doesn't exist yet, start it from this line or snapshot (an editor's own line).
    create_from: Option<String>,
    message: Option<String>,
    ops: Vec<OpBody>,
}

pub async fn edit(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
    Path(project): Path<String>,
    Json(body): Json<EditBody>,
) -> ApiResult<Response> {
    if body.ops.is_empty() {
        return Err(ApiError::bad_request("there are no changes to save"));
    }
    if body.ops.len() > MAX_EDIT_OPS {
        return Err(ApiError::bad_request(format!(
            "at most {MAX_EDIT_OPS} changes can be saved at once"
        )));
    }
    let message = body.message.unwrap_or_default().trim().to_owned();
    if message.len() > 10_000 {
        return Err(ApiError::bad_request("message is too long"));
    }
    let expected: Option<Hash> = match body.base.as_str() {
        "" => None,
        hex => Some(hex.parse().map_err(|_| {
            ApiError::bad_request("base must be a full snapshot id (64 lowercase hex characters)")
        })?),
    };

    // Check access before accepting any bytes.
    let (p, uid, role) = (project.clone(), sess.user_id, sess.role);
    state
        .with_repo(move |r| r.require(&p, uid, role, Access::Editor).map(|_| ()))
        .await?;

    // Text goes into the chunk store first. Until the version is saved these are unreferenced
    // objects, which gc's grace period protects.
    let mut total = 0usize;
    let mut ops = Vec::with_capacity(body.ops.len());
    for op in body.ops {
        ops.push(match op {
            OpBody::Mkdir { path } => EditOp::Mkdir { path },
            OpBody::Move { from, to } => EditOp::Move { from, to },
            OpBody::Copy { from, to } => EditOp::Copy { from, to },
            OpBody::Delete { path } => EditOp::Delete { path },
            OpBody::Write { path, content } => {
                total += content.len();
                if content.len() > MAX_TEXT_BYTES || total > MAX_TOTAL_TEXT_BYTES {
                    return Err(ApiError::new(
                        StatusCode::PAYLOAD_TOO_LARGE,
                        "that is too much text to save from the browser; upload it as a file instead",
                    ));
                }
                let st = state.clone();
                let rec = tokio::task::spawn_blocking(move || {
                    ingest_reader(st.blobs(), content.as_bytes())
                })
                .await
                .map_err(ApiError::internal)??;
                EditOp::Write {
                    path,
                    file: StoredFile {
                        size: rec.size,
                        file_hash: rec.file_hash,
                        chunks: rec.chunks,
                    },
                }
            }
        });
    }

    let author = sess.name.clone();
    let (line, create_from) = (body.line, body.create_from);
    let (uid, role) = (sess.user_id, sess.role);
    let outcome = state
        .with_repo(move |r| {
            let pid = r.require(&project, uid, role, Access::Editor)?;
            let exists = r.lines(pid)?.iter().any(|(n, _)| *n == line);
            // What this save is based on: the line's head, or where a new line would start.
            let head = if exists {
                r.line_head(pid, &line)?
            } else {
                match &create_from {
                    Some(from) => Some(r.resolve_in(pid, from)?),
                    None => return Err(crate::repo::RepoError::NotFound(format!("line {line:?}"))),
                }
            };
            if head != expected {
                return Ok(Err(head));
            }
            let base = head.map(|h| r.manifest_of(&h)).transpose()?;
            let manifest = apply_edits(base.as_ref(), &ops)?;
            if base.as_ref().is_some_and(|b| b.id() == manifest.id())
                || (base.is_none() && manifest.entries().is_empty() && manifest.dirs().is_empty())
            {
                return Ok(Ok(None));
            }
            if !exists {
                if let Some(from) = &create_from {
                    r.fork_line(pid, from, &line)?;
                }
            }
            let message = if message.is_empty() {
                describe_edits(&ops)
            } else {
                message
            };
            let snapshot = r.commit(pid, &line, &manifest, &author, &message)?;
            Ok(Ok(Some((snapshot, line, ops.len()))))
        })
        .await?;

    match outcome {
        Err(head) => Ok((
            StatusCode::CONFLICT,
            Json(json!({
                "error": "this line has changed since you started; nothing was saved",
                "head": head.map(|h| h.to_hex()),
            })),
        )
            .into_response()),
        Ok(None) => Err(ApiError::new(
            StatusCode::CONFLICT,
            "no changes: these edits leave the version exactly as it was",
        )),
        Ok(Some((snapshot, line, changes))) => Ok(Json(json!({
            "snapshot": snapshot.to_hex(),
            "line": line,
            "changes": changes,
        }))
        .into_response()),
    }
}
