//! Rules: docs/spec.md §8. Each file's hash is cached against its size and mtime and only
//! recomputed when one of them changes.

use super::error::{ClientError, ClientResult};
use crate::ingest::{
    component_to_nfc, is_system_folder, validate_paths, windows_problem, IgnoreRules,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Directories that are never synced, wherever they are.
const ALWAYS_EXCLUDED_DIRS: &[&str] = &[".stemma", ".stemma-trash", "__MACOSX"];

/// A file modified this recently may be modified again within the same timestamp tick, so its
/// cached hash can't be trusted next time (the same "racily clean" rule git uses).
const RACY_WINDOW: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanFile {
    /// Stored form: relative, `/`-separated, NFC.
    pub rel: String,
    pub abs: PathBuf,
    pub size: u64,
    pub mtime_ns: u64,
}

#[derive(Debug, Default)]
pub struct Scan {
    pub files: Vec<ScanFile>,
    /// Folders with nothing syncable under them, byte-sorted (the manifest's `dirs`). A folder
    /// holding only ignored files counts as empty. Why: docs/encoding.md, "Empty folders".
    pub dirs: Vec<String>,
    /// Things that were skipped, each worth telling the person about.
    pub warnings: Vec<String>,
    /// Junk files and folders skipped by the ignore rules.
    pub ignored: usize,
}

/// What a folder holds, as comparisons need it: each file's content hash, and its size and
/// executable bit (the parts of a version's file list that a hash alone does not carry).
#[derive(Debug, Default)]
pub struct LocalFiles {
    pub hashes: std::collections::BTreeMap<String, String>,
    pub meta: std::collections::BTreeMap<String, FileMeta>,
    /// Empty folders ([`Scan::dirs`]).
    pub dirs: Vec<String>,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct FileMeta {
    pub size: u64,
    pub executable: bool,
}

pub use crate::platform::mtime_ns;

pub fn scan(root: &Path, rules: &IgnoreRules) -> ClientResult<Scan> {
    let meta = fs::symlink_metadata(root)
        .map_err(|e| ClientError::local(format!("cannot read {}", root.display()), e))?;
    if !meta.is_dir() {
        return Err(ClientError::Local(format!(
            "{} is not a folder",
            root.display()
        )));
    }
    let mut out = Scan::default();
    // Iterative so a very deep tree can't overflow the stack.
    let mut stack: Vec<(PathBuf, String)> = vec![(root.to_path_buf(), String::new())];
    while let Some((dir, prefix)) = stack.pop() {
        for entry in sorted_entries(&dir)? {
            if let Some(sub) = look_at(&entry, &prefix, rules, &mut out)? {
                stack.push(sub);
            }
        }
    }
    out.files.sort_by(|a, b| a.rel.cmp(&b.rel));
    out.dirs = empty_leaves(&out.files, std::mem::take(&mut out.dirs));
    check_paths(&out.files, &out.dirs)?;
    Ok(out)
}

/// Of every folder the walk went into, those with no file and no folder beneath them.
fn empty_leaves(files: &[ScanFile], mut visited: Vec<String>) -> Vec<String> {
    let mut has_content: std::collections::HashSet<String> = std::collections::HashSet::new();
    for p in files
        .iter()
        .map(|f| f.rel.as_str())
        .chain(visited.iter().map(String::as_str))
    {
        has_content.extend(p.match_indices('/').map(|(i, _)| p[..i].to_owned()));
    }
    visited.retain(|d| !has_content.contains(d.as_str()));
    visited.sort_by(|a, b| a.as_bytes().cmp(b.as_bytes()));
    visited
}

fn sorted_entries(dir: &Path) -> ClientResult<Vec<fs::DirEntry>> {
    let mut entries: Vec<_> = fs::read_dir(dir)
        .map_err(|e| ClientError::local(format!("cannot read {}", dir.display()), e))?
        .collect::<Result<_, _>>()
        .map_err(|e| ClientError::local(format!("cannot read {}", dir.display()), e))?;
    entries.sort_by_key(fs::DirEntry::file_name);
    Ok(entries)
}

/// Sorts one entry of the folder under `prefix` into `out`: a file to sync, or something
/// ignored or skipped (with a warning when the person should know). Returns a folder to go into.
fn look_at(
    entry: &fs::DirEntry,
    prefix: &str,
    rules: &IgnoreRules,
    out: &mut Scan,
) -> ClientResult<Option<(PathBuf, String)>> {
    let raw = entry.file_name();
    let display = raw.to_string_lossy().into_owned();
    let rel_display = format!("{prefix}{display}");
    let ft = entry
        .file_type()
        .map_err(|e| ClientError::local(format!("cannot inspect {rel_display}"), e))?;
    let is_dir = ft.is_dir();
    // Junk is judged on the raw name first: Finder's "Icon\r" must be skipped, not flagged.
    if rules.is_ignored(&display, is_dir)
        || (is_dir
            && (ALWAYS_EXCLUDED_DIRS.contains(&display.as_str()) || is_system_folder(&display)))
    {
        out.ignored += 1;
        return Ok(None);
    }
    // Our own unfinished downloads: kept to carry on from, never part of the folder.
    if display.ends_with(super::down::PART_SUFFIX) {
        return Ok(None);
    }
    if ft.is_symlink() {
        out.warnings
            .push(format!("skipped symlink (never followed): {rel_display}"));
        return Ok(None);
    }
    let Ok(name) = component_to_nfc(&raw) else {
        out.warnings.push(format!(
            "skipped {rel_display}: its name is not valid UTF-8 (rename it to sync it)"
        ));
        return Ok(None);
    };
    if let Some(why) = windows_problem(&name) {
        let what = if is_dir {
            "folder (and everything in it)"
        } else {
            "file"
        };
        out.warnings.push(format!(
            "skipped {what} {prefix}{name}: the name {why}, so it can't exist on Windows (rename it to sync it)"
        ));
        return Ok(None);
    }
    if is_dir {
        // `out.dirs` holds every folder entered until `scan` keeps only the empty ones.
        out.dirs.push(format!("{prefix}{name}"));
        return Ok(Some((entry.path(), format!("{prefix}{name}/"))));
    }
    if ft.is_file() {
        let meta = entry
            .metadata()
            .map_err(|e| ClientError::local(format!("cannot read {rel_display}"), e))?;
        out.files.push(ScanFile {
            rel: format!("{prefix}{name}"),
            abs: entry.path(),
            size: meta.len(),
            mtime_ns: mtime_ns(&meta),
        });
    } else {
        out.warnings
            .push(format!("skipped {rel_display}: not a regular file"));
    }
    Ok(None)
}

/// Refuses a folder whose paths could not be stored as a version (clashing names and the like).
fn check_paths(files: &[ScanFile], dirs: &[String]) -> ClientResult<()> {
    let paths: Vec<String> = files
        .iter()
        .map(|f| f.rel.clone())
        .chain(dirs.iter().cloned())
        .collect();
    let problems = validate_paths(&paths);
    if problems.is_empty() {
        return Ok(());
    }
    let list: Vec<String> = problems.iter().map(ToString::to_string).collect();
    Err(ClientError::Invalid(format!(
        "this folder can't be synced as it is:\n  {}",
        list.join("\n  ")
    )))
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
struct CacheEntry {
    size: u64,
    mtime_ns: u64,
    hash: String,
}

/// Remembered hashes for one linked folder. Losing it only costs time, never correctness.
#[derive(Serialize, Deserialize, Default, Debug)]
pub struct Cache {
    #[serde(default)]
    files: BTreeMap<String, CacheEntry>,
}

impl Cache {
    /// The remembered hash of `rel`, when the file still has the size and mtime it had then.
    pub fn hash_if_unchanged(&self, rel: &str, size: u64, mtime_ns: u64) -> Option<&str> {
        self.files
            .get(rel)
            .filter(|c| c.size == size && c.mtime_ns == mtime_ns)
            .map(|c| c.hash.as_str())
    }

    /// Every remembered file: `(path, size, mtime_ns, hash)`.
    pub fn entries(&self) -> impl Iterator<Item = (&str, u64, u64, &str)> {
        self.files
            .iter()
            .map(|(rel, c)| (rel.as_str(), c.size, c.mtime_ns, c.hash.as_str()))
    }
}

pub(super) fn cache_name(id: &str) -> String {
    format!("cache-{id}.json")
}

pub fn load_cache(dir: &Path, id: &str) -> Cache {
    fs::read_to_string(dir.join(cache_name(id)))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

pub fn save_cache(dir: &Path, id: &str, cache: &Cache) -> ClientResult<()> {
    let text = serde_json::to_string(cache).map_err(|e| ClientError::Local(e.to_string()))?;
    super::creds::write_private(dir, &cache_name(id), &text)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hashed {
    pub rel: String,
    pub abs: PathBuf,
    pub size: u64,
    pub mtime_ns: u64,
    pub hash: String,
}

pub fn hash_file(path: &Path) -> std::io::Result<String> {
    let mut f = fs::File::open(path)?;
    let mut h = blake3::Hasher::new();
    h.update_reader(&mut f)?;
    Ok(h.finalize().to_hex().to_string())
}

/// Reuses and refreshes the folder's saved hash cache (`id` names it under `cfg`).
pub fn scan_and_hash(
    root: &Path,
    rules: &IgnoreRules,
    cfg: &Path,
    id: &str,
) -> ClientResult<(Scan, BTreeMap<String, String>)> {
    let started = SystemTime::now();
    let sc = scan(root, rules)?;
    let mut cache = load_cache(cfg, id);
    let hashed = hash_files(&sc.files, &mut cache, started, |_, _| {})?;
    if let Err(e) = save_cache(cfg, id, &cache) {
        log_warn_once!(
            "scan",
            "could not save the hash cache ({e}); every scan will re-hash"
        );
    }
    let hashes = hashed.into_iter().map(|h| (h.rel, h.hash)).collect();
    Ok((sc, hashes))
}

/// From the project's `ignore` list on the node.
pub fn project_rules(ignore: Option<&serde_json::Value>) -> IgnoreRules {
    match ignore.and_then(serde_json::Value::as_array) {
        Some(a) => IgnoreRules::new(a.iter().filter_map(|v| v.as_str().map(str::to_owned))),
        None => IgnoreRules::default(),
    }
}

/// Hashes every file, reusing cached hashes for files whose size and mtime are unchanged.
/// A file that changes while being read is retried, and if it never settles the whole round
/// is abandoned: leaving it out would make the version look like it was deleted.
pub fn hash_files(
    files: &[ScanFile],
    cache: &mut Cache,
    started: SystemTime,
    mut progress: impl FnMut(usize, usize),
) -> ClientResult<Vec<Hashed>> {
    let racy_after = started
        .checked_sub(RACY_WINDOW)
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX));
    let mut fresh = Cache::default();
    let mut out = Vec::with_capacity(files.len());
    for (i, f) in files.iter().enumerate() {
        let hit = cache
            .files
            .get(&f.rel)
            .filter(|c| c.size == f.size && c.mtime_ns == f.mtime_ns);
        let (hash, size, mtime) = if let Some(c) = hit {
            (c.hash.clone(), f.size, f.mtime_ns)
        } else {
            // Only real hashing is worth reporting; cache hits are instant.
            progress(i, files.len());
            settle(f)?
        };
        if mtime < racy_after {
            fresh.files.insert(
                f.rel.clone(),
                CacheEntry {
                    size,
                    mtime_ns: mtime,
                    hash: hash.clone(),
                },
            );
        }
        out.push(Hashed {
            rel: f.rel.clone(),
            abs: f.abs.clone(),
            size,
            mtime_ns: mtime,
            hash,
        });
    }
    *cache = fresh; // also forgets files that no longer exist
    Ok(out)
}

/// Hashes a file, re-checking its size and mtime afterwards; returns `(hash, size, mtime)`.
fn settle(f: &ScanFile) -> ClientResult<(String, u64, u64)> {
    let cannot_read = |e: std::io::Error| {
        ClientError::local(
            format!("cannot read {}", f.rel),
            crate::platform::io_text(&e),
        )
    };
    for attempt in 0..3 {
        let before = fs::metadata(&f.abs).map_err(cannot_read)?;
        let hash = hash_file(&f.abs).map_err(cannot_read)?;
        let after = fs::metadata(&f.abs).map_err(cannot_read)?;
        if before.len() == after.len() && mtime_ns(&before) == mtime_ns(&after) {
            return Ok((hash, after.len(), mtime_ns(&after)));
        }
        if attempt < 2 {
            std::thread::sleep(Duration::from_millis(500));
        }
    }
    Err(ClientError::Local(format!(
        "{} keeps changing while it is being read; try again when it is quiet",
        f.rel
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(root: &Path, rel: &str, data: &[u8]) {
        assert!(try_write(root, rel, data), "cannot create {rel}");
    }

    /// Creates a file, through a `\\?\` path on Windows so names Explorer refuses (`CON.txt`,
    /// a trailing dot) can still be made. False when this filesystem cannot hold the name at
    /// all (NTFS refuses `|` and control characters even then).
    fn try_write(root: &Path, rel: &str, data: &[u8]) -> bool {
        let p = if cfg!(windows) {
            fs::canonicalize(root).unwrap().join(rel.replace('/', "\\"))
        } else {
            root.join(rel)
        };
        fs::create_dir_all(p.parent().unwrap()).is_ok() && fs::write(p, data).is_ok()
    }

    fn rels(s: &Scan) -> Vec<&str> {
        s.files.iter().map(|f| f.rel.as_str()).collect()
    }

    #[test]
    fn lists_files_skips_junk_and_normalizes_names() {
        let d = tempfile::tempdir().unwrap();
        write(d.path(), "song.als", b"als");
        write(d.path(), "Samples/kick.wav", b"kick");
        write(d.path(), "Samples/.DS_Store", b"junk");
        write(d.path(), "._resource", b"junk");
        write(d.path(), "scratch.tmp", b"junk");
        write(d.path(), "Backup/old.als", b"autosave");
        // Finder's folder-icon file; NTFS can't hold a carriage return in a name.
        let icon = try_write(d.path(), "Icon\r", b"finder");
        write(d.path(), ".stemma/x", b"ours");
        // "é" typed as e + combining accent (what macOS often produces) is stored precomposed.
        write(d.path(), "cafe\u{301}.txt", b"nfd");
        let s = scan(d.path(), &IgnoreRules::default()).unwrap();
        assert_eq!(
            rels(&s),
            vec!["Samples/kick.wav", "caf\u{e9}.txt", "song.als"]
        );
        assert_eq!(s.ignored, 5 + usize::from(icon), "{:?}", s.warnings);
        assert!(s.warnings.is_empty(), "{:?}", s.warnings);
    }

    /// A project can be a whole drive: what the system keeps there is not part of it.
    #[test]
    fn the_systems_own_folders_on_a_drive_are_not_read() {
        let d = tempfile::tempdir().unwrap();
        write(d.path(), "song.als", b"als");
        for name in [
            "$RECYCLE.BIN",
            "System Volume Information",
            ".Trashes",
            "$Recycle.Bin",
        ] {
            write(d.path(), &format!("{name}/deleted.wav"), b"gone");
        }
        let s = scan(d.path(), &IgnoreRules::default()).unwrap();
        assert_eq!(rels(&s), vec!["song.als"]);
        assert!(s.dirs.is_empty() && s.warnings.is_empty(), "{s:?}");
    }

    #[test]
    fn folders_with_nothing_syncable_in_them_are_listed() {
        let d = tempfile::tempdir().unwrap();
        write(d.path(), "song.als", b"als");
        // Ableton's marker folder: empty, or holding only junk, it still has to arrive.
        fs::create_dir(d.path().join("Ableton Project Info")).unwrap();
        write(d.path(), "Bounces/.DS_Store", b"junk");
        write(d.path(), "Samples/kick.wav", b"kick");
        fs::create_dir_all(d.path().join("Samples/Processed/Empty")).unwrap();
        // Ignored folders are not part of the folder at all.
        fs::create_dir(d.path().join("Backup")).unwrap();
        let s = scan(d.path(), &IgnoreRules::default()).unwrap();
        assert_eq!(
            s.dirs,
            vec!["Ableton Project Info", "Bounces", "Samples/Processed/Empty"]
        );
    }

    #[test]
    fn names_windows_cannot_have_are_reported_and_skipped_not_renamed() {
        let d = tempfile::tempdir().unwrap();
        write(d.path(), "ok.wav", b"ok");
        // NTFS refuses `|` outright; the other two can be made through a `\\?\` path.
        let pipe = try_write(d.path(), "bad|name.wav", b"x");
        write(d.path(), "trailing.dot./inside.wav", b"x");
        write(d.path(), "CON.txt", b"x");
        let s = scan(d.path(), &IgnoreRules::default()).unwrap();
        assert_eq!(rels(&s), vec!["ok.wav"]);
        assert_eq!(s.warnings.len(), 2 + usize::from(pipe), "{:?}", s.warnings);
        assert!(s
            .warnings
            .iter()
            .any(|w| w.contains("CON.txt") && w.contains("Windows")));
        if pipe {
            assert!(s
                .warnings
                .iter()
                .any(|w| w.contains("bad|name.wav") && w.contains("Windows")));
        }
        assert!(s.warnings.iter().any(|w| w.contains("everything in it")));
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_are_never_followed() {
        let d = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        write(outside.path(), "secret.txt", b"not ours");
        write(d.path(), "real.txt", b"real");
        std::os::unix::fs::symlink(outside.path(), d.path().join("linked-dir")).unwrap();
        std::os::unix::fs::symlink(
            outside.path().join("secret.txt"),
            d.path().join("linked-file"),
        )
        .unwrap();
        let s = scan(d.path(), &IgnoreRules::default()).unwrap();
        assert_eq!(rels(&s), vec!["real.txt"]);
        assert_eq!(s.warnings.len(), 2);
        assert!(s.warnings.iter().all(|w| w.contains("symlink")));
    }

    /// A junction (no special rights needed) is a link too; symlinks need Developer Mode.
    #[cfg(windows)]
    #[test]
    fn junctions_and_windows_symlinks_are_never_followed() {
        let d = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        write(outside.path(), "secret.txt", b"not ours");
        write(d.path(), "real.txt", b"real");
        let ok = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(d.path().join("junction"))
            .arg(outside.path())
            .output()
            .unwrap();
        assert!(ok.status.success(), "{ok:?}");
        let mut expected = 1;
        if std::os::windows::fs::symlink_file(
            outside.path().join("secret.txt"),
            d.path().join("linked-file"),
        )
        .is_ok()
        {
            expected += 1;
        }
        let s = scan(d.path(), &IgnoreRules::default()).unwrap();
        assert_eq!(rels(&s), vec!["real.txt"]);
        assert_eq!(s.warnings.len(), expected, "{:?}", s.warnings);
        assert!(s.warnings.iter().all(|w| w.contains("symlink")));
    }

    #[test]
    fn case_collisions_are_an_error_naming_both_files() {
        let d = tempfile::tempdir().unwrap();
        write(d.path(), "Kick.wav", b"a");
        let second = d.path().join("kick.wav");
        // Some filesystems (macOS default) can't hold both; the check matters where they can.
        if fs::write(&second, b"b").is_ok()
            && d.path().join("Kick.wav").exists()
            && fs::read_dir(d.path()).unwrap().count() == 2
        {
            let err = scan(d.path(), &IgnoreRules::default()).unwrap_err();
            assert!(matches!(err, ClientError::Invalid(_)), "{err:?}");
            let err = err.to_string();
            assert!(
                err.contains("Kick.wav") && err.contains("kick.wav"),
                "{err}"
            );
        }
    }

    #[test]
    fn a_missing_or_non_folder_root_is_an_error() {
        let d = tempfile::tempdir().unwrap();
        assert!(scan(&d.path().join("nope"), &IgnoreRules::default()).is_err());
        write(d.path(), "file", b"x");
        assert!(scan(&d.path().join("file"), &IgnoreRules::default())
            .unwrap_err()
            .to_string()
            .contains("not a folder"));
    }

    #[test]
    fn hashes_match_blake3_and_unchanged_files_are_not_reread() {
        let d = tempfile::tempdir().unwrap();
        write(d.path(), "a.bin", b"hello");
        write(d.path(), "b.bin", b"world");
        let long_ago = SystemTime::now() + Duration::from_secs(3600); // "now" is well after the files
        let s = scan(d.path(), &IgnoreRules::default()).unwrap();
        let mut cache = Cache::default();
        let first = hash_files(&s.files, &mut cache, long_ago, |_, _| {}).unwrap();
        assert_eq!(first[0].hash, blake3::hash(b"hello").to_hex().to_string());
        assert_eq!(first[1].hash, blake3::hash(b"world").to_hex().to_string());

        // Poison the cached hash of a.bin: if the cache is used, the poison comes back out.
        cache.files.get_mut("a.bin").unwrap().hash = "cached".into();
        let again = hash_files(&s.files, &mut cache, long_ago, |_, _| {}).unwrap();
        assert_eq!(again[0].hash, "cached", "an unchanged file is not re-read");
        assert_eq!(again[1].hash, first[1].hash);

        // A changed size invalidates it, a deleted file is forgotten.
        write(d.path(), "a.bin", b"hello, changed");
        fs::remove_file(d.path().join("b.bin")).unwrap();
        let s = scan(d.path(), &IgnoreRules::default()).unwrap();
        let third = hash_files(&s.files, &mut cache, long_ago, |_, _| {}).unwrap();
        assert_eq!(third.len(), 1);
        assert_eq!(
            third[0].hash,
            blake3::hash(b"hello, changed").to_hex().to_string()
        );
        assert_eq!(cache.files.keys().collect::<Vec<_>>(), vec!["a.bin"]);
    }

    #[test]
    fn recently_modified_files_are_not_trusted_to_the_cache() {
        let d = tempfile::tempdir().unwrap();
        write(d.path(), "fresh.bin", b"just written");
        let s = scan(d.path(), &IgnoreRules::default()).unwrap();
        let mut cache = Cache::default();
        // The scan "started" right now, so the file's mtime is inside the racy window.
        hash_files(&s.files, &mut cache, SystemTime::now(), |_, _| {}).unwrap();
        assert!(cache.files.is_empty(), "too fresh to cache");
    }

    #[test]
    fn cache_survives_a_round_trip_and_garbage_is_ignored() {
        let dir = tempfile::tempdir().unwrap();
        let mut c = Cache::default();
        c.files.insert(
            "a".into(),
            CacheEntry {
                size: 1,
                mtime_ns: 2,
                hash: "h".into(),
            },
        );
        save_cache(dir.path(), "abc", &c).unwrap();
        assert_eq!(load_cache(dir.path(), "abc").files, c.files);
        fs::write(dir.path().join("cache-bad.json"), "{not json").unwrap();
        assert!(load_cache(dir.path(), "bad").files.is_empty());
        assert!(load_cache(dir.path(), "missing").files.is_empty());
    }
}
