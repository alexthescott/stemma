//! Public share links (docs/decisions/2026-12-19-share-links.md). The owner's routes sit under
//! `/api/projects/{project}/shares` behind the session; the visitor's under `/s/{token}` have no
//! session, no cookie and no CSRF token, and can read only what the link names.

use super::error::{blocking, ApiError, ApiResult};
use super::files::{self, FileMeta};
use super::session::{self, ClientIp, Session};
use super::{auth, AppState};
use crate::model::Manifest;
use crate::repo::sharelinks::{NewShare, ShareLink, MAX_DAYS};
use crate::repo::Access;
use crate::server::api::find_entry;
use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use serde::Deserialize;
use serde_json::{json, Value};
use std::time::{Duration, Instant};

/// How long a correct password keeps a visitor's page working.
const UNLOCK_TTL: Duration = Duration::from_secs(3600);
const MAX_UNLOCKS: usize = 10_000;
const DEFAULT_REF: &str = "main";

// ---- the owner's side ----

fn link_json(l: &ShareLink) -> Value {
    json!({
        "id": l.id, "path": l.path, "expires_at": l.expires_at, "allow_download": l.allow_download,
        "created_by": l.created_by, "created_at": l.created_at, "version": l.snapshot.to_hex()[..8],
    })
}

/// Editors and owners see the project's live links, never a token (only its hash is kept).
pub async fn list(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
    Path(project): Path<String>,
) -> ApiResult<Json<Value>> {
    let (on, links, owner) = state
        .with_read(move |r| {
            let pid = r.require(&project, sess.who(), Access::Editor)?;
            let owner = r.access(pid, sess.who())? >= Access::Owner;
            Ok((r.share_links_on(pid)?, r.live_share_links(pid)?, owner))
        })
        .await?;
    Ok(Json(json!({
        "enabled": on, "is_owner": owner, "max_days": MAX_DAYS,
        "links": links.iter().map(link_json).collect::<Vec<_>>(),
    })))
}

#[derive(Deserialize)]
pub struct EnableBody {
    on: bool,
}

/// The owner's switch. Off by default; turning it off ends every link of the project at once.
pub async fn enable(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
    Path(project): Path<String>,
    Json(body): Json<EnableBody>,
) -> ApiResult<Json<Value>> {
    state
        .with_repo(move |r| {
            let pid = r.require(&project, sess.who(), Access::Owner)?;
            r.set_share_links(pid, body.on)
        })
        .await?;
    Ok(Json(json!({ "ok": true, "enabled": body.on })))
}

#[derive(Deserialize)]
pub struct CreateBody {
    /// One file of the version; absent for all of it.
    path: Option<String>,
    password: String,
    /// Required: there is no "never".
    days: u64,
    #[serde(default)]
    allow_download: bool,
}

/// The link's address is in this answer once and nowhere else.
pub async fn create(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
    Path(project): Path<String>,
    Json(body): Json<CreateBody>,
) -> ApiResult<Json<Value>> {
    auth::check_password_policy(&body.password).map_err(ApiError::bad_request)?;
    if body.days == 0 || body.days > MAX_DAYS {
        return Err(ApiError::bad_request(format!(
            "a link must last between 1 and {MAX_DAYS} days"
        )));
    }
    // Hashing is slow: only an editor of the project gets to ask for it.
    let (p, who) = (project.clone(), sess.who());
    state
        .with_repo(move |r| r.require(&p, who, Access::Editor).map(|_| ()))
        .await?;
    let password = body.password;
    let phc = blocking(move || auth::hash_password(&password))
        .await?
        .map_err(ApiError::internal)?;
    let token = session::generate_token();
    let token_hash = session::token_hash(&token);
    let (state2, project2, who) = (state.clone(), project.clone(), sess.who());
    let snap = state2
        .resolve_manifest(who, project2, DEFAULT_REF.to_owned())
        .await?;
    if let Some(path) = &body.path {
        find_entry(&snap.1, path)?;
    }
    let (path, allow, name) = (body.path, body.allow_download, sess.name.clone());
    let days = body.days;
    let id = state
        .with_repo(move |r| {
            let pid = r.require(&project, sess.who(), Access::Editor)?;
            let expires_at = r.now() + days * 86_400;
            r.create_share_link(
                pid,
                &NewShare {
                    token_hash: &token_hash,
                    path: path.as_deref(),
                    snapshot: snap.0,
                    password_hash: &phc,
                    expires_at,
                    allow_download: allow,
                    created_by: &name,
                },
            )
        })
        .await?;
    Ok(Json(json!({ "id": id, "url": format!("/s/{token}") })))
}

pub async fn revoke(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
    Path((project, id)): Path<(String, i64)>,
) -> ApiResult<Json<Value>> {
    state
        .with_repo(move |r| {
            let pid = r.require(&project, sess.who(), Access::Editor)?;
            r.revoke_share_link(pid, id)
        })
        .await?;
    Ok(Json(json!({ "ok": true })))
}

// ---- the visitor's side ----

/// The page itself is the same for every address, so it says nothing about whether a link exists.
const PAGE: &str = "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">\
<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\"><meta name=\"robots\" content=\"noindex\">\
<title>Stemma</title><link rel=\"stylesheet\" href=\"/style.css\"></head>\
<body class=\"share-page\"><main id=\"share\"></main><script type=\"module\" src=\"/linkpage.js\"></script></body></html>";

pub async fn page() -> Response {
    (
        [(header::CACHE_CONTROL, "no-store")],
        axum::response::Html(PAGE),
    )
        .into_response()
}

/// A wrong, expired, revoked or unknown token all answer the same.
fn refused() -> ApiError {
    ApiError::new(
        StatusCode::UNAUTHORIZED,
        "that link or password is not valid",
    )
}

