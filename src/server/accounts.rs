//! Accounts: invite links, admin user management, changing your own password or name.

use super::error::{ApiError, ApiResult};
use super::session::{self, ClientIp, Session};
use super::{auth, issue_session, AppState};
use crate::repo::Role;
use crate::server::error::blocking;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use axum::{Extension, Json};
use serde::Deserialize;
use serde_json::{json, Value};
use std::time::Instant;

pub const INVITE_TTL_SECS: u64 = 7 * 24 * 3600;

pub(super) fn require_admin(s: &Session) -> ApiResult<()> {
    if s.role == Role::Admin {
        Ok(())
    } else {
        Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "only admins can do this",
        ))
    }
}

/// Admin, and signed in through a browser. Changing accounts (invites double as password
/// resets) is for a person at the web page, not for a token left on a laptop: a lost token
/// must not mean losing every account.
pub(super) fn require_admin_browser(s: &Session) -> ApiResult<()> {
    require_admin(s)?;
    if s.token_id.is_some() {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "account changes are not available to signed-in devices; use the web page",
        ));
    }
    Ok(())
}

/// Claims one rate-limited attempt, counted before the slow password work starts.
fn begin_attempt(state: &AppState, key: &str) -> ApiResult<()> {
    state
        .limiter()
        .begin_attempt(&[key.to_owned()], Instant::now())
        .map_err(|wait| {
            ApiError::too_many(format!("too many attempts; try again in {wait}s"), wait)
        })
}

/// `(token to give the user, hash to store)`. Only the hash is kept.
pub fn new_invite() -> (String, String) {
    let token = session::generate_token();
    let hash = session::token_hash(&token);
    (token, hash)
}

pub async fn list_users(
    State(state): State<AppState>,
    Extension(s): Extension<Session>,
) -> ApiResult<Json<Value>> {
    require_admin(&s)?;
    let users = state
        .with_read(|r| {
            r.list_users()?
                .into_iter()
                .map(|u| Ok((r.home_of(u.id)?, u)))
                .collect::<Result<Vec<_>, crate::repo::RepoError>>()
        })
        .await?;
    Ok(Json(json!({
        "users": users.iter().map(|(home, u)| json!({
            "name": u.name, "role": u.role.as_str(), "pending": u.pending, "created_at": u.created_at,
            // The node that signs this person in, for an account vouched for by another node.
            "home": home,
        })).collect::<Vec<_>>()
    })))
}

/// Where an invite link can point, widest reach first: the page offers the first and lists the
/// rest. Read when the invite is made, so it follows the address `stemma serve` is bound to now.
fn invite_addresses(state: &AppState) -> Vec<Value> {
    super::node_info::addresses(state)
        .into_iter()
        .map(|a| json!({ "url": a.url, "reach": a.reach.as_str() }))
        .collect()
}

#[derive(Deserialize)]
pub struct NewUser {
    name: String,
    role: Option<String>,
}

pub async fn add_user(
    State(state): State<AppState>,
    Extension(s): Extension<Session>,
    Json(body): Json<NewUser>,
) -> ApiResult<Json<Value>> {
    require_admin_browser(&s)?;
    let role = Role::try_parse(body.role.as_deref().unwrap_or("member"))?;
    let (token, hash) = new_invite();
    let name = body.name.clone();
    let expires = state
        .with_repo(move |r| {
            let expires = r.now() + INVITE_TTL_SECS;
            r.add_pending_user(&name, role)?;
            r.create_invite(&name, &hash, expires)?;
            Ok(expires)
        })
        .await?;
    Ok(Json(
        json!({ "user": body.name, "token": token, "expires_at": expires, "addresses": invite_addresses(&state) }),
    ))
}

pub async fn reinvite(
    State(state): State<AppState>,
    Extension(s): Extension<Session>,
    Path(name): Path<String>,
) -> ApiResult<Json<Value>> {
    require_admin_browser(&s)?;
    let (token, hash) = new_invite();
    let n = name.clone();
    let expires = state
        .with_repo(move |r| {
            let expires = r.now() + INVITE_TTL_SECS;
            r.create_invite(&n, &hash, expires)?;
            Ok(expires)
        })
        .await?;
    Ok(Json(
        json!({ "user": name, "token": token, "expires_at": expires, "addresses": invite_addresses(&state) }),
    ))
}

