//! Who can see a project: people, members and access.

use super::super::error::ApiResult;
use super::super::session::Session;
use super::super::AppState;
use crate::repo::Access;
use axum::extract::{Path, State};
use axum::{Extension, Json};
use serde::Deserialize;
use serde_json::{json, Value};

// ---- sharing ----

/// Everyone's name, so owners can pick who to share with. (A small trusted group;
/// this is not meant for large or public deployments.)
pub async fn people(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    let users = state.with_read(crate::repo::Repo::list_users).await?;
    Ok(Json(
        json!({ "people": users.iter().map(|u| &u.name).collect::<Vec<_>>() }),
    ))
}

pub async fn members(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
    Path(project): Path<String>,
) -> ApiResult<Json<Value>> {
    let list = state
        .with_read(move |r| {
            let pid = r.require(&project, sess.user_id, sess.role, Access::Owner)?;
            r.members(pid)
        })
        .await?;
    Ok(Json(json!({
        "members": list.iter().map(|m| json!({
            "user": m.user, "access": m.access.as_str(), "pending": m.pending,
            "creator": m.creator,
        })).collect::<Vec<_>>()
    })))
}

/// Who owns this project and who else can see it. Anyone who can see the project may ask:
/// the answer to "who can see my work?" shouldn't depend on being an owner.
pub async fn access_summary(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
    Path(project): Path<String>,
) -> ApiResult<Json<Value>> {
    let (you, list) = state
        .with_read(move |r| {
            let pid = r.require(&project, sess.user_id, sess.role, Access::Viewer)?;
            Ok((r.access(pid, sess.user_id, sess.role)?, r.members(pid)?))
        })
        .await?;
    let owners: Vec<&str> = list
        .iter()
        .filter(|m| m.access == Access::Owner)
        .map(|m| m.user.as_str())
        .collect();
    Ok(Json(json!({
        "you": you.as_str(),
        "owners": owners,
        "members": list.iter().map(|m| json!({
            "user": m.user, "access": m.access.as_str(), "pending": m.pending,
            "creator": m.creator,
        })).collect::<Vec<_>>()
    })))
}

#[derive(Deserialize)]
pub struct MemberBody {
    user: String,
    access: String,
}

pub async fn set_member(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
    Path(project): Path<String>,
    Json(body): Json<MemberBody>,
) -> ApiResult<Json<Value>> {
    let access = Access::parse_grantable(&body.access)?;
    state
        .with_repo(move |r| {
            let pid = r.require(&project, sess.user_id, sess.role, Access::Owner)?;
            r.set_member(pid, &body.user, access)
        })
        .await?;
    Ok(Json(json!({ "ok": true })))
}

pub async fn remove_member(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
    Path((project, user)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    state
        .with_repo(move |r| {
            let pid = r.require(&project, sess.user_id, sess.role, Access::Owner)?;
            r.remove_member(pid, &user)
        })
        .await?;
    Ok(Json(json!({ "ok": true })))
}
