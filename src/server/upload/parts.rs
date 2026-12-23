use super::super::error::{ApiError, ApiResult};
use super::super::session::Session;
use super::super::AppState;
use super::transfer::{pump, ChannelReader};
use super::{
    classify, refuse_bad_name, skip_ignored, with_upload, PartFile, PartGuard, Staged, Verdict,
};
use crate::repo::UserId;
use crate::server::error::blocking;
use crate::server::error::ok_reply;
use crate::store::ingest_reader_unsynced;
use axum::body::Bytes;
use axum::extract::{Path, Query, Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use serde::Deserialize;
use serde_json::{json, Value};
use std::fs::{File, OpenOptions};
use std::io::{self, BufReader};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use tokio::sync::mpsc;

#[derive(Deserialize)]
pub struct PartInit {
    path: String,
    size: u64,
    /// The whole file's hash. With it, a part left by an attempt that was cut off is carried on.
    file_hash: Option<String>,
    /// A `.zip` to unpack when complete; `path` is then only its name, for messages.
    #[serde(default)]
    zip: bool,
}

/// The `path` a zip part is kept under: no project file can have it, so it never collides.
const ZIP_PART: &str = "\0zip";

pub async fn part_create(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
    Path(id): Path<String>,
    Json(body): Json<PartInit>,
) -> ApiResult<Json<Value>> {
    let rules = with_upload(&state, &id, sess.user_id, |u| Ok(u.rules.clone()))?;
    let verdict = if body.zip {
        Verdict::Keep(ZIP_PART.to_owned())
    } else {
        classify(&rules, &body.path)
    };
    match verdict {
        Verdict::Ignored => skip_ignored(&state, &id, sess.user_id),
        Verdict::Bad(msg) => refuse_bad_name(&state, &id, sess.user_id, msg),
        Verdict::Keep(path) => {
            let (wanted, size, hash) = (path.clone(), body.size, body.file_hash.clone());
            let earlier = with_upload(&state, &id, sess.user_id, move |u| {
                Ok(hash.as_ref().and_then(|h| {
                    u.parts.iter().find_map(|(id, p)| {
                        (p.path == wanted
                            && p.declared == size
                            && p.file_hash.as_ref() == Some(h)
                            && !p.busy.load(Ordering::SeqCst))
                        .then(|| (id.clone(), p.len.load(Ordering::SeqCst)))
                    })
                }))
            })?;
            if let Some((part, offset)) = earlier {
                return Ok(Json(
                    json!({ "part": part, "offset": offset, "path": path }),
                ));
            }
            state.reserve_room(body.size).await?;
            let part_id = super::super::session::generate_token()[..24].to_owned();
            let file = state.0.tmp_dir.join(format!("up-{part_id}.part"));
            if let Err(e) = File::create(&file) {
                // No PartFile yet to hand the room back when it drops.
                state.release_room(body.size);
                return Err(ApiError::internal(e));
            }
            let part = Arc::new(PartFile {
                file,
                path: path.clone(),
                declared: body.size,
                file_hash: body.file_hash,
                len: AtomicU64::new(0),
                busy: AtomicBool::new(false),
                zip: body.zip,
                room: Arc::downgrade(&state.0),
                staged: AtomicBool::new(false),
            });
            let pid = part_id.clone();
            with_upload(&state, &id, sess.user_id, move |u| {
                if u.parts.len() >= 64 {
                    return Err(ApiError::bad_request(
                        "too many unfinished files in this upload",
                    ));
                }
                u.parts.insert(pid, part);
                Ok(())
            })?;
            Ok(Json(json!({ "part": part_id, "offset": 0, "path": path })))
        }
    }
}

fn find_part(state: &AppState, id: &str, user: UserId, part: &str) -> ApiResult<Arc<PartFile>> {
    with_upload(state, id, user, |u| {
        u.parts
            .get(part)
            .cloned()
            .ok_or_else(|| ApiError::not_found("no such partial upload"))
    })
}

pub async fn part_status(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
    Path((id, part)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    let p = find_part(&state, &id, sess.user_id, &part)?;
    Ok(Json(
        json!({ "offset": p.len.load(Ordering::Acquire), "size": p.declared }),
    ))
}

#[derive(Deserialize)]
pub struct AppendParams {
    offset: u64,
}

fn out_of_step(offset: u64, message: &str) -> Response {
    (
        StatusCode::CONFLICT,
        Json(json!({ "error": message, "offset": offset })),
    )
        .into_response()
}

/// Appends the request body at `offset`. If the client's idea of the offset is stale
/// (a retry after a dropped connection), the answer says where to resume from.
pub async fn part_append(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
    Path((id, part)): Path<(String, String)>,
    Query(q): Query<AppendParams>,
    req: Request,
) -> ApiResult<Response> {
    let p = find_part(&state, &id, sess.user_id, &part)?;
    let Some(guard) = PartGuard::acquire(&p) else {
        return Ok(out_of_step(
            p.len.load(Ordering::Acquire),
            "another request is still writing this file",
        ));
    };
    let start = p.len.load(Ordering::Acquire);
    if q.offset != start {
        return Ok(out_of_step(
            start,
            "offset does not match what the server has",
        ));
    }

    let permit = state.try_stream_slot().ok_or_else(ApiError::busy)?;
    let (tx, rx) = mpsc::channel::<Bytes>(4);
    let worker = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let mut reader = ChannelReader {
            rx,
            cur: Bytes::new(),
        };
        append_owned(guard, start, &mut reader)
    });
    let pumped = pump(req.into_body(), tx).await;
    let written = worker
        .await
        .map_err(ApiError::internal)?
        .map_err(write_error)?;
    // The connection dropped mid-request: what arrived is kept, and nobody is listening.
    pumped?;
    Ok(Json(json!({ "offset": start + written })).into_response())
}

