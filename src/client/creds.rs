//! Sign-ins hold API tokens, so the file is written 0600 via a temp file and an atomic rename,
//! and the client warns if other users can read it.

use super::error::{ClientError, ClientResult};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub const CLIENT_DIR_ENV: &str = "STEMMA_CLIENT_DIR";
const FILE: &str = "credentials.toml";

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default)]
pub struct Entry {
    pub user: String,
    pub token: String,
    pub device: String,
    pub expires_at: u64,
    /// The node's public key from sign-in: what says two addresses are one node. Absent for a
    /// sign-in older than that until the node is next reached.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node: Option<String>,
    /// Other addresses the node said it answers on, tried when the signed-in one does not.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub addresses: Vec<String>,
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
    let base = crate::platform::config_base().ok_or_else(|| {
        ClientError::Local("cannot find a config directory (set HOME or STEMMA_CLIENT_DIR)".into())
    })?;
    Ok(base.join(crate::APP_NAME))
}

/// Where this computer keeps what it can fetch again: `$STEMMA_CLIENT_DIR/cache`, else the
/// system's cache folder. `None` when there is none, and nothing is cached.
pub fn cache_dir() -> Option<PathBuf> {
    match std::env::var_os(CLIENT_DIR_ENV).filter(|d| !d.is_empty()) {
        Some(d) => Some(PathBuf::from(d).join("cache")),
        None => crate::platform::cache_dir(),
    }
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
    let mut creds: Credentials = toml::from_str(&text)
        .map_err(|e| ClientError::Local(format!("{} is not valid: {e}", path.display())))?;
    if uses_vault(dir) {
        for (server, entry) in &mut creds.servers {
            if entry.token.is_empty() {
                match vault::read(&vault_target(server)) {
                    Some(t) => entry.token = t,
                    None => log_warn!("creds", "no token for {server} in Credential Manager"),
                }
            }
        }
    }
    Ok(creds)
}

/// Windows keeps tokens in Credential Manager (DPAPI); the file keeps the rest with an empty
/// token. Only for the real config folder, so tests never touch the user's vault.
/// `STEMMA_CREDS=file` turns it off.
fn uses_vault(dir: &Path) -> bool {
    if !cfg!(windows)
        || std::env::var("STEMMA_CREDS").is_ok_and(|v| v == "file")
        || std::env::var_os(CLIENT_DIR_ENV).is_some_and(|d| !d.is_empty())
    {
        return false;
    }
    crate::platform::config_base()
        .is_some_and(|b| crate::platform::same_path(&b.join(crate::APP_NAME), dir))
}

