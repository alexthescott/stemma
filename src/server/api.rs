//! JSON API: projects, history, trees, file/zip downloads, forks.

use super::error::{ApiError, ApiResult};
use super::files::{self, FileMeta};
use super::AppState;
use crate::model::{Hash, Manifest};
use axum::body::{Body, Bytes};
use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, HeaderValue};
use axum::response::Response;
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{self, Write};
use std::sync::Arc;
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;

const DEFAULT_REF: &str = "main";

fn hex(h: &Hash) -> String {
    h.to_hex()
}

pub async fn list_projects(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    let out = state
        .with_repo(|r| {
            let projects = r.projects()?;
            let names: HashMap<_, _> = projects.iter().map(|p| (p.id, p.name.clone())).collect();
            let mut out = Vec::new();
            for p in &projects {
                let lines = r.lines(p.id)?;
                out.push(json!({
                    "name": p.name,
                    "forked_from": p.forked_from.as_ref().map(|(pid, snap)| json!({
                        "project": names.get(pid), "snapshot": hex(snap),
                    })),
                    "lines": lines.iter().map(|(n, h)| json!({"name": n, "head": h.as_ref().map(hex)})).collect::<Vec<_>>(),
                }));
            }
            Ok(out)
        })
        .await?;
    Ok(Json(json!({ "projects": out })))
}

#[derive(Deserialize)]
pub struct NameBody {
    name: String,
}

pub async fn create_project(
    State(state): State<AppState>,
    Json(body): Json<NameBody>,
) -> ApiResult<Json<Value>> {
    let name = body.name.clone();
    state.with_repo(move |r| r.create_project(&name)).await?;
    Ok(Json(json!({ "ok": true, "project": body.name })))
}

pub async fn project_detail(
    State(state): State<AppState>,
    Path(project): Path<String>,
) -> ApiResult<Json<Value>> {
    let detail = state
        .with_repo(move |r| {
            let pid = r.project_id(&project)?;
            let names: HashMap<_, _> = r.projects()?.into_iter().map(|p| (p.id, p.name)).collect();
            let forked = r
                .project_lineage(pid)?
                .map(|(p, s)| json!({"project": names.get(&p), "snapshot": hex(&s)}));
            let lines: Vec<Value> = r
                .lines(pid)?
                .into_iter()
                .map(|(n, h)| json!({"name": n, "head": h.as_ref().map(hex)}))
                .collect();
            Ok(json!({"name": project, "forked_from": forked, "lines": lines}))
        })
        .await?;
    Ok(Json(detail))
}

#[derive(Deserialize)]
pub struct LogQuery {
    line: Option<String>,
}

pub async fn log(
    State(state): State<AppState>,
    Path(project): Path<String>,
    Query(q): Query<LogQuery>,
) -> ApiResult<Json<Value>> {
    let line = q.line.unwrap_or_else(|| DEFAULT_REF.to_owned());
    let snapshots = state
        .with_repo(move |r| {
            let pid = r.project_id(&project)?;
            let log = r.log(pid, &line)?;
            Ok(log
                .into_iter()
                .map(|i| {
                    json!({
                        "id": hex(&i.id),
                        "parents": i.snapshot.parents.iter().map(hex).collect::<Vec<_>>(),
                        "author": i.snapshot.author,
                        "timestamp": i.snapshot.timestamp,
                        "message": i.snapshot.message,
                    })
                })
                .collect::<Vec<_>>())
        })
        .await?;
    Ok(Json(json!({ "snapshots": snapshots })))
}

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

pub async fn tree(
    State(state): State<AppState>,
    Path(project): Path<String>,
    Query(q): Query<RefQuery>,
) -> ApiResult<Json<Value>> {
    let (snap, manifest) = state.resolve_manifest(project, q.reference()).await?;
    let entries: Vec<Value> = manifest
        .entries()
        .iter()
        .map(|e| {
            json!({
                "path": e.path, "size": e.size, "executable": e.executable,
                "file_hash": hex(&e.file_hash), "kind": files::classify(&e.path).1.as_str(),
            })
        })
        .collect();
    Ok(Json(json!({ "snapshot": hex(&snap), "entries": entries })))
}

#[derive(Deserialize)]
pub struct FileQuery {
    #[serde(rename = "ref")]
    reference: Option<String>,
    path: String,
    download: Option<String>,
}

