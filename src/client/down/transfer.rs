//! Fetching a file from the server, resuming where a transfer was cut off.

use super::super::error::{ClientError, ClientResult};
use super::super::http::{enc, Http};
use super::super::progress::Progress;
use super::localfiles::{clear_stale_parts, current_hash, parts_for, temp_path, write_path};
use super::{failed, DownError, Entry, Source};
use serde_json::Value;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

const DOWNLOAD_ATTEMPTS: u32 = 3;

/// How many bytes of an earlier attempt can be carried on from. A file already at full size is
/// not partial: it was either verified (and reused before getting here) or is wrong.
fn partial_len(tmp: &Path, size: u64) -> u64 {
    fs::symlink_metadata(tmp)
        .ok()
        .filter(|m| m.is_file() && m.len() < size)
        .map_or(0, |m| m.len())
}

/// Opens the temporary file to write from byte `start`, with what is already in it hashed.
fn open_part(tmp: &Path, start: u64) -> std::io::Result<(File, blake3::Hasher)> {
    let mut hasher = blake3::Hasher::new();
    if start == 0 {
        return Ok((File::create(tmp)?, hasher));
    }
    let copied = std::io::copy(&mut File::open(tmp)?.take(start), &mut hasher)?;
    if copied != start {
        return Err(std::io::Error::other("the partial download got shorter"));
    }
    Ok((fs::OpenOptions::new().append(true).open(tmp)?, hasher))
}

pub(super) fn download(
    src: &dyn Source,
    snapshot: &str,
    e: &Entry,
    tmp: &Path,
    progress: Option<&Progress>,
) -> Result<(), DownError> {
    let mut last = String::new();
    let mut reported = 0u64; // how much of this file `progress` has been told about
    for attempt in 0..DOWNLOAD_ATTEMPTS {
        if attempt > 0 {
            std::thread::sleep(Duration::from_millis(300 * u64::from(attempt)));
        }
        let have = partial_len(tmp, e.size);
        let carried_on = if have > 0 {
            match src.open_from(snapshot, e, have) {
                Ok(r) => r,
                Err(m) => {
                    last = m;
                    continue;
                }
            }
        } else {
            None
        };
        let (mut reader, start) = match carried_on {
            Some(r) => (r, have),
            None => match src.open(snapshot, e) {
                Ok(r) => (r, 0),
                Err(m) => {
                    last = m;
                    continue;
                }
            },
        };
        // Told first: re-reading a big partial file takes a while, and the bar should not sit at zero.
        if let Some(p) = progress {
            if start > reported {
                p.add_resumed(start - reported);
            } else {
                p.rewind(reported - start);
            }
        }
        reported = start;
        let (mut file, mut hasher) =
            open_part(tmp, start).map_err(|x| failed("cannot write a temporary file", x))?;
        let mut buf = vec![0u8; 256 * 1024];
        let mut total = start;
        let mut io_err = None;
        // A server that sends more than it listed would otherwise fill the disk before the size
        // check below runs.
        let mut reader = (&mut reader).take((e.size - start).saturating_add(1));
        loop {
            match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    hasher.update(&buf[..n]);
                    total += n as u64;
                    if let Err(x) = file.write_all(&buf[..n]) {
                        return Err(failed("cannot write a temporary file", x));
                    }
                    if let Some(p) = progress {
                        p.add_bytes(n as u64);
                        reported += n as u64;
                    }
                }
                Err(x) => {
                    io_err = Some(x.to_string());
                    break;
                }
            }
        }
        if let Some(m) = io_err {
            last = format!("the connection dropped: {m}");
            continue;
        }
        if total != e.size || hasher.finalize().to_hex().as_str() != e.hash {
            last = format!(
                "the bytes received did not match the expected hash ({total} of {} bytes)",
                e.size
            );
            // Bad bytes must not be carried on from.
            drop(file);
            let _ = fs::remove_file(tmp);
            continue;
        }
        file.sync_all()
            .map_err(|x| failed("cannot flush a temporary file", x))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = if e.executable { 0o755 } else { 0o644 };
            let _ = fs::set_permissions(tmp, fs::Permissions::from_mode(mode));
        }
        return Ok(());
    }
    // Whatever arrived stays in the temporary file for the next run.
    Err(DownError::Failed(format!("{}: {last}", e.path)))
}

