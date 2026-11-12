//! The Nodes page: link to other nodes, choose which way each project may move, and run the
//! explicit actions: check what is new, fetch, preview a push, push.
//!
//! Nothing here runs by itself. Every transfer is a button press that moves whole versions
//! (snapshots); there is no background syncing between nodes. Transfers run as a separate
//! `stemma peer ...` process, exactly like "sync now", so a slow download never stalls the web
//! server, and each uses the same checks as the command line: every object is hashed before it is
//! stored, lines of your own never move, and what arrives is filed as `line@peer`.
//!
//! Reading is for admins; changing anything is for an admin at the web page, not a token left on
//! a laptop (a node pairing is a trust decision, like creating an account).

use super::accounts::{require_admin, require_admin_browser};
use super::error::{ApiError, ApiResult};
use super::session::Session;
use super::AppState;
use crate::client::now_secs as now;
use crate::identity::fingerprint;
use crate::repo::Peer;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::{Extension, Json};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;

/// How many finished jobs are kept for the page to read.
const KEEP_JOBS: usize = 60;

#[derive(Clone, Debug, Default)]
pub struct Job {
    peer: String,
    action: String,
    state: &'static str,
    result: Option<Value>,
    error: Option<String>,
    started: u64,
    finished: Option<u64>,
}

pub type Jobs = std::sync::Mutex<HashMap<String, Job>>;

impl Job {
    fn json(&self, id: &str) -> Value {
        json!({
            "id": id, "peer": self.peer, "action": self.action, "state": self.state,
            "result": self.result, "error": self.error,
            "started": self.started, "finished": self.finished,
        })
    }
}

fn list_peer(r: &crate::repo::Repo, p: &Peer) -> Result<Value, crate::repo::RepoError> {
    let listing = |v: Vec<(String, String)>| {
        v.into_iter()
            .map(|(name, uid)| json!({ "name": name, "uid": uid }))
            .collect::<Vec<_>>()
    };
    Ok(json!({
        "name": p.name,
        "fingerprint": fingerprint(&p.pubkey),
        "url": p.url,
        "last_seen": p.last_seen,
        "may_read": listing(r.peer_projects(p.id)?),
        "may_push": listing(r.peer_push_projects(p.id)?),
        "activity": r.peer_activity(p.id)?.into_iter()
            .map(|(project, kind, at)| json!({ "project": project, "kind": kind, "at": at }))
            .collect::<Vec<_>>(),
    }))
}

/// `GET /api/nodes`: this node and every paired node, with what each may do here.
pub async fn list(
    State(state): State<AppState>,
    Extension(s): Extension<Session>,
) -> ApiResult<Json<Value>> {
    require_admin(&s)?;
    let (peers, projects) = state
        .with_read(|r| {
            let peers = r
                .list_peers()?
                .iter()
                .map(|p| list_peer(r, p))
                .collect::<Result<Vec<_>, _>>()?;
            let projects = r
                .projects()?
                .into_iter()
                .map(|p| p.name)
                .collect::<Vec<_>>();
            Ok((peers, projects))
        })
        .await?;
    let key = state.node().public_hex();
    Ok(Json(json!({
        "node": {
            "name": state.node_name(),
            "fingerprint": fingerprint(&key),
            "public_key": key,
            "data_dir": state.data_root().display().to_string(),
        },
        "peers": peers,
        "projects": projects,
    })))
}

/// `POST /api/nodes/invite`: a one-time code another node uses to pair with this one.
pub async fn invite(
    State(state): State<AppState>,
    Extension(s): Extension<Session>,
) -> ApiResult<Json<Value>> {
    require_admin_browser(&s)?;
    let code = state.with_repo(|r| r.create_peer_invite()).await?;
    Ok(Json(json!({
        "code": code,
        "expires_in_secs": crate::repo::INVITE_TTL_SECS,
        "fingerprint": fingerprint(&state.node().public_hex()),
    })))
}

#[derive(Deserialize)]
pub struct JoinBody {
    url: String,
    code: String,
    /// What the other node should call this one (default: this computer's name).
    #[serde(default)]
    as_name: Option<String>,
    /// What to call the other node here (default: the name it reports).
    #[serde(default)]
    name: Option<String>,
    /// Where the other node can reach this one (optional; without it only this side can start
    /// transfers).
    #[serde(default)]
    my_url: Option<String>,
    #[serde(default)]
    insecure: bool,
}

