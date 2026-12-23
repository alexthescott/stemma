pub mod clone;
pub mod volumes;

use std::io;
use std::path::{Component, Path, PathBuf};

/// 0 if the system clock is set before 1970.
pub fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// 0 if the system clock is set before 1970.
pub fn now_millis() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, millis)
}

/// Saturating.
pub fn millis(d: std::time::Duration) -> u64 {
    u64::try_from(d.as_millis()).unwrap_or(u64::MAX)
}

/// Flushes a folder's entries to disk. Best effort: Windows can't open folders for this.
pub fn sync_dir(dir: &Path) {
    #[cfg(test)]
    synced::note(dir);
    #[cfg(unix)]
    if let Ok(d) = std::fs::File::open(dir) {
        let _ = d.sync_all();
    }
    #[cfg(not(unix))]
    let _ = dir;
}

/// Flushes a finished file's bytes to disk.
pub fn sync_file(file: &Path) -> std::io::Result<()> {
    #[cfg(test)]
    synced::note(file);
    // Writable: Windows refuses to flush a handle opened for reading.
    std::fs::OpenOptions::new()
        .write(true)
        .open(file)?
        .sync_all()
}

/// How [`write_atomic`] treats the file.
#[derive(Clone, Copy, Default)]
pub struct Atomic<'a> {
    /// Owner-only (`0600`; an owner-only ACL on Windows) from the moment it exists.
    pub private: bool,
    /// No fsync of the file or the folder: for files rewritten often, where a lost write is
    /// replaced by the next one.
    pub quick: bool,
    /// Stage in this folder instead of beside `path`. It must be on the same filesystem.
    pub staging: Option<&'a Path>,
}

/// [`std::fs::rename`] onto a file that may be marked read-only (samples copied off a disc or out
/// of a zip). macOS and Linux replace one; Windows answers "access denied", as if it were in use.
pub fn rename_over(from: &Path, to: &Path) -> io::Result<()> {
    unmarked(to, || std::fs::rename(from, to))
}

/// [`std::fs::remove_file`] for a file that may be marked read-only.
pub fn remove_file(path: &Path) -> io::Result<()> {
    unmarked(path, || std::fs::remove_file(path))
}

/// [`std::fs::remove_dir`] for a folder that may be marked read-only, as Windows marks one that
/// was given an icon of its own.
pub fn remove_dir(path: &Path) -> io::Result<()> {
    unmarked(path, || std::fs::remove_dir(path))
}

/// [`std::fs::copy`] into a file that can then be written, flushed and replaced: Windows copies
/// the read-only mark along with the bytes.
pub fn copy_file(from: &Path, to: &Path) -> io::Result<u64> {
    let n = std::fs::copy(from, to)?;
    #[cfg(windows)]
    set_read_only(to, false)?;
    Ok(n)
}

/// Runs `op` with the read-only mark off `path`, and puts it back if `op` fails.
fn unmarked<T>(path: &Path, op: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
    #[cfg(windows)]
    {
        let marked = std::fs::symlink_metadata(path)
            .is_ok_and(|m| !m.is_symlink() && m.permissions().readonly());
        if marked {
            set_read_only(path, false)?;
            return op().inspect_err(|_| drop(set_read_only(path, true)));
        }
    }
    #[cfg(not(windows))]
    let _ = path;
    op()
}

#[cfg(windows)]
fn set_read_only(path: &Path, on: bool) -> io::Result<()> {
    let mut p = std::fs::metadata(path)?.permissions();
    if p.readonly() == on {
        return Ok(());
    }
    p.set_readonly(on);
    std::fs::set_permissions(path, p)
}

/// A folder as a person gives it. On Windows: without the quotes that Explorer's "Copy as path"
/// and cmd's `set X="..."` leave around it, and with `D:` meaning that drive, not wherever this
/// program last was on it. Elsewhere a quote is a legal character, so nothing changes.
pub fn typed_path(p: &Path) -> PathBuf {
    if !cfg!(windows) {
        return p.to_owned();
    }
    let Some(s) = p.to_str() else {
        return p.to_owned();
    };
    let trimmed = s.trim();
    let t = trimmed.trim_matches('"');
    let b = t.as_bytes();
    let drive = b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':';
    if drive && b.len() == 2 {
        return PathBuf::from(format!("{t}\\"));
    }
    // A name of its own may start with a space; a drive or a share never does.
    if drive || t.starts_with('\\') || t.len() < trimmed.len() {
        PathBuf::from(t)
    } else {
        p.to_owned()
    }
}

