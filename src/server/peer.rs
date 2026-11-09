//! Node-to-node endpoints. They sit outside cookie and token sign-in: a caller is another node,
//! proven by an ed25519 signature over the whole request (see `peer::identity`).
//!
//! * `POST /api/peer/pair`: a new node presents a one-time code and its public key.
//! * `GET /api/peer/hello`: a paired node asks who we are and which projects it may read.
//! * `/api/peer/projects/{uid}/…`: what a paired node pulls, behind the same check and only
//!   for projects it was granted: `refs` (our lines), `since` (snapshots it lacks), `signatures`,
//!   `filemeta` (labels and notes) and `objects/{hash}`.

use super::error::{ApiError, ApiResult};
use super::session::ClientIp;
use super::AppState;
use crate::client::now_secs as now;
use crate::model::{Hash, Manifest};
use crate::peer::identity::{
    self, IdentityError, SignedHeaders, HDR_BODY, HDR_NODE, HDR_NONCE, HDR_SIG, HDR_TS,
    PAIRING_AUDIENCE,
};
use crate::peer::push;
use crate::repo::Peer;
use crate::repo::{ProjectId, RepoError};
use axum::body::Body;
use axum::extract::{Path, Query, Request, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::middleware::{self, Next};
use axum::response::IntoResponse;
use axum::response::Response;
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Peer control messages are small; anything bigger is refused before it is read.
const MAX_BODY: usize = 1024 * 1024;
/// A pushed version, file list and chunk are bounded by the same limits a pull applies.
const PUSH_SMALL_OBJECT_BODY: usize = 9 * 1024 * 1024;
const PUSH_MANIFEST_BODY: usize = 257 * 1024 * 1024;
/// The list of versions and lines that closes a push (up to 200,000 ids).
const PUSH_FINISH_BODY: usize = 32 * 1024 * 1024;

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

/// The paired node a request came from (set by [`require_peer`]).
#[derive(Clone)]
pub struct PeerIdentity(pub Peer);

pub fn routes(state: AppState) -> Router<AppState> {
    let known = Router::new()
        .route("/api/peer/hello", get(hello))
        .route("/api/peer/projects/{uid}/refs", get(refs))
        .route("/api/peer/projects/{uid}/since", post(since))
        .route("/api/peer/projects/{uid}/signatures", post(signatures))
        .route("/api/peer/projects/{uid}/filemeta", get(file_meta))
        .route("/api/peer/projects/{uid}/objects/{hash}", get(object))
        .route("/api/peer/projects/{uid}/push/have", post(push_have))
        .route(
            "/api/peer/projects/{uid}/push/objects/{hash}",
            axum::routing::put(push_object),
        )
        .route("/api/peer/projects/{uid}/push/finish", post(push_finish))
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

/// Checks the signature in the headers, for a request addressed to `audience`. The body's hash is
/// part of what is signed, so this needs none of the body: nobody can make this node read a
/// large body without first proving who they are.
fn check_signed(
    parts: &axum::http::request::Parts,
    ip: &str,
    state: &AppState,
    audience: &str,
) -> Result<SignedHeaders, ApiError> {
    let key = format!("peer:{ip}");
    if let Err(wait) = state.limiter().check(&key, Instant::now()) {
        return Err(ApiError::too_many(
            format!("too many rejected peer requests; try again in {wait}s"),
            wait,
        ));
    }
    let fail = |e: ApiError| {
        state.limiter().record_failure(&key, Instant::now());
        e
    };
    let h = signed_headers(&parts.headers).ok_or_else(|| {
        fail(ApiError::new(
            StatusCode::UNAUTHORIZED,
            "peer signature required (the other node may need updating to this version)",
        ))
    })?;
    let target = parts
        .uri
        .path_and_query()
        .map_or_else(|| parts.uri.path().to_owned(), |p| p.as_str().to_owned());
    identity::verify_request(&h, parts.method.as_str(), &target, audience, now())
        .map_err(|e| fail(refuse(&e)))?;
    Ok(h)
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

/// Lets only paired nodes through, and each signed request only once.
pub async fn require_peer(
    State(state): State<AppState>,
    req: Request,
    next: Next,
) -> Result<Response, ApiError> {
    let ip = client_ip(&req);
    let limit = body_limit(req.method().as_str(), req.uri().path(), req.uri().query());
    let (parts, body) = req.into_parts();
    let me = state.node().public_hex();
    let h = check_signed(&parts, &ip, &state, &me)?;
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
    let body = read_signed_body(body, &h, &ip, &state, limit).await?;
    let mut req = Request::from_parts(parts, Body::from(body));
    req.extensions_mut().insert(PeerIdentity(peer));
    Ok(next.run(req).await)
}

/// The proof, made from the pairing secret, that the answering node really holds the code.
/// A node in the middle of the exchange doesn't, so it can't swap in its own key.
pub fn pairing_mac(secret: &str, answerer_pubkey: &str, joiner_pubkey: &str) -> String {
    let key = blake3::derive_key("stemma pairing v2", secret.as_bytes());
    blake3::keyed_hash(
        &key,
        format!("{answerer_pubkey}\n{joiner_pubkey}").as_bytes(),
    )
    .to_hex()
    .to_string()
}

#[derive(Deserialize)]
struct PairBody {
    /// `pairing_proof` over the joiner's key. The code itself is never sent.
    proof: String,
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
    let (parts, body) = req.into_parts();
    let h = check_signed(&parts, &ip.0, &state, PAIRING_AUDIENCE)?;
    let body = read_signed_body(body, &h, &ip.0, &state, MAX_BODY).await?;
    let body: PairBody =
        serde_json::from_slice(&body).map_err(|_| ApiError::bad_request("bad pairing request"))?;
    if let Some(u) = body.url.as_deref() {
        if u.len() > 200 || crate::client::parse_server_url(u).is_err() {
            return Err(ApiError::bad_request("that node address is not valid"));
        }
    }
    let (joiner, name, url, proof) = (h.node.clone(), body.name, body.url, body.proof);
    let paired = state
        .with_repo(move |r| r.pair_with_proof(&proof, &joiner, &name, url.as_deref()))
        .await?;
    let Some((_peer, secret)) = paired else {
        // Guessing codes is rate limited per address like passwords are.
        state
            .limiter()
            .record_failure(&format!("peer:{}", ip.0), Instant::now());
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "that pairing code is wrong, already used, or expired",
        ));
    };
    let me = state.node().public_hex();
    Ok(Json(json!({
        "pubkey": me,
        "name": state.node_name(),
        "mac": pairing_mac(&secret, &me, &h.node),
    })))
}

async fn hello(
    State(state): State<AppState>,
    Extension(PeerIdentity(peer)): Extension<PeerIdentity>,
) -> ApiResult<Json<Value>> {
    let id = peer.id;
    let (projects, push) = state
        .with_read(move |r| Ok((r.peer_projects(id)?, r.peer_push_projects(id)?)))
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

/// The project, if this peer may read it. A project that exists but isn't shared looks exactly
/// like one that doesn't exist.
async fn granted(state: &AppState, peer: &Peer, uid: String) -> ApiResult<ProjectId> {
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
            "head": head.map(|h| h.to_hex()),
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
) -> ApiResult<Json<crate::repo::MetaSet>> {
    let pid = granted(&state, &peer, uid).await?;
    Ok(Json(
        state.with_read(move |r| r.file_meta_export(pid)).await?,
    ))
}

#[derive(Deserialize)]
struct SigBody {
    snapshots: Vec<String>,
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
    let out = state
        .with_read(move |r| {
            let mut out = Vec::new();
            for id in ids {
                if !r.snapshot_in_project(pid, &id)? {
                    continue;
                }
                for (signer, sig) in r.signatures_of(&id)? {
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
    {
        let cache = state
            .0
            .peer_chunks
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some((_, set)) = cache.iter().find(|(h, _)| *h == snapshot) {
            return Ok(set.clone());
        }
    }
    let manifest_id = state
        .with_read(move |r| Ok(r.snapshot(&snapshot)?.snapshot.manifest_id))
        .await?;
    // A file list can be hundreds of megabytes; reading it must not hold up the database.
    let store = state.0.blobs.clone();
    let set: Arc<HashSet<Hash>> = tokio::task::spawn_blocking(move || -> ApiResult<_> {
        let bytes = store
            .get(&manifest_id)
            .map_err(|e| ApiError::from(RepoError::from(e)))?;
        let manifest = Manifest::decode(&bytes).map_err(|e| ApiError::from(RepoError::from(e)))?;
        Ok(Arc::new(
            manifest
                .entries()
                .iter()
                .flat_map(|e| e.chunks.iter().copied())
                .collect(),
        ))
    })
    .await
    .map_err(ApiError::internal)??;
    let mut cache = state
        .0
        .peer_chunks
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if cache.len() >= 4 {
        cache.remove(0);
    }
    cache.push((snapshot, set.clone()));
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
    let bytes = tokio::task::spawn_blocking(move || store.get(&hash))
        .await
        .map_err(ApiError::internal)?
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
            bytes.slice(a as usize..=b as usize),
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

// ---- pushes from a paired node ----

/// The project, if this peer may push into it. Same disguise as reads: an ungranted project
/// looks like one that doesn't exist.
async fn push_granted(state: &AppState, peer: &Peer, uid: String) -> ApiResult<ProjectId> {
    let id = peer.id;
    state
        .with_read(move |r| r.peer_push_project(id, &uid))
        .await?
        .ok_or_else(|| ApiError::not_found("no such project"))
}

/// What each peer has really sent, by project, for the push it is making.
pub type ReceivedSets = Mutex<ReceivedByPeer>;
type ReceivedByPeer = HashMap<(i64, ProjectId), (Arc<HashSet<Hash>>, Instant)>;

/// A push left unfinished for this long has to send its objects again.
const RECEIVED_TTL: Duration = Duration::from_secs(24 * 3600);
/// How many projects' contents are kept for pushes in progress.
const PUSH_KNOWN_CACHED: usize = 2;

impl AppState {
    fn received_sets(&self) -> std::sync::MutexGuard<'_, ReceivedByPeer> {
        self.0
            .push_received
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    fn note_received(&self, peer: i64, pid: ProjectId, id: Hash) {
        let mut sets = self.received_sets();
        sets.retain(|_, (_, at)| at.elapsed() < RECEIVED_TTL);
        let (set, at) = sets
            .entry((peer, pid))
            .or_insert_with(|| (Arc::default(), Instant::now()));
        Arc::make_mut(set).insert(id);
        *at = Instant::now();
    }

    fn received_by(&self, peer: i64, pid: ProjectId) -> Arc<HashSet<Hash>> {
        self.received_sets()
            .get(&(peer, pid))
            .map_or_else(Arc::default, |(set, _)| Arc::clone(set))
    }

    fn forget_received(&self, peer: i64, pid: ProjectId) {
        self.received_sets().remove(&(peer, pid));
    }

    /// The versions of a project and the objects they name. Reading every file list is slow, so
    /// the objects are kept for the batches of a push, under a fingerprint of those lists.
    async fn project_holdings(
        &self,
        pid: ProjectId,
    ) -> ApiResult<(HashSet<Hash>, Arc<HashSet<Hash>>)> {
        let (snapshots, manifests) = self.with_read(move |r| r.project_history(pid)).await?;
        let mut fingerprint = blake3::Hasher::new();
        for m in &manifests {
            fingerprint.update(m.to_hex().as_bytes());
        }
        let fingerprint = fingerprint.finalize();
        let lock = || self.0.push_known.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, objects)) = lock().iter().find(|(f, _)| *f == fingerprint) {
            return Ok((snapshots, Arc::clone(objects)));
        }
        let store = self.0.blobs.clone();
        let objects = Arc::new(
            tokio::task::spawn_blocking(move || push::objects_of(&*store, &manifests))
                .await
                .map_err(ApiError::internal)?,
        );
        let mut cache = lock();
        if cache.len() >= PUSH_KNOWN_CACHED {
            cache.remove(0);
        }
        cache.push((fingerprint, Arc::clone(&objects)));
        Ok((snapshots, objects))
    }
}

async fn push_have(
    State(state): State<AppState>,
    Extension(PeerIdentity(peer)): Extension<PeerIdentity>,
    Path(uid): Path<String>,
    Json(req): Json<push::HaveRequest>,
) -> ApiResult<Json<Value>> {
    let pid = push_granted(&state, &peer, uid).await?;
    let (snapshots, chunks) = push::parse_have(&req).map_err(ApiError::bad_request)?;
    let (known, objects) = state.project_holdings(pid).await?;
    let received = state.received_by(peer.id, pid);
    let store = state.0.blobs.clone();
    let missing_snapshots = push::snapshots_missing(&known, &snapshots);
    let chunks = tokio::task::spawn_blocking(move || {
        let holdings = push::Holdings {
            objects: &objects,
            received: &received,
        };
        push::chunks_missing(&*store, &holdings, &chunks)
    })
    .await
    .map_err(ApiError::internal)?
    .map_err(ApiError::internal)?;
    let room = state.capacity().await?.room();
    Ok(Json(json!({
        "snapshots": missing_snapshots.iter().map(|h| h.to_hex()).collect::<Vec<_>>(),
        "chunks": chunks.iter().map(|h| h.to_hex()).collect::<Vec<_>>(),
        "room": room,
    })))
}

#[derive(Deserialize)]
struct PushObjectQuery {
    kind: String,
}

/// Stores one pushed object after checking its hash and kind, and that it fits.
async fn push_object(
    State(state): State<AppState>,
    Extension(PeerIdentity(peer)): Extension<PeerIdentity>,
    Path((uid, hash)): Path<(String, String)>,
    Query(q): Query<PushObjectQuery>,
    body: axum::body::Bytes,
) -> ApiResult<Json<Value>> {
    let pid = push_granted(&state, &peer, uid).await?;
    let id = parse_hash(&hash)?;
    let kind = push::ObjectKind::parse(&q.kind)
        .ok_or_else(|| ApiError::bad_request("unknown object kind"))?;
    push::check_object(kind, &id, &body).map_err(ApiError::bad_request)?;
    let store = state.0.blobs.clone();
    let exists = {
        let store = store.clone();
        tokio::task::spawn_blocking(move || store.has(&id))
            .await
            .map_err(ApiError::internal)??
    };
    // Either way the sender has just shown it holds these bytes.
    if exists {
        state.note_received(peer.id, pid, id);
        return Ok(Json(json!({ "stored": false })));
    }
    let len = body.len() as u64;
    state.reserve_room(len).await?;
    let stored = tokio::task::spawn_blocking(move || store.put(&body)).await;
    match stored {
        Ok(Ok(_)) => {
            state.note_received(peer.id, pid, id);
            Ok(Json(json!({ "stored": true })))
        }
        Ok(Err(e)) => {
            state.release_room(len);
            Err(e.into())
        }
        Err(e) => {
            state.release_room(len);
            Err(ApiError::internal(e))
        }
    }
}

async fn push_finish(
    State(state): State<AppState>,
    Extension(PeerIdentity(peer)): Extension<PeerIdentity>,
    Path(uid): Path<String>,
    Json(body): Json<push::FinishBody>,
) -> ApiResult<Json<Value>> {
    let pid = push_granted(&state, &peer, uid).await?;
    let (known, objects) = state.project_holdings(pid).await?;
    let received = state.received_by(peer.id, pid);
    let new = push::snapshots_to_record(&known, &body).map_err(ApiError::bad_request)?;
    let store = state.0.blobs.clone();
    // The checks that read every object run with the database free for everyone else.
    let (known, uploaded) = tokio::task::spawn_blocking(move || {
        let holdings = push::Holdings {
            objects: &objects,
            received: &received,
        };
        let uploaded = push::load_uploaded(&*store, &holdings, &new)?;
        Ok::<_, String>((known, uploaded))
    })
    .await
    .map_err(ApiError::internal)?
    .map_err(|e| ApiError::from(RepoError::Invalid(e)))?;
    let peer_id = peer.id;
    let reply = state
        .with_repo(move |r| {
            let reply =
                push::record_finish(r, pid, &peer.name, &peer.pubkey, &body, &known, uploaded)
                    .map_err(RepoError::Invalid)?;
            r.note_peer_activity(peer.id, pid, "received")?;
            Ok(reply)
        })
        .await?;
    state.forget_received(peer_id, pid);
    Ok(Json(json!(reply)))
}

// ---- "Sync now" from the web UI ----

/// The latest background pull for a project.
#[derive(Clone, Default)]
pub struct SyncRun {
    pub running: bool,
    pub finished_at: Option<u64>,
    pub error: Option<String>,
}

/// Names of the peers worth pulling from for this project: paired, with an address, and the
/// source of at least one mirror here.
fn syncable_peers(
    r: &crate::repo::Repo,
    pid: ProjectId,
) -> Result<Vec<String>, crate::repo::RepoError> {
    let mut names = Vec::new();
    for m in r.mirror_status(pid)? {
        let Some(name) = m.peer_name else { continue };
        if r.peer_by_name(&name)?.url.is_some() && !names.contains(&name) {
            names.push(name);
        }
    }
    Ok(names)
}

pub async fn sync_status(
    State(state): State<AppState>,
    Extension(sess): Extension<super::session::Session>,
    Path(project): Path<String>,
) -> ApiResult<Json<Value>> {
    let name = project.clone();
    let n = state
        .with_read(move |r| {
            let pid = r.require(
                &project,
                sess.user_id,
                sess.role,
                crate::repo::Access::Viewer,
            )?;
            Ok(syncable_peers(r, pid)?.len())
        })
        .await?;
    let run = state
        .0
        .peer_sync
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&name)
        .cloned()
        .unwrap_or_default();
    Ok(Json(json!({
        "available": n > 0,
        "running": run.running,
        "finished_at": run.finished_at,
        "error": run.error,
    })))
}

/// Starts a pull from the peers this project was copied from. It runs `stemma peer pull` as a
/// separate process so the web server is never stalled on a slow download, and returns at once.
pub async fn sync_now(
    State(state): State<AppState>,
    Extension(sess): Extension<super::session::Session>,
    Path(project): Path<String>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let name = project.clone();
    let peers = state
        .with_repo(move |r| {
            let pid = r.require(
                &project,
                sess.user_id,
                sess.role,
                crate::repo::Access::Editor,
            )?;
            syncable_peers(r, pid)
        })
        .await?;
    if peers.is_empty() {
        return Err(ApiError::bad_request(
            "this project has no copies from a peer with a known address to sync with",
        ));
    }
    {
        let mut runs = state.0.peer_sync.lock().unwrap_or_else(|e| e.into_inner());
        if runs.get(&name).is_some_and(|r| r.running) {
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                "a sync is already running",
            ));
        }
        runs.insert(
            name.clone(),
            SyncRun {
                running: true,
                ..Default::default()
            },
        );
    }
    let st = state.clone();
    let root = state.0.data_root.clone();
    tokio::task::spawn_blocking(move || {
        let mut error = None;
        for peer in &peers {
            let out = std::env::current_exe().and_then(|exe| {
                std::process::Command::new(exe)
                    .arg("--data-dir")
                    .arg(&root)
                    .args(["peer", "pull", "--"])
                    .arg(peer)
                    .stdin(std::process::Stdio::null())
                    .output()
            });
            match out {
                Ok(o) if o.status.success() => {}
                Ok(o) => {
                    let full = String::from_utf8_lossy(&o.stderr).trim().to_owned();
                    eprintln!("peer sync with {peer} failed: {full}");
                    // Anyone who can view the project sees this, so only the first line,
                    // without the rest of whatever the command printed.
                    let msg: String = full
                        .lines()
                        .next()
                        .unwrap_or("")
                        .chars()
                        .take(200)
                        .collect();
                    error = Some(format!("{peer}: {msg}"));
                }
                Err(e) => error = Some(format!("{peer}: {e}")),
            }
        }
        st.0.peer_sync
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(
                name,
                SyncRun {
                    running: false,
                    finished_at: Some(now()),
                    error,
                },
            );
    });
    Ok((StatusCode::ACCEPTED, Json(json!({ "started": true }))))
}
