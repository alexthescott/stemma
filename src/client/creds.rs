//! Where the client keeps its sign-ins: one small file in the user's config directory.
//!
//! The file holds API tokens (secrets), so it is written with mode 0600 via a temp file and an
//! atomic rename, and the client warns if it finds it readable by other users.

use super::error::{ClientError, ClientResult};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};

pub const CLIENT_DIR_ENV: &str = "STEMMA_CLIENT_DIR";
const FILE: &str = "credentials.toml";

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub user: String,
    pub token: String,
    pub device: String,
    pub expires_at: u64,
}

#[derive(Serialize, Deserialize, Default, Debug, PartialEq, Eq)]
pub struct Credentials {
    #[serde(default)]
    pub servers: BTreeMap<String, Entry>,
}

/// `$STEMMA_CLIENT_DIR`, else the platform config directory + `stemma`.
pub fn config_dir() -> ClientResult<PathBuf> {
    if let Some(d) = std::env::var_os(CLIENT_DIR_ENV).filter(|d| !d.is_empty()) {
        return Ok(PathBuf::from(d));
    }
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("APPDATA").map(PathBuf::from))
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .ok_or_else(|| {
            ClientError::Local(
                "cannot find a config directory (set HOME or STEMMA_CLIENT_DIR)".into(),
            )
        })?;
    Ok(base.join(crate::APP_NAME))
}

pub fn load(dir: &Path) -> ClientResult<Credentials> {
    let path = dir.join(FILE);
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Credentials::default()),
        Err(e) => {
            return Err(ClientError::local(
                format!("cannot read {}", path.display()),
                e,
            ))
        }
    };
    warn_if_shared(&path);
    toml::from_str(&text)
        .map_err(|e| ClientError::Local(format!("{} is not valid: {e}", path.display())))
}

#[cfg(unix)]
fn warn_if_shared(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    if let Ok(meta) = std::fs::metadata(path) {
        if meta.permissions().mode() & 0o077 != 0 {
            eprintln!(
                "WARNING: {} can be read by other users; run: chmod 600 {}",
                path.display(),
                path.display()
            );
        }
    }
}

#[cfg(not(unix))]
fn warn_if_shared(_path: &Path) {}

pub fn save(dir: &Path, creds: &Credentials) -> ClientResult<()> {
    let text = toml::to_string_pretty(creds).map_err(|e| ClientError::Local(e.to_string()))?;
    write_private(dir, FILE, &text)
}

/// Writes `dir/name` atomically (temp file, fsync, rename) with owner-only permissions.
pub fn write_private(dir: &Path, name: &str, text: &str) -> ClientResult<()> {
    let io = |what: &str, e: std::io::Error| ClientError::local(what, e);
    create_private_dir(dir).map_err(|e| io("cannot create the config directory", e))?;
    let tmp = dir.join(format!("{name}.tmp"));
    let mut file = private_file(&tmp).map_err(|e| io(&format!("cannot write {name}"), e))?;
    file.write_all(text.as_bytes())
        .and_then(|()| file.sync_all())
        .map_err(|e| io(&format!("cannot write {name}"), e))?;
    drop(file);
    std::fs::rename(&tmp, dir.join(name)).map_err(|e| io(&format!("cannot save {name}"), e))
}

#[cfg(unix)]
fn private_file(path: &Path) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)
}

#[cfg(not(unix))]
fn private_file(path: &Path) -> std::io::Result<std::fs::File> {
    std::fs::File::create(path)
}

#[cfg(unix)]
fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
}

#[cfg(not(unix))]
fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(user: &str, token: &str) -> Entry {
        Entry {
            user: user.into(),
            token: token.into(),
            device: "laptop".into(),
            expires_at: 1_800_000_000,
        }
    }

    #[test]
    fn round_trips_and_missing_file_is_empty() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("nested/stemma");
        assert_eq!(load(&cfg).unwrap(), Credentials::default());
        let mut c = Credentials::default();
        c.servers
            .insert("https://a.example".into(), entry("alex", "stm_aaa"));
        c.servers
            .insert("http://b.local:8090".into(), entry("sam", "stm_bbb"));
        save(&cfg, &c).unwrap();
        assert_eq!(load(&cfg).unwrap(), c);
        // Overwriting leaves no temp file behind.
        save(&cfg, &c).unwrap();
        let names: Vec<_> = std::fs::read_dir(&cfg)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        assert_eq!(names, vec!["credentials.toml".to_string()]);
    }

    #[cfg(unix)]
    #[test]
    fn secrets_are_only_readable_by_their_owner() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("stemma");
        let mut c = Credentials::default();
        c.servers
            .insert("https://a.example".into(), entry("alex", "stm_secret"));
        save(&cfg, &c).unwrap();
        let file_mode = std::fs::metadata(cfg.join("credentials.toml"))
            .unwrap()
            .permissions()
            .mode();
        let dir_mode = std::fs::metadata(&cfg).unwrap().permissions().mode();
        assert_eq!(file_mode & 0o777, 0o600);
        assert_eq!(dir_mode & 0o777, 0o700);
        // Re-saving over a loosened file tightens it again (the rename replaces it).
        std::fs::set_permissions(
            cfg.join("credentials.toml"),
            std::fs::Permissions::from_mode(0o644),
        )
        .unwrap();
        save(&cfg, &c).unwrap();
        let mode = std::fs::metadata(cfg.join("credentials.toml"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn a_corrupt_file_is_an_error_not_a_silent_reset() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("credentials.toml"), "servers = [not valid").unwrap();
        let err = load(dir.path()).unwrap_err();
        assert!(matches!(err, ClientError::Local(_)), "{err:?}");
        assert!(err.to_string().contains("not valid"), "{err}");
    }
}
