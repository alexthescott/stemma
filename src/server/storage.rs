//! Measuring a big drive is slow: the report is cached two minutes, the in-use figure one minute
//! plus what was accepted since. The limit is re-read from `config.toml` at each refresh, so
//! `stemma storage --limit` applies without a restart.

use super::error::{ApiError, ApiResult};
use super::session::Session;
use super::AppState;
use crate::locks::LockOrRecover;
use crate::preview::Kind;
use crate::repo::storage::{self, Capacity, StorageReport};
use crate::repo::{DataDir, Role};
use crate::server::error::blocking;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::{Extension, Json};
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const USED_TTL: Duration = Duration::from_secs(60);
/// A figure this old is not used at all: uploads are rare enough to wait for a new one.
const USED_MAX: Duration = Duration::from_secs(600);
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
pub struct Meter {
    cached: Mutex<Cached>,
    /// Held while the drive is walked, so uploads arriving together start one walk.
    measuring: tokio::sync::Mutex<()>,
}

impl Meter {
    fn lock(&self) -> std::sync::MutexGuard<'_, Cached> {
        self.cached.lock_or_recover()
    }

    #[cfg(all(test, unix))] // its one test is unix-only (it makes tmp/ read-only)
    pub(super) fn added(&self) -> u64 {
        self.lock().added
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
    pub(super) async fn capacity(&self) -> ApiResult<Capacity> {
        let (age, limit_stale) = {
            let m = self.0.storage.lock();
            (
                m.used.map(|(at, _)| at.elapsed()),
                m.limit_read.is_none_or(|at| at.elapsed() > USED_TTL),
            )
        };
        let root = self.0.data_root.clone();
        match age {
            Some(age) if age <= USED_TTL => {}
            // Walking a big store takes seconds: the last figure plus what was accepted since
            // does while the next one is measured.
            Some(age) if age <= USED_MAX => {
                let state = self.clone();
                tokio::spawn(async move {
                    if let Err(e) = state.measure_used(USED_TTL).await {
                        log_warn!("storage", "the store could not be measured: {}", e.message);
                    }
                });
            }
            _ => self.measure_used(USED_TTL).await?,
        }
        if limit_stale {
            let r = root.clone();
            let limit = blocking(move || read_limit(&r)).await?;
            let mut m = self.0.storage.lock();
            m.limit = Some(limit);
            m.limit_read = Some(Instant::now());
        }
        let free = blocking(move || crate::platform::disk_space(&root)).await?;
        let m = self.0.storage.lock();
        Ok(Capacity {
            used: m.used.map_or(0, |(_, u)| u).saturating_add(m.added),
            limit: m.limit.flatten(),
            drive_free: free.map(|d| d.free),
        })
    }

    /// Walks the store unless a figure younger than `fresh` is there by the time it is this
    /// caller's turn.
    async fn measure_used(&self, fresh: Duration) -> ApiResult<()> {
        let _one = self.0.storage.measuring.lock().await;
        let added = {
            let m = self.0.storage.lock();
            if m.used.is_some_and(|(at, _)| at.elapsed() <= fresh) {
                return Ok(());
            }
            m.added
        };
        let blobs = self.0.blobs.clone();
        let used = blocking(move || storage::used_bytes(blobs.as_ref()))
            .await?
            .map_err(ApiError::from)?;
        let mut m = self.0.storage.lock();
        m.used = Some((Instant::now(), used));
        // What was accepted during the walk may have been missed by it.
        m.added = m.added.saturating_sub(added);
        Ok(())
    }

    /// Refuses (507) before anything is written when `incoming` more bytes would pass the limit
    /// or the drive's free-space floor; otherwise counts them as taken.
    pub(super) async fn reserve_room(&self, incoming: u64) -> ApiResult<()> {
        let mut cap = self.capacity().await?;
        if cap.check(incoming).is_err() {
            // An older figure may count what a purge has removed since: refuse only on a new one.
            self.measure_used(USED_TTL).await?;
            cap = self.capacity().await?;
        }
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

    /// [`Self::reserve_room`] as a guard: whatever ends the transfer early (an error, a dropped
    /// connection) hands the room back.
    pub(super) async fn hold_room(&self, incoming: u64) -> ApiResult<Room> {
        let mut room = Room {
            state: self.clone(),
            held: 0,
        };
        room.add(incoming).await?;
        Ok(room)
    }

    pub(super) async fn storage_report(&self, refresh: bool) -> ApiResult<Arc<StorageReport>> {
        if !refresh {
            if let Some((at, r)) = &self.0.storage.lock().report {
                if at.elapsed() < REPORT_TTL {
                    return Ok(r.clone());
                }
            }
        }
        let inputs = self.with_read(crate::repo::Repo::storage_inputs).await?;
        let blobs = self.0.blobs.clone();
        let report = blocking(move || storage::compute(&inputs, blobs.as_ref()))
            .await?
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

/// How far ahead of a body of unknown length the room is reserved.
const ROOM_STEP: u64 = 64 << 20;

/// Room under the storage limit, held for a transfer. Dropping it hands the room back;
/// [`Room::keep`] is for when the bytes are in the store.
pub(super) struct Room {
    state: AppState,
    held: u64,
}

impl Room {
    pub(super) async fn add(&mut self, more: u64) -> ApiResult<()> {
        self.state.reserve_room(more).await?;
        self.held += more;
        Ok(())
    }

    /// Covers `total` bytes received so far, for a body that did not announce its size.
    pub(super) async fn grow_to(&mut self, total: u64) -> ApiResult<()> {
        if total <= self.held {
            return Ok(());
        }
        let short = total - self.held;
        if self.add(short.max(ROOM_STEP)).await.is_ok() {
            return Ok(());
        }
        self.add(short).await
    }

    /// The bytes are stored: exactly `used` of them stay counted.
    pub(super) fn keep(mut self, used: u64) {
        self.state.release_room(self.held.saturating_sub(used));
        self.held = 0;
    }
}

impl Drop for Room {
    fn drop(&mut self) {
        if self.held > 0 {
            self.state.release_room(self.held);
        }
    }
}

#[derive(Deserialize)]
pub struct StorageQuery {
    #[serde(default)]
    refresh: bool,
}

/// Admins get the whole store and the drive; others only the projects they can see.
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
                Ok(r.projects_for(sess.who())?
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

/// Admin only. Derived data, always rebuilt from the stored files.
pub async fn previews(
    State(state): State<AppState>,
    Extension(sess): Extension<Session>,
) -> ApiResult<Json<Value>> {
    super::accounts::require_admin(&sess)?;
    let dir = state.0.previews_dir.clone();
    let kinds = blocking(move || crate::preview::prune::summarize(&dir)).await?;
    let files: usize = kinds.iter().map(|k| k.files).sum();
    let bytes: u64 = kinds.iter().map(|k| k.bytes).sum();
    // Every kind, so one that is off (or empty) can be switched back on; biggest first.
    let mut rows: Vec<Value> = Kind::ALL
        .into_iter()
        .map(|kind| {
            let t = kinds.iter().find(|k| k.kind == kind);
            json!({
                "kind": kind.as_str(),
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

/// Saved in `config.toml`, applied at once. Switching off never deletes what is cached.
pub async fn set_preview_settings(
    State(state): State<AppState>,
    Json(body): Json<PreviewSettingsBody>,
) -> ApiResult<Json<Value>> {
    if body.kinds.keys().any(|k| Kind::parse(k).is_none()) {
        return Err(ApiError::bad_request("unknown kind of preview"));
    }
    let root = state.0.data_root.clone();
    let (enabled, off) = blocking(move || {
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
    .await?
    .map_err(ApiError::internal)?;
    state.previews().set_policy(enabled, &off);
    Ok(Json(json!({ "enabled": enabled, "off": off })))
}

#[derive(Deserialize)]
pub struct ClearBody {
    /// One kind of preview, or all of them when absent.
    kind: Option<String>,
}

/// Deletes derived previews only (never chunks, manifests or snapshots) and their records, failed
/// ones too.
pub async fn clear_previews(
    State(state): State<AppState>,
    Json(body): Json<ClearBody>,
) -> ApiResult<Json<Value>> {
    let kind = body
        .kind
        .as_deref()
        .map(|k| Kind::parse(k).ok_or_else(|| ApiError::bad_request("unknown kind of preview")))
        .transpose()?;
    let dir = state.0.previews_dir.clone();
    // Files first, without the writer lock; then the records.
    let (files, bytes) = blocking(move || crate::preview::prune::clear_files(&dir, kind))
        .await?
        .map_err(ApiError::internal)?;
    state
        .with_repo(move |r| r.previews_clear(kind.map(Kind::as_str)))
        .await?;
    state.previews().note_cleared();
    Ok(Json(json!({ "files": files, "bytes": bytes })))
}

#[derive(Deserialize)]
pub struct LimitBody {
    /// Bytes, or `null` to remove the limit.
    limit_bytes: Option<u64>,
}

/// It never removes data; it only decides what new data is accepted.
pub async fn set_limit(
    State(state): State<AppState>,
    Json(body): Json<LimitBody>,
) -> ApiResult<Json<Value>> {
    if body.limit_bytes == Some(0) {
        return Err(ApiError::bad_request(
            "a limit of zero would refuse everything; remove the limit instead",
        ));
    }
    let root = state.0.data_root.clone();
    let limit = body.limit_bytes;
    blocking(move || {
        let mut dd = DataDir::open(&root).map_err(|e| e.to_string())?;
        dd.set_storage_limit(limit).map_err(|e| e.to_string())
    })
    .await?
    .map_err(ApiError::internal)?;
    // Take effect now, not at the next refresh.
    {
        let mut m = state.0.storage.lock();
        m.limit = Some(limit);
        m.limit_read = Some(Instant::now());
    }
    Ok(Json(json!({ "limit_bytes": limit })))
}
