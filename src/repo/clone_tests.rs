//! Stores whose big files are copy-on-write clones (docs/spec.md §5, "File objects"). Where the
//! test machine's temp folder cannot clone, each test checks only that nothing changes.

use super::testkit::{by, repo};
use super::{gc_execute, gc_plan, verify, Repo, MAIN_LINE};
use crate::ingest::{ingest_dir_reusing, IgnoreRules, Reuse};
use crate::model::Hash;
use crate::store::Located;
use std::collections::HashSet;
use std::fs;
use std::path::Path;
use std::time::Duration;

fn noise(len: usize, seed: u64) -> Vec<u8> {
    let mut x = seed | 1;
    (0..len)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x.to_le_bytes()[0]
        })
        .collect()
}

/// A session folder: two big takes and a small project file.
fn session(dir: &Path) {
    fs::create_dir_all(dir.join("Samples")).unwrap();
    fs::write(dir.join("Samples/take 1.wav"), noise(6 << 20, 1)).unwrap();
    fs::write(dir.join("Samples/take 2.wav"), noise(5 << 20, 2)).unwrap();
    fs::write(dir.join("song.als"), b"<Ableton/>").unwrap();
}

fn snapshot(r: &mut Repo, pid: crate::repo::ProjectId, dir: &Path) -> (Hash, usize) {
    let out = ingest_dir_reusing(
        r.blobs(),
        dir,
        &IgnoreRules::default(),
        &[],
        &Reuse::nothing(),
    )
    .unwrap();
    let id = r
        .commit(pid, MAIN_LINE, &out.manifest, by("t", "v"))
        .unwrap();
    (id, out.cloned)
}

fn file_objects(root: &Path) -> usize {
    crate::store::LooseFileStore::new(root.join("objects"), root.join("tmp"))
        .unwrap()
        .file_objects()
        .unwrap()
        .len()
}

#[test]
fn a_cloned_snapshot_is_the_same_version_as_a_copied_one() {
    let (d, mut cloning) = repo();
    let folder = d.path().join("session");
    session(&folder);
    let pid = cloning.create_project("song").unwrap();
    let (a, cloned) = snapshot(&mut cloning, pid, &folder);

    let d2 = tempfile::TempDir::new().unwrap();
    let mut dd = super::DataDir::init(&d2.path().join("store")).unwrap();
    dd.config.clone_files = false;
    let mut copying = Repo::open(&dd).unwrap();
    let pid2 = copying.create_project("song").unwrap();
    let (b, none) = snapshot(&mut copying, pid2, &folder);

    assert_eq!(none, 0);
    assert_eq!(
        cloning.snapshot(&a).unwrap().snapshot.manifest_id,
        copying.snapshot(&b).unwrap().snapshot.manifest_id,
        "how the bytes are kept never changes a version's identity"
    );
    if cfg!(target_os = "macos") {
        assert_eq!(cloned, 2, "both takes, not the small project file");
    }
    assert_eq!(file_objects(&d.path().join("store")), cloned);
    assert!(verify(&cloning, None).unwrap().is_ok());
}

#[test]
fn gc_and_project_deletion_free_a_clone_only_when_nothing_reaches_it() {
    let (d, mut r) = repo();
    let folder = d.path().join("session");
    session(&folder);
    let pid = r.create_project("song").unwrap();
    let (_, cloned) = snapshot(&mut r, pid, &folder);
    if cloned == 0 {
        return;
    }
    // A second version without take 2: its clone is still reached by the first version.
    fs::remove_file(folder.join("Samples/take 2.wav")).unwrap();
    snapshot(&mut r, pid, &folder);
    let plan = gc_plan(&r, Duration::ZERO).unwrap();
    assert_empty!(plan.garbage);
    gc_execute(&r, &plan).unwrap();
    assert_eq!(file_objects(&d.path().join("store")), 2);

    r.delete_project_and_reclaim(
        crate::repo::Confirmed::for_test(pid),
        &HashSet::new(),
        Duration::ZERO,
    )
    .unwrap();
    assert_eq!(
        file_objects(&d.path().join("store")),
        0,
        "nothing points into either clone now"
    );
    assert_empty!(r.blobs().list().unwrap());
}

