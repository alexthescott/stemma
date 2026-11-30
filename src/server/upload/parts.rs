//! Resumable uploads of one large file, in parts.

use super::super::error::{ApiError, ApiResult};
use super::super::session::Session;
use super::super::AppState;
use super::transfer::{pump, ChannelReader};
use super::{
    classify, refuse_bad_name, skip_ignored, with_upload, PartFile, PartGuard, Staged, Verdict,
    MAX_FILES_PER_UPLOAD,
};
use crate::server::error::blocking;
use crate::store::ingest_reader;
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

// ---- resumable uploads: a big file arrives in pieces and survives dropped connections ----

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
            File::create(&file).map_err(ApiError::internal)?;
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

fn find_part(state: &AppState, id: &str, user: i64, part: &str) -> ApiResult<Arc<PartFile>> {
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
    let Some(_guard) = PartGuard::acquire(&p) else {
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
    let part_file = p.clone();
    let worker = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let mut reader = ChannelReader {
            rx,
            cur: Bytes::new(),
        };
        write_at(&part_file, start, &mut reader)
    });
    let pumped = pump(req.into_body(), tx).await;
    let written = worker
        .await
        .map_err(ApiError::internal)?
        .map_err(write_error)?;
    if let Err(e) = pumped {
        // The connection dropped mid-request: keep what arrived, tell nobody (nobody is listening).
        p.len.fetch_add(written, Ordering::AcqRel);
        return Err(e);
    }
    let new_len = p.len.fetch_add(written, Ordering::AcqRel) + written;
    Ok(Json(json!({ "offset": new_len })).into_response())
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

/// The answer for a part that could not be written.
fn write_error(e: io::Error) -> ApiError {
    match e.kind() {
        io::ErrorKind::InvalidData => ApiError::bad_request(e.to_string()),
        io::ErrorKind::StorageFull => ApiError::new(
            StatusCode::INSUFFICIENT_STORAGE,
            "the server's disk is full",
        ),
        _ => ApiError::internal(e),
    }
}

pub async fn part_finish(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
    Path((id, part)): Path<(String, String)>,
) -> ApiResult<Response> {
    let p = find_part(&state, &id, sess.user_id, &part)?;
    let Some(_guard) = PartGuard::acquire(&p) else {
        return Ok(out_of_step(
            p.len.load(Ordering::Acquire),
            "another request is still writing this file",
        ));
    };
    let have = p.len.load(Ordering::Acquire);
    if have != p.declared {
        return Ok(out_of_step(have, "the file is not complete yet"));
    }
    if p.zip {
        let rules = with_upload(&state, &id, sess.user_id, move |u| {
            u.parts.remove(&part);
            Ok(u.rules.clone())
        })?;
        // `p` keeps the temp file until the unpacking is done with it.
        let unpacked = super::zipfile::unpack_into(
            &state,
            &id,
            sess.user_id,
            rules,
            p.file.clone(),
            p.declared,
        )
        .await?;
        return Ok(unpacked.into_response());
    }
    let st = state.clone();
    let part_file = p.clone();
    let rec = blocking(move || {
        let f = File::open(&part_file.file).map_err(ApiError::internal)?;
        ingest_reader(st.blobs(), BufReader::new(f)).map_err(ApiError::from)
    })
    .await?
    .map_err(|e: ApiError| e)?;
    // The declared hash is what lets a cut-off attempt carry on with this part, so bytes that
    // are not that file are never staged, and the part goes so nothing resumes it again.
    if let Some(want) = &p.file_hash {
        if !want.eq_ignore_ascii_case(&rec.file_hash.to_hex()) {
            with_upload(&state, &id, sess.user_id, move |u| {
                u.parts.remove(&part);
                Ok(())
            })?;
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                format!(
                    "{} arrived different from the file that was announced; send it again",
                    p.path
                ),
            ));
        }
    }
    let staged = Staged {
        size: rec.size,
        file_hash: rec.file_hash,
        chunks: rec.chunks,
    };
    let (path, size, file_hash) = (p.path.clone(), staged.size, staged.file_hash.to_hex());
    let done = p.clone();
    with_upload(&state, &id, sess.user_id, move |u| {
        if u.files.len() >= MAX_FILES_PER_UPLOAD && !u.files.contains_key(&path) {
            return Err(ApiError::bad_request("too many files in one upload"));
        }
        u.files.insert(path.clone(), staged);
        // Its bytes are in the store now, so the room it took stays taken.
        done.staged.store(true, Ordering::Release);
        u.parts.remove(&part); // the temp file goes with the last reference
        Ok(())
    })?;
    Ok(Json(json!({ "path": p.path, "size": size, "file_hash": file_hash })).into_response())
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
    Ok(Json(json!({ "ok": true })))
}