/// `POST /api/nodes/join`: pair with another node using the code it made.
pub async fn join(
    State(state): State<AppState>,
    Extension(s): Extension<Session>,
    Json(body): Json<JoinBody>,
) -> ApiResult<Json<Value>> {
    require_admin_browser(&s)?;
    if body.code.trim().is_empty() || body.url.trim().is_empty() {
        return Err(ApiError::bad_request(
            "enter the node's address and its code",
        ));
    }
    let me = body
        .as_name
        .filter(|n| !n.trim().is_empty())
        .unwrap_or_else(|| state.node_name().to_owned());
    let st = state.clone();
    let (url, code, insecure) = (body.url, body.code, body.insecure);
    let my_url = body.my_url.filter(|u| !u.trim().is_empty());
    // The call to the other node is slow and must not hold the database.
    let joined = tokio::task::spawn_blocking(move || {
        crate::peer::pairing::join(st.node(), &url, &code, &me, my_url.as_deref(), insecure)
    })
    .await
    .map_err(ApiError::internal)?
    .map_err(ApiError::bad_request)?;
    let local = body
        .name
        .filter(|n| !n.trim().is_empty())
        .unwrap_or_else(|| joined.name.clone());
    let (pubkey, url) = (joined.pubkey.clone(), joined.url.clone());
    let peer = state
        .with_repo(move |r| {
            let p = r.add_peer(&local, &pubkey, Some(&url))?;
            list_peer(r, &p)
        })
        .await?;
    Ok(Json(json!({ "peer": peer })))
}

