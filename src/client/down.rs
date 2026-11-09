//! `stemma sync --down`: bring a linked folder up to the latest version of its line.
//!
//! This is the one place the client writes into the person's working folder, so it is built
//! to be boring and hard to get wrong:
//!
//! * **Only onto a clean folder.** The folder must match the version it was last synced to
//!   exactly (same files, same bytes). Any local edit, new file or missing file means the
//!   folder is left completely alone and the person is told why.
//! * **Divergence changes nothing.** If the folder has unsynced work *and* the server moved on,
//!   neither side is touched. `stemma sync` then saves the local work on its own line (the
//!   server never overwrites a moved line), and the incoming work stays on the original line.
//! * **Download everything first.** Every needed file is fetched into a temporary file next to
//!   its destination and checked against its hash before the first real file is touched, so a
//!   dropped connection or a corrupt transfer changes nothing. Those temporary files stay after
//!   a failure: the next run reuses each finished one and carries on from where a partial one
//!   stopped, and removes any that no longer belong to what it is fetching.
//! * **Atomic, no-clobber commit.** Each file arrives by rename (replacing a file we have just
//!   re-verified is still the synced one) or by hard link (which refuses to replace anything
//!   unexpected). Nothing outside the previous synced version is ever deleted, and nothing is
//!   removed recursively.
//! * **Crash-safe by being idempotent.** Before the first change a small journal (in the config
//!   directory, never in the folder) records "from version A to version B". Every file is
//!   always in one of two states, the old content or the new content, so after a crash,
//!   unplugged drive or Ctrl-C the same command simply finishes the job. A file that is
//!   neither old nor new (edited meanwhile) stops the run and is never overwritten.

use super::creds;
use super::error::{ClientError, ClientResult};
use super::http::{enc, Http};
use super::links::{link_id, Link};
use super::progress::Progress;
use super::resume;
use super::scan;
use super::sync::{connect, human_bytes, lock_link};
use crate::ingest::IgnoreRules;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

const DOWNLOAD_ATTEMPTS: u32 = 3;
/// Every temporary download ends with this.
pub(super) const PART_SUFFIX: &str = ".stemma-part.tmp";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub path: String,
    pub size: u64,
    pub hash: String,
    pub executable: bool,
}

/// Where file bytes come from (the server, or a fake in tests).
pub trait Source {
    fn open(&self, snapshot: &str, entry: &Entry) -> Result<Box<dyn Read + Send>, String>;

    /// The file from byte `offset` on, or `None` if this source cannot do that.
    fn open_from(
        &self,
        _snapshot: &str,
        _entry: &Entry,
        _offset: u64,
    ) -> Result<Option<Box<dyn Read + Send>>, String> {
        Ok(None)
    }
}

#[derive(Debug)]
pub enum DownError {
    /// The folder or the situation is not safe to change; nothing (further) was touched.
    Refused(String),
    /// Something went wrong (network, disk); safe to run again.
    Failed(String),
    /// Test hook: stopped on purpose to simulate a crash.
    Interrupted,
}

impl fmt::Display for DownError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DownError::Refused(m) | DownError::Failed(m) => f.write_str(m),
            DownError::Interrupted => f.write_str("interrupted"),
        }
    }
}

/// A download failure, as the client reports it: refusals stay refusals; anything else is a
/// local failure that is safe to retry.
impl From<DownError> for ClientError {
    fn from(e: DownError) -> Self {
        match e {
            DownError::Refused(m) => ClientError::Refused(m),
            DownError::Failed(m) => ClientError::Local(m),
            DownError::Interrupted => ClientError::Local(e.to_string()),
        }
    }
}

pub(super) fn failed(what: &str, e: impl fmt::Display) -> DownError {
    DownError::Failed(format!("{what}: {e}"))
}

