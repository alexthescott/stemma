//! The data directory: layout, initialization, and never silently creating a fresh store (the
//! drive may simply be unplugged).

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
    /// The drive's file system cannot hold a store safely (exFAT, FAT); the reason, for a person.
    Unsuitable(String),
    NoDataDir,
    BadConfig(String),
    Io(io::Error),
}

impl std::fmt::Display for DataDirError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotInitialized(p) => write!(
                f,
                "{} is not a Stemma store. If the store is on an external drive, check that the \
                 drive is plugged in (a drive that comes back under another name is found by \
                 itself once this store has been used). Only to start a new, empty store: \
                 stemma init --data-dir <an empty folder>",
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
            Self::Unsuitable(why) => f.write_str(why),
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

/// What follows `https://`, with the port if any.
fn https_host(url: &str) -> Option<&str> {
    url.strip_prefix("https://")
}

/// What [`DataDir::adopt_passkey_address`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PasskeyAddress {
    /// The address is now where passkeys are made (first remote address).
    Chosen,
    /// Added as one more origin under the passkey host already chosen.
    Added,
    Already,
    /// Passkeys stay bound to this other host; the address works with a password only.
    KeptOther(String),
    NotHttps,
}

impl PasskeyAddress {
    /// One line for a person, or none when nothing is worth saying.
    pub fn describe(&self, url: &str) -> Option<String> {
        match self {
            Self::Chosen | Self::Added => Some(format!(
                "passkeys now work at {url} (after the server restarts)"
            )),
            Self::KeptOther(host) => Some(format!(
                "passkeys stay bound to {host}; at {url} sign in with a password. (Changing the \
                 passkey host in config.toml makes passkeys made for {host} stop working.)"
            )),
            Self::Already | Self::NotHttps => None,
        }
    }
}

/// `<data_dir>/config.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoreConfig {
    pub format_version: u32,
    /// Rehash chunks as they are served.
    #[serde(default)]
    pub verify_on_read: bool,
    /// Store big files as copy-on-write clones where the file system allows, sharing disk space
    /// with the folder they came from. Off: always a separate copy, as chunks.
    #[serde(default = "yes")]
    pub clone_files: bool,
    /// The one hostname passkeys are bound to (or its subdomains). Unset: no remote passkeys.
    #[serde(default)]
    pub passkey_rp_id: Option<String>,
    /// HTTPS origins passkeys may come from, host matching `passkey_rp_id`. Needs `passkey_rp_id`;
    /// `http://localhost:<port>` is always allowed as well.
    #[serde(default)]
    pub passkey_origins: Vec<String>,
    /// Bytes of objects. New data past it is refused before anything is written; existing data is
    /// never removed because of it. Unset: no limit.
    #[serde(default)]
    pub storage_limit_bytes: Option<u64>,
    /// Off: nothing new is made or built ahead; what is already cached is still served.
    #[serde(default = "yes")]
    pub previews_enabled: bool,
    /// Kinds switched off (`preview::KINDS`). The heavy `waveform` and `audio` start off.
    #[serde(default = "heavy_kinds")]
    pub previews_off: Vec<String>,
    /// HTTPS only. When set, other host names are refused (loopback, bare IPs and `.local` still
    /// work) and plain HTTP to a listed address is redirected. Empty: any host is answered.
    #[serde(default)]
    pub public_urls: Vec<String>,
    /// Header the proxy writes each visitor's address into (per-visitor login limits). Trusted only
    /// on connections from this computer.
    #[serde(default)]
    pub client_ip_header: Option<String>,
}

fn yes() -> bool {
    true
}

fn heavy_kinds() -> Vec<String> {
    vec!["waveform".to_owned(), "audio".to_owned()]
}

/// 500 GB (decimal), which leaves a 1 TB drive room for backups, previews and the database.
pub const DEFAULT_STORAGE_LIMIT_BYTES: u64 = 500_000_000_000;

impl StoreConfig {
    /// Whether `passkey_rp_id` is set. Passkeys on `http://localhost` work regardless.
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
            clone_files: true,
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

