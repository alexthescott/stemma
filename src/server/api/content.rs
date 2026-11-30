//! What a version holds: its file tree, downloads, zips and previews.

use super::super::error::{ApiError, ApiResult};
use super::super::files::{self, FileMeta};
use super::super::session::Session;
use super::super::AppState;
use super::{hex, DEFAULT_REF};
use crate::model::Manifest;
use crate::server::error::blocking;
use axum::body::{Body, Bytes};
use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, HeaderValue};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use serde::Deserialize;
use serde::Serialize;
use serde_json::json;
use std::io::{self, Write};
use std::sync::Arc;
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;

#[derive(Deserialize)]
pub struct RefQuery {
    #[serde(rename = "ref")]
    reference: Option<String>,
}

impl RefQuery {
    fn reference(&self) -> String {
        self.reference
            .clone()
            .unwrap_or_else(|| DEFAULT_REF.to_owned())
    }
}

#[derive(Serialize)]
struct TreeEntry<'a> {
    executable: bool,
    file_hash: String,
    kind: &'static str,
    path: &'a str,
    size: u64,
}

#[derive(Serialize)]
struct TreeReply<'a> {
    dirs: &'a [String],
    entries: Vec<TreeEntry<'a>>,
    snapshot: String,
}

pub async fn tree(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
    Path(project): Path<String>,
    Query(q): Query<RefQuery>,
    headers: HeaderMap,
) -> ApiResult<Response> {
    let (snap, manifest) = state
        .resolve_manifest(sess.who(), project, q.reference())
        .await?;
    // A version never changes, so its listing is identified by the version alone. Access was
    // checked by `resolve_manifest`, so answering "unchanged" here reveals nothing new. A big
    // tree is megabytes of JSON; a reload or a return to the page now costs a header.
    let etag = format!("tree-{}", hex(&snap));
    if files::client_has(&headers, &format!("\"{etag}\"")) {
        let mut res = files::not_modified(&etag);
        res.headers_mut().insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("private, no-cache"),
        );
        return Ok(res);
    }
    let entries = manifest
        .entries()
        .iter()
        .map(|e| TreeEntry {
            executable: e.executable,
            file_hash: hex(&e.file_hash),
            kind: files::classify(&e.path).1.as_str(),
            path: &e.path,
            size: e.size,
        })
        .collect();
    let mut res = Json(TreeReply {
        dirs: manifest.dirs(),
        entries,
        snapshot: hex(&snap),
    })
    .into_response();
    let h = res.headers_mut();
    if let Ok(v) = HeaderValue::from_str(&format!("\"{etag}\"")) {
        h.insert(header::ETAG, v);
    }
    h.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-cache"),
    );
    Ok(res)
}

#[derive(Deserialize)]
pub struct FileQuery {
    #[serde(rename = "ref")]
    reference: Option<String>,
    path: String,
    download: Option<String>,
}

/// The file at `path` in the version `reference` names (the default line's head when none does).
async fn requested_entry(
    state: &AppState,
    sess: &Session,
    project: String,
    reference: Option<String>,
    path: &str,
) -> ApiResult<crate::model::ManifestEntry> {
    let reference = reference.unwrap_or_else(|| DEFAULT_REF.to_owned());
    let (_, manifest) = state
        .resolve_manifest(sess.who(), project, reference)
        .await?;
    find_entry(&manifest, path).cloned()
}

pub fn find_entry<'a>(
    manifest: &'a Manifest,
    path: &str,
) -> ApiResult<&'a crate::model::ManifestEntry> {
    let find = |p: &str| {
        manifest
            .entries()
            .binary_search_by(|e| e.path.as_str().cmp(p))
            .map(|i| &manifest.entries()[i])
            .ok()
    };
    // Paths are stored NFC; a client (macOS tools, hand-typed URLs) may send NFD.
    find(path)
        .or_else(|| find(&crate::ingest::nfc(path)))
        .ok_or_else(|| ApiError::not_found("no such file in this version"))
}

