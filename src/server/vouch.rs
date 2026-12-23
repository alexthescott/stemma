//! Signing in here with another node's account, and vouching for ours elsewhere; the messages and
//! checks are in `identity::signin`. A vouched-for session lasts a day at most; unpairing the home
//! node or turning its right off ends those sessions at once.

use super::error::{ApiError, ApiResult};
use super::handshake::{self, Purpose};
use super::session::{self, Session};
use super::state::AppState;
use crate::client::now_secs as now;
use crate::identity::signin::{self, Assertion, Request};
use crate::identity::PubKey;
use crate::repo::UserId;
use axum::extract::State;
use axum::http::{header, HeaderMap, HeaderValue};
use axum::response::Response;
use axum::{Extension, Json};
use serde::Deserialize;
use serde_json::{json, Value};

pub const VOUCHED_SESSION_SECS: u64 = 24 * 3600;

pub(super) const HTTPS: &str = "https://";

/// A page address the browser can be sent back to: plain http(s), nothing else.
pub(super) fn web_origin(s: &str) -> bool {
    s.starts_with("http://") || s.starts_with(HTTPS)
}

pub(super) async fn homes(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    let homes = state
        .with_read(|r| {
            Ok(r.list_peers()?
                .into_iter()
                .filter(|p| p.signin_allowed && p.url.is_some())
                .map(|p| json!({ "name": p.name, "node": p.pubkey }))
                .collect::<Vec<_>>())
        })
        .await?;
    Ok(Json(json!({ "homes": homes })))
}

#[derive(Deserialize)]
pub(super) struct StartBody {
    home: String,
}

pub(super) async fn start(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<StartBody>,
) -> ApiResult<Response> {
    // The exposure guard has already refused a Host this node does not answer at.
    let Some(back) = handshake::back_address(&headers) else {
        return Err(ApiError::forbidden(
            "start signing in from this node's own page",
        ));
    };
    let (peer, home_key) = handshake::signin_home(&state, body.home)
        .await?
        .ok_or_else(|| ApiError::forbidden("that node may not sign people in here"))?;
    let Some(url) = peer.url.clone() else {
        return Err(ApiError::forbidden(
            "this node does not know where that node is",
        ));
    };
    let started = handshake::begin(
        &state,
        &headers,
        &back,
        (&home_key, &url),
        Purpose::SignIn,
        None,
    )?;
    log_info!("signin", "sign-in with {} started", peer.name);
    Ok(started.reply(&peer.name))
}

#[derive(Deserialize)]
pub(super) struct VouchBody {
    request: String,
    /// Only say which node is asking; vouch for nothing yet.
    #[serde(default)]
    peek: bool,
}

/// Only from a browser session: a token on a laptop is not the person at the screen.
pub(super) async fn vouch(
    State(state): State<AppState>,
    Extension(s): Extension<Session>,
    Json(body): Json<VouchBody>,
) -> ApiResult<Json<Value>> {
    session::require_browser(&s, "only a person at a browser can sign in elsewhere")?;
    let bad = |e: signin::SigninError| ApiError::bad_request(e.to_string());
    let req: Request = signin::decode(&body.request).map_err(bad)?;
    signin::check_request(&req, &state.node().public_hex(), now()).map_err(bad)?;
    if !web_origin(&req.back) || req.back.contains(['#', '?', ' ']) {
        return Err(ApiError::bad_request("that sign-in link is not valid"));
    }
    let Some(purpose) = Purpose::from_wire(req.purpose.as_deref()) else {
        return Err(ApiError::bad_request(
            "that link was made for something else",
        ));
    };
    let visitor = req.visitor.clone();
    let (peer, visitor_pq) = state
        .with_read(move |r| {
            let Some(p) = r.peer_by_signing_key(&visitor)? else {
                return Ok(None);
            };
            let pq = r.peer_key(&p.pubkey, crate::identity::Alg::MlDsa87)?;
            Ok(Some((p, pq)))
        })
        .await?
        .ok_or_else(|| ApiError::forbidden("this node is not paired with the node asking"))?;
    signin::check_request_pq(&req, visitor_pq.as_deref()).map_err(bad)?;
    // Vouching passes on only this node's own accounts: someone another node signed in here is
    // that node's to vouch for, not ours.
    let me = s.user_id;
    if let Some(home) = state.with_read(move |r| r.home_of(me)).await? {
        return Err(ApiError::forbidden(format!(
            "you are signed in here through {home}; sign in with {home} instead"
        )));
    }
    // Pairing nodes as one's own hands that node a copy of the person's projects and access, so
    // only a node admin here may agree to it.
    if purpose == Purpose::SameAccount && s.role != crate::repo::Role::Admin {
        return Err(ApiError::forbidden(
            "only a node admin can pair a node as their own; sign in as an admin",
        ));
    }
    if body.peek {
        return Ok(Json(json!({
            "node": peer.name, "back": req.back,
            "purpose": req.purpose,
        })));
    }
    let a = signin::vouch(state.node(), &req, s.user_id.at_home(), &s.name).map_err(bad)?;
    match purpose {
        Purpose::SignIn => log_info!("signin", "vouched for {} at {}", s.name, peer.name),
        Purpose::SameAccount => log_info!(
            "signin",
            "{} agreed that {} is their own node",
            s.name,
            peer.name
        ),
        Purpose::MoveHome => log_info!(
            "signin",
            "{} agreed that {} becomes the home of their account there",
            s.name,
            peer.name
        ),
    }
    Ok(Json(json!({
        "node": peer.name,
        "go": format!("{}/#/{}/{}", req.back.trim_end_matches('/'), purpose.page(), signin::encode(&a)),
    })))
}

