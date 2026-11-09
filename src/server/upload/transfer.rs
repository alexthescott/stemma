//! Receiving a file's bytes from a request body.

use super::super::error::{ApiError, ApiResult};
use super::super::session::Session;
use super::super::AppState;
use super::{classify, with_upload, Staged, Verdict, MAX_FILES_PER_UPLOAD, MAX_PROBLEMS};
use crate::store::ingest_reader;
use axum::body::{Body, Bytes};
use axum::extract::{Path, Query, Request, State};
use axum::http::StatusCode;
use axum::{Extension, Json};
use serde::Deserialize;
use serde_json::{json, Value};
use std::fs::File;
use std::io::{self, Read};
use tokio::sync::mpsc;
use tokio_stream::StreamExt;

// ---- streaming bridge: async request body -> blocking reader ----

pub(super) struct ChannelReader {
    pub(super) rx: mpsc::Receiver<Bytes>,
    pub(super) cur: Bytes,
}

impl Read for ChannelReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        while self.cur.is_empty() {
            match self.rx.blocking_recv() {
                Some(b) => self.cur = b,
                None => return Ok(0),
            }
        }
        let n = buf.len().min(self.cur.len());
        buf[..n].copy_from_slice(&self.cur.split_to(n));
        Ok(n)
    }
}

pub(super) async fn pump(body: Body, tx: mpsc::Sender<Bytes>) -> ApiResult<()> {
    let mut stream = body.into_data_stream();
    while let Some(chunk) = stream.next().await {
        let bytes = chunk.map_err(|_| ApiError::bad_request("upload was interrupted"))?;
        if tx.send(bytes).await.is_err() {
            break; // the consumer failed; its error is reported by the caller
        }
    }
    Ok(())
}

pub(super) async fn drain(body: Body) {
    let mut stream = body.into_data_stream();
    while stream.next().await.is_some() {}
}

async fn ingest_stream(state: &AppState, body: Body) -> ApiResult<Staged> {
    let permit = state.try_stream_slot().ok_or_else(ApiError::busy)?;
    let (tx, rx) = mpsc::channel::<Bytes>(4);
    let st = state.clone();
    let worker = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        ingest_reader(
            st.blobs(),
            ChannelReader {
                rx,
                cur: Bytes::new(),
            },
        )
    });
    let pumped = pump(body, tx).await;
    let rec = worker.await.map_err(ApiError::internal)??;
    pumped?;
    Ok(Staged {
        size: rec.size,
        file_hash: rec.file_hash,
        chunks: rec.chunks,
    })
}

/// Removes a staging file when dropped, unless disarmed. A handler future is dropped when the
/// client disconnects, which skips any cleanup written after an `.await`.
struct RemoveOnDrop(Option<std::path::PathBuf>);

impl RemoveOnDrop {
    fn disarm(&mut self) {
        self.0 = None;
    }
}

impl Drop for RemoveOnDrop {
    fn drop(&mut self) {
        if let Some(p) = self.0.take() {
            let _ = std::fs::remove_file(p);
        }
    }
}

pub(super) async fn spool_to_file(
    state: &AppState,
    body: Body,
    dest: std::path::PathBuf,
) -> ApiResult<()> {
    let permit = state.try_stream_slot().ok_or_else(ApiError::busy)?;
    let (tx, rx) = mpsc::channel::<Bytes>(4);
    let path = dest.clone();
    let mut cleanup = RemoveOnDrop(Some(dest.clone()));
    let worker = tokio::task::spawn_blocking(move || -> io::Result<()> {
        let _permit = permit;
        let mut f = File::create(&path)?;
        io::copy(
            &mut ChannelReader {
                rx,
                cur: Bytes::new(),
            },
            &mut f,
        )?;
        // No fsync: this is a scratch copy that is unpacked and deleted, and a crash just
        // discards it (stale temp files are swept at startup).
        Ok(())
    });
    let pumped = pump(body, tx).await;
    let written = worker.await.map_err(ApiError::internal)?;
    pumped?;
    written.map_err(ApiError::internal)?;
    cleanup.disarm();
    Ok(())
}

#[derive(Deserialize)]
pub struct FileParams {
    path: String,
}

/// The size a client announced for a request body (0 when it didn't say).
pub(super) fn announced_len(h: &axum::http::HeaderMap) -> u64 {
    h.get(axum::http::header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse().ok())
        .unwrap_or(0)
}

pub async fn put_file(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
    Path(id): Path<String>,
    Query(q): Query<FileParams>,
    req: Request,
) -> ApiResult<Json<Value>> {
    let rules = with_upload(&state, &id, sess.user_id, |u| Ok(u.rules.clone()))?;
    let announced = announced_len(req.headers());
    let body = req.into_body();
    match classify(&rules, &q.path) {
        Verdict::Ignored => {
            drain(body).await;
            with_upload(&state, &id, sess.user_id, |u| {
                u.skipped += 1;
                Ok(())
            })?;
            Ok(Json(json!({ "skipped": true })))
        }
        Verdict::Bad(msg) => {
            drain(body).await;
            let m = msg.clone();
            with_upload(&state, &id, sess.user_id, move |u| {
                if u.problems.len() < MAX_PROBLEMS {
                    u.problems.push(m);
                }
                Ok(())
            })?;
            Err(ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, msg))
        }
        Verdict::Keep(path) => {
            // Refuse before a byte is stored when the file can't fit under the storage limit.
            if let Err(e) = state.reserve_room(announced).await {
                drain(body).await;
                return Err(e);
            }
            let staged = match ingest_stream(&state, body).await {
                Ok(s) => s,
                Err(e) => {
                    state.release_room(announced);
                    return Err(e);
                }
            };
            let size = staged.size;
            let file_hash = staged.file_hash.to_hex();
            let p = path.clone();
            with_upload(&state, &id, sess.user_id, move |u| {
                if u.files.len() >= MAX_FILES_PER_UPLOAD && !u.files.contains_key(&p) {
                    return Err(ApiError::bad_request("too many files in one upload"));
                }
                u.files.insert(p, staged);
                Ok(())
            })?;
            // The hash lets a sync client notice that a file changed while it was being sent.
            Ok(Json(
                json!({ "path": path, "size": size, "file_hash": file_hash }),
            ))
        }
    }
}
