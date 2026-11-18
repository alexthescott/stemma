//! Connecting to a node, following projects, and choosing folders.

use super::super::error::ApiError;
use super::reconciling::{parse_choices, DirBody};
use super::{blocking, find_link, LocalState};
use crate::client::device;
use crate::client::flow;
use crate::client::links::{self};
use crate::client::scope::{self, Scope};
use crate::platform::home_dir;
use axum::extract::{Extension, Query};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

// ---- setting up -----------------------------------------------------------------------------

#[derive(Deserialize)]
pub(super) struct ConnectBody {
    url: String,
    user: String,
    password: String,
    #[serde(default)]
    insecure: bool,
}

pub(super) async fn post_connect(
    Extension(st): Extension<LocalState>,
    Json(b): Json<ConnectBody>,
) -> Result<Json<Value>, ApiError> {
    let s = tokio::task::spawn_blocking(move || {
        crate::client::login_with(
            &b.url,
            &b.user,
            &b.password,
            None,
            None,
            b.insecure,
            st.cfg(),
        )
        .inspect(|_| {
            st.refresh();
        })
        .map_err(|e| e.to_string())
    })
    .await
    .map_err(ApiError::internal)?
    .map_err(ApiError::bad_request)?;
    Ok(Json(
        json!({ "server": s.server, "user": s.user, "role": s.role }),
    ))
}

#[derive(Deserialize)]
pub(super) struct ScopeBody {
    server: String,
    scope: Scope,
}

