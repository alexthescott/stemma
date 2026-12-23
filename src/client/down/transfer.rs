use super::super::error::{ClientError, ClientResult};
use super::super::http::{enc, Http};
use super::super::localcopy::InFolder;
use super::super::progress::Progress;
use super::localfiles::{clear_stale_parts, current_hash, parts_for, write_path};
use super::{failed, DownError, Entry, Source};
use serde_json::Value;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

const DOWNLOAD_ATTEMPTS: u32 = 3;

/// True for a file with more than one name. A temporary file can share its bytes with a file in
/// the folder (see [`InFolder`]), and writing into it would then change that file too.
fn shares_bytes(m: &fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        m.nlink() > 1
    }
    #[cfg(not(unix))]
    {
        let _ = m;
        false // nothing here makes hard links on Windows
    }
}

/// How many bytes of an earlier attempt can be carried on from. A file already at full size is
/// not partial: it was either verified (and reused before getting here) or is wrong.
fn partial_len(tmp: &Path, size: u64) -> u64 {
    fs::symlink_metadata(tmp)
        .ok()
        .filter(|m| m.is_file() && m.len() < size && !shares_bytes(m))
        .map_or(0, |m| m.len())
}

/// Opens the temporary file to write from byte `start`, with what is already in it hashed.
fn open_part(tmp: &Path, start: u64) -> std::io::Result<(File, blake3::Hasher)> {
    let mut hasher = blake3::Hasher::new();
    if start == 0 {
        // Removed, not truncated: truncating a name that shares its bytes would empty the other.
        match fs::remove_file(tmp) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        return Ok((File::create(tmp)?, hasher));
    }
    let copied = std::io::copy(&mut File::open(tmp)?.take(start), &mut hasher)?;
    if copied != start {
        return Err(std::io::Error::other("the partial download got shorter"));
    }
    Ok((fs::OpenOptions::new().append(true).open(tmp)?, hasher))
}

/// Where a version's files come from, and what to tell about their progress.
#[derive(Clone, Copy)]
pub(in crate::client) struct Fetcher<'a> {
    pub(in crate::client) src: &'a dyn Source,
    pub(in crate::client) snapshot: &'a str,
    pub(in crate::client) progress: Option<&'a Progress>,
}

enum Attempt {
    /// The server or the connection: worth another go.
    Retry(String),
    /// This computer (cannot write the temporary file): another go would fail the same way.
    Stop(DownError),
}

