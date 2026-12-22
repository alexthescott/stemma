use crate::client::now_secs as now;
use crate::locks::LockOrRecover;
use crate::repo::ProjectId;
use crate::server::error::{ApiError, ApiResult};
use crate::server::AppState;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::{Extension, Json};
use serde_json::{json, Value};

#[derive(Clone, Default)]
pub struct SyncRun {
    pub running: bool,
    pub finished_at: Option<u64>,
    pub error: Option<String>,
    /// What succeeded only in part (access or labels that could not be read).
    pub note: Option<String>,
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
            let pid = r.require(&project, sess.who(), crate::repo::Access::Viewer)?;
            Ok(syncable_peers(r, pid)?.len())
        })
        .await?;
    let run = state
        .0
        .peer_sync
        .lock_or_recover()
        .get(&name)
        .cloned()
        .unwrap_or_default();
    Ok(Json(json!({
        "available": n > 0,
        "running": run.running,
        "finished_at": run.finished_at,
        "error": run.error,
        "note": run.note,
    })))
}

/// Starts a fetch from each node this project came from and returns at once.
pub async fn sync_now(
    State(state): State<AppState>,
    Extension(sess): Extension<crate::server::session::Session>,
    Path(project): Path<String>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let name = project.clone();
    let peers = state
        .with_repo(move |r| {
            let pid = r.require(&project, sess.who(), crate::repo::Access::Editor)?;
            syncable_peers(r, pid)
        })
        .await?;
    if peers.is_empty() {
        return Err(ApiError::bad_request(
            "this project has no copies from a peer with a known address to sync with",
        ));
    }
    {
        let mut runs = state.0.peer_sync.lock_or_recover();
        if runs.get(&name).is_some_and(|r| r.running) {
            return Err(ApiError::conflict("a sync is already running"));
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
    tokio::task::spawn_blocking(move || {
        let (mut error, mut note) = (None, None);
        for peer in &peers {
            // Anyone who can view the project sees these: one line each, never the whole output.
            match crate::server::nodes::fetch_from(&st, peer) {
                Ok(result) => {
                    let mine = format!("{name}: ");
                    let skipped = crate::server::nodes::skipped_notes(&result);
                    let about_this = skipped.iter().find_map(|n| n.strip_prefix(&mine));
                    note = about_this.map(|n| format!("{peer}: {n}")).or(note);
                }
                Err(e) => error = Some(format!("{peer}: {e}")),
            }
        }
        st.0.peer_sync.lock_or_recover().insert(
            name,
            SyncRun {
                running: false,
                finished_at: Some(now()),
                error,
                note,
            },
        );
    });
    Ok((StatusCode::ACCEPTED, Json(json!({ "started": true }))))
}