#[test]
fn a_clone_from_an_unfinished_snapshot_survives_gc_within_the_grace_period() {
    let (d, mut r) = repo();
    let pid = r.create_project("other").unwrap();
    super::testkit::commit_files(&mut r, pid, MAIN_LINE, &[("notes.txt", b"hi")]);
    let folder = d.path().join("session");
    session(&folder);
    let out = ingest_dir_reusing(
        r.blobs(),
        &folder,
        &IgnoreRules::default(),
        &[],
        &Reuse::nothing(),
    )
    .unwrap();
    if out.cloned == 0 {
        return;
    }
    let plan = gc_plan(&r, Duration::from_secs(3600)).unwrap();
    gc_execute(&r, &plan).unwrap();
    assert_eq!(file_objects(&d.path().join("store")), 2);
    let plan = gc_plan(&r, Duration::ZERO).unwrap();
    gc_execute(&r, &plan).unwrap();
    assert_eq!(file_objects(&d.path().join("store")), 0);
}

#[test]
fn verify_finds_a_damaged_clone_and_quarantine_moves_it_aside_without_deleting() {
    let (d, mut r) = repo();
    let folder = d.path().join("session");
    session(&folder);
    let pid = r.create_project("song").unwrap();
    let (_, cloned) = snapshot(&mut r, pid, &folder);
    if cloned == 0 {
        return;
    }
    let root = d.path().join("store");
    let files = root.join("files");
    let shard = fs::read_dir(&files)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let victim = fs::read_dir(&shard)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&victim, fs::Permissions::from_mode(0o644)).unwrap();
    }
    let mut bytes = fs::read(&victim).unwrap();
    bytes[100] ^= 0xff;
    fs::write(&victim, &bytes).unwrap();

    let report = verify(&r, None).unwrap();
    let damaged = report.damaged();
    assert_eq!(damaged.len(), 1, "one chunk of the take: {report:?}");
    let dd = super::DataDir::open(&root).unwrap();
    assert_eq!(super::verify::quarantine(&dd, &damaged).unwrap(), damaged);
    assert!(!victim.exists());
    let aside: Vec<String> = fs::read_dir(root.join(super::verify::QUARANTINE))
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    assert!(aside.iter().any(|n| n.ends_with(".file")), "{aside:?}");
    assert!(aside.iter().any(|n| n.ends_with(".extent")), "{aside:?}");
    // Re-snapshotting the folder stores the take again (as a new clone).
    snapshot(&mut r, pid, &folder);
}

#[test]
fn a_checkout_of_a_cloned_version_is_cloned_back_and_editing_it_changes_nothing_stored() {
    let (d, mut r) = repo();
    let folder = d.path().join("session");
    session(&folder);
    let pid = r.create_project("song").unwrap();
    let (snap, cloned) = snapshot(&mut r, pid, &folder);
    let out = d.path().join("restored");
    let report = super::checkout(&r, &snap, &out).unwrap();
    assert_eq!(report.files, 3);
    assert_eq!(
        report.cloned, cloned,
        "each stored clone comes back as a clone"
    );
    let take = out.join("Samples/take 1.wav");
    assert_eq!(fs::read(&take).unwrap(), noise(6 << 20, 1));
    // An ordinary, writable file, whatever the store's clone is.
    fs::write(&take, b"overwritten in the restored folder").unwrap();
    assert!(verify(&r, None).unwrap().is_ok());
    let again = d.path().join("again");
    super::checkout(&r, &snap, &again).unwrap();
    assert_eq!(
        fs::read(again.join("Samples/take 1.wav")).unwrap(),
        noise(6 << 20, 1)
    );
}