pub async fn remove_user(
    State(state): State<AppState>,
    Extension(s): Extension<Session>,
    Path(name): Path<String>,
) -> ApiResult<Json<Value>> {
    require_admin_browser(&s)?;
    if name == s.name {
        return Err(ApiError::bad_request(
            "you can't remove your own account here",
        ));
    }
    let gone = state
        .with_repo(move |r| {
            let id = r.user_by_name(&name)?.map(|u| u.id);
            r.remove_user(&name)?;
            Ok(id)
        })
        .await?;
    if let Some(id) = gone {
        super::vouch::sign_out_elsewhere(&state, id);
    }
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
pub struct RoleBody {
    role: String,
}

pub async fn set_role(
    State(state): State<AppState>,
    Extension(s): Extension<Session>,
    Path(name): Path<String>,
    Json(body): Json<RoleBody>,
) -> ApiResult<Json<Value>> {
    require_admin_browser(&s)?;
    let role = Role::try_parse(&body.role)?;
    state.with_repo(move |r| r.set_role(&name, role)).await?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
pub struct PasswordChange {
    current: String,
    new: String,
}

/// Checks `current` against the caller's password, rate-limited per account. Changes to your own
/// account (password, name) ask for it so a session left open somewhere can't take the account.
async fn verify_current_password(state: &AppState, s: &Session, current: String) -> ApiResult<()> {
    let key = format!("pw:{}", s.user_id);
    begin_attempt(state, &key)?;
    let name = s.name.clone();
    let stored = state.with_repo(move |r| r.user_for_login(&name)).await?;
    let Some((_, phc)) = stored else {
        return Err(ApiError::unauthorized());
    };
    let ok = blocking(move || auth::verify_password(&current, &phc)).await?;
    if !ok {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "current password is wrong",
        ));
    }
    state.limiter().reset(&key);
    Ok(())
}

pub async fn change_password(
    State(state): State<AppState>,
    Extension(s): Extension<Session>,
    headers: HeaderMap,
    Json(body): Json<PasswordChange>,
) -> ApiResult<Json<Value>> {
    auth::check_password_policy(&body.new).map_err(ApiError::bad_request)?;
    verify_current_password(&state, &s, body.current).await?;

    let new = body.new;
    let hash = blocking(move || auth::hash_password(&new))
        .await?
        .map_err(ApiError::internal)?;
    let keep = session::cookie_token(&headers).map(|t| session::token_hash(&t));
    let name = s.name.clone();
    state
        .with_repo(move |r| r.set_password(&name, &hash, keep.as_deref()))
        .await?;
    super::vouch::sign_out_elsewhere(&state, s.user_id);
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
pub struct NameChange {
    current: String,
    name: String,
}

/// Renames the signed-in account, from any browser (the same as `stemma user rename`).
/// Sessions, passkeys and tokens follow the account id, so nobody is signed out; earlier
/// versions keep the old name as their author.
pub async fn change_name(
    State(state): State<AppState>,
    Extension(s): Extension<Session>,
    Json(body): Json<NameChange>,
) -> ApiResult<Json<Value>> {
    if s.token_id.is_some() {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "account changes are not available to signed-in devices; use the web page",
        ));
    }
    let new = body.name.trim().to_owned();
    crate::repo::validate_user_name(&new)?;
    verify_current_password(&state, &s, body.current).await?;
    let old = s.name.clone();
    let renamed = new.clone();
    state
        .with_repo(move |r| r.rename_user(&old, &renamed))
        .await?;
    if s.name != new {
        log_info!("accounts", "{} renamed their account to {}", s.name, new);
    }
    Ok(Json(json!({ "ok": true, "name": new })))
}

// ---- public: accepting an invite ----

pub async fn invite_info(
    State(state): State<AppState>,
    Path(token): Path<String>,
) -> ApiResult<Json<Value>> {
    let hash = session::token_hash(&token);
    let user = state.with_read(move |r| r.invite_user(&hash)).await?;
    match user {
        Some(user) => Ok(Json(json!({ "user": user }))),
        None => Err(ApiError::not_found(
            "this invite link is invalid or has expired",
        )),
    }
}

#[derive(Deserialize)]
pub struct AcceptBody {
    password: String,
}

pub async fn accept_invite(
    State(state): State<AppState>,
    Extension(ip): Extension<ClientIp>,
    headers: HeaderMap,
    Path(token): Path<String>,
    Json(body): Json<AcceptBody>,
) -> ApiResult<Response> {
    if !session::origin_matches_host(&headers) {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "cross-site request refused",
        ));
    }
    auth::check_password_policy(&body.password).map_err(ApiError::bad_request)?;
    let key = format!("invite:{}", ip.0);
    begin_attempt(&state, &key)?;
    // Hashing is deliberately expensive, so a link that was never valid doesn't get that far.
    let token_hash = session::token_hash(&token);
    let lookup = token_hash.clone();
    if state
        .with_repo(move |r| r.invite_user(&lookup))
        .await?
        .is_none()
    {
        return Err(ApiError::not_found(
            "this invite link is invalid or has expired",
        ));
    }
    let password = body.password;
    let hash = blocking(move || auth::hash_password(&password))
        .await?
        .map_err(ApiError::internal)?;
    let (user_id, name) = state
        .with_repo(move |r| r.consume_invite(&token_hash, &hash))
        .await?;
    state.limiter().reset(&key);
    // A reset link is a password change too.
    super::vouch::sign_out_elsewhere(&state, user_id);
    issue_session(&state, user_id, &name, &headers).await
}
