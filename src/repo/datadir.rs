//! The on-disk data directory: layout, initialization, and the "never silently
//! create a fresh store" rule (the USB drive may simply be unplugged).

use serde::{Deserialize, Serialize};
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};

pub const DATA_DIR_ENV: &str = "STEMMA_DATA_DIR";

#[derive(Debug)]
pub enum DataDirError {
    NotInitialized(PathBuf),
    AlreadyInitialized(PathBuf),
    /// The store is there but a file it cannot do without is gone (`meta.db`).
    Damaged(PathBuf, &'static str),
    Locked(PathBuf),
    NoDataDir,
    BadConfig(String),
    Io(io::Error),
}

impl std::fmt::Display for DataDirError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotInitialized(p) => write!(
                f,
                "{} is not an initialized Stemma store. If it lives on an external drive, check that the drive is mounted. To create a new store run: stemma init --data-dir {}",
                p.display(),
                p.display()
            ),
            Self::AlreadyInitialized(p) => {
                write!(f, "{} already contains a Stemma store", p.display())
            }
            Self::Damaged(p, what) => write!(
                f,
                "{} is a Stemma store but its {what} is missing. Nothing was changed. Check that the \
                 whole drive copied over, or restore {what} from a backup of this store.",
                p.display()
            ),
            Self::Locked(p) => write!(
                f,
                "another Stemma process is using {} (LOCK is held)",
                p.display()
            ),
            Self::NoDataDir => write!(
                f,
                "no data directory: pass --data-dir, set {DATA_DIR_ENV}, or set data_dir in the user config file"
            ),
            Self::BadConfig(m) => write!(f, "bad config: {m}"),
            Self::Io(e) => write!(f, "I/O error: {e}"),
        }
    }
}

impl std::error::Error for DataDirError {}

impl From<io::Error> for DataDirError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

/// `<data_dir>/config.toml`: settings that belong to the store itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoreConfig {
    pub format_version: u32,
    /// Rehash chunks as they are served.
    #[serde(default)]
    pub verify_on_read: bool,
    /// Passkey (WebAuthn) relying-party id: the single hostname passkeys are bound to, e.g.
    /// `macmini.tailXXXX.ts.net`. A passkey works only from an origin whose host is this id (or a
    /// subdomain). Leave unset to disable passkeys for remote access; see `passkey_origins`.
    #[serde(default)]
    pub passkey_rp_id: Option<String>,
    /// Full origins browsers may present passkeys from, e.g. `https://macmini.tailXXXX.ts.net`.
    /// Each must be HTTPS (WebAuthn requires a secure context) and its host must match
    /// `passkey_rp_id` or be a subdomain of it. Passkeys are enabled only when `passkey_rp_id` is
    /// set and at least one origin is listed. `http://localhost:<port>` is always allowed in
    /// addition, so the server's own machine can use passkeys without any config.
    #[serde(default)]
    pub passkey_origins: Vec<String>,
    /// The most this store may hold, in bytes (the objects: chunks, manifests, versions). New
    /// data that would pass it is refused before anything is written; existing data is never
    /// removed because of it. Unset: only the drive's own free space limits growth.
    #[serde(default)]
    pub storage_limit_bytes: Option<u64>,
    /// The preview cache as a whole (thumbnails, waveforms, playback copies). Off: nothing new is
    /// made or built ahead; what is already cached is still served.
    #[serde(default = "yes")]
    pub previews_enabled: bool,
    /// Kinds of preview switched off one by one (see `preview::KINDS`). The two heavy ones, waveforms
    /// (ffmpeg decodes the whole file) and playback copies (a re-encode), start off; a store whose
    /// config says nothing gets the same.
    #[serde(default = "heavy_kinds")]
    pub previews_off: Vec<String>,
    /// The public addresses this node answers at, e.g. `https://node.sndbyte.link`, whatever sits
    /// in front of it (Cloudflare Tunnel, Caddy, `tailscale serve`). Each must be HTTPS. When any
    /// is listed, a request naming another host is refused (loopback, bare IP addresses and
    /// `.local` names still work), and a request for a listed address that did not arrive over
    /// HTTPS is sent there. Empty: any host name is answered, as before.
    #[serde(default)]
    pub public_urls: Vec<String>,
    /// The header the proxy in front writes each visitor's address into, e.g. `cf-connecting-ip`
    /// (Cloudflare), so login limits apply per visitor instead of to everyone at once. Trusted
    /// only on connections from this computer, where the proxy runs.
    #[serde(default)]
    pub client_ip_header: Option<String>,
}

