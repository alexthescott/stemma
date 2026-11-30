//! The few places where Stemma has to know which operating system it runs on: where per-user
//! config lives, how a real filesystem path is spelled and compared, and who the user is.
//! Everything else stays portable and calls these.

pub mod volumes;

use std::io;
use std::path::{Component, Path, PathBuf};

/// Seconds since the Unix epoch; 0 if the system clock is set before it.
pub fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Milliseconds since the Unix epoch; 0 if the system clock is set before it.
pub fn now_millis() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, millis)
}

/// A duration in whole milliseconds, saturating (a u64 of them is 584 million years).
pub fn millis(d: std::time::Duration) -> u64 {
    u64::try_from(d.as_millis()).unwrap_or(u64::MAX)
}

/// Flushes a folder's entries to disk. Best effort: Windows can't open folders for this.
pub fn sync_dir(dir: &Path) {
    #[cfg(unix)]
    if let Ok(d) = std::fs::File::open(dir) {
        let _ = d.sync_all();
    }
    #[cfg(not(unix))]
    let _ = dir;
}

/// Replaces `path` with `bytes` so a reader sees the old file or the new one, never half of either:
/// the bytes go to `<path>.new` beside it, reach the disk, and are then renamed over it. Creates
/// the parent folder if needed. For small files only (config, service definitions, status).
pub fn replace_file(path: &Path, bytes: &[u8]) -> io::Result<()> {
    use std::io::Write;
    let dir = path.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir)?;
    let mut staged_name = path.file_name().unwrap_or_default().to_owned();
    staged_name.push(".new");
    let staged = dir.join(staged_name);
    let written = std::fs::File::create(&staged)
        .and_then(|mut f| f.write_all(bytes).and_then(|()| f.sync_all()))
        .and_then(|()| std::fs::rename(&staged, path));
    if written.is_err() {
        let _ = std::fs::remove_file(&staged);
    }
    sync_dir(dir);
    written
}

/// The person's home folder (`$HOME`, or `%USERPROFILE%` on Windows), or the filesystem root if neither is set.
pub fn home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|v| !v.is_empty())
        .map_or_else(|| PathBuf::from("/"), PathBuf::from)
}

/// Base folder for per-user config: `$XDG_CONFIG_HOME`, else `%APPDATA%` (Windows), else
/// `~/.config`. Stemma's own folder is `<base>/stemma`.
pub fn config_base() -> Option<PathBuf> {
    let var = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty());
    var("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| var("APPDATA").map(PathBuf::from))
        .or_else(|| var("HOME").map(|h| PathBuf::from(h).join(".config")))
}

/// Per-user folder for logs and other local, non-roaming state: `%LOCALAPPDATA%\stemma` on
/// Windows, `~/Library/Logs` on macOS, `$XDG_STATE_HOME/stemma` or `~/.local/state/stemma` elsewhere.
pub fn log_dir() -> Option<PathBuf> {
    let var = |k: &str| {
        std::env::var_os(k)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    };
    if cfg!(windows) {
        var("LOCALAPPDATA").map(|d| d.join(crate::APP_NAME).join("logs"))
    } else if cfg!(target_os = "macos") {
        var("HOME").map(|h| h.join("Library/Logs"))
    } else {
        var("XDG_STATE_HOME")
            .or_else(|| var("HOME").map(|h| h.join(".local/state")))
            .map(|d| d.join(crate::APP_NAME))
    }
}

/// Where `stemma install` puts the program: `%LOCALAPPDATA%\\Programs\\stemma` on Windows, else
/// `~/.local/bin`. A folder of the person's own, so installing needs no administrator password.
pub fn install_dir() -> Option<PathBuf> {
    let var = |k: &str| {
        std::env::var_os(k)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    };
    if cfg!(windows) {
        var("LOCALAPPDATA").map(|d| d.join("Programs").join(crate::APP_NAME))
    } else {
        var("HOME").map(|h| h.join(".local/bin"))
    }
}

