//! Locating and running ffmpeg. All arguments are built by us from fixed
//! strings and our own temp file names; nothing user-supplied reaches a command line.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[derive(Clone, Debug, Default)]
pub struct MediaTools {
    pub ffmpeg: Option<PathBuf>,
    pub ffprobe: Option<PathBuf>,
}

/// A GUI-launched service may not inherit the shell PATH, so also try the usual install dirs.
const FALLBACK_DIRS: &[&str] = &["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin"];

fn works(path: &Path) -> bool {
    Command::new(path)
        .arg("-version")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

fn find(name: &str) -> Option<PathBuf> {
    let plain = PathBuf::from(name);
    if works(&plain) {
        return Some(plain);
    }
    FALLBACK_DIRS
        .iter()
        .map(|d| Path::new(d).join(name))
        .find(|p| p.is_file() && works(p))
}

impl MediaTools {
    pub fn detect() -> Self {
        Self {
            ffmpeg: find("ffmpeg"),
            ffprobe: find("ffprobe"),
        }
    }

    pub fn has_ffmpeg(&self) -> bool {
        self.ffmpeg.is_some()
    }
}

/// Runs ffmpeg with `args`, killing it after `timeout`. Returns stderr text on failure.
pub fn run(ffmpeg: &Path, args: &[&std::ffi::OsStr], timeout: Duration) -> Result<(), String> {
    let mut child = Command::new(ffmpeg)
        .args(["-nostdin", "-y", "-v", "error"])
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("could not start ffmpeg: {e}"))?;
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if status.success() {
                    return Ok(());
                }
                let mut err = String::new();
                if let Some(s) = child.stderr.take() {
                    use std::io::Read;
                    let _ = s.take(4096).read_to_string(&mut err);
                }
                return Err(format!("ffmpeg failed ({status}): {}", err.trim()));
            }
            Ok(None) if start.elapsed() > timeout => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("ffmpeg timed out".into());
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(e) => return Err(e.to_string()),
        }
    }
}
