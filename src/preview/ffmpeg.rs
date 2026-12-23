//! Locating and running ffmpeg. All arguments are built by us from fixed
//! strings and our own temp file names; nothing user-supplied reaches a command line.

use crate::failure::Failure;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Before every `-i` of a user's file: ffmpeg sniffs content, so a crafted "audio" file can be a
/// playlist naming files or URLs. With only `file` and `pipe` it cannot reach the network, and only
/// the containers below are opened, none of which names another file. A format missing here
/// loses its previews, so add it to the test with it.
pub const SAFE_INPUT: [&str; 4] = [
    "-protocol_whitelist",
    "file,pipe",
    "-format_whitelist",
    "wav,w64,aiff,flac,mp3,aac,ogg,caf,asf,mov,matroska,avi,flv,mpeg,mpegts,\
     image2,png_pipe,jpeg_pipe,tiff_pipe,bmp_pipe,webp_pipe,gif,gif_pipe",
];

/// A hard limit on how long one media file may be decoded or encoded (6 hours of audio).
pub const MAX_MEDIA_SECS: &str = "21600";

/// A child process with a time limit. `wait` never holds the lock while the child runs, so the
/// limit can always kill it; dropping it (any early return) kills and reaps the child.
pub struct Supervised {
    child: Arc<Mutex<Child>>,
    done: Arc<AtomicBool>,
}

