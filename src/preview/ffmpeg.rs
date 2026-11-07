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

/// Where Windows package managers put ffmpeg: winget's links folder and its per-package folder
/// (`Gyan.FFmpeg*\ffmpeg-*\bin`, used when it installs without admin rights), scoop and
/// Chocolatey shims.
fn windows_dirs() -> Vec<PathBuf> {
    let var = |k: &str| std::env::var_os(k).map(PathBuf::from);
    let mut dirs = Vec::new();
    if let Some(local) = var("LOCALAPPDATA") {
        let winget = local.join("Microsoft").join("WinGet");
        dirs.push(winget.join("Links"));
        let packages = winget.join("Packages");
        for pkg in std::fs::read_dir(&packages).into_iter().flatten().flatten() {
            if !pkg.file_name().to_string_lossy().contains("FFmpeg") {
                continue;
            }
            for build in std::fs::read_dir(pkg.path())
                .into_iter()
                .flatten()
                .flatten()
            {
                dirs.push(build.path().join("bin"));
            }
        }
    }
    if let Some(home) = var("USERPROFILE") {
        dirs.push(home.join("scoop").join("shims"));
    }
    if let Some(data) = var("ProgramData") {
        dirs.push(data.join("chocolatey").join("bin"));
    }
    dirs
}

fn find(name: &str) -> Option<PathBuf> {
    let plain = PathBuf::from(name);
    if works(&plain) {
        return Some(plain);
    }
    let file = format!("{name}{}", std::env::consts::EXE_SUFFIX);
    let dirs: Vec<PathBuf> = if cfg!(windows) {
        windows_dirs()
    } else {
        FALLBACK_DIRS.iter().map(PathBuf::from).collect()
    };
    dirs.iter()
        .map(|d| d.join(&file))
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
