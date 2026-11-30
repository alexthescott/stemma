//! The services' log lines (`serve`, `watch`, `tray`): one format, local time with its offset, a
//! level, and the part of Stemma that is speaking. Everything goes to this process's stderr, which
//! launchd (or the Windows task) points at `stemma-<name>.log`; nothing ever leaves the computer.
//!
//! ```text
//! 2026-11-11T19:45:02-08:00 WARN [sync] another sync of this folder is already running (...)
//! ```
//!
//! What to log: anything refused or failed, background work starting and finishing, and slow
//! requests. Never tokens, cookies, passwords or request bodies. Quiet by default;
//! `STEMMA_LOG=debug` adds detail while chasing a bug.

use crate::locks::LockOrRecover;
use std::collections::HashSet;
use std::fmt;
use std::path::Path;
use std::sync::{Mutex, OnceLock};

// The macros come first: `macro_rules!` is only in scope below where it is written.
macro_rules! log_debug {
    ($component:expr, $($arg:tt)*) => {
        $crate::logging::write($crate::logging::Level::Debug, $component, format_args!($($arg)*))
    };
}

macro_rules! log_info {
    ($component:expr, $($arg:tt)*) => {
        $crate::logging::write($crate::logging::Level::Info, $component, format_args!($($arg)*))
    };
}

macro_rules! log_warn {
    ($component:expr, $($arg:tt)*) => {
        $crate::logging::write($crate::logging::Level::Warn, $component, format_args!($($arg)*))
    };
}

macro_rules! log_error {
    ($component:expr, $($arg:tt)*) => {
        $crate::logging::write($crate::logging::Level::Error, $component, format_args!($($arg)*))
    };
}

/// A warning written only the first time its text is seen in this process.
macro_rules! log_warn_once {
    ($component:expr, $($arg:tt)*) => {{
        let msg = format!($($arg)*);
        if $crate::logging::first_time(&msg) {
            $crate::logging::write($crate::logging::Level::Warn, $component, format_args!("{msg}"));
        }
    }};
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Debug,
    Info,
    Warn,
    Error,
}

impl Level {
    fn name(self) -> &'static str {
        match self {
            Level::Debug => "DEBUG",
            Level::Info => "INFO",
            Level::Warn => "WARN",
            Level::Error => "ERROR",
        }
    }

    fn parse(s: &str) -> Option<Level> {
        match s.trim().to_ascii_lowercase().as_str() {
            "debug" | "trace" => Some(Level::Debug),
            "info" => Some(Level::Info),
            "warn" | "warning" => Some(Level::Warn),
            "error" => Some(Level::Error),
            _ => None,
        }
    }
}

/// The quietest level written: `STEMMA_LOG`, else info.
fn threshold() -> Level {
    static T: OnceLock<Level> = OnceLock::new();
    *T.get_or_init(|| {
        std::env::var("STEMMA_LOG")
            .ok()
            .and_then(|v| Level::parse(&v))
            .unwrap_or(Level::Info)
    })
}

pub fn enabled(level: Level) -> bool {
    level >= threshold()
}

/// Writes one line. Use the macros (`log_info!` and friends) rather than calling this.
pub fn write(level: Level, component: &str, args: fmt::Arguments) {
    if !enabled(level) {
        return;
    }
    let line = format_line(
        &timestamp(crate::platform::now_secs()),
        level,
        component,
        args,
    );
    #[cfg(test)]
    if let Some(lines) = CAPTURED.lock_or_recover().as_mut() {
        lines.push(line.clone());
    }
    eprintln!("{line}");
}

pub fn format_line(ts: &str, level: Level, component: &str, args: fmt::Arguments) -> String {
    // One event per line, whatever the message holds, so the log can be read line by line.
    let msg = args.to_string().replace(['\r', '\n'], " ⏎ ");
    format!("{ts} {} [{component}] {msg}", level.name())
}

/// True the first time `key` is seen in this process. For warnings that would otherwise repeat on
/// every request (a loose folder permission, say).
pub fn first_time(key: &str) -> bool {
    static SEEN: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    SEEN.get_or_init(Default::default)
        .lock_or_recover()
        .insert(key.to_owned())
}

