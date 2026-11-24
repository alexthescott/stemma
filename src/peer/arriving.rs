//! Which projects a running pull is bringing in, and how far it has got, so the projects page can
//! show them while they download. The pull runs as a separate process (see `server::nodes`), so
//! it tells the server through a small file the server names in an environment variable. The file
//! is only ever a display aid: the real project appears, as always, once every file has arrived.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Where the pull process writes its progress, when it was started by the server.
pub const PROGRESS_ENV: &str = "STEMMA_PULL_PROGRESS";
/// The file is rewritten at most this often while chunks arrive.
const EVERY: Duration = Duration::from_millis(400);

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Current {
    pub name: String,
    /// Bytes stored so far, and the bytes expected (from file sizes: a little off, never exact).
    pub done: u64,
    pub total: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Arriving {
    pub current: Option<Current>,
    /// New projects after the current one, in the order they come.
    pub waiting: Vec<String>,
}

/// The writing side, in the pull process.
pub struct ArrivalFile {
    path: PathBuf,
    last: Mutex<Option<Instant>>,
}

impl ArrivalFile {
    pub fn from_env() -> Option<Self> {
        std::env::var_os(PROGRESS_ENV).map(|p| Self::at(PathBuf::from(p)))
    }

    pub fn at(path: PathBuf) -> Self {
        Self {
            path,
            last: Mutex::new(None),
        }
    }

    /// Records the state. Unless `force`, a write within the last moment is skipped.
    pub fn write(&self, state: &Arriving, force: bool) {
        let mut last = match self.last.lock() {
            Ok(l) => l,
            Err(p) => p.into_inner(),
        };
        if !force && last.is_some_and(|t| t.elapsed() < EVERY) {
            return;
        }
        *last = Some(Instant::now());
        let Ok(text) = serde_json::to_vec(state) else {
            return;
        };
        // Whole or not at all: the server may read it at any moment.
        let tmp = self.path.with_extension("tmp");
        if std::fs::write(&tmp, text).is_ok() {
            let _ = std::fs::rename(&tmp, &self.path);
        }
    }
}

/// The reading side, in the server. A missing or half-understood file means nothing is shown.
pub fn read(path: &Path) -> Option<Arriving> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_written_is_what_is_read_and_a_missing_file_is_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("job.progress");
        assert_eq!(read(&path), None);
        let f = ArrivalFile::at(path.clone());
        let a = Arriving {
            current: Some(Current {
                name: "Song".into(),
                done: 10,
                total: 40,
            }),
            waiting: vec!["Other".into()],
        };
        f.write(&a, true);
        assert_eq!(read(&path), Some(a.clone()));
        // A quick second write is skipped unless forced.
        let mut b = a.clone();
        b.current.as_mut().unwrap().done = 20;
        f.write(&b, false);
        assert_eq!(read(&path), Some(a));
        f.write(&b, true);
        assert_eq!(read(&path), Some(b));
        std::fs::write(&path, b"not json").unwrap();
        assert_eq!(read(&path), None);
    }
}