impl Fetcher<'_> {
    pub(super) fn download(&self, e: &Entry, tmp: &Path) -> Result<(), DownError> {
        let mut last = String::new();
        let mut reported = 0u64; // how much of this file `progress` has been told about
        for attempt in 0..DOWNLOAD_ATTEMPTS {
            if attempt > 0 {
                std::thread::sleep(Duration::from_millis(300 * u64::from(attempt)));
            }
            match self.download_once(e, tmp, &mut reported) {
                Ok(()) => return Ok(()),
                Err(Attempt::Retry(why)) => last = why,
                Err(Attempt::Stop(err)) => return Err(err),
            }
        }
        // Whatever arrived stays in the temporary file for the next run.
        Err(DownError::Failed(format!("{}: {last}", e.path)))
    }

    fn download_once(&self, e: &Entry, tmp: &Path, reported: &mut u64) -> Result<(), Attempt> {
        let (mut reader, start) = self
            .open_source(e, partial_len(tmp, e.size))
            .map_err(Attempt::Retry)?;
        // Told first: re-reading a big partial file takes a while, and the bar should not sit at
        // zero.
        if let Some(p) = self.progress {
            if start > *reported {
                p.add_resumed(start - *reported);
            } else {
                p.rewind(*reported - start);
            }
        }
        *reported = start;
        let (mut file, mut hasher) = open_part(tmp, start)
            .map_err(|x| Attempt::Stop(failed("cannot write a temporary file", x)))?;
        // A server that sends more than it listed would otherwise fill the disk before the size
        // check below runs.
        let mut reader = (&mut reader).take((e.size - start).saturating_add(1));
        let total = start + copy_in(&mut reader, &mut file, &mut hasher, self.progress, reported)?;
        if total != e.size || hasher.finalize().to_hex().as_str() != e.hash {
            // Bad bytes must not be carried on from.
            drop(file);
            let _ = fs::remove_file(tmp);
            return Err(Attempt::Retry(format!(
                "the bytes received did not match the expected hash ({total} of {} bytes)",
                e.size
            )));
        }
        seal(&file, tmp, e).map_err(Attempt::Stop)
    }

    /// From byte `have` when the source supports it, else from the start; returns where it
    /// starts.
    fn open_source(&self, e: &Entry, have: u64) -> Result<(Box<dyn Read + Send>, u64), String> {
        if have > 0 {
            if let Some(r) = self.src.open_from(self.snapshot, e, have)? {
                return Ok((r, have));
            }
        }
        Ok((self.src.open(self.snapshot, e)?, 0))
    }

    /// Reuses a verified temporary file left by an interrupted run, or copies the bytes from
    /// `near` under another name, else downloads. Only a download counts as bytes moved now.
    pub(in crate::client) fn fetch_one(
        &self,
        e: &Entry,
        tmp: &Path,
        near: Option<&mut InFolder>,
    ) -> Result<Got, DownError> {
        if let Some(p) = self.progress {
            p.start_file(&e.path);
        }
        let reusable = fs::metadata(tmp).is_ok_and(|m| m.len() == e.size)
            && current_hash(tmp).ok().flatten().as_deref() == Some(e.hash.as_str());
        let got = if reusable {
            Got::Reused
        } else if near.is_some_and(|n| n.copy_into(e, tmp)) {
            Got::Local
        } else if self.cloned_in(e, tmp) {
            Got::Cloned
        } else {
            self.download(e, tmp)?;
            Got::Downloaded
        };
        if let Some(p) = self.progress {
            if got != Got::Downloaded {
                p.add_resumed(e.size);
            }
            p.finish_file(&e.path);
        }
        Ok(got)
    }

    /// A clone of the node's own copy (same computer, same drive), checked like a download;
    /// anything wrong and it is removed and downloaded instead.
    fn cloned_in(&self, e: &Entry, tmp: &Path) -> bool {
        if !self.src.clone_into(self.snapshot, e, tmp) {
            return false;
        }
        let good = fs::metadata(tmp).is_ok_and(|m| m.len() == e.size)
            && current_hash(tmp).ok().flatten().as_deref() == Some(e.hash.as_str())
            && open_to_flush(tmp).is_ok_and(|f| seal(&f, tmp, e).is_ok());
        if !good {
            let _ = fs::remove_file(tmp);
        }
        good
    }

    /// Fetches and verifies every entry into a temporary file beside where it goes in `root`,
    /// copying what `near` already holds under another name. Nothing real is touched; whatever
    /// was fetched before a failure stays for the next run.
    pub(in crate::client) fn stage_all<'e>(
        &self,
        root: &Path,
        entries: &[&'e Entry],
        near: &mut InFolder,
    ) -> Result<Vec<Staged<'e>>, DownError> {
        announce(self.progress, entries.iter().copied());
        clear_stale_parts(root, &parts_for(root, entries.iter().copied()));
        let mut staged = Vec::with_capacity(entries.len());
        for &e in entries {
            let dest = write_path(root, &e.path)?;
            let tmp = super::staged_path(root, &e.path, &dest, e);
            make_parent(&tmp)?;
            let got = self.fetch_one(e, &tmp, Some(&mut *near))?;
            staged.push((e, dest, tmp, got));
        }
        Ok(staged)
    }
}

/// Creates the folder `dest` goes in.
pub(in crate::client) fn make_parent(dest: &Path) -> Result<(), DownError> {
    match dest.parent() {
        Some(parent) => fs::create_dir_all(parent)
            .map_err(|x| failed(&format!("cannot create {}", parent.display()), x)),
        None => Ok(()),
    }
}

