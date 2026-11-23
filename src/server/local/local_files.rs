//! Serving a file from a linked folder.

use super::super::error::ApiError;
use super::{blocking, find_link, LocalState};
use crate::client::flow;
use crate::net::error::ClientError;
use axum::body::Body;
use axum::extract::{Extension, Query};
use axum::http::header;
use axum::response::Response;
use serde::Deserialize;
use std::io::Read;
use std::path::Path;

// ---- one file, either side ------------------------------------------------------------------

#[derive(Deserialize)]
pub(super) struct FileQuery {
    dir: String,
    path: String,
    /// `mine` (the folder's copy) or `theirs` (the node's newest).
    side: String,
}

pub(super) fn content_type(path: &str) -> &'static str {
    match path
        .rsplit('.')
        .next()
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("wav") => "audio/wav",
        Some("mp3") => "audio/mpeg",
        Some("flac") => "audio/flac",
        Some("m4a" | "aac") => "audio/mp4",
        Some("ogg" | "oga" | "opus") => "audio/ogg",
        Some("aif" | "aiff") => "audio/aiff",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        Some("gif") => "image/gif",
        Some("txt" | "md") => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

/// Streams a blocking reader to the browser without holding the file in memory.
fn stream_reader(mut reader: Box<dyn Read + Send>) -> Body {
    let (tx, rx) = tokio::sync::mpsc::channel::<Result<Vec<u8>, std::io::Error>>(4);
    std::thread::spawn(move || {
        let mut buf = vec![0u8; 256 * 1024];
        loop {
            match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    if tx.blocking_send(Ok(buf[..n].to_vec())).is_err() {
                        break;
                    }
                }
                Err(e) => {
                    let _ = tx.blocking_send(Err(e));
                    break;
                }
            }
        }
    });
    Body::from_stream(tokio_stream::wrappers::ReceiverStream::new(rx))
}

pub(super) async fn get_file(
    Extension(st): Extension<LocalState>,
    Query(q): Query<FileQuery>,
) -> Result<Response, ApiError> {
    let path = q.path.clone();
    let reader = blocking(move || {
        let link = find_link(st.cfg(), &q.dir)?;
        match q.side.as_str() {
            "mine" => {
                // The path is joined onto the linked folder by the same check that guards writes.
                let full =
                    crate::ingest::safe_join(Path::new(&link.dir), &q.path).map_err(|p| {
                        ClientError::Invalid(format!("{p} is not a path inside the folder"))
                    })?;
                let f = std::fs::File::open(&full)
                    .map_err(|e| ClientError::local(format!("cannot open {}", q.path), e))?;
                Ok(Box::new(f) as Box<dyn Read + Send>)
            }
            "theirs" => flow::open_theirs(&link, st.cfg(), &q.path),
            other => Err(ClientError::Invalid(format!(
                "side must be mine or theirs, not {other:?}"
            ))),
        }
    })
    .await?;
    Response::builder()
        .header(header::CONTENT_TYPE, content_type(&path))
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .header(header::CONTENT_DISPOSITION, "attachment")
        .body(stream_reader(reader))
        .map_err(ApiError::internal)
}