    /// The only code path that may create a data dir. Fails if the directory already holds a store.
    pub fn init(root: &Path) -> Result<Self, DataDirError> {
        if Self::config_path(root).exists() || root.join("meta.db").exists() {
            return Err(DataDirError::AlreadyInitialized(root.to_owned()));
        }
        if let Some(why) = unsuitable_place(root) {
            return Err(DataDirError::Unsuitable(why.to_owned()));
        }
        let config = StoreConfig {
            storage_limit_bytes: Some(DEFAULT_STORAGE_LIMIT_BYTES),
            ..StoreConfig::default()
        };
        for sub in ["objects", "previews", "tmp"] {
            fs::create_dir_all(root.join(sub))?;
        }
        // Holds password hashes, tokens, the node key and every file: keep other accounts out.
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

    /// Whether the store's files are still there: a cheap look, for a server watching its drive.
    pub fn is_present(root: &Path) -> bool {
        Self::config_path(root).is_file()
            && root.join("objects").is_dir()
            && root.join("meta.db").is_file()
    }

    /// Never creates anything.
    pub fn open(root: &Path) -> Result<Self, DataDirError> {
        let cfg_path = Self::config_path(root);
        if !root.is_dir() || !cfg_path.is_file() || !root.join("objects").is_dir() {
            return Err(DataDirError::NotInitialized(root.to_owned()));
        }
        // Opening a missing database would silently create an empty store.
        if !root.join("meta.db").is_file() {
            return Err(DataDirError::Damaged(root.to_owned(), "meta.db"));
        }
        let config: StoreConfig = toml::from_str(&read_config(&cfg_path)?)
            .map_err(|e| DataDirError::BadConfig(e.to_string()))?;
        if config.format_version != 1 {
            return Err(DataDirError::BadConfig(format!(
                "unsupported store format_version {}",
                config.format_version
            )));
        }
        // Older stores may be shared on purpose (a service account, a shared drive): warn, don't
        // change.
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

    pub fn set_storage_limit(&mut self, limit: Option<u64>) -> Result<(), DataDirError> {
        self.update_config(|c| c.storage_limit_bytes = limit)
    }

    pub fn set_previews(&mut self, enabled: bool, off: Vec<String>) -> Result<(), DataDirError> {
        self.update_config(|c| {
            c.previews_enabled = enabled;
            c.previews_off = off;
        })
    }

    /// `url` is `https://host`, no path. Takes effect at the next start of `stemma serve`.
    pub fn add_public_url(&mut self, url: &str) -> Result<bool, DataDirError> {
        let url = url.trim().trim_end_matches('/').to_owned();
        let host = https_host(&url).unwrap_or("");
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

    /// Lets passkeys work at `url` (an `https://` address this node is reached at). With no
    /// passkey host yet, `url`'s host becomes it. A host already chosen is never changed: that
    /// would make every passkey made for it stop working.
    pub fn adopt_passkey_address(&mut self, url: &str) -> Result<PasskeyAddress, DataDirError> {
        let url = url.trim().trim_end_matches('/').to_owned();
        let Some(host) = https_host(&url)
            .map(|h| h.split(':').next().unwrap_or(h).to_ascii_lowercase())
            .filter(|h| !h.is_empty() && !h.contains('/'))
        else {
            return Ok(PasskeyAddress::NotHttps);
        };
        let Some(rp_id) = self.config.passkey_rp_id.clone().filter(|r| !r.is_empty()) else {
            self.update_config(|c| {
                c.passkey_rp_id = Some(host);
                c.passkey_origins = vec![url];
            })?;
            return Ok(PasskeyAddress::Chosen);
        };
        let under = host == rp_id || host.ends_with(&format!(".{rp_id}"));
        if !under {
            return Ok(PasskeyAddress::KeptOther(rp_id));
        }
        if self
            .config
            .passkey_origins
            .iter()
            .any(|o| o.trim_end_matches('/').eq_ignore_ascii_case(&url))
        {
            return Ok(PasskeyAddress::Already);
        }
        self.update_config(|c| c.passkey_origins.push(url))?;
        Ok(PasskeyAddress::Added)
    }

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
        let how = crate::platform::Atomic {
            staging: Some(&self.root.join("tmp")),
            ..Default::default()
        };
        crate::platform::write_atomic(&Self::config_path(&self.root), text.as_bytes(), how)?;
        self.config = config;
        Ok(())
    }

    /// `Some(true)`: a server holds the lock; `Some(false)`: initialized, not served; `None`: not a
    /// store. Creates nothing and takes no lock.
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

    /// `None` when nothing is recorded. Reads `LOCK.addr`: Windows locks are mandatory, so `LOCK`
    /// can't be read while a server holds it.
    pub fn serving_addr(root: &Path) -> Option<std::net::SocketAddr> {
        ["LOCK.addr", "LOCK"]
            .iter()
            .filter_map(|f| fs::read_to_string(root.join(f)).ok())
            .find_map(|text| text.trim().parse().ok())
    }

    /// Into the lock file (for older readers) and `LOCK.addr`, which nothing locks. Call only while
    /// holding the lock from [`Self::lock_exclusive`].
    pub fn record_serving(root: &Path, lock: &File, addr: std::net::SocketAddr) -> io::Result<()> {
        let line = format!("{addr}\n");
        let mut f = lock;
        lock.set_len(0)?;
        io::Seek::seek(&mut f, io::SeekFrom::Start(0))?;
        io::Write::write_all(&mut f, line.as_bytes())?;
        lock.sync_all()?;
        // Written beside and renamed into place, so a reader never sees half an address.
        crate::platform::replace_file(&root.join("LOCK.addr"), line.as_bytes())
    }

    /// Exclusive advisory lock; keep the returned file alive while serving.
    ///
    /// A lock just released can stay held for a moment by a child process this one was starting
    /// (it shares the handle until it runs its program), so a busy lock is tried again for half a
    /// second before the store is called in use.
    pub fn lock_exclusive(&self) -> Result<File, DataDirError> {
        const TRIES: u32 = 10;
        let f = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.lock_path())?;
        for attempt in 1..=TRIES {
            match f.try_lock() {
                Ok(()) => return Ok(f),
                Err(fs::TryLockError::WouldBlock) if attempt < TRIES => {
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
                Err(fs::TryLockError::WouldBlock) => break,
                Err(fs::TryLockError::Error(e)) => return Err(e.into()),
            }
        }
        Err(DataDirError::Locked(self.root.clone()))
    }
}

/// A config file a person may have edited. Windows PowerShell's `>` writes UTF-16, which would
/// otherwise read as "stream did not contain valid UTF-8" with no word about which file.
fn read_config(path: &Path) -> Result<String, DataDirError> {
    fs::read_to_string(path).map_err(|e| match e.kind() {
        io::ErrorKind::InvalidData => DataDirError::BadConfig(format!(
            "{} is not saved as UTF-8 text (Windows PowerShell's > writes UTF-16). Save it again \
             as UTF-8.",
            path.display()
        )),
        _ => DataDirError::Io(e),
    })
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
        return Ok(crate::platform::typed_path(&p));
    }
    if let Some(p) = env.filter(|s| !s.is_empty()) {
        return Ok(crate::platform::typed_path(Path::new(&p)));
    }
    if let Some(path) = user_config.filter(|p| p.is_file()) {
        let cfg: UserConfig = toml::from_str(&read_config(path)?)
            .map_err(|e| DataDirError::BadConfig(format!("{}: {e}", path.display())))?;
        if let Some(p) = cfg.data_dir {
            return Ok(p);
        }
    }
    Err(DataDirError::NoDataDir)
}

/// The store with node id `id` on a mounted drive, when `was` (where the user config says it is)
/// no longer holds it: the drive came back as `/Volumes/Stemma 1`, under another Windows letter,
/// or at another `/media` path. Looks for a folder of the same name, or `stemma`, at the top of
/// each drive in `mounts`. Only a store whose key files give exactly `id` is taken.
pub fn find_moved_store(id: &str, was: &Path, mounts: &[PathBuf]) -> Option<PathBuf> {
    let mut names = vec![std::ffi::OsString::from("stemma")];
    if let Some(n) = was.file_name() {
        names.insert(0, n.to_owned());
    }
    mounts
        .iter()
        .flat_map(|m| names.iter().map(move |n| m.join(n)))
        .filter(|p| p != was)
        .find(|p| {
            DataDir::open(p).is_ok() && crate::identity::stored_node_id(p).as_deref() == Some(id)
        })
}

/// The user config's record of which node its `data_dir` holds: `(data_dir, node_id)`.
pub fn remembered_store(config: &Path) -> Option<(PathBuf, Option<String>)> {
    let table: toml::Table = fs::read_to_string(config).ok()?.parse().ok()?;
    let dir = table.get("data_dir")?.as_str()?;
    let id = table
        .get("node_id")
        .and_then(|v| v.as_str())
        .map(str::to_owned);
    Some((PathBuf::from(dir), id))
}

/// Records which node `data_dir` holds, so the store can be found if its drive moves. Changes
/// nothing unless the config names `data_dir`.
pub fn remember_node_id(config: &Path, data_dir: &Path, id: &str) -> Result<(), DataDirError> {
    edit_user_config(config, |t| {
        if t.get("data_dir").and_then(|v| v.as_str()) != Some(&*data_dir.to_string_lossy()) {
            return false;
        }
        if t.get("node_id").and_then(|v| v.as_str()) == Some(id) {
            return false;
        }
        t.insert("node_id".into(), toml::Value::String(id.into()));
        true
    })
}

/// Points the user config at `to`, whatever it named before (a move or restore the person asked
/// for); the old `node_id` goes with the old path.
pub fn set_data_dir(config: &Path, to: &Path) -> Result<(), DataDirError> {
    if !config.is_file() {
        return remember_data_dir(config, to);
    }
    edit_user_config(config, |t| {
        t.insert(
            "data_dir".into(),
            toml::Value::String(to.to_string_lossy().into_owned()),
        );
        t.remove("node_id");
        true
    })
}

/// Points the user config at `to`, only if it still names `from`.
pub fn repoint_data_dir(config: &Path, from: &Path, to: &Path) -> Result<(), DataDirError> {
    edit_user_config(config, |t| {
        if t.get("data_dir").and_then(|v| v.as_str()) != Some(&*from.to_string_lossy()) {
            return false;
        }
        t.insert(
            "data_dir".into(),
            toml::Value::String(to.to_string_lossy().into_owned()),
        );
        true
    })
}

/// `change` says whether it changed anything; only then is the file rewritten.
fn edit_user_config(
    config: &Path,
    change: impl FnOnce(&mut toml::Table) -> bool,
) -> Result<(), DataDirError> {
    let mut table: toml::Table = fs::read_to_string(config)?
        .parse()
        .map_err(|e| DataDirError::BadConfig(format!("{}: {e}", config.display())))?;
    if change(&mut table) {
        write_config_table(config, &table)?;
    }
    Ok(())
}

/// Replaces `config` with `table`. A table that will not serialize is an error, never an empty file.
pub(crate) fn write_config_table(config: &Path, table: &toml::Table) -> Result<(), DataDirError> {
    let text = toml::to_string_pretty(table)
        .map_err(|e| DataDirError::BadConfig(format!("{}: {e}", config.display())))?;
    crate::platform::replace_file(config, text.as_bytes())?;
    Ok(())
}

/// Records `data_dir` in the user config, keeping other keys. Never replaces a `data_dir` naming a
/// different store (two stores is the person's call). Written beside and renamed.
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
    write_config_table(config, &table)
}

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