/// `DELETE /api/nodes/{peer}`: unpair. Copies already received stay.
pub async fn remove(
    State(state): State<AppState>,
    Extension(s): Extension<Session>,
    Path(peer): Path<String>,
) -> ApiResult<Json<Value>> {
    require_admin_browser(&s)?;
    state.with_repo(move |r| r.remove_peer(&peer)).await?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
pub struct AddressBody {
    /// The address to reach the node at, or null for none.
    url: Option<String>,
}

/// `POST /api/nodes/{peer}/address`: change where a node is reached (its Tailscale name or IP
/// moved, say). Pairing itself, the keys, is untouched.
pub async fn set_address(
    State(state): State<AppState>,
    Extension(s): Extension<Session>,
    Path(peer): Path<String>,
    Json(body): Json<AddressBody>,
) -> ApiResult<Json<Value>> {
    require_admin_browser(&s)?;
    let url = body.url.filter(|u| !u.trim().is_empty());
    let out = state
        .with_repo(move |r| {
            r.set_peer_url(&peer, url.as_deref().map(str::trim))?;
            let p = r.peer_by_name(&peer)?;
            list_peer(r, &p)
        })
        .await?;
    Ok(Json(json!({ "peer": out })))
}

#[derive(Deserialize)]
pub struct GrantBody {
    project: String,
    /// `Some(true)`: the peer may read (fetch) the project from here. `Some(false)`: it may not.
    #[serde(default)]
    read: Option<bool>,
    /// `Some(true)`: the peer may push into the project here (it arrives as `line@peer`).
    #[serde(default)]
    push: Option<bool>,
}

/// `POST /api/nodes/{peer}/grants`: choose which way a project may move with this peer.
pub async fn set_grants(
    State(state): State<AppState>,
    Extension(s): Extension<Session>,
    Path(peer): Path<String>,
    Json(body): Json<GrantBody>,
) -> ApiResult<Json<Value>> {
    require_admin_browser(&s)?;
    let peer_json = state
        .with_repo(move |r| {
            match body.read {
                Some(true) => r.allow_peer(&peer, &body.project)?,
                Some(false) => r.deny_peer(&peer, &body.project)?,
                None => {}
            }
            match body.push {
                Some(true) => r.allow_push(&peer, &body.project)?,
                Some(false) => r.deny_push(&peer, &body.project)?,
                None => {}
            }
            let p = r.peer_by_name(&peer)?;
            list_peer(r, &p)
        })
        .await?;
    Ok(Json(json!({ "peer": peer_json })))
}

/// `GET /api/nodes/{peer}/remote`: asks the other node, right now, whether it answers and what
/// it lets us do: the projects we may fetch from it and the ones we may push into.
pub async fn remote(
    State(state): State<AppState>,
    Extension(s): Extension<Session>,
    Path(peer): Path<String>,
) -> ApiResult<Json<Value>> {
    require_admin(&s)?;
    let p = state.with_read(move |r| r.peer_by_name(&peer)).await?;
    let Some(url) = p.url.clone() else {
        return Ok(Json(json!({
            "reachable": false,
            "error": "this node has no address on record (it paired with us). Pair from this side to reach it.",
        })));
    };
    let st = state.clone();
    let to = p.pubkey.clone();
    let reply = tokio::task::spawn_blocking(move || -> Result<Value, String> {
        let server = crate::net::host::parse_server_url(&url).map_err(|e| e.to_string())?;
        crate::net::host::check_transport(&server, false).map_err(|e| e.to_string())?;
        let http = crate::net::http::Http::new(&server, None);
        let r = http
            .signed(
                "GET",
                "/api/peer/hello",
                None,
                &crate::identity::SignFor {
                    key: st.node(),
                    to: &to,
                },
                now(),
            )
            .map_err(|e| e.to_string())?;
        if !r.ok() {
            return Err(r.error_message());
        }
        Ok(r.body)
    })
    .await
    .map_err(ApiError::internal)?;
    Ok(Json(match reply {
        Ok(b) => json!({
            "reachable": true,
            "name": b["name"],
            // What the other node lets us do with its projects.
            "may_fetch": b["projects"],
            "may_push": b["push"],
        }),
        Err(e) => json!({ "reachable": false, "error": e }),
    }))
}

#[derive(Deserialize)]
pub struct JobBody {
    /// `check`, `fetch`, `push-preview` or `push`.
    action: String,
    /// `check`/`fetch`: the other node's name for the project (default: everything it shares).
    /// `push`/`push-preview`: this node's project (required).
    #[serde(default)]
    project: Option<String>,
    /// `push`: only these lines of your own (default: all).
    #[serde(default)]
    lines: Vec<String>,
}

/// A name or line handed to the command line must not be mistaken for an option.
fn arg_ok(s: &str) -> bool {
    !s.is_empty() && !s.starts_with('-') && !s.contains('\0') && s.len() <= 200
}

/// `POST /api/nodes/{peer}/jobs`: starts one explicit action and returns its id at once.
pub async fn start_job(
    State(state): State<AppState>,
    Extension(s): Extension<Session>,
    Path(peer): Path<String>,
    Json(body): Json<JobBody>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    require_admin_browser(&s)?;
    let mut args: Vec<String> = vec!["peer".into()];
    let project = body.project.clone().filter(|p| !p.is_empty());
    if let Some(p) = &project {
        if !arg_ok(p) {
            return Err(ApiError::bad_request("unusable project name"));
        }
    }
    if body.lines.iter().any(|l| !arg_ok(l)) {
        return Err(ApiError::bad_request("unusable line name"));
    }
    match body.action.as_str() {
        "check" | "fetch" => {
            args.push(
                if body.action == "check" {
                    "check"
                } else {
                    "pull"
                }
                .into(),
            );
            args.push(peer.clone());
            args.extend(project.clone());
            args.push("--json".into());
        }
        "push" | "push-preview" => {
            let project = project
                .clone()
                .ok_or_else(|| ApiError::bad_request("choose the project to push"))?;
            args.extend(["push".into(), peer.clone(), project]);
            for l in &body.lines {
                args.push("--line".into());
                args.push(l.clone());
            }
            if body.action == "push-preview" {
                args.push("--dry-run".into());
            }
            args.push("--json".into());
        }
        _ => return Err(ApiError::bad_request("unknown action")),
    }
    // The peer must exist; its name is also checked as an argument.
    if !arg_ok(&peer) {
        return Err(ApiError::bad_request("unusable node name"));
    }
    let name = peer.clone();
    state
        .with_repo(move |r| r.peer_by_name(&name).map(|_| ()))
        .await?;

    let id = super::session::generate_token()[..16].to_owned();
    {
        let mut jobs = state.0.jobs.lock().unwrap_or_else(|e| e.into_inner());
        if jobs
            .values()
            .any(|j| j.peer == peer && j.state == "running")
        {
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                format!("another transfer with {peer} is still running"),
            ));
        }
        if jobs.len() >= KEEP_JOBS {
            let mut done: Vec<_> = jobs
                .iter()
                .filter(|(_, j)| j.state != "running")
                .map(|(k, j)| (j.finished.unwrap_or(0), k.clone()))
                .collect();
            done.sort();
            for (_, k) in done.into_iter().take(KEEP_JOBS / 2) {
                jobs.remove(&k);
            }
        }
        jobs.insert(
            id.clone(),
            Job {
                peer: peer.clone(),
                action: body.action.clone(),
                state: "running",
                started: now(),
                ..Default::default()
            },
        );
    }
    let st = state.clone();
    let root = state.0.data_root.clone();
    let job_id = id.clone();
    let named = format!("node job {id} ({} with {peer})", body.action);
    log_info!("nodes", "{named} started");
    tokio::task::spawn_blocking(move || {
        let began = std::time::Instant::now();
        let out = std::env::current_exe().and_then(|exe| {
            std::process::Command::new(exe)
                .arg("--data-dir")
                .arg(&root)
                .args(&args)
                .stdin(std::process::Stdio::null())
                .output()
        });
        let (result, error) = match out {
            Ok(o) if o.status.success() => {
                let text = String::from_utf8_lossy(&o.stdout);
                match text
                    .lines()
                    .rev()
                    .find_map(|l| serde_json::from_str::<Value>(l.trim()).ok())
                {
                    Some(v) => (Some(v), None),
                    None => (
                        None,
                        Some("the transfer finished but gave no result".to_owned()),
                    ),
                }
            }
            Ok(o) => {
                let full = String::from_utf8_lossy(&o.stderr).trim().to_owned();
                (None, Some(job_failure_reason(&full)))
            }
            Err(e) => (None, Some(e.to_string())),
        };
        let took = began.elapsed().as_secs_f32();
        match &error {
            Some(e) => log_warn!("nodes", "{named} failed after {took:.1}s: {e}"),
            None => log_info!("nodes", "{named} finished in {took:.1}s"),
        }
        let mut jobs = st.0.jobs.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(j) = jobs.get_mut(&job_id) {
            j.state = if error.is_some() { "failed" } else { "done" };
            j.result = result;
            j.error = error;
            j.finished = Some(now());
        }
    });
    Ok((StatusCode::ACCEPTED, Json(json!({ "id": id }))))
}

