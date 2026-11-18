//! Live counters for a transfer, read by the web UI while it runs.
//!
//! The download and apply code report into one of these when given one; nothing else about a
//! transfer depends on it. Counters are plain atomics, so the page can read them at any moment
//! without stopping the transfer.

use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[derive(Default, Debug)]
pub struct Progress {
    files_total: AtomicU64,
    files_done: AtomicU64,
    bytes_total: AtomicU64,
    bytes_done: AtomicU64,
    bytes_resumed: AtomicU64,
    current: Mutex<String>,
    finished: Mutex<Vec<String>>,
}

/// A copy of the counters at one moment.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct View {
    pub files_total: u64,
    pub files_done: u64,
    pub bytes_total: u64,
    pub bytes_done: u64,
    /// How much of `bytes_done` an earlier run had already moved, so it is not counted as speed.
    pub bytes_resumed: u64,
    /// The file being fetched right now.
    pub current: String,
    /// Every file that has been fetched and checked so far, in order.
    pub finished: Vec<String>,
}

impl Progress {
    /// What the whole transfer will move, once that is known.
    pub fn set_total(&self, files: u64, bytes: u64) {
        self.files_total.store(files, Relaxed);
        self.bytes_total.store(bytes, Relaxed);
    }

    pub fn start_file(&self, path: &str) {
        *self.current.lock().unwrap_or_else(|e| e.into_inner()) = path.to_owned();
    }

    pub fn add_bytes(&self, n: u64) {
        self.bytes_done.fetch_add(n, Relaxed);
    }

    /// Counts bytes an earlier run already moved: they are done, but nothing moved them just now.
    pub fn add_resumed(&self, n: u64) {
        self.bytes_done.fetch_add(n, Relaxed);
        self.bytes_resumed.fetch_add(n, Relaxed);
    }

    /// Counts whole files an earlier run already moved.
    pub fn resume_files(&self, files: u64, bytes: u64) {
        self.files_done.fetch_add(files, Relaxed);
        self.add_resumed(bytes);
    }

    /// A retry throws away what the failed attempt had counted.
    pub fn rewind(&self, n: u64) {
        let _ = self
            .bytes_done
            .try_update(Relaxed, Relaxed, |v| Some(v.saturating_sub(n)));
    }

    pub fn finish_file(&self, path: &str) {
        self.files_done.fetch_add(1, Relaxed);
        self.finished
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(path.to_owned());
    }

    pub fn view(&self) -> View {
        View {
            files_total: self.files_total.load(Relaxed),
            files_done: self.files_done.load(Relaxed),
            bytes_total: self.bytes_total.load(Relaxed),
            bytes_done: self.bytes_done.load(Relaxed),
            bytes_resumed: self.bytes_resumed.load(Relaxed),
            current: self
                .current
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone(),
            finished: self
                .finished
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone(),
        }
    }
}

/// What another process needs to show a transfer: direction, counters, speed and time left. Written
/// by [`Mirror`] while the transfer runs, and read by `status` for the tray.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    /// `"down"` for a pull, `"up"` for a push.
    pub direction: String,
    pub files_done: u64,
    pub files_total: u64,
    pub bytes_done: u64,
    pub bytes_total: u64,
    pub current: String,
    /// Bytes per second over the last few seconds.
    pub speed_bps: u64,
    /// Seconds left at that speed, when it is known.
    pub eta_secs: Option<u64>,
    /// Unix milliseconds of this write. A snapshot that is not refreshed is not a live transfer.
    pub updated_at_ms: u64,
}

/// A snapshot older than this is left over from a transfer that stopped without cleaning up.
pub const FRESH_FOR: Duration = Duration::from_secs(5);

/// Where a folder's live transfer is written: `<cfg>/transfers/<link id>.json`.
pub fn mirror_path(cfg: &Path, link_id: &str) -> PathBuf {
    cfg.join("transfers").join(format!("{link_id}.json"))
}

/// Reads a live transfer, if one is written and fresh.
pub fn read_live(path: &Path, now_ms: u64) -> Option<Snapshot> {
    let snap: Snapshot = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
    let age = now_ms.saturating_sub(snap.updated_at_ms);
    (age < FRESH_FOR.as_millis() as u64).then_some(snap)
}

fn unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// Speed over the last few seconds, from the byte counter sampled at each write.
#[derive(Default)]
struct Meter {
    samples: VecDeque<(Instant, u64)>,
}

impl Meter {
    const WINDOW: Duration = Duration::from_secs(5);

    fn bytes_per_sec(&mut self, now: Instant, bytes: u64) -> u64 {
        self.samples.push_back((now, bytes));
        while self.samples.len() > 2 && now.duration_since(self.samples[0].0) > Self::WINDOW {
            self.samples.pop_front();
        }
        let (t0, b0) = self.samples[0];
        let secs = now.duration_since(t0).as_secs_f64();
        if secs < 0.5 {
            return 0;
        }
        (bytes.saturating_sub(b0) as f64 / secs) as u64
    }
}

