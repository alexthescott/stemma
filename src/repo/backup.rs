//! `stemma backup`: a verified, incremental copy of the store, safe while serving. The database is
//! snapshotted (`VACUUM INTO`) before objects are listed and installed last; nothing is placed
//! until fsynced. Why: docs/decisions/2026-11-30-repo-live-backup.md.

use crate::db::QueryAll;
use crate::model::{Hash, Hasher};
use crate::repo::{DataDir, RepoError};
use crate::store::{BlobStore, LooseFileStore, StoreError};
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Marks a folder this command made, so it never writes into or deletes from any other.
pub const MARKER: &str = "BACKUP";

#[derive(Clone, Debug, Default)]
pub struct BackupOptions {
    /// Also remove backup objects the store no longer has. Off by default: a backup only grows.
    pub mirror: bool,
    /// Re-read objects already in the backup and recopy any that fail their hash.
    pub deep: bool,
    /// Write into a backup of a different store (its node id differs), replacing it.
    pub other_store: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BackupReport {
    pub copied: usize,
    pub copied_bytes: u64,
    pub already_there: usize,
    pub removed: usize,
    /// Source objects that failed their hash (not copied); any entry means the store is damaged.
    pub corrupt: Vec<Hash>,
    /// Mirror mode: objects history needs that the store lacks. Any entry means nothing was removed
    /// and the previous database stays.
    pub missing: Vec<Hash>,
}

impl BackupReport {
    pub fn is_ok(&self) -> bool {
        self.corrupt.is_empty() && self.missing.is_empty()
    }
}

/// Reported at most about once a second.
#[derive(Clone, Copy, Debug)]
pub struct Progress {
    pub done: usize,
    pub total: usize,
    pub copied_bytes: u64,
}

fn io_err(e: io::Error) -> RepoError {
    RepoError::Store(e.into())
}

fn invalid(m: impl Into<String>) -> RepoError {
    RepoError::Invalid(m.into())
}

/// The real path of `p`, even if it does not exist yet (its nearest existing parent is used).
fn resolve(p: &Path) -> io::Result<PathBuf> {
    let mut tail = Vec::new();
    let mut cur = p.to_owned();
    loop {
        match crate::platform::canonicalize(&cur) {
            Ok(mut real) => {
                real.extend(tail.iter().rev());
                return Ok(real);
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                let name = cur.file_name().ok_or(e)?.to_owned();
                tail.push(name);
                cur = cur.parent().map(Path::to_owned).unwrap_or_default();
                if cur.as_os_str().is_empty() {
                    cur = PathBuf::from(".");
                }
            }
            Err(e) => return Err(e),
        }
    }
}

use crate::platform::sync_dir as fsync_dir;

/// Copies `from` to `to` through a temp file in `tmp`: fsynced, then renamed into place.
/// Returns the byte count, or `None` (and places nothing) when `expect` is given and the bytes
/// read do not hash to it.
fn copy_atomic(
    from: &Path,
    to: &Path,
    tmp: &Path,
    expect: Option<&Hash>,
) -> io::Result<Option<u64>> {
    let mut src = File::open(from)?;
    let staged = tmp.join(format!(
        "backup-{}-{}.part",
        std::process::id(),
        to.file_name().and_then(|n| n.to_str()).unwrap_or("x")
    ));
    // Owner-only: this copies node.key and, via the objects, every stored file.
    let mut out = {
        let mut o = fs::OpenOptions::new();
        o.write(true).create(true).truncate(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
        o.open(&staged)?
    };
    let mut hasher = Hasher::new();
    let mut buf = vec![0u8; 1 << 20];
    let mut total = 0u64;
    loop {
        let n = src.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        out.write_all(&buf[..n])?;
        total += n as u64;
    }
    if expect.is_some_and(|e| *e != hasher.finalize()) {
        drop(out);
        let _ = fs::remove_file(&staged);
        return Ok(None);
    }
    out.sync_all()?;
    drop(out);
    if let Some(dir) = to.parent() {
        fs::create_dir_all(dir)?;
    }
    // Rename replaces on Windows too (MoveFileEx REPLACE_EXISTING); retry if a scanner holds the
    // file.
    crate::platform::retry_in_use(|| fs::rename(&staged, to))?;
    if let Some(dir) = to.parent() {
        fsync_dir(dir);
    }
    Ok(Some(total))
}

fn file_matches(path: &Path, id: &Hash) -> bool {
    let Ok(mut f) = File::open(path) else {
        return false;
    };
    let mut h = Hasher::new();
    io::copy(&mut f, &mut h).is_ok() && h.finalize() == *id
}

pub fn backup(
    src: &DataDir,
    dest: &Path,
    opts: &BackupOptions,
    progress: &mut dyn FnMut(Progress),
) -> Result<BackupReport, RepoError> {
    let dest_real = prepare_destination(src, dest, opts.other_store)?;
    let tmp = dest_real.join("tmp");

    // The database snapshot is taken before the objects are listed (see the module docs).
    let new_db = snapshot_database(src, &tmp)?;
    copy_top_level_files(src, &dest_real, &tmp)?;

    let from = LooseFileStore::new(src.objects_dir(), src.tmp_dir()).map_err(io_err)?;
    let to = LooseFileStore::new(dest_real.join("objects"), &tmp).map_err(io_err)?;
    let ids = from.list()?;
    let copier = ObjectCopy {
        from: &from,
        to: &to,
        tmp: &tmp,
        deep: opts.deep,
    };
    let mut report = copier.copy_all(&ids, progress)?;

    // A damaged source would make an unfaithful copy: keep the previous database.
    if !report.is_ok() {
        let _ = fs::remove_file(&new_db);
        return Ok(report);
    }

    // A store that lost files (or the wrong store) is not a backup to report as done, and pruning
    // against it would take the backup's good copies with it.
    report.missing = missing_from_source(&new_db, &to, &ids)?;
    if !report.missing.is_empty() {
        let _ = fs::remove_file(&new_db);
        return Ok(report);
    }
    install_database(&new_db, &dest_real)?;
    if opts.mirror {
        report.removed = prune_removed(&to, &ids)?;
    }
    Ok(report)
}

/// Objects `db` refers to (versions, file lists, chunks) that are not in `listed`. File lists are
/// read from the backup, which holds every listed object by now.
fn missing_from_source(
    db: &Path,
    backup: &LooseFileStore,
    listed: &[Hash],
) -> Result<Vec<Hash>, RepoError> {
    let have: HashSet<Hash> = listed.iter().copied().collect();
    let conn =
        rusqlite::Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let rows: Vec<(String, String)> = conn.query_all(
        "SELECT id, manifest_id FROM snapshots ORDER BY id",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let parse = |s: &str| {
        s.parse::<Hash>()
            .map_err(|_| invalid(format!("the database names a bad object id {s}")))
    };
    let mut missing = std::collections::BTreeSet::new();
    for (sid, mid) in rows {
        let (sid, mid) = (parse(&sid)?, parse(&mid)?);
        if !have.contains(&sid) {
            missing.insert(sid);
        }
        if !have.contains(&mid) {
            missing.insert(mid);
            continue;
        }
        let manifest = crate::model::Manifest::decode(&backup.get(&mid)?)?;
        for e in manifest.entries() {
            missing.extend(e.chunks.iter().filter(|c| !have.contains(c)));
        }
    }
    Ok(missing.into_iter().collect())
}

/// Checks `dest` is safe to back up to, lays out its folders and returns its real path.
/// The node id a backup's marker names, if it names one (older backups don't).
fn marker_node(dest_real: &Path) -> Option<String> {
    fs::read_to_string(dest_real.join(MARKER))
        .ok()?
        .lines()
        .find_map(|l| l.strip_prefix("node ").map(str::to_owned))
}

/// Turns a finished copy into a store of its own (it stops being a backup). For `move-store`
/// and `restore-store`; refuses anything that is not a whole store.
pub fn promote(dir: &Path) -> Result<(), RepoError> {
    DataDir::open(dir).map_err(|e| invalid(e.to_string()))?;
    if crate::identity::stored_node_id(dir).is_none() {
        return Err(invalid(format!(
            "{} has no node key files, so it would be a new node; not using it",
            dir.display()
        )));
    }
    match fs::remove_file(dir.join(MARKER)) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(io_err(e)),
    }
}

fn prepare_destination(
    src: &DataDir,
    dest: &Path,
    other_store: bool,
) -> Result<PathBuf, RepoError> {
    let src_real = crate::platform::canonicalize(src.root()).map_err(io_err)?;
    let dest_real = resolve(dest).map_err(io_err)?;
    if crate::platform::path_within(&dest_real, &src_real)
        || crate::platform::path_within(&src_real, &dest_real)
    {
        return Err(invalid(format!(
            "the backup folder {} and the store {} must be separate folders (neither inside the other)",
            dest.display(),
            src.root().display()
        )));
    }
    require_empty_or_backup(dest, &dest_real)?;
    let id = crate::identity::stored_node_id(src.root());
    if let (Some(theirs), Some(mine)) = (marker_node(&dest_real), id.as_deref()) {
        if theirs != mine && !other_store {
            return Err(invalid(format!(
                "{} is a backup of another store (node {}), not of this one; choose another \
                 folder, or pass --other-store to replace it with this store",
                dest.display(),
                crate::platform::short12(&theirs)
            )));
        }
    }
    for sub in ["objects", "tmp"] {
        fs::create_dir_all(dest_real.join(sub)).map_err(io_err)?;
    }
    crate::platform::set_mode(&dest_real, 0o700).map_err(io_err)?;
    let mut marker =
        "This folder is a Stemma backup. `stemma verify --data-dir <this folder>` checks it.\n"
            .to_owned();
    if let Some(id) = id {
        marker.push_str(&format!("node {id}\n"));
    }
    fs::write(dest_real.join(MARKER), marker).map_err(io_err)?;
    Ok(dest_real)
}

/// Only ever write into a folder that is empty or already one of our backups.
fn require_empty_or_backup(dest: &Path, dest_real: &Path) -> Result<(), RepoError> {
    match fs::read_dir(dest_real) {
        Ok(mut entries) => {
            if entries.next().is_some() && !dest_real.join(MARKER).is_file() {
                return Err(invalid(format!(
                    "{} is not empty and is not a Stemma backup; choose an empty folder",
                    dest.display()
                )));
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            // A missing backup folder is created, but its parent must exist: an unplugged drive
            // must not make us create /Volumes/<Drive>/... on the boot disk.
            if !dest_real.parent().is_some_and(Path::is_dir) {
                return Err(invalid(format!(
                    "{}'s parent folder does not exist (is the backup drive mounted?)",
                    dest.display()
                )));
            }
        }
        Err(e) => return Err(io_err(e)),
    }
    Ok(())
}

/// A consistent, fsynced snapshot of the database in `tmp`. Returns its path.
fn snapshot_database(src: &DataDir, tmp: &Path) -> Result<PathBuf, RepoError> {
    let new_db = tmp.join("meta.db.new");
    let _ = fs::remove_file(&new_db);
    {
        let conn = crate::db::open(&src.db_path())?;
        conn.execute("VACUUM INTO ?1", [new_db.to_string_lossy().as_ref()])?;
    }
    crate::platform::set_mode(&new_db, 0o600).map_err(io_err)?;
    // Opened for writing: Windows refuses to flush a file opened read-only.
    fs::OpenOptions::new()
        .write(true)
        .open(&new_db)
        .and_then(|f| f.sync_all())
        .map_err(io_err)?;
    Ok(new_db)
}

/// Loose top-level files: config.toml, node.key, and anything a later version adds.
fn copy_top_level_files(src: &DataDir, dest_real: &Path, tmp: &Path) -> Result<(), RepoError> {
    for entry in fs::read_dir(src.root()).map_err(io_err)? {
        let entry = entry.map_err(io_err)?;
        let name = entry.file_name();
        let n = name.to_string_lossy();
        let skip = n == "LOCK"
            || n == MARKER
            || n.starts_with("meta.db")
            || n.starts_with('.')
            || !entry.file_type().map_err(io_err)?.is_file();
        if !skip {
            copy_atomic(&entry.path(), &dest_real.join(&name), tmp, None).map_err(io_err)?;
        }
    }
    Ok(())
}

/// Copies objects from one store to another, staging each through `tmp`. `deep` re-hashes a
/// copy already there instead of trusting its size.
struct ObjectCopy<'a> {
    from: &'a LooseFileStore,
    to: &'a LooseFileStore,
    tmp: &'a Path,
    deep: bool,
}

impl ObjectCopy<'_> {
    fn copy_all(
        &self,
        ids: &[Hash],
        progress: &mut dyn FnMut(Progress),
    ) -> Result<BackupReport, RepoError> {
        let mut report = BackupReport::default();
        let mut last = Instant::now();
        for (i, id) in ids.iter().enumerate() {
            self.copy_one(id, &mut report)?;
            if last.elapsed() >= Duration::from_secs(1) {
                last = Instant::now();
                progress(Progress {
                    done: i + 1,
                    total: ids.len(),
                    copied_bytes: report.copied_bytes,
                });
            }
        }
        progress(Progress {
            done: ids.len(),
            total: ids.len(),
            copied_bytes: report.copied_bytes,
        });
        Ok(report)
    }

    fn copy_one(&self, id: &Hash, report: &mut BackupReport) -> Result<(), RepoError> {
        let from_path = self.from.path_for(id);
        let to_path = self.to.path_for(id);
        let want = match fs::metadata(&from_path) {
            Ok(m) => m.len(),
            // A range of a clone: the backup gets it as an ordinary chunk, a real second copy.
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return self.copy_extent(id, &to_path, report);
            }
            Err(e) => return Err(io_err(e)),
        };
        let have = fs::metadata(&to_path).map(|m| m.len()).ok();
        if have == Some(want) && (!self.deep || file_matches(&to_path, id)) {
            report.already_there += 1;
            return Ok(());
        }
        match copy_atomic(&from_path, &to_path, self.tmp, Some(id)) {
            Ok(Some(n)) => {
                report.copied += 1;
                report.copied_bytes += n;
            }
            Ok(None) => report.corrupt.push(*id),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(io_err(e)),
        }
        Ok(())
    }
}

