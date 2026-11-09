//! Web server: axum routes, auth, file streaming.

pub(crate) mod accounts;
mod api;
mod assets;
pub mod auth;
mod avatar;
pub mod client_mode;
mod edit;
mod error;
mod filemeta;
mod files;
pub mod local;
pub mod node_proxy;
mod nodes;
pub(crate) mod peer;
mod prefs;
pub(crate) mod session;
mod storage;
mod tokens;
mod upload;
mod webauthn;

use crate::model::{Hash, Manifest};
use crate::preview::{ffmpeg::MediaTools, PreviewService};
use crate::repo::{Access, DataDir, Repo, RepoError, Role};
use crate::store::{BlobStore, LooseFileStore};
use axum::extract::DefaultBodyLimit;
use axum::extract::State;
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{middleware, Extension, Json, Router};
use error::{ApiError, ApiResult};
use serde::Deserialize;
use serde_json::json;
use session::{ClientIp, RateLimiter, Session};
use std::net::SocketAddr;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Instant;

#[derive(Clone, Debug, Default)]
pub struct ServeOptions {
    /// Always set `Secure` on cookies (otherwise only when a proxy says HTTPS).
    pub secure_cookies: bool,
    /// Behind a reverse proxy we control, take the client address from the last
    /// `X-Forwarded-For` entry (the one the proxy appended) so login rate limiting is per
    /// client instead of per proxy. Never enable this when the server is directly reachable:
    /// anyone could then forge the header.
    pub trust_proxy: bool,
    /// The port passkeys use for the `http://localhost:<port>` dev origin when no passkey host is
    /// configured. `serve` fills this from the bind address; left unset it falls back to 8080.
    pub passkey_localhost_port: Option<u16>,
    /// Build waveforms and thumbnails in the background as versions appear (and for the existing
    /// library), instead of only when someone first opens a file. Off by default so tests see
    /// previews only when they ask for them.
    pub prebuild_previews: bool,
    /// The client config directory of the person hosting this node, for the local sync routes
    /// (`/api/local/*`). `None` leaves those routes out.
    pub local_sync_config: Option<std::path::PathBuf>,
}

#[derive(Clone)]
pub struct AppState(Arc<Inner>);

struct Inner {
    /// The one connection that writes. A long purge holds this for as long as it runs.
    repo: Arc<Mutex<Repo>>,
    /// Connections for reading, so sign-ins and listings carry on during a long write.
    readers: ReadPool,
    blobs: Arc<dyn BlobStore>,
    previews: PreviewService,
    limiter: Mutex<RateLimiter>,
    /// Verified against for unknown users so login timing doesn't reveal them.
    dummy_hash: String,
    opts: ServeOptions,
    /// Decoded manifests by snapshot id (immutable, so never stale). Small LRU.
    manifests: Mutex<Vec<(Hash, Arc<Manifest>)>>,
    /// Limits how many downloads, zips and uploads may hold a blocking-pool thread at once. A
    /// stalled client parks its thread for as long as it stays connected, and the same pool serves
    /// every database call, so without a limit a few hundred slow connections starve logins too.
    stream_slots: Arc<tokio::sync::Semaphore>,
    /// Chunk sizes seen recently (see `files::chunk_source`).
    chunk_sizes: Mutex<std::collections::HashMap<Hash, (u64, std::time::Instant)>>,
    uploads: upload::Uploads,
    storage: storage::Meter,
    /// Explicit node actions (check, fetch, push) started from the Nodes page.
    jobs: nodes::Jobs,
    tmp_dir: std::path::PathBuf,
    previews_dir: std::path::PathBuf,
    /// This node's identity for talking to other nodes.
    node: crate::peer::identity::NodeKey,
    node_name: String,
    data_root: std::path::PathBuf,
    /// Background "sync now" runs by project name (see `peer_sync`).
    peer_sync: Mutex<std::collections::HashMap<String, peer::SyncRun>>,
    /// Chunk ids of the few snapshots peers are currently pulling (see `peer::object`).
    peer_chunks: Mutex<Vec<(Hash, Arc<std::collections::HashSet<Hash>>)>>,
    /// Objects each peer has actually sent for a project, for the push they are making.
    push_received: peer::ReceivedSets,
    /// What the projects being pushed to already hold, by a fingerprint of their file lists.
    push_known: Mutex<Vec<(blake3::Hash, Arc<std::collections::HashSet<Hash>>)>>,
    /// The passkey relying party (fixed at startup from config, or a localhost dev fallback).
    webauthn: Arc<::webauthn_rs::Webauthn>,
    /// In-flight passkey ceremonies (registration + login challenges), by opaque state id.
    ceremonies: Mutex<webauthn::Ceremonies>,
}