/// Replaces `path` so a reader sees the old file or the new one, never half. The staging file is
/// `<name>.<pid>-<n>.tmp`, which is unique to this call because several processes may write one
/// file, and which `client::creds::sweep_stale_tmp` cleans up after a crash. Small files only.
pub fn write_atomic(path: &Path, bytes: &[u8], how: Atomic) -> io::Result<()> {
    use std::io::Write;
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let dir = path.parent().unwrap_or(Path::new("."));
    let stage_dir = how.staging.unwrap_or(dir);
    std::fs::create_dir_all(dir)?;
    std::fs::create_dir_all(stage_dir)?;
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let staged = stage_dir.join(format!("{name}.{}-{n}.tmp", std::process::id()));
    let written = if how.private {
        private_file(&staged, true)
    } else {
        std::fs::File::create(&staged)
    }
    .and_then(|mut f| {
        f.write_all(bytes)?;
        if !how.quick {
            f.sync_all()?;
        }
        Ok(())
    })
    .and_then(|()| std::fs::rename(&staged, path));
    if written.is_err() {
        let _ = std::fs::remove_file(&staged);
    }
    if !how.quick {
        sync_dir(dir);
    }
    written
}

/// [`write_atomic`] with the defaults: fsynced, readable as usual, staged beside the file.
pub fn replace_file(path: &Path, bytes: &[u8]) -> io::Result<()> {
    write_atomic(path, bytes, Atomic::default())
}

/// A file only its owner can read, for keys and tokens. `create_new` refuses a file that is
/// already there; otherwise it is emptied.
#[cfg(unix)]
pub fn private_file(path: &Path, create_new: bool) -> io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    let mut open = std::fs::OpenOptions::new();
    open.write(true).mode(0o600);
    if create_new {
        open.create_new(true);
    } else {
        open.create(true).truncate(true);
    }
    open.open(path)
}

/// Windows: created, then locked to its owner before anything is written into it.
#[cfg(not(unix))]
pub fn private_file(path: &Path, create_new: bool) -> io::Result<std::fs::File> {
    let mut open = std::fs::OpenOptions::new();
    open.write(true);
    if create_new {
        open.create_new(true);
    } else {
        open.create(true).truncate(true);
    }
    let f = open.open(path)?;
    restrict_to_owner(path)?;
    Ok(f)
}

/// The filesystem root if neither `$HOME` nor `%USERPROFILE%` is set.
pub fn home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|v| !v.is_empty())
        .map_or_else(|| PathBuf::from("/"), PathBuf::from)
}

/// Stemma's own folder is `<base>/stemma`.
pub fn config_base() -> Option<PathBuf> {
    let var = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty());
    var("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| var("APPDATA").map(PathBuf::from))
        .or_else(|| var("HOME").map(|h| PathBuf::from(h).join(".config")))
}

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

/// The person's own folder, so installing needs no administrator password.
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

/// Only `http(s)`: the system opener also runs files, and the address may come from a file.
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

/// Tells the person something in a window, for a program started without a terminal (the app,
/// a shortcut). Best effort: where there is no way to show one, it only prints.
pub fn alert(title: &str, text: &str) {
    eprintln!("{title}: {text}");
    // Passed as arguments, never inside the script text, so nothing in them is ever run.
    let shown = if cfg!(target_os = "macos") {
        std::process::Command::new("/usr/bin/osascript")
            .args([
                "-e",
                "on run argv",
                "-e",
                "display dialog (item 2 of argv) with title (item 1 of argv) buttons {\"OK\"} default button 1",
                "-e",
                "end run",
                title,
                text,
            ])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
    } else if cfg!(windows) {
        #[cfg(windows)]
        message_box(title, text);
        return;
    } else {
        std::process::Command::new("zenity")
            .args(["--info", "--title", title, "--text", text, "--no-markup"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
    };
    drop(shown);
}

#[cfg(windows)]
fn message_box(title: &str, text: &str) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONWARNING, MB_OK};
    let wide = |s: &str| -> Vec<u16> { s.encode_utf16().chain(std::iter::once(0)).collect() };
    let (title, text) = (wide(title), wide(text));
    // SAFETY: both are NUL-terminated UTF-16 buffers that outlive the call; no owner window.
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            text.as_ptr(),
            title.as_ptr(),
            MB_OK | MB_ICONWARNING,
        );
    }
}

