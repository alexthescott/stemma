//! Profile pictures: anyone signed in can see anyone's; only the person can change or remove
//! theirs.

use super::error::{ApiError, ApiResult};
use super::files;
use super::session::Session;
use super::AppState;
use crate::server::error::blocking;
use crate::server::error::ok_reply;
use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use axum::{Extension, Json};
use serde_json::{json, Value};

pub async fn put_mine(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
    body: Body,
) -> ApiResult<Json<Value>> {
    let bytes = axum::body::to_bytes(body, crate::preview::photo::MAX_BYTES)
        .await
        .map_err(|_| ApiError::new(StatusCode::PAYLOAD_TOO_LARGE, "that picture is over 25 MB"))?;
    let png = blocking(move || crate::preview::avatar::avatar_png(&bytes))
        .await?
        .map_err(ApiError::bad_request)?;
    let version = state
        .with_repo(move |r| r.set_avatar(sess.user_id, &png))
        .await?;
    Ok(Json(json!({ "ok": true, "avatar": version })))
}

pub async fn delete_mine(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
) -> ApiResult<Json<Value>> {
    state
        .with_repo(move |r| r.clear_avatar(sess.user_id))
        .await?;
    ok_reply()
}

pub async fn get_for_user(
    State(state): State<AppState>,
    Extension(_sess): Extension<Session>,
    Path(user): Path<i64>,
    headers: HeaderMap,
) -> ApiResult<Response> {
    let found = state
        .with_read(move |r| match r.user_id(user)? {
            Some(id) => r.avatar(id),
            None => Ok(None),
        })
        .await?;
    picture(found, &headers)
}

/// A name with no account here (a version pulled from another node) is "no picture".
pub async fn get_for_name(
    State(state): State<AppState>,
    Extension(_sess): Extension<Session>,
    Path(name): Path<String>,
    headers: HeaderMap,
) -> ApiResult<Response> {
    let found = state
        .with_read(move |r| match r.user_by_name(&name)? {
            Some(u) => r.avatar(u.id),
            None => Ok(None),
        })
        .await?;
    picture(found, &headers)
}

fn picture(found: Option<(Vec<u8>, u64)>, headers: &HeaderMap) -> ApiResult<Response> {
    let Some((png, version)) = found else {
        // Most people have none, and the page asks on every visit.
        return Err(ApiError::not_found("no picture").expected());
    };
    // Asked again each time (a 304 when unchanged), so a new picture shows at once everywhere.
    Ok(files::versioned_png(
        png,
        &format!("avatar-{version}"),
        "private, no-cache",
        headers,
    ))
}