/// Opens a web address in the person's browser. Only `http` and `https`: the system's opener
/// also runs files and other kinds of address, and what reaches here may come from a file.
pub fn open_url(url: &str) -> io::Result<()> {
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "only web addresses can be opened",
        ));
    }
    let mut cmd = if cfg!(target_os = "macos") {
        let mut c = std::process::Command::new("open");
        c.arg(url);
        c
    } else if cfg!(windows) {
        let mut c = std::process::Command::new("rundll32");
        c.args(["url.dll,FileProtocolHandler", url]);
        c
    } else {
        let mut c = std::process::Command::new("xdg-open");
        c.arg(url);
        c
    };
    cmd.spawn().map(drop)
}

/// Per-user folder for data that can always be fetched again: `%LOCALAPPDATA%\\stemma\\cache` on
/// Windows, `~/Library/Caches/stemma` on macOS (not backed up), `$XDG_CACHE_HOME/stemma` or
/// `~/.cache/stemma` elsewhere.
pub fn cache_dir() -> Option<PathBuf> {
    let var = |k: &str| {
        std::env::var_os(k)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    };
    if cfg!(windows) {
        var("LOCALAPPDATA").map(|d| d.join(crate::APP_NAME).join("cache"))
    } else if cfg!(target_os = "macos") {
        var("HOME").map(|h| h.join("Library/Caches").join(crate::APP_NAME))
    } else {
        var("XDG_CACHE_HOME")
            .or_else(|| var("HOME").map(|h| h.join(".cache")))
            .map(|d| d.join(crate::APP_NAME))
    }
}

/// The login name, for default authors and device names: `$USER`, else `%USERNAME%`.
pub fn user_name() -> Option<String> {
    ["USER", "USERNAME"]
        .iter()
        .find_map(|k| std::env::var(k).ok().filter(|v| !v.is_empty()))
}

/// `fs::canonicalize`, but on Windows without the `\\?\` prefix whenever the plain form means the
/// same thing. The verbatim form is correct but surprises people (and other programs) when shown,
/// and it would never compare equal to the path someone types.
pub fn canonicalize(p: &Path) -> std::io::Result<PathBuf> {
    Ok(simplify(std::fs::canonicalize(p)?))
}

/// Drops a `\\?\` / `\\?\UNC\` prefix when the path is short enough and has no component the
/// plain Win32 form would change (trailing dots or spaces). A no-op elsewhere.
pub fn simplify(p: PathBuf) -> PathBuf {
    if !cfg!(windows) {
        return p;
    }
    let s = p.to_string_lossy();
    let (plain, verbatim_rest) = if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        (format!(r"\\{rest}"), rest)
    } else if let Some(rest) = s.strip_prefix(r"\\?\") {
        // Only drive-letter paths (`\\?\C:\...`); leave `\\?\Volume{...}` alone.
        let b = rest.as_bytes();
        if b.len() < 3 || !b[0].is_ascii_alphabetic() || b[1] != b':' || b[2] != b'\\' {
            return p;
        }
        (rest.to_owned(), rest)
    } else {
        return p;
    };
    let awkward = verbatim_rest
        .split('\\')
        .any(|c| c.ends_with('.') && c != "." && c != ".." || c.ends_with(' '));
    if plain.len() >= 248 || awkward || s.contains('/') {
        return p;
    }
    PathBuf::from(plain)
}

/// Capacity of the drive that holds a path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DiskSpace {
    pub total: u64,
    pub free: u64,
}

/// Total and free bytes of the filesystem holding `path`, or `None` if the OS won't say (an
/// unplugged drive, an unusual mount). Read-only.
pub fn disk_space(path: &Path) -> Option<DiskSpace> {
    disk_space_impl(path)
}

#[cfg(unix)]
fn disk_space_impl(path: &Path) -> Option<DiskSpace> {
    // `df -Pk` is POSIX and identical on macOS and Linux; it avoids a libc dependency and the
    // per-OS layout of `statvfs`.
    let out = std::process::Command::new("df")
        .args(["-Pk"])
        .arg(path)
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    parse_df(&String::from_utf8_lossy(&out.stdout))
}

