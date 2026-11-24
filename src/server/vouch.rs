//! Signing in here with an account of another node, and vouching for our own people elsewhere.
//! The messages and their checks are in `identity::signin`; this is the HTTP around them.
//!
//! - `GET /api/signin/homes` (public): the paired nodes this node's admin lets sign people in.
//! - `POST /api/signin/elsewhere` (public): start; remembers a nonce for this browser (a cookie)
//!   and answers the home node's page to send the browser to, with a signed request.
//! - `POST /api/signin/vouch` (signed in, browser): at the home node, vouch for the person.
//! - `POST /api/signin/from` (public): finish; a session for the account linked to that person.
//!
//! A vouched-for session lasts a day at most, so the home node is asked again at least that often;
//! unpairing the home node or turning its right off signs those sessions out at once.

use super::error::{ApiError, ApiResult};
use super::session::{self, Session};
use super::state::AppState;
use crate::client::now_secs as now;
use crate::identity::random_hex;
use crate::identity::signin::{self, Assertion, Request, SIGNIN_TTL_SECS};
use crate::locks::LockOrRecover;
use axum::extract::State;
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use serde::Deserialize;
use serde_json::{json, Value};

/// How long a session vouched for by another node lasts.
pub const VOUCHED_SESSION_SECS: u64 = 24 * 3600;
/// The cookie tying a sign-in to the browser that started it, so nobody can hand someone else a
/// link that signs them in as the sender.
const STATE_COOKIE: &str = "stemma_signin";
/// Most sign-ins waiting at once (each ends within `SIGNIN_TTL_SECS`).
const MAX_PENDING: usize = 1000;

const HTTPS: &str = "https://";

/// A page address the browser can be sent back to: plain http(s), nothing else.
pub(super) fn web_origin(s: &str) -> bool {
    s.starts_with("http://") || s.starts_with(HTTPS)
}

fn forbidden(msg: &str) -> ApiError {
    ApiError::new(StatusCode::FORBIDDEN, msg)
}

/// `GET /api/signin/homes`: the nodes that may sign people in here, for the sign-in page.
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
    /// The home node's public key.
    home: String,
}

/// `POST /api/signin/elsewhere`: start signing in with another node.
pub(super) async fn start(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<StartBody>,
) -> ApiResult<Response> {
    // The page's own address is where the browser comes back to. The exposure guard has already
    // refused a Host this node does not answer at, and the origin must match it.
    let back = headers
        .get(header::ORIGIN)
        .and_then(|v| v.to_str().ok())
        .filter(|o| web_origin(o))
        .map(str::to_owned);
    let Some(back) = back.filter(|_| session::origin_matches_host(&headers)) else {
        return Err(forbidden("start signing in from this node's own page"));
    };
    let home = body.home;
    let peer = state
        .with_read(move |r| r.signin_peer(&home))
        .await?
        .ok_or_else(|| forbidden("that node may not sign people in here"))?;
    let Some(url) = peer.url.clone() else {
        return Err(forbidden("this node does not know where that node is"));
    };
    let nonce = random_hex(16);
    let t = now();
    {
        let mut pending = state.0.signins_pending.lock_or_recover();
        pending.retain(|_, (_, until)| *until > t);
        if pending.len() >= MAX_PENDING {
            return Err(ApiError::too_many(
                "too many sign-ins at once; try again soon",
                30,
            ));
        }
        pending.insert(nonce.clone(), (peer.pubkey.clone(), t + SIGNIN_TTL_SECS));
    }
    let req = signin::request(state.node(), &peer.pubkey, &back, &nonce, t);
    let go = format!(
        "{}/#/vouch/{}",
        url.trim_end_matches('/'),
        signin::encode(&req)
    );
    let mut cookie = format!(
        "{STATE_COOKIE}={nonce}; HttpOnly; SameSite=Lax; Path=/api/signin; Max-Age={SIGNIN_TTL_SECS}"
    );
    if session::is_https(&headers, state.0.opts.secure_cookies) || back.starts_with(HTTPS) {
        cookie.push_str("; Secure");
    }
    log_info!("signin", "sign-in with {} started", peer.name);
    Ok((
        [(header::SET_COOKIE, cookie)],
        Json(json!({ "go": go, "node": peer.name })),
    )
        .into_response())
}

#[derive(Deserialize)]
pub(super) struct VouchBody {
    request: String,
    /// Only say which node is asking; vouch for nothing yet.
    #[serde(default)]
    peek: bool,
}

