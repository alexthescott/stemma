//! JSON API: projects, history, trees, file/zip downloads, forks.

use super::error::{ApiError, ApiResult};
use super::files::{self, FileMeta};
use super::session::Session;
use super::AppState;
use crate::model::{Hash, Manifest};
use crate::repo::Access;
use axum::body::{Body, Bytes};
use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, HeaderValue};
use axum::response::Response;
use axum::{Extension, Json};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{self, Write};
use std::sync::Arc;
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;

const DEFAULT_REF: &str = "main";

/// A permanent delete never removes an object modified this recently (an in-flight snapshot may be
/// about to use it); `stemma gc` collects those later.
const RECLAIM_GRACE: std::time::Duration = std::time::Duration::from_secs(3600);

fn hex(h: &Hash) -> String {
    h.to_hex()
}

pub async fn list_projects(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
) -> ApiResult<Json<Value>> {
    let out = state
        .with_read(move |r| {
            let projects = r.projects_for(sess.user_id, sess.role)?;
            // Names of projects you can't see are never revealed, even as a fork origin.
            let names: HashMap<_, _> = projects
                .iter()
                .map(|(p, _)| (p.id, p.name.clone()))
                .collect();
            let mut out = Vec::new();
            for (p, access) in &projects {
                let lines = r.lines(p.id)?;
                out.push(json!({
                    "name": p.name,
                    "access": access.as_str(),
                    "owners": r.owners(p.id)?,
                    "member_count": r.members(p.id)?.len(),
                    "forked_from": p.forked_from.as_ref().map(|(pid, snap)| json!({
                        "project": names.get(pid), "snapshot": hex(snap),
                    })),
                    "cover": r.cover_version(p.id)?,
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
    Extension(sess): Extension<Session>,
    Json(body): Json<NameBody>,
) -> ApiResult<Json<Value>> {
    let name = body.name.clone();
    state
        .with_repo(move |r| r.create_project_owned(&name, sess.user_id))
        .await?;
    Ok(Json(json!({ "ok": true, "project": body.name })))
}

#[derive(Deserialize)]
pub struct DeleteParams {
    confirm: Option<String>,
}

/// Permanent delete: removes the project from this node's history and frees the files only it
/// used. (The gentle kind is [`archive_project`].) Owner (or admin) only, and the caller must
/// repeat the project's name. Works on archived projects too.
pub async fn delete_project(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
    Path(project): Path<String>,
    Query(q): Query<DeleteParams>,
) -> ApiResult<Json<Value>> {
    let protect = state.0.uploads.staged_chunks();
    let (plan, freed) = state
        .with_repo(move |r| {
            let pid = r.require_incl_archived(&project, sess.user_id, sess.role, Access::Owner)?;
            if q.confirm.as_deref() != Some(project.as_str()) {
                return Err(crate::repo::RepoError::Invalid(
                    "type the project's name to confirm deleting it".into(),
                ));
            }
            r.delete_project_and_reclaim(pid, &protect, RECLAIM_GRACE)
        })
        .await?;
    Ok(Json(json!({
        "deleted": plan.project,
        "snapshots_removed": plan.snapshots_removed,
        "snapshots_kept": plan.snapshots_kept,
        "forks": plan.forks,
        "objects_removed": freed.objects_removed,
        "bytes_freed": freed.bytes_freed,
        "files_left_for_gc": freed.too_young,
        "reclaim_note": freed.skipped,
    })))
}

#[derive(Deserialize)]
pub struct RemoveBody {
    line: String,
    paths: Vec<String>,
    message: Option<String>,
}

/// Saves a new version of `line` without the given files or folders. Older versions keep them
/// (use `purge_history` to erase those too). Needs editor access.
pub async fn remove_paths(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
    Path(project): Path<String>,
    Json(body): Json<RemoveBody>,
) -> ApiResult<Json<Value>> {
    if body.paths.is_empty() || body.paths.len() > 20_000 {
        return Err(ApiError::bad_request("give between 1 and 20000 paths"));
    }
    let message = body
        .message
        .map(|m| m.trim().to_owned())
        .filter(|m| !m.is_empty())
        .unwrap_or_else(|| {
            if body.paths.len() == 1 {
                format!("Removed {}", body.paths[0])
            } else {
                format!("Removed {} items", body.paths.len())
            }
        });
    if message.len() > 10_000 {
        return Err(ApiError::bad_request("message is too long"));
    }
    let id = state
        .with_repo(move |r| {
            let pid = r.require(&project, sess.user_id, sess.role, Access::Editor)?;
            r.remove_paths(pid, &body.line, &body.paths, &sess.name, &message)
        })
        .await?;
    Ok(Json(json!({ "snapshot": hex(&id) })))
}

#[derive(Deserialize)]
pub struct PurgeBody {
    paths: Vec<String>,
    /// Look but don't touch: say what would happen.
    #[serde(default)]
    dry_run: bool,
    /// The project's name, required to actually purge.
    confirm: Option<String>,
}

/// Erases files or folders from every version of a project, permanently (see `repo::purge`).
/// Owner (or admin) only. With `dry_run` it only reports; otherwise the caller must repeat the
/// project's name. Other projects, mirrored lines and peers are never touched; the response says
/// which of them still hold the files.
pub async fn purge_history(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
    Path(project): Path<String>,
    Json(body): Json<PurgeBody>,
) -> ApiResult<Json<Value>> {
    if body.paths.is_empty() || body.paths.len() > 20_000 {
        return Err(ApiError::bad_request("give between 1 and 20000 paths"));
    }
    let protect = state.0.uploads.staged_chunks();
    let previews_dir = state.0.previews_dir.clone();
    let out = state
        .with_repo(move |r| {
            let pid = r.require(&project, sess.user_id, sess.role, Access::Owner)?;
            let visible: std::collections::HashSet<String> = r
                .projects_for(sess.user_id, sess.role)?
                .into_iter()
                .map(|(p, _)| p.name)
                .collect();
            let describe = |plan: &crate::repo::PurgePlan| {
                json!({
                    "files_matched": plan.files_matched,
                    "bytes_matched": plan.bytes_matched,
                    "versions_containing": plan.versions_containing,
                    "versions_rewritten": plan.versions_rewritten,
                    "versions_removed": plan.versions_removed,
                    "lines_updated": plan.lines_updated,
                    "live_in_lines": plan.live_in_lines,
                    "bytes_freed": plan.bytes_freed,
                    "objects_freed": plan.objects_freed,
                    "held_by_projects": plan.held_by_projects.iter().filter(|n| visible.contains(*n)).collect::<Vec<_>>(),
                    "held_by_other_projects": plan.held_by_projects.len(),
                    "held_by_mirror_lines": plan.held_by_mirror_lines,
                })
            };
            if body.dry_run {
                let plan = r.plan_purge(pid, &body.paths, &protect)?;
                return Ok(json!({ "dry_run": true, "plan": describe(&plan) }));
            }
            if body.confirm.as_deref() != Some(project.as_str()) {
                return Err(crate::repo::RepoError::Invalid(
                    "type the project's name to confirm erasing these files from its history".into(),
                ));
            }
            let (plan, done) = r.purge(pid, &body.paths, &protect, RECLAIM_GRACE)?;
            let gone: std::collections::HashSet<_> = done.unreferenced_files.iter().copied().collect();
            let _ = crate::preview::prune::remove_contents(&previews_dir, r, &gone);
            Ok(json!({
                "dry_run": false,
                "plan": describe(&plan),
                "objects_removed": done.objects_removed,
                "bytes_freed": done.bytes_freed,
                "files_left_for_gc": done.too_young,
            }))
        })
        .await?;
    Ok(Json(out))
}

#[derive(Deserialize)]
pub struct AliasParams {
    id: String,
}

/// Where a version a computer remembers ended up after a purge rewrote history: the same id if
/// it was never rewritten, else the replacement. Needs only viewer access.
pub async fn snapshot_alias(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
    Path(project): Path<String>,
    Query(q): Query<AliasParams>,
) -> ApiResult<Json<Value>> {
    let id: Hash =
        q.id.parse()
            .map_err(|_| ApiError::bad_request("id must be a full snapshot id"))?;
    let now = state
        .with_read(move |r| {
            r.require(&project, sess.user_id, sess.role, Access::Viewer)?;
            r.resolve_alias(id)
        })
        .await?;
    Ok(Json(json!({ "id": hex(&now) })))
}

/// Archive: hide the project and make it read-only, keeping all of its history and files.
pub async fn archive_project(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
    Path(project): Path<String>,
) -> ApiResult<Json<Value>> {
    let name = project.clone();
    state
        .with_repo(move |r| {
            let pid = r.require(&project, sess.user_id, sess.role, Access::Owner)?;
            r.archive_project(pid)
        })
        .await?;
    Ok(Json(json!({ "archived": name })))
}

/// Sets the project's cover: any photo, dithered to a 1-bit plate here. The photo itself is
/// not kept. Editors and owners may change it.
pub async fn put_cover(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
    Path(project): Path<String>,
    body: Body,
) -> ApiResult<Json<Value>> {
    use crate::preview::dither;
    // Check access before reading a large body.
    state
        .with_repo({
            let project = project.clone();
            move |r| r.require(&project, sess.user_id, sess.role, Access::Editor)
        })
        .await?;
    let bytes = axum::body::to_bytes(body, dither::MAX_BYTES)
        .await
        .map_err(|_| {
            ApiError::new(
                axum::http::StatusCode::PAYLOAD_TOO_LARGE,
                "that picture is over 25 MB",
            )
        })?;
    let plate = tokio::task::spawn_blocking(move || dither::plate_png(&bytes))
        .await
        .map_err(ApiError::internal)?
        .map_err(ApiError::bad_request)?;
    let version = state
        .with_repo(move |r| {
            let pid = r.require(&project, sess.user_id, sess.role, Access::Editor)?;
            r.set_cover(pid, &plate)
        })
        .await?;
    Ok(Json(json!({ "ok": true, "cover": version })))
}

pub async fn delete_cover(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
    Path(project): Path<String>,
) -> ApiResult<Json<Value>> {
    state
        .with_repo(move |r| {
            let pid = r.require(&project, sess.user_id, sess.role, Access::Editor)?;
            r.clear_cover(pid)
        })
        .await?;
    Ok(Json(json!({ "ok": true })))
}

pub async fn get_cover(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
    Path(project): Path<String>,
    headers: HeaderMap,
) -> ApiResult<Response> {
    let found = state
        .with_read(move |r| {
            let pid = r.require(&project, sess.user_id, sess.role, Access::Viewer)?;
            r.cover(pid)
        })
        .await?;
    let Some((plate, version)) = found else {
        return Err(ApiError::not_found("no cover"));
    };
    let etag = format!("cover-{version}");
    if files::client_has(&headers, &format!("\"{etag}\"")) {
        return Ok(files::not_modified(&etag));
    }
    let mut res = Response::new(Body::from(plate));
    let h = res.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static("image/png"));
    h.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, max-age=3600"),
    );
    if let Ok(v) = HeaderValue::from_str(&format!("\"{etag}\"")) {
        h.insert(header::ETAG, v);
    }
    Ok(res)
}

pub async fn restore_project(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
    Path(project): Path<String>,
) -> ApiResult<Json<Value>> {
    let name = project.clone();
    state
        .with_repo(move |r| {
            let pid = r.require_incl_archived(&project, sess.user_id, sess.role, Access::Owner)?;
            r.restore_project(pid)
        })
        .await?;
    Ok(Json(json!({ "restored": name })))
}

pub async fn list_archived(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
) -> ApiResult<Json<Value>> {
    let out = state
        .with_read(move |r| {
            Ok(r.archived_projects_for(sess.user_id, sess.role)?
                .into_iter()
                .map(|a| {
                    json!({
                        "name": a.project.name,
                        "access": a.access.as_str(),
                        "archived_at": a.archived_at,
                    })
                })
                .collect::<Vec<_>>())
        })
        .await?;
    Ok(Json(json!({ "projects": out })))
}

pub async fn project_detail(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
    Path(project): Path<String>,
) -> ApiResult<Json<Value>> {
    let detail = state
        .with_read(move |r| {
            let pid = r.require(&project, sess.user_id, sess.role, Access::Viewer)?;
            let access = r.access(pid, sess.user_id, sess.role)?;
            let names: HashMap<_, _> = r
                .projects_for(sess.user_id, sess.role)?
                .into_iter()
                .map(|(p, _)| (p.id, p.name))
                .collect();
            let forked = r
                .project_lineage(pid)?
                .map(|(p, s)| json!({"project": names.get(&p), "snapshot": hex(&s)}));
            let mirrors: HashMap<String, crate::repo::MirrorStatus> = r
                .mirror_status(pid)?
                .into_iter()
                .map(|m| (m.mirror.clone(), m))
                .collect();
            let standings = r.line_standings(pid)?;
            let lines: Vec<Value> = r
                .lines(pid)?
                .into_iter()
                .map(|(n, h)| {
                    let st = standings.iter().find(|l| l.name == n);
                    let remote = if r.is_remote_line(pid, &n).unwrap_or(false) {
                        Some(match mirrors.get(&n) {
                            Some(m) => json!({
                                "peer": m.peer_name,
                                "line": m.remote_line,
                                "local": m.local,
                                "state": m.state.as_str(),
                            }),
                            None => json!({ "peer": null, "line": null, "local": null, "state": "unknown" }),
                        })
                    } else {
                        None
                    };
                    json!({
                        "name": n, "head": h.as_ref().map(hex), "remote": remote,
                        "merged_into": st.and_then(|l| l.merged_into.clone()),
                        "only_here": st.map_or(0, |l| l.only_here),
                    })
                })
                .collect();
            let deleted_lines = r.deleted_lines(pid)?.len();
            // The project's ignore rules, so a client that mirrors the server onto a folder never
            // treats a file the server deliberately skips as "extra".
            let ignore = r.ignore_rules(pid)?.patterns().to_vec();
            Ok(json!({"name": project, "access": access.as_str(), "owners": r.owners(pid)?, "cover": r.cover_version(pid)?, "forked_from": forked, "lines": lines, "deleted_lines": deleted_lines, "ignore": ignore}))
        })
        .await?;
    Ok(Json(detail))
}

#[derive(Deserialize)]
pub struct LogQuery {
    line: Option<String>,
    /// Any value: the whole graph of every line, not just one line's history.
    all: Option<String>,
}

pub async fn log(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
    Path(project): Path<String>,
    Query(q): Query<LogQuery>,
) -> ApiResult<Json<Value>> {
    let line = q.line.unwrap_or_else(|| DEFAULT_REF.to_owned());
    let all = q.all.is_some();
    let snapshots = state
        .with_read(move |r| {
            let pid = r.require(&project, sess.user_id, sess.role, Access::Viewer)?;
            let log = if all {
                r.project_log(pid)?
            } else {
                r.log(pid, &line)?
            };
            let sigs = r.signature_status(&log.iter().map(|i| i.id).collect::<Vec<_>>())?;
            Ok(log
                .into_iter()
                .map(|i| {
                    use crate::repo::SigStatus;
                    let signature = match sigs.get(&i.id) {
                        Some(SigStatus::ThisNode) => json!({ "state": "this_node" }),
                        Some(SigStatus::Peer(n)) => json!({ "state": "peer", "peer": n }),
                        Some(SigStatus::UnknownKey(k)) => json!({
                            "state": "unknown_key",
                            "fingerprint": crate::peer::identity::fingerprint(k),
                        }),
                        _ => json!({ "state": "unsigned" }),
                    };
                    json!({
                        "signature": signature,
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
    use axum::response::IntoResponse;
    let mut res =
        Json(json!({ "snapshot": hex(&snap), "entries": entries, "dirs": manifest.dirs() }))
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
    let reference = q
        .reference
        .clone()
        .unwrap_or_else(|| DEFAULT_REF.to_owned());
    let (_, manifest) = state
        .resolve_manifest(sess.who(), project, reference)
        .await?;
    let entry = find_entry(&manifest, &q.path)?;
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
    Extension(sess): Extension<Session>,
    Path(project): Path<String>,
    Query(q): Query<RefQuery>,
) -> ApiResult<Response> {
    let (snap, manifest) = state
        .resolve_manifest(sess.who(), project.clone(), q.reference())
        .await?;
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
    if let Ok(v) = HeaderValue::from_str(&files::content_disposition(
        files::Disposition::Attachment,
        &name,
    )) {
        h.insert(header::CONTENT_DISPOSITION, v);
    }
    Ok(res)
}

fn write_zip(state: &AppState, manifest: &Arc<Manifest>, out: ChannelWriter) -> io::Result<()> {
    use zip::write::SimpleFileOptions;
    use zip::{CompressionMethod, ZipWriter};
    let mut zw = ZipWriter::new_stream(out);
    for dir in manifest.dirs() {
        zw.add_directory(format!("{dir}/"), SimpleFileOptions::default())
            .map_err(io::Error::other)?;
    }
    for e in manifest.entries() {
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
    Extension(sess): Extension<Session>,
    Path(project): Path<String>,
    Json(body): Json<ForkProjectBody>,
) -> ApiResult<Json<Value>> {
    let new_name = body.name.clone();
    state
        .with_repo(move |r| {
            // Viewing is enough to fork; the new project is yours.
            let pid = r.require(&project, sess.user_id, sess.role, Access::Viewer)?;
            r.fork_project_owned(pid, &body.from, &body.name, sess.user_id)
                .map(|_| ())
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
    Extension(sess): Extension<Session>,
    Path(project): Path<String>,
    Json(body): Json<ForkLineBody>,
) -> ApiResult<Json<Value>> {
    let line = body.line.clone();
    state
        .with_repo(move |r| {
            let pid = r.require(&project, sess.user_id, sess.role, Access::Editor)?;
            r.fork_line(pid, &body.from, &body.line)
        })
        .await?;
    Ok(Json(json!({ "ok": true, "line": line })))
}

#[derive(Deserialize)]
pub struct LineBody {
    line: String,
    /// Restore under this name instead.
    #[serde(rename = "as")]
    as_name: Option<String>,
    /// The line's name again, required when deleting a line that holds versions no other line has.
    confirm: Option<String>,
}

/// Hides a line for 14 days. Owners: any line but main. Editors: their own, once merged.
pub async fn delete_line(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
    Path(project): Path<String>,
    Json(body): Json<LineBody>,
) -> ApiResult<Json<Value>> {
    state
        .with_repo(move |r| {
            let pid = r.require(&project, sess.user_id, sess.role, Access::Editor)?;
            r.require_line_removal(pid, sess.user_id, sess.role, &sess.name, &body.line, false)?;
            let only_here = r
                .line_standings(pid)?
                .into_iter()
                .find(|l| l.name == body.line)
                .map_or(0, |l| l.only_here);
            if only_here > 0 && body.confirm.as_deref() != Some(body.line.as_str()) {
                return Err(crate::repo::RepoError::Invalid(format!(
                    "{:?} holds {only_here} version(s) no other line has; type its name to confirm",
                    body.line
                )));
            }
            r.purge_expired_lines()?;
            r.delete_line(pid, &body.line, &sess.name)?;
            Ok(json!({ "ok": true, "only_here": only_here }))
        })
        .await
        .map(Json)
}

pub async fn deleted_lines(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
    Path(project): Path<String>,
) -> ApiResult<Json<Value>> {
    state
        .with_repo(move |r| {
            let pid = r.require(&project, sess.user_id, sess.role, Access::Viewer)?;
            r.purge_expired_lines()?;
            let items: Vec<Value> = r
                .deleted_lines(pid)?
                .into_iter()
                .map(|d| {
                    json!({
                        "name": d.name, "head": d.head.as_ref().map(hex),
                        "deleted_at": d.deleted_at, "deleted_by": d.deleted_by,
                        "seconds_left": d.seconds_left, "only_here": d.only_here,
                        "merged_into": d.merged_into,
                    })
                })
                .collect();
            Ok(json!({ "lines": items }))
        })
        .await
        .map(Json)
}

pub async fn restore_line(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
    Path(project): Path<String>,
    Json(body): Json<LineBody>,
) -> ApiResult<Json<Value>> {
    state
        .with_repo(move |r| {
            let pid = r.require(&project, sess.user_id, sess.role, Access::Editor)?;
            r.require_line_removal(pid, sess.user_id, sess.role, &sess.name, &body.line, true)?;
            let name = r.restore_line(pid, &body.line, body.as_name.as_deref())?;
            Ok(json!({ "ok": true, "line": name }))
        })
        .await
        .map(Json)
}

/// Removes a deleted line now instead of after 14 days. Deletes no versions or files.
pub async fn purge_line(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
    Path(project): Path<String>,
    Json(body): Json<LineBody>,
) -> ApiResult<Json<Value>> {
    state
        .with_repo(move |r| {
            let pid = r.require(&project, sess.user_id, sess.role, Access::Editor)?;
            r.require_line_removal(pid, sess.user_id, sess.role, &sess.name, &body.line, true)?;
            r.purge_deleted_line(pid, &body.line)?;
            Ok(json!({ "ok": true }))
        })
        .await
        .map(Json)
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

fn status_reply(code: axum::http::StatusCode, status: &str) -> Response {
    use axum::response::IntoResponse;
    (code, Json(json!({ "status": status }))).into_response()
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
    let class = crate::preview::class_of(&q.kind)
        .ok_or_else(|| ApiError::bad_request("unknown preview kind"))?;
    let reference = q
        .reference
        .clone()
        .unwrap_or_else(|| DEFAULT_REF.to_owned());
    let (_, manifest) = state
        .resolve_manifest(sess.who(), project, reference)
        .await?;
    let entry = find_entry(&manifest, &q.path)?;
    let ext = files::extension(&q.path);
    if !state.previews().supports(&q.kind, &ext) {
        return Ok(status_reply(StatusCode::NOT_FOUND, "unsupported"));
    }

    // A retry changes state (it clears a failure and queues work), so it must not be triggerable
    // from another site by a link or an image: browsers label such requests, and those are served
    // as an ordinary lookup instead.
    let cross_site = headers
        .get("sec-fetch-site")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.eq_ignore_ascii_case("cross-site"));
    let retry = q.retry.is_some() && !cross_site;
    let (content, kind) = (entry.file_hash, q.kind.clone());
    // Same trick as `file`: the validator is `<content hash>-<kind>`, so a client
    // that already holds this preview needs no DB lookup to be told it is current.
    // (A forced retry must still reach the lookup below.)
    let preview_etag = format!("{}-{kind}", hex(&content));
    if !retry && files::client_has(&headers, &format!("\"{preview_etag}\"")) {
        return Ok(files::not_modified(&preview_etag));
    }
    let mut recorded = state
        .with_read({
            let kind = kind.clone();
            move |r| r.preview_get(&content, &kind)
        })
        .await?;
    if recorded.as_ref().is_some_and(|(s, _)| s == "failed") && retry {
        let kind = kind.clone();
        state
            .with_repo(move |r| r.preview_clear(&content, &kind))
            .await?;
        recorded = None;
    }
    match recorded {
        Some((status, Some(rel))) if status == "ok" => {
            let previews = state.previews().clone();
            let cached = rel.clone();
            // Off the async threads: this is a disk that may be a slow USB drive.
            let found = tokio::task::spawn_blocking(move || {
                previews
                    .resolve(&cached)
                    .map(|path| std::fs::metadata(&path).map(|m| (path, m.len())))
                    .transpose()
            })
            .await
            .map_err(ApiError::internal)?
            .map_err(ApiError::internal)?;
            if let Some((path, size)) = found {
                let meta = FileMeta {
                    content_type: crate::preview::content_type_for(&rel).to_owned(),
                    disposition: files::content_disposition(
                        files::Disposition::Inline,
                        &format!("{kind}.{}", rel.rsplit('.').next().unwrap_or("bin")),
                    ),
                    etag: format!("{}-{kind}", hex(&content)),
                };
                return Ok(files::respond(
                    &state,
                    &headers,
                    files::Source::File(path),
                    size,
                    meta,
                ));
            }
            // The cache file was deleted (it is disposable); fall through and regenerate.
        }
        Some((status, _)) if status == "failed" => {
            return Ok(status_reply(StatusCode::FAILED_DEPENDENCY, "failed"))
        }
        _ => {}
    }

    // Switched off in settings: what is cached is still served (above), nothing new is made.
    if !state.previews().allows(&kind) {
        return Ok(status_reply(StatusCode::NOT_FOUND, "disabled"));
    }
    // Make sure the data is local before queueing (a missing chunk answers 503 here).
    files::chunk_source(&state, &entry.chunks, entry.size).await?;
    state.previews().enqueue(crate::preview::Job {
        content,
        class,
        ext,
        chunks: entry.chunks.clone(),
    });
    Ok(status_reply(StatusCode::ACCEPTED, "pending"))
}

// ---- sharing ----

/// Everyone's name, so owners can pick who to share with. (A small trusted group;
/// this is not meant for large or public deployments.)
pub async fn people(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    let users = state.with_read(|r| r.list_users()).await?;
    Ok(Json(
        json!({ "people": users.iter().map(|u| &u.name).collect::<Vec<_>>() }),
    ))
}

pub async fn members(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
    Path(project): Path<String>,
) -> ApiResult<Json<Value>> {
    let list = state
        .with_read(move |r| {
            let pid = r.require(&project, sess.user_id, sess.role, Access::Owner)?;
            r.members(pid)
        })
        .await?;
    Ok(Json(json!({
        "members": list.iter().map(|m| json!({
            "user": m.user, "access": m.access.as_str(), "pending": m.pending,
            "creator": m.creator,
        })).collect::<Vec<_>>()
    })))
}

/// Who owns this project and who else can see it. Anyone who can see the project may ask:
/// the answer to "who can see my work?" shouldn't depend on being an owner.
pub async fn access_summary(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
    Path(project): Path<String>,
) -> ApiResult<Json<Value>> {
    let (you, list) = state
        .with_read(move |r| {
            let pid = r.require(&project, sess.user_id, sess.role, Access::Viewer)?;
            Ok((r.access(pid, sess.user_id, sess.role)?, r.members(pid)?))
        })
        .await?;
    let owners: Vec<&str> = list
        .iter()
        .filter(|m| m.access == Access::Owner)
        .map(|m| m.user.as_str())
        .collect();
    Ok(Json(json!({
        "you": you.as_str(),
        "owners": owners,
        "members": list.iter().map(|m| json!({
            "user": m.user, "access": m.access.as_str(), "pending": m.pending,
            "creator": m.creator,
        })).collect::<Vec<_>>()
    })))
}

#[derive(Deserialize)]
pub struct MemberBody {
    user: String,
    access: String,
}

pub async fn set_member(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
    Path(project): Path<String>,
    Json(body): Json<MemberBody>,
) -> ApiResult<Json<Value>> {
    let access = Access::parse_grantable(&body.access)?;
    state
        .with_repo(move |r| {
            let pid = r.require(&project, sess.user_id, sess.role, Access::Owner)?;
            r.set_member(pid, &body.user, access)
        })
        .await?;
    Ok(Json(json!({ "ok": true })))
}

pub async fn remove_member(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
    Path((project, user)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    state
        .with_repo(move |r| {
            let pid = r.require(&project, sess.user_id, sess.role, Access::Owner)?;
            r.remove_member(pid, &user)
        })
        .await?;
    Ok(Json(json!({ "ok": true })))
}

// ---- merging lines ----

/// Owners may merge into any line; editors only into the line named after them
/// (so they can pull in updates from `main` but can't push their work into it).
fn require_merge_into(
    r: &crate::repo::Repo,
    sess: &Session,
    project: &str,
    into: &str,
) -> Result<crate::repo::ProjectId, crate::repo::RepoError> {
    let pid = r.require(project, sess.user_id, sess.role, Access::Editor)?;
    if r.access(pid, sess.user_id, sess.role)? < Access::Owner && into != sess.name {
        return Err(crate::repo::RepoError::Forbidden(format!(
            "you can merge into your own line ({:?}); ask an owner to merge into {into:?}",
            sess.name
        )));
    }
    Ok(pid)
}

fn side(e: &Option<crate::model::ManifestEntry>) -> Value {
    match e {
        Some(e) => json!({ "size": e.size, "hash": hex(&e.file_hash), "executable": e.executable }),
        None => Value::Null,
    }
}

#[derive(Deserialize)]
pub struct MergePreviewQuery {
    from: String,
    into: String,
}

pub async fn merge_preview(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
    Path(project): Path<String>,
    Query(q): Query<MergePreviewQuery>,
) -> ApiResult<Json<Value>> {
    use crate::repo::{AutoKind, MergeState};
    let pv = state
        .with_read(move |r| {
            let pid = require_merge_into(r, &sess, &project, &q.into)?;
            r.merge_preview(pid, &q.into, &q.from)
        })
        .await?;
    Ok(Json(json!({
        "state": match pv.state {
            MergeState::UpToDate => "up_to_date",
            MergeState::FastForward => "fast_forward",
            MergeState::Diverged => "diverged",
        },
        "ours": pv.ours.as_ref().map(hex),
        "theirs": hex(&pv.theirs),
        "base": pv.base.as_ref().map(hex),
        "auto": pv.auto.iter().map(|c| json!({
            "path": c.path,
            "kind": match c.kind { AutoKind::Added => "added", AutoKind::Modified => "modified", AutoKind::Deleted => "deleted" },
        })).collect::<Vec<_>>(),
        "conflicts": pv.conflicts.iter().map(|c| json!({
            "path": c.path, "ours": side(&c.ours), "theirs": side(&c.theirs),
        })).collect::<Vec<_>>(),
    })))
}

#[derive(Deserialize)]
pub struct MergeBody {
    from: String,
    into: String,
    message: Option<String>,
    #[serde(default)]
    resolutions: HashMap<String, String>,
}

pub async fn merge(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
    Path(project): Path<String>,
    Json(body): Json<MergeBody>,
) -> ApiResult<Json<Value>> {
    use crate::repo::Resolution;
    let mut resolutions = HashMap::new();
    for (path, choice) in &body.resolutions {
        let r = match choice.as_str() {
            "ours" => Resolution::Ours,
            "theirs" => Resolution::Theirs,
            "both" => Resolution::Both,
            other => {
                return Err(ApiError::bad_request(format!(
                    "unknown resolution {other:?}"
                )))
            }
        };
        resolutions.insert(path.clone(), r);
    }
    let message = body.message.clone().unwrap_or_default().trim().to_owned();
    if message.len() > 10_000 {
        return Err(ApiError::bad_request("message is too long"));
    }
    let message = if message.is_empty() {
        format!("Merge {} into {}", body.from, body.into)
    } else {
        message
    };
    let author = sess.name.clone();
    let (outcome, previous) = state
        .with_repo(move |r| {
            let pid = require_merge_into(r, &sess, &project, &body.into)?;
            let previous = r.line_head(pid, &body.into)?;
            let out =
                r.apply_merge(pid, &body.into, &body.from, &resolutions, &author, &message)?;
            Ok((out, previous))
        })
        .await?;
    Ok(Json(json!({
        "snapshot": hex(&outcome.snapshot),
        "fast_forward": outcome.fast_forward,
        // Where the line was before, so the merge can be undone.
        "previous": previous.as_ref().map(hex),
    })))
}

#[derive(Deserialize)]
pub struct UndoMergeBody {
    line: String,
    /// The version to put the line back at (the `previous` a merge reported).
    to: String,
}

/// Puts a line back at an earlier version, e.g. just after a merge. The version it leaves is kept
/// on a new `undo-...` line. Same permission as merging into that line.
pub async fn undo_merge(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
    Path(project): Path<String>,
    Json(body): Json<UndoMergeBody>,
) -> ApiResult<Json<Value>> {
    let saved = state
        .with_repo(move |r| {
            let pid = require_merge_into(r, &sess, &project, &body.line)?;
            let to = r.resolve_in(pid, &body.to)?;
            r.rewind_line(pid, &body.line, &to)
        })
        .await?;
    Ok(Json(json!({ "ok": true, "saved_as": saved })))
}