#[test]
fn share_space_turns_separate_copies_into_clones_only_after_a_dry_run_and_only_for_stored_content()
{
    let d = tempfile::TempDir::new().unwrap();
    let root = d.path().join("store");
    let mut copies = super::DataDir::init(&root).unwrap();
    copies.config.clone_files = false;
    let mut r = Repo::open(&copies).unwrap();
    let folder = d.path().join("session");
    session(&folder);
    let pid = r.create_project("song").unwrap();
    let (snap, none) = snapshot(&mut r, pid, &folder);
    assert_eq!(none, 0);
    // A take changed since that snapshot: not what the store keeps.
    fs::write(folder.join("Samples/take 2.wav"), noise(5 << 20, 99)).unwrap();
    let loose_before = r.blobs().list().unwrap();

    let dd = super::DataDir::open(&root).unwrap();
    let dry = super::share_space(&dd, &r, &folder, false).unwrap();
    assert_eq!((dry.matched, dry.not_stored), (1, 1));
    assert!(dry.chunks > 0 && dry.bytes >= 6 << 20);
    assert_eq!(
        r.blobs().list().unwrap(),
        loose_before,
        "a dry run changes nothing"
    );
    assert_eq!(file_objects(&root), 0);

    let done = super::share_space(&dd, &r, &folder, true).unwrap();
    if done.cannot_clone > 0 {
        return; // this temp folder cannot clone: nothing was changed
    }
    assert_eq!((done.chunks, done.bytes), (dry.chunks, dry.bytes));
    assert_eq!(file_objects(&root), 1);
    assert_eq!(
        r.blobs().list().unwrap(),
        loose_before,
        "every chunk is still held, now partly as pointers"
    );
    let loose_now = fs::read_dir(root.join("objects"))
        .unwrap()
        .flat_map(|s| fs::read_dir(s.unwrap().path()).unwrap())
        .count();
    assert_eq!(loose_now, loose_before.len() - done.chunks);
    assert!(verify(&r, None).unwrap().is_ok());

    // The folder's file is edited in place; the version stays as it was.
    fs::write(folder.join("Samples/take 1.wav"), b"new take").unwrap();
    let out = d.path().join("restored");
    super::checkout(&r, &snap, &out).unwrap();
    assert_eq!(
        fs::read(out.join("Samples/take 1.wav")).unwrap(),
        noise(6 << 20, 1)
    );
    let plan = gc_plan(&r, Duration::ZERO).unwrap();
    assert_empty!(plan.garbage);
    gc_execute(&r, &plan).unwrap();
    assert!(verify(&r, None).unwrap().is_ok());

    // Nothing left to do the second time.
    let again = super::share_space(&dd, &r, &folder, true).unwrap();
    assert_eq!(again.chunks, 0);
}

/// Damage to a clone, or to a pointer into one, is reported like any other and the rest of the
/// store is still checked; `quarantine` moves it aside so the content can be stored again.
#[test]
fn verify_reports_a_cut_off_clone_and_a_garbage_pointer_and_carries_on() {
    let (d, mut r) = repo();
    let folder = d.path().join("session");
    session(&folder);
    let pid = r.create_project("album").unwrap();
    let (_, cloned) = snapshot(&mut r, pid, &folder);
    if cloned == 0 {
        return;
    }
    let root = d.path().join("store");
    let store = crate::store::LooseFileStore::new(root.join("objects"), root.join("tmp")).unwrap();
    let extents: Vec<Hash> = r
        .blobs()
        .list()
        .unwrap()
        .into_iter()
        .filter(|id| matches!(store.locate(id), Ok(Some(Located::Extent { .. }))))
        .collect();
    let at = |id: &Hash| match store.locate(id).unwrap() {
        Some(Located::Extent { pointer, file, .. }) => (pointer, file),
        _ => panic!("not an extent"),
    };
    let garbled = extents[0];
    let (pointer, garbled_file) = at(&garbled);
    let cut = extents
        .iter()
        .map(|id| at(id).1)
        .find(|f| *f != garbled_file)
        .unwrap();
    fs::write(&pointer, b"not a pointer").unwrap();
    let mut perms = fs::metadata(&cut).unwrap().permissions();
    #[allow(clippy::permissions_set_readonly_false)]
    perms.set_readonly(false);
    fs::set_permissions(&cut, perms).unwrap();
    fs::OpenOptions::new()
        .write(true)
        .open(&cut)
        .unwrap()
        .set_len(100)
        .unwrap();

    let report = verify(&r, None).unwrap();
    let damaged = report.damaged();
    assert!(damaged.contains(&garbled), "{:?}", report.issues);
    assert!(damaged.len() > 1, "the cut-off clone too");
    assert!(r.blobs().list_sized().is_ok(), "the store can be measured");

    let dd = crate::repo::DataDir::open(&root).unwrap();
    let moved = crate::repo::quarantine(&dd, &damaged).unwrap();
    assert_eq!(moved.len(), damaged.len());
    snapshot_again(&r, &folder);
    assert!(verify(&r, None).unwrap().is_ok(), "stored again");
}

fn snapshot_again(r: &Repo, dir: &Path) {
    ingest_dir_reusing(
        r.blobs(),
        dir,
        &IgnoreRules::default(),
        &[],
        &Reuse::nothing(),
    )
    .unwrap();
}