/// `POST /api/signin/vouch`: at the home node, vouch for the signed-in person at the node that
/// asked. Only from a browser session: a token on a laptop is not the person at the screen.
pub(super) async fn vouch(
    State(state): State<AppState>,
    Extension(s): Extension<Session>,
    Json(body): Json<VouchBody>,
) -> ApiResult<Json<Value>> {
    if s.token_id.is_some() {
        return Err(forbidden(
            "only a person at a browser can sign in elsewhere",
        ));
    }
    let bad = |e: signin::SigninError| ApiError::bad_request(e.to_string());
    let req: Request = signin::decode(&body.request).map_err(bad)?;
    signin::check_request(&req, &state.node().public_hex(), now()).map_err(bad)?;
    if !web_origin(&req.back) || req.back.contains(['#', '?', ' ']) {
        return Err(ApiError::bad_request("that sign-in link is not valid"));
    }
    let same_account = match req.purpose.as_deref() {
        None => false,
        Some(signin::SAME_ACCOUNT) => true,
        Some(_) => {
            return Err(ApiError::bad_request(
                "that link was made for something else",
            ))
        }
    };
    let visitor = req.visitor.clone();
    let peer = state
        .with_read(move |r| r.peer_by_key(&visitor))
        .await?
        .ok_or_else(|| forbidden("this node is not paired with the node asking"))?;
    // Vouching passes on only this node's own accounts: someone another node signed in here is
    // that node's to vouch for, not ours.
    let me = s.user_id;
    if let Some(home) = state.with_read(move |r| r.home_of(me)).await? {
        return Err(forbidden(&format!(
            "you are signed in here through {home}; sign in with {home} instead"
        )));
    }
    // Pairing nodes as one's own hands that node a copy of the person's projects and access, so
    // only a node admin here may agree to it.
    if same_account && s.role != crate::repo::Role::Admin {
        return Err(forbidden(
            "only a node admin can pair a node as their own; sign in as an admin",
        ));
    }
    if body.peek {
        return Ok(Json(json!({
            "node": peer.name, "back": req.back,
            "purpose": if same_account { Some(signin::SAME_ACCOUNT) } else { None },
        })));
    }
    let a = signin::vouch(state.node(), &req, s.user_id, &s.name).map_err(bad)?;
    let page = if same_account {
        "same-account"
    } else {
        "signin-from"
    };
    if same_account {
        log_info!(
            "signin",
            "{} agreed that {} is their own node",
            s.name,
            peer.name
        );
    } else {
        log_info!("signin", "vouched for {} at {}", s.name, peer.name);
    }
    Ok(Json(json!({
        "node": peer.name,
        "go": format!("{}/#/{page}/{}", req.back.trim_end_matches('/'), signin::encode(&a)),
    })))
}

#[derive(Deserialize)]
pub(super) struct FinishBody {
    assertion: String,
}

/// `POST /api/signin/from`: finish signing in with the home node's assertion.
pub(super) async fn finish(
    State(state): State<AppState>,
    super::locality::Here(here): super::locality::Here,
    headers: HeaderMap,
    Json(body): Json<FinishBody>,
) -> ApiResult<Response> {
    if !session::origin_matches_host(&headers) {
        return Err(forbidden("cross-site login refused"));
    }
    let bad = |e: signin::SigninError| ApiError::bad_request(e.to_string());
    let a: Assertion = signin::decode(&body.assertion).map_err(bad)?;
    let t = now();
    signin::check_assertion(&a, &state.node().public_hex(), t).map_err(bad)?;
    // An answer to "pair my nodes" is never a sign-in.
    signin::expect_purpose(&a, None).map_err(bad)?;
    let mine = session::cookie_value(&headers, STATE_COOKIE).unwrap_or("");
    if !session::secrets_equal(mine, &a.nonce) {
        log_warn!(
            "signin",
            "an assertion arrived in a browser that did not start it"
        );
        return Err(forbidden("start signing in from this browser again"));
    }
    let waiting = state.0.signins_pending.lock_or_recover().remove(&a.nonce);
    match waiting {
        Some((home, until)) if home == a.home && until > t => {}
        _ => {
            return Err(forbidden(
                "that sign-in was already used or has expired; start again",
            ))
        }
    }
    let Assertion {
        home, user, name, ..
    } = a;
    let linked = state
        .with_repo(move |r| {
            let Some(peer) = r.signin_peer(&home)? else {
                return Ok(None);
            };
            let (id, local) = r.linked_user(&home, user, &name, &peer.name)?;
            Ok(Some((id, local, peer.name)))
        })
        .await?;
    let Some((id, local, from)) = linked else {
        return Err(forbidden("that node may not sign people in here"));
    };
    log_info!("signin", "{local} signed in through {from}");
    let mut resp =
        super::signin::issue_session_for(&state, id, &local, &headers, VOUCHED_SESSION_SECS, here)
            .await?;
    if let Ok(v) = HeaderValue::from_str(&format!(
        "{STATE_COOKIE}=; HttpOnly; SameSite=Lax; Path=/api/signin; Max-Age=0"
    )) {
        resp.headers_mut().append(header::SET_COOKIE, v);
    }
    Ok(resp)
}

/// Tells every paired node that this node's account `user` must sign in again (its password
/// changed, or it was removed), so sessions this node vouched for end there now rather than
/// within the day. In the background: the change itself never waits on another node.
pub(super) fn sign_out_elsewhere(state: &AppState, user: i64) {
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
            for (name, r) in crate::peer::signout::tell_peers(st.node(), &peers, user) {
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
