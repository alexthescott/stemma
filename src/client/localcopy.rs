//! Finding a node's file in this computer's linked folders, so the web UI can play the copy on
//! disk instead of fetching the same bytes from the node, and so a transfer into a folder can copy
//! a file it already holds under another name ([`InFolder`]) instead of downloading it again.
//!
//! A file counts only when its content hash is the one asked for, so whatever state the folder is
//! in (behind, ahead, diverged), what is served is exactly the node's file. [`find`] and
//! [`present`] are read-only: they write nothing to a folder or to the hash cache that syncing
//! keeps. [`InFolder`] writes only the transfer's own temporary file.

use super::error::{ClientError, ClientResult};
use super::links::{self, link_id, Link};
use super::scan::{self, hash_file, mtime_ns, Cache};
use crate::locks::LockOrRecover;
use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// The file the page wants: where it is in the project, and what it holds.
pub struct Want<'a> {
    pub project: &'a str,
    pub path: &'a str,
    pub hash: &'a str,
    pub size: u64,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Found {
    /// A file in a linked folder with exactly this content.
    Here { file: PathBuf, size: u64 },
    /// No folder on this computer is linked to the project.
    NotLinked,
    /// The project's folders hold nothing with this content, and nothing at its path.
    Missing,
    /// A folder has a file at this path, but with other content (another version of it).
    Different,
}

impl Found {
    /// The reason the page is given when the file is not here.
    pub fn reason(&self) -> &'static str {
        match self {
            Found::Here { .. } => "here",
            Found::NotLinked => "not-linked",
            Found::Missing => "missing",
            Found::Different => "different",
        }
    }
}

/// Hashes worked out here (files the sync cache had no fresh hash for), by file and the size and
/// mtime it had then, so seeking through a track does not hash it again. Memory only.
#[derive(Default)]
pub struct Memo(Mutex<HashMap<PathBuf, (u64, u64, String)>>);

const MEMO_MAX: usize = 8192;

impl Memo {
    fn get(&self, file: &Path, size: u64, mtime: u64) -> Option<String> {
        let memo = self.0.lock_or_recover();
        memo.get(file)
            .filter(|(s, m, _)| *s == size && *m == mtime)
            .map(|(_, _, h)| h.clone())
    }

    fn put(&self, file: PathBuf, size: u64, mtime: u64, hash: String) {
        let mut memo = self.0.lock_or_recover();
        if memo.len() >= MEMO_MAX {
            memo.clear();
        }
        memo.insert(file, (size, mtime, hash));
    }
}