/// How many reads can run at once. More would only queue on the same disk.
const READ_CONNECTIONS: usize = 4;

/// Read-only database connections, lent out one at a time.
struct ReadPool {
    idle: Mutex<Vec<Repo>>,
    returned: Condvar,
}

impl ReadPool {
    fn open(dd: &DataDir) -> Result<Self, RepoError> {
        let idle = (0..READ_CONNECTIONS)
            .map(|_| Repo::open_reader(dd))
            .collect::<Result<_, _>>()?;
        Ok(Self {
            idle: Mutex::new(idle),
            returned: Condvar::new(),
        })
    }

    fn with<T>(&self, f: impl FnOnce(&Repo) -> T) -> T {
        let mut idle = self.idle.lock().unwrap_or_else(|e| e.into_inner());
        let repo = loop {
            match idle.pop() {
                Some(repo) => break repo,
                None => idle = self.returned.wait(idle).unwrap_or_else(|e| e.into_inner()),
            }
        };
        drop(idle);
        let lent = Lent {
            pool: self,
            repo: Some(repo),
        };
        f(lent.repo.as_ref().expect("held until dropped"))
    }
}

/// Puts a connection back when the work is done, even if the work panics.
struct Lent<'a> {
    pool: &'a ReadPool,
    repo: Option<Repo>,
}

impl Drop for Lent<'_> {
    fn drop(&mut self) {
        if let Some(repo) = self.repo.take() {
            let mut idle = self.pool.idle.lock().unwrap_or_else(|e| e.into_inner());
            idle.push(repo);
            self.pool.returned.notify_one();
        }
    }
}

/// How long a chunk size is trusted. A chunk's bytes never change, but it can disappear (an
/// unplugged drive, a purge), and the up-front stat is what turns that into a clean 503. A player
/// seeking through a big file sends a burst of Range requests within seconds, which is what this
/// short window is for.
const CHUNK_SIZE_TTL: std::time::Duration = std::time::Duration::from_secs(5);
const CHUNK_SIZE_MAX: usize = 65_536;
/// Concurrent streaming transfers (see `Inner::stream_slots`). tokio's blocking pool allows 512
/// threads, so this leaves most of them for everything else.
const MAX_STREAMS: usize = 160;

impl AppState {
    /// A slot for one streaming transfer, or `None` when the server is at its limit. Hold the
    /// permit for as long as the transfer holds its thread.
    pub(crate) fn try_stream_slot(&self) -> Option<tokio::sync::OwnedSemaphorePermit> {
        Arc::clone(&self.0.stream_slots).try_acquire_owned().ok()
    }

    pub(crate) fn recent_chunk_size(&self, id: &Hash) -> Option<u64> {
        let c = self.0.chunk_sizes.lock().unwrap_or_else(|e| e.into_inner());
        c.get(id)
            .filter(|(_, at)| at.elapsed() < CHUNK_SIZE_TTL)
            .map(|(s, _)| *s)
    }

    pub(crate) fn remember_chunk_size(&self, id: Hash, size: u64) {
        let mut c = self.0.chunk_sizes.lock().unwrap_or_else(|e| e.into_inner());
        if c.len() >= CHUNK_SIZE_MAX {
            c.retain(|_, (_, at)| at.elapsed() < CHUNK_SIZE_TTL);
            if c.len() >= CHUNK_SIZE_MAX {
                c.clear();
            }
        }
        c.insert(id, (size, std::time::Instant::now()));
    }