pub async fn file(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
    Path(project): Path<String>,
    Query(q): Query<FileQuery>,
    headers: HeaderMap,
) -> ApiResult<Response> {
    let entry = requested_entry(&state, &sess, project, q.reference.clone(), &q.path).await?;
    let (mime, _, inline_ok) = files::classify(&q.path);
    let disposition = if inline_ok && q.download.is_none() {
        files::Disposition::Inline
    } else {
        files::Disposition::Attachment
    };
    let etag = hex(&entry.file_hash);
    // The ETag is the content hash: skip the per-chunk stat when the client already has it.
    if files::client_has(&headers, &format!("\"{etag}\"")) {
        return Ok(files::not_modified(&etag));
    }
    let source = files::chunk_source(&state, &entry.chunks, entry.size).await?;
    let meta = FileMeta {
        content_type: mime.to_owned(),
        disposition: files::content_disposition(disposition, &q.path),
        etag,
    };
    Ok(files::respond(&state, &headers, source, entry.size, &meta))
}

/// Forwards `Write` calls into an async channel so a blocking producer can feed a response body.
struct ChannelWriter {
    tx: mpsc::Sender<io::Result<Bytes>>,
    buf: Vec<u8>,
}

impl Write for ChannelWriter {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.buf.extend_from_slice(data);
        if self.buf.len() >= 256 * 1024 {
            self.flush()?;
        }
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        if self.buf.is_empty() {
            return Ok(());
        }
        let chunk = Bytes::from(std::mem::take(&mut self.buf));
        self.tx
            .blocking_send(Ok(chunk))
            .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "client disconnected"))
    }
}

#[derive(Deserialize)]
pub struct ZipQuery {
    #[serde(rename = "ref")]
    reference: Option<String>,
    /// Only this folder (and what is inside it), instead of the whole version.
    path: Option<String>,
}

/// The folder a zip is limited to, checked against the version's own listing. The text only
/// ever selects manifest entries; it is never joined onto a filesystem path.
fn zip_folder(manifest: &Manifest, requested: &str) -> ApiResult<String> {
    let folder = requested.trim_matches('/');
    if folder.is_empty()
        || folder.contains('\\')
        || folder
            .split('/')
            .any(|c| c.is_empty() || c == "." || c == "..")
    {
        return Err(ApiError::bad_request("that is not a folder path"));
    }
    let inside = format!("{folder}/");
    let exists = manifest
        .dirs()
        .iter()
        .any(|d| d == folder || d.starts_with(&inside))
        || manifest
            .entries()
            .iter()
            .any(|e| e.path.starts_with(&inside));
    if exists {
        Ok(folder.to_owned())
    } else {
        Err(ApiError::not_found("no such folder in this version"))
    }
}

pub async fn zip(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
    Path(project): Path<String>,
    Query(q): Query<ZipQuery>,
) -> ApiResult<Response> {
    let (snap, manifest) = state
        .resolve_manifest(
            sess.who(),
            project.clone(),
            q.reference
                .clone()
                .unwrap_or_else(|| DEFAULT_REF.to_owned()),
        )
        .await?;
    let folder = q
        .path
        .as_deref()
        .map(|p| zip_folder(&manifest, p))
        .transpose()?;
    let Some(permit) = state.try_stream_slot() else {
        return Err(ApiError::busy());
    };
    let (tx, rx) = mpsc::channel::<io::Result<Bytes>>(4);
    let producer = state.clone();
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let result = write_zip(
            &producer,
            &manifest,
            folder.as_deref(),
            ChannelWriter {
                tx: tx.clone(),
                buf: Vec::new(),
            },
        );
        if let Err(e) = result {
            let _ = tx.blocking_send(Err(e));
        }
    });
    let what = match &q.path {
        Some(p) => format!(
            "{}-{}",
            project,
            p.trim_matches('/').rsplit('/').next().unwrap_or_default()
        ),
        None => project.clone(),
    };
    let name = format!(
        "{}-{}.zip",
        what.replace(['/', '"', '\\'], "_"),
        &hex(&snap)[..8]
    );
    let mut res = Response::new(Body::from_stream(ReceiverStream::new(rx)));
    let h = res.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/zip"),
    );
    if let Ok(v) = HeaderValue::from_str(&files::content_disposition(
        files::Disposition::Attachment,
        &name,
    )) {
        h.insert(header::CONTENT_DISPOSITION, v);
    }
    Ok(res)
}