fn is_hash(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn folders_for(cfg: &Path, project: &str) -> ClientResult<Vec<Link>> {
    Ok(links::load(cfg)?
        .links
        .into_iter()
        .filter(|l| l.project == project)
        .collect())
}

/// `rel` inside the folder at `root`, as a regular file that really is inside it (not reached
/// through a symlink, which syncing never follows either). `None` when there is no such file.
fn file_in(root: &Path, rel: &str) -> Option<(PathBuf, fs::Metadata)> {
    let file = crate::ingest::safe_join(root, rel).ok()?;
    let meta = fs::symlink_metadata(&file).ok()?;
    if !meta.is_file() {
        return None;
    }
    let real = fs::canonicalize(&file).ok()?;
    let real_root = fs::canonicalize(root).ok()?;
    real.starts_with(&real_root).then_some((file, meta))
}

/// The content hash of a file whose size is already known to match: from the sync's cache when
/// the file is unchanged since, else from the memo, else read in full (and remembered).
fn hash_of(
    file: &Path,
    meta: &fs::Metadata,
    rel: &str,
    cache: &Cache,
    memo: &Memo,
) -> std::io::Result<String> {
    let (size, mtime) = (meta.len(), mtime_ns(meta));
    if let Some(h) = cache.hash_if_unchanged(rel, size, mtime) {
        return Ok(h.to_owned());
    }
    if let Some(h) = memo.get(file, size, mtime) {
        return Ok(h);
    }
    let hash = hash_file(file)?;
    // Remembered only if the file held still while it was read.
    let after = fs::metadata(file)?;
    if after.len() == size && mtime_ns(&after) == mtime {
        memo.put(file.to_path_buf(), size, mtime, hash.clone());
    }
    Ok(hash)
}

/// Looks for `want` in the folders linked to its project: at its own path first, then anywhere
/// else a sync last saw the same content (a file moved or renamed since).
pub fn find(cfg: &Path, want: &Want, memo: &Memo) -> ClientResult<Found> {
    if !is_hash(want.hash) {
        return Err(ClientError::Invalid(format!(
            "{:?} is not a file hash",
            want.hash
        )));
    }
    let folders = folders_for(cfg, want.project)?;
    if folders.is_empty() {
        return Ok(Found::NotLinked);
    }
    let caches: Vec<Cache> = folders
        .iter()
        .map(|l| scan::load_cache(cfg, &link_id(&l.dir)))
        .collect();
    let mut different = false;
    for (link, cache) in folders.iter().zip(&caches) {
        let Some((file, meta)) = file_in(Path::new(&link.dir), want.path) else {
            continue;
        };
        let same = meta.len() == want.size
            && hash_of(&file, &meta, want.path, cache, memo)
                .map_err(|e| ClientError::local(format!("cannot read {}", want.path), e))?
                == want.hash;
        if same {
            return Ok(Found::Here {
                file,
                size: meta.len(),
            });
        }
        different = true;
    }
    for (link, cache) in folders.iter().zip(&caches) {
        for (rel, size, mtime, hash) in cache.entries() {
            if hash != want.hash || size != want.size {
                continue;
            }
            let Some((file, meta)) = file_in(Path::new(&link.dir), rel) else {
                continue;
            };
            if meta.len() == size && mtime_ns(&meta) == mtime {
                return Ok(Found::Here { file, size });
            }
        }
    }
    Ok(if different {
        Found::Different
    } else {
        Found::Missing
    })
}

/// What the folders linked to a project hold.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Presence {
    /// Content hashes of the files in them now.
    pub hashes: BTreeSet<String>,
    /// Files whose hash was not known and not worked out in time: neither here nor not.
    pub unsure: BTreeSet<String>,
}

/// What the folders linked to `project` hold now, or `None` when no folder here follows it. A
/// file's hash comes from the sync's cache or the memo while the file is unchanged since; files
/// with neither (just brought in, or edited) are hashed until `budget` runs out, and the rest are
/// listed as unsure.
pub fn present(
    cfg: &Path,
    project: &str,
    memo: &Memo,
    budget: std::time::Duration,
) -> ClientResult<Option<Presence>> {
    let folders = folders_for(cfg, project)?;
    if folders.is_empty() {
        return Ok(None);
    }
    let began = std::time::Instant::now();
    let mut out = Presence::default();
    for link in &folders {
        let root = Path::new(&link.dir);
        let cache = scan::load_cache(cfg, &link_id(&link.dir));
        // A folder that can't be read now holds nothing that can be played from it.
        let Ok(sc) = scan::scan(root, &crate::ingest::IgnoreRules::default()) else {
            continue;
        };
        for f in &sc.files {
            let known = cache
                .hash_if_unchanged(&f.rel, f.size, f.mtime_ns)
                .map(str::to_owned)
                .or_else(|| memo.get(&f.abs, f.size, f.mtime_ns));
            let hash = match known {
                Some(h) => Some(h),
                None if began.elapsed() < budget => fs::symlink_metadata(&f.abs)
                    .ok()
                    .and_then(|m| hash_of(&f.abs, &m, &f.rel, &cache, memo).ok()),
                None => None,
            };
            match hash {
                Some(h) => {
                    out.hashes.insert(h);
                }
                None => {
                    out.unsure.insert(f.rel.clone());
                }
            }
        }
    }
    Ok(Some(out))
}

