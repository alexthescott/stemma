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
//!   dropped connection or a corrupt transfer changes nothing.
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
use super::http::{enc, Http};
use super::links::{link_id, Link};
use super::scan;
use super::sync::{connect, human_bytes, lock_link};
use crate::ingest::IgnoreRules;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fmt;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

const DOWNLOAD_ATTEMPTS: u32 = 3;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub path: String,
    pub size: u64,
    pub hash: String,
    pub executable: bool,
}

/// Where file bytes come from (the server, or a fake in tests).
pub trait Source {
    fn open(&self, snapshot: &str, entry: &Entry) -> Result<Box<dyn Read + Send>, String>;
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

fn failed(what: &str, e: impl fmt::Display) -> DownError {
    DownError::Failed(format!("{what}: {e}"))
}

#[derive(Default)]
pub struct ApplyOptions {
    /// Stop (as if the process died) after this many files were changed. Tests only.
    pub stop_after: Option<usize>,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Applied {
    pub written: usize,
    pub removed: usize,
    pub bytes: u64,
}

/// Joins a name from the server onto the folder, refusing anything that could escape it.
pub fn safe_join(root: &Path, rel: &str) -> Result<PathBuf, DownError> {
    let bad = || {
        DownError::Failed(format!(
            "the server sent a file name that is not safe to write: {rel:?}"
        ))
    };
    if rel.is_empty() {
        return Err(bad());
    }
    let mut p = root.to_path_buf();
    for part in rel.split('/') {
        if part.is_empty() || part == "." || part == ".." || part.contains(['\\', '\0', ':']) {
            return Err(bad());
        }
        p.push(part);
    }
    Ok(p)
}

fn temp_path(dest: &Path, e: &Entry) -> PathBuf {
    let path_id = &blake3::hash(e.path.as_bytes()).to_hex()[..8];
    let name = format!(
        "{path_id}-{}.stemma-part.tmp",
        &e.hash[..e.hash.len().min(12)]
    );
    dest.with_file_name(name)
}

/// `None` if the file does not exist.
fn current_hash(p: &Path) -> Result<Option<String>, DownError> {
    match fs::symlink_metadata(p) {
        Ok(m) if m.is_file() => scan::hash_file(p)
            .map(Some)
            .map_err(|e| failed(&format!("cannot read {}", p.display()), e)),
        Ok(_) => Err(DownError::Refused(format!(
            "{} is not a regular file (a folder or link is in the way); nothing was changed",
            p.display()
        ))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(failed(&format!("cannot read {}", p.display()), e)),
    }
}

#[cfg(unix)]
fn sync_dir(dir: &Path) {
    if let Ok(f) = File::open(dir) {
        let _ = f.sync_all();
    }
}
#[cfg(not(unix))]
fn sync_dir(_dir: &Path) {}

fn prune_empty_parents(root: &Path, file: &Path) {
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

fn download(src: &dyn Source, snapshot: &str, e: &Entry, tmp: &Path) -> Result<(), DownError> {
    let mut last = String::new();
    for attempt in 0..DOWNLOAD_ATTEMPTS {
        if attempt > 0 {
            std::thread::sleep(Duration::from_millis(300 * u64::from(attempt)));
        }
        let mut reader = match src.open(snapshot, e) {
            Ok(r) => r,
            Err(m) => {
                last = m;
                continue;
            }
        };
        let mut file = File::create(tmp).map_err(|x| failed("cannot write a temporary file", x))?;
        let mut hasher = blake3::Hasher::new();
        let mut buf = vec![0u8; 256 * 1024];
        let mut total = 0u64;
        let mut io_err = None;
        loop {
            match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    hasher.update(&buf[..n]);
                    total += n as u64;
                    if let Err(x) = file.write_all(&buf[..n]) {
                        return Err(failed("cannot write a temporary file", x));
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
    let _ = fs::remove_file(tmp);
    Err(DownError::Failed(format!("{}: {last}", e.path)))
}

/// Creates `dest` from `tmp` without ever replacing something that is already there.
fn install_new(tmp: &Path, dest: &Path) -> Result<(), DownError> {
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

/// Moves `root` from `base` to `target`. `local` is the folder's current content (path ->
/// hash). `before_commit` runs after every download is verified and before the first real
/// file is touched (the journal is written there).
#[allow(clippy::too_many_arguments)]
pub fn apply(
    root: &Path,
    local: &BTreeMap<String, String>,
    base: &[Entry],
    target: &[Entry],
    target_snapshot: &str,
    resuming: bool,
    src: &dyn Source,
    opts: &ApplyOptions,
    before_commit: &mut dyn FnMut() -> Result<(), String>,
) -> Result<Applied, DownError> {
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
    let mut temps: Vec<(&Entry, PathBuf, PathBuf)> = Vec::new();
    let mut fetched = Ok(());
    for e in &writes {
        let dest = safe_join(root, &e.path)?;
        let tmp = temp_path(&dest, e);
        if let Some(parent) = dest.parent() {
            if let Err(x) = fs::create_dir_all(parent) {
                fetched = Err(failed(&format!("cannot create {}", parent.display()), x));
                break;
            }
        }
        let reusable = fs::metadata(&tmp).is_ok_and(|m| m.len() == e.size)
            && current_hash(&tmp).ok().flatten().as_deref() == Some(e.hash.as_str());
        if !reusable {
            if let Err(x) = download(src, target_snapshot, e, &tmp) {
                fetched = Err(x);
                break;
            }
        }
        temps.push((e, dest, tmp));
    }
    if let Err(x) = fetched {
        for (_, _, tmp) in &temps {
            let _ = fs::remove_file(tmp);
        }
        return Err(x);
    }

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
            fs::rename(tmp, dest)
                .map_err(|x| failed(&format!("cannot replace {}", dest.display()), x))?;
        }
        if let Some(parent) = dest.parent() {
            sync_dir(parent);
        }
        done.written += 1;
        done.bytes += e.size;
        after_op(&mut ops)?;
    }
    for e in &deletes {
        let dest = safe_join(root, &e.path)?;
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
        fs::remove_file(&dest)
            .map_err(|x| failed(&format!("cannot remove {}", dest.display()), x))?;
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

fn journal_name(id: &str) -> String {
    format!("down-{id}.json")
}

fn read_journal(cfg: &Path, id: &str) -> Option<Journal> {
    fs::read_to_string(cfg.join(journal_name(id)))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
}

struct HttpSource<'a> {
    http: &'a Http,
    project: &'a str,
}

impl Source for HttpSource<'_> {
    fn open(&self, snapshot: &str, e: &Entry) -> Result<Box<dyn Read + Send>, String> {
        self.http.open(&format!(
            "/api/projects/{}/file?path={}&ref={}&download=1",
            enc(self.project),
            enc(&e.path),
            enc(snapshot)
        ))
    }
}

pub(super) fn fetch_manifest(
    http: &Http,
    project: &str,
    reference: &str,
) -> Result<Vec<Entry>, String> {
    let r = http.get(&format!(
        "/api/projects/{}/tree?ref={}",
        enc(project),
        enc(reference)
    ))?;
    if !r.ok() {
        return Err(r.error_message());
    }
    let list = r.body["entries"]
        .as_array()
        .ok_or("the server's file list was not understood")?;
    list.iter()
        .map(|e| {
            Ok(Entry {
                path: e["path"].as_str().ok_or("a file had no path")?.to_owned(),
                size: e["size"].as_u64().ok_or("a file had no size")?,
                hash: e["file_hash"]
                    .as_str()
                    .ok_or("a file had no hash")?
                    .to_owned(),
                executable: e["executable"] == Value::Bool(true),
            })
        })
        .collect::<Result<_, &str>>()
        .map_err(str::to_owned)
}

#[derive(Debug, Default)]
pub struct Report {
    pub up_to_date: bool,
    pub snapshot: Option<String>,
    pub line: String,
    pub applied: Applied,
    /// An interrupted download was finished (the line may have moved on since).
    pub resumed: bool,
    /// The line has newer work than what was just applied; run again for it.
    pub more_on_server: bool,
}

pub fn pull_once(link: &mut Link, cfg: &Path, quiet: bool) -> Result<Report, String> {
    let say = |msg: String| {
        if !quiet {
            eprintln!("{msg}");
        }
    };
    let id = link_id(&link.dir);
    let _lock = lock_link(cfg, &id)?;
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
                return Err(format!(
                "the line {:?} has no versions on the server yet, so there is nothing to download",
                link.line
            ))
            }
        },
    };
    if !resuming && link.last_synced.as_deref() == Some(target.as_str()) {
        return Ok(Report {
            up_to_date: true,
            line: link.line.clone(),
            snapshot: Some(target),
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
        &target[..target.len().min(12)]
    ));
    let source = HttpSource {
        http: &http,
        project: &link.project,
    };
    let applied = apply(
        root,
        &local,
        &base,
        &target_entries,
        &target,
        resuming,
        &source,
        &ApplyOptions::default(),
        &mut || {
            let j = Journal {
                base: last.clone(),
                target: target.clone(),
            };
            let text = serde_json::to_string(&j).map_err(|e| e.to_string())?;
            creds::write_private(cfg, &journal_name(&id), &text)
        },
    )
    .map_err(|e| e.to_string())?;

    let _ = fs::remove_file(cfg.join(journal_name(&id)));
    link.last_synced = Some(target.clone());
    link.last_synced_at = Some(super::now_secs());
    Ok(Report {
        up_to_date: false,
        more_on_server: head.as_deref().is_some_and(|h| h != target),
        snapshot: Some(target),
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
            base,
            target,
            "snap",
            resuming,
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
        assert_eq!(tree(d.path()), before, "no real file changed, no temp left");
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
            &base,
            &target,
            "snap",
            false,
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
            &base,
            &target,
            "snap",
            false,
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
    fn names_from_the_server_cannot_escape_the_folder() {
        let root = Path::new("/data/music");
        for bad in [
            "../x",
            "a/../../x",
            "/etc/passwd",
            "a//b",
            "a\\b",
            "c:evil",
            "",
            ".",
            "a/./b",
        ] {
            assert!(safe_join(root, bad).is_err(), "{bad:?}");
        }
        assert_eq!(
            safe_join(root, "Samples/kick.wav").unwrap(),
            root.join("Samples").join("kick.wav")
        );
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