/// Reads the last line of `df -Pk` output. The filesystem and mount names can contain spaces,
/// so the numbers are found by working back from the `NN%` column. Windows asks the OS directly,
/// but the parser's tests still run there.
#[cfg(any(unix, test))]
pub fn parse_df(text: &str) -> Option<DiskSpace> {
    let line = text.lines().rfind(|l| !l.trim().is_empty())?;
    let toks: Vec<&str> = line.split_whitespace().collect();
    let pct = toks.iter().rposition(|t| {
        t.len() > 1 && t.ends_with('%') && t[..t.len() - 1].bytes().all(|b| b.is_ascii_digit())
    })?;
    if pct < 3 {
        return None;
    }
    let total: u64 = toks[pct - 3].parse().ok()?;
    let free: u64 = toks[pct - 1].parse().ok()?;
    Some(DiskSpace {
        total: total.checked_mul(1024)?,
        free: free.checked_mul(1024)?,
    })
}

#[cfg(windows)]
fn disk_space_impl(path: &Path) -> Option<DiskSpace> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let (mut free_to_caller, mut total, mut free) = (0u64, 0u64, 0u64);
    // SAFETY: `wide` is NUL-terminated and the three out-pointers are valid for the call.
    let ok =
        unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut free_to_caller, &mut total, &mut free) };
    (ok != 0).then_some(DiskSpace {
        total,
        free: free_to_caller,
    })
}

#[cfg(not(any(unix, windows)))]
fn disk_space_impl(_path: &Path) -> Option<DiskSpace> {
    None
}

/// Drops a leading byte-order mark. Windows PowerShell pipes text to programs as UTF-8 *with* a
/// BOM, and Notepad can save one, so `'secret' | stemma init --password-stdin` would otherwise
/// store an invisible U+FEFF as the first character of the password.
pub fn strip_bom(s: &str) -> &str {
    s.strip_prefix('\u{feff}').unwrap_or(s)
}

/// One line from stdin, without a byte-order mark or the line ending (`\n` or `\r\n`).
pub fn read_stdin_line() -> std::io::Result<String> {
    use std::io::BufRead;
    let mut line = String::new();
    std::io::stdin().lock().read_line(&mut line)?;
    Ok(strip_bom(line.trim_end_matches(['\r', '\n'])).to_owned())
}

/// Whether two real filesystem paths name the same place. Case-insensitive on Windows and macOS
/// (their default filesystems are), exact elsewhere.
pub fn same_path(a: &Path, b: &Path) -> bool {
    key(a) == key(b)
}

/// True when `inner` is `outer` or inside it, comparing whole components with the platform's
/// case rule.
pub fn path_within(inner: &Path, outer: &Path) -> bool {
    let i = key(inner);
    let o = key(outer);
    i.len() >= o.len() && i[..o.len()] == o[..]
}

fn key(p: &Path) -> Vec<String> {
    let p = simplify(p.to_path_buf());
    p.components()
        .filter(|c| !matches!(c, Component::CurDir))
        .map(|c| {
            let s = c.as_os_str().to_string_lossy();
            if cfg!(any(windows, target_os = "macos")) {
                s.to_lowercase()
            } else {
                s.into_owned()
            }
        })
        .collect()
}

/// Whether an I/O error means "another program has this file open" (Windows sharing or lock
/// violation, or access denied, which is what a pending delete or an antivirus scan look like).
pub fn is_in_use(e: &std::io::Error) -> bool {
    cfg!(windows) && matches!(e.raw_os_error(), Some(5 | 32 | 33))
}

/// The text for an I/O error on a user's file: a Windows sharing or lock violation (another
/// program has the file open and lets nobody else read it) becomes a plain sentence.
pub fn io_text(e: &std::io::Error) -> String {
    if cfg!(windows) && matches!(e.raw_os_error(), Some(32 | 33)) {
        "it is open in another program that lets nobody else read it (a DAW or media player?). \
         Close it and run the same command again; nothing was changed"
            .to_owned()
    } else {
        e.to_string()
    }
}

/// Runs `op` and, while it fails because the file is in use by another program, retries with a
/// growing pause (about 5 seconds in total). Any other error, or the last one, is returned.
pub fn retry_in_use<T>(mut op: impl FnMut() -> std::io::Result<T>) -> std::io::Result<T> {
    const PAUSES_MS: [u64; 6] = [100, 250, 500, 1000, 1500, 2000];
    let mut i = 0;
    loop {
        match op() {
            Err(e) if is_in_use(&e) && i < PAUSES_MS.len() => {
                std::thread::sleep(std::time::Duration::from_millis(PAUSES_MS[i]));
                i += 1;
            }
            r => return r,
        }
    }
}