    pub fn new(dd: &DataDir, opts: ServeOptions) -> Result<Self, RepoError> {
        upload::clean_stale_temp_files(&dd.tmp_dir());
        let repo = Arc::new(Mutex::new(Repo::open(dd)?));
        // After the writer: opening it is what migrates the database.
        let readers = ReadPool::open(dd)?;
        let blobs: Arc<dyn BlobStore> = Arc::new(
            LooseFileStore::new(dd.objects_dir(), dd.tmp_dir())
                .map_err(crate::store::StoreError::from)?
                .with_verify_on_read(dd.config.verify_on_read),
        );
        let previews = PreviewService::start(
            MediaTools::detect(),
            dd.previews_dir(),
            dd.tmp_dir(),
            blobs.clone(),
            repo.clone(),
        );
        previews.set_policy(dd.config.previews_enabled, &dd.config.previews_off);
        let webauthn =
            webauthn::build_webauthn(&dd.config, opts.passkey_localhost_port.unwrap_or(8080))
                .map_err(RepoError::Invalid)?;
        if opts.prebuild_previews {
            crate::preview::prebuild::start(previews.clone(), repo.clone(), blobs.clone());
        }
        Ok(Self(Arc::new(Inner {
            repo,
            readers,
            blobs,
            previews,
            limiter: Mutex::new(RateLimiter::default()),
            dummy_hash: auth::hash_password("not a real password").expect("argon2 works"),
            opts,
            manifests: Mutex::new(Vec::new()),
            chunk_sizes: Mutex::default(),
            stream_slots: Arc::new(tokio::sync::Semaphore::new(MAX_STREAMS)),
            uploads: upload::Uploads::default(),
            storage: storage::Meter::default(),
            jobs: nodes::Jobs::default(),
            tmp_dir: dd.tmp_dir(),
            previews_dir: dd.previews_dir(),
            node: crate::peer::identity::NodeKey::load_or_create(dd.root(), &dd.tmp_dir())
                .map_err(|e| RepoError::Invalid(e.to_string()))?,
            node_name: crate::client::default_device_name(),
            data_root: dd.root().to_owned(),
            peer_sync: Mutex::new(std::collections::HashMap::new()),
            peer_chunks: Mutex::new(Vec::new()),
            push_received: peer::ReceivedSets::default(),
            push_known: Mutex::new(Vec::new()),
            webauthn: Arc::new(webauthn),
            ceremonies: Mutex::new(webauthn::Ceremonies::default()),
        })))
    }

    /// Runs a closure against the repo on a blocking thread (SQLite is synchronous).
    pub async fn with_repo<T, F>(&self, f: F) -> ApiResult<T>
    where
        T: Send + 'static,
        F: FnOnce(&mut Repo) -> Result<T, RepoError> + Send + 'static,
    {
        let inner = self.0.clone();
        tokio::task::spawn_blocking(move || {
            let mut repo = inner.repo.lock().unwrap_or_else(|e| e.into_inner());
            f(&mut repo)
        })
        .await
        .map_err(ApiError::internal)?
        .map_err(ApiError::from)
    }

    /// Runs a read-only closure on a blocking thread, without waiting for the writer.
    pub async fn with_read<T, F>(&self, f: F) -> ApiResult<T>
    where
        T: Send + 'static,
        F: FnOnce(&Repo) -> Result<T, RepoError> + Send + 'static,
    {
        let inner = self.0.clone();
        tokio::task::spawn_blocking(move || inner.readers.with(f))
            .await
            .map_err(ApiError::internal)?
            .map_err(ApiError::from)
    }

    /// Resolves `reference` (line or snapshot id) in `project` and returns its manifest.
    pub async fn resolve_manifest(
        &self,
        who: session::Who,
        project: String,
        reference: String,
    ) -> ApiResult<(Hash, Arc<Manifest>)> {
        let inner = self.0.clone();
        // Only the DB lookups hold the repo lock; reading and decoding the manifest
        // from disk (slow on a USB drive, and on a cache miss) happens after it is released.
        let (snap, found) = self
            .with_read({
                let inner = inner.clone();
                move |r| {
                    let pid = r.require(&project, who.user_id, who.role, Access::Viewer)?;
                    let snap = r.resolve_in(pid, &reference)?;
                    let cached = inner
                        .manifests
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .iter()
                        .find(|(h, _)| *h == snap)
                        .map(|(_, m)| m.clone());
                    if let Some(m) = cached {
                        return Ok((snap, Err(m)));
                    }
                    Ok((snap, Ok(r.snapshot(&snap)?.snapshot.manifest_id)))
                }
            })
            .await?;
        let manifest_id = match found {
            Err(cached) => return Ok((snap, cached)),
            Ok(id) => id,
        };
        tokio::task::spawn_blocking(move || {
            let bytes = inner
                .blobs
                .get(&manifest_id)
                .map_err(|e| ApiError::from(RepoError::from(e)))?;
            let manifest =
                Arc::new(Manifest::decode(&bytes).map_err(|e| ApiError::from(RepoError::from(e)))?);
            let mut cache = inner.manifests.lock().unwrap_or_else(|e| e.into_inner());
            if cache.len() >= 32 {
                cache.remove(0);
            }
            cache.push((snap, manifest.clone()));
            Ok((snap, manifest))
        })
        .await
        .map_err(ApiError::internal)?
    }

