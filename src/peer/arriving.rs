//! Progress of a running pull for the projects page. The pull is a separate process
//! (`server::nodes`), so it writes a file named by [`PROGRESS_ENV`]; display only.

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
    /// `total` is estimated from file sizes, so never exact.
    pub done: u64,
    pub total: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Arriving {
    pub current: Option<Current>,
    /// New projects after the current one, in the order they come.
    pub waiting: Vec<String>,
}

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
        let how = crate::platform::Atomic {
            quick: true,
            ..Default::default()
        };
        if let Err(e) = crate::platform::write_atomic(&self.path, &text, how) {
            log_warn_once!(
                "peer",
                "could not write pull progress to {}: {e}",
                self.path.display()
            );
        }
    }
}

/// `None` for a missing or unreadable file.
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
