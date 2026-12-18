//! A person's own folders on the project list (docs/spec.md, "Project folders").

use super::super::error::ApiResult;
use super::super::session::Session;
use super::super::AppState;
use crate::repo::project_folders::ProjectFolder;
use crate::repo::Access;
use axum::extract::{Path, State};
use axum::{Extension, Json};
use serde::Deserialize;
use serde_json::{json, Value};

pub(super) fn folder_json(f: &ProjectFolder) -> Value {
    json!({ "id": f.id, "name": f.name })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FolderNameBody {
    name: String,
}

pub async fn create_folder(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
    Json(body): Json<FolderNameBody>,
) -> ApiResult<Json<Value>> {
    let f = state
        .with_repo(move |r| r.create_project_folder(sess.user_id, &body.name))
        .await?;
    Ok(Json(folder_json(&f)))
}

pub async fn rename_folder(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
    Path(id): Path<i64>,
    Json(body): Json<FolderNameBody>,
) -> ApiResult<Json<Value>> {
    let f = state
        .with_repo(move |r| r.rename_project_folder(sess.user_id, id, &body.name))
        .await?;
    Ok(Json(folder_json(&f)))
}

pub async fn delete_folder(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
    Path(id): Path<i64>,
) -> ApiResult<Json<Value>> {
    state
        .with_repo(move |r| r.delete_project_folder(sess.user_id, id))
        .await?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlaceBody {
    /// `null` takes the project out of its folder.
    folder: Option<i64>,
}

pub async fn place_project(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
    Path(project): Path<String>,
    Json(body): Json<PlaceBody>,
) -> ApiResult<Json<Value>> {
    state
        .with_repo(move |r| {
            let pid = r.require_incl_archived(&project, sess.who(), Access::Viewer)?;
            r.place_project(sess.user_id, pid, body.folder)
        })
        .await?;
    Ok(Json(json!({ "ok": true, "folder": body.folder })))
}