    pub fn blobs(&self) -> &dyn BlobStore {
        self.0.blobs.as_ref()
    }

    pub(super) fn node(&self) -> &crate::peer::identity::NodeKey {
        &self.0.node
    }

    pub(super) fn node_name(&self) -> &str {
        &self.0.node_name
    }

    pub(super) fn data_root(&self) -> &std::path::Path {
        &self.0.data_root
    }

    pub fn previews(&self) -> &PreviewService {
        &self.0.previews
    }

    pub(super) fn limiter(&self) -> std::sync::MutexGuard<'_, RateLimiter> {
        self.0.limiter.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(super) fn webauthn(&self) -> &Arc<::webauthn_rs::Webauthn> {
        &self.0.webauthn
    }

    pub(super) fn ceremonies(&self) -> std::sync::MutexGuard<'_, webauthn::Ceremonies> {
        self.0.ceremonies.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Whether a browser on this request's host can use passkeys (its host is one the relying
    /// party was built for). Used only to decide whether to show the passkey button.
    pub(super) fn passkey_host_allowed(&self, headers: &HeaderMap) -> bool {
        let Some(host) = headers
            .get(header::HOST)
            .and_then(|v| v.to_str().ok())
            .map(|h| h.split(':').next().unwrap_or(h).to_ascii_lowercase())
        else {
            return false;
        };
        self.0
            .webauthn
            .get_allowed_origins()
            .iter()
            .any(|o| o.host_str().is_some_and(|h| h.eq_ignore_ascii_case(&host)))
    }
}

/// Liveness probe for containers and uptime checks. Public, and says nothing but ok/not ok.
async fn healthz(State(state): State<AppState>) -> Response {
    match state.with_read(|r| r.user_count()).await {
        Ok(_) => (StatusCode::OK, Json(json!({ "ok": true }))).into_response(),
        Err(_) => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "ok": false })),
        )
            .into_response(),
    }
}

/// The local sync routes, for a node host's own linked folders. These act on the host computer's
/// disk with the host's sign-ins, so unlike the rest of the app they are for its admin only.
fn local_routes(config: Option<std::path::PathBuf>) -> Router<AppState> {
    let Some(config) = config else {
        return Router::new();
    };
    // The set-up screen also lists and orders the nodes this computer signs in to.
    let nodes = std::sync::Arc::new(node_proxy::Nodes::new(
        config.clone(),
        crate::client::creds::cache_dir(),
    ));
    let state = local::LocalState::new(config);
    state.start_looking();
    local::routes(state)
        .merge(node_proxy::local_routes(nodes))
        .route_layer(middleware::from_fn(session::require_host_admin))
}

