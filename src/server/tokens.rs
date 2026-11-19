//! API tokens for programs (the laptop client): sign in once with a password, get a
//! per-device token, revoke it any time.
//!
//! * `POST /api/token-login` (public): same credential checks and rate limits as the browser login.
//!   The token is returned once; only its hash is stored.
//! * `GET /api/tokens`, `DELETE /api/tokens/{id|current}` (signed in, by cookie or token): you can
//!   only see and revoke your own, and a listing never contains secrets.

use super::error::{ApiError, ApiResult};
use super::session::{self, ClientIp, Session};
use super::{check_credentials, AppState};
use crate::repo::{validate_token_name, RepoError};
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::{Extension, Json};
use serde::Deserialize;
use serde_json::{json, Value};

const DEFAULT_TOKEN_DAYS: u64 = 365;
const MAX_TOKEN_DAYS: u64 = 3650;

#[derive(Deserialize)]
pub struct TokenLogin {
    name: String,
    password: String,
    /// What to call this device in the list ("Alex's laptop").
    device: Option<String>,
    /// Lifetime; default one year, at most ten.
    expires_days: Option<u64>,
}

pub async fn token_login(
    State(state): State<AppState>,
    Extension(ip): Extension<ClientIp>,
    headers: HeaderMap,
    Json(body): Json<TokenLogin>,
) -> ApiResult<Json<Value>> {
    // Same browser-origin guard as the cookie login.
    if !session::origin_matches_host(&headers) {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "cross-site login refused",
        ));
    }
    let device = body.device.unwrap_or_else(|| "device".to_owned());
    validate_token_name(&device).map_err(ApiError::from)?;
    let days = body.expires_days.unwrap_or(DEFAULT_TOKEN_DAYS);
    if days == 0 || days > MAX_TOKEN_DAYS {
        return Err(ApiError::bad_request(format!(
            "expires_days must be between 1 and {MAX_TOKEN_DAYS}"
        )));
    }

    let user_id = check_credentials(&state, &ip, &body.name, body.password).await?;
    let token = session::generate_api_token();
    let hash = session::token_hash(&token);
    let (id, user, role, expires_at) = state
        .with_repo(move |r| {
            let expires_at = r.now() + days * 24 * 3600;
            let id = r.create_api_token(user_id, &hash, &device, expires_at)?;
            let info = r
                .user_by_id(user_id)?
                .ok_or_else(|| RepoError::NotFound("user".into()))?;
            Ok((id, info.name, info.role, expires_at))
        })
        .await?;
    let mut reply = json!({
        "token": token,
        "id": id,
        "user": user,
        "role": role.as_str(),
        "expires_at": expires_at,
    });
    // Which node this is and where else it answers, so the device knows it by its key.
    if let (Some(o), Value::Object(node)) =
        (reply.as_object_mut(), super::node_info::describe(&state))
    {
        o.extend(node);
    }
    Ok(Json(reply))
}

pub async fn list(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
) -> ApiResult<Json<Value>> {
    let rows = state
        .with_read(move |r| r.list_api_tokens(sess.user_id))
        .await?;
    let tokens: Vec<Value> = rows
        .iter()
        .map(|t| {
            json!({
                "id": t.id,
                "name": t.name,
                "created_at": t.created_at,
                "last_used": t.last_used,
                "expires_at": t.expires_at,
                "current": sess.token_id == Some(t.id),
            })
        })
        .collect();
    Ok(Json(json!({ "tokens": tokens })))
}

/// Revokes one of your own tokens; `current` means the one making this request (client logout).
pub async fn revoke(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let id: i64 = if id == "current" {
        sess.token_id
            .ok_or_else(|| ApiError::bad_request("this request is not using an API token"))?
    } else {
        id.parse()
            .map_err(|_| ApiError::bad_request("token id must be a number"))?
    };
    let removed = state
        .with_repo(move |r| r.revoke_api_token(sess.user_id, id))
        .await?;
    if removed {
        Ok(Json(json!({ "ok": true })))
    } else {
        Err(ApiError::not_found("no such token"))
    }
}