#[derive(Default)]
pub struct ApplyOptions {
    /// Stop (as if the process died) after this many files were changed. Tests only.
    pub stop_after: Option<usize>,
    /// Told how far fetching has got, for a progress bar.
    pub progress: Option<std::sync::Arc<super::progress::Progress>>,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Applied {
    pub written: usize,
    pub removed: usize,
    pub bytes: u64,
}

/// Joins a name from the server onto the folder, refusing anything that could escape it.
pub fn safe_join(root: &Path, rel: &str) -> Result<PathBuf, DownError> {
    crate::ingest::safe_join(root, rel).map_err(|path| {
        DownError::Failed(format!(
            "the server sent a file name that is not safe to write: {path}"
        ))
    })
}

/// Where a file from the server may be written or removed: inside the folder, and not by way of a
/// symlink in the folder, which could lead anywhere (a linked sample library, say). Scanning never
/// follows symlinks, so a file behind one would look missing here and be fetched every time.
pub fn write_path(root: &Path, rel: &str) -> Result<PathBuf, DownError> {
    let dest = safe_join(root, rel)?;
    let mut at = root.to_path_buf();
    let mut parts = rel.split('/').peekable();
    while let Some(part) = parts.next() {
        if parts.peek().is_none() {
            break; // the file's own name: replacing a link replaces only the link
        }
        at.push(part);
        match fs::symlink_metadata(&at) {
            Ok(m) if m.file_type().is_symlink() => {
                return Err(DownError::Refused(format!(
                    "{rel} is inside {}, which is a symbolic link. Stemma does not follow links, \
                     so nothing was changed; replace the link with a real folder to sync this file.",
                    at.display()
                )))
            }
            Ok(_) => {}
            Err(_) => break, // not there yet, so nothing below it can be a link
        }
    }
    Ok(dest)
}

pub(super) fn temp_path(dest: &Path, e: &Entry) -> PathBuf {
    let path_id = &blake3::hash(e.path.as_bytes()).to_hex()[..8];
    let name = format!(
        "{path_id}-{}{PART_SUFFIX}",
        crate::platform::short12(&e.hash)
    );
    dest.with_file_name(name)
}

/// True for a name only [`temp_path`] makes, so nothing a person named is ever mistaken for one.
fn is_part_name(name: &str) -> bool {
    name.strip_suffix(PART_SUFFIX)
        .and_then(|stem| stem.split_once('-'))
        .is_some_and(|(id, hash)| {
            id.len() == 8
                && !hash.is_empty()
                && id
                    .bytes()
                    .chain(hash.bytes())
                    .all(|b| b.is_ascii_hexdigit())
        })
}

/// Removes temporary downloads from earlier runs that this one will not use: the version moved
/// on, or the file is no longer wanted. Without this they would sit in the folder for good.
pub(super) fn clear_stale_parts(root: &Path, keep: &HashSet<PathBuf>) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        let name = entry.file_name();
        if kind.is_dir() {
            if name != TRASH_DIR && name != ".stemma" {
                clear_stale_parts(&entry.path(), keep);
            }
        } else if kind.is_file()
            && is_part_name(&name.to_string_lossy())
            && !keep.contains(&entry.path())
        {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// The temporary downloads a run over `entries` will use.
pub(super) fn parts_for<'a>(
    root: &Path,
    entries: impl Iterator<Item = &'a Entry>,
) -> HashSet<PathBuf> {
    entries
        .filter_map(|e| Some(temp_path(&safe_join(root, &e.path).ok()?, e)))
        .collect()
}

/// `None` if the file does not exist.
pub(super) fn current_hash(p: &Path) -> Result<Option<String>, DownError> {
    match fs::symlink_metadata(p) {
        Ok(m) if m.is_file() => scan::hash_file(p).map(Some).map_err(|e| {
            failed(
                &format!("cannot read {}", p.display()),
                crate::platform::io_text(&e),
            )
        }),
        Ok(_) => Err(DownError::Refused(format!(
            "{} is not a regular file (a folder or link is in the way); nothing was changed",
            p.display()
        ))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(failed(&format!("cannot read {}", p.display()), e)),
    }
}

#[cfg(unix)]
pub(super) fn sync_dir(dir: &Path) {
    if let Ok(f) = File::open(dir) {
        let _ = f.sync_all();
    }
}
#[cfg(not(unix))]
pub(super) fn sync_dir(_dir: &Path) {}

pub(super) fn prune_empty_parents(root: &Path, file: &Path) {
    let mut dir = file.parent();
    while let Some(d) = dir {
        if d == root || !d.starts_with(root) || fs::remove_dir(d).is_err() {
            break; // not empty (or not ours to remove): stop, never recurse
        }
        dir = d.parent();
    }
}

fn describe(paths: &[String]) -> String {
    let shown: Vec<&str> = paths.iter().take(4).map(String::as_str).collect();
    let more = paths.len().saturating_sub(shown.len());
    if more > 0 {
        format!("{}, and {more} more", shown.join(", "))
    } else {
        shown.join(", ")
    }
}

/// Is the folder in a state this download may be applied to?
fn check_state(
    root: &Path,
    local: &BTreeMap<String, String>,
    base: &BTreeMap<&str, &Entry>,
    target: &BTreeMap<&str, &Entry>,
    resuming: bool,
) -> Result<(), DownError> {
    if resuming {
        // Mid-way is fine: each file may be old, new, or (if it is being added/removed) absent.
        let mut odd = Vec::new();
        for p in base.keys().chain(target.keys()) {
            let l = local.get(*p);
            let ok = [base.get(p), target.get(p)]
                .into_iter()
                .flatten()
                .any(|e| l == Some(&e.hash))
                || (l.is_none() && (!base.contains_key(p) || !target.contains_key(p)));
            if !ok {
                odd.push((*p).to_owned());
            }
        }
        odd.sort();
        odd.dedup();
        if !odd.is_empty() {
            return Err(DownError::Refused(format!(
                "an earlier download was interrupted, and these files have since been changed here, so \
                 they are neither the old nor the new version: {}. Nothing was touched. Put them back \
                 (or move them aside), then run again; or run `stemma sync` to save this folder as it is.",
                describe(&odd)
            )));
        }
    } else {
        let mut diffs = Vec::new();
        for (p, h) in local {
            match base.get(p.as_str()) {
                None => diffs.push(format!("{p} (new)")),
                Some(e) if &e.hash != h => diffs.push(format!("{p} (edited)")),
                _ => {}
            }
        }
        for p in base.keys() {
            if !local.contains_key(*p) {
                diffs.push(format!("{p} (missing)"));
            }
        }
        if !diffs.is_empty() {
            return Err(DownError::Refused(format!(
                "this folder has changes that are not synced yet: {}. Nothing was changed. \
                 Run `stemma sync` first to save them as a version (if the server's line has also \
                 moved, they go on their own line and the new work stays where it is; merge them \
                 in the web UI), then try again.",
                describe(&diffs)
            )));
        }
    }
    // A brand-new file must not land on something we don't know about (an ignored junk file,
    // say): the scan can't see those, so look at the disk.
    for (p, e) in target {
        if !base.contains_key(p) && local.get(*p) != Some(&e.hash) {
            let dest = safe_join(root, p)?;
            if fs::symlink_metadata(&dest).is_ok() {
                return Err(DownError::Refused(format!(
                    "{p} already exists here but is not part of any synced version, so it will not be \
                     overwritten. Move it away and run again. Nothing was changed."
                )));
            }
        }
    }
    Ok(())
}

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

fn download(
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
pub(super) fn fetch_one(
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

/// Tells `progress`, if there is one, what a transfer of `entries` will move.
pub(super) fn announce<'a>(progress: Option<&Progress>, entries: impl Iterator<Item = &'a Entry>) {
    if let Some(p) = progress {
        let (files, bytes) = entries.fold((0u64, 0u64), |(f, b), e| (f + 1, b + e.size));
        p.set_total(files, bytes);
    }
}

/// The error for a file that could not be replaced or removed. On Windows a file open in another
/// program (a DAW playing it, say) cannot be; that gets its own message, after a few retries.
pub(super) fn in_use_or_failed(verb: &str, dest: &Path, x: std::io::Error) -> DownError {
    if crate::platform::is_in_use(&x) {
        DownError::Failed(format!(
            "cannot {verb} {}: it is open in another program (a DAW or media player?). Close it \
             and run the same command again; files already done stay done.",
            dest.display()
        ))
    } else {
        failed(&format!("cannot {verb} {}", dest.display()), x)
    }
}

/// Creates `dest` from `tmp` without ever replacing something that is already there.
pub(super) fn install_new(tmp: &Path, dest: &Path) -> Result<(), DownError> {
    match fs::hard_link(tmp, dest) {
        Ok(()) => {
            let _ = fs::remove_file(tmp);
            Ok(())
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            Err(DownError::Refused(format!(
                "{} appeared here while the download was applied, so it was not overwritten",
                dest.display()
            )))
        }
        Err(_) => {
            // A filesystem without hard links: a check and a rename is the best available.
            if fs::symlink_metadata(dest).is_ok() {
                return Err(DownError::Refused(format!(
                    "{} appeared here while the download was applied, so it was not overwritten",
                    dest.display()
                )));
            }
            fs::rename(tmp, dest)
                .map_err(|x| failed(&format!("cannot create {}", dest.display()), x))
        }
    }
}

/// Which version a folder is moving from and to.
#[derive(Clone, Copy)]
pub struct Transition<'a> {
    /// What the folder last synced to.
    pub base: &'a [Entry],
    /// What it should become.
    pub target: &'a [Entry],
    /// The id of the target version.
    pub target_snapshot: &'a str,
    /// True when finishing an interrupted move (some files may already be in place).
    pub resuming: bool,
}

/// Moves `root` from `step.base` to `step.target`. `local` is the folder's current content
/// (path -> hash). `before_commit` runs after every download is verified and before the first
/// real file is touched (the journal is written there).
pub fn apply(
    root: &Path,
    local: &BTreeMap<String, String>,
    step: Transition,
    src: &dyn Source,
    opts: &ApplyOptions,
    before_commit: &mut dyn FnMut() -> Result<(), String>,
) -> Result<Applied, DownError> {
    let Transition {
        base,
        target,
        target_snapshot,
        resuming,
    } = step;
    let b: BTreeMap<&str, &Entry> = base.iter().map(|e| (e.path.as_str(), e)).collect();
    let t: BTreeMap<&str, &Entry> = target.iter().map(|e| (e.path.as_str(), e)).collect();
    check_state(root, local, &b, &t, resuming)?;

    let writes: Vec<&Entry> = t
        .values()
        .filter(|e| local.get(&e.path) != Some(&e.hash))
        .copied()
        .collect();
    let deletes: Vec<&Entry> = b
        .values()
        .filter(|e| !t.contains_key(e.path.as_str()) && local.contains_key(&e.path))
        .copied()
        .collect();

    // 1. Fetch and verify everything. Nothing real is touched yet.
    let progress = opts.progress.as_deref();
    announce(progress, writes.iter().copied());
    clear_stale_parts(root, &parts_for(root, writes.iter().copied()));
    let mut temps: Vec<(&Entry, PathBuf, PathBuf)> = Vec::new();
    let mut fetched = Ok(());
    for e in &writes {
        let dest = write_path(root, &e.path)?;
        let tmp = temp_path(&dest, e);
        if let Some(parent) = dest.parent() {
            if let Err(x) = fs::create_dir_all(parent) {
                fetched = Err(failed(&format!("cannot create {}", parent.display()), x));
                break;
            }
        }
        if let Err(x) = fetch_one(src, target_snapshot, e, &tmp, progress) {
            fetched = Err(x);
            break;
        }
        temps.push((e, dest, tmp));
    }
    // What was fetched stays for the next run; nothing real has been touched.
    fetched?;

    before_commit().map_err(DownError::Failed)?;

    // 2. Commit, one file at a time, re-checking each file right before changing it.
    let mut done = Applied::default();
    let mut ops = 0usize;
    let after_op = |done_ops: &mut usize| -> Result<(), DownError> {
        *done_ops += 1;
        if opts.stop_after == Some(*done_ops) {
            return Err(DownError::Interrupted);
        }
        Ok(())
    };
    for (e, dest, tmp) in &temps {
        let cur = current_hash(dest)?;
        if cur.as_deref() == Some(e.hash.as_str()) {
            let _ = fs::remove_file(tmp); // already in place
            continue;
        }
        let expected = b.get(e.path.as_str()).map(|x| x.hash.clone());
        if cur != expected {
            return Err(DownError::Refused(format!(
                "{} was changed on this computer while the download was being applied, so it was not \
                 overwritten and no further files were touched. Nothing is lost; resolve it and run \
                 again.",
                e.path
            )));
        }
        if expected.is_none() {
            install_new(tmp, dest)?;
        } else {
            crate::platform::retry_in_use(|| fs::rename(tmp, dest))
                .map_err(|x| in_use_or_failed("replace", dest, x))?;
        }
        if let Some(parent) = dest.parent() {
            sync_dir(parent);
        }
        done.written += 1;
        done.bytes += e.size;
        after_op(&mut ops)?;
    }
    for e in &deletes {
        let dest = write_path(root, &e.path)?;
        match current_hash(&dest)? {
            None => continue,
            Some(h) if h == e.hash => {}
            Some(_) => {
                return Err(DownError::Refused(format!(
                "{} was changed on this computer while the download was being applied, so it was \
                     not removed and no further files were touched.",
                e.path
            )))
            }
        }
        crate::platform::retry_in_use(|| fs::remove_file(&dest))
            .map_err(|x| in_use_or_failed("remove", &dest, x))?;
        if let Some(parent) = dest.parent() {
            sync_dir(parent);
        }
        prune_empty_parents(root, &dest);
        done.removed += 1;
        after_op(&mut ops)?;
    }
    Ok(done)
}

// ---------------------------------------------------------------------------------------------
// Talking to the server

#[derive(Serialize, Deserialize, Debug)]
struct Journal {
    /// The version the folder was on when the download began ("" = a never-synced, empty folder).
    base: String,
    target: String,
}

pub(super) fn journal_name(id: &str) -> String {
    format!("down-{id}.json")
}

fn read_journal(cfg: &Path, id: &str) -> Option<Journal> {
    fs::read_to_string(cfg.join(journal_name(id)))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
}

pub(super) struct HttpSource<'a> {
    pub(super) http: &'a Http,
    pub(super) project: &'a str,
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

pub(super) fn fetch_manifest(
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

#[derive(Debug, Default)]
pub struct Report {
    pub up_to_date: bool,
    pub line: String,
    pub applied: Applied,
    /// An interrupted download was finished (the line may have moved on since).
    pub resumed: bool,
    /// The line has newer work than what was just applied; run again for it.
    pub more_on_server: bool,
}

pub fn pull_once(link: &mut Link, cfg: &Path, quiet: bool) -> ClientResult<Report> {
    pull_with(link, cfg, quiet, None)
}

/// `pull_once`, reporting how far the download has got into `progress`.
pub fn pull_with(
    link: &mut Link,
    cfg: &Path,
    quiet: bool,
    progress: Option<std::sync::Arc<Progress>>,
) -> ClientResult<Report> {
    let say = |msg: String| {
        if !quiet {
            eprintln!("{msg}");
        }
    };
    let id = link_id(&link.dir);
    let _lock = lock_link(cfg, &id)?;
    // Whatever the transfer counts is also written for the tray and `status`, while it runs.
    let progress = progress.unwrap_or_default();
    let _mirror = super::progress::mirror(
        super::progress::mirror_path(cfg, &id),
        "down",
        std::sync::Arc::clone(&progress),
    );
    let (http, detail, _) = connect(link, cfg)?;
    super::sync::follow_purges(&http, link);

    let head = detail["lines"].as_array().and_then(|a| {
        a.iter()
            .find(|l| l["name"].as_str() == Some(link.line.as_str()))
            .and_then(|l| l["head"].as_str().map(str::to_owned))
    });
    let last = link.last_synced.clone().unwrap_or_default();

    // An unfinished download of the version we are on?
    let journal = read_journal(cfg, &id);
    let resuming = journal.as_ref().is_some_and(|j| j.base == last);
    if journal.is_some() && !resuming {
        // Syncing up (or another download) moved on since: the journal is stale.
        let _ = fs::remove_file(cfg.join(journal_name(&id)));
    }
    let target = match (&journal, resuming) {
        (Some(j), true) => j.target.clone(),
        _ => match head.clone() {
            Some(h) => h,
            None => {
                return Err(ClientError::Refused(format!(
                "the line {:?} has no versions on the server yet, so there is nothing to download",
                link.line
            )))
            }
        },
    };
    if !resuming && link.last_synced.as_deref() == Some(target.as_str()) {
        return Ok(Report {
            up_to_date: true,
            line: link.line.clone(),
            ..Default::default()
        });
    }

    let base = if last.is_empty() {
        Vec::new()
    } else {
        fetch_manifest(&http, &link.project, &last)?
    };
    let target_entries = fetch_manifest(&http, &link.project, &target)?;

    // What is in the folder right now.
    let root = Path::new(&link.dir);
    say(format!("Checking {} ...", link.dir));
    let started = SystemTime::now();
    let sc = scan::scan(root, &IgnoreRules::default())?;
    let mut cache = scan::load_cache(cfg, &id);
    let hashed = scan::hash_files(&sc.files, &mut cache, started, |_, _| {})?;
    let _ = scan::save_cache(cfg, &id, &cache);
    let local: BTreeMap<String, String> = hashed.into_iter().map(|h| (h.rel, h.hash)).collect();

    say(format!(
        "Downloading {} ...",
        crate::platform::short12(&target)
    ));
    let source = HttpSource {
        http: &http,
        project: &link.project,
    };
    let applied = resume::track(cfg, &id, resume::Op::Pull, &progress, || {
        apply(
            root,
            &local,
            Transition {
                base: &base,
                target: &target_entries,
                target_snapshot: &target,
                resuming,
            },
            &source,
            &ApplyOptions {
                progress: Some(std::sync::Arc::clone(&progress)),
                ..Default::default()
            },
            &mut || {
                let j = Journal {
                    base: last.clone(),
                    target: target.clone(),
                };
                let text = serde_json::to_string(&j).map_err(|e| e.to_string())?;
                Ok(creds::write_private(cfg, &journal_name(&id), &text)?)
            },
        )
        .map_err(ClientError::from)
    })?;

    let _ = fs::remove_file(cfg.join(journal_name(&id)));
    link.last_synced = Some(target.clone());
    link.last_synced_at = Some(super::now_secs());
    Ok(Report {
        up_to_date: false,
        more_on_server: head.as_deref().is_some_and(|h| h != target),
        line: link.line.clone(),
        applied,
        resumed: resuming,
    })
}

pub fn print_report(link: &Link, r: &Report) {
    if r.up_to_date {
        println!(
            "Up to date: {} already has the latest of {:?}.",
            link.dir, r.line
        );
        return;
    }
    println!(
        "Downloaded into {}: {} file{} written ({}), {} removed.{}",
        link.dir,
        r.applied.written,
        if r.applied.written == 1 { "" } else { "s" },
        human_bytes(r.applied.bytes),
        r.applied.removed,
        if r.resumed {
            " (finished an interrupted download)"
        } else {
            ""
        }
    );
    if r.more_on_server {
        println!("The line has moved on again meanwhile; run `stemma sync --down` once more to catch up.");
    }
}

// ---------------------------------------------------------------------------------------------
// Hard pull: make the folder match the server exactly

/// Where a hard pull puts everything it replaces or removes, inside the folder (so a rename
/// never crosses a filesystem). Never synced, never scanned, never deleted by us.
pub const TRASH_DIR: &str = ".stemma-trash";

/// What making a folder match a version would change.
#[derive(Debug, Default)]
pub struct MirrorPlan {
    /// In the version, not in the folder.
    pub new_files: Vec<Entry>,
    /// In both, with different bytes: the folder's copy goes to the trash.
    pub overwrites: Vec<Entry>,
    /// In the folder, not in the version: moved to the trash.
    pub extras: Vec<String>,
    /// Among `overwrites` and `extras`, those whose bytes are not the last synced version's. The
    /// server may never have seen them, so the trash will hold the only copy.
    pub unsynced: Vec<String>,
    pub bytes_down: u64,
}

impl MirrorPlan {
    pub fn is_empty(&self) -> bool {
        self.new_files.is_empty() && self.overwrites.is_empty() && self.extras.is_empty()
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Mirrored {
    pub written: usize,
    pub trashed: usize,
    pub bytes: u64,
}

/// `local` and `synced` are path -> hash (the folder now, and the version it last matched).
pub fn plan_mirror(
    local: &BTreeMap<String, String>,
    synced: &BTreeMap<String, String>,
    target: &[Entry],
) -> MirrorPlan {
    let mut plan = MirrorPlan::default();
    let wanted: BTreeMap<&str, &Entry> = target.iter().map(|e| (e.path.as_str(), e)).collect();
    for e in target {
        match local.get(&e.path) {
            None => plan.new_files.push(e.clone()),
            Some(h) if *h != e.hash => plan.overwrites.push(e.clone()),
            Some(_) => {}
        }
    }
    for p in local.keys() {
        if !wanted.contains_key(p.as_str()) {
            plan.extras.push(p.clone());
        }
    }
    let touched = plan
        .overwrites
        .iter()
        .map(|e| &e.path)
        .chain(plan.extras.iter());
    plan.unsynced = touched
        .filter(|p| synced.get(*p) != local.get(*p))
        .cloned()
        .collect();
    plan.bytes_down = plan
        .new_files
        .iter()
        .chain(&plan.overwrites)
        .map(|e| e.size)
        .sum();
    plan
}

/// Moves `from` (a file in `root`) to `trash/<rel>`, never replacing anything already there.
pub(super) fn move_to_trash(trash: &Path, rel: &str, from: &Path) -> Result<(), DownError> {
    let mut to = safe_join(trash, rel)?;
    if let Some(parent) = to.parent() {
        fs::create_dir_all(parent)
            .map_err(|x| failed(&format!("cannot create {}", parent.display()), x))?;
    }
    let mut n = 0u32;
    while fs::symlink_metadata(&to).is_ok() {
        n += 1;
        let name = format!("{}.{n}", safe_join(trash, rel)?.display());
        to = PathBuf::from(name);
    }
    crate::platform::retry_in_use(|| fs::rename(from, &to))
        .map_err(|x| in_use_or_failed("move to the trash", from, x))?;
    if let Some(parent) = to.parent() {
        sync_dir(parent);
    }
    Ok(())
}

/// Makes `root` match the version: fetch and verify everything first, then (file by file, each
/// re-checked right before it is touched) move what is replaced or extra into `trash` and put
/// the version's files in place. Nothing is ever deleted, and a file that changed since the
/// scan stops the run untouched. Safe to run again after an interruption: it re-plans from the
/// folder as it is.
pub fn mirror_apply(
    root: &Path,
    local: &BTreeMap<String, String>,
    plan: &MirrorPlan,
    target_snapshot: &str,
    src: &dyn Source,
    trash: &Path,
    opts: &ApplyOptions,
) -> Result<Mirrored, DownError> {
    // 1. Fetch and verify every needed file. Nothing real is touched yet.
    let progress = opts.progress.as_deref();
    announce(progress, plan.new_files.iter().chain(&plan.overwrites));
    clear_stale_parts(
        root,
        &parts_for(root, plan.new_files.iter().chain(&plan.overwrites)),
    );
    let mut temps: Vec<(&Entry, PathBuf, PathBuf)> = Vec::new();
    let mut fetched = Ok(());
    for e in plan.new_files.iter().chain(&plan.overwrites) {
        let dest = write_path(root, &e.path)?;
        let tmp = temp_path(&dest, e);
        if let Some(parent) = dest.parent() {
            if let Err(x) = fs::create_dir_all(parent) {
                fetched = Err(failed(&format!("cannot create {}", parent.display()), x));
                break;
            }
        }
        if let Err(x) = fetch_one(src, target_snapshot, e, &tmp, progress) {
            fetched = Err(x);
            break;
        }
        temps.push((e, dest, tmp));
    }
    // What was fetched stays for the next run; nothing real has been touched.
    fetched?;

    let changed_meanwhile = |p: &str| {
        DownError::Refused(format!(
            "{p} was changed on this computer while this was running, so it was left as it is and \
             nothing further was touched. Nothing is lost; run again."
        ))
    };
    let mut done = Mirrored::default();
    let mut ops = 0usize;
    let step = |ops: &mut usize| -> Result<(), DownError> {
        *ops += 1;
        if opts.stop_after == Some(*ops) {
            return Err(DownError::Interrupted);
        }
        Ok(())
    };
    // 2. Put the version's files in place; a differing local copy goes to the trash first.
    for (e, dest, tmp) in &temps {
        let cur = current_hash(dest)?;
        if cur.as_deref() == Some(e.hash.as_str()) {
            let _ = fs::remove_file(tmp);
            continue;
        }
        if cur.as_ref() != local.get(&e.path) {
            return Err(changed_meanwhile(&e.path));
        }
        if cur.is_some() {
            move_to_trash(trash, &e.path, dest)?;
            done.trashed += 1;
        }
        install_new(tmp, dest)?;
        if let Some(parent) = dest.parent() {
            sync_dir(parent);
        }
        done.written += 1;
        done.bytes += e.size;
        step(&mut ops)?;
    }
    // 3. Move what the version does not have out of the way.
    for p in &plan.extras {
        let dest = write_path(root, p)?;
        match current_hash(&dest)? {
            None => continue,
            Some(h) if Some(&h) == local.get(p) => {}
            Some(_) => return Err(changed_meanwhile(p)),
        }
        move_to_trash(trash, p, &dest)?;
        prune_empty_parents(root, &dest);
        done.trashed += 1;
        step(&mut ops)?;
    }
    Ok(done)
}

#[derive(Debug)]
pub struct MirrorReport {
    pub line: String,
    pub snapshot: String,
    pub plan: MirrorPlan,
    /// `None` for a preview (nothing was changed).
    pub applied: Option<Mirrored>,
    pub trash: Option<PathBuf>,
}

/// `YYYYMMDD-HHMMSS` in UTC, for naming a trash folder.
pub(super) fn utc_stamp(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}{m:02}{d:02}-{:02}{:02}{:02}",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

/// `stemma sync --down --hard`: make the folder identical to the latest version of its line.
/// Unlike a soft pull this does not need a clean folder: local edits and extra files are moved
/// into `.stemma-trash/<time>/` (never deleted). Without `yes` it only reports what it would do.
pub fn mirror_once(
    link: &mut Link,
    cfg: &Path,
    yes: bool,
    quiet: bool,
) -> ClientResult<MirrorReport> {
    let say = |msg: String| {
        if !quiet {
            eprintln!("{msg}");
        }
    };
    let id = link_id(&link.dir);
    let _lock = lock_link(cfg, &id)?;
    let (http, detail, _) = connect(link, cfg)?;
    super::sync::follow_purges(&http, link);

    let target = detail["lines"]
        .as_array()
        .and_then(|a| {
            a.iter()
                .find(|l| l["name"].as_str() == Some(link.line.as_str()))
                .and_then(|l| l["head"].as_str().map(str::to_owned))
        })
        .ok_or_else(|| {
            ClientError::Refused(format!(
                "the line {:?} has no versions on the server yet, so there is nothing to mirror",
                link.line
            ))
        })?;
    let target_entries = fetch_manifest(&http, &link.project, &target)?;
    // What the folder last matched, to tell the person which of their files the server has never seen.
    let synced: BTreeMap<String, String> = match link.last_synced.as_deref() {
        Some(last) => fetch_manifest(&http, &link.project, last)
            .map(|v| v.into_iter().map(|e| (e.path, e.hash)).collect())
            .unwrap_or_default(),
        None => BTreeMap::new(),
    };

    // The project's own ignore rules decide what counts as "not part of the project".
    let rules = match detail["ignore"].as_array() {
        Some(a) => IgnoreRules::new(a.iter().filter_map(|v| v.as_str().map(str::to_owned))),
        None => IgnoreRules::default(),
    };
    let root = Path::new(&link.dir);
    say(format!("Checking {} ...", link.dir));
    let started = SystemTime::now();
    let sc = scan::scan(root, &rules)?;
    let mut cache = scan::load_cache(cfg, &id);
    let hashed = scan::hash_files(&sc.files, &mut cache, started, |_, _| {})?;
    let _ = scan::save_cache(cfg, &id, &cache);
    let local: BTreeMap<String, String> = hashed.into_iter().map(|h| (h.rel, h.hash)).collect();

    let plan = plan_mirror(&local, &synced, &target_entries);
    let mut report = MirrorReport {
        line: link.line.clone(),
        snapshot: target.clone(),
        plan,
        applied: None,
        trash: None,
    };
    if !yes {
        return Ok(report);
    }
    if report.plan.is_empty() {
        link.last_synced = Some(target);
        link.last_synced_at = Some(super::now_secs());
        report.applied = Some(Mirrored::default());
        return Ok(report);
    }
    let trash = root.join(TRASH_DIR).join(utc_stamp(super::now_secs()));
    say(format!(
        "Making {} match {} ...",
        link.dir,
        crate::platform::short12(&target)
    ));
    let source = HttpSource {
        http: &http,
        project: &link.project,
    };
    let applied = mirror_apply(
        root,
        &local,
        &report.plan,
        &target,
        &source,
        &trash,
        &ApplyOptions::default(),
    )?;
    let _ = fs::remove_file(cfg.join(journal_name(&id)));
    link.last_synced = Some(target);
    link.last_synced_at = Some(super::now_secs());
    report.trash = trash.exists().then_some(trash);
    report.applied = Some(applied);
    Ok(report)
}

pub fn print_mirror_report(link: &Link, r: &MirrorReport) {
    let p = &r.plan;
    if p.is_empty() {
        println!(
            "Already identical: {} matches {:?} (version {}).",
            link.dir,
            r.line,
            crate::platform::short12(&r.snapshot)
        );
        return;
    }
    let verb = if r.applied.is_some() {
        "Hard pull"
    } else {
        "Hard pull would"
    };
    println!(
        "{verb} make {} identical to {:?} (version {}):",
        link.dir,
        r.line,
        crate::platform::short12(&r.snapshot)
    );
    let list = |title: String, paths: Vec<&str>| {
        println!("  {title}");
        for p in paths.iter().take(6) {
            println!("      {p}");
        }
        if paths.len() > 6 {
            println!("      ... and {} more", paths.len() - 6);
        }
    };
    if !p.new_files.is_empty() {
        list(
            format!(
                "download {} file(s) the server has ({})",
                p.new_files.len(),
                human_bytes(p.new_files.iter().map(|e| e.size).sum())
            ),
            p.new_files.iter().map(|e| e.path.as_str()).collect(),
        );
    }
    if !p.overwrites.is_empty() {
        list(
            format!(
                "replace {} file(s) that differ from the server's (old copies go to the trash)",
                p.overwrites.len()
            ),
            p.overwrites.iter().map(|e| e.path.as_str()).collect(),
        );
    }
    if !p.extras.is_empty() {
        list(
            format!(
                "move {} file(s) the server does not have to the trash",
                p.extras.len()
            ),
            p.extras.iter().map(String::as_str).collect(),
        );
    }
    if !p.unsynced.is_empty() {
        println!(
            "  WARNING: {} of those file(s) changed or appeared since the last sync, so the server may never have had them; the trash will hold the only copy.",
            p.unsynced.len()
        );
    }
    match (&r.applied, &r.trash) {
        (None, _) => println!(
            "\ndry run: nothing changed. Files are moved to {}/<time>/, never deleted; add --yes to do it.",
            TRASH_DIR
        ),
        (Some(a), t) => {
            println!("\nDone: {} file(s) written, {} moved to the trash.", a.written, a.trashed);
            if let Some(t) = t {
                println!("Trash: {} (delete it yourself once you are sure)", t.display());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::io::Cursor;

    struct Fake {
        /// hash -> content
        blobs: HashMap<String, Vec<u8>>,
        /// Serve wrong bytes for these hashes.
        corrupt: Vec<String>,
    }
    impl Source for Fake {
        fn open(&self, _s: &str, e: &Entry) -> Result<Box<dyn Read + Send>, String> {
            let mut data = self.blobs.get(&e.hash).cloned().ok_or("not found")?;
            if self.corrupt.contains(&e.hash) {
                data[0] ^= 0xff;
            }
            Ok(Box::new(Cursor::new(data)))
        }
    }

    fn hash(b: &[u8]) -> String {
        blake3::hash(b).to_hex().to_string()
    }
    fn entry(path: &str, data: &[u8]) -> Entry {
        Entry {
            path: path.into(),
            size: data.len() as u64,
            hash: hash(data),
            executable: false,
        }
    }
    fn fake(files: &[&[u8]]) -> Fake {
        Fake {
            blobs: files.iter().map(|d| (hash(d), d.to_vec())).collect(),
            corrupt: vec![],
        }
    }
    #[cfg(unix)]
    #[test]
    fn nothing_is_written_through_a_symlinked_folder() {
        let outside = tempfile::tempdir().unwrap();
        let root = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(outside.path(), root.path().join("Samples")).unwrap();
        let err = write_path(root.path(), "Samples/kick.wav").unwrap_err();
        assert!(matches!(err, DownError::Refused(_)), "{err}");
        // Deeper down too, and a real folder or one not made yet is fine.
        assert!(write_path(root.path(), "Samples/a/b.wav").is_err());
        fs::create_dir(root.path().join("real")).unwrap();
        assert!(write_path(root.path(), "real/kick.wav").is_ok());
        assert!(write_path(root.path(), "later/kick.wav").is_ok());
        // The file's own name being a link is a different matter: only the link gets replaced.
        std::os::unix::fs::symlink("nowhere", root.path().join("loop.wav")).unwrap();
        assert!(write_path(root.path(), "loop.wav").is_ok());
    }

    fn write(root: &Path, rel: &str, data: &[u8]) {
        let p = root.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, data).unwrap();
    }
    fn local_of(root: &Path) -> BTreeMap<String, String> {
        let sc = scan::scan(root, &IgnoreRules::default()).unwrap();
        sc.files
            .iter()
            .map(|f| (f.rel.clone(), scan::hash_file(&f.abs).unwrap()))
            .collect()
    }
    fn tree(root: &Path) -> BTreeMap<String, Vec<u8>> {
        fn walk(d: &Path, prefix: &str, out: &mut BTreeMap<String, Vec<u8>>) {
            for e in fs::read_dir(d).unwrap() {
                let e = e.unwrap();
                let name = format!("{prefix}{}", e.file_name().to_string_lossy());
                if e.path().is_dir() {
                    walk(&e.path(), &format!("{name}/"), out);
                } else {
                    out.insert(name, fs::read(e.path()).unwrap());
                }
            }
        }
        let mut out = BTreeMap::new();
        walk(root, "", &mut out);
        out
    }
    fn run(
        root: &Path,
        base: &[Entry],
        target: &[Entry],
        src: &Fake,
        resuming: bool,
        opts: &ApplyOptions,
    ) -> Result<Applied, DownError> {
        apply(
            root,
            &local_of(root),
            Transition {
                base,
                target,
                target_snapshot: "snap",
                resuming,
            },
            src,
            opts,
            &mut || Ok(()),
        )
    }

    /// Old version: a, b, sub/c.   New version: a edited, b gone, sub/c gone, d new, sub2/e new.
    fn scenario() -> (tempfile::TempDir, Vec<Entry>, Vec<Entry>, Fake) {
        let d = tempfile::tempdir().unwrap();
        write(d.path(), "a.txt", b"a-old");
        write(d.path(), "b.txt", b"b-old");
        write(d.path(), "sub/c.txt", b"c-old");
        let base = vec![
            entry("a.txt", b"a-old"),
            entry("b.txt", b"b-old"),
            entry("sub/c.txt", b"c-old"),
        ];
        let target = vec![
            entry("a.txt", b"a-new!"),
            entry("d.txt", b"d-new"),
            entry("sub2/e.txt", b"e-new"),
        ];
        let src = fake(&[b"a-new!", b"d-new", b"e-new"]);
        (d, base, target, src)
    }

    fn expected_new() -> BTreeMap<String, Vec<u8>> {
        [
            ("a.txt", b"a-new!".to_vec()),
            ("d.txt", b"d-new".to_vec()),
            ("sub2/e.txt", b"e-new".to_vec()),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v))
        .collect()
    }

    /// Serves files whole, or fails `broken` files after `cut` bytes, and can carry on from a byte.
    struct Flaky {
        blobs: BTreeMap<String, Vec<u8>>,
        broken: std::sync::Mutex<Vec<String>>,
        cut: usize,
        ranged: bool,
        opened: std::sync::Mutex<Vec<(String, u64)>>,
    }

    /// Gives `cut` bytes, then a dropped connection.
    struct CutOff(Cursor<Vec<u8>>);
    impl Read for CutOff {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            match self.0.read(buf)? {
                0 => Err(std::io::Error::other("timed out")),
                n => Ok(n),
            }
        }
    }

    impl Flaky {
        fn new(files: &[&[u8]], cut: usize, ranged: bool) -> Self {
            Self {
                blobs: files.iter().map(|f| (hash(f), f.to_vec())).collect(),
                broken: std::sync::Mutex::new(Vec::new()),
                cut,
                ranged,
                opened: std::sync::Mutex::new(Vec::new()),
            }
        }
        fn serve(&self, e: &Entry, offset: u64) -> Result<Box<dyn Read + Send>, String> {
            self.opened.lock().unwrap().push((e.path.clone(), offset));
            let data = self.blobs[&e.hash][offset as usize..].to_vec();
            if self.broken.lock().unwrap().contains(&e.path) {
                return Ok(Box::new(CutOff(Cursor::new(data[..self.cut].to_vec()))));
            }
            Ok(Box::new(Cursor::new(data)))
        }
        fn opened(&self) -> Vec<(String, u64)> {
            self.opened.lock().unwrap().clone()
        }
    }

    impl Source for Flaky {
        fn open(&self, _s: &str, e: &Entry) -> Result<Box<dyn Read + Send>, String> {
            self.serve(e, 0)
        }
        fn open_from(
            &self,
            _s: &str,
            e: &Entry,
            offset: u64,
        ) -> Result<Option<Box<dyn Read + Send>>, String> {
            if self.ranged {
                self.serve(e, offset).map(Some)
            } else {
                Ok(None)
            }
        }
    }

    fn temp_of(root: &Path, e: &Entry) -> PathBuf {
        temp_path(&root.join(&e.path), e)
    }

    #[test]
    fn a_partly_downloaded_file_carries_on_from_where_it_stopped() {
        let d = tempfile::tempdir().unwrap();
        let data = vec![7u8; 1000];
        let e = entry("big.wav", &data);
        let src = Flaky::new(&[&data], 300, true);
        src.broken.lock().unwrap().push("big.wav".into());
        let tmp = temp_of(d.path(), &e);
        assert!(fetch_one(&src, "s", &e, &tmp, None).is_err());
        let kept = fs::metadata(&tmp).expect("what arrived is kept").len();
        assert!(kept > 0 && kept < 1000, "{kept}");

        src.broken.lock().unwrap().clear();
        let progress = Progress::default();
        fetch_one(&src, "s", &e, &tmp, Some(&progress)).unwrap();
        assert_eq!(fs::read(&tmp).unwrap(), data);
        assert_eq!(
            src.opened().last().unwrap().1,
            kept,
            "carried on, not restarted"
        );
        let v = progress.view();
        assert_eq!((v.bytes_done, v.bytes_resumed), (1000, kept));
    }

    #[test]
    fn a_server_that_cannot_send_part_of_a_file_sends_it_whole() {
        let d = tempfile::tempdir().unwrap();
        let data = vec![9u8; 500];
        let e = entry("a.wav", &data);
        let tmp = temp_of(d.path(), &e);
        fs::write(&tmp, &data[..200]).unwrap();
        let src = Flaky::new(&[&data], 0, false);
        let progress = Progress::default();
        fetch_one(&src, "s", &e, &tmp, Some(&progress)).unwrap();
        assert_eq!(fs::read(&tmp).unwrap(), data);
        assert_eq!(progress.view().bytes_done, 500);
    }

    #[test]
    fn bad_bytes_left_by_an_earlier_run_are_thrown_away_and_fetched_again() {
        let d = tempfile::tempdir().unwrap();
        let data = vec![5u8; 800];
        let e = entry("a.wav", &data);
        let tmp = temp_of(d.path(), &e);
        fs::write(&tmp, vec![1u8; 300]).unwrap();
        let src = Flaky::new(&[&data], 0, true);
        fetch_one(&src, "s", &e, &tmp, None).unwrap();
        assert_eq!(fs::read(&tmp).unwrap(), data);
        assert_eq!(
            src.opened(),
            vec![("a.wav".to_owned(), 300), ("a.wav".to_owned(), 0)]
        );
    }

    #[test]
    fn a_timeout_keeps_every_finished_file_for_the_next_run() {
        let d = tempfile::tempdir().unwrap();
        let (one, two): (&[u8], &[u8]) = (b"the first file", b"the second file");
        let target = vec![entry("a.wav", one), entry("b.wav", two)];
        let src = Flaky::new(&[one, two], 3, true);
        src.broken.lock().unwrap().push("b.wav".into());
        let run = |src: &Flaky| {
            apply(
                d.path(),
                &BTreeMap::new(),
                Transition {
                    base: &[],
                    target: &target,
                    target_snapshot: "s",
                    resuming: false,
                },
                src,
                &ApplyOptions::default(),
                &mut || Ok(()),
            )
        };
        assert!(run(&src).is_err());
        assert!(!d.path().join("a.wav").exists(), "nothing real was touched");
        assert!(
            temp_of(d.path(), &target[0]).exists(),
            "the finished one is kept"
        );

        src.broken.lock().unwrap().clear();
        let before = src.opened().len();
        run(&src).unwrap();
        assert_eq!(fs::read(d.path().join("a.wav")).unwrap(), one);
        assert_eq!(fs::read(d.path().join("b.wav")).unwrap(), two);
        let again = src.opened();
        assert!(
            again[before..].iter().all(|(p, _)| p == "b.wav"),
            "the finished file was not fetched again: {again:?}"
        );
    }

    #[test]
    fn temporary_downloads_nothing_will_use_are_cleared_and_other_files_are_not() {
        let d = tempfile::tempdir().unwrap();
        let e = entry("sub/a.wav", b"x");
        fs::create_dir_all(d.path().join("sub")).unwrap();
        let wanted = temp_of(d.path(), &e);
        let stale = d.path().join("sub/abcdef01-0123456789ab.stemma-part.tmp");
        let mine = d.path().join("sub/my-notes.stemma-part.tmp");
        for f in [&wanted, &stale, &mine] {
            fs::write(f, b"x").unwrap();
        }
        clear_stale_parts(d.path(), &parts_for(d.path(), [&e].into_iter()));
        assert!(wanted.exists());
        assert!(!stale.exists());
        assert!(mine.exists(), "a name we did not make is left alone");
    }

    #[test]
    fn fast_forwards_a_clean_folder_and_tidies_empty_directories() {
        let (d, base, target, src) = scenario();
        let r = run(
            d.path(),
            &base,
            &target,
            &src,
            false,
            &ApplyOptions::default(),
        )
        .unwrap();
        assert_eq!((r.written, r.removed), (3, 2));
        assert_eq!(tree(d.path()), expected_new());
        assert!(!d.path().join("sub").exists(), "emptied folder is removed");
        // No temporary files are left behind.
        assert!(tree(d.path()).keys().all(|k| !k.contains("stemma-part")));
    }

    #[test]
    fn progress_counts_every_file_and_byte_that_is_fetched() {
        let (d, base, target, src) = scenario();
        let progress = std::sync::Arc::new(Progress::default());
        let opts = ApplyOptions {
            progress: Some(progress.clone()),
            ..Default::default()
        };
        run(d.path(), &base, &target, &src, false, &opts).unwrap();
        let v = progress.view();
        // Three files are fetched: a.txt (6 bytes), d.txt (5) and sub2/e.txt (5).
        assert_eq!((v.files_total, v.files_done), (3, 3));
        assert_eq!((v.bytes_total, v.bytes_done), (16, 16));
    }

    #[test]
    fn a_failed_download_is_not_counted_twice_when_it_is_retried() {
        let (d, base, target, mut src) = scenario();
        // The first copy of a.txt is corrupt on every attempt, so the run fails; what each
        // attempt counted must have been taken back, never left over the file's size.
        src.corrupt.push(hash(b"a-new!"));
        let progress = std::sync::Arc::new(Progress::default());
        let opts = ApplyOptions {
            progress: Some(progress.clone()),
            ..Default::default()
        };
        assert!(run(d.path(), &base, &target, &src, false, &opts).is_err());
        let v = progress.view();
        assert!(v.bytes_done <= v.bytes_total, "{v:?}");
    }

    #[test]
    fn a_folder_with_local_changes_is_left_completely_alone() {
        for change in ["edit", "add", "delete"] {
            let (d, base, target, src) = scenario();
            match change {
                "edit" => write(d.path(), "b.txt", b"my edit"),
                "add" => write(d.path(), "mine.wav", b"unsynced take"),
                _ => fs::remove_file(d.path().join("a.txt")).unwrap(),
            }
            let before = tree(d.path());
            let e = run(
                d.path(),
                &base,
                &target,
                &src,
                false,
                &ApplyOptions::default(),
            )
            .unwrap_err();
            assert!(matches!(e, DownError::Refused(_)), "{change}: {e}");
            assert!(e.to_string().contains("stemma sync"), "{e}");
            assert_eq!(tree(d.path()), before, "{change}: folder untouched");
        }
    }

    #[test]
    fn something_unseen_where_a_new_file_goes_is_never_overwritten() {
        let (d, base, target, src) = scenario();
        // An empty folder is invisible to the scan (only files are recorded), so only a look at
        // the disk notices it is in the way of the new d.txt.
        fs::create_dir(d.path().join("d.txt")).unwrap();
        let e = run(
            d.path(),
            &base,
            &target,
            &src,
            false,
            &ApplyOptions::default(),
        )
        .unwrap_err();
        assert!(matches!(e, DownError::Refused(_)), "{e}");
        assert!(e.to_string().contains("d.txt"), "{e}");
        assert_eq!(
            fs::read(d.path().join("a.txt")).unwrap(),
            b"a-old",
            "nothing changed"
        );
    }

    #[test]
    fn a_corrupt_download_changes_nothing() {
        let (d, base, target, mut src) = scenario();
        src.corrupt.push(hash(b"d-new"));
        let before = tree(d.path());
        let e = run(
            d.path(),
            &base,
            &target,
            &src,
            false,
            &ApplyOptions::default(),
        )
        .unwrap_err();
        assert!(matches!(e, DownError::Failed(_)), "{e}");
        assert!(e.to_string().contains("did not match"), "{e}");
        let real = |t: BTreeMap<String, Vec<u8>>| -> BTreeMap<String, Vec<u8>> {
            t.into_iter()
                .filter(|(k, _)| !k.ends_with(PART_SUFFIX))
                .collect()
        };
        assert_eq!(real(tree(d.path())), before, "no real file changed");
        // Bad bytes are not kept to carry on from. (A finished, checked file before it may be.)
        for (name, bytes) in tree(d.path()) {
            if name.ends_with(PART_SUFFIX) {
                assert!(
                    target.iter().any(|e| e.hash == hash(&bytes)),
                    "{name} holds bytes that do not match any wanted file"
                );
            }
        }
    }

    #[test]
    fn a_crash_midway_is_finished_by_running_again() {
        for stop in 1..=4 {
            let (d, base, target, src) = scenario();
            let r = run(
                d.path(),
                &base,
                &target,
                &src,
                false,
                &ApplyOptions {
                    stop_after: Some(stop),
                    ..Default::default()
                },
            );
            assert!(matches!(r, Err(DownError::Interrupted)), "stop {stop}");
            // Whatever state it died in, every file is old or new, never torn.
            for (p, data) in tree(d.path()) {
                if p.contains("stemma-part") {
                    continue;
                }
                let ok = [
                    &b"a-old"[..],
                    b"a-new!",
                    b"b-old",
                    b"c-old",
                    b"d-new",
                    b"e-new",
                ]
                .contains(&data.as_slice());
                assert!(ok, "stop {stop}: {p} is torn: {data:?}");
            }
            // Without the journal's say-so a half-applied folder is not "clean"...
            let e = run(
                d.path(),
                &base,
                &target,
                &src,
                false,
                &ApplyOptions::default(),
            )
            .unwrap_err();
            assert!(matches!(e, DownError::Refused(_)), "stop {stop}: {e}");
            // ...but resuming finishes the same job.
            let r = run(
                d.path(),
                &base,
                &target,
                &src,
                true,
                &ApplyOptions::default(),
            )
            .unwrap();
            assert!(r.written + r.removed <= 5);
            assert_eq!(tree(d.path()), expected_new(), "stop {stop}");
        }
    }

    #[test]
    fn a_local_edit_during_the_apply_is_never_overwritten() {
        let (d, base, target, src) = scenario();
        let root = d.path().to_path_buf();
        // The person edits b.txt after the downloads are verified but before they are applied.
        // a.txt (earlier in order) is replaced; deleting b.txt is then refused.
        let r = apply(
            &root,
            &local_of(&root),
            Transition {
                base: &base,
                target: &target,
                target_snapshot: "snap",
                resuming: false,
            },
            &src,
            &ApplyOptions::default(),
            &mut || {
                fs::write(root.join("b.txt"), b"edited while syncing").unwrap();
                Ok(())
            },
        );
        let e = r.unwrap_err();
        assert!(matches!(e, DownError::Refused(_)), "{e}");
        assert!(e.to_string().contains("b.txt"), "{e}");
        assert_eq!(
            fs::read(root.join("b.txt")).unwrap(),
            b"edited while syncing"
        );
        assert_eq!(
            fs::read(root.join("sub/c.txt")).unwrap(),
            b"c-old",
            "stopped there"
        );
        // Running again (resuming) still refuses and still keeps the edit.
        let e = run(&root, &base, &target, &src, true, &ApplyOptions::default()).unwrap_err();
        assert!(matches!(e, DownError::Refused(_)), "{e}");
        assert_eq!(
            fs::read(root.join("b.txt")).unwrap(),
            b"edited while syncing"
        );
    }

    #[test]
    fn a_file_replaced_during_the_apply_is_never_overwritten() {
        let (d, base, target, src) = scenario();
        let root = d.path().to_path_buf();
        let e = apply(
            &root,
            &local_of(&root),
            Transition {
                base: &base,
                target: &target,
                target_snapshot: "snap",
                resuming: false,
            },
            &src,
            &ApplyOptions::default(),
            &mut || {
                fs::write(root.join("a.txt"), b"my newer a").unwrap();
                Ok(())
            },
        )
        .unwrap_err();
        assert!(matches!(e, DownError::Refused(_)), "{e}");
        assert_eq!(fs::read(root.join("a.txt")).unwrap(), b"my newer a");
        assert_eq!(fs::read(root.join("b.txt")).unwrap(), b"b-old");
    }

    #[test]
    fn a_first_download_into_an_empty_folder_works_and_empty_means_empty() {
        let d = tempfile::tempdir().unwrap();
        let target = vec![entry("x/y.txt", b"hi"), entry("z.txt", b"yo")];
        let src = fake(&[b"hi", b"yo"]);
        let r = run(
            d.path(),
            &[],
            &target,
            &src,
            false,
            &ApplyOptions::default(),
        )
        .unwrap();
        assert_eq!(r.written, 2);
        // A non-empty folder that was never synced is not clean.
        let d2 = tempfile::tempdir().unwrap();
        write(d2.path(), "mine.txt", b"mine");
        let e = run(
            d2.path(),
            &[],
            &target,
            &src,
            false,
            &ApplyOptions::default(),
        )
        .unwrap_err();
        assert!(matches!(e, DownError::Refused(_)));
    }

    #[test]
    fn executable_bit_is_restored() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let d = tempfile::tempdir().unwrap();
            let mut e = entry("run.sh", b"#!/bin/sh");
            e.executable = true;
            let src = fake(&[b"#!/bin/sh"]);
            run(d.path(), &[], &[e], &src, false, &ApplyOptions::default()).unwrap();
            let mode = fs::metadata(d.path().join("run.sh"))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o111, 0o111);
        }
    }

    #[test]
    fn leftover_temp_files_are_invisible_to_a_sync_scan() {
        let d = tempfile::tempdir().unwrap();
        let e = entry("a.txt", b"x");
        let tmp = temp_path(&d.path().join("a.txt"), &e);
        fs::write(&tmp, b"partial").unwrap();
        assert!(local_of(d.path()).is_empty());
    }
}

#[cfg(test)]
mod mirror_tests {
    use super::*;
    use std::collections::HashMap;
    use std::io::Cursor;

    struct Fake {
        blobs: HashMap<String, Vec<u8>>,
        corrupt: Vec<String>,
    }
    impl Source for Fake {
        fn open(&self, _s: &str, e: &Entry) -> Result<Box<dyn Read + Send>, String> {
            let mut data = self.blobs.get(&e.hash).cloned().ok_or("not found")?;
            if self.corrupt.contains(&e.hash) {
                data[0] ^= 0xff;
            }
            Ok(Box::new(Cursor::new(data)))
        }
    }
    fn hash(b: &[u8]) -> String {
        blake3::hash(b).to_hex().to_string()
    }
    fn entry(path: &str, data: &[u8]) -> Entry {
        Entry {
            path: path.into(),
            size: data.len() as u64,
            hash: hash(data),
            executable: false,
        }
    }
    fn fake(files: &[&[u8]]) -> Fake {
        Fake {
            blobs: files.iter().map(|d| (hash(d), d.to_vec())).collect(),
            corrupt: vec![],
        }
    }
    fn write(root: &Path, rel: &str, data: &[u8]) {
        let p = root.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, data).unwrap();
    }
    fn local_of(root: &Path) -> BTreeMap<String, String> {
        let sc = scan::scan(root, &IgnoreRules::default()).unwrap();
        sc.files
            .iter()
            .map(|f| (f.rel.clone(), scan::hash_file(&f.abs).unwrap()))
            .collect()
    }
    fn tree(root: &Path) -> BTreeMap<String, Vec<u8>> {
        local_of(root)
            .keys()
            .map(|k| (k.clone(), fs::read(root.join(k)).unwrap()))
            .collect()
    }
    fn trash_files(root: &Path) -> BTreeMap<String, Vec<u8>> {
        fn walk(d: &Path, prefix: &str, out: &mut BTreeMap<String, Vec<u8>>) {
            for e in fs::read_dir(d).into_iter().flatten().flatten() {
                let name = format!("{prefix}{}", e.file_name().to_string_lossy());
                if e.path().is_dir() {
                    walk(&e.path(), &format!("{name}/"), out);
                } else {
                    out.insert(name, fs::read(e.path()).unwrap());
                }
            }
        }
        let mut out = BTreeMap::new();
        // Skip the timestamp folder level so tests can ask for plain relative paths.
        for stamp in fs::read_dir(root.join(TRASH_DIR))
            .into_iter()
            .flatten()
            .flatten()
        {
            walk(&stamp.path(), "", &mut out);
        }
        out
    }

    /// The server's version: a.txt, dir/b.txt, c.txt.
    fn target() -> Vec<Entry> {
        vec![
            entry("a.txt", b"A"),
            entry("c.txt", b"C"),
            entry("dir/b.txt", b"B"),
        ]
    }

    fn run(
        root: &Path,
        synced: &BTreeMap<String, String>,
        src: &Fake,
        opts: &ApplyOptions,
    ) -> Result<(MirrorPlan, Mirrored), DownError> {
        let local = local_of(root);
        let plan = plan_mirror(&local, synced, &target());
        let trash = root.join(TRASH_DIR).join("t1");
        let done = mirror_apply(root, &local, &plan, "snap", src, &trash, opts)?;
        Ok((plan, done))
    }

    #[test]
    fn a_hard_pull_makes_the_folder_identical_and_trashes_what_it_replaces() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path();
        write(root, "a.txt", b"A"); // already right
        write(root, "c.txt", b"C-edited locally"); // differs
        write(root, "extra/new.wav", b"never synced"); // not on the server
        write(root, "old.txt", b"was synced once"); // not on the server
                                                    // b.txt is missing locally.
        let synced: BTreeMap<String, String> = [
            ("a.txt".to_owned(), hash(b"A")),
            ("c.txt".to_owned(), hash(b"C")),
            ("old.txt".to_owned(), hash(b"was synced once")),
        ]
        .into();

        let (plan, done) = run(
            root,
            &synced,
            &fake(&[b"A", b"B", b"C"]),
            &ApplyOptions::default(),
        )
        .unwrap();
        assert_eq!(plan.new_files.len(), 1);
        assert_eq!(plan.overwrites.len(), 1);
        assert_eq!(plan.extras, ["extra/new.wav", "old.txt"]);
        // The edited file and the never-synced file are flagged; the once-synced one is not.
        assert_eq!(plan.unsynced, ["c.txt", "extra/new.wav"]);
        assert_eq!((done.written, done.trashed), (2, 3));

        let expect: BTreeMap<String, Vec<u8>> = [
            ("a.txt", b"A".to_vec()),
            ("c.txt", b"C".to_vec()),
            ("dir/b.txt", b"B".to_vec()),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v))
        .collect();
        assert_eq!(
            tree(root),
            expect,
            "the folder now matches the version exactly"
        );
        // Nothing was deleted: every replaced or removed file is in the trash, byte for byte.
        let trash = trash_files(root);
        assert_eq!(trash["c.txt"], b"C-edited locally");
        assert_eq!(trash["extra/new.wav"], b"never synced");
        assert_eq!(trash["old.txt"], b"was synced once");
        assert!(!root.join("extra").exists(), "the emptied folder is pruned");
        // The trash is invisible to the next scan, so it is never synced or re-trashed.
        assert!(local_of(root).keys().all(|k| !k.starts_with(TRASH_DIR)));
        let again = plan_mirror(&local_of(root), &BTreeMap::new(), &target());
        assert!(again.is_empty());
    }

    #[test]
    fn a_corrupt_download_changes_nothing() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path();
        write(root, "c.txt", b"mine");
        write(root, "extra.txt", b"mine too");
        let mut src = fake(&[b"A", b"B", b"C"]);
        src.corrupt.push(hash(b"B"));
        let before = tree(root);
        let r = run(root, &BTreeMap::new(), &src, &ApplyOptions::default());
        assert!(matches!(r, Err(DownError::Failed(_))));
        let real: BTreeMap<_, _> = tree(root)
            .into_iter()
            .filter(|(k, _)| !k.ends_with(PART_SUFFIX))
            .collect();
        assert_eq!(real, before, "nothing touched");
        assert!(!root.join(TRASH_DIR).exists());
        // The corrupt file's bytes are not kept; the good one fetched before it is, for next time.
        let good = hash(b"B");
        assert!(
            tree(root)
                .iter()
                .filter(|(k, _)| k.ends_with(PART_SUFFIX))
                .all(|(_, b)| hash(b) != good && !b.is_empty()),
            "a temp file holds the corrupt download"
        );
    }

    #[test]
    fn a_file_edited_after_the_scan_is_left_alone() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path();
        write(root, "extra.txt", b"as scanned");
        write(root, "c.txt", b"as scanned too");
        let local = local_of(root);
        let plan = plan_mirror(&local, &BTreeMap::new(), &target());
        // Edited between the scan and the apply.
        write(root, "extra.txt", b"edited just now");
        let r = mirror_apply(
            root,
            &local,
            &plan,
            "snap",
            &fake(&[b"A", b"B", b"C"]),
            &root.join(TRASH_DIR).join("t1"),
            &ApplyOptions::default(),
        );
        assert!(matches!(r, Err(DownError::Refused(_))), "{r:?}");
        assert_eq!(
            fs::read(root.join("extra.txt")).unwrap(),
            b"edited just now"
        );
    }

    #[test]
    fn an_interrupted_hard_pull_finishes_when_run_again() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path();
        write(root, "c.txt", b"mine");
        write(root, "extra.txt", b"extra");
        let src = fake(&[b"A", b"B", b"C"]);
        let r = run(
            root,
            &BTreeMap::new(),
            &src,
            &ApplyOptions {
                stop_after: Some(2),
                ..Default::default()
            },
        );
        assert!(matches!(r, Err(DownError::Interrupted)));
        // Run again from whatever state it was left in.
        run(root, &BTreeMap::new(), &src, &ApplyOptions::default()).unwrap();
        let t = tree(root);
        assert_eq!(t.len(), 3);
        assert_eq!(t["c.txt"], b"C");
        let trash = trash_files(root);
        assert_eq!(trash["c.txt"], b"mine");
        assert_eq!(trash["extra.txt"], b"extra");
    }

    #[test]
    fn utc_stamp_formats_known_instants() {
        assert_eq!(utc_stamp(0), "19700101-000000");
        assert_eq!(utc_stamp(951_782_400 + 3_661), "20000229-010101");
        assert_eq!(utc_stamp(1_762_128_000), "20251103-000000");
        assert_eq!(utc_stamp(1_762_129_000), "20251103-001640");
    }
}