pub fn router(state: AppState) -> Router {
    let local = local_routes(state.0.opts.local_sync_config.clone());
    let public = Router::new()
        .route("/healthz", get(healthz))
        .route("/theme.js", get(prefs::theme_js))
        .route("/api/login", post(login))
        .route("/api/token-login", post(tokens::token_login))
        .route("/api/webauthn/available", get(webauthn::available))
        .route("/api/webauthn/login/start", post(webauthn::login_start))
        .route("/api/webauthn/login/finish", post(webauthn::login_finish))
        .route(
            "/api/invites/{token}",
            get(accounts::invite_info).post(accounts::accept_invite),
        );
    // Upload bodies are streamed to disk, never buffered, so no size cap applies.
    let streaming = Router::new()
        .route("/api/uploads/{id}/file", put(upload::put_file))
        .route("/api/uploads/{id}/zip", post(upload::zip))
        .route(
            "/api/uploads/{id}/parts/{part}",
            axum::routing::patch(upload::part_append),
        )
        .layer(DefaultBodyLimit::disable());
    let private = Router::new()
        .merge(streaming)
        .route("/api/projects/{project}/uploads", post(upload::create))
        .route(
            "/api/uploads/{id}",
            get(upload::summary).delete(upload::abort),
        )
        .route("/api/uploads/{id}/declare", post(upload::declare))
        .route("/api/uploads/{id}/commit", post(upload::commit))
        .route("/api/uploads/{id}/parts", post(upload::part_create))
        .route(
            "/api/uploads/{id}/parts/{part}",
            get(upload::part_status).delete(upload::part_abort),
        )
        .route(
            "/api/uploads/{id}/parts/{part}/finish",
            post(upload::part_finish),
        )
        .route("/api/me", get(me))
        .merge(local)
        .route("/api/me/prefs", get(prefs::get).post(prefs::set))
        .route(
            "/api/me/avatar",
            axum::routing::put(avatar::put_mine).delete(avatar::delete_mine),
        )
        .route("/api/users/{id}/avatar", get(avatar::get_for_user))
        .route("/api/webauthn/credentials", get(webauthn::list_credentials))
        .route(
            "/api/webauthn/credentials/{id}",
            axum::routing::delete(webauthn::delete_credential),
        )
        .route(
            "/api/webauthn/register/start",
            post(webauthn::register_start),
        )
        .route(
            "/api/webauthn/register/finish",
            post(webauthn::register_finish),
        )
        .route("/api/tokens", get(tokens::list))
        .route("/api/tokens/{id}", axum::routing::delete(tokens::revoke))
        .route("/api/logout", post(logout))
        .route("/api/me/password", post(accounts::change_password))
        .route(
            "/api/users",
            get(accounts::list_users).post(accounts::add_user),
        )
        .route(
            "/api/users/{name}",
            axum::routing::delete(accounts::remove_user),
        )
        .route("/api/users/{name}/invite", post(accounts::reinvite))
        .route("/api/users/{name}/role", post(accounts::set_role))
        .route("/api/status", get(status))
        .route("/api/nodes", get(nodes::list))
        .route("/api/nodes/invite", post(nodes::invite))
        .route("/api/nodes/join", post(nodes::join))
        .route("/api/nodes/jobs/{id}", get(nodes::job))
        .route("/api/nodes/{peer}", axum::routing::delete(nodes::remove))
        .route("/api/nodes/{peer}/grants", post(nodes::set_grants))
        .route("/api/nodes/{peer}/address", post(nodes::set_address))
        .route("/api/nodes/{peer}/remote", get(nodes::remote))
        .route("/api/nodes/{peer}/jobs", post(nodes::start_job))
        .route("/api/storage", get(storage::get))
        .route("/api/storage/limit", post(storage::set_limit))
        .route("/api/storage/previews", get(storage::previews))
        .route("/api/storage/previews/clear", post(storage::clear_previews))
        .route(
            "/api/storage/previews/settings",
            post(storage::set_preview_settings),
        )
        .route(
            "/api/projects",
            get(api::list_projects).post(api::create_project),
        )
        .route(
            "/api/projects/{project}",
            get(api::project_detail).delete(api::delete_project),
        )
        .route("/api/archived-projects", get(api::list_archived))
        .route("/api/projects/{project}/purge", post(api::purge_history))
        .route("/api/projects/{project}/remove", post(api::remove_paths))
        .route("/api/projects/{project}/alias", get(api::snapshot_alias))
        .route(
            "/api/projects/{project}/archive",
            post(api::archive_project),
        )
        .route(
            "/api/projects/{project}/cover",
            get(api::get_cover)
                .put(api::put_cover)
                .delete(api::delete_cover),
        )
        .route(
            "/api/projects/{project}/restore",
            post(api::restore_project),
        )
        .route("/api/projects/{project}/log", get(api::log))
        .route("/api/projects/{project}/tree", get(api::tree))
        .route("/api/projects/{project}/file", get(api::file))
        .route("/api/projects/{project}/zip", get(api::zip))
        .route("/api/projects/{project}/preview", get(api::preview))
        .route(
            "/api/projects/{project}/fork-project",
            post(api::fork_project),
        )
        .route("/api/projects/{project}/fork-line", post(api::fork_line))
        .route(
            "/api/projects/{project}/delete-line",
            post(api::delete_line),
        )
        .route(
            "/api/projects/{project}/deleted-lines",
            get(api::deleted_lines),
        )
        .route(
            "/api/projects/{project}/restore-line",
            post(api::restore_line),
        )
        .route("/api/projects/{project}/purge-line", post(api::purge_line))
        .route(
            "/api/projects/{project}/peer-sync",
            get(peer::sync_status).post(peer::sync_now),
        )
        .route(
            "/api/projects/{project}/merge-preview",
            get(api::merge_preview),
        )
        .route("/api/projects/{project}/merge", post(api::merge))
        .route("/api/projects/{project}/undo-merge", post(api::undo_merge))
        .route("/api/projects/{project}/edit", post(edit::edit))
        .route("/api/projects/{project}/filemeta", get(filemeta::get))
        .route(
            "/api/projects/{project}/filemeta/label",
            post(filemeta::set_label),
        )
        .route(
            "/api/projects/{project}/filemeta/favorite",
            post(filemeta::set_favorite),
        )
        .route(
            "/api/projects/{project}/filemeta/notes",
            post(filemeta::add_note),
        )
        .route(
            "/api/projects/{project}/filemeta/notes/{id}",
            axum::routing::delete(filemeta::delete_note),
        )
        .route("/api/people", get(api::people))
        .route(
            "/api/projects/{project}/members",
            get(api::members).post(api::set_member),
        )
        .route("/api/projects/{project}/access", get(api::access_summary))
        .route(
            "/api/projects/{project}/members/{user}",
            axum::routing::delete(api::remove_member),
        )
        .layer(middleware::from_fn_with_state(
            state.clone(),
            session::require_auth,
        ));

    Router::new()
        .merge(public)
        .merge(peer::routes(state.clone()))
        .merge(private)
        .fallback(assets::serve_asset)
        // A moderate level: brotli's default (11) runs around 1 MB/s, which on a big file tree
        // listing costs seconds of CPU per request for a few percent smaller output.
        .layer(
            tower_http::compression::CompressionLayer::new()
                .quality(tower_http::CompressionLevel::Precise(4))
                .compress_when(TextOnly),
        )
        .layer(middleware::from_fn_with_state(
            state.clone(),
            session::security_headers,
        ))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            session::client_ip,
        ))
        .with_state(state)
}

