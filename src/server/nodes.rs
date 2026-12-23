//! Nothing here runs by itself: each transfer is a button press, run as a separate `stemma peer`
//! process with the command line's checks. Reading is for admins; changing is for an admin at the
//! web page, not a token (a pairing is a trust decision).

use super::accounts::require_admin;
use super::error::{ApiError, ApiResult};
use super::handshake::{self, Purpose};
use super::session::Session;
use super::AppState;
use crate::client::now_secs as now;
use crate::identity::fingerprint;
use crate::locks::LockOrRecover;
use crate::repo::Peer;
use crate::server::error::blocking;
use crate::server::error::ok_reply;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::{Extension, Json};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;

const KEEP_JOBS: usize = 60;

#[derive(Clone, Debug)]
pub struct Job {
    peer: String,
    action: String,
    started: u64,
    state: JobState,
}

#[derive(Clone, Debug)]
enum JobState {
    Running,
    Done { result: Value, finished: u64 },
    Failed { error: String, finished: u64 },
}

pub type Jobs = std::sync::Mutex<HashMap<String, Job>>;

impl Job {
    fn running(&self) -> bool {
        matches!(self.state, JobState::Running)
    }

    /// `None` while it runs.
    fn finished(&self) -> Option<u64> {
        match self.state {
            JobState::Running => None,
            JobState::Done { finished, .. } | JobState::Failed { finished, .. } => Some(finished),
        }
    }

    /// `NodeJob` in `src/web/ts/model.d.ts`.
    fn json(&self, id: &str) -> Value {
        let (state, result, error) = match &self.state {
            JobState::Running => ("running", None, None),
            JobState::Done { result, .. } => ("done", Some(result), None),
            JobState::Failed { error, .. } => ("failed", None, Some(error)),
        };
        json!({
            "id": id, "peer": self.peer, "action": self.action, "state": state,
            "result": result, "error": error,
            "started": self.started, "finished": self.finished(),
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
        // Of the Ed25519 key: what both sides compared when they paired.
        "fingerprint": fingerprint(&r.wire_key(p)?),
        "post_quantum": r.peer_key(&p.pubkey, crate::identity::Alg::MlDsa87)?.is_some(),
        "url": p.url,
        "last_seen": p.last_seen,
        "signin_allowed": p.signin_allowed,
        "kind": p.kind.as_str(),
        // The admin's switch (null: the default for its kind) and what it comes to.
        "cloning": p.cloning,
        "cloning_allowed": p.cloning_allowed(),
        "may_read": listing(r.peer_projects(p.id)?),
        "may_push": listing(r.peer_push_projects(p.id)?),
        "activity": r.peer_activity(p.id)?.into_iter()
            .map(|(project, kind, at)| json!({ "project": project, "kind": kind, "at": at }))
            .collect::<Vec<_>>(),
    }))
}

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