/// Takes the "downloaded from the internet" mark off a copy of Stemma it has just installed, so
/// the background services can start it: the person already chose to open the download. A file
/// without the mark is left as it is. macOS only; a no-op elsewhere.
pub fn unquarantine(path: &Path) {
    if cfg!(target_os = "macos") {
        drop(
            std::process::Command::new("/usr/bin/xattr")
                .args(["-d", "com.apple.quarantine"])
                .arg(path)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status(),
        );
    }
}

/// Gives a copy of Stemma taken out of `Stemma.app` a signature of its own (ad hoc, as the app's
/// is): the app's seals it to the bundle, and outside it a strict check would call it modified.
/// macOS only; a no-op elsewhere, and for a copy that was never in a bundle.
pub fn sign_copy_from_app(path: &Path, from_bundle: bool) {
    if cfg!(target_os = "macos") && from_bundle {
        drop(
            std::process::Command::new("/usr/bin/codesign")
                .args(["--force", "--sign", "-", "--identifier", "app.stemma"])
                .arg(path)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status(),
        );
    }
}

/// A file's modification time in nanoseconds since the epoch (0 when the OS has none).
pub fn mtime_ns(meta: &std::fs::Metadata) -> u64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX))
}

/// Overrides [`cache_dir`], as `STEMMA_CLIENT_DIR` does the config directory.
pub const CACHE_DIR_ENV: &str = "STEMMA_CACHE_DIR";

/// Only for data that can always be fetched again: macOS does not back up `~/Library/Caches`.
pub fn cache_dir() -> Option<PathBuf> {
    let var = |k: &str| {
        std::env::var_os(k)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    };
    if let Some(dir) = var(CACHE_DIR_ENV) {
        Some(dir)
    } else if cfg!(windows) {
        var("LOCALAPPDATA").map(|d| d.join(crate::APP_NAME).join("cache"))
    } else if cfg!(target_os = "macos") {
        var("HOME").map(|h| h.join("Library/Caches").join(crate::APP_NAME))
    } else {
        var("XDG_CACHE_HOME")
            .or_else(|| var("HOME").map(|h| h.join(".cache")))
            .map(|d| d.join(crate::APP_NAME))
    }
}

pub fn user_name() -> Option<String> {
    ["USER", "USERNAME"]
        .iter()
        .find_map(|k| std::env::var(k).ok().filter(|v| !v.is_empty()))
}

/// Without Windows' `\\?\` prefix where the plain form means the same: a verbatim path never
/// equals the one someone types.
pub fn canonicalize(p: &Path) -> std::io::Result<PathBuf> {
    Ok(simplify(std::fs::canonicalize(p)?))
}

/// Keeps `\\?\` on a long path or one with a component the plain form would change (trailing dot
/// or space).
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DiskSpace {
    pub total: u64,
    pub free: u64,
}

/// `None` if the OS won't say (an unplugged drive, an unusual mount).
pub fn disk_space(path: &Path) -> Option<DiskSpace> {
    disk_space_impl(path)
}