/// Keeps a transfer's snapshot up to date in a file about twice a second, for other processes.
/// Dropping it stops the writing and removes the file, so a finished transfer leaves nothing.
pub struct Mirror {
    path: PathBuf,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

/// Starts mirroring `progress` to `path` as a `direction` transfer ("down" or "up").
pub fn mirror(path: PathBuf, direction: &'static str, progress: Arc<Progress>) -> Mirror {
    let stop = Arc::new(AtomicBool::new(false));
    let (stop2, path2) = (Arc::clone(&stop), path.clone());
    let thread = std::thread::spawn(move || {
        let mut meter = Meter::default();
        while !stop2.load(Relaxed) {
            let v = progress.view();
            let speed = meter.bytes_per_sec(Instant::now(), v.bytes_done);
            let left = v.bytes_total.saturating_sub(v.bytes_done);
            let snap = Snapshot {
                direction: direction.to_owned(),
                files_done: v.files_done,
                files_total: v.files_total,
                bytes_done: v.bytes_done,
                bytes_total: v.bytes_total,
                current: v.current,
                speed_bps: speed,
                eta_secs: (speed > 0).then(|| left / speed),
                updated_at_ms: unix_ms(),
            };
            write_atomic(&path2, &snap);
            std::thread::sleep(Duration::from_millis(500));
        }
    });
    Mirror {
        path,
        stop,
        thread: Some(thread),
    }
}

impl Drop for Mirror {
    fn drop(&mut self) {
        self.stop.store(true, Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Writes through a temporary file and a rename, so a reader never sees half a snapshot.
fn write_atomic(path: &Path, snap: &Snapshot) {
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let tmp = path.with_extension("json.tmp");
    if let Ok(bytes) = serde_json::to_vec(snap) {
        if std::fs::write(&tmp, bytes).is_ok() {
            let _ = std::fs::rename(&tmp, path);
        }
    }
}

/// A size as people read it: binary steps, one decimal ("5.5 MB").
pub fn human_bytes(bytes: u64) -> String {
    let mut v = bytes as f64;
    for unit in ["B", "KB", "MB", "GB", "TB"] {
        if v < 1024.0 || unit == "TB" {
            return if unit == "B" {
                format!("{bytes} B")
            } else {
                format!("{v:.1} {unit}")
            };
        }
        v /= 1024.0;
    }
    unreachable!()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_read_naturally() {
        assert_eq!(human_bytes(0), "0 B");
        assert_eq!(human_bytes(1023), "1023 B");
        assert_eq!(human_bytes(1024), "1.0 KB");
        assert_eq!(human_bytes(5 * 1024 * 1024 + 512 * 1024), "5.5 MB");
        assert_eq!(human_bytes(3 * 1024 * 1024 * 1024), "3.0 GB");
    }

    #[test]
    fn counts_files_and_bytes_and_forgets_a_failed_attempt() {
        let p = Progress::default();
        p.set_total(2, 300);
        p.start_file("a.wav");
        p.add_bytes(100);
        p.rewind(100); // the attempt failed
        p.add_bytes(100);
        p.finish_file("a.wav");
        p.start_file("b.wav");
        p.add_bytes(50);
        let v = p.view();
        assert_eq!((v.files_total, v.files_done), (2, 1));
        assert_eq!((v.bytes_total, v.bytes_done), (300, 150));
        assert_eq!(v.current, "b.wav");
        assert_eq!(v.finished, vec!["a.wav".to_owned()]);
    }

    #[test]
    fn rewinding_never_goes_below_zero() {
        let p = Progress::default();
        p.add_bytes(10);
        p.rewind(50);
        assert_eq!(p.view().bytes_done, 0);
    }

    #[test]
    fn a_live_transfer_is_mirrored_while_it_runs_and_removed_after() {
        let d = tempfile::tempdir().unwrap();
        let path = mirror_path(d.path(), "abc");
        let progress = Arc::new(Progress::default());
        progress.set_total(4, 4000);
        progress.start_file("a.wav");
        progress.add_bytes(1000);
        progress.finish_file("a.wav");
        let m = mirror(path.clone(), "down", Arc::clone(&progress));
        // The first write happens at once; wait for it rather than sleeping blindly.
        let mut seen = None;
        for _ in 0..100 {
            if let Some(s) = read_live(&path, unix_ms()) {
                seen = Some(s);
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let snap = seen.expect("a live snapshot is written");
        assert_eq!(snap.direction, "down");
        assert_eq!((snap.files_done, snap.files_total), (1, 4));
        assert_eq!((snap.bytes_done, snap.bytes_total), (1000, 4000));
        drop(m);
        assert!(!path.exists(), "a finished transfer leaves no file behind");
    }

    #[test]
    fn an_old_snapshot_is_not_a_live_transfer() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("x.json");
        write_atomic(
            &path,
            &Snapshot {
                direction: "up".into(),
                files_done: 0,
                files_total: 1,
                bytes_done: 0,
                bytes_total: 1,
                current: String::new(),
                speed_bps: 0,
                eta_secs: None,
                updated_at_ms: 1_000,
            },
        );
        assert!(read_live(&path, 1_000 + 1_000).is_some());
        assert!(read_live(&path, 1_000 + 60_000).is_none());
    }

    #[test]
    fn speed_is_bytes_per_second_over_the_recent_window() {
        let mut m = Meter::default();
        let t0 = Instant::now();
        assert_eq!(m.bytes_per_sec(t0, 0), 0);
        // Too soon to say: no speed yet rather than a huge number.
        assert_eq!(m.bytes_per_sec(t0 + Duration::from_millis(100), 1_000), 0);
        assert_eq!(m.bytes_per_sec(t0 + Duration::from_secs(2), 4_000), 2_000);
    }
}
