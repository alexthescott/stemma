//! Pushes from a paired node: it asks what we already hold, sends what we lack, then asks us to
//! record it. Nothing is recorded until every object has arrived and checked out.

use super::{parse_hash, PeerIdentity};
use crate::locks::LockOrRecover;
use crate::model::Hash;
use crate::peer::{push, PeerRef};
use crate::repo::{Peer, ProjectId, RepoError};
use crate::server::error::{blocking, ApiError, ApiResult};
use crate::server::AppState;
use axum::extract::{Path, Query, State};
use axum::{Extension, Json};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// An ungranted project looks like one that doesn't exist.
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
pub(in crate::server) const PUSH_KNOWN_CACHED: usize = 2;

impl AppState {
    fn received_sets(&self) -> std::sync::MutexGuard<'_, ReceivedByPeer> {
        self.0.push_received.lock_or_recover()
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

    /// Reading every file list is slow, so the objects are kept for a push's batches under a
    /// fingerprint of those lists.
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
        let lock = || self.0.push_known.lock_or_recover();
        let cached = lock().get(&fingerprint);
        if let Some(objects) = cached {
            return Ok((snapshots, objects));
        }
        let store = self.0.blobs.clone();
        let objects = Arc::new(blocking(move || push::objects_of(&*store, &manifests)).await?);
        lock().insert(fingerprint, Arc::clone(&objects));
        Ok((snapshots, objects))
    }
}

pub(super) async fn push_have(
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
    let chunks = blocking(move || {
        let holdings = push::Holdings {
            objects: &objects,
            received: &received,
        };
        push::chunks_missing(&*store, &holdings, &chunks)
    })
    .await?
    .map_err(ApiError::internal)?;
    let room = state.capacity().await?.room();
    Ok(Json(json!({
        "snapshots": missing_snapshots.iter().map(|h| h.to_hex()).collect::<Vec<_>>(),
        "chunks": chunks.iter().map(|h| h.to_hex()).collect::<Vec<_>>(),
        "room": room,
        "sig_algs": crate::identity::Alg::supported_names(),
    })))
}

#[derive(Deserialize)]
pub(super) struct PushObjectQuery {
    kind: String,
}

/// Stores one pushed object after checking its hash and kind, and that it fits.
pub(super) async fn push_object(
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
        blocking(move || store.has(&id)).await??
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

pub(super) async fn push_finish(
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
    let (known, uploaded) = blocking(move || {
        let holdings = push::Holdings {
            objects: &objects,
            received: &received,
        };
        let uploaded = push::load_uploaded(&*store, &holdings, &new)?;
        Ok::<_, String>((known, uploaded))
    })
    .await?
    .map_err(|e| ApiError::from(RepoError::Invalid(e)))?;
    let peer_id = peer.id;
    let more = body.more;
    let reply = state
        .with_repo(move |r| {
            let reply = push::record_finish(r, pid, PeerRef::of(&peer), &body, &known, uploaded)
                .map_err(|e| RepoError::Invalid(e.into()))?;
            r.note_peer_activity(peer.id, pid, "received")?;
            Ok(reply)
        })
        .await?;
    // A long push finishes in batches; what it uploaded is needed until the last.
    if !more {
        state.forget_received(peer_id, pid);
    }
    Ok(Json(json!(reply)))
}