#[cfg(unix)]
fn disk_space_impl(path: &Path) -> Option<DiskSpace> {
    // POSIX `df -Pk` is the same on macOS and Linux, unlike the per-OS layout of `statvfs`.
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

/// Names can contain spaces, so the numbers are found by working back from the `NN%` column.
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

/// Windows PowerShell pipes text as UTF-8 with a BOM (and Notepad saves one), which would
/// otherwise become a piped password's first character.
pub fn strip_bom(s: &str) -> &str {
    s.strip_prefix('\u{feff}').unwrap_or(s)
}

pub fn read_stdin_line() -> std::io::Result<String> {
    use std::io::BufRead;
    let mut line = String::new();
    std::io::stdin().lock().read_line(&mut line)?;
    Ok(strip_bom(line.trim_end_matches(['\r', '\n'])).to_owned())
}

/// Case-insensitive on Windows and macOS (as their default filesystems are), exact elsewhere.
pub fn same_path(a: &Path, b: &Path) -> bool {
    key(a) == key(b)
}

/// Compares whole components, with the platform's case rule.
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

/// Windows sharing or lock violation, or access denied (a pending delete or an antivirus scan).
pub fn is_in_use(e: &std::io::Error) -> bool {
    cfg!(windows) && matches!(e.raw_os_error(), Some(5 | 32 | 33))
}

pub fn io_text(e: &std::io::Error) -> String {
    if cfg!(windows) && matches!(e.raw_os_error(), Some(32 | 33)) {
        "it is open in another program that lets nobody else read it (a DAW or media player?). \
         Close it and run the same command again; nothing was changed"
            .to_owned()
    } else {
        e.to_string()
    }
}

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

/// Windows' `chmod 600`/`700` for secrets and their folder: an ACL for this person only, nothing
/// inherited.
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

/// Never panics on short text or a multi-byte character at the cut.
pub fn short12(s: &str) -> &str {
    let mut end = s.len().min(12);
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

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
    use windows_sys::Win32::Foundation::{CloseHandle, LocalFree, ERROR_SUCCESS};
    use windows_sys::Win32::Security::Authorization::{
        ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
        SetNamedSecurityInfoW, SDDL_REVISION_1, SE_FILE_OBJECT,
    };
    use windows_sys::Win32::Security::{
        GetSecurityDescriptorDacl, GetTokenInformation, TokenUser, ACL, DACL_SECURITY_INFORMATION,
        PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, TOKEN_QUERY, TOKEN_USER,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    pub fn wide(s: &std::ffi::OsStr) -> Vec<u16> {
        s.encode_wide().chain(std::iter::once(0)).collect()
    }

    /// `S-1-5-21-...` of the person this process runs as.
    fn current_user_sid() -> std::io::Result<String> {
        // SAFETY: the token handle is closed below; `buf` is aligned for TOKEN_USER and as long as
        // the call is told, and the SID it points at lives inside it; `text` is freed after use.
        unsafe {
            let mut token = std::ptr::null_mut();
            if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
                return Err(std::io::Error::last_os_error());
            }
            // TOKEN_USER and the longest SID there is (68 bytes).
            let mut buf = [0u64; 16];
            let mut used = 0;
            let ok = GetTokenInformation(token, TokenUser, buf.as_mut_ptr().cast(), 128, &mut used);
            let failed = std::io::Error::last_os_error();
            CloseHandle(token);
            if ok == 0 {
                return Err(failed);
            }
            let user = &*buf.as_ptr().cast::<TOKEN_USER>();
            let mut text = std::ptr::null_mut();
            if ConvertSidToStringSidW(user.User.Sid, &mut text) == 0 {
                return Err(std::io::Error::last_os_error());
            }
            let len = (0..).take_while(|&i| *text.add(i) != 0).count();
            let sid = String::from_utf16_lossy(std::slice::from_raw_parts(text, len));
            LocalFree(text.cast());
            Ok(sid)
        }
    }

    pub fn restrict_to_owner(path: &Path) -> std::io::Result<()> {
        // Protected DACL (P): full access (FA) for the object's owner (OW) and for this person;
        // folders pass it on to files and subfolders created inside them (OICI). Both, because
        // in an administrator's terminal the owner is the Administrators group, which the same
        // person's ordinary programs do not count as.
        let inherit = if path.is_dir() { "OICI" } else { "" };
        let me = current_user_sid()?;
        let sddl = format!("D:P(A;{inherit};FA;;;OW)(A;{inherit};FA;;;{me})");
        let sddl = wide(std::ffi::OsStr::new(&sddl));
        let target = wide(path.as_os_str());
        // SAFETY: pointers are valid for each call; `dacl` points into `sd`, which is used before
        // LocalFree frees it.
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

/// Ctrl+C, plus on Windows console close, log off and shutdown (which leave a few seconds).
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

/// What this thread flushed, for tests: nothing else shows that a flush was asked for.
#[cfg(test)]
pub mod synced {
    use std::cell::RefCell;
    use std::path::{Path, PathBuf};

    thread_local!(static SEEN: RefCell<Vec<PathBuf>> = const { RefCell::new(Vec::new()) });

    pub(super) fn note(path: &Path) {
        SEEN.with_borrow_mut(|s| s.push(path.to_owned()));
    }

    /// The paths flushed since the last call, in order.
    pub fn take() -> Vec<PathBuf> {
        SEEN.take()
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
    fn a_read_only_file_is_replaced_removed_and_copied_like_any_other() {
        let d = tempfile::tempdir().unwrap();
        let at = |n: &str| d.path().join(n);
        let read_only = |n: &str, data: &[u8]| {
            std::fs::write(at(n), data).unwrap();
            let mut p = std::fs::metadata(at(n)).unwrap().permissions();
            p.set_readonly(true);
            std::fs::set_permissions(at(n), p).unwrap();
        };
        read_only("a.wav", b"old");
        std::fs::write(at("tmp"), b"new").unwrap();
        rename_over(&at("tmp"), &at("a.wav")).unwrap();
        assert_eq!(std::fs::read(at("a.wav")).unwrap(), b"new");

        read_only("b.wav", b"bytes");
        assert_eq!(copy_file(&at("b.wav"), &at("c.wav")).unwrap(), 5);
        if cfg!(windows) {
            sync_file(&at("c.wav")).unwrap();
        }
        remove_file(&at("b.wav")).unwrap();
        assert!(!at("b.wav").exists());

        // A folder with an icon of its own carries the mark too.
        std::fs::create_dir(at("custom")).unwrap();
        #[cfg(windows)]
        set_read_only(&at("custom"), true).unwrap();
        remove_dir(&at("custom")).unwrap();
        assert!(!at("custom").exists());

        // A replacement that fails leaves the mark as it was.
        read_only("kept.wav", b"kept");
        assert!(rename_over(&at("missing"), &at("kept.wav")).is_err());
        assert!(std::fs::metadata(at("kept.wav"))
            .unwrap()
            .permissions()
            .readonly());
        remove_file(&at("kept.wav")).unwrap();
    }

    #[cfg(not(windows))]
    #[test]
    fn a_quote_is_part_of_a_name_where_the_system_allows_one() {
        assert_eq!(
            typed_path(Path::new("/m/\"live\"")),
            Path::new("/m/\"live\"")
        );
    }

    #[cfg(windows)]
    #[test]
    fn a_folder_is_understood_as_explorer_and_cmd_write_it() {
        for (typed, meant) in [
            (r#""C:\My Music\Song""#, r"C:\My Music\Song"),
            (r"  C:\My Music ", r"C:\My Music"),
            ("D:", r"D:\"),
            (r#""d:""#, r"d:\"),
            (r"C:\Music\", r"C:\Music\"),
            (r"..\Music", r"..\Music"),
            (" Music", " Music"),
        ] {
            assert_eq!(typed_path(Path::new(typed)), Path::new(meant), "{typed}");
        }
    }

    /// In an administrator's terminal the owner of a new file is a group the same person's
    /// ordinary programs are not in, so the person has to be named as well.
    #[cfg(windows)]
    #[test]
    fn a_private_file_names_the_person_and_nobody_else() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("secret");
        private_file(&path, true).unwrap();
        let out = std::process::Command::new("icacls")
            .arg(&path)
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout).to_lowercase();
        let me = std::env::var("USERNAME").unwrap().to_lowercase();
        assert!(text.contains(&format!("\\{me}:(f)")), "{text}");
        assert_eq!(text.matches(":(").count(), 2, "the owner and me: {text}");
        assert!(std::fs::read(&path).is_ok());
    }

    #[test]
    fn two_writers_of_one_file_never_share_a_staging_name() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("links.json");
        std::thread::scope(|s| {
            for i in 0..8 {
                let path = &path;
                s.spawn(move || {
                    for _ in 0..20 {
                        write_atomic(path, format!("{i}").as_bytes(), Atomic::default()).unwrap();
                    }
                });
            }
        });
        let left: Vec<_> = std::fs::read_dir(d.path()).unwrap().collect();
        assert_eq!(left.len(), 1, "no staging file is left behind");
    }

    #[cfg(unix)]
    #[test]
    fn a_private_write_is_owner_only_and_can_stage_elsewhere() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let (path, stage) = (d.path().join("entries/a.json"), d.path().join("tmp"));
        let how = Atomic {
            private: true,
            quick: true,
            staging: Some(&stage),
        };
        write_atomic(&path, b"x", how).unwrap();
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(std::fs::read_dir(&stage).unwrap().count(), 0);
    }

    #[test]
    fn a_private_file_can_be_refused_when_it_exists() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("k");
        private_file(&path, true).unwrap();
        assert!(private_file(&path, true).is_err());
        assert!(private_file(&path, false).is_ok());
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
