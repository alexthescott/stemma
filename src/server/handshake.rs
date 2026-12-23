//! What sign-in, pairing a node as one's own, and moving an account's home share: a signed request
//! out, a signed assertion back, a single-use nonce (docs/sync-model.md, "Signing in with another
//! node"). The purpose is signed into both messages and kept with the nonce, so an answer to one
//! flow can never be spent as another.

use super::error::{ApiError, ApiResult};
use super::session;
use super::state::AppState;
use super::vouch::{web_origin, HTTPS};
use crate::client::now_secs as now;
use crate::identity::signin::{self, Assertion, SIGNIN_TTL_SECS};
use crate::identity::{random_hex, PubKey};
use crate::locks::LockOrRecover;
use crate::repo::{Peer, Repo, UserId};
use axum::http::{header, HeaderMap};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::json;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Purpose {
    SignIn,
    SameAccount,
    MoveHome,
}

impl Purpose {
    pub(super) fn wire(self) -> Option<&'static str> {
        match self {
            Self::SignIn => None,
            Self::SameAccount => Some(signin::SAME_ACCOUNT),
            Self::MoveHome => Some(signin::MOVE_HOME),
        }
    }

    pub(super) fn from_wire(p: Option<&str>) -> Option<Self> {
        [Self::SignIn, Self::SameAccount, Self::MoveHome]
            .into_iter()
            .find(|k| k.wire() == p)
    }

    pub(super) fn page(self) -> &'static str {
        match self {
            Self::SignIn => "signin-from",
            Self::SameAccount => "same-account",
            Self::MoveHome => "move-home",
        }
    }

    /// Most waiting at once; anyone can start a sign-in, the others need an account.
    fn cap(self) -> usize {
        match self {
            Self::SignIn => 1000,
            Self::SameAccount | Self::MoveHome => 50,
        }
    }

    /// (name, path) of the cookie tying a flow to its browser, so a link handed to someone else
    /// cannot complete it. A pairing has none: it is tied to the signed-in admin.
    fn cookie(self) -> Option<(&'static str, &'static str)> {
        match self {
            Self::SignIn => Some(("stemma_signin", "/api/signin")),
            Self::MoveHome => Some(("stemma_move", "/api/account/move")),
            Self::SameAccount => None,
        }
    }
}

pub(super) struct Pending {
    home: String,
    purpose: Purpose,
    /// `None` for a sign-in: nobody is signed in yet.
    user: Option<UserId>,
    until: u64,
}

pub(super) type PendingMap = std::collections::HashMap<String, Pending>;

/// The Origin, when it is plain http(s) and an address this node answers at.
pub(super) fn back_address(headers: &HeaderMap) -> Option<String> {
    headers
        .get(header::ORIGIN)
        .and_then(|v| v.to_str().ok())
        .filter(|o| web_origin(o))
        .map(str::to_owned)
        .filter(|_| session::origin_matches_host(headers))
}

pub(super) struct Started {
    pub go: String,
    /// `None` for a pairing, which sets no cookie.
    pub cookie: Option<String>,
}

impl Started {
    /// The answer to a sign-in or move start: where to send the browser, and its cookie.
    pub(super) fn reply(self, node: &str) -> Response {
        (
            [(header::SET_COOKIE, self.cookie.unwrap_or_default())],
            Json(json!({ "go": self.go, "node": node })),
        )
            .into_response()
    }
}

/// The pairing `home` names and its key, if it may sign people in here.
pub(super) async fn signin_home(
    state: &AppState,
    home: String,
) -> ApiResult<Option<(Peer, PubKey)>> {
    state
        .with_read(move |r| {
            let Some(p) = r.signin_peer(&home)? else {
                return Ok(None);
            };
            let key = r.wire_key(&p)?;
            Ok(Some((p, key)))
        })
        .await
}

