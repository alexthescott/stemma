//! Where a project is held. The node admin's cloning switch for a pairing overrides a project
//! admin's grants.

use super::super::error::{ApiError, ApiResult};
use super::super::session::Session;
use super::super::AppState;
use crate::repo::Access;
use axum::extract::{Path, State};
use axum::{Extension, Json};
use serde::Deserialize;
use serde_json::{json, Value};

/// An owner sees every paired node, so they can grant.
pub async fn nodes(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
    Path(project): Path<String>,
) -> ApiResult<Json<Value>> {
    let out = state
        .with_read(move |r| {
            let pid = r.require(&project, sess.who(), Access::Viewer)?;
            let you = r.access(pid, sess.who())?;
            let uid = r.project_uid(&project)?;
            let mirrors = r.mirror_status(pid)?;
            let removals = r.removals(pid, false)?;
            let mut nodes = Vec::new();
            for p in r.list_peers()? {
                let may_read = r.peer_project(p.id, &uid)?.is_some();
                let may_push = r.peer_push_project(p.id, &uid)?.is_some();
                let lines: Vec<Value> = mirrors
                    .iter()
                    .filter(|m| m.peer_pubkey == p.pubkey)
                    .map(|m| {
                        json!({
                            "mirror": m.mirror, "line": m.remote_line, "state": m.state.as_str(),
                        })
                    })
                    .collect();
                let activity: Vec<Value> = r
                    .peer_activity(p.id)?
                    .into_iter()
                    .filter(|(name, _, _)| *name == project)
                    .map(|(_, kind, at)| json!({ "kind": kind, "at": at }))
                    .collect();
                let open: Vec<Value> = removals
                    .iter()
                    .filter(|x| x.peer_key == p.pubkey)
                    .map(|x| {
                        json!({
                            "id": x.id, "kind": x.kind.as_str(), "line": x.line,
                            "old_head": x.old_head, "new_head": x.new_head, "seen_at": x.seen_at,
                        })
                    })
                    .collect();
                let involved = may_read
                    || may_push
                    || !lines.is_empty()
                    || !activity.is_empty()
                    || !open.is_empty();
                if !involved && you < Access::Owner {
                    continue;
                }
                nodes.push(json!({
                    "name": p.name, "kind": p.kind.as_str(),
                    "cloning_allowed": p.cloning_allowed(),
                    "may_read": may_read, "may_push": may_push,
                    "has_copy": !lines.is_empty(),
                    "lines": lines, "activity": activity, "removals": open,
                }));
            }
            Ok(json!({ "you": you.as_str(), "nodes": nodes }))
        })
        .await?;
    Ok(Json(out))
}

#[derive(Deserialize)]
pub struct NodeGrantBody {
    #[serde(default)]
    read: Option<bool>,
    #[serde(default)]
    push: Option<bool>,
}

/// Granting `read` is refused while cloning is off for that pairing; taking away always works.
pub async fn set_node(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
    Path((project, peer)): Path<(String, String)>,
    Json(body): Json<NodeGrantBody>,
) -> ApiResult<Json<Value>> {
    if body.read.is_none() && body.push.is_none() {
        return Err(ApiError::bad_request("say read, push or both"));
    }
    state
        .with_repo(move |r| {
            r.require(&project, sess.who(), Access::Owner)?;
            if body.read == Some(true) && !r.cloning_allowed(&peer)? {
                return Err(crate::repo::RepoError::Invalid(format!(
                    "cloning is off for {peer}: this node's admin has to turn it on first"
                )));
            }
            match body.read {
                Some(true) => r.allow_peer(&peer, &project)?,
                Some(false) => r.deny_peer(&peer, &project)?,
                None => {}
            }
            match body.push {
                Some(true) => r.allow_push(&peer, &project)?,
                Some(false) => r.deny_push(&peer, &project)?,
                None => {}
            }
            log_info!(
                "access",
                "{} set what node {peer} may do with {project:?}: read {:?}, push {:?}",
                sess.name,
                body.read,
                body.push
            );
            Ok(())
        })
        .await?;
    Ok(Json(json!({ "ok": true })))
}

/// The record stays; nothing is deleted.
pub async fn dismiss_removal(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
    Path((project, id)): Path<(String, i64)>,
) -> ApiResult<Json<Value>> {
    state
        .with_repo(move |r| {
            let pid = r.require(&project, sess.who(), Access::Owner)?;
            // A removal of another project is not this project's to hide.
            if r.removal_project(id)? != Some(pid) {
                return Err(crate::repo::RepoError::NotFound(format!("removal {id}")));
            }
            r.dismiss_removal(id)?;
            log_info!(
                "access",
                "{} dismissed removal {id} on {project:?}",
                sess.name
            );
            Ok(())
        })
        .await?;
    Ok(Json(json!({ "ok": true })))
}