/// The files already in one folder, by content, so a transfer into it can take a file it already
/// has (moved or renamed since) from there instead of downloading the same bytes again.
///
/// It goes by the hashes the transfer's own scan found and hashes nothing but the copies it makes,
/// each checked like a download: a file that changed since the scan is simply not used.
pub(in crate::client) struct InFolder<'a> {
    root: &'a Path,
    by_hash: HashMap<&'a str, Vec<&'a str>>,
    /// Files this transfer replaces or removes. Their name goes away, so a copy may share their
    /// bytes (a hard link) instead of taking more space.
    #[cfg_attr(
        not(unix),
        expect(dead_code, reason = "files are never hard-linked on Windows")
    )]
    leaving: BTreeSet<&'a str>,
    /// Of those, the ones already shared once: two new files never share one set of bytes.
    shared: BTreeSet<&'a str>,
}

impl<'a> InFolder<'a> {
    /// `local` is the folder as the transfer scanned it (path -> content hash).
    pub(in crate::client) fn new(
        root: &'a Path,
        local: &'a std::collections::BTreeMap<String, String>,
        leaving: impl IntoIterator<Item = &'a str>,
    ) -> Self {
        let mut by_hash: HashMap<&str, Vec<&str>> = HashMap::new();
        for (path, hash) in local {
            by_hash.entry(hash).or_default().push(path);
        }
        InFolder {
            root,
            by_hash,
            leaving: leaving.into_iter().collect(),
            shared: BTreeSet::new(),
        }
    }

    /// Puts the bytes of `e` into `tmp` (its temporary file, beside where it goes) from a file in
    /// this folder with the same content, and checks them exactly as a download is checked. False
    /// when no file here has them now; `tmp` is then left absent for a download to fill.
    pub(in crate::client) fn copy_into(&mut self, e: &super::down::Entry, tmp: &Path) -> bool {
        let candidates = self
            .by_hash
            .get(e.hash.as_str())
            .cloned()
            .unwrap_or_default();
        for rel in candidates {
            if rel == e.path {
                continue; // that is where it goes; the transfer would not be fetching it
            }
            let Some((file, meta)) = file_in(self.root, rel) else {
                continue;
            };
            if meta.len() != e.size {
                continue; // changed since the scan
            }
            let share = self.may_share(rel, &meta, e.executable);
            match stage_copy(&file, tmp, share, e) {
                Ok(true) => {
                    if share {
                        self.shared.insert(rel);
                    }
                    return true;
                }
                // Not the bytes the scan saw (edited since), or not readable: try the next one, or
                // let the download fetch it.
                Ok(false) | Err(_) => {
                    let _ = fs::remove_file(tmp);
                }
            }
        }
        false
    }

    /// A hard link only for a file whose name this transfer takes away, once, and only where the
    /// permissions already match: changing them would change the original too. Never on Windows,
    /// where an open file with two names is harder to replace.
    fn may_share(&self, rel: &str, meta: &fs::Metadata, executable: bool) -> bool {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let exec = meta.permissions().mode() & 0o111 != 0;
            self.leaving.contains(rel) && !self.shared.contains(rel) && exec == executable
        }
        #[cfg(not(unix))]
        {
            let _ = (rel, meta, executable);
            false
        }
    }
}