/// Windows: replaces the access list of `path` with one that lets only its owner (the user who
/// created it) in, and stops it inheriting anything from its folder. For secret files (sign-in
/// tokens, the node key) and their folder; the Windows counterpart of `chmod 600` / `700`.
/// Unix needs no counterpart: callers set the mode when creating the file.
#[cfg(not(unix))]
pub fn restrict_to_owner(path: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        win::restrict_to_owner(path)
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        Ok(())
    }
}

/// The first 12 bytes of an id for display, without panicking on text from another machine that
/// is shorter or has a multi-byte character at the cut.
pub fn short12(s: &str) -> &str {
    let mut end = s.len().min(12);
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// Unix: sets `path` to `mode` (0o700 for a folder of secrets, 0o600 for a file of them).
/// A no-op on Windows, where `restrict_to_owner` is the counterpart.
pub fn set_mode(path: &Path, mode: u32) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
    }
    #[cfg(not(unix))]
    {
        let _ = (path, mode);
        Ok(())
    }
}

/// Unix: true when group or others can read or enter `path`.
pub fn is_shared(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path).is_ok_and(|m| m.permissions().mode() & 0o077 != 0)
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        false
    }
}

#[cfg(windows)]
pub mod win {
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;
    use windows_sys::Win32::Foundation::{LocalFree, ERROR_SUCCESS};
    use windows_sys::Win32::Security::Authorization::{
        ConvertStringSecurityDescriptorToSecurityDescriptorW, SetNamedSecurityInfoW,
        SDDL_REVISION_1, SE_FILE_OBJECT,
    };
    use windows_sys::Win32::Security::{
        GetSecurityDescriptorDacl, ACL, DACL_SECURITY_INFORMATION,
        PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR,
    };

    pub fn wide(s: &std::ffi::OsStr) -> Vec<u16> {
        s.encode_wide().chain(std::iter::once(0)).collect()
    }

    pub fn restrict_to_owner(path: &Path) -> std::io::Result<()> {
        // Protected DACL (P) with one ACE: full access (FA) for the object's owner (OW);
        // folders pass it on to files and subfolders created inside them (OICI).
        let sddl = if path.is_dir() {
            "D:P(A;OICI;FA;;;OW)"
        } else {
            "D:P(A;;FA;;;OW)"
        };
        let sddl = wide(std::ffi::OsStr::new(sddl));
        let target = wide(path.as_os_str());
        // SAFETY: every pointer passed is valid for the call; the descriptor allocated by
        // ConvertString... is freed with LocalFree before returning, and the DACL pointer points
        // into it, so it is used only before that.
        unsafe {
            let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
            if ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                SDDL_REVISION_1,
                &mut sd,
                std::ptr::null_mut(),
            ) == 0
            {
                return Err(std::io::Error::last_os_error());
            }
            let mut present = 0;
            let mut defaulted = 0;
            let mut dacl: *mut ACL = std::ptr::null_mut();
            let got = GetSecurityDescriptorDacl(sd, &mut present, &mut dacl, &mut defaulted);
            let rc = if got == 0 {
                Err(std::io::Error::last_os_error())
            } else {
                let rc = SetNamedSecurityInfoW(
                    target.as_ptr(),
                    SE_FILE_OBJECT,
                    DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    dacl,
                    std::ptr::null(),
                );
                if rc == ERROR_SUCCESS {
                    Ok(())
                } else {
                    Err(std::io::Error::from_raw_os_error(rc.cast_signed()))
                }
            };
            LocalFree(sd as _);
            rc
        }
    }
}