pub fn find_entry<'a>(
    manifest: &'a Manifest,
    path: &str,
) -> ApiResult<&'a crate::model::ManifestEntry> {
    manifest
        .entries()
        .binary_search_by(|e| e.path.as_str().cmp(path))
        .map(|i| &manifest.entries()[i])
        .map_err(|_| ApiError::not_found("no such file in this version"))
}

pub async fn file(
    State(state): State<AppState>,
    Path(project): Path<String>,
    Query(q): Query<FileQuery>,
    headers: HeaderMap,
) -> ApiResult<Response> {
    let reference = q
        .reference
        .clone()
        .unwrap_or_else(|| DEFAULT_REF.to_owned());
    let (_, manifest) = state.resolve_manifest(project, reference).await?;
    let entry = find_entry(&manifest, &q.path)?;
    let (mime, _, inline_ok) = files::classify(&q.path);
    let inline = inline_ok && q.download.is_none();
    let source = files::chunk_source(&state, &entry.chunks, entry.size).await?;
    let meta = FileMeta {
        content_type: mime.to_owned(),
        disposition: files::content_disposition(inline, &q.path),
        etag: hex(&entry.file_hash),
    };
    Ok(files::respond(&state, &headers, source, entry.size, meta))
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

pub async fn zip(
    State(state): State<AppState>,
    Path(project): Path<String>,
    Query(q): Query<RefQuery>,
) -> ApiResult<Response> {
    let (snap, manifest) = state
        .resolve_manifest(project.clone(), q.reference())
        .await?;
    let (tx, rx) = mpsc::channel::<io::Result<Bytes>>(4);
    let producer = state.clone();
    tokio::task::spawn_blocking(move || {
        let result = write_zip(
            &producer,
            &manifest,
            ChannelWriter {
                tx: tx.clone(),
                buf: Vec::new(),
            },
        );
        if let Err(e) = result {
            let _ = tx.blocking_send(Err(e));
        }
    });
    let name = format!(
        "{}-{}.zip",
        project.replace(['/', '"', '\\'], "_"),
        &hex(&snap)[..8]
    );
    let mut res = Response::new(Body::from_stream(ReceiverStream::new(rx)));
    let h = res.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/zip"),
    );
    if let Ok(v) = HeaderValue::from_str(&files::content_disposition(false, &name)) {
        h.insert(header::CONTENT_DISPOSITION, v);
    }
    Ok(res)
}

fn write_zip(state: &AppState, manifest: &Arc<Manifest>, out: ChannelWriter) -> io::Result<()> {
    use zip::write::SimpleFileOptions;
    use zip::{CompressionMethod, ZipWriter};
    let mut zw = ZipWriter::new_stream(out);
    for e in manifest.entries() {
        // Media is already compressed; storing keeps this fast and streamable.
        let opts = SimpleFileOptions::default()
            .compression_method(CompressionMethod::Stored)
            .large_file(e.size >= u64::from(u32::MAX))
            .unix_permissions(if e.executable { 0o755 } else { 0o644 });
        zw.start_file(e.path.as_str(), opts)
            .map_err(io::Error::other)?;
        crate::store::write_file(state.blobs(), &e.chunks, &mut zw)
            .map_err(|e| io::Error::other(e.to_string()))?;
    }
    let mut out = zw.finish().map_err(io::Error::other)?.into_inner();
    out.flush()
}

#[derive(Deserialize)]
pub struct ForkProjectBody {
    from: String,
    name: String,
}

pub async fn fork_project(
    State(state): State<AppState>,
    Path(project): Path<String>,
    Json(body): Json<ForkProjectBody>,
) -> ApiResult<Json<Value>> {
    let new_name = body.name.clone();
    state
        .with_repo(move |r| {
            let pid = r.project_id(&project)?;
            r.fork_project(pid, &body.from, &body.name)
        })
        .await?;
    Ok(Json(json!({ "ok": true, "project": new_name })))
}

#[derive(Deserialize)]
pub struct ForkLineBody {
    from: String,
    line: String,
}

pub async fn fork_line(
    State(state): State<AppState>,
    Path(project): Path<String>,
    Json(body): Json<ForkLineBody>,
) -> ApiResult<Json<Value>> {
    let line = body.line.clone();
    state
        .with_repo(move |r| {
            let pid = r.project_id(&project)?;
            r.fork_line(pid, &body.from, &body.line)
        })
        .await?;
    Ok(Json(json!({ "ok": true, "line": line })))
}
