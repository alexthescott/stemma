//! Project routes: listing, creating, archiving, covers, removing files and history.

use super::super::error::{ApiError, ApiResult};
use super::super::files::{self};
use super::super::session::Session;
use super::super::AppState;
use super::{hex, DEFAULT_REF};
use crate::model::Hash;
use crate::repo::{Access, ProjectId, ProjectInfo, Repo, RepoError, SigStatus, SnapshotInfo};
use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, HeaderValue};
use axum::response::Response;
use axum::{Extension, Json};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;

/// A permanent delete never removes an object modified this recently (an in-flight snapshot may be
/// about to use it); `stemma gc` collects those later.
const RECLAIM_GRACE: std::time::Duration = std::time::Duration::from_secs(3600);

pub async fn list_projects(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
) -> ApiResult<Json<Value>> {
    let out = state
        .with_read(move |r| {
            let projects = r.projects_for(sess.user_id, sess.role)?;
            let names = project_names(&projects);
            projects
                .iter()
                .map(|(p, access)| list_entry(r, p, access, &names))
                .collect::<Result<Vec<_>, _>>()
        })
        .await?;
    Ok(Json(json!({ "projects": out })))
}

/// Names of the projects this caller can see. Names of projects they can't are never revealed,
/// even as a fork origin.
fn project_names(projects: &[(ProjectInfo, Access)]) -> HashMap<ProjectId, String> {
    projects
        .iter()
        .map(|(p, _)| (p.id, p.name.clone()))
        .collect()
}

/// One row of the project list.
fn list_entry(
    r: &Repo,
    p: &ProjectInfo,
    access: &Access,
    names: &HashMap<ProjectId, String>,
) -> Result<Value, RepoError> {
    let lines = r.lines(p.id)?;
    Ok(json!({
        "name": p.name,
        "access": access.as_str(),
        "owners": r.owners(p.id)?,
        "member_count": r.members(p.id)?.len(),
        "forked_from": p.forked_from.as_ref().map(|(pid, snap)| json!({
            "project": names.get(pid), "snapshot": hex(snap),
        })),
        "cover": r.cover_version(p.id)?,
        "lines": lines.iter().map(|(n, h)| json!({"name": n, "head": h.as_ref().map(hex)})).collect::<Vec<_>>(),
    }))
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
            let names = project_names(&r.projects_for(sess.user_id, sess.role)?);
            detail_json(r, &sess, pid, &project, &names)
        })
        .await?;
    Ok(Json(detail))
}

/// One project's detail, as the project page and the sync page read it.
fn detail_json(
    r: &Repo,
    sess: &Session,
    pid: ProjectId,
    name: &str,
    names: &HashMap<ProjectId, String>,
) -> Result<Value, RepoError> {
    let access = r.access(pid, sess.user_id, sess.role)?;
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
                    None => {
                        json!({ "peer": null, "line": null, "local": null, "state": "unknown" })
                    }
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
    Ok(
        json!({"name": name, "access": access.as_str(), "owners": r.owners(pid)?, "cover": r.cover_version(pid)?, "forked_from": forked, "lines": lines, "deleted_lines": deleted_lines, "ignore": ignore}),
    )
}

/// Everything the sync page shows, for every project the caller can see, in one call: each
/// project's row and detail, and the newest snapshot of each of its local lines (`heads`, keyed by
/// line). The page used to ask for these one project and one line at a time.
pub async fn sync_overview(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
) -> ApiResult<Json<Value>> {
    let out = state
        .with_read(move |r| {
            let projects = r.projects_for(sess.user_id, sess.role)?;
            let names = project_names(&projects);
            let mut out = Vec::with_capacity(projects.len());
            for (p, access) in &projects {
                let mut entry = list_entry(r, p, access, &names)?;
                entry["detail"] = detail_json(r, &sess, p.id, &p.name, &names)?;
                let mut heads = serde_json::Map::new();
                for (line, head) in r.lines(p.id)? {
                    let Some(head) = head else { continue };
                    if r.is_remote_line(p.id, &line).unwrap_or(false) {
                        continue;
                    }
                    let info = r.snapshot(&head)?;
                    let sig = r.signature_status(&[head])?.remove(&head);
                    heads.insert(line, snapshot_json(&info, sig.as_ref()));
                }
                entry["heads"] = Value::Object(heads);
                out.push(entry);
            }
            Ok(out)
        })
        .await?;
    Ok(Json(json!({ "projects": out })))
}

/// A snapshot as the history and sync pages read it. `sig` is its signature standing, if known.
fn snapshot_json(i: &SnapshotInfo, sig: Option<&SigStatus>) -> Value {
    let signature = match sig {
        Some(SigStatus::ThisNode) => json!({ "state": "this_node" }),
        Some(SigStatus::Peer(n)) => json!({ "state": "peer", "peer": n }),
        Some(SigStatus::UnknownKey(k)) => json!({
            "state": "unknown_key",
            "fingerprint": crate::identity::fingerprint(k),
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
}

#[derive(Deserialize)]
pub struct LogQuery {
    line: Option<String>,
    /// Any value: the whole graph of every line, not just one line's history.
    all: Option<String>,
    /// Only the versions of the line that changed this file (or anything in this folder).
    path: Option<String>,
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
            let mut log = if all {
                r.project_log(pid)?
            } else {
                r.log(pid, &line)?
            };
            // Only ever compared with manifest paths; never joined onto a filesystem path.
            if let Some(path) = q
                .path
                .as_deref()
                .filter(|p| !p.trim_matches('/').is_empty())
            {
                log = r.log_touching(log, path)?;
            }
            let sigs = r.signature_status(&log.iter().map(|i| i.id).collect::<Vec<_>>())?;
            Ok(log
                .iter()
                .map(|i| snapshot_json(i, sigs.get(&i.id)))
                .collect::<Vec<_>>())
        })
        .await?;
    Ok(Json(json!({ "snapshots": snapshots })))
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