/// Whether a line of another stemma process's stderr is only a warning or a note (a log line
/// below ERROR, or an old-style `warning:` line), so the real reason for a failure is found.
pub fn is_not_the_reason(line: &str) -> bool {
    let line = line.trim();
    if line.is_empty() || line.starts_with("warning:") {
        return true;
    }
    let mut words = line.split(' ');
    let (Some(ts), Some(level)) = (words.next(), words.next()) else {
        return false;
    };
    looks_like_timestamp(ts) && matches!(level, "DEBUG" | "INFO" | "WARN")
}

fn looks_like_timestamp(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() >= 20 && b[4] == b'-' && b[7] == b'-' && b[10] == b'T' && b[13] == b':'
}

/// `"stemma serve"`: which command this process is, for lock holders and the log. Global options
/// (`--data-dir <dir>`) are skipped.
pub fn process_label() -> String {
    static L: OnceLock<String> = OnceLock::new();
    L.get_or_init(|| {
        let mut args = std::env::args().skip(1);
        let mut command = None;
        while let Some(a) = args.next() {
            if a == "--data-dir" {
                args.next();
            } else if !a.starts_with('-') {
                command = Some(a);
                break;
            }
        }
        match command {
            Some(c) => format!("{} {c}", crate::APP_NAME),
            None => crate::APP_NAME.to_owned(),
        }
    })
    .clone()
}

// ---- time ----------------------------------------------------------------------------------

/// `2026-11-11T19:45:02-08:00`: local time with its offset, so a line is never ambiguous. Falls
/// back to UTC (`...Z`) where the local zone can't be read.
pub fn timestamp(secs: u64) -> String {
    let (y, mo, d, h, mi, s, zone) = if let Some((y, mo, d, h, mi, s, off)) = local_parts(secs) {
        let sign = if off < 0 { '-' } else { '+' };
        let a = off.unsigned_abs();
        (
            y,
            mo,
            d,
            h,
            mi,
            s,
            format!("{sign}{:02}:{:02}", a / 3600, a / 60 % 60),
        )
    } else {
        let (y, mo, d, h, mi, s) = utc_parts(secs);
        (y, mo, d, h, mi, s, "Z".to_owned())
    };
    format!("{y:04}-{mo:02}-{d:02}T{h:02}:{mi:02}:{s:02}{zone}")
}

/// `19:44:58` in local time, for messages a person reads.
pub fn clock_time(secs: u64) -> String {
    let (_, _, _, h, mi, s, _) = local_parts(secs).unwrap_or_else(|| {
        let (y, mo, d, h, mi, s) = utc_parts(secs);
        (y, mo, d, h, mi, s, 0)
    });
    format!("{h:02}:{mi:02}:{s:02}")
}

type Parts = (i64, u32, u32, u32, u32, u32, i64);

#[cfg(unix)]
#[allow(clippy::useless_conversion)] // `tm_gmtoff` is a C long: i32 on 32-bit targets
fn local_parts(secs: u64) -> Option<Parts> {
    let t = libc::time_t::try_from(secs).ok()?;
    // SAFETY: `tm` is plain data, and localtime_r only writes into the struct it is given.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    let r = unsafe { libc::localtime_r(&t, &mut tm) };
    if r.is_null() {
        return None;
    }
    Some((
        i64::from(tm.tm_year) + 1900,
        u32::try_from(tm.tm_mon + 1).ok()?,
        u32::try_from(tm.tm_mday).ok()?,
        u32::try_from(tm.tm_hour).ok()?,
        u32::try_from(tm.tm_min).ok()?,
        u32::try_from(tm.tm_sec).ok()?,
        i64::from(tm.tm_gmtoff),
    ))
}

/// Windows: the time zone's rules for that date (so daylight saving is right for old lines too),
/// and the offset is how far the local wall clock is from UTC.
#[cfg(windows)]
#[expect(
    clippy::cast_possible_truncation,
    reason = "FILETIME holds the tick count as its two 32-bit halves"
)]
fn local_parts(secs: u64) -> Option<Parts> {
    use windows_sys::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows_sys::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
    // FILETIME counts 100 ns ticks from 1601-01-01; 11 644 473 600 s separate it from 1970.
    let ticks = secs.checked_add(11_644_473_600)?.checked_mul(10_000_000)?;
    let ft = FILETIME {
        dwLowDateTime: ticks as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    };
    // SAFETY: SYSTEMTIME is plain data; each call only reads its input and writes the struct it
    // is given. A null zone means the zone this computer is set to.
    let local = unsafe {
        let mut utc: SYSTEMTIME = std::mem::zeroed();
        let mut local: SYSTEMTIME = std::mem::zeroed();
        if FileTimeToSystemTime(&ft, &mut utc) == 0
            || SystemTimeToTzSpecificLocalTime(std::ptr::null(), &utc, &mut local) == 0
        {
            return None;
        }
        local
    };
    let (y, mo, d) = (
        i64::from(local.wYear),
        u32::from(local.wMonth),
        u32::from(local.wDay),
    );
    let (h, mi, s) = (
        u32::from(local.wHour),
        u32::from(local.wMinute),
        u32::from(local.wSecond),
    );
    let wall = days_from_civil(y, mo, d) * 86_400 + i64::from(h * 3600 + mi * 60 + s);
    let offset = wall - i64::try_from(secs).ok()?;
    Some((y, mo, d, h, mi, s, offset))
}