/// Writes the version (or just `folder` of it) as a zip. A folder's files sit under the folder's
/// own name, so unzipping gives one tidy folder.
fn write_zip(
    state: &AppState,
    manifest: &Arc<Manifest>,
    folder: Option<&str>,
    out: ChannelWriter,
) -> io::Result<()> {
    use zip::write::SimpleFileOptions;
    use zip::{CompressionMethod, ZipWriter};
    let mut zw = ZipWriter::new_stream(out);
    // The part of a path to drop so `folder/x/y` becomes `folder/x/y` under its own name:
    // `parent/` comes off, the folder's name stays.
    let strip = folder.map(|f| f.rfind('/').map_or(0, |i| i + 1));
    let wanted = |path: &str| match folder {
        None => true,
        Some(f) => path == f || path.strip_prefix(f).is_some_and(|r| r.starts_with('/')),
    };
    let named = |path: &str| strip.map_or(path, |n| &path[n..]).to_owned();
    for dir in manifest.dirs().iter().filter(|d| wanted(d)) {
        zw.add_directory(format!("{}/", named(dir)), SimpleFileOptions::default())
            .map_err(io::Error::other)?;
    }
    for e in manifest.entries().iter().filter(|e| wanted(&e.path)) {
        // Belt and braces: ingest, upload and pull all validate paths, but an archive entry name
        // is what a user's unzipper trusts, so never write one that could escape its folder.
        if e.path.contains('\\')
            || e.path.contains(':')
            || e.path.split('/').any(|c| c == ".." || c.is_empty())
            || e.path.starts_with('/')
        {
            return Err(io::Error::other(format!(
                "unsafe path in manifest: {:?}",
                e.path
            )));
        }
        // Media is already compressed; storing keeps this fast and streamable.
        let opts = SimpleFileOptions::default()
            .compression_method(CompressionMethod::Stored)
            .large_file(e.size >= u64::from(u32::MAX))
            .unix_permissions(if e.executable { 0o755 } else { 0o644 });
        zw.start_file(named(&e.path), opts)
            .map_err(io::Error::other)?;
        crate::store::write_file(state.blobs(), &e.chunks, &mut zw)
            .map_err(|e| io::Error::other(e.to_string()))?;
    }
    let mut out = zw.finish().map_err(io::Error::other)?.into_inner();
    out.flush()
}

#[derive(Deserialize)]
pub struct PreviewQuery {
    #[serde(rename = "ref")]
    reference: Option<String>,
    path: String,
    kind: String,
    /// User-initiated retry of a failed preview.
    retry: Option<String>,
}

/// A preview's state (being made, failed, unsupported, switched off): a report, not a refusal,
/// so the request log leaves it out. The worker logs a real failure once, when it happens.
fn status_reply(code: axum::http::StatusCode, status: &str) -> Response {
    use axum::response::IntoResponse;
    let mut res = (code, Json(json!({ "status": status }))).into_response();
    res.extensions_mut()
        .insert(crate::server::request_log::Expected);
    res
}

