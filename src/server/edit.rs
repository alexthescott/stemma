//! Desktop-style edits from the web UI, saved together as one version. Pure manifest work
//! (`repo::edit`), so moves and copies cost no disk.

use super::error::{ApiError, ApiResult};
use super::session::Session;
use super::AppState;
use crate::model::Hash;
use crate::repo::CommitInfo;
use crate::repo::UserId;
use crate::repo::Who;
use crate::repo::{
    apply_edits, describe_edits, Access, EditOp, Repo, RepoError, Role, StoredFile, MAX_EDIT_OPS,
};
use crate::server::error::blocking;
use crate::store::ingest_reader_unsynced;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use serde::Deserialize;
use serde_json::json;

/// Largest text file the browser may write in one go, and the most text one save may carry.
pub const MAX_TEXT_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_TOTAL_TEXT_BYTES: usize = 32 * 1024 * 1024;
/// The request that carries it: JSON can double text (quotes, newlines), plus room for the paths.
pub const MAX_EDIT_BODY: usize = 2 * MAX_TOTAL_TEXT_BYTES + 4 * 1024 * 1024;

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "lowercase")]
enum OpBody {
    Mkdir {
        path: String,
    },
    Move {
        from: String,
        to: String,
    },
    Copy {
        from: String,
        to: String,
    },
    Delete {
        path: String,
    },
    Write {
        path: String,
        content: String,
    },
    /// A finished conversion of this person's, in this project (`convert`).
    Converted {
        path: String,
        id: String,
    },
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

/// The base is `None` for a line with no versions.
fn check_body(body: &EditBody) -> Result<(String, Option<Hash>), ApiError> {
    if body.ops.is_empty() {
        return Err(ApiError::bad_request("there are no changes to save"));
    }
    if body.ops.len() > MAX_EDIT_OPS {
        return Err(ApiError::bad_request(format!(
            "at most {MAX_EDIT_OPS} changes can be saved at once"
        )));
    }
    let message = body.message.clone().unwrap_or_default().trim().to_owned();
    if message.len() > 10_000 {
        return Err(ApiError::bad_request("message is too long"));
    }
    let expected = match body.base.as_str() {
        "" => None,
        hex => Some(hex.parse().map_err(|_| {
            ApiError::bad_request("base must be a full snapshot id (64 lowercase hex characters)")
        })?),
    };
    Ok((message, expected))
}

/// Turns the browser's changes into edit operations. Text goes into the chunk store first; until
/// the version is saved these are unreferenced objects, which gc's grace period protects.
async fn store_text(
    state: &AppState,
    ops: Vec<OpBody>,
    who: Who,
    project: &str,
) -> ApiResult<Vec<EditOp>> {
    let mut out = Vec::with_capacity(ops.len());
    for op in ops {
        out.push(match op {
            OpBody::Mkdir { path } => EditOp::Mkdir { path },
            OpBody::Move { from, to } => EditOp::Move { from, to },
            OpBody::Copy { from, to } => EditOp::Copy { from, to },
            OpBody::Delete { path } => EditOp::Delete { path },
            OpBody::Converted { path, id } => {
                let rec = super::convert::take(state, &id, who, project).await?;
                EditOp::Write {
                    path,
                    file: StoredFile {
                        size: rec.size,
                        file_hash: rec.file_hash,
                        chunks: rec.chunks,
                    },
                }
            }
            OpBody::Write { path, content } => {
                let st = state.clone();
                let rec = blocking(move || ingest_reader_unsynced(st.blobs(), content.as_bytes()))
                    .await??;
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
    let st = state.clone();
    blocking(move || st.blobs().sync_barrier()).await??;
    Ok(out)
}

/// How much text the edits write, refusing more than a browser save may carry.
fn text_bytes(ops: &[OpBody]) -> ApiResult<u64> {
    let sizes = ops.iter().filter_map(|op| match op {
        OpBody::Write { content, .. } => Some(content.len()),
        _ => None,
    });
    let total: usize = sizes.clone().sum();
    if total > MAX_TOTAL_TEXT_BYTES || sizes.clone().any(|n| n > MAX_TEXT_BYTES) {
        return Err(ApiError::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            "that is too much text to save from the browser; upload it as a file instead",
        ));
    }
    Ok(total as u64)
}

struct Save {
    project: String,
    uid: UserId,
    role: Role,
    line: String,
    create_from: Option<String>,
    expected: Option<Hash>,
    ops: Vec<EditOp>,
    message: String,
    author: String,
}

enum Saved {
    Made {
        snapshot: Hash,
        line: String,
        changes: usize,
    },
    Unchanged,
    /// The line has moved on since the person started; this is where it is now.
    Moved(Option<Hash>),
}

impl Save {
    fn commit(self, r: &mut Repo) -> Result<Saved, RepoError> {
        let Save {
            project,
            uid,
            role,
            line,
            create_from,
            expected,
            ops,
            message,
            author,
        } = self;
        let pid = r.require(&project, Who { user_id: uid, role }, Access::Editor)?;
        let exists = r.lines(pid)?.iter().any(|(n, _)| *n == line);
        // What this save is based on: the line's head, or where a new line would start.
        let head = if exists {
            r.line_head(pid, &line)?
        } else {
            match &create_from {
                Some(from) => Some(r.resolve_in(pid, from)?),
                None => return Err(RepoError::NotFound(format!("line {line:?}"))),
            }
        };
        if head != expected {
            return Ok(Saved::Moved(head));
        }
        let base = head.map(|h| r.manifest_of(&h)).transpose()?;
        let manifest = apply_edits(base.as_ref(), &ops)?;
        if base.as_ref().is_some_and(|b| b.id() == manifest.id())
            || (base.is_none() && manifest.entries().is_empty() && manifest.dirs().is_empty())
        {
            return Ok(Saved::Unchanged);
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
        let snapshot = r.commit_onto(
            pid,
            &line,
            head,
            &manifest,
            CommitInfo {
                author: &author,
                message: &message,
            },
        )?;
        Ok(Saved::Made {
            snapshot,
            line,
            changes: ops.len(),
        })
    }
}

pub async fn edit(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
    Path(project): Path<String>,
    Json(body): Json<EditBody>,
) -> ApiResult<Response> {
    let (message, expected) = check_body(&body)?;

    // Check access before accepting any bytes.
    let (p, uid, role) = (project.clone(), sess.user_id, sess.role);
    state
        .with_repo(move |r| {
            r.require(&p, Who { user_id: uid, role }, Access::Editor)
                .map(|_| ())
        })
        .await?;

    let text = text_bytes(&body.ops)?;
    state.reserve_room(text).await?;
    let ops = match store_text(&state, body.ops, sess.who(), &project).await {
        Ok(ops) => ops,
        Err(e) => {
            state.release_room(text);
            return Err(e);
        }
    };
    let save = Save {
        project,
        uid: sess.user_id,
        role: sess.role,
        line: body.line,
        create_from: body.create_from,
        expected,
        ops,
        message,
        author: sess.name.clone(),
    };
    match state.with_repo(move |r| save.commit(r)).await? {
        Saved::Moved(head) => Ok((
            StatusCode::CONFLICT,
            Json(json!({
                "error": "this line has changed since you started; nothing was saved",
                "head": head.map(crate::model::Hash::to_hex),
            })),
        )
            .into_response()),
        Saved::Unchanged => Err(ApiError::conflict(
            "no changes: these edits leave the version exactly as it was",
        )
        .with_fields(serde_json::json!({ "code": super::error::NO_CHANGES }))),
        Saved::Made {
            snapshot,
            line,
            changes,
        } => Ok(Json(json!({
            "snapshot": snapshot.to_hex(),
            "line": line,
            "changes": changes,
        }))
        .into_response()),
    }
}

#[cfg(test)]
mod body_tests {
    use super::*;

    fn body(base: &str, ops: usize, message: Option<&str>) -> EditBody {
        EditBody {
            line: "main".into(),
            base: base.into(),
            create_from: None,
            message: message.map(String::from),
            ops: (0..ops)
                .map(|i| OpBody::Mkdir {
                    path: format!("d{i}"),
                })
                .collect(),
        }
    }

    #[test]
    fn an_empty_save_is_refused() {
        assert_eq!(
            check_body(&body("", 0, None)).unwrap_err().message,
            "there are no changes to save"
        );
    }

    #[test]
    fn too_many_changes_are_refused() {
        assert!(check_body(&body("", MAX_EDIT_OPS + 1, None)).is_err());
        assert!(check_body(&body("", MAX_EDIT_OPS, None)).is_ok());
    }

    #[test]
    fn the_base_is_empty_or_a_full_snapshot_id() {
        assert!(check_body(&body("", 1, None)).unwrap().1.is_none());
        assert!(check_body(&body("abc", 1, None)).is_err());
        let full = "a".repeat(64);
        assert!(check_body(&body(&full, 1, None)).unwrap().1.is_some());
    }

    #[test]
    fn the_message_is_trimmed_and_capped() {
        assert_eq!(check_body(&body("", 1, Some("  hi \n"))).unwrap().0, "hi");
        assert!(check_body(&body("", 1, Some(&"x".repeat(10_001)))).is_err());
    }
}