/// Once per process; the mount table is read only the first time.
/// Why the drive under `root` (or the nearest folder of it that exists) must not hold a store.
fn unsuitable_place(root: &Path) -> Option<&'static str> {
    let existing = root.ancestors().find(|p| p.exists())?;
    let real = crate::platform::canonicalize(existing).unwrap_or_else(|_| existing.to_path_buf());
    crate::platform::volumes::filesystem_of(&real)
        .as_deref()
        .and_then(crate::platform::volumes::unsuitable)
}

fn warn_if_owners_ignored(root: &Path) {
    static CHECKED: std::sync::Once = std::sync::Once::new();
    CHECKED.call_once(|| {
        // A store made before this was refused, or copied there: say so, but keep serving it.
        if let Some(why) = unsuitable_place(root) {
            log_warn_once!(
                "store",
                "{} is on a drive that is not safe for it: {why}",
                root.display()
            );
        }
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
    fn a_store_whose_drive_came_back_under_another_name_is_found_by_its_node_id() {
        let dir = tempfile::tempdir().unwrap();
        let (gone, renamed, other) = (
            dir.path().join("Stemma"),
            dir.path().join("Stemma 1"),
            dir.path().join("Spare"),
        );
        let store = renamed.join("stemma");
        fs::create_dir_all(&renamed).unwrap();
        let dd = DataDir::init(&store).unwrap();
        let id = crate::identity::NodeKey::load_or_create(&store, &dd.tmp_dir())
            .unwrap()
            .id();
        // A different store of the same name on another drive is not it.
        let decoy = other.join("stemma");
        fs::create_dir_all(&other).unwrap();
        let dd2 = DataDir::init(&decoy).unwrap();
        crate::identity::NodeKey::load_or_create(&decoy, &dd2.tmp_dir()).unwrap();

        let was = gone.join("stemma");
        let mounts = vec![other.clone(), renamed.clone()];
        assert_eq!(find_moved_store(&id, &was, &mounts), Some(store.clone()));
        assert_eq!(find_moved_store("not-this-node", &was, &mounts), None);
        assert_eq!(find_moved_store(&id, &was, &[other]), None);

        // The user config records the id, and is repointed only from the path it still names.
        let config = dir.path().join("cfg/config.toml");
        remember_data_dir(&config, &was).unwrap();
        remember_node_id(&config, &store, &id).unwrap();
        assert_eq!(
            remembered_store(&config),
            Some((was.clone(), None)),
            "not its data_dir"
        );
        remember_node_id(&config, &was, &id).unwrap();
        assert_eq!(
            remembered_store(&config),
            Some((was.clone(), Some(id.clone())))
        );
        repoint_data_dir(&config, &dir.path().join("elsewhere"), &store).unwrap();
        assert_eq!(remembered_store(&config).unwrap().0, was);
        repoint_data_dir(&config, &was, &store).unwrap();
        assert_eq!(remembered_store(&config), Some((store, Some(id))));
    }

    #[test]
    fn the_first_remote_address_becomes_the_passkey_host_and_never_moves() {
        let dir = tempfile::tempdir().unwrap();
        let mut dd = DataDir::init(&dir.path().join("s")).unwrap();
        let ts = "https://mini.tail1234.ts.net";
        assert_eq!(
            dd.adopt_passkey_address(ts).unwrap(),
            PasskeyAddress::Chosen
        );
        assert_eq!(
            dd.config.passkey_rp_id.as_deref(),
            Some("mini.tail1234.ts.net")
        );
        assert_eq!(
            dd.adopt_passkey_address(ts).unwrap(),
            PasskeyAddress::Already
        );
        assert!(matches!(
            dd.adopt_passkey_address("https://node.example.com").unwrap(),
            PasskeyAddress::KeptOther(h) if h == "mini.tail1234.ts.net"
        ));
        assert_eq!(
            dd.adopt_passkey_address("http://10.0.0.2:9000").unwrap(),
            PasskeyAddress::NotHttps
        );
        // Kept on disk, and readable by the passkey setup.
        let again = DataDir::open(dd.root()).unwrap();
        assert!(again.config.passkeys_configured());
        assert_eq!(again.config.passkey_origins, vec![ts.to_owned()]);
    }

    #[test]
    fn remembering_the_data_dir_keeps_other_keys_and_never_swaps_stores() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("stemma/config.toml");
        let store = dir.path().join("music");
        remember_data_dir(&config, &store).unwrap();
        assert_eq!(resolve_data_dir(None, None, Some(&config)).unwrap(), store);
        fs::write(
            &config,
            format!("other = 1\ndata_dir = {:?}\n", store.to_string_lossy()),
        )
        .unwrap();
        remember_data_dir(&config, &store).unwrap();
        assert!(fs::read_to_string(&config).unwrap().contains("other = 1"));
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

    #[test]
    fn a_lock_released_a_moment_later_is_still_taken() {
        let dir = tempfile::tempdir().unwrap();
        let dd = DataDir::init(&dir.path().join("s")).unwrap();
        let first = dd.lock_exclusive().unwrap();
        let holder = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(120));
            drop(first);
        });
        dd.lock_exclusive().unwrap();
        holder.join().unwrap();
    }

    /// On Windows the locked `LOCK` file can't be read while the server holds it.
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
