//! "Sync now" from the web UI: pull a project from the peers it mirrors, in the background.

use crate::client::now_secs as now;
use crate::repo::ProjectId;
use crate::server::error::{ApiError, ApiResult};
use crate::server::AppState;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::{Extension, Json};
use serde_json::{json, Value};

/// The latest background pull for a project.
#[derive(Clone, Default)]
pub struct SyncRun {
    pub running: bool,
    pub finished_at: Option<u64>,
    pub error: Option<String>,
}

/// Names of the peers worth pulling from for this project: paired, with an address, and the
/// source of at least one mirror here.
fn syncable_peers(
    r: &crate::repo::Repo,
    pid: ProjectId,
) -> Result<Vec<String>, crate::repo::RepoError> {
    let mut names = Vec::new();
    for m in r.mirror_status(pid)? {
        let Some(name) = m.peer_name else { continue };
        if r.peer_by_name(&name)?.url.is_some() && !names.contains(&name) {
            names.push(name);
        }
    }
    Ok(names)
}

pub async fn sync_status(
    State(state): State<AppState>,
    Extension(sess): Extension<crate::server::session::Session>,
    Path(project): Path<String>,
) -> ApiResult<Json<Value>> {
    let name = project.clone();
    let n = state
        .with_read(move |r| {
            let pid = r.require(
                &project,
                sess.user_id,
                sess.role,
                crate::repo::Access::Viewer,
            )?;
            Ok(syncable_peers(r, pid)?.len())
        })
        .await?;
    let run = state
        .0
        .peer_sync
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&name)
        .cloned()
        .unwrap_or_default();
    Ok(Json(json!({
        "available": n > 0,
        "running": run.running,
        "finished_at": run.finished_at,
        "error": run.error,
    })))
}

/// Starts a pull from the peers this project was copied from. It runs `stemma peer pull` as a
/// separate process so the web server is never stalled on a slow download, and returns at once.
pub async fn sync_now(
    State(state): State<AppState>,
    Extension(sess): Extension<crate::server::session::Session>,
    Path(project): Path<String>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let name = project.clone();
    let peers = state
        .with_repo(move |r| {
            let pid = r.require(
                &project,
                sess.user_id,
                sess.role,
                crate::repo::Access::Editor,
            )?;
            syncable_peers(r, pid)
        })
        .await?;
    if peers.is_empty() {
        return Err(ApiError::bad_request(
            "this project has no copies from a peer with a known address to sync with",
        ));
    }
    {
        let mut runs = state.0.peer_sync.lock().unwrap_or_else(|e| e.into_inner());
        if runs.get(&name).is_some_and(|r| r.running) {
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                "a sync is already running",
            ));
        }
        runs.insert(
            name.clone(),
            SyncRun {
                running: true,
                ..Default::default()
            },
        );
    }
    let st = state.clone();
    let root = state.0.data_root.clone();
    tokio::task::spawn_blocking(move || {
        let mut error = None;
        for peer in &peers {
            let out = std::env::current_exe().and_then(|exe| {
                std::process::Command::new(exe)
                    .arg("--data-dir")
                    .arg(&root)
                    .args(["peer", "pull", "--"])
                    .arg(peer)
                    .stdin(std::process::Stdio::null())
                    .output()
            });
            match out {
                Ok(o) if o.status.success() => {}
                Ok(o) => {
                    let full = String::from_utf8_lossy(&o.stderr).trim().to_owned();
                    log_warn!("peer", "sync of {name} with {peer} failed: {full}");
                    // Anyone who can view the project sees this, so only the first line,
                    // without the rest of whatever the command printed.
                    let msg: String = full
                        .lines()
                        .next()
                        .unwrap_or("")
                        .chars()
                        .take(200)
                        .collect();
                    error = Some(format!("{peer}: {msg}"));
                }
                Err(e) => error = Some(format!("{peer}: {e}")),
            }
        }
        st.0.peer_sync
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(
                name,
                SyncRun {
                    running: false,
                    finished_at: Some(now()),
                    error,
                },
            );
    });
    Ok((StatusCode::ACCEPTED, Json(json!({ "started": true }))))
}
