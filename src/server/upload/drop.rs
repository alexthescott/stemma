//! Drop slots: a sync client on this computer hands a big file over as a copy-on-write clone
//! instead of sending its bytes, so the store and the folder share disk space. The server names
//! every path (a slot in its own `tmp/`); it never opens a path a client gives it, and only a
//! request from this computer, straight to this server, gets a slot.
//! The other way, a stored clone is lent to such a client for a download (`clone_out`).
//! Why: docs/decisions/2026-12-13-store-clone-file-objects.md, "Linked folders".

use super::super::error::{blocking, ApiError, ApiResult};
use super::super::locality::Browser;
use super::super::session::Session;
use super::super::AppState;
use super::{classify, refuse_bad_name, skip_ignored, with_upload, Staged, Verdict};
use crate::model::Hash;
use crate::store::FileRecord;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::{Extension, Json};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Slots handed out and not yet used, per upload. A client uses one at a time per thread.
const MAX_OPEN_SLOTS: usize = 64;

/// Only files at least this big are offered a slot: smaller ones gain nothing from a clone.
const DROP_MIN_BYTES: u64 = crate::store::MAX_CHUNK as u64;

/// Where a client may put one clone. The file is removed when the last reference goes (used,
/// upload finished or cancelled, server restarted).
pub(super) struct DropSlot {
    file: std::path::PathBuf,
    path: String,
}

impl Drop for DropSlot {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.file);
    }
}

#[derive(Deserialize)]
pub struct DropRequest {
    path: String,
    size: u64,
}

/// `{"slot": id, "at": absolute path}`: clone the file to `at`, then `POST …/drop/{slot}`.
/// 403 for a request from elsewhere; the client then sends the bytes as usual.
pub async fn drop_create(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
    browser: Browser,
    Path(id): Path<String>,
    Json(body): Json<DropRequest>,
) -> ApiResult<Json<Value>> {
    if browser != Browser::OnThisComputer {
        return Err(ApiError::forbidden(
            "a file can be handed over without sending it only on the node's own computer",
        ));
    }
    let rules = with_upload(&state, &id, sess.user_id, |u| Ok(u.rules.clone()))?;
    let path = match classify(&rules, &body.path) {
        Verdict::Ignored => return skip_ignored(&state, &id, sess.user_id),
        Verdict::Bad(msg) => return refuse_bad_name(&state, &id, sess.user_id, msg),
        Verdict::Keep(p) => p,
    };
    if body.size < DROP_MIN_BYTES {
        return Err(ApiError::bad_request(
            "small files are sent, not handed over",
        ));
    }
    let slot = super::super::session::generate_token()[..32].to_owned();
    let file = state.0.tmp_dir.join(format!("drop-{slot}.clone"));
    let at = file.to_string_lossy().into_owned();
    let held = Arc::new(DropSlot { file, path });
    with_upload(&state, &id, sess.user_id, |u| {
        if u.drops.len() >= MAX_OPEN_SLOTS {
            return Err(ApiError::new(
                StatusCode::TOO_MANY_REQUESTS,
                "too many files waiting to be handed over",
            ));
        }
        u.drops.insert(slot.clone(), held);
        Ok(())
    })?;
    Ok(Json(json!({ "slot": slot, "at": at })))
}

#[derive(Deserialize)]
pub struct DropDone {
    /// What the client hashed; a clone that differs means the file changed meanwhile.
    file_hash: String,
    size: u64,
}

/// Stores the clone the client put in the slot, as a clone again when the store can (sharing
/// space), else as chunks. Replies like `PUT …/file`.
pub async fn drop_finish(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
    browser: Browser,
    Path((id, slot)): Path<(String, String)>,
    Json(body): Json<DropDone>,
) -> ApiResult<Json<Value>> {
    if browser != Browser::OnThisComputer {
        return Err(ApiError::forbidden(
            "a file can be handed over without sending it only on the node's own computer",
        ));
    }
    let want: Hash = body
        .file_hash
        .parse()
        .map_err(|_| ApiError::bad_request("file_hash is not a hash"))?;
    let held = with_upload(&state, &id, sess.user_id, |u| {
        u.drops
            .remove(&slot)
            .ok_or_else(|| ApiError::not_found("no such slot"))
    })?;
    check_slot_holds(&held.file, body.size)?;
    let (rec, cloned) = store_from_slot(&state, held.file.clone(), body.size).await?;
    let path = held.path.clone();
    drop(held);
    if rec.file_hash != want {
        state.release_room(body.size);
        // What was stored is unreferenced and goes at the next gc.
        return Err(ApiError::conflict(
            "the file changed while it was being handed over",
        ));
    }
    if cloned {
        state
            .with_repo(|r| r.note_store_feature(crate::repo::FILE_OBJECTS))
            .await?;
    }
    let (size, file_hash) = (rec.size, rec.file_hash.to_hex());
    let staged = Staged {
        size: rec.size,
        file_hash: rec.file_hash,
        chunks: rec.chunks,
    };
    let p = path.clone();
    with_upload(&state, &id, sess.user_id, move |u| u.stage(p, staged))?;
    Ok(Json(json!({
        "path": path,
        "size": size,
        "file_hash": file_hash,
        "shared": cloned,
    })))
}

