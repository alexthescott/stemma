//! Node-to-node endpoints, outside cookie and token sign-in: a caller is another node, proven by an
//! ed25519 signature over the whole request.

use super::error::{ApiError, ApiResult};
use super::session::ClientIp;
use super::AppState;
use crate::client::now_secs as now;
use crate::identity::signin::HomeUser;
use crate::identity::{
    self, IdentityError, PubKey, SignedHeaders, HDR_BODY, HDR_NODE, HDR_NONCE, HDR_SIG, HDR_SIG_PQ,
    HDR_TS, PAIRING_AUDIENCE,
};
use crate::locks::LockOrRecover;
use crate::model::{Hash, Manifest};
use crate::peer::pairing::pairing_mac;
use crate::repo::Peer;
use crate::repo::{ProjectId, RepoError};
use crate::server::error::blocking;
use axum::body::Body;
use axum::extract::{DefaultBodyLimit, Path, Query, Request, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::middleware::{self, Next};
use axum::response::IntoResponse;
use axum::response::Response;
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::sync::Arc;
use std::time::Instant;

/// Peer control messages are small; anything bigger is refused before it is read.
const MAX_BODY: usize = 1024 * 1024;
/// A pushed version, file list and chunk are bounded by the same limits a pull applies.
const PUSH_SMALL_OBJECT_BODY: usize = 9 * 1024 * 1024;
const PUSH_MANIFEST_BODY: usize = 257 * 1024 * 1024;
/// The list of versions and lines that closes a push (up to 200,000 ids).
const PUSH_FINISH_BODY: usize = 128 * 1024 * 1024;

/// How much of a request body to read, by what the request is. Only push uploads may be large.
fn body_limit(method: &str, path: &str, query: Option<&str>) -> usize {
    if method == "PUT" && path.contains("/push/objects/") {
        return if query.is_some_and(|q| q.contains("kind=manifest")) {
            PUSH_MANIFEST_BODY
        } else {
            PUSH_SMALL_OBJECT_BODY
        };
    }
    if method == "POST" && path.ends_with("/push/finish") {
        return PUSH_FINISH_BODY;
    }
    MAX_BODY
}

#[derive(Clone)]
pub struct PeerIdentity(pub Peer);

pub fn routes(state: AppState) -> Router<AppState> {
    let known = Router::new()
        .route("/api/peer/hello", get(hello))
        .route("/api/peer/addresses", post(addresses))
        .route("/api/peer/bind", post(bind))
        .route("/api/peer/signout", post(signout))
        .route("/api/peer/unpaired", post(unpaired))
        .route("/api/peer/same-account", post(same_account))
        .route("/api/peer/projects/{uid}/refs", get(refs))
        .route("/api/peer/projects/{uid}/since", post(since))
        .route("/api/peer/projects/{uid}/signatures", post(signatures))
        .route("/api/peer/projects/{uid}/filemeta", get(file_meta))
        .route("/api/peer/projects/{uid}/members", get(members))
        .route("/api/peer/projects/{uid}/picture", get(picture))
        .route("/api/peer/projects/{uid}/objects/{hash}", get(object))
        .route(
            "/api/peer/projects/{uid}/push/have",
            post(received::push_have),
        )
        .route(
            "/api/peer/projects/{uid}/push/objects/{hash}",
            axum::routing::put(received::push_object),
        )
        .route(
            "/api/peer/projects/{uid}/push/finish",
            post(received::push_finish),
        )
        // `require_peer` has already bounded and buffered the body (`body_limit`); axum's own 2 MiB
        // default would refuse the larger chunks and file lists of a push.
        .layer(DefaultBodyLimit::disable())
        .layer(middleware::from_fn_with_state(state, require_peer));
    Router::new()
        .route("/api/peer/pair", post(pair))
        .merge(known)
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
        sig_pq: header(h, HDR_SIG_PQ).map(str::to_owned),
        body: header(h, HDR_BODY)?.to_owned(),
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

/// The body's hash is signed, so this needs no body: nobody can make this node read a large body
/// before proving who they are. For pairing, where the key in the request is all there is.
fn check_signed(
    parts: &axum::http::request::Parts,
    ip: &str,
    state: &AppState,
    audience: &str,
) -> Result<SignedHeaders, ApiError> {
    let h = read_signed_headers(parts, ip, state)?;
    identity::verify_request(
        &h,
        parts.method.as_str(),
        &target_of(parts),
        audience,
        now(),
    )
    .map_err(|e| {
        state
            .limiter()
            .record_failure(&format!("peer:{ip}"), Instant::now());
        refuse(&e)
    })?;
    Ok(h)
}

fn target_of(parts: &axum::http::request::Parts) -> String {
    parts
        .uri
        .path_and_query()
        .map_or_else(|| parts.uri.path().to_owned(), |p| p.as_str().to_owned())
}

/// The signature headers, not yet checked, behind the per-address limit on failures. Only for
/// pairing, where a one-time code can be guessed.
fn read_signed_headers(
    parts: &axum::http::request::Parts,
    ip: &str,
    state: &AppState,
) -> Result<SignedHeaders, ApiError> {
    let key = format!("peer:{ip}");
    if let Err(wait) = state.limiter().check(&key, Instant::now()) {
        return Err(too_many(wait));
    }
    let fail = |e: ApiError| {
        state.limiter().record_failure(&key, Instant::now());
        e
    };
    signed_headers(&parts.headers).ok_or_else(|| fail(unsigned()))
}

fn unsigned() -> ApiError {
    ApiError::new(
        StatusCode::UNAUTHORIZED,
        "peer signature required (the other node may need updating to this version)",
    )
}

fn too_many(wait: u64) -> ApiError {
    ApiError::too_many(
        format!("too many rejected peer requests; try again in {wait}s"),
        wait,
    )
}

/// Reads the body of a request whose signature has passed, up to `max` bytes, and checks it is
/// the body that was signed.
async fn read_signed_body(
    body: Body,
    h: &SignedHeaders,
    ip: &str,
    state: &AppState,
    max: usize,
) -> Result<axum::body::Bytes, ApiError> {
    let bytes = axum::body::to_bytes(body, max)
        .await
        .map_err(|_| ApiError::bad_request("peer request body too large"))?;
    if !identity::body_matches(h, &bytes) {
        state
            .limiter()
            .record_failure(&format!("peer:{ip}"), Instant::now());
        return Err(refuse(&IdentityError::BadSignature));
    }
    Ok(bytes)
}

/// Lets only paired nodes through, and each signed request only once. The limit is looked at only
/// for a request that is refused: others at the same address (a proxy, a shared network) must not
/// lock out a node that signs correctly.
pub async fn require_peer(
    State(state): State<AppState>,
    req: Request,
    next: Next,
) -> Result<Response, ApiError> {
    let ip = client_ip(&req);
    let limit = body_limit(req.method().as_str(), req.uri().path(), req.uri().query());
    let (parts, body) = req.into_parts();
    let key = format!("peer:{ip}");
    let fail = |e: ApiError| {
        state
            .limiter()
            .begin_attempt(std::slice::from_ref(&key), Instant::now())
            .map_or_else(too_many, |()| e)
    };
    let h = signed_headers(&parts.headers).ok_or_else(|| fail(unsigned()))?;
    // The request names the Ed25519 key it was signed with; the peer behind it may also have an
    // ML-DSA key pinned, and then that signature is required too (docs/crypto.md, "Node identity
    // and binding").
    let node = h.node.clone();
    let known = state
        .with_read(move |r| {
            let Some(peer) = r.peer_by_signing_key(&node)? else {
                return Ok(None);
            };
            let pq = r.peer_key(&peer.pubkey, identity::Alg::MlDsa87)?;
            Ok(Some((peer, pq)))
        })
        .await?;
    let (me, my_id) = (state.node().public_hex(), state.node().id());
    let Some((peer, pq)) = known else {
        // A stranger learns it is not paired only by signing correctly, as before keys were
        // looked up first: a bad signature reads the same whoever's key it names.
        identity::verify_request_by(
            &h,
            parts.method.as_str(),
            &target_of(&parts),
            &[&me, &my_id],
            now(),
            None,
        )
        .map_err(|e| fail(refuse(&e)))?;
        return Err(fail(ApiError::forbidden("this node is not paired with us")));
    };
    identity::verify_request_by(
        &h,
        parts.method.as_str(),
        &target_of(&parts),
        &[&me, &my_id],
        now(),
        pq.as_deref(),
    )
    .map_err(|e| fail(refuse(&e)))?;
    // Nothing is accepted on Ed25519 alone, except the binding itself, which carries both
    // signatures in its body and is how a freshly paired node gets its ML-DSA key pinned.
    if pq.is_none() && parts.uri.path() != "/api/peer/bind" {
        log_warn!(
            "peer",
            "refused {}: it has not bound an ML-DSA key (it may need updating)",
            peer.name
        );
        return Err(fail(ApiError::forbidden(
            "this node only accepts peers with a post-quantum (ML-DSA) key; update that node",
        )));
    }
    let (nonce, ts, id) = (h.nonce.clone(), h.ts, peer.id);
    // Only a verified, known peer's nonce is recorded, so strangers can't fill the table.
    let fresh = state
        .with_repo(move |r| r.claim_peer_nonce(id, &nonce, ts))
        .await?;
    if !fresh {
        return Err(fail(ApiError::new(
            StatusCode::UNAUTHORIZED,
            "this request was already used",
        )));
    }
    if limit > MAX_BODY {
        // Only a node that may push gets to make this one hold a big body in memory.
        let uid = parts
            .uri
            .path()
            .split('/')
            .nth(4)
            .unwrap_or_default()
            .to_owned();
        let may = state.with_read(move |r| r.peer_push_project(id, &uid));
        if may.await?.is_none() {
            return Err(ApiError::not_found("no such project"));
        }
    }
    let body = read_signed_body(body, &h, &ip, &state, limit).await?;
    let mut req = Request::from_parts(parts, Body::from(body));
    req.extensions_mut().insert(PeerIdentity(peer));
    Ok(next.run(req).await)
}

#[derive(Deserialize)]
struct PairBody {
    /// `pairing_proof` over the joiner's key. The code itself is never sent.
    proof: String,
    name: String,
    #[serde(default)]
    url: Option<String>,
}

async fn pair(
    State(state): State<AppState>,
    Extension(ip): Extension<ClientIp>,
    req: Request,
) -> ApiResult<Json<Value>> {
    let (parts, body) = req.into_parts();
    let h = check_signed(&parts, &ip.0, &state, PAIRING_AUDIENCE)?;
    let body = read_signed_body(body, &h, &ip.0, &state, MAX_BODY).await?;
    let body: PairBody =
        serde_json::from_slice(&body).map_err(|_| ApiError::bad_request("bad pairing request"))?;
    if let Some(u) = body.url.as_deref() {
        if u.len() > 200 || crate::net::host::parse_server_url(u).is_err() {
            return Err(ApiError::bad_request("that node address is not valid"));
        }
    }
    // Checked before the code is spent, so it still works on the node it was meant for.
    if h.node == state.node().public_hex() {
        return Err(ApiError::bad_request(
            "that is this node's own pairing code; run `stemma peer add` on the other node",
        ));
    }
    let joiner = PubKey::parse(&h.node).map_err(|e| ApiError::bad_request(e.to_string()))?;
    let (joined, name, url, proof) = (joiner.clone(), body.name, body.url, body.proof);
    let paired = state
        .with_repo(move |r| r.pair_with_proof(&proof, &joined, &name, url.as_deref()))
        .await?;
    let Some((_peer, secret)) = paired else {
        // Guessing codes is rate limited per address like passwords are.
        state
            .limiter()
            .record_failure(&format!("peer:{}", ip.0), Instant::now());
        return Err(ApiError::forbidden(
            "that pairing code is wrong, already used, or expired",
        ));
    };
    let me = state.node().public_key();
    Ok(Json(json!({
        "pubkey": me,
        "name": state.node_name(),
        "mac": pairing_mac(&secret, &me, &joiner),
    })))
}

async fn hello(
    State(state): State<AppState>,
    Extension(PeerIdentity(peer)): Extension<PeerIdentity>,
) -> ApiResult<Json<Value>> {
    let id = peer.id;
    // The node admin's cloning switch overrides what project admins granted: nothing is listed.
    let cloning = peer.cloning_allowed();
    let (projects, push) = state
        .with_read(move |r| {
            let read = if cloning {
                r.peer_projects(id)?
            } else {
                Vec::new()
            };
            Ok((read, r.peer_push_projects(id)?))
        })
        .await?;
    let listing = |v: Vec<(String, String)>| {
        v.into_iter()
            .map(|(name, uid)| json!({ "name": name, "uid": uid }))
            .collect::<Vec<_>>()
    };
    Ok(Json(json!({
        "node": state.node().public_hex(),
        "name": state.node_name(),
        "you": peer.name,
        "projects": listing(projects),
        // Projects this node accepts pushes to from the caller (they land as `line@you`).
        "push": listing(push),
    })))
}

#[derive(Deserialize)]
struct SameAccountBody {
    /// The assertion this node signed when its person agreed that the caller is their own node.
    assertion: Option<String>,
    /// `other`: the caller says the pairing is a different person's again.
    kind: Option<String>,
}

/// The proof is this node's own live `same-account` assertion for the caller; anything else changes
/// nothing. `other` is always believed: it takes away.
async fn same_account(
    State(state): State<AppState>,
    Extension(PeerIdentity(peer)): Extension<PeerIdentity>,
    Json(body): Json<SameAccountBody>,
) -> ApiResult<Json<Value>> {
    use crate::identity::signin;
    let name = peer.name.clone();
    if body.kind.as_deref() == Some("other") {
        state
            .with_repo(move |r| r.set_peer_kind(&name, crate::repo::PeerKind::Other))
            .await?;
        log_info!(
            "peer",
            "{} says the pairing is a different person's again",
            peer.name
        );
        return Ok(Json(json!({ "kind": "other" })));
    }
    let Some(text) = body.assertion else {
        return Err(ApiError::bad_request("say which assertion, or kind other"));
    };
    let refuse = |e: signin::SigninError| {
        log_warn!(
            "peer",
            "{} sent a same-account proof that does not hold: {e}",
            peer.name
        );
        ApiError::forbidden(e.to_string())
    };
    let a: signin::Assertion = signin::decode(&text).map_err(refuse)?;
    let peer_key = state
        .with_read({
            let p = peer.clone();
            move |r| r.wire_key(&p)
        })
        .await?;
    signin::check_issued(
        &a,
        &state.node().public_hex(),
        &peer_key,
        crate::platform::now_secs(),
    )
    .map_err(refuse)?;
    // This node's own word: both of its signatures must be there.
    signin::check_assertion_pq(&a, Some(&state.node().pq_public())).map_err(refuse)?;
    signin::expect_purpose(&a, Some(signin::SAME_ACCOUNT)).map_err(refuse)?;
    state
        .with_repo(move |r| r.set_peer_kind(&name, crate::repo::PeerKind::Same))
        .await?;
    log_info!(
        "peer",
        "{} is now paired as the same person's node",
        peer.name
    );
    Ok(Json(json!({ "kind": "same" })))
}

#[derive(Deserialize)]
struct AddressesBody {
    addresses: Vec<String>,
}

#[derive(Deserialize)]
struct SignoutBody {
    /// The account's id on the calling node.
    user: HomeUser,
}

/// Ends that account's sessions here. The account is found by the caller's key, so a node signs out
/// only people it vouched for.
async fn signout(
    State(state): State<AppState>,
    Extension(PeerIdentity(peer)): Extension<PeerIdentity>,
    Json(body): Json<SignoutBody>,
) -> ApiResult<Json<Value>> {
    let key = peer.pubkey.clone();
    let ended = state
        .with_repo(move |r| r.end_linked_sessions(&key, body.user))
        .await?;
    if ended > 0 {
        log_info!(
            "signin",
            "{} signed out one of its people here ({ended} sessions)",
            peer.name
        );
    }
    Ok(Json(json!({ "ended": ended })))
}

/// The caller unpaired this node, so its side goes too: every request to it is refused now, and a
/// pairing kept here would only fail. Copies already received stay, as with any unpairing.
async fn unpaired(
    State(state): State<AppState>,
    Extension(PeerIdentity(peer)): Extension<PeerIdentity>,
) -> ApiResult<Json<Value>> {
    let name = peer.name.clone();
    state.with_repo(move |r| r.remove_peer(&name)).await?;
    log_info!(
        "peer",
        "{} unpaired this node; removed its pairing here too",
        peer.name
    );
    super::error::ok_reply()
}

/// A paired node's key binding: pins its ML-DSA key and renames it to its id here. Answers with
/// this node's own, so one exchange binds both ways. why: docs/crypto.md, "Node identity and
/// binding"
async fn bind(
    State(state): State<AppState>,
    Extension(PeerIdentity(peer)): Extension<PeerIdentity>,
    Json(b): Json<identity::Binding>,
) -> ApiResult<Json<Value>> {
    let outcome = state.with_repo(move |r| r.accept_binding(&b)).await;
    match &outcome {
        Ok(crate::repo::node_keys::Bound::Now(p)) => {
            log_info!(
                "peer",
                "{} bound its ML-DSA key and is now known by its id",
                p.name
            );
        }
        Ok(_) => {}
        Err(e) => log_warn!("peer", "refused a key binding from {}: {e:?}", peer.name),
    }
    outcome?;
    Ok(Json(json!({ "binding": state.node().binding() })))
}

/// The address on record changes only when it is no longer among them; loopback is never taken.
async fn addresses(
    State(state): State<AppState>,
    Extension(PeerIdentity(peer)): Extension<PeerIdentity>,
    Json(body): Json<AddressesBody>,
) -> ApiResult<Json<Value>> {
    let keep = crate::peer::announce::address_to_keep(peer.url.as_deref(), &body.addresses);
    let url = match keep {
        Some(new) => {
            let (name, new2) = (peer.name.clone(), new.clone());
            state
                .with_repo(move |r| r.set_peer_url(&name, Some(&new2)))
                .await?;
            log_info!("peer", "{} is now reached at {new}", peer.name);
            Some(new)
        }
        None => peer.url.clone(),
    };
    Ok(Json(json!({ "url": url })))
}

/// A project that exists but isn't shared looks exactly like one that doesn't.
async fn granted(state: &AppState, peer: &Peer, uid: String) -> ApiResult<ProjectId> {
    if !peer.cloning_allowed() {
        return Err(ApiError::not_found("no such project"));
    }
    let id = peer.id;
    state
        .with_read(move |r| r.peer_project(id, &uid))
        .await?
        .ok_or_else(|| ApiError::not_found("no such project"))
}

fn parse_hash(s: &str) -> ApiResult<Hash> {
    s.parse()
        .map_err(|_| ApiError::bad_request("bad object id"))
}

/// This node's own lines of a project (never the mirrors it holds of other nodes' work).
async fn refs(
    State(state): State<AppState>,
    Extension(PeerIdentity(peer)): Extension<PeerIdentity>,
    Path(uid): Path<String>,
) -> ApiResult<Json<Value>> {
    let pid = granted(&state, &peer, uid).await?;
    let lines = state.with_read(move |r| r.local_refs(pid)).await?;
    Ok(Json(json!({
        "lines": lines.into_iter().map(|(name, head)| json!({
            "name": name,
            "head": head.map(crate::model::Hash::to_hex),
        })).collect::<Vec<_>>(),
    })))
}

#[derive(Deserialize)]
struct SinceBody {
    #[serde(default)]
    have: Vec<String>,
}

/// Ids of the snapshots the caller doesn't have yet, given heads it does have.
async fn since(
    State(state): State<AppState>,
    Extension(PeerIdentity(peer)): Extension<PeerIdentity>,
    Path(uid): Path<String>,
    Json(body): Json<SinceBody>,
) -> ApiResult<Json<Value>> {
    let pid = granted(&state, &peer, uid).await?;
    if body.have.len() > 10_000 {
        return Err(ApiError::bad_request("too many ids in `have`"));
    }
    let have = body
        .have
        .iter()
        .map(|h| parse_hash(h))
        .collect::<ApiResult<Vec<_>>>()?;
    let ids = state
        .with_read(move |r| r.snapshots_since(pid, &have))
        .await?;
    Ok(Json(json!({
        "snapshots": ids.iter().map(|h| h.to_hex()).collect::<Vec<_>>(),
    })))
}

/// Labels and notes of the project, tombstones included, so the caller can converge with us.
/// Favorites are personal to this node's users and are never sent.
async fn file_meta(
    State(state): State<AppState>,
    Extension(PeerIdentity(peer)): Extension<PeerIdentity>,
    Path(uid): Path<String>,
    Query(q): Query<MetaQuery>,
) -> ApiResult<Json<crate::repo::MetaSet>> {
    let pid = granted(&state, &peer, uid).await?;
    let comments = q.comments.is_some();
    Ok(Json(
        state
            .with_read(move |r| r.file_meta_export_for(pid, comments))
            .await?,
    ))
}

/// `?comments=1` is how a puller says it understands waveform comments: an older one doesn't ask
/// and gets only ordinary notes.
#[derive(Deserialize)]
struct MetaQuery {
    comments: Option<String>,
}

/// The project's picture, roll and cover, as one record read at once: docs/sync.md, "Project
/// pictures".
async fn picture(
    State(state): State<AppState>,
    Extension(PeerIdentity(peer)): Extension<PeerIdentity>,
    Path(uid): Path<String>,
) -> ApiResult<Json<crate::repo::Picture>> {
    let pid = granted(&state, &peer, uid).await?;
    Ok(Json(state.with_read(move |r| r.picture_export(pid)).await?))
}

/// Who may use the project, by cross-node identity, so a clone can carry its project admins (and,
/// between one person's nodes, everyone's access). Another person's node is told only the owners.
async fn members(
    State(state): State<AppState>,
    Extension(PeerIdentity(peer)): Extension<PeerIdentity>,
    Path(uid): Path<String>,
) -> ApiResult<Json<Value>> {
    let pid = granted(&state, &peer, uid).await?;
    let kind = peer.kind;
    let list = state
        .with_read(move |r| r.members_for_peer(pid, kind))
        .await?;
    Ok(Json(json!({
        "members": list.into_iter().map(|(home, user, name, access)| json!({
            "home": home, "user": user, "name": name, "access": access.as_str(),
        })).collect::<Vec<_>>(),
    })))
}

#[derive(Deserialize)]
struct SigBody {
    snapshots: Vec<String>,
    /// What the asking node can verify; absent from a node older than the list.
    #[serde(default)]
    algs: Vec<String>,
}

/// Signatures held for some of the project's snapshots (any number of signers each).
async fn signatures(
    State(state): State<AppState>,
    Extension(PeerIdentity(peer)): Extension<PeerIdentity>,
    Path(uid): Path<String>,
    Json(body): Json<SigBody>,
) -> ApiResult<Json<Value>> {
    let pid = granted(&state, &peer, uid).await?;
    if body.snapshots.len() > 1000 {
        return Err(ApiError::bad_request("too many snapshots in one request"));
    }
    let ids = body
        .snapshots
        .iter()
        .map(|h| parse_hash(h))
        .collect::<ApiResult<Vec<_>>>()?;
    let accepted = identity::Alg::accepted_by(&body.algs);
    let out = state
        .with_read(move |r| {
            let mut out = Vec::new();
            for id in ids {
                if !r.snapshot_in_project(pid, &id)? {
                    continue;
                }
                for (signer, sig) in r.signatures_of(&id)? {
                    if !identity::sendable(&signer, &accepted) {
                        continue;
                    }
                    out.push(json!({ "snapshot": id.to_hex(), "signer": signer, "sig": sig }));
                }
            }
            Ok(out)
        })
        .await?;
    Ok(Json(json!({ "signatures": out })))
}

#[derive(Deserialize)]
struct ObjectQuery {
    /// The snapshot that makes this object readable: the object is that snapshot, its
    /// manifest, or one of the chunks in the manifest.
    #[serde(rename = "in")]
    snapshot: String,
}

/// Chunk ids of one snapshot's manifest, cached for the few being pulled right now.
async fn chunk_set(state: &AppState, snapshot: Hash) -> ApiResult<Arc<HashSet<Hash>>> {
    let cached = state.0.peer_chunks.lock_or_recover().get(&snapshot);
    if let Some(set) = cached {
        return Ok(set);
    }
    let manifest_id = state
        .with_read(move |r| Ok(r.snapshot(&snapshot)?.snapshot.manifest_id))
        .await?;
    // A file list can be hundreds of megabytes; reading it must not hold up the database.
    let store = state.0.blobs.clone();
    let set: Arc<HashSet<Hash>> = blocking(move || -> ApiResult<_> {
        let bytes = store
            .get(&manifest_id)
            .map_err(|e| ApiError::from(RepoError::from(e)))?;
        let manifest = Manifest::decode_stored(&bytes, &manifest_id)
            .map_err(|e| ApiError::from(RepoError::from(e)))?;
        Ok(Arc::new(
            manifest
                .entries()
                .iter()
                .flat_map(|e| e.chunks.iter().copied())
                .collect(),
        ))
    })
    .await??;
    state
        .0
        .peer_chunks
        .lock_or_recover()
        .insert(snapshot, set.clone());
    Ok(set)
}

async fn object(
    State(state): State<AppState>,
    Extension(PeerIdentity(peer)): Extension<PeerIdentity>,
    Path((uid, hash)): Path<(String, String)>,
    Query(q): Query<ObjectQuery>,
    headers: HeaderMap,
) -> ApiResult<Response> {
    let pid = granted(&state, &peer, uid).await?;
    let (hash, snap) = (parse_hash(&hash)?, parse_hash(&q.snapshot)?);
    let (in_project, manifest_id) = state
        .with_read(move |r| {
            if !r.snapshot_in_project(pid, &snap)? {
                return Ok((false, None));
            }
            Ok((true, Some(r.snapshot(&snap)?.snapshot.manifest_id)))
        })
        .await?;
    let allowed = in_project
        && (hash == snap
            || Some(hash) == manifest_id
            || chunk_set(&state, snap).await?.contains(&hash));
    if !allowed {
        return Err(ApiError::not_found("no such object"));
    }
    let store = state.0.blobs.clone();
    let bytes = blocking(move || store.get(&hash))
        .await?
        .map_err(|e| match e {
            crate::store::StoreError::Missing(_) => ApiError::not_found("object not held here"),
            other => ApiError::internal(other),
        })?;
    let bytes = axum::body::Bytes::from(bytes);
    let size = bytes.len() as u64;
    let range = headers.get(header::RANGE).and_then(|v| v.to_str().ok());
    let (status, body, extra) = match super::files::parse_range(range, size) {
        super::files::RangeSpec::Partial(a, b) => (
            StatusCode::PARTIAL_CONTENT,
            bytes.slice(
                crate::store::clamp_to(a, bytes.len())..=crate::store::clamp_to(b, bytes.len()),
            ),
            Some(format!("bytes {a}-{b}/{size}")),
        ),
        super::files::RangeSpec::Unsatisfiable => {
            return Ok((
                StatusCode::RANGE_NOT_SATISFIABLE,
                [(header::CONTENT_RANGE, format!("bytes */{size}"))],
            )
                .into_response())
        }
        super::files::RangeSpec::Full => (StatusCode::OK, bytes, None),
    };
    let mut resp = (
        status,
        [
            (header::CONTENT_TYPE, "application/octet-stream".to_owned()),
            (header::ACCEPT_RANGES, "bytes".to_owned()),
            (header::CACHE_CONTROL, "no-store".to_owned()),
        ],
        body,
    )
        .into_response();
    if let Some(cr) = extra {
        if let Ok(v) = cr.parse() {
            resp.headers_mut().insert(header::CONTENT_RANGE, v);
        }
    }
    Ok(resp)
}

/// How many snapshots' chunk sets to keep while peers pull them.
pub(super) const PEER_CHUNKS_CACHED: usize = 4;

mod received;
mod sync_now;

pub use received::ReceivedSets;
pub(in crate::server) use received::PUSH_KNOWN_CACHED;
pub use sync_now::{sync_now, sync_status, SyncRun};