/// The one line worth showing from a failed job's stderr: the first that is not a warning, since
/// startup warnings (such as loose permissions on the store) print before the actual error.
fn job_failure_reason(stderr: &str) -> String {
    let is_reason = |line: &&str| !crate::logging::is_not_the_reason(line);
    let reason = stderr.lines().find(is_reason);
    let line = reason.or_else(|| stderr.lines().next()).unwrap_or("");
    line.chars().take(300).collect()
}

/// `GET /api/nodes/jobs/{id}`: where an action is, and its result when it has finished.
pub async fn job(
    State(state): State<AppState>,
    Extension(s): Extension<Session>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    require_admin(&s)?;
    let jobs = state.0.jobs.lock().unwrap_or_else(|e| e.into_inner());
    let j = jobs
        .get(&id)
        .ok_or_else(|| ApiError::not_found("no such job"))?;
    Ok(Json(j.json(&id)))
}

#[cfg(test)]
mod job_failure_reason_tests {
    use super::job_failure_reason;

    #[test]
    fn a_startup_warning_does_not_hide_the_error() {
        let stderr =
            "warning: the store can be read by other users\nerror: this node is not paired with us";
        assert_eq!(
            job_failure_reason(stderr),
            "error: this node is not paired with us"
        );
    }

    #[test]
    fn warnings_alone_are_still_reported() {
        assert_eq!(
            job_failure_reason("warning: only this"),
            "warning: only this"
        );
    }

    #[test]
    fn the_reason_is_capped() {
        assert_eq!(job_failure_reason(&"x".repeat(500)).len(), 300);
    }
}