pub(super) fn begin(
    state: &AppState,
    headers: &HeaderMap,
    back: &str,
    (home_key, url): (&str, &str),
    purpose: Purpose,
    user: Option<UserId>,
) -> ApiResult<Started> {
    let nonce = random_hex(16);
    let t = now();
    {
        let mut pending = state.0.handshakes.lock_or_recover();
        pending.retain(|_, p| p.until > t);
        if pending.values().filter(|p| p.purpose == purpose).count() >= purpose.cap() {
            return Err(ApiError::too_many("too many at once; try again soon", 30));
        }
        pending.insert(
            nonce.clone(),
            Pending {
                home: home_key.to_owned(),
                purpose,
                user,
                until: t + SIGNIN_TTL_SECS,
            },
        );
    }
    let req = signin::request_for(state.node(), home_key, back, &nonce, t, purpose.wire());
    let go = format!(
        "{}/#/vouch/{}",
        url.trim_end_matches('/'),
        signin::encode(&req)
    );
    let cookie = purpose.cookie().map(|(name, path)| {
        let mut c = format!(
            "{name}={nonce}; HttpOnly; SameSite=Lax; Path={path}; Max-Age={SIGNIN_TTL_SECS}"
        );
        if session::is_https(headers, state.0.opts.secure_cookies) || back.starts_with(HTTPS) {
            c.push_str("; Secure");
        }
        c
    });
    Ok(Started { go, cookie })
}

/// Shape, signature, recipient and purpose only; the caller still checks the home node and ML-DSA.
pub(super) fn open(state: &AppState, text: &str, purpose: Purpose) -> ApiResult<Assertion> {
    let bad = |e: signin::SigninError| ApiError::bad_request(e.to_string());
    let a: Assertion = signin::decode(text).map_err(bad)?;
    signin::check_assertion(&a, &state.node().public_hex(), now()).map_err(bad)?;
    signin::expect_purpose(&a, purpose.wire()).map_err(bad)?;
    Ok(a)
}

pub(super) fn check_browser(headers: &HeaderMap, purpose: Purpose, a: &Assertion) -> ApiResult<()> {
    let Some((name, _)) = purpose.cookie() else {
        return Ok(());
    };
    let mine = session::cookie_value(headers, name).unwrap_or("");
    if session::secrets_equal(mine, &a.nonce) {
        return Ok(());
    }
    log_warn!(
        "signin",
        "an answer arrived in a browser that did not start it"
    );
    Err(ApiError::forbidden(
        "start again from this browser: this one did not start it",
    ))
}

/// Spends the nonce: only once, and only for the home, purpose and account it was started with.
pub(super) fn claim(
    state: &AppState,
    a: &Assertion,
    purpose: Purpose,
    user: Option<UserId>,
) -> ApiResult<()> {
    let t = now();
    let waiting = state.0.handshakes.lock_or_recover().remove(&a.nonce);
    match waiting {
        Some(p) if p.home == a.home && p.purpose == purpose && p.user == user && p.until > t => {
            Ok(())
        }
        _ => Err(ApiError::forbidden(
            "that was not started here, was already used, or has expired; start again",
        )),
    }
}

/// Logs a warning when the answer lacks a good ML-DSA signature from the home node's pinned key.
pub(super) fn pq_ok(r: &Repo, peer: &Peer, a: &Assertion) -> Result<bool, crate::repo::RepoError> {
    let pq = r.peer_key(&peer.pubkey, crate::identity::Alg::MlDsa87)?;
    let ok = signin::check_assertion_pq(a, pq.as_deref()).is_ok();
    if !ok {
        log_warn!(
            "signin",
            "{} sent an answer without a good ML-DSA signature",
            peer.name
        );
    }
    Ok(ok)
}

pub(super) fn clear_cookie(purpose: Purpose) -> Option<String> {
    purpose
        .cookie()
        .map(|(name, path)| format!("{name}=; HttpOnly; SameSite=Lax; Path={path}; Max-Age=0"))
}