impl ObjectCopy<'_> {
    /// One chunk held as an extent (at most `MAX_CHUNK` bytes, so read whole).
    fn copy_extent(
        &self,
        id: &Hash,
        to_path: &Path,
        report: &mut BackupReport,
    ) -> Result<(), RepoError> {
        let want = match self.from.stat(id) {
            Ok(st) => st.size,
            // Removed since we listed (a permanent delete): nothing to back up.
            Err(StoreError::Missing(_)) => return Ok(()),
            Err(e) => return Err(e.into()),
        };
        let have = fs::metadata(to_path).map(|m| m.len()).ok();
        if have == Some(want) && (!self.deep || file_matches(to_path, id)) {
            report.already_there += 1;
            return Ok(());
        }
        let bytes = match self.from.get(id) {
            Ok(b) => b,
            Err(StoreError::Missing(_)) => return Ok(()),
            Err(StoreError::Corrupt(_)) => {
                report.corrupt.push(*id);
                return Ok(());
            }
            Err(e) => return Err(e.into()),
        };
        if Hash::of(&bytes) != *id {
            report.corrupt.push(*id);
            return Ok(());
        }
        if have.is_some() {
            // Same size, wrong bytes: an object is never rewritten in place, so move it aside.
            fs::remove_file(to_path).map_err(io_err)?;
        }
        self.to.put(&bytes)?;
        report.copied += 1;
        report.copied_bytes += bytes.len() as u64;
        Ok(())
    }
}

