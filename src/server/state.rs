use super::cache::BoundedCache;
use super::error::{ApiError, ApiResult};
use super::locality::Browser;
use super::session::RateLimiter;
use super::{auth, nodes, peer, session, storage, upload, webauthn};
use crate::locks::{LockOrRecover, RwLockOrRecover};
use crate::model::{Hash, Manifest};
use crate::preview::{ffmpeg::MediaTools, PreviewService};
use crate::repo::{Access, DataDir, Repo, RepoError};
use crate::server::error::blocking;
use crate::store::{BlobStore, LooseFileStore};
use axum::http::{header, HeaderMap};
use std::sync::{Arc, Condvar, Mutex};

#[derive(Clone, Debug, Default)]
pub struct ServeOptions {
    /// Always set `Secure` on cookies (otherwise only when a proxy says HTTPS).
    pub secure_cookies: bool,
    /// Take the client address from the last `X-Forwarded-For` entry, the one our proxy appended.
    /// Never enable when the server is directly reachable: anyone could forge the header.
    pub trust_proxy: bool,
    /// The port passkeys use for the `http://localhost:<port>` dev origin when no passkey host is
    /// configured. `serve` fills this from the bind address; left unset it falls back to 8080.
    pub passkey_localhost_port: Option<u16>,
    /// Build previews in the background as versions appear, not only on first open. Off by default
    /// so tests see previews only when they ask.
    pub prebuild_previews: bool,
    /// The client config directory of the person hosting this node, for the local sync routes
    /// (`/api/local/*`). `None` leaves those routes out.
    pub local_sync_config: Option<std::path::PathBuf>,
    /// The user config file (`config.toml` beside the client config) where this computer's role
    /// and reach are remembered. `None`: reach can't be changed from the page.
    pub user_config: Option<std::path::PathBuf>,
}

#[derive(Clone)]
pub struct AppState(pub(super) Arc<Inner>);

pub(super) struct Inner {
    /// The one connection that writes. A long purge holds this for as long as it runs.
    pub(super) repo: Arc<Mutex<Repo>>,
    /// Connections for reading, so sign-ins and listings carry on during a long write.
    pub(super) readers: ReadPool,
    pub(super) blobs: Arc<dyn BlobStore>,
    pub(super) previews: PreviewService,
    pub(super) limiter: Mutex<RateLimiter>,
    /// Who has entered a share link's password: unlock token hash to (link id, expiry). Memory
    /// only, so a restart asks again.
    pub(super) share_unlocks: Mutex<std::collections::HashMap<String, (i64, std::time::Instant)>>,
    /// Verified against for unknown users so login timing doesn't reveal them.
    pub(super) dummy_hash: String,
    pub(super) opts: ServeOptions,
    /// Decoded manifests by snapshot id (immutable, so never stale). Small LRU.
    pub(super) manifests: Mutex<BoundedCache<Hash, Arc<Manifest>>>,
    pub(super) diffs: crate::repo::Diffs,
    /// `Steps::dates` by version: a version's history never changes.
    pub(super) path_dates: Mutex<BoundedCache<Hash, Arc<serde_json::Value>>>,
    /// A stalled client parks a blocking-pool thread while connected, and that pool serves every
    /// database call: unlimited, slow clients starve logins.
    pub(super) stream_slots: Arc<tokio::sync::Semaphore>,
    /// Chunk sizes seen recently (see `files::chunk_source`).
    pub(super) chunk_sizes: Mutex<std::collections::HashMap<Hash, (u64, std::time::Instant)>>,
    pub(super) uploads: upload::Uploads,
    pub(super) lent: upload::Lent,
    pub(super) storage: storage::Meter,
    pub(super) jobs: nodes::Jobs,
    pub(super) conversions: super::convert::Conversions,
    pub(super) tmp_dir: std::path::PathBuf,
    pub(super) previews_dir: std::path::PathBuf,
    pub(super) node: crate::identity::NodeKey,
    pub(super) node_name: String,
    pub(super) data_root: std::path::PathBuf,
    /// The configured public addresses, for links handed to other people (invites).
    pub(super) public_urls: std::sync::RwLock<Vec<String>>,
    pub(super) peer_sync: Mutex<std::collections::HashMap<String, peer::SyncRun>>,
    /// Chunk ids of the few snapshots peers are currently pulling (see `peer::object`).
    pub(super) peer_chunks: Mutex<BoundedCache<Hash, Arc<std::collections::HashSet<Hash>>>>,
    /// Objects each peer has actually sent for a project, for the push they are making.
    pub(super) push_received: peer::ReceivedSets,
    /// What the projects being pushed to already hold, by a fingerprint of their file lists.
    pub(super) push_known: Mutex<BoundedCache<blake3::Hash, Arc<std::collections::HashSet<Hash>>>>,
    /// The passkey relying party (fixed at startup from config, or a localhost dev fallback).
    pub(super) webauthn: Arc<::webauthn_rs::Webauthn>,
    pub(super) ceremonies: Mutex<webauthn::Ceremonies>,
    /// The relying party for `http://localhost:<port>`, always present. Changes to this computer
    /// are confirmed with a passkey made for it, which only a browser on this computer can use.
    pub(super) local_webauthn: Arc<::webauthn_rs::Webauthn>,
    /// The rp_id of `webauthn`: the configured `passkey_rp_id`, or `localhost`.
    pub(super) rp_id: String,
    /// Browser sessions (by their CSRF value) that confirmed with a localhost passkey, and when.
    pub(super) confirmed: Mutex<std::collections::HashMap<String, std::time::Instant>>,
    /// Sign-ins, pairings and account moves started here and waiting for the home node's answer.
    pub(super) handshakes: Mutex<super::handshake::PendingMap>,
    pub(super) exposure: std::sync::RwLock<Arc<super::exposure::Exposure>>,
    pub(super) events: super::events::Bus,
}

