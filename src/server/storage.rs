//! Storage numbers for the web UI, and the check that keeps new data inside the limit.
//!
//! Measuring a 1 TB drive takes a while, so the numbers are cached: the full per-project report
//! for two minutes, and the single "bytes in use" figure the limit check needs for one minute plus
//! whatever has been accepted since. The limit is read from `config.toml` at each refresh, so
//! `stemma storage --limit` takes effect on a running server without a restart.

use super::accounts::require_admin_browser;
use super::error::{ApiError, ApiResult};
use super::session::Session;
use super::AppState;
use crate::repo::storage::{self, Capacity, StorageReport};
use crate::repo::{DataDir, Role};
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::{Extension, Json};
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const USED_TTL: Duration = Duration::from_secs(60);
const REPORT_TTL: Duration = Duration::from_secs(120);

#[derive(Default)]
struct Cached {
    used: Option<(Instant, u64)>,
    /// Bytes accepted since `used` was measured (counted from what callers announce, so it can
    /// overstate when a chunk turns out to be one we already had; the next measurement corrects it).
    added: u64,
    limit: Option<Option<u64>>,
    limit_read: Option<Instant>,
    report: Option<(Instant, Arc<StorageReport>)>,
}

#[derive(Default)]
pub struct Meter(Mutex<Cached>);

impl Meter {
    fn lock(&self) -> std::sync::MutexGuard<'_, Cached> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// The limit as `config.toml` says now. A store whose config can't be read has no limit rather
/// than a made-up one.
fn read_limit(root: &std::path::Path) -> Option<u64> {
    DataDir::open(root)
        .ok()
        .and_then(|d| d.config.storage_limit_bytes)
}

impl AppState {
    /// Current capacity: bytes in use (cached), the limit, and the drive's free space.
    pub(super) async fn capacity(&self) -> ApiResult<Capacity> {
        let (stale, limit_stale) = {
            let m = self.0.storage.lock();
            (
                m.used.is_none_or(|(at, _)| at.elapsed() > USED_TTL),
                m.limit_read.is_none_or(|at| at.elapsed() > USED_TTL),
            )
        };
        let root = self.0.data_root.clone();
        if stale {
            let blobs = self.0.blobs.clone();
            let used = tokio::task::spawn_blocking(move || storage::used_bytes(blobs.as_ref()))
                .await
                .map_err(ApiError::internal)?
                .map_err(ApiError::from)?;
            let mut m = self.0.storage.lock();
            m.used = Some((Instant::now(), used));
            m.added = 0;
        }
        if limit_stale {
            let r = root.clone();
            let limit = tokio::task::spawn_blocking(move || read_limit(&r))
                .await
                .map_err(ApiError::internal)?;
            let mut m = self.0.storage.lock();
            m.limit = Some(limit);
            m.limit_read = Some(Instant::now());
        }
        let free = tokio::task::spawn_blocking(move || crate::platform::disk_space(&root))
            .await
            .map_err(ApiError::internal)?;
        let m = self.0.storage.lock();
        Ok(Capacity {
            used: m.used.map_or(0, |(_, u)| u).saturating_add(m.added),
            limit: m.limit.flatten(),
            drive_free: free.map(|d| d.free),
        })
    }

    /// Refuses (507) before anything is written when `incoming` more bytes would pass the limit
    /// or the drive's free-space floor; otherwise counts them as taken.
    pub(super) async fn reserve_room(&self, incoming: u64) -> ApiResult<()> {
        let cap = self.capacity().await?;
        cap.check(incoming)
            .map_err(|msg| ApiError::new(StatusCode::INSUFFICIENT_STORAGE, msg))?;
        let mut m = self.0.storage.lock();
        m.added = m.added.saturating_add(incoming);
        Ok(())
    }

    /// Hands back room that was reserved but not used (a transfer that failed or was a duplicate).
    pub(super) fn release_room(&self, unused: u64) {
        let mut m = self.0.storage.lock();
        m.added = m.added.saturating_sub(unused);
    }