/// Writes and counts the bytes, then lets the part go. The guard lives here, not in the request:
/// a request dropped mid-body must not free the part while this task is still writing to it.
fn append_owned(guard: PartGuard, start: u64, reader: &mut impl io::Read) -> io::Result<u64> {
    let written = write_at(&guard.0, start, reader)?;
    guard.0.len.fetch_add(written, Ordering::AcqRel);
    Ok(written)
}

/// Writes what `reader` gives into the part file from byte `start`, never past its declared
/// size. Returns the bytes written; on failure this request's bytes are undone, so a retry at
/// the same offset starts clean.
fn write_at(part: &PartFile, start: u64, reader: &mut impl io::Read) -> io::Result<u64> {
    // Write + seek rather than append mode: on Windows an append-only handle may not
    // truncate, and the rollback below needs to.
    let mut f = OpenOptions::new().write(true).open(&part.file)?;
    // Start exactly where the server's count says, dropping any stray bytes a failed or
    // abandoned earlier request left past it.
    f.set_len(start)?;
    io::Seek::seek(&mut f, io::SeekFrom::Start(start))?;
    let mut buf = vec![0u8; 256 * 1024];
    let mut written = 0u64;
    let result = (|| -> io::Result<u64> {
        loop {
            let n = reader.read(&mut buf)?;
            if n == 0 {
                return Ok(written);
            }
            if start + written + n as u64 > part.declared {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "more data than the declared file size",
                ));
            }
            io::Write::write_all(&mut f, &buf[..n])?;
            written += n as u64;
        }
    })();
    if result.is_err() {
        let _ = f.set_len(start);
    }
    result
}

pub(super) fn write_error(e: io::Error) -> ApiError {
    match e.kind() {
        io::ErrorKind::InvalidData => ApiError::bad_request(e.to_string()),
        io::ErrorKind::StorageFull => ApiError::new(
            StatusCode::INSUFFICIENT_STORAGE,
            "the server's disk is full",
        ),
        _ => ApiError::internal(e),
    }
}

/// Safe to repeat: once a part is staged the same answer comes back, and while an earlier request
/// is still at it the answer is a 409 whose `offset` is the whole size.
pub async fn part_finish(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
    Path((id, part)): Path<(String, String)>,
) -> ApiResult<Response> {
    let done = with_upload(&state, &id, sess.user_id, |u| {
        Ok(u.done_parts.get(&part).cloned())
    })?;
    if let Some(answer) = done {
        return Ok(Json(answer).into_response());
    }
    let p = find_part(&state, &id, sess.user_id, &part)?;
    let Some(guard) = PartGuard::acquire(&p) else {
        return Ok(out_of_step(
            p.len.load(Ordering::Acquire),
            "another request is still writing this file",
        ));
    };
    let have = p.len.load(Ordering::Acquire);
    if have != p.declared {
        return Ok(out_of_step(have, "the file is not complete yet"));
    }
    // On its own task: hashing a big file outlasts a dropped connection, and must not be lost to one.
    let answer = tokio::spawn(finish_owned(state, id, sess.user_id, part, guard))
        .await
        .map_err(ApiError::internal)??;
    Ok(Json(answer).into_response())
}

