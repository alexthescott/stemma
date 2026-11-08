//! Live counters for a transfer, read by the web UI while it runs.
//!
//! The download and apply code report into one of these when given one; nothing else about a
//! transfer depends on it. Counters are plain atomics, so the page can read them at any moment
//! without stopping the transfer.

use serde::Serialize;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::Mutex;

#[derive(Default, Debug)]
pub struct Progress {
    files_total: AtomicU64,
    files_done: AtomicU64,
    bytes_total: AtomicU64,
    bytes_done: AtomicU64,
    current: Mutex<String>,
}

/// A copy of the counters at one moment.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct View {
    pub files_total: u64,
    pub files_done: u64,
    pub bytes_total: u64,
    pub bytes_done: u64,
    /// The file being fetched right now.
    pub current: String,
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

    /// A retry throws away what the failed attempt had counted.
    pub fn rewind(&self, n: u64) {
        let _ = self
            .bytes_done
            .try_update(Relaxed, Relaxed, |v| Some(v.saturating_sub(n)));
    }

    pub fn finish_file(&self) {
        self.files_done.fetch_add(1, Relaxed);
    }

    pub fn view(&self) -> View {
        View {
            files_total: self.files_total.load(Relaxed),
            files_done: self.files_done.load(Relaxed),
            bytes_total: self.bytes_total.load(Relaxed),
            bytes_done: self.bytes_done.load(Relaxed),
            current: self
                .current
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_files_and_bytes_and_forgets_a_failed_attempt() {
        let p = Progress::default();
        p.set_total(2, 300);
        p.start_file("a.wav");
        p.add_bytes(100);
        p.rewind(100); // the attempt failed
        p.add_bytes(100);
        p.finish_file();
        p.start_file("b.wav");
        p.add_bytes(50);
        let v = p.view();
        assert_eq!((v.files_total, v.files_done), (2, 1));
        assert_eq!((v.bytes_total, v.bytes_done), (300, 150));
        assert_eq!(v.current, "b.wav");
    }

    #[test]
    fn rewinding_never_goes_below_zero() {
        let p = Progress::default();
        p.add_bytes(10);
        p.rewind(50);
        assert_eq!(p.view().bytes_done, 0);
    }
}