    /// The per-project report, from the cache unless `refresh`.
    pub(super) async fn storage_report(&self, refresh: bool) -> ApiResult<Arc<StorageReport>> {
        if !refresh {
            if let Some((at, r)) = &self.0.storage.lock().report {
                if at.elapsed() < REPORT_TTL {
                    return Ok(r.clone());
                }
            }
        }
        let inputs = self.with_read(|r| r.storage_inputs()).await?;
        let blobs = self.0.blobs.clone();
        let report = tokio::task::spawn_blocking(move || storage::compute(&inputs, blobs.as_ref()))
            .await
            .map_err(ApiError::internal)?
            .map_err(ApiError::from)?;
        let report = Arc::new(report);
        let mut m = self.0.storage.lock();
        m.report = Some((Instant::now(), report.clone()));
        // The scan just measured everything, so it also refreshes the in-use figure.
        m.used = Some((Instant::now(), report.bytes));
        m.added = 0;
        Ok(report)
    }
}

#[derive(Deserialize)]
pub struct StorageQuery {
    #[serde(default)]
    refresh: bool,
}

/// `GET /api/storage`. Admins get the whole store and the drive; everyone else only the projects
/// they can see (sizes of projects you can't see are not revealed).
pub async fn get(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
    Query(q): Query<StorageQuery>,
) -> ApiResult<Json<Value>> {
    let report = state
        .storage_report(q.refresh && sess.role == Role::Admin)
        .await?;
    let visible: std::collections::HashSet<String> = state
        .with_repo({
            let sess = sess.clone();
            move |r| {
                Ok(r.projects_for(sess.user_id, sess.role)?
                    .into_iter()
                    .map(|(p, _)| p.name)
                    .collect())
            }
        })
        .await?;
    let mut projects: Vec<_> = report
        .projects
        .iter()
        .filter(|p| visible.contains(&p.name))
        .cloned()
        .collect();
    projects.sort_by(|a, b| b.total_bytes.cmp(&a.total_bytes).then(a.name.cmp(&b.name)));
    if sess.role != Role::Admin {
        return Ok(Json(json!({ "projects": projects })));
    }
    let cap = state.capacity().await?;
    let drive = crate::platform::disk_space(&state.0.data_root);
    Ok(Json(json!({
        "projects": projects,
        "store": {
            "bytes": report.bytes,
            "objects": report.objects,
            "unreferenced_bytes": report.unreferenced_bytes,
            "limit_bytes": cap.limit,
            "room_bytes": cap.room(),
            "drive_total_bytes": drive.map(|d| d.total),
            "drive_free_bytes": drive.map(|d| d.free),
            "free_floor_bytes": storage::FREE_FLOOR_BYTES,
        },
    })))
}

/// `GET /api/storage/previews`: what the preview cache holds, by kind. Admin only. The cache is
/// derived data (thumbnails, waveforms, playback copies), always rebuilt from the stored files.
pub async fn previews(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
) -> ApiResult<Json<Value>> {
    super::accounts::require_admin(&sess)?;
    let dir = state.0.previews_dir.clone();
    let kinds = tokio::task::spawn_blocking(move || crate::preview::prune::summarize(&dir))
        .await
        .map_err(ApiError::internal)?;
    let files: usize = kinds.iter().map(|k| k.files).sum();
    let bytes: u64 = kinds.iter().map(|k| k.bytes).sum();
    // Every kind, so one that is off (or empty) can be switched back on; biggest first.
    let mut rows: Vec<Value> = crate::preview::KINDS
        .iter()
        .map(|kind| {
            let t = kinds.iter().find(|k| k.kind == *kind);
            json!({
                "kind": kind,
                "files": t.map_or(0, |k| k.files),
                "bytes": t.map_or(0, |k| k.bytes),
                "enabled": state.previews().allows(kind),
            })
        })
        .collect();
    rows.sort_by_key(|r| std::cmp::Reverse(r["bytes"].as_u64()));
    Ok(Json(json!({
        "files": files,
        "bytes": bytes,
        "kinds": rows,
        "building": state.previews().inflight_len(),
        "prebuild": state.0.opts.prebuild_previews,
        "enabled": state.previews().enabled(),
    })))
}

#[derive(Deserialize)]
pub struct PreviewSettingsBody {
    /// The cache as a whole.
    enabled: Option<bool>,
    /// Kinds to switch on (`true`) or off (`false`); kinds not named stay as they are.
    #[serde(default)]
    kinds: std::collections::BTreeMap<String, bool>,
}

/// `POST /api/storage/previews/settings`: the global switch and the per-kind switches. Saved in
/// `config.toml`, applied at once. Switching off makes nothing new and builds nothing ahead; it
/// never deletes what is cached (that is "clear").
pub async fn set_preview_settings(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
    Json(body): Json<PreviewSettingsBody>,
) -> ApiResult<Json<Value>> {
    require_admin_browser(&sess)?;
    if body
        .kinds
        .keys()
        .any(|k| !crate::preview::KINDS.contains(&k.as_str()))
    {
        return Err(ApiError::bad_request("unknown kind of preview"));
    }
    let root = state.0.data_root.clone();
    let (enabled, off) = tokio::task::spawn_blocking(move || {
        let mut dd = DataDir::open(&root).map_err(|e| e.to_string())?;
        let enabled = body.enabled.unwrap_or(dd.config.previews_enabled);
        let mut off: std::collections::BTreeSet<String> =
            dd.config.previews_off.iter().cloned().collect();
        for (kind, on) in body.kinds {
            if on {
                off.remove(&kind);
            } else {
                off.insert(kind);
            }
        }
        let off: Vec<String> = off.into_iter().collect();
        dd.set_previews(enabled, off.clone())
            .map_err(|e| e.to_string())?;
        Ok::<_, String>((enabled, off))
    })
    .await
    .map_err(ApiError::internal)?
    .map_err(ApiError::internal)?;
    state.previews().set_policy(enabled, &off);
    Ok(Json(json!({ "enabled": enabled, "off": off })))
}

#[derive(Deserialize)]
pub struct ClearBody {
    /// One kind of preview, or all of them when absent.
    kind: Option<String>,
}

/// `POST /api/storage/previews/clear`: deletes derived previews only (never chunks, manifests or
/// snapshots) and forgets their records, failed ones too, so they are built again when wanted.
pub async fn clear_previews(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
    Json(body): Json<ClearBody>,
) -> ApiResult<Json<Value>> {
    require_admin_browser(&sess)?;
    if let Some(k) = &body.kind {
        if !crate::preview::KINDS.contains(&k.as_str()) {
            return Err(ApiError::bad_request("unknown kind of preview"));
        }
    }
    let dir = state.0.previews_dir.clone();
    let kind = body.kind.clone();
    // Files first, without the writer lock; then the records.
    let (files, bytes) = tokio::task::spawn_blocking(move || {
        crate::preview::prune::clear_files(&dir, kind.as_deref())
    })
    .await
    .map_err(ApiError::internal)?
    .map_err(ApiError::internal)?;
    let kind = body.kind;
    state
        .with_repo(move |r| r.previews_clear(kind.as_deref()))
        .await?;
    state.previews().note_cleared();
    Ok(Json(json!({ "files": files, "bytes": bytes })))
}

#[derive(Deserialize)]
pub struct LimitBody {
    /// Bytes, or `null` to remove the limit.
    limit_bytes: Option<u64>,
}

/// `POST /api/storage/limit`: an admin at the web page sets or clears the limit. It never removes
/// data; it only decides what new data is accepted.
pub async fn set_limit(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
    Json(body): Json<LimitBody>,
) -> ApiResult<Json<Value>> {
    require_admin_browser(&sess)?;
    if body.limit_bytes == Some(0) {
        return Err(ApiError::bad_request(
            "a limit of zero would refuse everything; remove the limit instead",
        ));
    }
    let root = state.0.data_root.clone();
    let limit = body.limit_bytes;
    tokio::task::spawn_blocking(move || {
        let mut dd = DataDir::open(&root).map_err(|e| e.to_string())?;
        dd.set_storage_limit(limit).map_err(|e| e.to_string())
    })
    .await
    .map_err(ApiError::internal)?
    .map_err(ApiError::internal)?;
    // Take effect now, not at the next refresh.
    {
        let mut m = state.0.storage.lock();
        m.limit = Some(limit);
        m.limit_read = Some(Instant::now());
    }
    Ok(Json(json!({ "limit_bytes": limit })))
}