fn yes() -> bool {
    true
}

fn heavy_kinds() -> Vec<String> {
    vec!["waveform".to_owned(), "audio".to_owned()]
}

/// What `stemma init` sets as the limit: 500 GB (decimal, as drives are sold), which leaves a
/// 1 TB USB drive room for backups, previews and the database.
pub const DEFAULT_STORAGE_LIMIT_BYTES: u64 = 500_000_000_000;

impl StoreConfig {
    /// Whether an explicit passkey relying party is configured (remote, HTTPS access). Even when
    /// this is false, the server still enables passkeys for `http://localhost` on its own machine.
    pub fn passkeys_configured(&self) -> bool {
        self.passkey_rp_id.as_ref().is_some_and(|id| !id.is_empty())
            && !self.passkey_origins.is_empty()
    }
}

impl Default for StoreConfig {
    fn default() -> Self {
        Self {
            format_version: 1,
            verify_on_read: false,
            passkey_rp_id: None,
            passkey_origins: Vec::new(),
            storage_limit_bytes: None,
            previews_enabled: true,
            previews_off: heavy_kinds(),
            public_urls: Vec::new(),
            client_ip_header: None,
        }
    }
}

#[derive(Debug)]
pub struct DataDir {
    root: PathBuf,
    pub config: StoreConfig,
}

impl DataDir {
    pub fn root(&self) -> &Path {
        &self.root
    }
    pub fn objects_dir(&self) -> PathBuf {
        self.root.join("objects")
    }
    pub fn tmp_dir(&self) -> PathBuf {
        self.root.join("tmp")
    }
    pub fn previews_dir(&self) -> PathBuf {
        self.root.join("previews")
    }
    pub fn db_path(&self) -> PathBuf {
        self.root.join("meta.db")
    }
    fn config_path(root: &Path) -> PathBuf {
        root.join("config.toml")
    }
    fn lock_path(&self) -> PathBuf {
        self.root.join("LOCK")
    }

    /// Creates a new store. The only code path that may create a data dir.
    /// Fails if the directory already holds a store.
    pub fn init(root: &Path) -> Result<Self, DataDirError> {
        if Self::config_path(root).exists() || root.join("meta.db").exists() {
            return Err(DataDirError::AlreadyInitialized(root.to_owned()));
        }
        let config = StoreConfig {
            storage_limit_bytes: Some(DEFAULT_STORAGE_LIMIT_BYTES),
            ..StoreConfig::default()
        };
        for sub in ["objects", "previews", "tmp"] {
            fs::create_dir_all(root.join(sub))?;
        }
        // The folder holds password hashes, session tokens, the node key and every stored file,
        // so keep other accounts out of it. (The mode of the folder governs what is inside.)
        crate::platform::set_mode(root, 0o700)?;
        // The database exists from the start, so a store without one is known to be damaged.
        crate::db::open(&root.join("meta.db"))
            .map_err(|e| DataDirError::BadConfig(format!("could not create meta.db: {e}")))?;
        // config.toml is written last: its presence marks the store as initialized.
        let text =
            toml::to_string_pretty(&config).map_err(|e| DataDirError::BadConfig(e.to_string()))?;
        fs::write(Self::config_path(root), text)?;
        File::create(root.join("LOCK"))?;
        Ok(Self {
            root: root.to_owned(),
            config,
        })
    }

    /// Opens an existing store. Never creates anything.
    pub fn open(root: &Path) -> Result<Self, DataDirError> {
        let cfg_path = Self::config_path(root);
        if !root.is_dir() || !cfg_path.is_file() || !root.join("objects").is_dir() {
            return Err(DataDirError::NotInitialized(root.to_owned()));
        }
        // Opening a missing database would quietly make an empty one: the store would come up
        // with no projects and no accounts.
        if !root.join("meta.db").is_file() {
            return Err(DataDirError::Damaged(root.to_owned(), "meta.db"));
        }
        let config: StoreConfig = toml::from_str(&fs::read_to_string(&cfg_path)?)
            .map_err(|e| DataDirError::BadConfig(e.to_string()))?;
        if config.format_version != 1 {
            return Err(DataDirError::BadConfig(format!(
                "unsupported store format_version {}",
                config.format_version
            )));
        }
        // Stores made before init tightened the folder: say so rather than change a layout the
        // owner may have set up on purpose (a service account, a shared drive).
        if crate::platform::is_shared(root) {
            // Once per process: the server opens the store again on some requests.
            log_warn_once!(
                "store",
                "{} can be read by other users on this computer; it holds password hashes and \
                 the node key. Run: chmod 700 {:?}",
                root.display(),
                root
            );
        }
        warn_if_owners_ignored(root);
        // tmp/ and previews/ are disposable; recreate if the drive lost them.
        fs::create_dir_all(root.join("tmp"))?;
        fs::create_dir_all(root.join("previews"))?;
        Ok(Self {
            root: root.to_owned(),
            config,
        })
    }