fn copy_in(
    reader: &mut dyn Read,
    file: &mut File,
    hasher: &mut blake3::Hasher,
    progress: Option<&Progress>,
    reported: &mut u64,
) -> Result<u64, Attempt> {
    let mut buf = vec![0u8; 256 * 1024];
    let mut copied = 0u64;
    loop {
        let n = match reader.read(&mut buf) {
            Ok(0) => return Ok(copied),
            Ok(n) => n,
            Err(x) => return Err(Attempt::Retry(format!("the connection dropped: {x}"))),
        };
        hasher.update(&buf[..n]);
        copied += n as u64;
        file.write_all(&buf[..n])
            .map_err(|x| Attempt::Stop(failed("cannot write a temporary file", x)))?;
        if let Some(p) = progress {
            p.add_bytes(n as u64);
            *reported += n as u64;
        }
    }
}

/// Windows refuses to flush (`FlushFileBuffers`) a file opened only for reading.
fn open_to_flush(tmp: &Path) -> std::io::Result<File> {
    let mut opts = fs::OpenOptions::new();
    opts.read(true);
    #[cfg(windows)]
    opts.write(true);
    opts.open(tmp)
}

/// Makes a verified temporary file durable, with the entry's permissions.
fn seal(file: &File, tmp: &Path, e: &Entry) -> Result<(), DownError> {
    file.sync_all()
        .map_err(|x| failed("cannot flush a temporary file", x))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = if e.executable { 0o755 } else { 0o644 };
        fs::set_permissions(tmp, fs::Permissions::from_mode(mode))
            .map_err(|x| failed("cannot set a file's permissions", x))?;
    }
    #[cfg(not(unix))]
    let _ = (tmp, e);
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::client) enum Got {
    Downloaded,
    /// Already there and checked, left by an interrupted run.
    Reused,
    /// Copied from another file in the folder with the same content (it moved or was renamed).
    Local,
    /// A copy-on-write clone of the node's own copy, on this computer.
    Cloned,
}

/// A fetched and verified file, waiting in `tmp` beside `dest` (the real file, under the folder),
/// and how it got there.
pub(in crate::client) type Staged<'a> = (&'a Entry, PathBuf, PathBuf, Got);

pub(in crate::client) fn announce<'a>(
    progress: Option<&Progress>,
    entries: impl Iterator<Item = &'a Entry>,
) {
    if let Some(p) = progress {
        let (files, bytes) = entries.fold((0u64, 0u64), |(f, b), e| (f + 1, b + e.size));
        p.set_total(files, bytes);
    }
}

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
    fn clone_into(&self, snapshot: &str, e: &Entry, tmp: &Path) -> bool {
        if e.size < u64::from(crate::store::MAX_CHUNK) || !self.http.targets_this_computer() {
            return false;
        }
        let Ok(r) = self.http.post_json(
            &format!("/api/projects/{}/clone-out", enc(self.project)),
            &serde_json::json!({ "ref": snapshot, "path": e.path }),
        ) else {
            return false;
        };
        let (Some(slot), Some(at)) = (r.body["slot"].as_str(), r.body["at"].as_str()) else {
            return false;
        };
        // Removed, not truncated (see `open_part`).
        let _ = fs::remove_file(tmp);
        let made = crate::platform::clone::clone_file(Path::new(at), tmp);
        let _ = self.http.delete(&format!("/api/clone-out/{}", enc(slot)));
        matches!(made, Ok(crate::platform::clone::Cloned::Yes))
    }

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
    fetch_tree(http, project, reference).map(|(entries, _)| entries)
}

/// A version's files and its empty folders.
pub(in crate::client) fn fetch_tree(
    http: &Http,
    project: &str,
    reference: &str,
) -> ClientResult<(Vec<Entry>, Vec<String>)> {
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
    // A node from before empty folders sends no list: there are none.
    let dirs = r.body["dirs"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|d| d.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    let entries = list
        .iter()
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
        .collect::<ClientResult<Vec<Entry>>>()?;
    Ok((entries, dirs))
}

#[cfg(all(test, unix))]
mod seal_tests {
    use super::*;

    #[test]
    fn a_file_whose_permissions_cannot_be_set_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let file = File::create(dir.path().join("real")).unwrap();
        let e = Entry {
            path: "run.sh".into(),
            size: 0,
            hash: String::new(),
            executable: true,
        };
        assert!(seal(&file, &dir.path().join("gone"), &e).is_err());
    }
}
