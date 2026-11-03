//! Node-to-node endpoints. They sit outside cookie and token sign-in: a caller is another node,
//! proven by an ed25519 signature over the whole request (see `peer::identity`).
//!
//! * `POST /api/peer/pair`: a new node presents a one-time code and its public key.
//! * `GET /api/peer/hello`: a paired node asks who we are and which projects it may read.
//!
//! M23 adds the endpoints that actually move snapshots and objects behind the same check.

use super::error::{ApiError, ApiResult};
use super::session::ClientIp;
use super::AppState;
use crate::peer::identity::{
    self, IdentityError, SignedHeaders, HDR_NODE, HDR_NONCE, HDR_SIG, HDR_TS,
};
use crate::repo::{Peer, RepoError};
use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, StatusCode};
use axum::middleware::{self, Next};
use axum::response::Response;
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

/// Peer control messages are small; anything bigger is refused before it is read.
const MAX_BODY: usize = 1024 * 1024;

/// The paired node a request came from (set by [`require_peer`]).
#[derive(Clone)]
pub struct PeerIdentity(pub Peer);

pub fn routes(state: AppState) -> Router<AppState> {
    let known = Router::new()
        .route("/api/peer/hello", get(hello))
        .layer(middleware::from_fn_with_state(state, require_peer));
    Router::new()
        .route("/api/peer/pair", post(pair))
        .merge(known)
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn header<'a>(h: &'a HeaderMap, name: &str) -> Option<&'a str> {
    h.get(name).and_then(|v| v.to_str().ok())
}

fn signed_headers(h: &HeaderMap) -> Option<SignedHeaders> {
    Some(SignedHeaders {
        node: header(h, HDR_NODE)?.to_owned(),
        ts: header(h, HDR_TS)?.parse().ok()?,
        nonce: header(h, HDR_NONCE)?.to_owned(),
        sig: header(h, HDR_SIG)?.to_owned(),
    })
}

fn refuse(why: &IdentityError) -> ApiError {
    // Same status for every failure: a caller learns nothing about which part was wrong, except
    // that a clock problem is worth fixing.
    match why {
        IdentityError::Stale => ApiError::new(
            StatusCode::UNAUTHORIZED,
            "the request's time is too far from this node's clock; check both clocks",
        ),
        _ => ApiError::new(StatusCode::UNAUTHORIZED, "peer signature not accepted"),
    }
}

fn client_ip(req: &Request) -> String {
    req.extensions()
        .get::<ClientIp>()
        .map_or_else(|| "unknown".to_owned(), |c| c.0.clone())
}

/// Reads the body (bounded) and checks the signature on the request as received.
async fn open_signed(
    req: Request,
    ip: &str,
    state: &AppState,
) -> Result<(axum::http::request::Parts, axum::body::Bytes, SignedHeaders), ApiError> {
    let key = format!("peer:{ip}");
    if let Err(wait) = state.limiter().check(&key, Instant::now()) {
        return Err(ApiError::too_many(
            format!("too many rejected peer requests; try again in {wait}s"),
            wait,
        ));
    }
    let (parts, body) = req.into_parts();
    let fail = |e: ApiError| {
        state.limiter().record_failure(&key, Instant::now());
        e
    };
    let body = axum::body::to_bytes(body, MAX_BODY)
        .await
        .map_err(|_| ApiError::bad_request("peer request body too large"))?;
    let h = signed_headers(&parts.headers).ok_or_else(|| {
        fail(ApiError::new(
            StatusCode::UNAUTHORIZED,
            "peer signature required",
        ))
    })?;
    let target = parts
        .uri
        .path_and_query()
        .map_or_else(|| parts.uri.path().to_owned(), |p| p.as_str().to_owned());
    identity::verify_request(&h, parts.method.as_str(), &target, &body, now())
        .map_err(|e| fail(refuse(&e)))?;
    Ok((parts, body, h))
}