    /// Changes the storage limit (`None` removes it).
    pub fn set_storage_limit(&mut self, limit: Option<u64>) -> Result<(), DataDirError> {
        self.update_config(|c| c.storage_limit_bytes = limit)
    }

    /// Sets whether previews are made at all, and which kinds are switched off.
    pub fn set_previews(&mut self, enabled: bool, off: Vec<String>) -> Result<(), DataDirError> {
        self.update_config(|c| {
            c.previews_enabled = enabled;
            c.previews_off = off;
        })
    }

    /// Adds a public address (`https://host`, no path) to `public_urls` unless it is there already.
    /// Takes effect at the next start of `stemma serve`.
    pub fn add_public_url(&mut self, url: &str) -> Result<bool, DataDirError> {
        let url = url.trim().trim_end_matches('/').to_owned();
        let host = url.strip_prefix("https://").unwrap_or("");
        if host.is_empty()
            || !host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b".-:".contains(&b))
        {
            return Err(DataDirError::BadConfig(format!(
                "{url:?} must be https:// and a host name, with no path"
            )));
        }
        if self
            .config
            .public_urls
            .iter()
            .any(|u| u.trim_end_matches('/').eq_ignore_ascii_case(&url))
        {
            return Ok(false);
        }
        self.update_config(|c| c.public_urls.push(url))?;
        Ok(true)
    }

    /// Removes a public address from `public_urls`.
    pub fn remove_public_url(&mut self, url: &str) -> Result<bool, DataDirError> {
        let url = url.trim().trim_end_matches('/');
        let before = self.config.public_urls.len();
        let kept: Vec<String> = self
            .config
            .public_urls
            .iter()
            .filter(|u| !u.trim_end_matches('/').eq_ignore_ascii_case(url))
            .cloned()
            .collect();
        if kept.len() == before {
            return Ok(false);
        }
        self.update_config(|c| c.public_urls = kept)?;
        Ok(true)
    }

    /// Sets the header the proxy in front writes each visitor's address into (`None` clears it).
    pub fn set_client_ip_header(&mut self, header: Option<String>) -> Result<(), DataDirError> {
        let header = header
            .map(|h| h.trim().to_ascii_lowercase())
            .filter(|h| !h.is_empty());
        if let Some(h) = &header {
            if !h.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
                return Err(DataDirError::BadConfig(format!(
                    "{h:?} is not a header name"
                )));
            }
        }
        self.update_config(|c| c.client_ip_header = header)
    }

    /// Rewrites `config.toml` through a temporary file so a yanked drive never leaves a
    /// half-written config.
    fn update_config(&mut self, change: impl FnOnce(&mut StoreConfig)) -> Result<(), DataDirError> {
        let mut config = self.config.clone();
        change(&mut config);
        let text =
            toml::to_string_pretty(&config).map_err(|e| DataDirError::BadConfig(e.to_string()))?;
        let tmp = self.root.join("tmp").join("config.toml.new");
        {
            let mut f = File::create(&tmp)?;
            io::Write::write_all(&mut f, text.as_bytes())?;
            f.sync_all()?;
        }
        fs::rename(&tmp, Self::config_path(&self.root))?;
        self.config = config;
        Ok(())
    }

    /// Read-only check for `stemma status`. `Some(true)`: a server holds the store's lock.
    /// `Some(false)`: an initialized store nobody is serving. `None`: not an initialized store.
    /// Creates nothing and takes no lock.
    pub fn probe_serving(root: &Path) -> Option<bool> {
        if !root.is_dir() || !Self::config_path(root).is_file() || !root.join("objects").is_dir() {
            return None;
        }
        let Ok(lock) = File::open(root.join("LOCK")) else {
            return Some(false);
        };
        match lock.try_lock() {
            Ok(()) => Some(false),
            Err(fs::TryLockError::WouldBlock) => Some(true),
            Err(fs::TryLockError::Error(_)) => None,
        }
    }

    /// The address the last server bound to, as it recorded it after taking the lock. `None`
    /// when nothing is recorded (no server yet, or one from before this was written). Read from
    /// `LOCK.addr` first: Windows locks are mandatory, so `LOCK` itself cannot be read while a
    /// server holds it (and the tray then opened a remote node instead of this computer's).
    pub fn serving_addr(root: &Path) -> Option<std::net::SocketAddr> {
        ["LOCK.addr", "LOCK"]
            .iter()
            .filter_map(|f| fs::read_to_string(root.join(f)).ok())
            .find_map(|text| text.trim().parse().ok())
    }

    /// Records the bind address so `stemma status` can tell clients where the local web UI is:
    /// in the lock file (as older readers expect) and in `LOCK.addr` beside it, which nothing
    /// locks. Call only while holding the lock from [`Self::lock_exclusive`].
    pub fn record_serving(root: &Path, lock: &File, addr: std::net::SocketAddr) -> io::Result<()> {
        let line = format!("{addr}\n");
        let mut f = lock;
        lock.set_len(0)?;
        io::Seek::seek(&mut f, io::SeekFrom::Start(0))?;
        io::Write::write_all(&mut f, line.as_bytes())?;
        lock.sync_all()?;
        // Written beside and renamed into place, so a reader never sees half an address.
        let staged = root.join("LOCK.addr.tmp");
        fs::write(&staged, line)?;
        fs::rename(staged, root.join("LOCK.addr"))
    }

    /// Exclusive advisory lock; keep the returned file alive while serving.
    pub fn lock_exclusive(&self) -> Result<File, DataDirError> {
        let f = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.lock_path())?;
        match f.try_lock() {
            Ok(()) => Ok(f),
            Err(fs::TryLockError::WouldBlock) => Err(DataDirError::Locked(self.root.clone())),
            Err(fs::TryLockError::Error(e)) => Err(e.into()),
        }
    }
}

