//! The per-folder sync lock: only one sync of a linked folder runs at a time (a manual run while
//! `watch` is going, say), and other processes can see that one is running.

use super::error::{ClientError, ClientResult};
use std::fs::{self, File};
use std::path::{Path, PathBuf};

/// Only one sync of a folder at a time (a manual run while `watch` is going, say).
/// Held by a sync of one linked folder: the sync lock, and a busy mark that other processes (the
/// tray, `watch`, the web page) can check. Both are released when this is dropped.
pub(crate) struct LinkLock {
    _link: File,
    _busy: File,
}

fn busy_path(cfg: &Path, id: &str) -> PathBuf {
    cfg.join(format!("link-{id}.busy"))
}

/// Who holds the lock, in a file of its own: Windows locks are mandatory, so nobody else could
/// read a note kept inside the locked file itself.
pub(super) fn holder_path(cfg: &Path, id: &str) -> PathBuf {
    cfg.join(format!("link-{id}.holder"))
}

/// How long a sync waits for another one of the same folder to finish before giving up. Long
/// enough to cover the tail of a sync that has just written its result (a plan page opened as a
/// bring-in finishes, say), short enough that nobody waits on a real long-running one.
const LOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

/// Takes the folder's sync lock for `what` ("a sync", "bringing in the node's version", ...),
/// waiting up to [`LOCK_WAIT`] for another holder to finish.
pub(crate) fn lock_link(cfg: &Path, id: &str, what: &str) -> ClientResult<LinkLock> {
    lock_link_waiting(cfg, id, what, LOCK_WAIT)
}

pub(super) fn lock_link_waiting(
    cfg: &Path,
    id: &str,
    what: &str,
    wait: std::time::Duration,
) -> ClientResult<LinkLock> {
    fs::create_dir_all(cfg)
        .map_err(|e| ClientError::local(format!("cannot create {}", cfg.display()), e))?;
    let open = |path: PathBuf, what: &str| {
        fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&path)
            .map_err(|e| ClientError::local(format!("cannot open the {what}"), e))
    };
    let lock_path = cfg.join(format!("link-{id}.lock"));
    let note_path = holder_path(cfg, id);
    let f = open(lock_path, "sync lock")?;
    let deadline = std::time::Instant::now() + wait;
    let mut waited = false;
    loop {
        match f.try_lock() {
            Ok(()) => break,
            Err(fs::TryLockError::WouldBlock) if std::time::Instant::now() < deadline => {
                if !waited {
                    log_info!("sync", "{what} is waiting for {}", holder_text(&note_path));
                    waited = true;
                }
                std::thread::sleep(std::time::Duration::from_millis(200));
            }
            Err(fs::TryLockError::WouldBlock) => {
                let msg = format!(
                    "another sync of this folder is already running ({})",
                    holder_text(&note_path)
                );
                log_warn!("sync", "{what} refused: {msg}");
                return Err(ClientError::Refused(msg));
            }
            Err(fs::TryLockError::Error(e)) => {
                return Err(ClientError::local("cannot lock this folder's sync", e))
            }
        }
    }
    // Say who holds it, for anyone refused while it is held. Only this holder writes it.
    let note = Holder {
        what: what.to_owned(),
        process: crate::logging::process_label(),
        pid: std::process::id(),
        started: crate::platform::now_secs(),
    };
    // Best effort: a note that cannot be written only makes a refusal less specific.
    let _ = fs::write(&note_path, note.to_line());
    // Blocking, not try: a status check may hold a shared lock for a moment, and that must not
    // refuse a sync that is starting.
    let busy = open(busy_path(cfg, id), "busy mark")?;
    busy.lock()
        .map_err(|e| ClientError::local("cannot mark this folder as syncing", e))?;
    Ok(LinkLock {
        _link: f,
        _busy: busy,
    })
}

/// Who holds a folder's sync lock, as written into its holder file by the holder.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Holder {
    what: String,
    process: String,
    pid: u32,
    started: u64,
}

impl Holder {
    fn to_line(&self) -> String {
        // Tabs separate the fields; none of them can hold one (they are our own labels).
        format!(
            "{}\t{}\t{}\t{}\n",
            self.what.replace('\t', " "),
            self.process.replace('\t', " "),
            self.pid,
            self.started
        )
    }