fn vault_target(server: &str) -> String {
    format!("{}:{server}", crate::APP_NAME)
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

/// Held from `load` to `save` by whoever changes the sign-ins: the command line, the server and the
/// tray each do, and the later save would undo the earlier. Released when dropped.
pub fn lock(dir: &Path) -> ClientResult<std::fs::File> {
    let path = dir.join("credentials.lock");
    std::fs::create_dir_all(dir)
        .and_then(|()| {
            std::fs::OpenOptions::new()
                .create(true)
                .truncate(false)
                .write(true)
                .open(&path)
        })
        .and_then(|f| f.lock().map(|()| f))
        .map_err(|e| ClientError::local(format!("cannot lock {}", path.display()), e))
}

pub fn save(dir: &Path, creds: &Credentials) -> ClientResult<()> {
    if !uses_vault(dir) {
        let text = toml::to_string_pretty(creds).map_err(|e| ClientError::Local(e.to_string()))?;
        return write_private(dir, FILE, &text);
    }
    // Servers signed out of since the last save lose their stored token too.
    let before: Vec<String> = std::fs::read_to_string(dir.join(FILE))
        .ok()
        .and_then(|t| toml::from_str::<Credentials>(&t).ok())
        .map(|c| c.servers.into_keys().collect())
        .unwrap_or_default();
    let mut on_disk = Credentials::default();
    for (server, entry) in &creds.servers {
        // An empty token (one the vault could not give back) is never stored: Credential
        // Manager may hand an empty secret back as a null pointer. What the vault holds stays.
        if !entry.token.is_empty() {
            vault::write(&vault_target(server), &entry.user, &entry.token).map_err(|e| {
                ClientError::local("cannot store the sign-in in Windows Credential Manager", e)
            })?;
        }
        let mut e = entry.clone();
        e.token.clear();
        on_disk.servers.insert(server.clone(), e);
    }
    let text = toml::to_string_pretty(&on_disk).map_err(|e| ClientError::Local(e.to_string()))?;
    write_private(dir, FILE, &text)?;
    for gone in before.iter().filter(|s| !creds.servers.contains_key(*s)) {
        let _ = vault::delete(&vault_target(gone));
    }
    Ok(())
}

/// Generic credentials in Windows Credential Manager, named `stemma:<server>`.
#[cfg(windows)]
mod vault {
    use crate::platform::win::wide;
    use std::ffi::OsStr;
    use windows_sys::Win32::Security::Credentials::{
        CredDeleteW, CredFree, CredReadW, CredWriteW, CREDENTIALW, CRED_PERSIST_LOCAL_MACHINE,
        CRED_TYPE_GENERIC,
    };

    pub fn write(target: &str, user: &str, secret: &str) -> std::io::Result<()> {
        let mut t = wide(OsStr::new(target));
        let mut u = wide(OsStr::new(user));
        let mut blob = secret.as_bytes().to_vec();
        // SAFETY: CREDENTIALW is plain data; every pointer in it outlives the CredWriteW call.
        unsafe {
            let mut c: CREDENTIALW = std::mem::zeroed();
            c.Type = CRED_TYPE_GENERIC;
            c.TargetName = t.as_mut_ptr();
            c.UserName = u.as_mut_ptr();
            // Far below u32::MAX in practice; one that is not is refused by CredWriteW itself.
            c.CredentialBlobSize = u32::try_from(blob.len()).unwrap_or(u32::MAX);
            c.CredentialBlob = blob.as_mut_ptr();
            c.Persist = CRED_PERSIST_LOCAL_MACHINE;
            if CredWriteW(&c, 0) == 0 {
                return Err(std::io::Error::last_os_error());
            }
        }
        Ok(())
    }

    pub fn read(target: &str) -> Option<String> {
        let t = wide(OsStr::new(target));
        // SAFETY: on success CredReadW hands back a buffer we copy from and then free once.
        unsafe {
            let mut p: *mut CREDENTIALW = std::ptr::null_mut();
            if CredReadW(t.as_ptr(), CRED_TYPE_GENERIC, 0, &mut p) == 0 {
                return None;
            }
            let c = &*p;
            // An empty secret may come back as a null pointer, which `from_raw_parts` must
            // never be given, even for a length of 0.
            let bytes = if c.CredentialBlob.is_null() || c.CredentialBlobSize == 0 {
                Vec::new()
            } else {
                std::slice::from_raw_parts(c.CredentialBlob, c.CredentialBlobSize as usize).to_vec()
            };
            CredFree(p as _);
            String::from_utf8(bytes).ok().filter(|s| !s.is_empty())
        }
    }

    pub fn delete(target: &str) -> std::io::Result<()> {
        let t = wide(OsStr::new(target));
        // SAFETY: `t` is a valid NUL-terminated wide string for the call.
        if unsafe { CredDeleteW(t.as_ptr(), CRED_TYPE_GENERIC, 0) } == 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }
}

#[cfg(not(windows))]
mod vault {
    pub fn write(_: &str, _: &str, _: &str) -> std::io::Result<()> {
        Err(std::io::ErrorKind::Unsupported.into())
    }
    pub fn read(_: &str) -> Option<String> {
        None
    }
    pub fn delete(_: &str) -> std::io::Result<()> {
        Ok(())
    }
}

/// Writes `dir/name` atomically (temp file, fsync, rename) with owner-only permissions.
pub fn write_private(dir: &Path, name: &str, text: &str) -> ClientResult<()> {
    let io = |what: &str, e: std::io::Error| ClientError::local(what, e);
    create_private_dir(dir).map_err(|e| io("cannot create the config directory", e))?;
    let how = crate::platform::Atomic {
        private: true,
        ..Default::default()
    };
    crate::platform::write_atomic(&dir.join(name), text.as_bytes(), how)
        .map_err(|e| io(&format!("cannot write {name}"), e))
}

/// How old a temp file of [`write_private`] must be before [`sweep_stale_tmp`] removes it. A
/// write takes milliseconds, so one this old was left by a process that died mid-write.
pub const STALE_TMP_AGE: std::time::Duration = std::time::Duration::from_secs(24 * 60 * 60);

/// Whether `name` is a temp file [`write_private`] makes: `<name>.<pid>-<n>.tmp`.
fn is_write_private_tmp(name: &str) -> bool {
    let Some(stem) = name.strip_suffix(".tmp") else {
        return false;
    };
    let Some((base, tag)) = stem.rsplit_once('.') else {
        return false;
    };
    let Some((pid, n)) = tag.split_once('-') else {
        return false;
    };
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    !base.is_empty() && digits(pid) && digits(n)
}

/// Removes temp files [`write_private`] left in `dir` (an interrupted write) that are older than
/// `older_than`. Only touches plain files named like its temp files; anything it cannot read or
/// remove is left alone. Returns how many it removed.
pub fn sweep_stale_tmp(dir: &Path, older_than: std::time::Duration) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let now = std::time::SystemTime::now();
    let mut removed = 0;
    for entry in entries.flatten() {
        let name = entry.file_name();
        if !name.to_str().is_some_and(is_write_private_tmp) {
            continue;
        }
        let Ok(meta) = entry.metadata() else { continue };
        let age = meta
            .modified()
            .ok()
            .and_then(|m| now.duration_since(m).ok());
        if meta.is_file()
            && age.is_some_and(|a| a >= older_than)
            && std::fs::remove_file(entry.path()).is_ok()
        {
            removed += 1;
        }
    }
    removed
}

