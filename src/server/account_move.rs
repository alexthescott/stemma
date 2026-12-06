//! Moving an account's home here (docs/sync-model.md, "Moving an account's home"); the new home
//! answers through `vouch::vouch`.

use super::error::{ApiError, ApiResult};
use super::handshake::{self, Purpose};
use super::session::{self, ClientIp, Session};
use super::signin::check_credentials;
use super::state::AppState;
use crate::repo::{Access, Role, Who};
use axum::extract::State;
use axum::http::{header, HeaderMap, HeaderValue};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use serde::Deserialize;
use serde_json::json;

#[derive(Deserialize)]
pub(super) struct StartBody {
    /// The paired node to become the home, by name or key.
    home: String,
    /// Asked again: moving ends the way in that holds it.
    password: String,
}

pub(super) async fn start(
    State(state): State<AppState>,
    Extension(s): Extension<Session>,
    Extension(ip): Extension<ClientIp>,
    headers: HeaderMap,
    Json(body): Json<StartBody>,
) -> ApiResult<Response> {
    if s.token_id.is_some() {
        return Err(ApiError::forbidden(
            "only a person at a browser can move their account",
        ));
    }
    let Some(back) = handshake::back_address(&headers) else {
        return Err(ApiError::forbidden("start from this node's own page"));
    };
    if s.role == Role::Admin {
        return Err(ApiError::forbidden(
            "a node admin's account cannot move: make someone else an admin and this account a member first",
        ));
    }
    let me = s.user_id;
    if let Some(home) = state.with_read(move |r| r.home_of(me)).await? {
        return Err(ApiError::forbidden(format!(
            "this account already signs in through {home}"
        )));
    }
    let id = check_credentials(&state, &ip, &s.name, body.password).await?;
    if id != s.user_id {
        return Err(ApiError::forbidden("that is not this account's password"));
    }
    let home = body.home;
    let (peer, home_key) = state
        .with_read(move |r| {
            let Some(p) = r.signin_peer(&home)? else {
                return Ok(None);
            };
            let key = r.wire_key(&p)?;
            Ok(Some((p, key)))
        })
        .await?
        .ok_or_else(|| {
            ApiError::forbidden(
                "that node is not allowed to sign people in here; ask this node's admin to turn on \"sign in with this node\" for it",
            )
        })?;
    let Some(url) = peer.url.clone() else {
        return Err(ApiError::bad_request(
            "this node has no address on record for that node, so your browser can't be sent there; set its address first",
        ));
    };
    let started = handshake::begin(
        &state,
        &headers,
        &back,
        (&home_key, &url),
        Purpose::MoveHome,
        Some(s.user_id),
    )?;
    log_info!(
        "signin",
        "{} started moving their account to {}",
        s.name,
        peer.name
    );
    Ok((
        [(header::SET_COOKIE, started.cookie.unwrap_or_default())],
        Json(json!({ "go": started.go, "node": peer.name })),
    )
        .into_response())
}

#[derive(Deserialize)]
pub(super) struct FinishBody {
    assertion: String,
}

pub(super) async fn finish(
    State(state): State<AppState>,
    Extension(s): Extension<Session>,
    headers: HeaderMap,
    Json(body): Json<FinishBody>,
) -> ApiResult<Response> {
    if s.token_id.is_some() || !session::origin_matches_host(&headers) {
        return Err(ApiError::forbidden("finish from this node's own page"));
    }
    let a = handshake::open(&state, &body.assertion, Purpose::MoveHome)?;
    handshake::check_browser(&headers, Purpose::MoveHome, &a)?;
    handshake::claim(&state, &a, Purpose::MoveHome, Some(s.user_id))?;
    let user = s.user_id;
    let (peer_name, offered, skipped) = state
        .with_repo(move |r| {
            let Some(peer) = r.signin_peer(&a.home)? else {
                return Ok(None);
            };
            if !handshake::pq_ok(r, &peer, &a)? {
                return Ok(None);
            }
            let who = Who {
                user_id: user,
                role: Role::Member,
            };
            let owned: Vec<String> = r
                .projects_for(who)?
                .into_iter()
                .filter(|(_, access)| *access == Access::Owner)
                .map(|(p, _)| p.name)
                .collect();
            r.convert_to_linked(user, &a.home, a.user)?;
            // A node admin's cloning switch outranks a project admin's offer.
            let (mut offered, mut skipped) = (Vec::new(), Vec::new());
            for name in owned {
                if peer.cloning_allowed() {
                    r.allow_peer(&peer.name, &name)?;
                    offered.push(name);
                } else {
                    skipped.push(name);
                }
            }
            Ok(Some((peer.name, offered, skipped)))
        })
        .await?
        .ok_or_else(|| ApiError::forbidden("that node may not sign people in here"))?;
    log_info!("signin", "{} now signs in through {peer_name}", s.name);
    let mut resp = Json(json!({
        "node": peer_name, "offered": offered, "skipped": skipped,
    }))
    .into_response();
    if let Some(v) =
        handshake::clear_cookie(Purpose::MoveHome).and_then(|c| HeaderValue::from_str(&c).ok())
    {
        resp.headers_mut().append(header::SET_COOKIE, v);
    }
    Ok(resp)
}