/// The database goes in last, so an interrupted backup leaves the previous one intact.
fn install_database(new_db: &Path, dest_real: &Path) -> Result<(), RepoError> {
    let final_db = dest_real.join("meta.db");
    for ext in ["-wal", "-shm"] {
        let _ = fs::remove_file(dest_real.join(format!("meta.db{ext}")));
    }
    // Replaces the old database in one step on every OS (see copy_atomic).
    crate::platform::retry_in_use(|| fs::rename(new_db, &final_db)).map_err(|e| {
        if crate::platform::is_in_use(&e) {
            invalid(format!(
                "cannot replace {}: it is open in another program (a `stemma serve` or `verify` on \
                 the backup folder?). Stop that and run the backup again; everything else is copied.",
                final_db.display()
            ))
        } else {
            io_err(e)
        }
    })?;
    fsync_dir(dest_real);
    Ok(())
}

/// Mirror mode: drops the objects the store no longer has. Returns how many were removed.
fn prune_removed(to: &LooseFileStore, kept: &[Hash]) -> Result<usize, RepoError> {
    let keep: HashSet<Hash> = kept.iter().copied().collect();
    let mut removed = 0;
    for id in to.list()? {
        if !keep.contains(&id) && to.delete(&id)? {
            removed += 1;
        }
    }
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repo::testkit::by;
    use crate::repo::testkit::manifest;
    use crate::repo::{Repo, MAIN_LINE};
    use crate::store::ingest_reader;
    use tempfile::TempDir;

    fn store() -> (TempDir, DataDir, Repo) {
        let dir = TempDir::new().unwrap();
        let dd = DataDir::init(&dir.path().join("store")).unwrap();
        let repo = Repo::open(&dd).unwrap();
        (dir, dd, repo)
    }

    fn commit(repo: &mut Repo, pid: crate::repo::ProjectId, files: &[(&str, &[u8])], msg: &str) {
        let m = manifest(repo, files);
        repo.commit(pid, MAIN_LINE, &m, by("t", msg)).unwrap();
    }

    fn run(dd: &DataDir, dest: &Path, opts: &BackupOptions) -> Result<BackupReport, RepoError> {
        backup(dd, dest, opts, &mut |_| {})
    }

    fn object_store(root: &Path) -> LooseFileStore {
        LooseFileStore::new(root.join("objects"), root.join("tmp")).unwrap()
    }

    #[test]
    fn chunks_held_in_clones_are_backed_up_as_real_copies() {
        let (d, dd, mut repo) = store();
        let pid = repo.create_project("album").unwrap();
        let folder = d.path().join("session");
        fs::create_dir_all(&folder).unwrap();
        let take: Vec<u8> = (0..(6u32 << 20))
            .map(|i| (i.wrapping_mul(2_654_435_761) >> 13).to_le_bytes()[0])
            .collect();
        fs::write(folder.join("take.wav"), &take).unwrap();
        let out = crate::ingest::ingest_dir_reusing(
            repo.blobs(),
            &folder,
            &crate::ingest::IgnoreRules::default(),
            &[],
            &crate::ingest::Reuse::nothing(),
        )
        .unwrap();
        repo.commit(pid, MAIN_LINE, &out.manifest, by("t", "v1"))
            .unwrap();
        let dest = d.path().join("bk");
        let r = run(&dd, &dest, &BackupOptions::default()).unwrap();
        assert!(r.is_ok(), "{r:?}");
        let to = object_store(&dest);
        for id in repo.blobs().list().unwrap() {
            assert!(
                to.path_for(&id).is_file(),
                "every chunk is a loose copy in the backup"
            );
        }
        assert!(
            !dest.join("files").exists(),
            "nothing in the backup shares blocks"
        );
        let brepo = Repo::open(&DataDir::open(&dest).unwrap()).unwrap();
        assert!(crate::repo::verify(&brepo, None).unwrap().is_ok());
        drop(brepo);
        let again = run(&dd, &dest, &BackupOptions::default()).unwrap();
        assert_eq!(again.copied, 0, "incremental for clones too");
    }

    #[test]
    fn backup_is_a_working_store_and_incremental() {
        let (d, dd, mut repo) = store();
        let pid = repo.create_project("album").unwrap();
        commit(
            &mut repo,
            pid,
            &[("a.txt", b"one"), ("b.txt", b"two")],
            "v1",
        );
        let dest = d.path().join("bk");
        let r1 = run(&dd, &dest, &BackupOptions::default()).unwrap();
        assert!(r1.is_ok() && r1.copied > 0 && r1.already_there == 0);

        let brepo = Repo::open(&DataDir::open(&dest).unwrap()).unwrap();
        assert_eq!(brepo.projects().unwrap().len(), 1);
        assert!(crate::repo::verify(&brepo, None).unwrap().is_ok());
        for key in ["node.key", "node.pq.key"] {
            assert_eq!(
                fs::read(dest.join(key)).unwrap(),
                fs::read(dd.root().join(key)).unwrap(),
                "{key}"
            );
        }

        // Close the copy first: Windows cannot replace a database another process has open.
        drop(brepo);
        let r2 = run(&dd, &dest, &BackupOptions::default()).unwrap();
        assert_eq!((r2.copied, r2.copied_bytes), (0, 0));
        commit(
            &mut repo,
            pid,
            &[("a.txt", b"one"), ("c.txt", b"three")],
            "v2",
        );
        let r3 = run(&dd, &dest, &BackupOptions::default()).unwrap();
        assert!(r3.copied > 0 && r3.already_there > 0);
        let brepo = Repo::open(&DataDir::open(&dest).unwrap()).unwrap();
        let bpid = brepo.project_id("album").unwrap();
        assert_eq!(brepo.log(bpid, MAIN_LINE).unwrap().len(), 2);
        assert!(crate::repo::verify(&brepo, None).unwrap().is_ok());
    }

    #[test]
    fn refuses_unsafe_destinations() {
        let (d, dd, _repo) = store();
        assert!(run(&dd, &dd.root().join("bk"), &BackupOptions::default()).is_err());
        assert!(run(&dd, d.path(), &BackupOptions::default()).is_err());
        let other = d.path().join("docs");
        fs::create_dir(&other).unwrap();
        fs::write(other.join("thesis.txt"), "keep me").unwrap();
        let err = run(&dd, &other, &BackupOptions::default())
            .unwrap_err()
            .to_string();
        assert!(err.contains("not a Stemma backup"), "{err}");
        assert_eq!(
            fs::read_to_string(other.join("thesis.txt")).unwrap(),
            "keep me"
        );
        // A missing parent (an unplugged drive) is not created.
        let gone = d.path().join("Volumes/Drive/bk");
        let err = run(&dd, &gone, &BackupOptions::default())
            .unwrap_err()
            .to_string();
        assert!(err.contains("mounted"), "{err}");
        assert!(!d.path().join("Volumes").exists());
    }

    #[test]
    fn a_corrupt_source_chunk_is_reported_not_copied_and_the_old_database_stays() {
        let (d, dd, mut repo) = store();
        let pid = repo.create_project("album").unwrap();
        commit(&mut repo, pid, &[("a.txt", b"alpha")], "v1");
        let dest = d.path().join("bk");
        run(&dd, &dest, &BackupOptions::default()).unwrap();
        let good_db = fs::read(dest.join("meta.db")).unwrap();

        commit(&mut repo, pid, &[("b.txt", b"bravo bravo")], "v2");
        let victim = Hash::of(b"bravo bravo");
        fs::write(object_store(dd.root()).path_for(&victim), b"bravo brav0").unwrap();

        let r = run(&dd, &dest, &BackupOptions::default()).unwrap();
        assert_eq!(r.corrupt, vec![victim]);
        assert!(!r.is_ok());
        assert!(
            !object_store(&dest).has(&victim).unwrap(),
            "bad bytes are never placed"
        );
        assert_eq!(fs::read(dest.join("meta.db")).unwrap(), good_db);
    }

    #[test]
    fn deep_recopies_a_damaged_backup_object_and_shallow_does_not() {
        let (d, dd, mut repo) = store();
        let pid = repo.create_project("album").unwrap();
        commit(&mut repo, pid, &[("a.txt", b"alpha")], "v1");
        let dest = d.path().join("bk");
        run(&dd, &dest, &BackupOptions::default()).unwrap();
        let to = object_store(&dest);
        let id = Hash::of(b"alpha");
        fs::write(to.path_for(&id), b"alphX").unwrap(); // same size, wrong bytes

        run(&dd, &dest, &BackupOptions::default()).unwrap();
        assert_eq!(fs::read(to.path_for(&id)).unwrap(), b"alphX");
        let deep = BackupOptions {
            deep: true,
            ..Default::default()
        };
        let r = run(&dd, &dest, &deep).unwrap();
        assert_eq!(r.copied, 1);
        assert_eq!(fs::read(to.path_for(&id)).unwrap(), b"alpha");
    }

    #[test]
    fn mirror_removes_objects_the_store_dropped_but_plain_backup_keeps_them() {
        let (d, dd, mut repo) = store();
        let pid = repo.create_project("album").unwrap();
        commit(&mut repo, pid, &[("a.txt", b"alpha")], "v1");
        let dest = d.path().join("bk");

        // An object nothing refers to any more, as gc or purge would leave and then delete.
        let orphan = ingest_reader(repo.blobs(), &b"orphan"[..])
            .unwrap()
            .file_hash;
        run(&dd, &dest, &BackupOptions::default()).unwrap();
        let before = object_store(&dest).list().unwrap().len();
        assert!(repo.blobs().delete(&orphan).unwrap());
        run(&dd, &dest, &BackupOptions::default()).unwrap();
        assert_eq!(
            object_store(&dest).list().unwrap().len(),
            before,
            "plain backups only grow"
        );
        let mirror = BackupOptions {
            mirror: true,
            ..Default::default()
        };
        let r = run(&dd, &dest, &mirror).unwrap();
        assert_eq!(r.removed, 1);
        assert_eq!(object_store(&dest).list().unwrap().len(), before - 1);
    }

    #[test]
    fn mirror_from_a_store_that_lost_objects_removes_nothing_and_keeps_the_old_database() {
        let (d, dd, mut repo) = store();
        let pid = repo.create_project("album").unwrap();
        commit(&mut repo, pid, &[("a.txt", b"alpha")], "v1");
        let dest = d.path().join("bk");
        run(&dd, &dest, &BackupOptions::default()).unwrap();
        let good_db = fs::read(dest.join("meta.db")).unwrap();
        let before = object_store(&dest).list().unwrap();

        // The drive lost a file the history still needs (a crash, a disk repair).
        commit(
            &mut repo,
            pid,
            &[("a.txt", b"alpha"), ("b.txt", b"bravo")],
            "v2",
        );
        let lost = Hash::of(b"alpha");
        fs::remove_file(object_store(dd.root()).path_for(&lost)).unwrap();

        let mirror = BackupOptions {
            mirror: true,
            ..Default::default()
        };
        let r = run(&dd, &dest, &mirror).unwrap();
        assert_eq!(r.missing, vec![lost]);
        assert!(!r.is_ok());
        assert_eq!(r.removed, 0);
        for id in &before {
            assert!(object_store(&dest).has(id).unwrap(), "{id} was pruned");
        }
        assert_eq!(fs::read(dest.join("meta.db")).unwrap(), good_db);
    }

    #[test]
    fn a_plain_backup_of_a_store_that_lost_objects_is_not_reported_as_done() {
        let (d, dd, mut repo) = store();
        let pid = repo.create_project("album").unwrap();
        commit(&mut repo, pid, &[("a.txt", b"alpha")], "v1");
        let dest = d.path().join("bk");
        run(&dd, &dest, &BackupOptions::default()).unwrap();
        let good_db = fs::read(dest.join("meta.db")).unwrap();

        commit(&mut repo, pid, &[("b.txt", b"bravo")], "v2");
        let lost = Hash::of(b"bravo");
        fs::remove_file(object_store(dd.root()).path_for(&lost)).unwrap();

        let r = run(&dd, &dest, &BackupOptions::default()).unwrap();
        assert_eq!(r.missing, vec![lost]);
        assert!(!r.is_ok());
        assert_eq!(fs::read(dest.join("meta.db")).unwrap(), good_db);
    }
}