/// Only what is at the slot's own path, and only a regular file (a symlink would be followed to
/// wherever the client pointed it).
fn check_slot_holds(file: &std::path::Path, size: u64) -> ApiResult<()> {
    let meta = std::fs::symlink_metadata(file)
        .map_err(|_| ApiError::bad_request("nothing was put in the slot"))?;
    if !meta.file_type().is_file() || meta.len() != size {
        return Err(ApiError::bad_request(
            "the slot does not hold a file of the size given",
        ));
    }
    Ok(())
}

/// Stores the slot's file as a clone when the store can, else as chunks; true when it was a
/// clone. The room it takes stays reserved only when this succeeds.
async fn store_from_slot(
    state: &AppState,
    source: std::path::PathBuf,
    size: u64,
) -> ApiResult<(FileRecord, bool)> {
    state.reserve_room(size).await?;
    let Some(permit) = state.try_stream_slot() else {
        state.release_room(size);
        return Err(ApiError::busy());
    };
    let st = state.clone();
    let stored = blocking(move || {
        let _permit = permit;
        let blobs = st.blobs();
        // A clone of the client's clone: a new, independent file, even if the client put a hard
        // link in the slot instead.
        let (rec, cloned) = match blobs.ingest_clone(&source)? {
            Some(rec) => (rec, true),
            None => (
                crate::store::ingest_reader_unsynced(blobs, std::fs::File::open(&source)?)?,
                false,
            ),
        };
        blobs.sync_barrier()?;
        Ok::<_, crate::store::StoreError>((rec, cloned))
    })
    .await?;
    stored.map_err(|e| {
        state.release_room(size);
        e.into()
    })
}

/// Clones lent to a client on this computer for a download, removed when it says it is done, after
/// [`LENT_TTL`], or at startup (`tmp/out-*.clone`).
#[derive(Default)]
pub struct Lent(Mutex<HashMap<String, Loan>>);

/// Who it was lent to, the clone, and when.
type Loan = (i64, Arc<DropSlot>, Instant);

const LENT_TTL: Duration = Duration::from_secs(600);

impl Lent {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, Loan>> {
        use crate::locks::LockOrRecover;
        let mut map = self.0.lock_or_recover();
        map.retain(|_, (_, _, at)| at.elapsed() < LENT_TTL);
        map
    }
}

#[derive(Deserialize)]
pub struct LendRequest {
    #[serde(rename = "ref")]
    reference: Option<String>,
    path: String,
}

/// `{"slot", "at"}`: a clone of the stored file at `at` for the client to clone into its folder,
/// then `DELETE /api/clone-out/{slot}`. 404 when the store keeps no clone of it (or cannot clone
/// one here); the client then downloads it as usual.
pub async fn clone_out(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
    browser: Browser,
    Path(project): Path<String>,
    Json(body): Json<LendRequest>,
) -> ApiResult<Json<Value>> {
    if browser != Browser::OnThisComputer {
        return Err(ApiError::forbidden(
            "a file can be lent as a clone only on the node's own computer",
        ));
    }
    let entry =
        super::super::api::requested_entry(&state, &sess, project, body.reference, &body.path)
            .await?;
    if entry.size < DROP_MIN_BYTES {
        return Err(ApiError::bad_request("small files are downloaded"));
    }
    let slot = super::super::session::generate_token()[..32].to_owned();
    let file = state.0.tmp_dir.join(format!("out-{slot}.clone"));
    let held = Arc::new(DropSlot {
        file: file.clone(),
        path: entry.path.clone(),
    });
    let st = state.clone();
    let target = file.clone();
    let made = blocking(move || st.blobs().clone_out(&entry.file_hash, &target)).await??;
    if !made {
        return Err(ApiError::not_found("this file is not kept as a clone here"));
    }
    state
        .0
        .lent
        .lock()
        .insert(slot.clone(), (sess.user_id, held, Instant::now()));
    Ok(Json(json!({ "slot": slot, "at": file.to_string_lossy() })))
}

/// The client has its own clone now; the lent one goes.
pub async fn clone_out_done(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
    Path(slot): Path<String>,
) -> ApiResult<Json<Value>> {
    let mut map = state.0.lent.lock();
    if map
        .get(&slot)
        .is_some_and(|(user, _, _)| *user == sess.user_id)
    {
        map.remove(&slot);
    }
    drop(map);
    super::super::error::ok_reply()
}