/// Copies (or, when `share`, hard-links) `from` to `tmp` and checks the result against `e`. Never
/// a rename: `from` stays where it is for the rest of the transfer to deal with in the usual way.
fn stage_copy(
    from: &Path,
    tmp: &Path,
    share: bool,
    e: &super::down::Entry,
) -> std::io::Result<bool> {
    // Whatever is at `tmp` goes first: writing into it could write into a file it shares bytes with.
    match fs::remove_file(tmp) {
        Err(x) if x.kind() != std::io::ErrorKind::NotFound => return Err(x),
        _ => {}
    }
    let linked = share && fs::hard_link(from, tmp).is_ok();
    if !linked {
        // Streamed by the OS; a copy-on-write clone where the filesystem has one (APFS, btrfs).
        fs::copy(from, tmp)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = if e.executable { 0o755 } else { 0o644 };
            fs::set_permissions(tmp, fs::Permissions::from_mode(mode))?;
        }
        // Opened for writing: Windows refuses to flush a file opened only for reading.
        fs::OpenOptions::new().write(true).open(tmp)?.sync_all()?;
    }
    Ok(fs::metadata(tmp)?.len() == e.size && hash_file(tmp)? == e.hash)
}

/// True when a folder linked to `project` last matched `snapshot` on its node.
pub fn synced_to(cfg: &Path, project: &str, snapshot: &str) -> bool {
    folders_for(cfg, project).is_ok_and(|ls| {
        ls.iter()
            .any(|l| l.last_synced.as_deref() == Some(snapshot))
    })
}

#[cfg(test)]
mod tests {
    use super::super::links::Links;
    use super::super::testkit::{hash, write};
    use super::*;
    use crate::ingest::IgnoreRules;

    /// A config dir with one folder linked to project `song`, its files hashed as a sync would.
    fn linked(files: &[(&str, &[u8])]) -> (tempfile::TempDir, tempfile::TempDir) {
        let cfg = tempfile::tempdir().unwrap();
        let dir = tempfile::tempdir().unwrap();
        for (rel, data) in files {
            write(dir.path(), rel, data);
        }
        let d = dir.path().to_string_lossy().into_owned();
        let link = Link {
            dir: d.clone(),
            server: "https://node.example".into(),
            project: "song".into(),
            line: "main".into(),
            last_synced: Some("snap1".into()),
            last_synced_at: None,
        };
        links::save(cfg.path(), &Links { links: vec![link] }).unwrap();
        // Hashed as a sync would, with mtimes far enough back to be trusted.
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(60);
        for (rel, _) in files {
            let f = fs::File::options()
                .write(true)
                .open(dir.path().join(rel))
                .unwrap();
            f.set_modified(old).unwrap();
        }
        scan::scan_and_hash(
            dir.path(),
            &IgnoreRules::default(),
            cfg.path(),
            &link_id(&d),
        )
        .unwrap();
        (cfg, dir)
    }

    fn want<'a>(path: &'a str, hash: &'a str, size: usize) -> Want<'a> {
        Want {
            project: "song",
            path,
            hash,
            size: size as u64,
        }
    }

    #[test]
    fn the_same_file_at_its_path_is_found() {
        let (cfg, dir) = linked(&[("mix/take.wav", b"take one")]);
        let h = hash(b"take one");
        let found = find(cfg.path(), &want("mix/take.wav", &h, 8), &Memo::default()).unwrap();
        assert_eq!(
            found,
            Found::Here {
                file: dir.path().join("mix/take.wav"),
                size: 8
            }
        );
    }

    #[test]
    fn a_file_moved_since_is_found_by_its_content() {
        let (cfg, dir) = linked(&[("renamed.wav", b"take one")]);
        let h = hash(b"take one");
        let found = find(cfg.path(), &want("mix/take.wav", &h, 8), &Memo::default()).unwrap();
        assert_eq!(
            found,
            Found::Here {
                file: dir.path().join("renamed.wav"),
                size: 8
            }
        );
    }

    #[test]
    fn another_version_at_the_path_is_different_and_never_served() {
        let (cfg, _dir) = linked(&[("take.wav", b"take two")]);
        let h = hash(b"take one");
        let m = Memo::default();
        assert_eq!(
            find(cfg.path(), &want("take.wav", &h, 8), &m).unwrap(),
            Found::Different
        );
        // A size that differs settles it without reading the file.
        assert_eq!(
            find(cfg.path(), &want("take.wav", &h, 3), &m).unwrap(),
            Found::Different
        );
    }