/// Days since 1970-01-01 of a calendar date (the inverse of [`utc_parts`]'s date).
#[cfg(any(windows, test))]
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let m = i64::from(m);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

#[cfg(not(any(unix, windows)))]
fn local_parts(_secs: u64) -> Option<Parts> {
    None
}

/// Calendar date and time of day in UTC (Howard Hinnant's days-to-civil):
/// `(year, month, day, hour, minute, second)`.
#[expect(
    clippy::cast_possible_wrap,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "u64 seconds are under 2^48 days, a day is 1..=31 and a month 1..=12"
)]
pub(crate) fn utc_parts(secs: u64) -> (i64, u32, u32, u32, u32, u32) {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + i64::from(m <= 2);
    (
        y,
        m,
        d,
        (rem / 3600) as u32,
        (rem / 60 % 60) as u32,
        (rem % 60) as u32,
    )
}

// ---- the log file --------------------------------------------------------------------------

/// Past this size, a service's log is set aside at startup so it never grows without end.
pub const MAX_LOG_BYTES: u64 = 5 * 1024 * 1024;

/// Called once when a service starts (`name` is `serve`, `watch` or `tray`): if its log has grown
/// past [`MAX_LOG_BYTES`], the old lines move to `stemma-<name>.log.1` (replacing an older one)
/// and the log starts empty. The file is truncated rather than replaced because launchd holds it
/// open (in append mode) for this process. Also makes the log readable by its owner only.
pub fn start_service_log(name: &str) {
    let Some(dir) = crate::platform::log_dir() else {
        return;
    };
    let path = dir.join(format!("{}-{name}.log", crate::APP_NAME));
    if let Err(e) = rotate_if_big(&path, MAX_LOG_BYTES) {
        log_warn!("log", "could not set aside the old log: {e}");
    }
}

/// Lines name folders and projects, so only their owner should read them.
fn owner_only(path: &Path) {
    #[cfg(unix)]
    let _ = crate::platform::set_mode(path, 0o600);
    #[cfg(not(unix))]
    let _ = crate::platform::restrict_to_owner(path);
}

pub fn rotate_if_big(path: &Path, max: u64) -> std::io::Result<bool> {
    let Ok(meta) = std::fs::metadata(path) else {
        return Ok(false);
    };
    owner_only(path);
    if meta.len() <= max {
        return Ok(false);
    }
    let mut old = path.as_os_str().to_owned();
    old.push(".1");
    let old = std::path::PathBuf::from(old);
    {
        let mut from = std::fs::File::open(path)?;
        let mut to = std::fs::File::create(&old)?;
        std::io::copy(&mut from, &mut to)?;
    }
    owner_only(&old);
    std::fs::OpenOptions::new()
        .write(true)
        .open(path)?
        .set_len(0)?;
    Ok(true)
}

// ---- tests ---------------------------------------------------------------------------------

#[cfg(test)]
static CAPTURED: Mutex<Option<Vec<String>>> = Mutex::new(None);

/// Starts collecting every line written from now on (by any test running at the same time, too),
/// so a test can check what was or was not logged.
#[cfg(test)]
pub fn capture() {
    let mut c = CAPTURED.lock_or_recover();
    c.get_or_insert_with(Vec::new);
}