    fn parse(text: &str) -> Option<Holder> {
        let mut f = text.trim_end().split('\t');
        Some(Holder {
            what: f.next()?.to_owned(),
            process: f.next()?.to_owned(),
            pid: f.next()?.parse().ok()?,
            started: f.next()?.parse().ok()?,
        })
    }
}

/// Who holds a folder's sync: what it is doing, which program (`stemma sync`, `stemma serve`, the
/// tray) and since when (unix seconds). Read from the note the holder left; `None` when there is none.
pub fn holder(cfg: &Path, id: &str) -> Option<(String, String, u64)> {
    let h = Holder::parse(&fs::read_to_string(holder_path(cfg, id)).ok()?)?;
    Some((h.what, h.process, h.started))
}

/// "bringing in the node's version, started 19:44:58 by `stemma serve`, process 57784", or a
/// plain note when the holder (an older stemma) left nothing to read.
fn holder_text(note_path: &Path) -> String {
    match fs::read_to_string(note_path)
        .ok()
        .as_deref()
        .and_then(Holder::parse)
    {
        Some(h) => format!(
            "{}, started {} by `{}`, process {}",
            h.what,
            crate::logging::clock_time(h.started),
            h.process,
            h.pid
        ),
        None => "started by another stemma process".to_owned(),
    }
}

/// Whether a sync of this linked folder is running in any process right now. Read-only: it only
/// asks the OS whether the busy mark is held, and a folder that was never synced has no mark.
pub fn is_busy(cfg: &Path, id: &str) -> bool {
    let Ok(f) = fs::File::open(busy_path(cfg, id)) else {
        return false;
    };
    match f.try_lock_shared() {
        Ok(()) => {
            let _ = f.unlock();
            false
        }
        Err(fs::TryLockError::WouldBlock) => true,
        Err(fs::TryLockError::Error(_)) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn a_held_sync_lock_shows_busy_to_other_processes_until_released() {
        let d = tempfile::tempdir().unwrap();
        let cfg = d.path();
        assert!(!is_busy(cfg, "abc"), "a folder never synced has no mark");
        let held = lock_link(cfg, "abc", "a sync").unwrap();
        assert!(is_busy(cfg, "abc"));
        assert!(!is_busy(cfg, "other"), "only this folder");
        // A second sync of the same folder is still refused, as before.
        assert!(matches!(
            lock_link_waiting(cfg, "abc", "a sync", Duration::ZERO),
            Err(ClientError::Refused(_))
        ));
        drop(held);
        assert!(!is_busy(cfg, "abc"));
    }

    #[test]
    fn a_refused_sync_says_who_holds_the_folder() {
        let d = tempfile::tempdir().unwrap();
        let cfg = d.path();
        let _held = lock_link(cfg, "abc", "bringing in the node's version").unwrap();
        let Err(ClientError::Refused(msg)) =
            lock_link_waiting(cfg, "abc", "a plan preview", Duration::from_millis(300))
        else {
            panic!("the second lock is refused");
        };
        assert!(msg.contains("bringing in the node's version"), "{msg}");
        assert!(
            msg.contains(&format!("process {}", std::process::id())),
            "{msg}"
        );
    }

    /// The plan page used to fail when opened while a bring-in was writing its last files.
    #[test]
    fn a_sync_waits_for_one_that_is_just_finishing() {
        let d = tempfile::tempdir().unwrap();
        let cfg = d.path().to_owned();
        let held = lock_link(&cfg, "abc", "a sync").unwrap();
        let t = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(400));
            drop(held);
        });
        let started = std::time::Instant::now();
        let got = lock_link_waiting(&cfg, "abc", "a plan preview", Duration::from_secs(5));
        assert!(got.is_ok(), "waited instead of refusing");
        assert!(started.elapsed() >= Duration::from_millis(300));
        t.join().unwrap();
    }

    #[test]
    fn holder_notes_read_back_and_old_lock_files_are_tolerated() {
        let h = Holder {
            what: "a sync".into(),
            process: "stemma watch".into(),
            pid: 42,
            started: 1_794_455_098,
        };
        assert_eq!(Holder::parse(&h.to_line()), Some(h));
        assert_eq!(Holder::parse(""), None);
        let d = tempfile::tempdir().unwrap();
        let empty = holder_path(d.path(), "x");
        std::fs::write(&empty, "").unwrap();
        assert_eq!(holder_text(&empty), "started by another stemma process");
    }
}