#[derive(Deserialize)]
pub(super) struct FinishBody {
    assertion: String,
}

pub(super) async fn finish(
    State(state): State<AppState>,
    browser: super::locality::Browser,
    headers: HeaderMap,
    Json(body): Json<FinishBody>,
) -> ApiResult<Response> {
    if !session::origin_matches_host(&headers) {
        return Err(ApiError::forbidden("cross-site login refused"));
    }
    let a = handshake::open(&state, &body.assertion, Purpose::SignIn)?;
    handshake::check_browser(&headers, Purpose::SignIn, &a)?;
    handshake::claim(&state, &a, Purpose::SignIn, None)?;
    let linked = state
        .with_repo(move |r| {
            let Some(peer) = r.signin_peer(&a.home)? else {
                return Ok(None);
            };
            if !handshake::pq_ok(r, &peer, &a)? {
                return Ok(None);
            }
            let Assertion {
                home, user, name, ..
            } = a;
            let home =
                PubKey::parse(&home).map_err(|e| crate::repo::RepoError::Invalid(e.to_string()))?;
            let (id, local) = r.linked_user(&home, user, &name, &peer.name)?;
            Ok(Some((id, local, peer.name)))
        })
        .await?;
    let Some((id, local, from)) = linked else {
        return Err(ApiError::forbidden("that node may not sign people in here"));
    };
    log_info!("signin", "{local} signed in through {from}");
    let admin_mode = match browser {
        super::locality::Browser::OnThisComputer => super::signin::AdminMode::Granted,
        super::locality::Browser::Elsewhere => super::signin::AdminMode::NotYet,
    };
    let mut resp = super::signin::issue_session_for(
        &state,
        id,
        &local,
        &headers,
        VOUCHED_SESSION_SECS,
        admin_mode,
    )
    .await?;
    if let Some(v) =
        handshake::clear_cookie(Purpose::SignIn).and_then(|c| HeaderValue::from_str(&c).ok())
    {
        resp.headers_mut().append(header::SET_COOKIE, v);
    }
    Ok(resp)
}

/// Ends sessions this node vouched for on every paired node now, not within the day. In the
/// background: never waited on.
pub(super) fn sign_out_elsewhere(state: &AppState, user: UserId) {
    let st = state.clone();
    tokio::spawn(async move {
        let peers = match st.with_read(crate::repo::Repo::list_peers).await {
            Ok(p) => p,
            Err(e) => {
                log_warn!(
                    "signin",
                    "cannot list nodes to sign someone out there: {e:?}"
                );
                return;
            }
        };
        let _ = tokio::task::spawn_blocking(move || {
            for (name, r) in crate::peer::signout::tell_peers(st.node(), &peers, user.at_home()) {
                match r {
                    Ok(()) => log_info!("signin", "told {name} to sign out an account of ours"),
                    Err(e) => {
                        log_debug!("signin", "could not tell {name} to sign someone out: {e}");
                    }
                }
            }
        })
        .await;
    });
}