/// Every line collected since [`capture`] was first called.
#[cfg(test)]
pub fn captured() -> Vec<String> {
    CAPTURED.lock_or_recover().clone().unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utc_dates_are_right_across_leap_years_and_month_ends() {
        assert_eq!(utc_parts(0), (1970, 1, 1, 0, 0, 0));
        assert_eq!(utc_parts(951_782_400), (2000, 2, 29, 0, 0, 0));
        assert_eq!(utc_parts(1_794_455_099), (2026, 11, 12, 3, 44, 59));
        assert_eq!(utc_parts(1_798_761_599), (2026, 12, 31, 23, 59, 59));
    }

    #[test]
    fn a_timestamp_always_carries_its_zone() {
        let t = timestamp(1_794_455_099);
        assert!(looks_like_timestamp(&t), "{t}");
        assert!(
            t.ends_with('Z') || t[19..].starts_with('+') || t[19..].starts_with('-'),
            "{t}"
        );
        assert_eq!(t.len(), if t.ends_with('Z') { 20 } else { 25 }, "{t}");
    }

    #[test]
    fn days_from_civil_undoes_utc_parts() {
        for secs in [0, 951_782_400, 1_794_455_099, 1_798_761_599, 4_102_444_800] {
            let (y, mo, d, h, mi, s) = utc_parts(secs);
            let back = days_from_civil(y, mo, d) * 86_400 + i64::from(h * 3600 + mi * 60 + s);
            assert_eq!(back, i64::try_from(secs).unwrap());
        }
    }

    /// Lines are in local time on every platform the services run on (Windows used to fall back
    /// to UTC), and the offset they carry is exactly the distance from UTC.
    #[cfg(any(unix, windows))]
    #[test]
    fn local_time_is_known_and_its_offset_is_right() {
        for secs in [1_794_455_099u64, 1_783_000_000] {
            let (y, mo, d, h, mi, s, off) = local_parts(secs).expect("the local zone is readable");
            assert!(off.abs() <= 14 * 3600, "{off}");
            let wall = days_from_civil(y, mo, d) * 86_400 + i64::from(h * 3600 + mi * 60 + s);
            assert_eq!(wall - off, i64::try_from(secs).unwrap());
            assert!(!timestamp(secs).ends_with('Z') || off == 0);
        }
    }

    #[test]
    fn one_event_is_one_line() {
        let l = format_line(
            "2026-11-11T19:45:02-08:00",
            Level::Warn,
            "sync",
            format_args!("first\nsecond"),
        );
        assert_eq!(l, "2026-11-11T19:45:02-08:00 WARN [sync] first ⏎ second");
        assert!(!l.contains('\n'));
    }

    #[test]
    fn warnings_and_notes_are_never_taken_for_the_reason() {
        assert!(is_not_the_reason(
            "warning: the store can be read by other users"
        ));
        assert!(is_not_the_reason(
            "2026-11-11T19:45:02-08:00 WARN [store] the store can be read"
        ));
        assert!(is_not_the_reason(
            "2026-11-11T19:45:02Z INFO [peer] pulling"
        ));
        assert!(!is_not_the_reason(
            "2026-11-11T19:45:02-08:00 ERROR [peer] not paired"
        ));
        assert!(!is_not_the_reason("error: this node is not paired with us"));
    }

    #[test]
    fn a_repeated_warning_is_kept_once() {
        assert!(first_time("logging-test-key"));
        assert!(!first_time("logging-test-key"));
        assert!(first_time("logging-test-other"));
    }

    #[test]
    fn levels_parse_and_order() {
        assert_eq!(Level::parse("DEBUG"), Some(Level::Debug));
        assert_eq!(Level::parse("warning"), Some(Level::Warn));
        assert_eq!(Level::parse("loud"), None);
        assert!(Level::Debug < Level::Info && Level::Warn < Level::Error);
    }

    #[test]
    fn a_big_log_is_set_aside_and_started_again() {
        let d = tempfile::tempdir().unwrap();
        let log = d.path().join("stemma-serve.log");
        std::fs::write(&log, "a".repeat(100)).unwrap();
        assert!(
            !rotate_if_big(&log, 1000).unwrap(),
            "small logs are left alone"
        );
        assert_eq!(std::fs::metadata(&log).unwrap().len(), 100);
        assert!(rotate_if_big(&log, 50).unwrap());
        assert_eq!(std::fs::metadata(&log).unwrap().len(), 0);
        assert_eq!(
            std::fs::read_to_string(d.path().join("stemma-serve.log.1")).unwrap(),
            "a".repeat(100)
        );
        assert!(!rotate_if_big(&d.path().join("missing.log"), 1).unwrap());
    }
}