/// Lets only paired nodes through, and each signed request only once.
pub async fn require_peer(
    State(state): State<AppState>,
    req: Request,
    next: Next,
) -> Result<Response, ApiError> {
    let ip = client_ip(&req);
    let (parts, body, h) = open_signed(req, &ip, &state).await?;
    let node = h.node.clone();
    let nonce = h.nonce.clone();
    let ts = h.ts;
    let peer = state
        .with_repo(move |r| {
            let Some(peer) = r.peer_by_key(&node)? else {
                return Ok(None);
            };
            // Only a verified, known peer's nonce is recorded, so strangers can't fill the table.
            Ok(Some((r.claim_peer_nonce(peer.id, &nonce, ts)?, peer)))
        })
        .await?;
    let key = format!("peer:{ip}");
    let peer = match peer {
        Some((true, p)) => p,
        Some((false, _)) => {
            state.limiter().record_failure(&key, Instant::now());
            return Err(ApiError::new(
                StatusCode::UNAUTHORIZED,
                "this request was already used",
            ));
        }
        None => {
            state.limiter().record_failure(&key, Instant::now());
            return Err(ApiError::new(
                StatusCode::FORBIDDEN,
                "this node is not paired with us",
            ));
        }
    };
    let mut req = Request::from_parts(parts, Body::from(body));
    req.extensions_mut().insert(PeerIdentity(peer));
    Ok(next.run(req).await)
}

/// The proof, made from the pairing code, that the answering node really holds the code.
/// A node in the middle of the exchange doesn't, so it can't swap in its own key.
pub fn pairing_mac(code: &str, answerer_pubkey: &str, joiner_pubkey: &str) -> String {
    let key = blake3::derive_key("stemma pairing v1", code.as_bytes());
    blake3::keyed_hash(
        &key,
        format!("{answerer_pubkey}\n{joiner_pubkey}").as_bytes(),
    )
    .to_hex()
    .to_string()
}

#[derive(Deserialize)]
struct PairBody {
    code: String,
    /// What the new node calls itself; we store it under this name.
    name: String,
    #[serde(default)]
    url: Option<String>,
}

async fn pair(
    State(state): State<AppState>,
    Extension(ip): Extension<ClientIp>,
    req: Request,
) -> ApiResult<Json<Value>> {
    let (_parts, body, h) = open_signed(req, &ip.0, &state).await?;
    let body: PairBody =
        serde_json::from_slice(&body).map_err(|_| ApiError::bad_request("bad pairing request"))?;
    let (joiner, name, url, code) = (h.node.clone(), body.name, body.url, body.code.clone());
    let spent = state
        .with_repo(move |r| {
            if r.peer_by_key(&joiner)?.is_some() || r.peer_by_name(&name).is_ok() {
                return Err(RepoError::AlreadyExists(format!(
                    "a peer named {name:?} or with this key (pair again under another name with --as)"
                )));
            }
            if !r.use_peer_invite(&code)? {
                return Ok(false);
            }
            r.add_peer(&name, &joiner, url.as_deref())?;
            Ok(true)
        })
        .await?;
    if !spent {
        // Guessing codes is rate limited per address like passwords are.
        state
            .limiter()
            .record_failure(&format!("peer:{}", ip.0), Instant::now());
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "that pairing code is wrong, already used, or expired",
        ));
    }
    let me = state.node().public_hex();
    Ok(Json(json!({
        "pubkey": me,
        "name": state.node_name(),
        "mac": pairing_mac(&body.code, &me, &h.node),
    })))
}

async fn hello(
    State(state): State<AppState>,
    Extension(PeerIdentity(peer)): Extension<PeerIdentity>,
) -> ApiResult<Json<Value>> {
    let id = peer.id;
    let projects = state.with_repo(move |r| r.peer_projects(id)).await?;
    Ok(Json(json!({
        "node": state.node().public_hex(),
        "name": state.node_name(),
        "you": peer.name,
        "projects": projects
            .into_iter()
            .map(|(name, uid)| json!({ "name": name, "uid": uid }))
            .collect::<Vec<_>>(),
    })))
}