#[cfg(unix)]
pub(crate) fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
}

#[cfg(not(unix))]
pub(crate) fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    let existed = dir.is_dir();
    std::fs::create_dir_all(dir)?;
    if !existed {
        crate::platform::restrict_to_owner(dir)?;
    }
    Ok(())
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
            ..Default::default()
        }
    }

    #[test]
    fn sign_ins_made_at_the_same_time_are_all_kept() {
        let dir = tempfile::tempdir().unwrap();
        std::thread::scope(|s| {
            for n in 0..8 {
                let cfg = dir.path();
                s.spawn(move || {
                    let _held = lock(cfg).unwrap();
                    let mut all = load(cfg).unwrap();
                    all.servers
                        .insert(format!("https://{n}.example"), entry("alex", "stm"));
                    std::thread::sleep(std::time::Duration::from_millis(5));
                    save(cfg, &all).unwrap();
                });
            }
        });
        assert_eq!(load(dir.path()).unwrap().servers.len(), 8);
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

    #[test]
    fn writers_at_the_same_moment_do_not_collide() {
        let dir = tempfile::tempdir().unwrap();
        std::thread::scope(|s| {
            for i in 0..8 {
                let d = dir.path();
                s.spawn(move || {
                    for j in 0..25 {
                        write_private(d, "x.toml", &format!("{i}-{j}")).unwrap();
                    }
                });
            }
        });
        let left: Vec<_> = std::fs::read_dir(dir.path()).unwrap().flatten().collect();
        assert_eq!(left.len(), 1, "temp files left behind: {left:?}");
        assert!(std::fs::read_to_string(dir.path().join("x.toml"))
            .unwrap()
            .contains('-'));
    }

    #[test]
    fn sweep_removes_only_old_interrupted_temp_files() {
        use std::time::{Duration, SystemTime};
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        let file = |name: &str, age_hours: u64| {
            let path = d.join(name);
            std::fs::write(&path, "x").unwrap();
            let when = SystemTime::now() - Duration::from_secs(age_hours * 3600);
            std::fs::File::options()
                .write(true)
                .open(&path)
                .unwrap()
                .set_modified(when)
                .unwrap();
        };
        file("cache-abc.json.4242-7.tmp", 48); // interrupted, old: goes
        file("links.toml.1-0.tmp", 25); // any write_private file, old: goes
        file("cache-def.json.4242-8.tmp", 1); // may still be being written: stays
        file("cache-abc.json", 48); // the real file: stays
        file("notes.tmp", 48); // not ours: stays
        file("cache.json.12-x.tmp", 48); // not ours: stays
        std::fs::create_dir(d.join("dir.toml.1-2.tmp")).unwrap(); // a directory: stays

        assert_eq!(sweep_stale_tmp(d, STALE_TMP_AGE), 2);
        let mut left: Vec<_> = std::fs::read_dir(d)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        left.sort();
        assert_eq!(
            left,
            [
                "cache-abc.json",
                "cache-def.json.4242-8.tmp",
                "cache.json.12-x.tmp",
                "dir.toml.1-2.tmp",
                "notes.tmp"
            ]
        );
        assert_eq!(sweep_stale_tmp(&d.join("gone"), STALE_TMP_AGE), 0);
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

    /// `icacls` lists one ACE per line; inherited ones end in `(I)`.
    #[cfg(windows)]
    fn aces(path: &Path) -> Vec<String> {
        let out = std::process::Command::new("icacls")
            .arg(path)
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout).replace(&*path.to_string_lossy(), "");
        text.lines()
            .map(str::trim)
            .filter(|l| l.contains(":(") && !l.starts_with("Successfully"))
            .map(str::to_owned)
            .collect()
    }

    #[cfg(windows)]
    #[test]
    fn secrets_are_only_readable_by_this_person_on_windows() {
        let me = std::env::var("USERNAME").unwrap().to_lowercase();
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("stemma");
        let mut c = Credentials::default();
        c.servers
            .insert("https://a.example".into(), entry("alex", "stm_secret"));
        save(&cfg, &c).unwrap();
        // Not the default vault folder, so the token stays in the file.
        assert_eq!(load(&cfg).unwrap(), c);
        for p in [cfg.join("credentials.toml"), cfg.clone()] {
            let a = aces(&p);
            // Both are this person; why two: `platform::win::restrict_to_owner`.
            assert_eq!(a.len(), 2, "the owner and this person: {a:?}");
            assert!(a[0].starts_with("OWNER RIGHTS:"), "{a:?}");
            assert!(a[1].to_lowercase().contains(&format!("\\{me}:")), "{a:?}");
            assert!(
                !a.iter().any(|e| e.contains("(I)")),
                "nothing inherited: {a:?}"
            );
        }
    }

    #[cfg(windows)]
    #[test]
    fn credential_manager_round_trip() {
        let target = format!("stemma-test:{}", std::process::id());
        vault::write(&target, "alex", "stm_vault").unwrap();
        assert_eq!(vault::read(&target).as_deref(), Some("stm_vault"));
        vault::write(&target, "alex", "stm_new").unwrap();
        assert_eq!(vault::read(&target).as_deref(), Some("stm_new"));
        vault::delete(&target).unwrap();
        assert_eq!(vault::read(&target), None);
    }

    #[test]
    fn test_folders_never_use_the_vault() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!uses_vault(dir.path()));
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