/// 200 = ready (the data), 202 = being generated (poll), 424 = generation failed
/// (not retried automatically), 404 = this server can't make that preview.
pub async fn preview(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
    Path(project): Path<String>,
    Query(q): Query<PreviewQuery>,
    headers: HeaderMap,
) -> ApiResult<Response> {
    use axum::http::StatusCode;
    let kind = crate::preview::Kind::parse(&q.kind)
        .ok_or_else(|| ApiError::bad_request("unknown preview kind"))?;
    let entry = requested_entry(&state, &sess, project, q.reference.clone(), &q.path).await?;
    let ext = files::extension(&q.path);
    if !state.previews().supports(kind, &ext) {
        return Ok(status_reply(StatusCode::NOT_FOUND, "unsupported"));
    }

    // A retry changes state (it clears a failure and queues work), so it must not be triggerable
    // from another site by a link or an image: browsers label such requests, and those are served
    // as an ordinary lookup instead.
    let retry = q.retry.is_some() && !is_cross_site(&headers);
    let content = entry.file_hash;
    // Same trick as `file`: the validator is `<content hash>-<kind>`, so a client
    // that already holds this preview needs no DB lookup to be told it is current.
    // (A forced retry must still reach the lookup below.)
    let preview_etag = format!("{}-{kind}", hex(&content));
    if !retry && files::client_has(&headers, &format!("\"{preview_etag}\"")) {
        return Ok(files::not_modified(&preview_etag));
    }
    let mut recorded = state
        .with_read(move |r| r.preview_get(&content, kind.as_str()))
        .await?;
    if recorded.as_ref().is_some_and(|(s, _)| s == "failed") && retry {
        state
            .with_repo(move |r| r.preview_clear(&content, kind.as_str()))
            .await?;
        recorded = None;
    }
    match recorded {
        Some((status, Some(rel))) if status == "ok" => {
            if let Some(res) = serve_cached(&state, &headers, &rel, kind, &preview_etag).await? {
                return Ok(res);
            }
            // The cache file was deleted (it is disposable); fall through and regenerate.
        }
        Some((status, _)) if status == "failed" => {
            return Ok(status_reply(StatusCode::FAILED_DEPENDENCY, "failed"))
        }
        _ => {}
    }

    // Switched off in settings: what is cached is still served (above), nothing new is made.
    if !state.previews().allows(kind) {
        return Ok(status_reply(StatusCode::NOT_FOUND, "disabled"));
    }
    // Make sure the data is local before queueing (a missing chunk answers 503 here).
    files::chunk_source(&state, &entry.chunks, entry.size).await?;
    state.previews().enqueue(crate::preview::Job {
        content,
        class: kind.class(),
        ext,
        chunks: entry.chunks.clone(),
    });
    Ok(status_reply(StatusCode::ACCEPTED, "pending"))
}

/// Whether the browser says the request came from another site (`Sec-Fetch-Site`).
fn is_cross_site(headers: &HeaderMap) -> bool {
    headers
        .get("sec-fetch-site")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.eq_ignore_ascii_case("cross-site"))
}

/// The finished preview at `rel` in the cache, or `None` when the cache file is gone (it is
/// disposable, and is then made again).
async fn serve_cached(
    state: &AppState,
    headers: &HeaderMap,
    rel: &str,
    kind: crate::preview::Kind,
    etag: &str,
) -> ApiResult<Option<Response>> {
    let previews = state.previews().clone();
    let cached = rel.to_owned();
    // Off the async threads: this is a disk that may be a slow USB drive.
    let found = blocking(move || {
        previews
            .resolve(&cached)
            .map(|path| std::fs::metadata(&path).map(|m| (path, m.len())))
            .transpose()
    })
    .await?
    .map_err(ApiError::internal)?;
    let Some((path, size)) = found else {
        return Ok(None);
    };
    let meta = FileMeta {
        content_type: crate::preview::content_type_for(rel).to_owned(),
        disposition: files::content_disposition(
            files::Disposition::Inline,
            &format!("{kind}.{}", rel.rsplit('.').next().unwrap_or("bin")),
        ),
        etag: etag.to_owned(),
    };
    Ok(Some(files::respond(
        state,
        headers,
        files::Source::File(path),
        size,
        &meta,
    )))
}