    #[test]
    fn a_file_edited_after_the_last_sync_is_hashed_again() {
        let (cfg, dir) = linked(&[("take.wav", b"take one")]);
        // Same size, new content, new mtime: the cached hash no longer counts.
        fs::write(dir.path().join("take.wav"), b"take two").unwrap();
        let old = hash(b"take one");
        let new = hash(b"take two");
        let m = Memo::default();
        assert_eq!(
            find(cfg.path(), &want("take.wav", &old, 8), &m).unwrap(),
            Found::Different
        );
        assert!(matches!(
            find(cfg.path(), &want("take.wav", &new, 8), &m).unwrap(),
            Found::Here { .. }
        ));
    }

    #[test]
    fn nothing_linked_nothing_there_and_bad_input() {
        let (cfg, _dir) = linked(&[("a.wav", b"a")]);
        let h = hash(b"zzz");
        let m = Memo::default();
        assert_eq!(
            find(cfg.path(), &want("b.wav", &h, 3), &m).unwrap(),
            Found::Missing
        );
        let other = Want {
            project: "other",
            ..want("a.wav", &h, 3)
        };
        assert_eq!(find(cfg.path(), &other, &m).unwrap(), Found::NotLinked);
        assert!(find(cfg.path(), &want("a.wav", "../../etc", 1), &m).is_err());
    }

    #[test]
    fn a_path_out_of_the_folder_is_never_read() {
        let outside = tempfile::tempdir().unwrap();
        write(outside.path(), "secret.wav", b"secret");
        let (cfg, dir) = linked(&[("a.wav", b"a")]);
        let h = hash(b"secret");
        let m = Memo::default();
        let up = format!(
            "../{}/secret.wav",
            outside.path().file_name().unwrap().to_string_lossy()
        );
        assert_eq!(
            find(cfg.path(), &want(&up, &h, 6), &m).unwrap(),
            Found::Missing
        );
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(outside.path(), dir.path().join("link")).unwrap();
            assert_eq!(
                find(cfg.path(), &want("link/secret.wav", &h, 6), &m).unwrap(),
                Found::Missing
            );
        }
        #[cfg(not(unix))]
        let _ = dir;
    }

    #[test]
    fn present_lists_what_the_folder_holds_now() {
        let (cfg, dir) = linked(&[("a.wav", b"a"), ("b.wav", b"bb")]);
        fs::remove_file(dir.path().join("b.wav")).unwrap();
        // Just brought in: not in the sync's cache, so hashed here.
        write(dir.path(), "new/c.wav", b"ccc");
        let m = Memo::default();
        let long = std::time::Duration::from_secs(60);
        let got = present(cfg.path(), "song", &m, long).unwrap().unwrap();
        assert_eq!(got.hashes, BTreeSet::from([hash(b"a"), hash(b"ccc")]));
        assert!(got.unsure.is_empty());
        assert_eq!(present(cfg.path(), "other", &m, long).unwrap(), None);
    }

    #[test]
    fn present_leaves_files_it_had_no_time_to_hash_unsure() {
        let (cfg, dir) = linked(&[("a.wav", b"a")]);
        write(dir.path(), "new.wav", b"new");
        let got = present(
            cfg.path(),
            "song",
            &Memo::default(),
            std::time::Duration::ZERO,
        )
        .unwrap()
        .unwrap();
        assert_eq!(got.hashes, BTreeSet::from([hash(b"a")]));
        assert_eq!(got.unsure, BTreeSet::from(["new.wav".to_owned()]));
    }

    #[test]
    fn synced_to_names_the_version_the_folder_last_matched() {
        let (cfg, _dir) = linked(&[("a.wav", b"a")]);
        assert!(synced_to(cfg.path(), "song", "snap1"));
        assert!(!synced_to(cfg.path(), "song", "snap0"));
        assert!(!synced_to(cfg.path(), "other", "snap1"));
    }
}
