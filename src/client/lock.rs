use super::error::{Busy, ClientError, ClientResult};
use std::fs::{self, File};
use std::path::{Path, PathBuf};

/// Held by one sync of a linked folder: the sync lock plus a busy mark that other processes (the
/// tray, `watch`, the web page) check. Both are released on drop.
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

/// Covers the tail of a sync that has just written its result. A plan preview does not wait
/// ([`lock_link_now`]).
const LOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

/// `what` ("a sync", "bringing in the node's version", ...) is shown to anyone refused.
pub(crate) fn lock_link(cfg: &Path, id: &str, what: &str) -> ClientResult<LinkLock> {
    lock_link_waiting(cfg, id, what, LOCK_WAIT)
}

/// Takes the folder's lock, then reads its link again: a sync this one waited for has moved it on,
/// and the copy read before waiting would take its own new version for someone else's.
pub(crate) fn lock_fresh(
    cfg: &Path,
    link: &mut super::links::Link,
    what: &str,
) -> ClientResult<LinkLock> {
    let held = lock_link(cfg, &super::links::link_id(&link.dir), what)?;
    if let Some(now) = super::links::load(cfg)?
        .links
        .into_iter()
        .find(|l| l.dir == link.dir)
    {
        *link = now;
    }
    Ok(held)
}

/// Runs `f` on the link as it is once the folder's lock is held ([`lock_fresh`]), and saves what it
/// changed before letting go, so nobody can write back an older copy or read one. Saved on failure
/// too: a purge followed on the way is still right.
pub(crate) fn with_fresh_link<T>(
    cfg: &Path,
    link: &mut super::links::Link,
    what: &str,
    f: impl FnOnce(&mut super::links::Link) -> ClientResult<T>,
) -> ClientResult<T> {
    let _held = lock_fresh(cfg, link, what)?;
    let before = link.clone();
    let out = f(link);
    if *link != before {
        super::links::store_one(cfg, link)?;
    }
    out
}

/// For a plan preview, which follows the running sync instead of waiting.
pub(crate) fn lock_link_now(cfg: &Path, id: &str, what: &str) -> ClientResult<LinkLock> {
    lock_link_waiting(cfg, id, what, std::time::Duration::ZERO)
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
                let busy = busy_error(&note_path);
                // One line, and not a warning: nothing is wrong, another sync just has the folder.
                log_info!("sync", "{what} not started: {busy}");
                return Err(busy);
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

/// (what, program, since in unix seconds) from the holder's note; `None` when there is none.
pub fn holder(cfg: &Path, id: &str) -> Option<(String, String, u64)> {
    let h = Holder::parse(&fs::read_to_string(holder_path(cfg, id)).ok()?)?;
    Some((h.what, h.process, h.started))
}

fn busy_error(note_path: &Path) -> ClientError {
    let h = read_holder(note_path);
    ClientError::Busy(Box::new(Busy {
        message: format!(
            "another sync of this folder is already running ({})",
            holder_text(note_path)
        ),
        what: h.as_ref().map(|h| h.what.clone()),
        by: h.as_ref().map(|h| h.process.clone()),
        started: h.map(|h| h.started),
    }))
}

fn read_holder(note_path: &Path) -> Option<Holder> {
    Holder::parse(&fs::read_to_string(note_path).ok()?)
}

/// A plain note when the holder (an older stemma) left nothing to read.
fn holder_text(note_path: &Path) -> String {
    match read_holder(note_path) {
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

/// Read-only: asks the OS whether the busy mark is held. A never-synced folder has no mark.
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
        assert!(matches!(
            lock_link_now(cfg, "abc", "a sync"),
            Err(ClientError::Busy(_))
        ));
        drop(held);
        assert!(!is_busy(cfg, "abc"));
    }

    #[test]
    fn a_refused_sync_says_who_holds_the_folder() {
        let d = tempfile::tempdir().unwrap();
        let cfg = d.path();
        let _held = lock_link(cfg, "abc", "bringing in the node's version").unwrap();
        let started = std::time::Instant::now();
        let Err(ClientError::Busy(b)) = lock_link_now(cfg, "abc", "a plan preview") else {
            panic!("the second lock is refused as busy");
        };
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "answered at once"
        );
        let msg = &b.message;
        assert!(msg.contains("bringing in the node's version"), "{msg}");
        assert!(
            msg.contains(&format!("process {}", std::process::id())),
            "{msg}"
        );
        assert_eq!(b.what.as_deref(), Some("bringing in the node's version"));
        assert!(b.by.is_some() && b.started.is_some(), "{b:?}");
    }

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
    fn a_stale_copy_of_a_link_is_never_written_back() {
        use super::super::links;
        let d = tempfile::tempdir().unwrap();
        let cfg = d.path();
        let old = links::Link {
            dir: "/music".into(),
            server: "http://node".into(),
            project: "music".into(),
            line: "me@here".into(),
            last_synced: Some("old".into()),
            last_synced_at: None,
        };
        links::update(cfg, |all| all.add(old.clone())).unwrap();
        let mut newer = old.clone();
        newer.last_synced = Some("new".into());
        links::store_one(cfg, &newer).unwrap();
        let saved = || links::load(cfg).unwrap().links[0].last_synced.clone();

        let mut stale = old;
        with_fresh_link(cfg, &mut stale, "a sync", |l| {
            assert_eq!(l.last_synced.as_deref(), Some("new"));
            Ok(())
        })
        .unwrap();
        assert_eq!(saved().as_deref(), Some("new"));

        // What it learned before failing is kept.
        let failed: ClientResult<()> = with_fresh_link(cfg, &mut stale, "a sync", |l| {
            l.last_synced = Some("purged".into());
            Err(ClientError::Refused("no".into()))
        });
        assert!(failed.is_err());
        assert_eq!(saved().as_deref(), Some("purged"));
    }

    #[test]
    fn a_sync_that_waited_starts_from_what_the_one_before_it_recorded() {
        // Two syncs of one folder at once: the second once kept the link it read before waiting,
        // took the first one's new version for someone else's, and said the node was ahead.
        let d = tempfile::tempdir().unwrap();
        let cfg = d.path().to_owned();
        let link = super::super::links::Link {
            dir: "/music".into(),
            server: "http://node".into(),
            project: "music".into(),
            line: "me@here".into(),
            last_synced: Some("old".into()),
            last_synced_at: None,
        };
        super::super::links::update(&cfg, |all| all.add(link.clone())).unwrap();
        let mut stale = link.clone();
        let held = lock_link(&cfg, &super::super::links::link_id("/music"), "a sync").unwrap();
        let first = {
            let cfg = cfg.clone();
            let mut done = link;
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(300));
                done.mark_synced("new".to_owned());
                super::super::links::store_one(&cfg, &done).unwrap();
                drop(held);
            })
        };
        let _second = lock_fresh(&cfg, &mut stale, "a sync").unwrap();
        first.join().unwrap();
        assert_eq!(stale.last_synced.as_deref(), Some("new"));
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