/// Resolution order: `--data-dir` flag, then `STEMMA_DATA_DIR`, then `data_dir`
/// in the user-level config file.
pub fn resolve_data_dir(
    flag: Option<PathBuf>,
    env: Option<String>,
    user_config: Option<&Path>,
) -> Result<PathBuf, DataDirError> {
    #[derive(Deserialize)]
    struct UserConfig {
        data_dir: Option<PathBuf>,
    }
    if let Some(p) = flag {
        return Ok(p);
    }
    if let Some(p) = env.filter(|s| !s.is_empty()) {
        return Ok(PathBuf::from(p));
    }
    if let Some(path) = user_config.filter(|p| p.is_file()) {
        let cfg: UserConfig = toml::from_str(&fs::read_to_string(path)?)
            .map_err(|e| DataDirError::BadConfig(format!("{}: {e}", path.display())))?;
        if let Some(p) = cfg.data_dir {
            return Ok(p);
        }
    }
    Err(DataDirError::NoDataDir)
}

/// Records `data_dir` in the user-level config file, so later commands, the background services
/// and the tray find the store without being told. Other keys in the file are kept.
///
/// An existing `data_dir` that names a different store is never replaced: two stores on one
/// computer is a choice for the person to make by editing the file, not something to undo quietly.
/// The file is written beside itself and renamed, so a reader never sees half of it.
pub fn remember_data_dir(config: &Path, data_dir: &Path) -> Result<(), DataDirError> {
    let mut table: toml::Table = match fs::read_to_string(config) {
        Ok(text) => text
            .parse()
            .map_err(|e| DataDirError::BadConfig(format!("{}: {e}", config.display())))?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => toml::Table::new(),
        Err(e) => return Err(e.into()),
    };
    let wanted = data_dir.to_string_lossy().into_owned();
    match table.get("data_dir").and_then(|v| v.as_str()) {
        Some(same) if same == wanted => return Ok(()),
        Some(other) => {
            return Err(DataDirError::BadConfig(format!(
                "{} already names {other} as the data directory; edit it by hand to change that",
                config.display()
            )))
        }
        None => {}
    }
    table.insert("data_dir".into(), toml::Value::String(wanted));
    let text = toml::to_string_pretty(&table).unwrap_or_default();
    crate::platform::replace_file(config, text.as_bytes())?;
    Ok(())
}