impl Supervised {
    pub fn new(child: Child, timeout: Duration) -> Self {
        let child = Arc::new(Mutex::new(child));
        let done = Arc::new(AtomicBool::new(false));
        let (c, flag) = (Arc::clone(&child), Arc::clone(&done));
        std::thread::spawn(move || {
            let start = Instant::now();
            while !flag.load(Ordering::Acquire) {
                if start.elapsed() > timeout {
                    if let Ok(mut c) = c.lock() {
                        let _ = c.kill();
                    }
                    return;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        });
        Self { child, done }
    }

    pub fn take_stdout(&self) -> Result<std::process::ChildStdout, Failure> {
        self.child
            .lock()
            .map_err(|_| "process handle poisoned")?
            .stdout
            .take()
            .ok_or_else(|| "no stdout".into())
    }

    pub fn wait(&self) -> std::io::Result<std::process::ExitStatus> {
        loop {
            let polled = self
                .child
                .lock()
                .map_err(|_| std::io::Error::other("process handle poisoned"))?
                .try_wait()?;
            if let Some(status) = polled {
                self.done.store(true, Ordering::Release);
                return Ok(status);
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for Supervised {
    fn drop(&mut self) {
        self.done.store(true, Ordering::Release);
        if let Ok(mut c) = self.child.lock() {
            if matches!(c.try_wait(), Ok(None)) {
                let _ = c.kill();
            }
            let _ = c.wait();
        }
    }
}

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

/// Winget's per-package folder is where it installs without admin rights.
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

/// Where a release puts its own ffmpeg: beside `stemma` (the archives, the .app, `stemma
/// install`), or in `../lib/stemma` (the .deb's `/usr/bin` and `/usr/lib/stemma`).
pub fn bundled_dirs() -> Vec<PathBuf> {
    let Some(dir) = std::env::current_exe()
        .ok()
        .and_then(|e| e.parent().map(Path::to_path_buf))
    else {
        return Vec::new();
    };
    let lib = dir.parent().map(|p| p.join("lib").join("stemma"));
    std::iter::once(dir).chain(lib).collect()
}

/// The release's own copy first (the version it was tested with), then PATH, then the folders
/// package managers use.
fn find(name: &str) -> Option<PathBuf> {
    let file = format!("{name}{}", std::env::consts::EXE_SUFFIX);
    if let Some(own) = bundled_dirs()
        .into_iter()
        .map(|d| d.join(&file))
        .find(|p| p.is_file() && works(p))
    {
        return Some(own);
    }
    let plain = PathBuf::from(name);
    if works(&plain) {
        return Some(plain);
    }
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

/// Runs ffmpeg on a user's file `src`, always read behind [`SAFE_INPUT`]; `args` follow the
/// input. The error carries ffmpeg's stderr.
pub fn convert(
    ffmpeg: &Path,
    src: &Path,
    args: &[&std::ffi::OsStr],
    timeout: Duration,
) -> Result<(), Failure> {
    let mut all: Vec<&std::ffi::OsStr> = SAFE_INPUT.iter().map(AsRef::as_ref).collect();
    all.extend(["-i".as_ref(), src.as_os_str()]);
    all.extend_from_slice(args);
    run(ffmpeg, &all, timeout)
}

/// Only for inputs we make ourselves; a user's file goes through [`convert`]. The error carries
/// ffmpeg's stderr.
pub(crate) fn run(
    ffmpeg: &Path,
    args: &[&std::ffi::OsStr],
    timeout: Duration,
) -> Result<(), Failure> {
    run_reporting(ffmpeg, args, timeout, None)
}

/// [`run`], and when `progress` is given, keeps it at the microseconds of output written so far.
pub(crate) fn run_reporting(
    ffmpeg: &Path,
    args: &[&std::ffi::OsStr],
    timeout: Duration,
    progress: Option<Arc<AtomicU64>>,
) -> Result<(), Failure> {
    let mut child = Command::new(ffmpeg)
        .args(["-nostdin", "-y", "-v", "error"])
        .args(if progress.is_some() {
            &["-nostats", "-progress", "pipe:1"][..]
        } else {
            &[]
        })
        .args(args)
        .stdin(Stdio::null())
        .stdout(if progress.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("could not start ffmpeg: {e}"))?;
    if let (Some(out), Some(progress)) = (child.stdout.take(), progress) {
        std::thread::spawn(move || {
            use std::io::BufRead;
            for line in std::io::BufReader::new(out).lines().map_while(Result::ok) {
                if let Some(us) = line
                    .strip_prefix("out_time_us=")
                    .and_then(|v| v.trim().parse::<u64>().ok())
                {
                    progress.store(us, Ordering::Relaxed);
                }
            }
        });
    }
    // Drain stderr (keeping a few KB): an unread pipe fills and stalls ffmpeg until the timeout.
    let stderr = child.stderr.take().map(|s| {
        std::thread::spawn(move || {
            use std::io::Read;
            let mut kept = Vec::new();
            let mut s = s;
            let _ = (&mut s).take(4096).read_to_end(&mut kept);
            let _ = std::io::copy(&mut s, &mut std::io::sink());
            String::from_utf8_lossy(&kept).into_owned()
        })
    });
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if status.success() {
                    return Ok(());
                }
                let err = stderr.and_then(|h| h.join().ok()).unwrap_or_default();
                return Err(format!("ffmpeg failed ({status}): {}", err.trim()).into());
            }
            Ok(None) if start.elapsed() > timeout => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("ffmpeg timed out".into());
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(e) => return Err(e.into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;

    #[test]
    fn every_accepted_format_opens_and_a_playlist_does_not() {
        let Some(bin) = MediaTools::detect().ffmpeg else {
            return;
        };
        let dir = tempfile::tempdir().unwrap();
        let null: [&OsStr; 3] = ["-f", "null", "-"].map(OsStr::new);
        let limit = Duration::from_secs(60);
        // Sound and video extensions the app previews or converts, as ffmpeg writes each.
        for (name, codec) in [
            ("a.wav", "pcm_s24le"),
            ("a.aif", "pcm_s16be"),
            ("a.aiff", "pcm_s16be"),
            ("a.flac", "flac"),
            ("a.mp3", "libmp3lame"),
            ("a.m4a", "aac"),
            ("a.aac", "aac"),
            ("a.ogg", "libvorbis"),
            ("a.oga", "flac"),
            ("a.opus", "libopus"),
            ("a.caf", "pcm_s16le"),
            ("a.wma", "wmav2"),
            ("a.mp4", "aac"),
            ("a.m4v", "aac"),
            ("a.mov", "pcm_s16le"),
            ("a.webm", "libopus"),
        ] {
            let file = dir.path().join(name);
            let made = run(
                &bin,
                &[
                    OsStr::new("-f"),
                    OsStr::new("lavfi"),
                    OsStr::new("-i"),
                    OsStr::new("sine=frequency=440:duration=0.2"),
                    OsStr::new("-c:a"),
                    OsStr::new(codec),
                    file.as_os_str(),
                ],
                limit,
            );
            // An ffmpeg built without this encoder has nothing to say about reading it.
            if made.is_ok() {
                let read = convert(&bin, &file, &null, limit);
                assert!(read.is_ok(), "{name}: {read:?}");
            }
        }
        // Still pictures in the HEIF container, which iPhones write as HEIC.
        for (name, bytes) in [
            ("a.avif", avif(&bin, dir.path())),
            ("a.heic", heic(&bin, dir.path())),
        ] {
            if let Some(bytes) = bytes {
                let file = dir.path().join(name);
                std::fs::write(&file, bytes).unwrap();
                let read = convert(&bin, &file, &null, limit);
                assert!(read.is_ok(), "{name}: {read:?}");
            }
        }
        let inner = dir.path().join("a.wav");
        let list = dir.path().join("list.mp3");
        std::fs::write(
            &list,
            format!("ffconcat version 1.0\nfile '{}'\n", inner.display()),
        )
        .unwrap();
        assert!(
            convert(&bin, &list, &null, limit).is_err(),
            "a playlist is not opened"
        );
    }

    /// One frame of a test picture in `name`, or nothing when this ffmpeg lacks the encoder.
    fn still(bin: &Path, dir: &Path, name: &str, codec: &str) -> Option<Vec<u8>> {
        let file = dir.join(name);
        let args = [
            "-f",
            "lavfi",
            "-i",
            "testsrc=size=64x64",
            "-frames:v",
            "1",
            "-pix_fmt",
            "yuv420p",
            "-c:v",
            codec,
        ];
        let mut args: Vec<&OsStr> = args.iter().map(OsStr::new).collect();
        args.push(file.as_os_str());
        run(bin, &args, Duration::from_secs(60)).ok()?;
        std::fs::read(file).ok()
    }

    fn avif(bin: &Path, dir: &Path) -> Option<Vec<u8>> {
        still(bin, dir, "made.avif", "libaom-av1")
    }

    /// ffmpeg cannot write HEIC, so this wraps an HEVC frame it encoded in the HEIF item boxes.
    fn heic(bin: &Path, dir: &Path) -> Option<Vec<u8>> {
        fn bx(kind: &[u8; 4], body: &[&[u8]]) -> Vec<u8> {
            let len = 8 + body.iter().map(|b| b.len()).sum::<usize>();
            let mut out = u32::try_from(len).unwrap().to_be_bytes().to_vec();
            out.extend_from_slice(kind);
            body.iter().for_each(|b| out.extend_from_slice(b));
            out
        }
        /// The body of the first box of this kind, found by its name.
        fn find<'a>(file: &'a [u8], kind: &[u8; 4]) -> Option<&'a [u8]> {
            let at = file.windows(4).position(|w| w == kind)?;
            let len = u32::from_be_bytes(file.get(at.checked_sub(4)?..at)?.try_into().ok()?);
            file.get(at + 4..at - 4 + len as usize)
        }
        let mp4 = still(bin, dir, "made.mp4", "libx265")?;
        let (config, frame) = (find(&mp4, b"hvcC")?, find(&mp4, b"mdat")?);
        let full = [0u8; 4];
        let ftyp = bx(b"ftyp", &[b"heic", &full, b"mif1", b"heic"]);
        let meta = |offset: u32| {
            let hdlr = bx(b"hdlr", &[&full, &full, b"pict", &[0; 13]]);
            let pitm = bx(b"pitm", &[&full, &[0, 1]]);
            let infe = bx(b"infe", &[&[2, 0, 0, 0], &[0, 1, 0, 0], b"hvc1", &[0]]);
            let iinf = bx(b"iinf", &[&full, &[0, 1], &infe]);
            // Version 0, 4-byte offsets and lengths: one item with one extent.
            let iloc = bx(
                b"iloc",
                &[
                    &full,
                    &[0x44, 0, 0, 1, 0, 1, 0, 0, 0, 1],
                    &offset.to_be_bytes(),
                    &u32::try_from(frame.len()).unwrap().to_be_bytes(),
                ],
            );
            let size = [0, 0, 0, 64, 0, 0, 0, 64];
            let ipco = bx(
                b"ipco",
                &[&bx(b"hvcC", &[config]), &bx(b"ispe", &[&full, &size])],
            );
            let ipma = bx(b"ipma", &[&full, &[0, 0, 0, 1, 0, 1, 2, 0x81, 0x82]]);
            let iprp = bx(b"iprp", &[&ipco, &ipma]);
            bx(b"meta", &[&full, &hdlr, &pitm, &iloc, &iinf, &iprp])
        };
        let offset = u32::try_from(ftyp.len() + meta(0).len() + 8).unwrap();
        Some([ftyp, meta(offset), bx(b"mdat", &[frame])].concat())
    }
}
