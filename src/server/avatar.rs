//! Profile pictures over HTTP. Anyone signed in can see anyone's picture on this node (it is a
//! small, trusted group); only the person themselves can change or remove theirs.

use super::error::{ApiError, ApiResult};
use super::files;
use super::session::Session;
use super::AppState;
use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::Response;
use axum::{Extension, Json};
use serde_json::{json, Value};

/// Largest upload accepted for a picture (the original is discarded after resizing).
const MAX_BYTES: usize = 25 * 1024 * 1024;

pub async fn put_mine(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
    body: Body,
) -> ApiResult<Json<Value>> {
    let bytes = axum::body::to_bytes(body, MAX_BYTES)
        .await
        .map_err(|_| ApiError::new(StatusCode::PAYLOAD_TOO_LARGE, "that picture is over 25 MB"))?;
    let png = tokio::task::spawn_blocking(move || crate::preview::avatar::avatar_png(&bytes))
        .await
        .map_err(ApiError::internal)?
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
    Ok(Json(json!({ "ok": true })))
}

pub async fn get_for_user(
    State(state): State<AppState>,
    Extension(_sess): Extension<Session>,
    Path(user): Path<i64>,
    headers: HeaderMap,
) -> ApiResult<Response> {
    let found = state.with_read(move |r| r.avatar(user)).await?;
    picture(found, &headers)
}

/// The same picture by account name, which is what the page has beside a version, a note or a
/// member. A name with no account here (a version pulled from another node) is simply "no picture".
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
        return Err(ApiError::not_found("no picture"));
    };
    let etag = format!("avatar-{version}");
    if files::client_has(headers, &format!("\"{etag}\"")) {
        return Ok(files::not_modified(&etag));
    }
    let mut res = Response::new(Body::from(png));
    let h = res.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static("image/png"));
    // Asked again each time (a 304 when unchanged), so a new picture shows at once everywhere.
    h.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-cache"),
    );
    if let Ok(v) = HeaderValue::from_str(&format!("\"{etag}\"")) {
        h.insert(header::ETAG, v);
    }
    Ok(res)
}