/// How long a passkey confirmation lets an admin change this computer's settings.
pub const CONFIRMATION_TTL: std::time::Duration = std::time::Duration::from_secs(10 * 60);

/// How many reads can run at once. More would only queue on the same disk.
const READ_CONNECTIONS: usize = 4;

const MANIFESTS_CACHED: usize = 32;

pub(super) struct ReadPool {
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
        let mut idle = self.idle.lock_or_recover();
        let repo = loop {
            match idle.pop() {
                Some(repo) => break repo,
                None => {
                    idle = self
                        .returned
                        .wait(idle)
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                }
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
            let mut idle = self.pool.idle.lock_or_recover();
            idle.push(repo);
            self.pool.returned.notify_one();
        }
    }
}

/// A chunk can disappear (unplugged drive, purge); the stat turns that into a clean 503. The window
/// covers a seeking player's burst.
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
        let c = self.0.chunk_sizes.lock_or_recover();
        c.get(id)
            .filter(|(_, at)| at.elapsed() < CHUNK_SIZE_TTL)
            .map(|(s, _)| *s)
    }

    /// After objects were removed (purge, delete, a missing chunk found mid-stream): a cached size
    /// would skip the "not on this node" 503 and promise bytes that are gone.
    pub(crate) fn forget_chunk_sizes(&self) {
        self.0.chunk_sizes.lock_or_recover().clear();
    }

    pub(crate) fn remember_chunk_size(&self, id: Hash, size: u64) {
        let mut c = self.0.chunk_sizes.lock_or_recover();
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
                .with_verify_on_read(dd.config.verify_on_read)
                .with_clones(dd.config.clone_files),
        );
        let previews = PreviewService::start(
            MediaTools::detect(),
            dd.previews_dir(),
            dd.tmp_dir(),
            blobs.clone(),
            repo.clone(),
        );
        previews.set_policy(dd.config.previews_enabled, &dd.config.previews_off);
        let localhost_port = opts.passkey_localhost_port.unwrap_or(8080);
        let webauthn =
            webauthn::build_webauthn(&dd.config, localhost_port).map_err(RepoError::Invalid)?;
        let local_webauthn =
            webauthn::build_local_webauthn(localhost_port).map_err(RepoError::Invalid)?;
        let exposure = super::exposure::Exposure::from_config(
            &dd.config.public_urls,
            &dd.config.passkey_origins,
            dd.config.client_ip_header.as_deref(),
        )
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
            share_unlocks: Mutex::new(std::collections::HashMap::new()),
            dummy_hash: auth::hash_password("not a real password").expect("argon2 works"),
            opts,
            manifests: Mutex::new(BoundedCache::new(MANIFESTS_CACHED)),
            diffs: crate::repo::Diffs::default(),
            path_dates: Mutex::new(BoundedCache::new(8)),
            chunk_sizes: Mutex::default(),
            stream_slots: Arc::new(tokio::sync::Semaphore::new(MAX_STREAMS)),
            uploads: upload::Uploads::default(),
            lent: upload::Lent::default(),
            storage: storage::Meter::default(),
            jobs: nodes::Jobs::default(),
            conversions: super::convert::Conversions::default(),
            tmp_dir: dd.tmp_dir(),
            previews_dir: dd.previews_dir(),
            node: crate::identity::NodeKey::load_or_create(dd.root(), &dd.tmp_dir())
                .map_err(|e| RepoError::Invalid(e.to_string()))?,
            node_name: crate::client::default_device_name(),
            data_root: dd.root().to_owned(),
            public_urls: std::sync::RwLock::new(dd.config.public_urls.clone()),
            peer_sync: Mutex::new(std::collections::HashMap::new()),
            peer_chunks: Mutex::new(BoundedCache::new(super::peer::PEER_CHUNKS_CACHED)),
            push_received: peer::ReceivedSets::default(),
            push_known: Mutex::new(BoundedCache::new(super::peer::PUSH_KNOWN_CACHED)),
            webauthn: Arc::new(webauthn),
            ceremonies: Mutex::new(webauthn::Ceremonies::default()),
            local_webauthn: Arc::new(local_webauthn),
            rp_id: if dd.config.passkeys_configured() {
                dd.config.passkey_rp_id.clone().unwrap_or_default()
            } else {
                webauthn::LOCAL_RP_ID.to_owned()
            },
            confirmed: Mutex::default(),
            handshakes: Mutex::default(),
            exposure: std::sync::RwLock::new(Arc::new(exposure)),
            events: super::events::Bus::default(),
        })))
    }

    pub(super) fn exposure(&self) -> Arc<super::exposure::Exposure> {
        Arc::clone(&self.0.exposure.read_or_recover())
    }

    pub(super) fn public_urls(&self) -> Vec<String> {
        self.0.public_urls.read_or_recover().clone()
    }

    /// Applies changes made from the page without restarting the server.
    pub(super) fn reload_exposure(&self) -> Result<(), String> {
        let dd = crate::repo::DataDir::open(&self.0.data_root).map_err(|e| e.to_string())?;
        let exposure = super::exposure::Exposure::from_config(
            &dd.config.public_urls,
            &dd.config.passkey_origins,
            dd.config.client_ip_header.as_deref(),
        )?;
        *self.0.public_urls.write_or_recover() = dd.config.public_urls;
        *self.0.exposure.write_or_recover() = Arc::new(exposure);
        Ok(())
    }

    pub(super) fn mark_confirmed(&self, session_csrf: &str) {
        let mut c = self.0.confirmed.lock_or_recover();
        c.retain(|_, at| at.elapsed() < CONFIRMATION_TTL);
        c.insert(session_csrf.to_owned(), std::time::Instant::now());
    }

    /// Seconds left of this browser session's admin mode (0 when it is not in it).
    pub(super) fn confirmed_secs_left(&self, session_csrf: &str) -> u64 {
        if session_csrf.is_empty() {
            return 0;
        }
        self.0
            .confirmed
            .lock_or_recover()
            .get(session_csrf)
            .map_or(0, |at| {
                CONFIRMATION_TTL.saturating_sub(at.elapsed()).as_secs()
            })
    }

    pub(super) fn drop_confirmed(&self, session_csrf: &str) {
        self.0.confirmed.lock_or_recover().remove(session_csrf);
    }

    pub(super) fn is_confirmed(&self, session_csrf: &str) -> bool {
        !session_csrf.is_empty()
            && self
                .0
                .confirmed
                .lock_or_recover()
                .get(session_csrf)
                .is_some_and(|at| at.elapsed() < CONFIRMATION_TTL)
    }

    pub async fn with_repo<T, F>(&self, f: F) -> ApiResult<T>
    where
        T: Send + 'static,
        F: FnOnce(&mut Repo) -> Result<T, RepoError> + Send + 'static,
    {
        let inner = self.0.clone();
        blocking(move || {
            let mut repo = inner.repo.lock_or_recover();
            f(&mut repo)
        })
        .await?
        .map_err(ApiError::from)
    }

    /// Runs a read-only closure on a blocking thread, without waiting for the writer.
    pub async fn with_read<T, F>(&self, f: F) -> ApiResult<T>
    where
        T: Send + 'static,
        F: FnOnce(&Repo) -> Result<T, RepoError> + Send + 'static,
    {
        let inner = self.0.clone();
        blocking(move || inner.readers.with(f))
            .await?
            .map_err(ApiError::from)
    }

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
                    let pid = r.require(&project, who, Access::Viewer)?;
                    let snap = r.resolve_in(pid, &reference)?;
                    let cached = inner.manifests.lock_or_recover().get(&snap);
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
        Self::read_manifest(inner, snap, manifest_id)
            .await
            .map(|m| (snap, m))
    }

    /// Checks no access: the caller has (an upload's base), or a share link's own checks were made.
    pub async fn snapshot_manifest(&self, snap: Hash) -> ApiResult<Arc<Manifest>> {
        let inner = self.0.clone();
        let found = self
            .with_read({
                let inner = inner.clone();
                move |r| {
                    if let Some(m) = inner.manifests.lock_or_recover().get(&snap) {
                        return Ok(Err(m));
                    }
                    Ok(Ok(r.snapshot(&snap)?.snapshot.manifest_id))
                }
            })
            .await?;
        match found {
            Err(cached) => Ok(cached),
            Ok(id) => Self::read_manifest(inner, snap, id).await,
        }
    }

    async fn read_manifest(
        inner: Arc<Inner>,
        snap: Hash,
        manifest_id: Hash,
    ) -> ApiResult<Arc<Manifest>> {
        blocking(move || {
            let bytes = inner
                .blobs
                .get(&manifest_id)
                .map_err(|e| ApiError::from(RepoError::from(e)))?;
            let manifest = Arc::new(
                Manifest::decode_stored(&bytes, &manifest_id)
                    .map_err(|e| ApiError::from(RepoError::from(e)))?,
            );
            inner
                .manifests
                .lock_or_recover()
                .insert(snap, manifest.clone());
            Ok(manifest)
        })
        .await?
    }

    pub fn blobs(&self) -> &dyn BlobStore {
        self.0.blobs.as_ref()
    }

    pub(crate) fn node(&self) -> &crate::identity::NodeKey {
        &self.0.node
    }

    pub(crate) fn node_name(&self) -> &str {
        &self.0.node_name
    }

    pub(crate) fn data_root(&self) -> &std::path::Path {
        &self.0.data_root
    }

    pub fn previews(&self) -> &PreviewService {
        &self.0.previews
    }

    pub(super) fn conversions(&self) -> &super::convert::Conversions {
        &self.0.conversions
    }

    pub(super) fn tmp_dir(&self) -> &std::path::Path {
        &self.0.tmp_dir
    }

    pub(crate) fn limiter(&self) -> std::sync::MutexGuard<'_, RateLimiter> {
        self.0.limiter.lock_or_recover()
    }

    /// The relying party for a browser here or elsewhere: a browser on this computer always uses
    /// the `localhost` one, so the passkeys it makes are the ones that can confirm changes here.
    pub(crate) fn webauthn_for(&self, browser: Browser) -> &Arc<::webauthn_rs::Webauthn> {
        match browser {
            Browser::OnThisComputer => &self.0.local_webauthn,
            Browser::Elsewhere => &self.0.webauthn,
        }
    }

    /// The rp_id a passkey made or used through `webauthn_for(browser)` belongs to.
    pub(crate) fn rp_id_for(&self, browser: Browser) -> &str {
        match browser {
            Browser::OnThisComputer => webauthn::LOCAL_RP_ID,
            Browser::Elsewhere => &self.0.rp_id,
        }
    }

    pub(crate) fn local_webauthn(&self) -> &Arc<::webauthn_rs::Webauthn> {
        &self.0.local_webauthn
    }

    pub(crate) fn ceremonies(&self) -> std::sync::MutexGuard<'_, webauthn::Ceremonies> {
        self.0.ceremonies.lock_or_recover()
    }

    /// Whether a browser on this request's host can use passkeys (its host is one the relying
    /// party was built for). Used only to decide whether to show the passkey button.
    pub(crate) fn passkey_host_allowed(&self, headers: &HeaderMap, browser: Browser) -> bool {
        let Some(host) = headers
            .get(header::HOST)
            .and_then(|v| v.to_str().ok())
            .map(|h| h.split(':').next().unwrap_or(h).to_ascii_lowercase())
        else {
            return false;
        };
        self.webauthn_for(browser)
            .get_allowed_origins()
            .iter()
            .any(|o| o.host_str().is_some_and(|h| h.eq_ignore_ascii_case(&host)))
    }
}