pub(super) async fn post_scope(
    Extension(st): Extension<LocalState>,
    Json(b): Json<ScopeBody>,
) -> Result<Json<Value>, ApiError> {
    blocking(move || {
        scope::save(st.cfg(), &b.server, b.scope)?;
        st.refresh();
        Ok(())
    })
    .await?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
pub(super) struct ModeBody {
    mode: device::Mode,
}

pub(super) async fn post_mode(
    Extension(st): Extension<LocalState>,
    Json(b): Json<ModeBody>,
) -> Result<Json<Value>, ApiError> {
    blocking(move || {
        device::save(st.cfg(), b.mode)?;
        st.refresh();
        Ok(())
    })
    .await?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
pub(super) struct FollowBody {
    pub(super) server: String,
    pub(super) project: String,
    pub(super) dir: String,
    #[serde(default = "main_line")]
    pub(super) line: String,
    /// Choices for files that differ, when the folder already has files (path to mine/theirs/both).
    #[serde(default)]
    pub(super) choices: BTreeMap<String, String>,
}

pub(super) fn main_line() -> String {
    "main".to_owned()
}

pub(super) async fn post_follow(
    Extension(st): Extension<LocalState>,
    Json(b): Json<FollowBody>,
) -> Result<Json<Value>, ApiError> {
    let choices = parse_choices(&b.choices)?;
    let link = blocking(move || {
        let l = flow::follow(
            st.cfg(),
            &b.server,
            &b.project,
            Path::new(&b.dir),
            &b.line,
            &choices,
            None,
        )?;
        st.refresh();
        Ok(l)
    })
    .await?;
    Ok(Json(json!({ "dir": link.dir, "project": link.project })))
}

/// Starts bringing a project in and returns at once; `GET /api/local/job` reports how far it has got.
pub(super) async fn post_follow_start(
    Extension(st): Extension<LocalState>,
    Json(b): Json<FollowBody>,
) -> Result<Json<Value>, ApiError> {
    let choices = parse_choices(&b.choices)?;
    let id = st.start_follow(b, choices);
    Ok(Json(json!({ "job": id })))
}

#[derive(Deserialize)]
pub(super) struct JobQuery {
    id: u64,
}

/// What is syncing right now. `jobs` are the transfers this server is running (with progress);
/// `busy` are the linked folders a sync holds in any process (the tray, `watch`, the CLI). Live,
/// never cached, so a page can poll it.
pub(super) async fn get_activity(
    Extension(st): Extension<LocalState>,
) -> Result<Json<Value>, ApiError> {
    let jobs = st.running_jobs_json();
    let v = blocking(move || {
        let all = links::load(st.cfg())?;
        let busy: Vec<Value> = all
            .links
            .iter()
            .filter(|l| {
                crate::client::lock::is_busy(st.cfg(), &crate::client::links::link_id(&l.dir))
            })
            .map(|l| json!({ "folder": l.dir, "project": l.project }))
            .collect();
        Ok(json!({ "jobs": jobs, "busy": busy }))
    })
    .await?;
    Ok(Json(v))
}

pub(super) async fn get_job(
    Extension(st): Extension<LocalState>,
    Query(q): Query<JobQuery>,
) -> Result<Json<Value>, ApiError> {
    st.job_json(q.id)
        .map(Json)
        .ok_or_else(|| ApiError::not_found("no such job"))
}

pub(super) async fn post_unfollow(
    Extension(st): Extension<LocalState>,
    Json(b): Json<DirBody>,
) -> Result<Json<Value>, ApiError> {
    blocking(move || {
        let gone = find_link(st.cfg(), &b.dir)?;
        links::update(st.cfg(), |all| {
            all.links.retain(|l| l.dir != b.dir);
            Ok(())
        })?;
        flow::forget(st.cfg(), &gone);
        st.refresh();
        Ok(())
    })
    .await?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
pub(super) struct FollowLineBody {
    dir: String,
    line: String,
}

/// A folder's line was merged up or deleted: follow another line instead. Changes no file; the
/// folder then shows what differs from that line, with the usual plan.
pub(super) async fn post_follow_line(
    Extension(st): Extension<LocalState>,
    Json(b): Json<FollowLineBody>,
) -> Result<Json<Value>, ApiError> {
    let link = blocking(move || {
        let l = flow::follow_line(st.cfg(), &b.dir, &b.line)?;
        st.refresh();
        Ok(l)
    })
    .await?;
    Ok(Json(json!({ "dir": link.dir, "line": link.line })))
}

/// Brings the folder's deleted line back on the node (it is kept for 14 days).
pub(super) async fn post_restore_line(
    Extension(st): Extension<LocalState>,
    Json(b): Json<DirBody>,
) -> Result<Json<Value>, ApiError> {
    blocking(move || {
        flow::restore_deleted_line(st.cfg(), &b.dir)?;
        st.refresh();
        Ok(())
    })
    .await?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
pub(super) struct RelinkBody {
    dir: String,
    new_dir: String,
}

/// A followed folder was moved: point the link at where it is now.
pub(super) async fn post_relink(
    Extension(st): Extension<LocalState>,
    Json(b): Json<RelinkBody>,
) -> Result<Json<Value>, ApiError> {
    let link = blocking(move || {
        let l = flow::relink(st.cfg(), &b.dir, Path::new(&b.new_dir))?;
        st.refresh();
        Ok(l)
    })
    .await?;
    Ok(Json(json!({ "dir": link.dir })))
}

// ---- choosing a folder ----------------------------------------------------------------------

#[derive(Deserialize)]
pub(super) struct BrowseQuery {
    path: Option<String>,
}

/// The folder itself if it exists, else the closest parent that does. A folder for a project that
/// is not brought in yet does not exist, but choosing one should start from where it would go.
pub(super) fn nearest_existing_dir(path: &Path) -> PathBuf {
    path.ancestors()
        .find(|p| p.is_dir())
        .map_or_else(home_dir, Path::to_path_buf)
}

/// Folders only, so the person can pick where a project goes. A browser cannot show real paths.
pub(super) async fn browse(Query(q): Query<BrowseQuery>) -> Result<Json<Value>, ApiError> {
    let v = tokio::task::spawn_blocking(move || -> Result<Value, String> {
        let dir = q
            .path
            .map_or_else(home_dir, |p| nearest_existing_dir(Path::new(&p)));
        let dir = crate::platform::canonicalize(&dir)
            .map_err(|e| format!("cannot open {}: {e}", dir.display()))?;
        let mut names: Vec<String> = std::fs::read_dir(&dir)
            .map_err(|e| format!("cannot read {}: {e}", dir.display()))?
            .flatten()
            .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|n| !n.starts_with('.'))
            .collect();
        names.sort_by_key(|n| n.to_lowercase());
        names.truncate(500);
        Ok(json!({
            "path": dir.display().to_string(),
            "parent": dir.parent().map(|p| p.display().to_string()),
            "home": home_dir().display().to_string(),
            "dirs": names,
        }))
    })
    .await
    .map_err(ApiError::internal)?
    .map_err(ApiError::bad_request)?;
    Ok(Json(v))
}