async fn link_for(state: &AppState, token: &str) -> ApiResult<Option<ShareLink>> {
    let hash = session::token_hash(token);
    state.with_read(move |r| r.share_link_by_token(&hash)).await
}

#[derive(Deserialize)]
pub struct UnlockBody {
    password: String,
}

pub async fn unlock(
    State(state): State<AppState>,
    Extension(ip): Extension<ClientIp>,
    Path(token): Path<String>,
    Json(body): Json<UnlockBody>,
) -> ApiResult<Json<Value>> {
    // The address and the link both count, before the slow work, so a burst can't all pass. The
    // token text is attacker-chosen: only its hash takes part in the key.
    let keys = [
        format!("share-ip:{}", ip.0),
        format!("share:{}", &session::token_hash(&token)[..16]),
    ];
    state
        .limiter()
        .begin_attempt(&keys, Instant::now())
        .map_err(|wait| {
            ApiError::too_many(format!("too many attempts; try again in {wait}s"), wait)
        })?;
    let link = link_for(&state, &token).await?;
    let dummy = state.0.dummy_hash.clone();
    let phc = link
        .as_ref()
        .map_or_else(|| dummy.clone(), |l| l.password_hash.clone());
    let password = body.password;
    let ok = blocking(move || auth::verify_password_or_dummy(&password, &phc, &dummy)).await?;
    let Some(link) = link.filter(|_| ok) else {
        return Err(refused());
    };
    // A right password is not a guess: both counts forgive it, so only failures add up
    // (many addresses guessing one link's password still run into the limit).
    for k in &keys {
        state.limiter().forgive_latest(k);
    }
    let unlock = session::generate_token();
    let mut map = state
        .0
        .share_unlocks
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let now = Instant::now();
    if map.len() >= MAX_UNLOCKS {
        map.retain(|_, (_, until)| *until > now);
    }
    if map.len() >= MAX_UNLOCKS {
        return Err(ApiError::busy());
    }
    map.insert(session::token_hash(&unlock), (link.id, now + UNLOCK_TTL));
    Ok(Json(
        json!({ "unlock": unlock, "expires_in": UNLOCK_TTL.as_secs() }),
    ))
}

#[derive(Deserialize)]
pub struct Visit {
    u: Option<String>,
    path: Option<String>,
    download: Option<String>,
}

/// The link, if the token is live and `u` came from its password.
async fn opened(state: &AppState, token: &str, u: Option<&str>) -> ApiResult<ShareLink> {
    let link = link_for(state, token).await?.ok_or_else(refused)?;
    let unlocked = u.is_some_and(|u| {
        let mut map = state
            .0
            .share_unlocks
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        match map.get(&session::token_hash(u)) {
            Some((id, until)) if *id == link.id && *until > Instant::now() => true,
            Some((_, until)) if *until <= Instant::now() => {
                map.remove(&session::token_hash(u));
                false
            }
            _ => false,
        }
    });
    if unlocked {
        Ok(link)
    } else {
        Err(refused())
    }
}

/// What the link names and nothing else.
fn shared_files(link: &ShareLink, manifest: &Manifest) -> Vec<(String, u64, &'static str)> {
    manifest
        .entries()
        .iter()
        .filter(|e| link.path.as_ref().is_none_or(|p| *p == e.path))
        .map(|e| (e.path.clone(), e.size, files::classify(&e.path).1.as_str()))
        .collect()
}

pub async fn info(
    State(state): State<AppState>,
    Path(token): Path<String>,
    Query(q): Query<Visit>,
) -> ApiResult<Json<Value>> {
    let link = opened(&state, &token, q.u.as_deref()).await?;
    let manifest = state.snapshot_manifest(link.snapshot).await?;
    let files = shared_files(&link, &manifest);
    // A link to one file that a purge took out has ended.
    if link.path.is_some() && files.is_empty() {
        return Err(refused());
    }
    Ok(Json(json!({
        "allow_download": link.allow_download, "expires_at": link.expires_at,
        "files": files.iter()
            .map(|(p, s, k)| json!({ "path": p, "size": s, "kind": k })).collect::<Vec<_>>(),
    })))
}

pub async fn file(
    State(state): State<AppState>,
    Path(token): Path<String>,
    Query(q): Query<Visit>,
    headers: HeaderMap,
) -> ApiResult<Response> {
    let link = opened(&state, &token, q.u.as_deref()).await?;
    let wanted = q.path.ok_or_else(|| ApiError::bad_request("which file?"))?;
    let manifest = state.snapshot_manifest(link.snapshot).await?;
    let entry = find_entry(&manifest, &wanted)?;
    // The entry's own path is compared, so a differently spelled request can't step outside.
    if link.path.as_ref().is_some_and(|p| *p != entry.path) {
        return Err(ApiError::not_found("no such file in this link"));
    }
    let download = q.download.is_some();
    let (mime, kind, inline_ok) = files::classify(&entry.path);
    // What the page can't play or show could only be saved, whether or not `download` is there.
    let playable = matches!(kind, files::Kind::Audio | files::Kind::Image);
    if !link.allow_download && (download || !playable) {
        return Err(ApiError::forbidden("this link does not allow downloads"));
    }
    let disposition = if inline_ok && !download {
        files::Disposition::Inline
    } else {
        files::Disposition::Attachment
    };
    let source = files::chunk_source(&state, &entry.chunks, entry.size).await?;
    let meta = FileMeta {
        content_type: mime.to_owned(),
        disposition: files::content_disposition(disposition, &entry.path),
        etag: entry.file_hash.to_hex(),
    };
    let mut res = files::respond(&state, &headers, source, entry.size, &meta);
    // A revoked or expired link must stop working, so nothing is kept for later.
    res.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    Ok(res)
}