/// The part stays listed, and busy, until its files are staged.
async fn finish_owned(
    state: AppState,
    id: String,
    user: UserId,
    part: String,
    guard: PartGuard,
) -> ApiResult<Value> {
    let p = guard.0.clone();
    let finished = if p.zip {
        let rules = with_upload(&state, &id, user, |u| Ok(u.rules.clone()))?;
        super::zipfile::unpack_into(&state, &id, user, rules, p.file.clone()).await
    } else {
        stage_part(&state, &id, user, &p).await
    };
    // A zip that won't unpack and bytes that are not the announced file can't be carried on from.
    let spent = p.zip
        || finished
            .as_ref()
            .is_err_and(|e| e.status == StatusCode::CONFLICT);
    with_upload(&state, &id, user, |u| {
        if let Ok(answer) = &finished {
            u.done_parts.insert(part.clone(), answer.clone());
        }
        if finished.is_ok() || spent {
            u.parts.remove(&part); // the temp file goes with the last reference
        }
        Ok(())
    })?;
    finished
}

async fn stage_part(
    state: &AppState,
    id: &str,
    user: UserId,
    p: &Arc<PartFile>,
) -> ApiResult<Value> {
    let st = state.clone();
    let file = p.file.clone();
    let rec = blocking(move || {
        let f = File::open(&file).map_err(ApiError::internal)?;
        ingest_reader_unsynced(st.blobs(), BufReader::new(f)).map_err(ApiError::from)
    })
    .await??;
    // The declared hash is what lets a cut-off attempt carry on with this part, so bytes that
    // are not that file are never staged, and the part goes so nothing resumes it again.
    if let Some(want) = &p.file_hash {
        if !want.eq_ignore_ascii_case(&rec.file_hash.to_hex()) {
            return Err(ApiError::conflict(format!(
                "{} arrived different from the file that was announced; send it again",
                p.path
            )));
        }
    }
    let answer = json!({ "path": p.path, "size": rec.size, "file_hash": rec.file_hash.to_hex() });
    let staged = Staged {
        size: rec.size,
        file_hash: rec.file_hash,
        chunks: rec.chunks,
    };
    with_upload(state, id, user, |u| u.stage(p.path.clone(), staged))?;
    // Its bytes are in the store now, so the room it took stays taken.
    p.staged.store(true, Ordering::Release);
    Ok(answer)
}

pub async fn part_abort(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
    Path((id, part)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    with_upload(&state, &id, sess.user_id, |u| {
        u.parts.remove(&part);
        Ok(())
    })?;
    ok_reply()
}

#[cfg(test)]
mod tests {
    use super::super::PartFile;
    use super::*;
    use std::sync::mpsc as std_mpsc;

    struct Feed(std_mpsc::Receiver<Vec<u8>>, Vec<u8>);

    impl io::Read for Feed {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            while self.1.is_empty() {
                match self.0.recv() {
                    Ok(b) => self.1 = b,
                    Err(_) => return Ok(0),
                }
            }
            let n = buf.len().min(self.1.len());
            buf[..n].copy_from_slice(&self.1.drain(..n).collect::<Vec<_>>());
            Ok(n)
        }
    }

    #[test]
    fn a_part_stays_busy_until_its_writer_has_counted_the_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("p.part");
        File::create(&file).unwrap();
        let part = Arc::new(PartFile {
            file,
            path: "a.wav".into(),
            declared: 100,
            file_hash: None,
            len: AtomicU64::new(0),
            busy: AtomicBool::new(false),
            zip: false,
            room: std::sync::Weak::new(),
            staged: AtomicBool::new(false),
        });
        // The request that took the guard has gone (its future was dropped); the writer has it.
        let guard = PartGuard::acquire(&part).unwrap();
        let (tx, rx) = std_mpsc::channel();
        let writer = std::thread::spawn(move || append_owned(guard, 0, &mut Feed(rx, Vec::new())));
        tx.send(b"hello".to_vec()).unwrap();
        assert!(
            PartGuard::acquire(&part).is_none(),
            "a retry must wait while the old writer is still running"
        );
        drop(tx);
        assert_eq!(writer.join().unwrap().unwrap(), 5);
        assert_eq!(part.len.load(Ordering::Acquire), 5);
        assert!(PartGuard::acquire(&part).is_some());
    }
}