/// Fetches `e` into `tmp` and checks it, unless a verified copy is already there (left by an
/// interrupted run). Reports progress either way.
pub(in crate::client) fn fetch_one(
    src: &dyn Source,
    snapshot: &str,
    e: &Entry,
    tmp: &Path,
    progress: Option<&Progress>,
) -> Result<(), DownError> {
    if let Some(p) = progress {
        p.start_file(&e.path);
    }
    let reusable = fs::metadata(tmp).is_ok_and(|m| m.len() == e.size)
        && current_hash(tmp).ok().flatten().as_deref() == Some(e.hash.as_str());
    if reusable {
        if let Some(p) = progress {
            p.add_resumed(e.size);
        }
    } else {
        download(src, snapshot, e, tmp, progress)?;
    }
    if let Some(p) = progress {
        p.finish_file(&e.path);
    }
    Ok(())
}

/// A fetched and verified file, waiting in `tmp` beside `dest` (the real file, under the folder).
pub(in crate::client) type Staged<'a> = (&'a Entry, PathBuf, PathBuf);

/// Fetches and verifies every entry of `snapshot` into a temporary file beside where it goes in
/// `root`. Nothing real is touched; whatever was fetched before a failure stays for the next run.
pub(in crate::client) fn stage_all<'a>(
    root: &Path,
    entries: &[&'a Entry],
    src: &dyn Source,
    snapshot: &str,
    progress: Option<&Progress>,
) -> Result<Vec<Staged<'a>>, DownError> {
    announce(progress, entries.iter().copied());
    clear_stale_parts(root, &parts_for(root, entries.iter().copied()));
    let mut staged = Vec::with_capacity(entries.len());
    for &e in entries {
        let dest = write_path(root, &e.path)?;
        let tmp = temp_path(&dest, e);
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)
                .map_err(|x| failed(&format!("cannot create {}", parent.display()), x))?;
        }
        fetch_one(src, snapshot, e, &tmp, progress)?;
        staged.push((e, dest, tmp));
    }
    Ok(staged)
}

/// Tells `progress`, if there is one, what a transfer of `entries` will move.
pub(in crate::client) fn announce<'a>(
    progress: Option<&Progress>,
    entries: impl Iterator<Item = &'a Entry>,
) {
    if let Some(p) = progress {
        let (files, bytes) = entries.fold((0u64, 0u64), |(f, b), e| (f + 1, b + e.size));
        p.set_total(files, bytes);
    }
}

/// The newest version of `line`, from a project's detail as the node sends it.
pub(in crate::client) fn line_head(detail: &Value, line: &str) -> Option<String> {
    detail["lines"].as_array().and_then(|a| {
        a.iter()
            .find(|l| l["name"].as_str() == Some(line))
            .and_then(|l| l["head"].as_str().map(str::to_owned))
    })
}

pub(in crate::client) struct HttpSource<'a> {
    pub(in crate::client) http: &'a Http,
    pub(in crate::client) project: &'a str,
}

impl Source for HttpSource<'_> {
    fn open(&self, snapshot: &str, e: &Entry) -> Result<Box<dyn Read + Send>, String> {
        self.http
            .open(&format!(
                "/api/projects/{}/file?path={}&ref={}&download=1",
                enc(self.project),
                enc(&e.path),
                enc(snapshot)
            ))
            .map_err(String::from)
    }

    fn open_from(
        &self,
        snapshot: &str,
        e: &Entry,
        offset: u64,
    ) -> Result<Option<Box<dyn Read + Send>>, String> {
        self.http
            .open_from(
                &format!(
                    "/api/projects/{}/file?path={}&ref={}&download=1",
                    enc(self.project),
                    enc(&e.path),
                    enc(snapshot)
                ),
                offset,
            )
            .map_err(String::from)
    }
}

pub(in crate::client) fn fetch_manifest(
    http: &Http,
    project: &str,
    reference: &str,
) -> ClientResult<Vec<Entry>> {
    let r = http.get(&format!(
        "/api/projects/{}/tree?ref={}",
        enc(project),
        enc(reference)
    ))?;
    if !r.ok() {
        return Err(r.error());
    }
    let not_understood = |message: &str| ClientError::Server {
        status: r.status,
        message: message.to_owned(),
    };
    let list = r.body["entries"]
        .as_array()
        .ok_or_else(|| not_understood("the server's file list was not understood"))?;
    list.iter()
        .map(|e| {
            Ok(Entry {
                path: e["path"]
                    .as_str()
                    .ok_or_else(|| not_understood("a file had no path"))?
                    .to_owned(),
                size: e["size"]
                    .as_u64()
                    .ok_or_else(|| not_understood("a file had no size"))?,
                hash: e["file_hash"]
                    .as_str()
                    .ok_or_else(|| not_understood("a file had no hash"))?
                    .to_owned(),
                executable: e["executable"] == Value::Bool(true),
            })
        })
        .collect()
}
