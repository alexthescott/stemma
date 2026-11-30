//! Playing a node's audio from this computer's synced copy (`client::localcopy`).
//!
//! The page asks `play/check` first, waits a few seconds at most, and falls back to the node's own
//! file when the copy is not here. `play` then streams the copy with byte ranges, so seeking
//! works. Only audio is served, and only a file whose content hash is the one asked for.

use super::super::error::ApiError;
use super::super::files::{parse_range, produce_file, RangeSpec};
use super::local_files::content_type;
use super::{blocking, LocalState};
use crate::client::localcopy::{self, Found, Want};
use axum::body::{Body, Bytes};
use axum::extract::{Extension, Query};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;

#[derive(Deserialize)]
pub(super) struct PlayQuery {
    project: String,
    /// Where the file is in the project.
    path: String,
    /// Its content hash and size, as the node lists them.
    hash: String,
    size: u64,
    /// The version the page shows, to say whether the folder last synced to it.
    #[serde(default)]
    snapshot: Option<String>,
}

impl PlayQuery {
    fn want(&self) -> Want<'_> {
        Want {
            project: &self.project,
            path: &self.path,
            hash: &self.hash,
            size: self.size,
        }
    }
}

/// Whether the copy is here: `{found: true}`, or `{found: false, reason, synced_here}` where
/// `synced_here` says a folder last matched the version being shown (so a miss is news).
pub(super) async fn get_play_check(
    Extension(st): Extension<LocalState>,
    Query(q): Query<PlayQuery>,
) -> Result<Json<Value>, ApiError> {
    let v = blocking(move || {
        let found = localcopy::find(st.cfg(), &q.want(), &st.memo)?;
        if matches!(found, Found::Here { .. }) {
            return Ok(json!({ "found": true }));
        }
        if found != Found::NotLinked {
            log_debug!(
                "play",
                "{} not in a synced folder ({})",
                q.project,
                found.reason()
            );
        }
        let synced_here = q
            .snapshot
            .as_deref()
            .is_some_and(|s| localcopy::synced_to(st.cfg(), &q.project, s));
        Ok(json!({ "found": false, "reason": found.reason(), "synced_here": synced_here }))
    })
    .await?;
    Ok(Json(v))
}

/// The copy itself, streamed, honouring a single `Range`.
pub(super) async fn get_play(
    Extension(st): Extension<LocalState>,
    Query(q): Query<PlayQuery>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let ctype = content_type(&q.path);
    if !ctype.starts_with("audio/") {
        return Err(ApiError::bad_request("only audio is played from a folder"));
    }
    let found = blocking(move || localcopy::find(st.cfg(), &q.want(), &st.memo)).await?;
    let Found::Here { file, size } = found else {
        return Err(ApiError::not_found("not in a synced folder"));
    };
    let range = parse_range(
        headers.get(header::RANGE).and_then(|v| v.to_str().ok()),
        size,
    );
    let (status, start, end) = match range {
        RangeSpec::Unsatisfiable => {
            return Ok((
                StatusCode::RANGE_NOT_SATISFIABLE,
                [(header::CONTENT_RANGE, format!("bytes */{size}"))],
            )
                .into_response());
        }
        RangeSpec::Full => (StatusCode::OK, 0, size.saturating_sub(1)),
        RangeSpec::Partial(a, b) => (StatusCode::PARTIAL_CONTENT, a, b),
    };
    let len = if size == 0 { 0 } else { end - start + 1 };
    let body = if len == 0 {
        Body::empty()
    } else {
        let (tx, rx) = mpsc::channel::<std::io::Result<Bytes>>(4);
        tokio::task::spawn_blocking(move || {
            if let Err(e) = produce_file(&file, start, len, &tx) {
                let _ = tx.blocking_send(Err(e));
            }
        });
        Body::from_stream(ReceiverStream::new(rx))
    };
    let mut res = Response::new(body);
    *res.status_mut() = status;
    let h = res.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static(ctype));
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    h.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    h.insert(header::CONTENT_LENGTH, len.into());
    // The file on disk can change at any time; the browser must ask again rather than keep it.
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    if status == StatusCode::PARTIAL_CONTENT {
        if let Ok(v) = HeaderValue::from_str(&format!("bytes {start}-{end}/{size}")) {
            h.insert(header::CONTENT_RANGE, v);
        }
    }
    Ok(res)
}

#[derive(Deserialize)]
pub(super) struct PresentQuery {
    project: String,
}

/// How long one look at what a project's folders hold may spend hashing files the sync has not.
const PRESENT_HASH_BUDGET: std::time::Duration = std::time::Duration::from_millis(1500);

/// Which of a project's files are on this computer: `{linked, hashes, unsure}`, the content hashes
/// its folders hold, and the paths of files whose content is not known yet.
pub(super) async fn get_present(
    Extension(st): Extension<LocalState>,
    Query(q): Query<PresentQuery>,
) -> Result<Json<Value>, ApiError> {
    let v = blocking(move || {
        let found = localcopy::present(st.cfg(), &q.project, &st.memo, PRESENT_HASH_BUDGET)?;
        Ok(match found {
            Some(p) => json!({ "linked": true, "hashes": p.hashes, "unsure": p.unsure }),
            None => json!({ "linked": false, "hashes": [], "unsure": [] }),
        })
    })
    .await?;
    Ok(Json(v))
}