#[derive(Deserialize)]
struct LoginRequest {
    name: String,
    password: String,
}

/// Checks a name and password the same way for every way of signing in: per-address and
/// per-name rate limits, constant-ish timing for unknown names, identical error either way.
/// Returns the user id.
pub(crate) async fn check_credentials(
    state: &AppState,
    ip: &ClientIp,
    name: &str,
    password: String,
) -> ApiResult<i64> {
    // Names are attacker-chosen text; only the first 64 characters take part in the key.
    let keys = [
        ip.0.clone(),
        format!(
            "user:{}",
            name.to_lowercase().chars().take(64).collect::<String>()
        ),
    ];
    state
        .limiter()
        .begin_attempt(&keys, Instant::now())
        .map_err(|wait| {
            ApiError::too_many(
                format!("too many failed logins; try again in {wait}s"),
                wait,
            )
        })?;

    let who = name.to_owned();
    let user = state.with_repo(move |r| r.user_for_login(&who)).await?;
    let (user_id, phc) = match &user {
        Some((id, hash)) => (Some(*id), hash.clone()),
        None => (None, state.0.dummy_hash.clone()),
    };
    let dummy = state.0.dummy_hash.clone();
    let verified = tokio::task::spawn_blocking(move || {
        auth::verify_password_or_dummy(&password, &phc, &dummy)
    })
    .await
    .map_err(ApiError::internal)?;

    let Some(user_id) = user_id.filter(|_| verified) else {
        return Err(ApiError::new(
            StatusCode::UNAUTHORIZED,
            "invalid name or password",
        ));
    };
    // Clearing the address too would let anyone with an account try other people's names
    // forever, by signing in as themselves every few guesses.
    let [address, account] = &keys;
    let mut limiter = state.limiter();
    limiter.forgive_latest(address);
    limiter.reset(account);
    Ok(user_id)
}

async fn login(
    State(state): State<AppState>,
    Extension(ip): Extension<ClientIp>,
    headers: HeaderMap,
    Json(body): Json<LoginRequest>,
) -> ApiResult<Response> {
    if !session::origin_matches_host(&headers) {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "cross-site login refused",
        ));
    }
    let user_id = check_credentials(&state, &ip, &body.name, body.password).await?;
    issue_session(&state, user_id, &body.name, &headers).await
}