/// The warning for a store on a volume that ignores who owns its files, or `None`.
fn owners_ignored_warning(root: &Path, ignored: Option<bool>) -> Option<String> {
    (ignored == Some(true)).then(|| {
        format!(
            "{} is on a drive that ignores file ownership, so every account on this computer can \
             read the password hashes and the node key whatever their modes say. Run: sudo \
             diskutil enableOwnership <the drive> (docs/hosting.md, \"Own and encrypt the store drive\")",
            root.display()
        )
    })
}

/// Says once per process when the store's volume ignores ownership. The mount table is read
/// only the first time: the server opens the store again on some requests.
fn warn_if_owners_ignored(root: &Path) {
    static CHECKED: std::sync::Once = std::sync::Once::new();
    CHECKED.call_once(|| {
        // The mount table names real paths: `/tmp/x` is on the mount of `/private/tmp`.
        let real = crate::platform::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
        let ignored = crate::platform::volumes::ignores_ownership(&real);
        if let Some(msg) = owners_ignored_warning(root, ignored) {
            log_warn_once!("store", "{msg}");
        }
    });
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_store_on_a_drive_without_owners_is_warned_about() {
        let root = std::path::Path::new("/Volumes/Stemma/stemma");
        let msg = super::owners_ignored_warning(root, Some(true)).unwrap();
        assert!(msg.contains("/Volumes/Stemma/stemma") && msg.contains("enableOwnership"));
        assert_eq!(super::owners_ignored_warning(root, Some(false)), None);
        assert_eq!(super::owners_ignored_warning(root, None), None);
    }

    use super::*;

    #[test]
    fn remembering_the_data_dir_keeps_other_keys_and_never_swaps_stores() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("stemma/config.toml");
        let store = dir.path().join("music");
        remember_data_dir(&config, &store).unwrap();
        assert_eq!(resolve_data_dir(None, None, Some(&config)).unwrap(), store);
        // Same store again: fine, and nothing else in the file is lost.
        fs::write(
            &config,
            format!("other = 1\ndata_dir = {:?}\n", store.to_string_lossy()),
        )
        .unwrap();
        remember_data_dir(&config, &store).unwrap();
        assert!(fs::read_to_string(&config).unwrap().contains("other = 1"));
        // A different store is refused and the file is untouched.
        let before = fs::read_to_string(&config).unwrap();
        let err = remember_data_dir(&config, &dir.path().join("other-drive")).unwrap_err();
        assert!(err.to_string().contains("edit it by hand"), "{err}");
        assert_eq!(fs::read_to_string(&config).unwrap(), before);
        assert!(!config.with_extension("toml.new").exists());
    }

    #[test]
    fn heavy_previews_start_off_and_an_old_config_gets_the_same() {
        let old: StoreConfig = toml::from_str("format_version = 1\n").unwrap();
        assert!(old.previews_enabled);
        assert_eq!(old.previews_off, ["waveform", "audio"]);
        assert_eq!(StoreConfig::default().previews_off, old.previews_off);
        let set: StoreConfig = toml::from_str("format_version = 1\npreviews_off = []\n").unwrap();
        assert!(set.previews_off.is_empty(), "an explicit choice is kept");
    }

    #[test]
    fn open_refuses_missing_and_uninitialized() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("unplugged");
        assert!(matches!(
            DataDir::open(&missing),
            Err(DataDirError::NotInitialized(_))
        ));
        assert!(!missing.exists(), "open must not create the directory");

        let empty = dir.path().join("empty");
        fs::create_dir(&empty).unwrap();
        assert!(matches!(
            DataDir::open(&empty),
            Err(DataDirError::NotInitialized(_))
        ));
        assert_eq!(
            fs::read_dir(&empty).unwrap().count(),
            0,
            "open must not write"
        );
    }

    #[test]
    fn init_then_open_and_no_double_init() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("store");
        DataDir::init(&root).unwrap();
        let dd = DataDir::open(&root).unwrap();
        // A new store starts with the default limit; everything else is the plain default.
        assert_eq!(
            dd.config.storage_limit_bytes,
            Some(DEFAULT_STORAGE_LIMIT_BYTES)
        );
        assert_eq!(
            dd.config,
            StoreConfig {
                storage_limit_bytes: Some(DEFAULT_STORAGE_LIMIT_BYTES),
                ..StoreConfig::default()
            }
        );
        assert!(dd.objects_dir().is_dir() && dd.tmp_dir().is_dir() && dd.previews_dir().is_dir());
        assert!(matches!(
            DataDir::init(&root),
            Err(DataDirError::AlreadyInitialized(_))
        ));
    }

    #[test]
    fn a_store_whose_database_is_gone_is_refused_not_started_over() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("store");
        DataDir::init(&root).unwrap();
        let dd = DataDir::open(&root).unwrap();
        drop(crate::repo::Repo::open(&dd).unwrap());
        fs::remove_file(root.join("meta.db")).unwrap();
        for side in ["-wal", "-shm"] {
            let _ = fs::remove_file(root.join(format!("meta.db{side}")));
        }
        assert!(matches!(
            DataDir::open(&root),
            Err(DataDirError::Damaged(_, _))
        ));
        assert!(
            !root.join("meta.db").exists(),
            "open must not make a new one"
        );
    }

    #[test]
    fn a_new_store_has_its_database_from_the_start() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("store");
        DataDir::init(&root).unwrap();
        assert!(root.join("meta.db").is_file());
        DataDir::open(&root).unwrap();
    }

    #[test]
    fn the_limit_can_be_changed_cleared_and_survives_reopening() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("store");
        DataDir::init(&root).unwrap();
        let mut dd = DataDir::open(&root).unwrap();
        dd.set_storage_limit(Some(123)).unwrap();
        assert_eq!(
            DataDir::open(&root).unwrap().config.storage_limit_bytes,
            Some(123)
        );
        dd.set_storage_limit(None).unwrap();
        assert_eq!(
            DataDir::open(&root).unwrap().config.storage_limit_bytes,
            None
        );
        // An older config.toml without the field means "no limit", not a parse error.
        fs::write(root.join("config.toml"), "format_version = 1\n").unwrap();
        assert_eq!(
            DataDir::open(&root).unwrap().config.storage_limit_bytes,
            None
        );
    }

    #[test]
    fn lock_is_exclusive() {
        let dir = tempfile::tempdir().unwrap();
        let dd = DataDir::init(&dir.path().join("s")).unwrap();
        let first = dd.lock_exclusive().unwrap();
        assert!(matches!(dd.lock_exclusive(), Err(DataDirError::Locked(_))));
        drop(first);
        dd.lock_exclusive().unwrap();
    }

    /// `stemma status` and the tray read where the web UI is while the server holds the lock;
    /// on Windows the locked file itself cannot be read then.
    #[test]
    fn the_serving_address_is_readable_while_the_lock_is_held() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("s");
        let dd = DataDir::init(&root).unwrap();
        assert_eq!(DataDir::serving_addr(&root), None);
        let lock = dd.lock_exclusive().unwrap();
        let addr: std::net::SocketAddr = "127.0.0.1:8080".parse().unwrap();
        DataDir::record_serving(&root, &lock, addr).unwrap();
        assert_eq!(DataDir::serving_addr(&root), Some(addr));
        assert!(!root.join("LOCK.addr.tmp").exists());
        // A later server on another port replaces it.
        let other: std::net::SocketAddr = "127.0.0.1:9000".parse().unwrap();
        DataDir::record_serving(&root, &lock, other).unwrap();
        assert_eq!(DataDir::serving_addr(&root), Some(other));
    }

    #[test]
    fn resolution_order() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("user.toml");
        fs::write(&cfg, "data_dir = \"/from/config\"\n").unwrap();
        let p = |s: &str| PathBuf::from(s);

        let r = resolve_data_dir(Some(p("/flag")), Some("/env".into()), Some(&cfg)).unwrap();
        assert_eq!(r, p("/flag"));
        let r = resolve_data_dir(None, Some("/env".into()), Some(&cfg)).unwrap();
        assert_eq!(r, p("/env"));
        let r = resolve_data_dir(None, None, Some(&cfg)).unwrap();
        assert_eq!(r, p("/from/config"));
        assert!(matches!(
            resolve_data_dir(None, None, None),
            Err(DataDirError::NoDataDir)
        ));
    }
}

#[cfg(all(test, unix))]
mod permission_tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn a_new_store_is_owner_only() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("store");
        fs::create_dir(&root).unwrap();
        DataDir::init(&root).unwrap();
        let mode = fs::metadata(&root).unwrap().permissions().mode();
        assert_eq!(mode & 0o077, 0, "mode {mode:o}");
    }
}