pub async fn invite(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    let code = state
        .with_repo(crate::repo::Repo::create_peer_invite)
        .await?;
    Ok(Json(json!({
        "code": code,
        "expires_in_secs": crate::repo::INVITE_TTL_SECS,
        "fingerprint": fingerprint(&state.node().public_hex()),
        // Where the other node can reach this one, widest first; empty when only this computer can.
        "addresses": super::node_info::advertised(&state),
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
    /// Optional; without it only this side can start transfers.
    #[serde(default)]
    my_url: Option<String>,
}

pub async fn join(
    State(state): State<AppState>,
    Json(body): Json<JoinBody>,
) -> ApiResult<Json<Value>> {
    if body.code.trim().is_empty() || body.url.trim().is_empty() {
        return Err(ApiError::bad_request(
            "enter the node's address and its code",
        ));
    }
    let as_name = body.as_name.filter(|n| !n.trim().is_empty());
    let chosen = body.name.filter(|n| !n.trim().is_empty());
    let st = state.clone();
    let (url, code) = (body.url, body.code);
    // Without an address of ours the other node could never start a transfer; offer the widest
    // one this node answers at unless the page named one.
    let my_url = body
        .my_url
        .filter(|u| !u.trim().is_empty())
        .or_else(|| super::node_info::advertised(&state).into_iter().next());
    let peers = state.with_read(|r| r.peers_with_wire_keys()).await?;
    // The call to the other node is slow and must not hold the database.
    let name = chosen.clone();
    let joined = blocking(move || {
        use crate::peer::pairing::{check_name_free, check_not_replaced, join, CallMe};
        check_not_replaced(&peers, &url)?;
        if let Some(name) = &name {
            check_name_free(&peers, name, &url)?;
        }
        let call_me = as_name
            .as_deref()
            .map_or(CallMe::Like(st.node_name()), CallMe::Exactly);
        join(st.node(), &url, &code, call_me, my_url.as_deref())
    })
    .await?
    .map_err(ApiError::bad_request)?;
    let local = chosen.unwrap_or_else(|| crate::repo::fit_peer_name(&joined.name));
    let (pubkey, url) = (joined.pubkey.clone(), joined.url.clone());
    let name = state
        .with_repo(move |r| {
            let local = r.free_peer_name(&local, &pubkey)?;
            Ok(r.add_peer(&local, &pubkey, Some(&url))?.name)
        })
        .await?;
    // Pin each other's ML-DSA keys now, while the pairing is fresh.
    let (st, to, url) = (state.clone(), joined.pubkey.clone(), joined.url.clone());
    match blocking(move || crate::peer::bind::exchange(st.node(), &url, &to)).await? {
        Ok(Some(b)) => {
            state.with_repo(move |r| r.accept_binding(&b)).await?;
        }
        Ok(None) => log_info!(
            "peer",
            "{name} is older than ML-DSA; keys bind once it updates"
        ),
        Err(e) => log_warn!("peer", "could not bind keys with {name} yet: {e}"),
    }
    let peer = state
        .with_read(move |r| {
            let p = r.peer_by_name(&name)?;
            list_peer(r, &p)
        })
        .await?;
    Ok(Json(json!({ "peer": peer })))
}

/// Copies already received stay.
pub async fn remove(
    State(state): State<AppState>,
    Path(peer): Path<String>,
) -> ApiResult<Json<Value>> {
    let gone = state.with_repo(move |r| r.remove_peer(&peer)).await?;
    let st = state.clone();
    tokio::task::spawn_blocking(move || match crate::peer::unpair::tell(st.node(), &gone) {
        Ok(true) => log_info!("peer", "told {} it was unpaired", gone.name),
        Ok(false) => {}
        Err(e) => log_warn!("peer", "could not tell {} it was unpaired: {e}", gone.name),
    });
    ok_reply()
}

#[derive(Deserialize)]
pub struct AddressBody {
    url: Option<String>,
}

/// Pairing itself, the keys, is untouched.
pub async fn set_address(
    State(state): State<AppState>,
    Path(peer): Path<String>,
    Json(body): Json<AddressBody>,
) -> ApiResult<Json<Value>> {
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
pub struct SigninBody {
    allowed: bool,
}

/// Stopping signs out everyone it signed in.
pub async fn set_signin(
    State(state): State<AppState>,
    Path(peer): Path<String>,
    Json(body): Json<SigninBody>,
) -> ApiResult<Json<Value>> {
    let out = state
        .with_repo(move |r| {
            r.set_peer_signin(&peer, body.allowed)?;
            let p = r.peer_by_name(&peer)?;
            list_peer(r, &p)
        })
        .await?;
    Ok(Json(json!({ "peer": out })))
}

#[derive(Deserialize)]
pub struct KindBody {
    kind: String,
}

/// Only towards a different person's node; the other way takes `/same-account/start`. Nothing is
/// removed.
pub async fn set_kind(
    State(state): State<AppState>,
    Path(peer): Path<String>,
    Json(body): Json<KindBody>,
) -> ApiResult<Json<Value>> {
    if body.kind != "other" {
        return Err(ApiError::bad_request(
            "a pairing becomes \"same account\" only by signing in through your home node",
        ));
    }
    let peer_name = peer.clone();
    let (out, them) = state
        .with_repo(move |r| {
            r.set_peer_kind(&peer, crate::repo::PeerKind::Other)?;
            let p = r.peer_by_name(&peer)?;
            Ok((list_peer(r, &p)?, p))
        })
        .await?;
    // Best effort: if the other node is off it learns the next time one of us changes this.
    let told = match them.url.clone() {
        Some(url) => {
            let state2 = state.clone();
            blocking(move || {
                crate::peer::same_account::set_other(state2.node(), &url, &them.pubkey)
            })
            .await?
            .map_err(|e| {
                log_info!(
                    "peer",
                    "could not tell {peer_name} the pairing is no longer the same person's: {e}"
                )
            })
            .is_ok()
        }
        None => false,
    };
    Ok(Json(json!({ "peer": out, "told": told })))
}

#[derive(Deserialize)]
pub struct SameAccountFinishBody {
    assertion: String,
}

/// Answers the home node's page to send the browser to, with a signed request; the home node must
/// be reachable from this browser.
pub async fn same_account_start(
    State(state): State<AppState>,
    Extension(s): Extension<Session>,
    headers: axum::http::HeaderMap,
    Path(peer): Path<String>,
) -> ApiResult<Json<Value>> {
    let Some(back) = handshake::back_address(&headers) else {
        return Err(ApiError::forbidden("start from this node's own page"));
    };
    let (p, home_key) = state
        .with_read(move |r| {
            let p = r.peer_by_name(&peer)?;
            let key = r.wire_key(&p)?;
            Ok((p, key))
        })
        .await?;
    let Some(url) = p.url.clone() else {
        return Err(ApiError::bad_request(
            "this node has no address on record for that node, so your browser can't be sent there to sign in; set its address first",
        ));
    };
    let started = handshake::begin(
        &state,
        &headers,
        &back,
        (&home_key, &url),
        Purpose::SameAccount,
        Some(s.user_id),
    )?;
    log_info!(
        "signin",
        "{} started pairing {} as their own node",
        s.name,
        p.name
    );
    Ok(Json(
        json!({ "go": started.go, "node": p.name, "url": url }),
    ))
}

/// Checks the signed agreement and has the home node confirm it before marking the pairing as one
/// person's. Also lets the home node sign its person in here, as a member with no projects (never
/// an admin).
pub async fn same_account_finish(
    State(state): State<AppState>,
    Extension(s): Extension<Session>,
    Path(peer): Path<String>,
    Json(body): Json<SameAccountFinishBody>,
) -> ApiResult<Json<Value>> {
    let a = handshake::open(&state, &body.assertion, Purpose::SameAccount)?;
    let (p, home_key, ok) = state
        .with_read({
            let (peer, a) = (peer.clone(), a.clone());
            move |r| {
                let p = r.peer_by_name(&peer)?;
                let key = r.wire_key(&p)?;
                let ok = handshake::pq_ok(r, &p, &a)?;
                Ok((p, key, ok))
            }
        })
        .await?;
    if !ok || *a.home != *home_key {
        return Err(ApiError::bad_request(
            "that answer was not signed by the node it names",
        ));
    }
    handshake::claim(&state, &a, Purpose::SameAccount, Some(s.user_id))?;
    let Some(url) = p.url.clone() else {
        return Err(ApiError::bad_request(
            "this node has no address on record for that node",
        ));
    };
    let (key_state, text, peer_key) = (state.clone(), body.assertion, p.pubkey.clone());
    blocking(move || crate::peer::same_account::confirm(key_state.node(), &url, &peer_key, &text))
        .await?
        .map_err(|e| {
            ApiError::new(
                StatusCode::BAD_GATEWAY,
                format!("{} did not accept it: {e}", p.name),
            )
        })?;
    let (home, user, name, pname) = (home_key, a.user, a.name, p.name.clone());
    let out = state
        .with_repo(move |r| {
            r.set_peer_kind(&pname, crate::repo::PeerKind::Same)?;
            r.set_peer_signin(&pname, true)?;
            let (_, person) = r.linked_user(&home, user, &name, &pname)?;
            let p = r.peer_by_name(&pname)?;
            Ok((list_peer(r, &p)?, person))
        })
        .await?;
    log_info!("signin", "{} is now paired as {}'s own node", p.name, out.1);
    Ok(Json(json!({ "peer": out.0, "person": out.1 })))
}

#[derive(Deserialize)]
pub struct CloningBody {
    /// `true` on, `false` off, null: the default for the pairing's kind (on for the same person's
    /// nodes, off for two people's). Only `false` works from another device.
    allowed: Option<bool>,
}

/// Off keeps what was already given; it only stops new grants and the listing.
pub async fn set_cloning(
    State(state): State<AppState>,
    Path(peer): Path<String>,
    Json(body): Json<CloningBody>,
) -> ApiResult<Json<Value>> {
    let out = state
        .with_repo(move |r| {
            r.set_peer_cloning(&peer, body.allowed)?;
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

pub async fn set_grants(
    State(state): State<AppState>,
    Path(peer): Path<String>,
    Json(body): Json<GrantBody>,
) -> ApiResult<Json<Value>> {
    let peer_json = state
        .with_repo(move |r| {
            if body.read == Some(true) && !r.cloning_allowed(&peer)? {
                return Err(crate::repo::RepoError::Invalid(format!(
                    "cloning is off for {peer}; turn it on for this node first"
                )));
            }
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
    let reply = blocking(move || -> Result<Value, String> {
        let server = crate::net::host::parse_server_url(&url).map_err(|e| e.to_string())?;
        crate::net::host::check_transport(&server).map_err(|e| e.to_string())?;
        // The Nodes page waits on this: an offline node is reported in seconds, not after 15.
        let http = crate::net::http::Http::quick(&server, None);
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
        r.into_body()
    })
    .await?;
    Ok(Json(match reply {
        Ok(b) => json!({
            "reachable": true,
            "name": b["name"],
            "may_fetch": b["projects"],
            "may_push": b["push"],
        }),
        Err(e) => {
            log_warn!("nodes", "{} did not answer a check: {e}", p.name);
            json!({ "reachable": false, "error": e })
        }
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

/// The command a job runs, after `stemma --data-dir <store>`. Every name is checked here, before
/// it can reach the command line.
fn job_args(
    action: &str,
    peer: &str,
    project: Option<&str>,
    lines: &[String],
) -> Result<Vec<String>, ApiError> {
    if project.is_some_and(|p| !arg_ok(p)) {
        return Err(ApiError::bad_request("unusable project name"));
    }
    if lines.iter().any(|l| !arg_ok(l)) {
        return Err(ApiError::bad_request("unusable line name"));
    }
    let mut args: Vec<String> = vec!["peer".into()];
    match action {
        "check" | "fetch" => {
            args.push(if action == "check" { "check" } else { "pull" }.into());
            args.push(peer.into());
            args.extend(project.map(String::from));
        }
        "push" | "push-preview" => {
            let project =
                project.ok_or_else(|| ApiError::bad_request("choose the project to push"))?;
            args.extend(["push".into(), peer.into(), project.into()]);
            for l in lines {
                args.push("--line".into());
                args.push(l.clone());
            }
            if action == "push-preview" {
                args.push("--dry-run".into());
            }
        }
        _ => return Err(ApiError::bad_request("unknown action")),
    }
    args.push("--json".into());
    if !arg_ok(peer) {
        return Err(ApiError::bad_request("unusable node name"));
    }
    Ok(args)
}

/// Drops the oldest finished jobs. One transfer with a node at a time.
fn register_job(state: &AppState, peer: &str, action: &str) -> ApiResult<String> {
    let id = super::session::generate_token()[..16].to_owned();
    let mut jobs = state.0.jobs.lock_or_recover();
    if jobs.values().any(|j| j.peer == peer && j.running()) {
        return Err(ApiError::conflict(format!(
            "another transfer with {peer} is still running"
        )));
    }
    if jobs.len() >= KEEP_JOBS {
        let mut done: Vec<_> = jobs
            .iter()
            .filter_map(|(k, j)| Some((j.finished()?, k.clone())))
            .collect();
        done.sort();
        for (_, k) in done.into_iter().take(KEEP_JOBS / 2) {
            jobs.remove(&k);
        }
    }
    jobs.insert(
        id.clone(),
        Job {
            peer: peer.to_owned(),
            action: action.to_owned(),
            started: now(),
            state: JobState::Running,
        },
    );
    Ok(id)
}

/// What a finished job printed: its result is the last line that is JSON.
fn last_json_line(stdout: &str) -> Option<Value> {
    stdout
        .lines()
        .rev()
        .find_map(|l| serde_json::from_str::<Value>(l.trim()).ok())
}

/// Runs this binary as a separate process, so a slow transfer never stalls the web server.
fn run_job_process(
    root: &std::path::Path,
    args: &[String],
    progress: &std::path::Path,
) -> Result<Value, String> {
    let out = std::env::current_exe().and_then(|exe| {
        std::process::Command::new(exe)
            .arg("--data-dir")
            .arg(root)
            .args(args)
            .env(crate::peer::arriving::PROGRESS_ENV, progress)
            .stdin(std::process::Stdio::null())
            .output()
    });
    match out {
        Ok(o) if o.status.success() => last_json_line(&String::from_utf8_lossy(&o.stdout))
            .ok_or_else(|| "the transfer finished but gave no result".to_owned()),
        Ok(o) => {
            let full = String::from_utf8_lossy(&o.stderr).trim().to_owned();
            Err(job_failure_reason(&full))
        }
        Err(e) => Err(e.to_string()),
    }
}

#[derive(serde::Deserialize)]
pub(super) struct KeyExportBody {
    passphrase: String,
}

/// `POST /api/nodes/key-export`: this node's identity key locked with the person's passphrase
/// (docs/crypto.md, "Exporting the node key"), for the page to save as a file kept away from the
/// store's drive. A machine route: an admin at this computer who confirmed with a passkey.
pub(super) async fn export_key(
    State(state): State<AppState>,
    Extension(s): Extension<Session>,
    Json(body): Json<KeyExportBody>,
) -> ApiResult<Json<Value>> {
    let root = state.data_root().to_path_buf();
    let text = blocking(move || crate::identity::export::export(&root, &body.passphrase))
        .await?
        .map_err(|e| ApiError::bad_request(e.to_string()))?;
    log_info!(
        "security",
        "{} exported the node key from the web page",
        s.name
    );
    Ok(Json(json!({ "name": "stemma-node-key.txt", "file": text })))
}

#[cfg(test)]
pub(super) fn register_test_job(state: &AppState, peer: &str, action: &str) -> String {
    register_job(state, peer, action).unwrap_or_default()
}

#[cfg(test)]
pub(super) fn finish_test_job(state: &AppState, id: &str) {
    finish_job(state, id, Ok(Value::Null));
}

fn finish_job(state: &AppState, id: &str, outcome: Result<Value, String>) {
    let mut jobs = state.0.jobs.lock_or_recover();
    if let Some(j) = jobs.get_mut(id) {
        let finished = now();
        j.state = match outcome {
            Ok(result) => JobState::Done { result, finished },
            Err(error) => JobState::Failed { error, finished },
        };
    }
    drop(jobs);
    state.0.events.announce(super::events::Kind::Job);
}

/// Where a running job's progress is kept (in the store's scratch folder; gone when it ends).
fn progress_path(state: &AppState, id: &str) -> std::path::PathBuf {
    state
        .0
        .data_root
        .join("tmp")
        .join(format!("job-{id}.progress"))
}

/// For the projects page. Admin only: it is the admin's fetch.
pub async fn arriving(
    State(state): State<AppState>,
    Extension(s): Extension<Session>,
) -> ApiResult<Json<Value>> {
    require_admin(&s)?;
    let running: Vec<(String, String)> = state
        .0
        .jobs
        .lock_or_recover()
        .iter()
        .filter(|(_, j)| j.running() && j.action == "fetch")
        .map(|(id, j)| (id.clone(), j.peer.clone()))
        .collect();
    let paths: Vec<(String, std::path::PathBuf)> = running
        .into_iter()
        .map(|(id, peer)| (peer, progress_path(&state, &id)))
        .collect();
    let rows = blocking(move || {
        let mut rows = Vec::new();
        for (peer, path) in paths {
            let Some(a) = crate::peer::arriving::read(&path) else {
                continue;
            };
            if let Some(c) = a.current {
                rows.push(json!({
                    "name": c.name, "peer": peer, "state": "receiving",
                    "done": c.done, "total": c.total,
                }));
            }
            for name in a.waiting {
                rows.push(json!({ "name": name, "peer": peer, "state": "waiting" }));
            }
        }
        rows
    })
    .await?;
    Ok(Json(json!({ "arriving": rows })))
}

pub async fn start_job(
    State(state): State<AppState>,
    Path(peer): Path<String>,
    Json(body): Json<JobBody>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let project = body.project.as_deref().filter(|p| !p.is_empty());
    let args = job_args(&body.action, &peer, project, &body.lines)?;
    let name = peer.clone();
    state
        .with_repo(move |r| r.peer_by_name(&name).map(|_| ()))
        .await?;

    let id = register_job(&state, &peer, &body.action)?;
    let (st, job_id) = (state.clone(), id.clone());
    tokio::task::spawn_blocking(move || {
        let _ = run_job(&st, &job_id, &format!("{} with {peer}", body.action), &args);
    });
    Ok((StatusCode::ACCEPTED, Json(json!({ "id": id }))))
}

/// Runs a registered job to its end and records how it went. Blocks: call it off the async threads.
fn run_job(state: &AppState, id: &str, what: &str, args: &[String]) -> Result<Value, String> {
    log_info!("nodes", "node job {id} ({what}) started");
    let progress = progress_path(state, id);
    let began = std::time::Instant::now();
    let outcome = run_job_process(&state.0.data_root, args, &progress);
    let _ = std::fs::remove_file(&progress);
    let took = began.elapsed().as_secs_f32();
    match &outcome {
        Err(e) => log_warn!(
            "nodes",
            "node job {id} ({what}) failed after {took:.1}s: {e}"
        ),
        Ok(_) => log_info!("nodes", "node job {id} ({what}) finished in {took:.1}s"),
    }
    for note in outcome.iter().flat_map(skipped_notes) {
        log_warn!("nodes", "node job {id} ({what}): {note}");
    }
    finish_job(state, id, outcome.clone());
    outcome
}

/// What a pull left out while still succeeding (`pull_report_json`), one sentence each.
pub(super) fn skipped_notes(result: &Value) -> Vec<String> {
    let mut out = Vec::new();
    for p in result["projects"].as_array().into_iter().flatten() {
        let project = p["project"].as_str().unwrap_or_default();
        for (key, what) in [
            ("access_skipped", "who may use it was not brought in step"),
            ("meta_skipped", "labels and notes were not synced"),
            ("picture_skipped", "its picture was not synced"),
        ] {
            if let Some(why) = p[key].as_str() {
                out.push(format!("{project}: {what} this time: {why}"));
            }
        }
    }
    out
}

/// Fetches everything `peer` shares, as the node page's fetch does: listed with the other jobs, and
/// refused while another transfer with that node runs. Blocks.
pub(super) fn fetch_from(state: &AppState, peer: &str) -> Result<Value, String> {
    let args = job_args("fetch", peer, None, &[]).map_err(|e| e.message)?;
    let id = register_job(state, peer, "fetch").map_err(|e| e.message)?;
    run_job(state, &id, &format!("fetch with {peer}"), &args)
}

/// The one line worth showing from a failed job's stderr: the first that is not a warning, since
/// startup warnings (such as loose permissions on the store) print before the actual error.
fn job_failure_reason(stderr: &str) -> String {
    let is_reason = |line: &&str| !crate::logging::is_not_the_reason(line);
    let reason = stderr.lines().find(is_reason);
    let line = reason.or_else(|| stderr.lines().next()).unwrap_or("");
    line.chars().take(300).collect()
}

pub async fn job(
    State(state): State<AppState>,
    Extension(s): Extension<Session>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    require_admin(&s)?;
    let jobs = state.0.jobs.lock_or_recover();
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

#[cfg(test)]
mod job_args_tests {
    use super::{fetch_from, finish_job, job_args, last_json_line, register_job, skipped_notes};
    use crate::locks::LockOrRecover;
    use serde_json::{json, Value};

    /// The page reads every one of these keys (`NodeJob` in `src/web/ts/model.d.ts`).
    #[test]
    fn a_job_reads_the_same_while_it_runs_when_done_and_when_failed() {
        let e = crate::server::tests::env();
        let ended = |peer: &str, outcome: Option<Result<Value, String>>| {
            let id = register_job(&e.state, peer, "fetch").unwrap();
            if let Some(outcome) = outcome {
                finish_job(&e.state, &id, outcome);
            }
            let got = e.state.0.jobs.lock_or_recover()[&id].json(&id);
            let (started, finished) = (got["started"].clone(), got["finished"].clone());
            assert!(started.is_u64(), "{got}");
            (got, id, started, finished)
        };

        let (got, id, started, _) = ended("ann", None);
        let want = json!({
            "id": id, "peer": "ann", "action": "fetch", "state": "running",
            "result": null, "error": null, "started": started, "finished": null,
        });
        assert_eq!(got, want);

        let (got, id, started, finished) = ended("bob", Some(Ok(json!({ "projects": [] }))));
        assert!(finished.is_u64(), "{got}");
        let want = json!({
            "id": id, "peer": "bob", "action": "fetch", "state": "done",
            "result": { "projects": [] }, "error": null, "started": started, "finished": finished,
        });
        assert_eq!(got, want);

        let (got, id, started, finished) = ended("cee", Some(Err("no route".to_owned())));
        assert!(finished.is_u64(), "{got}");
        let want = json!({
            "id": id, "peer": "cee", "action": "fetch", "state": "failed",
            "result": null, "error": "no route", "started": started, "finished": finished,
        });
        assert_eq!(got, want);
    }

    /// "Sync now" goes through the same list as the nodes page, so the two never pull at once.
    #[tokio::test]
    async fn sync_now_is_refused_while_another_transfer_with_that_node_runs() {
        let e = crate::server::tests::env();
        let id = register_job(&e.state, "alice", "pull").unwrap();
        let state = e.state.clone();
        let refused = tokio::task::spawn_blocking(move || fetch_from(&state, "alice"))
            .await
            .unwrap();
        assert_eq!(
            refused.unwrap_err(),
            "another transfer with alice is still running"
        );
        finish_job(&e.state, &id, Ok(Value::Null));
        assert!(register_job(&e.state, "alice", "fetch").is_ok());
    }

    #[test]
    fn a_pull_that_left_something_out_says_what() {
        let r = serde_json::json!({ "projects": [
            { "project": "ep", "access_skipped": null, "meta_skipped": "bad note" },
            { "project": "lp", "picture_skipped": null },
        ]});
        assert_eq!(
            skipped_notes(&r),
            ["ep: labels and notes were not synced this time: bad note"]
        );
        assert_eq!(skipped_notes(&serde_json::Value::Null).len(), 0);
    }

    fn args(action: &str, project: Option<&str>, lines: &[&str]) -> Result<Vec<String>, String> {
        let lines: Vec<String> = lines.iter().map(std::string::ToString::to_string).collect();
        job_args(action, "mini", project, &lines).map_err(|e| e.message)
    }

    #[test]
    fn check_and_fetch_become_peer_check_and_pull() {
        assert_eq!(
            args("check", None, &[]).unwrap(),
            ["peer", "check", "mini", "--json"]
        );
        assert_eq!(
            args("fetch", Some("Night Drive"), &[]).unwrap(),
            ["peer", "pull", "mini", "Night Drive", "--json"]
        );
    }

    #[test]
    fn a_push_needs_its_project_and_names_each_line() {
        assert_eq!(
            args("push", None, &[]).unwrap_err(),
            "choose the project to push"
        );
        assert_eq!(
            args("push", Some("Song"), &["mine", "alt"]).unwrap(),
            ["peer", "push", "mini", "Song", "--line", "mine", "--line", "alt", "--json"]
        );
    }

    #[test]
    fn a_push_preview_changes_nothing() {
        let a = args("push-preview", Some("Song"), &[]).unwrap();
        assert!(a.contains(&"--dry-run".to_string()));
    }

    #[test]
    fn a_name_cannot_pass_for_an_option() {
        assert_eq!(
            args("fetch", Some("--data-dir"), &[]).unwrap_err(),
            "unusable project name"
        );
        assert_eq!(
            args("push", Some("Song"), &["-x"]).unwrap_err(),
            "unusable line name"
        );
        assert_eq!(
            job_args("check", "-mini", None, &[]).unwrap_err().message,
            "unusable node name"
        );
    }

    #[test]
    fn an_unknown_action_is_refused() {
        assert_eq!(args("delete", None, &[]).unwrap_err(), "unknown action");
    }

    #[test]
    fn the_result_is_the_last_line_that_is_json() {
        let out = "starting\n{\"a\":1}\nfinished\n{\"b\":2}\nbye\n";
        assert_eq!(last_json_line(out).unwrap()["b"], 2);
        assert!(last_json_line("nothing to see").is_none());
    }
}