/// Resolves when the process is asked to stop: Ctrl+C everywhere, plus on Windows the console
/// window being closed, the user logging off, or the machine shutting down (Windows gives a
/// process a few seconds after those, enough for a graceful server shutdown).
pub async fn shutdown_signal() {
    #[cfg(windows)]
    {
        use tokio::signal::windows;
        let (Ok(mut close), Ok(mut logoff), Ok(mut shutdown)) = (
            windows::ctrl_close(),
            windows::ctrl_logoff(),
            windows::ctrl_shutdown(),
        ) else {
            let _ = tokio::signal::ctrl_c().await;
            return;
        };
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = close.recv() => {}
            _ = logoff.recv() => {}
            _ = shutdown.recv() => {}
        }
    }
    #[cfg(not(windows))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replacing_a_file_leaves_only_the_new_contents() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("nested/config.toml");
        replace_file(&path, b"one").unwrap();
        replace_file(&path, b"two").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"two");
        let names: Vec<_> = std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, vec![std::ffi::OsString::from("config.toml")]);
    }

    #[test]
    fn df_output_is_read_even_with_spaces_in_names() {
        let mac = "Filesystem   1024-blocks      Used Available Capacity  Mounted on\n/dev/disk3s5   971350180 600000000 300000000    67%    /System/Volumes/Data\n";
        assert_eq!(
            parse_df(mac),
            Some(DiskSpace {
                total: 971_350_180 * 1024,
                free: 300_000_000 * 1024
            })
        );
        let odd = "Filesystem 1024-blocks Used Available Capacity Mounted on\nmap auto home 1000 400 600 40% /Volumes/My Drive\n";
        assert_eq!(
            parse_df(odd),
            Some(DiskSpace {
                total: 1000 * 1024,
                free: 600 * 1024
            })
        );
        assert_eq!(parse_df(""), None);
        assert_eq!(parse_df("nonsense without a percentage"), None);
    }

    #[test]
    fn the_drive_of_a_real_folder_reports_sane_numbers() {
        let d = tempfile::tempdir().unwrap();
        let s = disk_space(d.path()).expect("this platform reports disk space");
        assert!(s.total > 0 && s.free <= s.total);
    }

    #[test]
    fn user_config_is_under_the_app_folder() {
        // Whatever the platform, the base must resolve on a normal developer machine.
        assert!(config_base().is_some());
    }

    #[test]
    fn a_byte_order_mark_is_not_part_of_a_password() {
        assert_eq!(strip_bom("\u{feff}secret"), "secret");
        assert_eq!(strip_bom("secret"), "secret");
        // Only a leading one: a BOM inside is the user's own (odd) character.
        assert_eq!(strip_bom("se\u{feff}cret"), "se\u{feff}cret");
    }

    #[test]
    fn retry_returns_success_and_other_errors_straight_away() {
        let mut n = 0;
        let r = retry_in_use(|| {
            n += 1;
            Err::<(), _>(std::io::Error::new(std::io::ErrorKind::NotFound, "x"))
        });
        assert!(r.is_err());
        assert_eq!(n, 1, "a not-found error is not retried");
        assert_eq!(retry_in_use(|| Ok(7)).unwrap(), 7);
    }

    #[cfg(windows)]
    #[test]
    fn windows_paths_are_simplified_and_compared_without_case() {
        assert_eq!(
            simplify(PathBuf::from(r"\\?\C:\Music\Song")),
            PathBuf::from(r"C:\Music\Song")
        );
        assert_eq!(
            simplify(PathBuf::from(r"\\?\UNC\nas\share\x")),
            PathBuf::from(r"\\nas\share\x")
        );
        // A trailing dot only survives in verbatim form, so it stays verbatim.
        let dotted = PathBuf::from(r"\\?\C:\odd.\x");
        assert_eq!(simplify(dotted.clone()), dotted);
        let vol = PathBuf::from(r"\\?\Volume{1234}\x");
        assert_eq!(simplify(vol.clone()), vol);

        assert!(same_path(Path::new(r"C:\Music"), Path::new(r"c:\music")));
        assert!(same_path(
            Path::new(r"\\?\C:\Music"),
            Path::new(r"c:\music")
        ));
        assert!(path_within(
            Path::new(r"C:\Music\Song"),
            Path::new(r"c:\MUSIC")
        ));
        assert!(!path_within(
            Path::new(r"C:\Music2"),
            Path::new(r"C:\Music")
        ));
    }

    #[cfg(windows)]
    #[test]
    fn long_paths_really_work_on_disk() {
        let dir = tempfile::tempdir().unwrap();
        let mut p = dir.path().to_path_buf();
        for i in 0..12 {
            p.push(format!("folder-number-{i:02}-with-a-long-name"));
        }
        assert!(p.as_os_str().len() > 300);
        std::fs::create_dir_all(&p).unwrap();
        let f = p.join("take 3.wav");
        std::fs::write(&f, b"ok").unwrap();
        assert_eq!(std::fs::read(&f).unwrap(), b"ok");
    }
}