/// Starts a session for `user_id` and returns the cookie + CSRF token response.
pub(crate) async fn issue_session(
    state: &AppState,
    user_id: i64,
    name: &str,
    headers: &HeaderMap,
) -> ApiResult<Response> {
    let token = session::generate_token();
    let hash = session::token_hash(&token);
    let who = name.to_owned();
    let role = state
        .with_repo(move |r| {
            let expires = r.now() + session::SESSION_TTL_SECS;
            r.purge_expired_sessions()?;
            r.create_session(user_id, &hash, expires)?;
            Ok(r.user_by_name(&who)?.map_or(Role::Member, |u| u.role))
        })
        .await?;

    let secure = session::is_https(headers, state.0.opts.secure_cookies);
    Ok((
        [(header::SET_COOKIE, session::session_cookie(&token, secure))],
        Json(json!({ "user": name, "role": role.as_str(), "csrf": session::csrf_for(&token) })),
    )
        .into_response())
}

async fn logout(State(state): State<AppState>, headers: HeaderMap) -> ApiResult<Response> {
    if let Some(token) = session::cookie_token(&headers) {
        let hash = session::token_hash(&token);
        state.with_repo(move |r| r.delete_session(&hash)).await?;
    }
    let secure = session::is_https(&headers, state.0.opts.secure_cookies);
    Ok((
        [(header::SET_COOKIE, session::clear_cookie(secure))],
        Json(json!({ "ok": true })),
    )
        .into_response())
}

async fn me(Extension(s): Extension<Session>) -> Json<serde_json::Value> {
    Json(json!({ "id": s.user_id, "user": s.name, "csrf": s.csrf, "role": s.role.as_str() }))
}

async fn status(State(state): State<AppState>) -> Json<serde_json::Value> {
    let tools = state.previews().tools();
    Json(json!({
        "version": env!("CARGO_PKG_VERSION"),
        "ffmpeg": tools.ffmpeg.is_some(),
        "ffprobe": tools.ffprobe.is_some(),
    }))
}

/// Binds and serves until Ctrl-C. The caller holds the data-dir lock.
pub async fn serve(
    dd: &DataDir,
    bind: SocketAddr,
    mut opts: ServeOptions,
) -> Result<(), Box<dyn std::error::Error>> {
    // The localhost dev passkey origin uses whatever port we actually bind.
    opts.passkey_localhost_port.get_or_insert(bind.port());
    let state = AppState::new(dd, opts)?;
    let listener = tokio::net::TcpListener::bind(bind).await?;
    println!("Stemma listening on http://{}", listener.local_addr()?);
    axum::serve(
        listener,
        router(state).into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(async {
        crate::platform::shutdown_signal().await;
        println!("shutting down");
    })
    .await?;
    Ok(())
}

#[cfg(test)]
mod access_tests;
#[cfg(test)]
mod account_tests;
#[cfg(test)]
mod avatar_tests;
#[cfg(test)]
mod cover_tests;
#[cfg(test)]
mod edit_tests;
#[cfg(test)]
mod filemeta_tests;
#[cfg(test)]
mod merge_tests;
#[cfg(test)]
mod node_tests;
#[cfg(test)]
mod peer_tests;
#[cfg(test)]
mod prefs_tests;
#[cfg(test)]
mod preview_cache_tests;
#[cfg(test)]
mod security_tests;
#[cfg(test)]
mod sync_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod token_tests;
#[cfg(test)]
mod upload_tests;
#[cfg(test)]
mod webauthn_tests;

/// Compress only text-like responses (JS, CSS, HTML, JSON, SVG). Media, zips and
/// ranged file bodies are already compressed or must keep exact byte offsets.
#[derive(Clone, Copy)]
struct TextOnly;

impl tower_http::compression::predicate::Predicate for TextOnly {
    fn should_compress<B>(&self, response: &axum::http::Response<B>) -> bool
    where
        B: axum::body::HttpBody,
    {
        if response.status() != StatusCode::OK
            || response
                .headers()
                .contains_key(axum::http::header::CONTENT_RANGE)
        {
            return false;
        }
        response
            .headers()
            .get(axum::http::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|ct| {
                ct.starts_with("text/")
                    || ct.starts_with("application/json")
                    || ct.starts_with("image/svg+xml")
            })
    }
}
