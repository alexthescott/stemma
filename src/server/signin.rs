use super::error::{ApiError, ApiResult};
use super::locality::Browser;
use super::session::{ClientIp, Session};
use super::state::AppState;
use super::{auth, session};
use crate::repo::{Role, UserId};
use crate::server::error::blocking;
use axum::extract::State;
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use serde::Deserialize;
use serde_json::json;
use std::time::Instant;

#[derive(Deserialize)]
pub(super) struct LoginRequest {
    name: String,
    password: String,
}

/// Checks a name and password the same way for every way of signing in: per-address and
/// per-name rate limits, constant-ish timing for unknown names, identical error either way.
/// Returns the user id.
pub(crate) async fn check_credentials(
    state: &AppState,
    ip: &ClientIp,
    name: &str,
    password: String,
) -> ApiResult<UserId> {
    // Names are attacker-chosen text; only the first 64 characters take part in the key.
    let keys = [
        ip.0.clone(),
        format!(
            "user:{}",
            name.to_lowercase().chars().take(64).collect::<String>()
        ),
    ];
    state
        .limiter()
        .begin_attempt(&keys, Instant::now())
        .map_err(|wait| {
            ApiError::too_many(
                format!("too many failed logins; try again in {wait}s"),
                wait,
            )
        })?;

    let who = name.to_owned();
    let user = state.with_read(move |r| r.user_for_login(&who)).await?;
    let (user_id, phc) = match &user {
        Some((id, hash)) => (Some(*id), hash.clone()),
        None => (None, state.0.dummy_hash.clone()),
    };
    let dummy = state.0.dummy_hash.clone();
    let verified =
        blocking(move || auth::verify_password_or_dummy(&password, &phc, &dummy)).await?;

    let Some(user_id) = user_id.filter(|_| verified) else {
        return Err(ApiError::new(
            StatusCode::UNAUTHORIZED,
            "invalid name or password",
        ));
    };
    // Clearing the address too would let anyone with an account try other people's names
    // forever, by signing in as themselves every few guesses.
    let [address, account] = &keys;
    let mut limiter = state.limiter();
    limiter.forgive_latest(address);
    limiter.reset(account);
    Ok(user_id)
}

pub(super) async fn login(
    State(state): State<AppState>,
    Extension(ip): Extension<ClientIp>,
    browser: Browser,
    headers: HeaderMap,
    Json(body): Json<LoginRequest>,
) -> ApiResult<Response> {
    if !session::origin_matches_host(&headers) {
        return Err(ApiError::forbidden("cross-site login refused"));
    }
    let user_id = check_credentials(&state, &ip, &body.name, body.password).await?;
    // An admin who has a passkey that works at this address signs in with it: a password is one
    // more thing that can be read off a disk or guessed. A passkey for another address (the
    // localhost one, from a phone) can't be used here, so it must not lock the admin out.
    // (Told only after the right password, so it names no one.)
    let rp_id = state
        .passkey_host_allowed(&headers, browser)
        .then(|| state.rp_id_for(browser).to_owned());
    let passkey_only = state
        .with_read(move |r| {
            let Some(rp_id) = rp_id else { return Ok(false) };
            let admin = r
                .user_by_id(user_id)?
                .is_some_and(|u| u.role == Role::Admin);
            Ok(admin && r.has_passkey_for(user_id, &rp_id)?)
        })
        .await?;
    if passkey_only {
        log_warn!(
            "auth",
            "an admin tried to sign in with a password but has a passkey"
        );
        return Err(ApiError::forbidden(
            "this admin account signs in with a passkey",
        ));
    }
    issue_session(&state, user_id, &body.name, &headers).await
}

pub(crate) async fn issue_session(
    state: &AppState,
    user_id: UserId,
    name: &str,
    headers: &HeaderMap,
) -> ApiResult<Response> {
    // An account another node vouches for signs in only through that node (a passkey made here
    // would otherwise outlive unpairing it).
    if let Some(home) = state.with_read(move |r| r.home_of(user_id)).await? {
        return Err(ApiError::forbidden(format!(
            "this account signs in through {home}"
        )));
    }
    issue_session_for(
        state,
        user_id,
        name,
        headers,
        session::SESSION_TTL_SECS,
        AdminMode::NotYet,
    )
    .await
}

/// Whether a new admin session may change this computer's settings straight away (for
/// `CONFIRMATION_TTL`). For an admin signed in through another node from a browser on this
/// computer, that stands in for the local passkey check.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum AdminMode {
    Granted,
    NotYet,
}

pub(crate) async fn issue_session_for(
    state: &AppState,
    user_id: UserId,
    name: &str,
    headers: &HeaderMap,
    ttl_secs: u64,
    admin_mode: AdminMode,
) -> ApiResult<Response> {
    let token = session::generate_token();
    let hash = session::token_hash(&token);
    let who = name.to_owned();
    let (role, ttl) = state
        .with_repo(move |r| {
            let role = r.user_by_name(&who)?.map_or(Role::Member, |u| u.role);
            let ttl = session::ttl_for(role, ttl_secs);
            r.purge_expired_sessions()?;
            r.create_session(user_id, &hash, r.now() + ttl)?;
            Ok((role, ttl))
        })
        .await?;

    if admin_mode == AdminMode::Granted && role == Role::Admin {
        state.mark_confirmed(&session::csrf_for(&token));
    }
    let secure = session::is_https(headers, state.0.opts.secure_cookies);
    Ok((
        [(
            header::SET_COOKIE,
            session::session_cookie(&token, secure, ttl),
        )],
        Json(json!({ "user": name, "role": role.as_str(), "csrf": session::csrf_for(&token) })),
    )
        .into_response())
}

pub(super) async fn logout(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> ApiResult<Response> {
    if let Some(token) = session::cookie_token(&headers) {
        let hash = session::token_hash(&token);
        state.with_repo(move |r| r.delete_session(&hash)).await?;
    }
    let secure = session::is_https(&headers, state.0.opts.secure_cookies);
    Ok((
        [(header::SET_COOKIE, session::clear_cookie(secure))],
        Json(json!({ "ok": true })),
    )
        .into_response())
}

pub(super) async fn me(
    State(state): State<AppState>,
    Extension(s): Extension<Session>,
) -> Json<serde_json::Value> {
    // `admin_mode_secs`: how long this browser may still change the machine without another
    // passkey check (0 for anyone not in it).
    Json(json!({
        "id": s.user_id, "user": s.name, "csrf": s.csrf().unwrap_or(""), "role": s.role.as_str(),
        "admin_mode_secs": s.csrf().map_or(0, |c| state.confirmed_secs_left(c)),
    }))
}

pub(super) async fn status(State(state): State<AppState>) -> Json<serde_json::Value> {
    let tools = state.previews().tools();
    Json(json!({
        "version": env!("CARGO_PKG_VERSION"),
        // AGPL-3.0 §13: where this program's source is (Cargo.toml's `repository`).
        "source": env!("CARGO_PKG_REPOSITORY"),
        "license": env!("CARGO_PKG_LICENSE"),
        "ffmpeg": tools.ffmpeg.is_some(),
        "ffprobe": tools.ffprobe.is_some(),
    }))
}
