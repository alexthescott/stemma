use super::*;
use crate::ingest::IgnoreRules;
use crate::model::ManifestEntry;
use crate::store::ingest_reader;
use tempfile::TempDir;

fn repo() -> (TempDir, Repo) {
    let dir = TempDir::new().unwrap();
    let dd = DataDir::init(&dir.path().join("store")).unwrap();
    let repo = Repo::open(&dd).unwrap().with_clock(|| 1_700_000_000);
    (dir, repo)
}

/// Builds a manifest from in-memory files, storing their chunks.
fn manifest(repo: &Repo, files: &[(&str, &[u8])]) -> Manifest {
    let entries = files
        .iter()
        .map(|(path, data)| {
            let rec = ingest_reader(repo.blobs(), *data).unwrap();
            ManifestEntry {
                path: (*path).into(),
                size: rec.size,
                executable: false,
                file_hash: rec.file_hash,
                chunks: rec.chunks,
            }
        })
        .collect();
    Manifest::new(entries).unwrap()
}

fn object_count(repo: &Repo) -> usize {
    repo.blobs().list().unwrap().len()
}

#[test]
fn project_starts_with_empty_main_line() {
    let (_d, mut r) = repo();
    let p = r.create_project("album").unwrap();
    assert_eq!(r.line_head(p, MAIN_LINE).unwrap(), None);
    assert!(r.log(p, MAIN_LINE).unwrap().is_empty());
    assert!(matches!(
        r.create_project("album"),
        Err(RepoError::AlreadyExists(_))
    ));
    assert_eq!(r.project_id("album").unwrap(), p);
}

#[test]
fn commit_advances_head_and_links_parent() {
    let (_d, mut r) = repo();
    let p = r.create_project("album").unwrap();
    let m1 = manifest(&r, &[("a.txt", b"one")]);
    let s1 = r.commit(p, MAIN_LINE, &m1, "Alex", "first").unwrap();
    let m2 = manifest(&r, &[("a.txt", b"two")]);
    let s2 = r.commit(p, MAIN_LINE, &m2, "Alex", "second").unwrap();

    assert_eq!(r.line_head(p, MAIN_LINE).unwrap(), Some(s2));
    let info = r.snapshot(&s2).unwrap();
    assert_eq!(info.snapshot.parents, vec![s1]);
    assert!(r.snapshot(&s1).unwrap().snapshot.parents.is_empty());

    let log = r.log(p, MAIN_LINE).unwrap();
    assert_eq!(log.len(), 2);
    assert_eq!(r.manifest_of(&s1).unwrap(), m1);

    // The snapshot object on disk decodes to the same thing the index reports.
    let on_disk = Snapshot::decode(&r.blobs().get(&s2).unwrap()).unwrap();
    assert_eq!(on_disk, info.snapshot);
    assert_eq!(on_disk.id(), s2);
}

/// Acceptance test 2: same input yields identical manifest and snapshot ids.
#[test]
fn same_input_gives_identical_ids() {
    let (_d, mut r) = repo();
    let files: &[(&str, &[u8])] = &[("song/mix.wav", b"wavdata"), ("notes.txt", b"hi")];
    let a = r.create_project("a").unwrap();
    let b = r.create_project("b").unwrap();
    let ma = manifest(&r, files);
    let mb = manifest(&r, files);
    assert_eq!(ma.id(), mb.id());
    let sa = r.commit(a, MAIN_LINE, &ma, "Alex", "v1").unwrap();
    let sb = r.commit(b, MAIN_LINE, &mb, "Alex", "v1").unwrap();
    assert_eq!(sa, sb);
}

/// Acceptance test 4: forking a project adds zero objects.
#[test]
fn fork_project_copies_nothing() {
    let (_d, mut r) = repo();
    let p = r.create_project("album").unwrap();
    let big = vec![7u8; 3 * 1024 * 1024];
    let m = manifest(&r, &[("big.bin", &big), ("small.txt", b"x")]);
    let s = r.commit(p, MAIN_LINE, &m, "Alex", "v1").unwrap();

    let before = r.blobs().list().unwrap();
    let forked = r.fork_project(p, &s.to_hex(), "album-remix").unwrap();
    assert_eq!(r.blobs().list().unwrap(), before);

    assert_eq!(r.line_head(forked, MAIN_LINE).unwrap(), Some(s));
    assert_eq!(r.project_lineage(forked).unwrap(), Some((p, s)));
    assert_eq!(r.project_lineage(p).unwrap(), None);
    assert_eq!(r.manifest_of(&s).unwrap(), m);
}

#[test]
fn diverging_forks_are_separate_heads() {
    let (_d, mut r) = repo();
    let p = r.create_project("album").unwrap();
    let s1 = r
        .commit(p, MAIN_LINE, &manifest(&r, &[("a", b"1")]), "A", "v1")
        .unwrap();
    r.fork_line(p, MAIN_LINE, "remix").unwrap();
    let s2 = r
        .commit(p, MAIN_LINE, &manifest(&r, &[("a", b"2")]), "A", "main v2")
        .unwrap();
    let s3 = r
        .commit(p, "remix", &manifest(&r, &[("a", b"3")]), "A", "remix v2")
        .unwrap();

    assert_ne!(s2, s3);
    assert_eq!(r.line_head(p, MAIN_LINE).unwrap(), Some(s2));
    assert_eq!(r.line_head(p, "remix").unwrap(), Some(s3));
    assert_eq!(r.snapshot(&s3).unwrap().snapshot.parents, vec![s1]);
    assert!(matches!(
        r.fork_line(p, "main", "remix"),
        Err(RepoError::AlreadyExists(_))
    ));
}

#[test]
fn resolve_by_line_full_id_and_prefix() {
    let (_d, mut r) = repo();
    let p = r.create_project("album").unwrap();
    let s = r
        .commit(p, MAIN_LINE, &manifest(&r, &[("a", b"1")]), "A", "v1")
        .unwrap();
    assert_eq!(r.resolve(p, "main").unwrap(), s);
    assert_eq!(r.resolve(p, &s.to_hex()).unwrap(), s);
    assert_eq!(r.resolve(p, &s.to_hex()[..10]).unwrap(), s);
    assert!(matches!(
        r.resolve(p, "nonsense"),
        Err(RepoError::NotFound(_))
    ));
    assert!(matches!(
        r.resolve(p, "ffffffff"),
        Err(RepoError::NotFound(_))
    ));
    assert!(matches!(
        r.resolve(p, &s.to_hex()[..3]),
        Err(RepoError::NotFound(_))
    ));
}

#[test]
fn rejects_ambiguous_or_bad_names() {
    let (_d, mut r) = repo();
    assert!(matches!(r.create_project(""), Err(RepoError::Invalid(_))));
    assert!(matches!(
        r.create_project(" pad"),
        Err(RepoError::Invalid(_))
    ));
    assert!(matches!(
        r.create_project("deadbeef"),
        Err(RepoError::Invalid(_))
    ));
    assert!(matches!(
        r.create_project("a\nb"),
        Err(RepoError::Invalid(_))
    ));
}

#[test]
fn empty_line_cannot_be_forked() {
    let (_d, mut r) = repo();
    let p = r.create_project("album").unwrap();
    assert!(matches!(
        r.fork_line(p, MAIN_LINE, "x"),
        Err(RepoError::NotFound(_))
    ));
    assert!(matches!(
        r.fork_project(p, MAIN_LINE, "y"),
        Err(RepoError::NotFound(_))
    ));
}

#[test]
fn state_persists_across_reopen() {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("store");
    let dd = DataDir::init(&root).unwrap();
    let head = {
        let mut r = Repo::open(&dd).unwrap();
        let p = r.create_project("album").unwrap();
        let m = manifest(&r, &[("a", b"1")]);
        r.commit(p, MAIN_LINE, &m, "A", "v1").unwrap()
    };
    let r = Repo::open(&DataDir::open(&root).unwrap()).unwrap();
    let p = r.project_id("album").unwrap();
    assert_eq!(r.line_head(p, MAIN_LINE).unwrap(), Some(head));
    assert!(object_count(&r) >= 3);
}

#[test]
fn ignore_rules_default_then_custom() {
    let (_d, mut r) = repo();
    let p = r.create_project("album").unwrap();
    assert_eq!(r.ignore_rules(p).unwrap(), IgnoreRules::default());
    let custom = IgnoreRules::new(["*.bak".to_owned(), "cache/".to_owned(), "Icon\r".to_owned()]);
    r.set_ignore_rules(p, &custom).unwrap();
    assert_eq!(r.ignore_rules(p).unwrap(), custom);
}

// ---- verify, checkout, gc ----

use crate::ingest::ingest_dir;
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

fn object_path(repo_dir: &TempDir, id: &Hash) -> PathBuf {
    let hex = id.to_hex();
    repo_dir
        .path()
        .join("store/objects")
        .join(&hex[..2])
        .join(&hex[2..])
}

/// A project with one committed version containing two files.
fn committed() -> (TempDir, Repo, ProjectId, Hash, Manifest) {
    let (d, mut r) = repo();
    let p = r.create_project("album").unwrap();
    let big: Vec<u8> = (0..700_000u32)
        .map(|i| (i.wrapping_mul(2654435761) >> 13) as u8)
        .collect();
    let m = manifest(&r, &[("big.bin", &big), ("small.txt", b"hello")]);
    let s = r.commit(p, MAIN_LINE, &m, "A", "v1").unwrap();
    (d, r, p, s, m)
}

#[test]
fn verify_clean_store_is_ok() {
    let (_d, r, _p, _s, _m) = committed();
    let report = verify(&r, None).unwrap();
    assert!(report.is_ok(), "{:?}", report.issues);
    assert_eq!(report.snapshots, 1);
    assert!(report.chunks_checked >= 2);
}

/// Acceptance test 5: detects a corrupted chunk and a deleted chunk.
#[test]
fn verify_detects_corrupted_chunk() {
    let (d, r, _p, _s, m) = committed();
    let chunk = m.entries()[0].chunks[0];
    fs::write(object_path(&d, &chunk), b"bit rot").unwrap();
    let report = verify(&r, None).unwrap();
    assert!(
        report
            .issues
            .iter()
            .any(|i| matches!(i, Issue::CorruptChunk { chunk: c, .. } if *c == chunk)),
        "{:?}",
        report.issues
    );
}

#[test]
fn verify_detects_deleted_chunk() {
    let (d, r, _p, _s, m) = committed();
    let chunk = m.entries()[1].chunks[0];
    fs::remove_file(object_path(&d, &chunk)).unwrap();
    let report = verify(&r, None).unwrap();
    assert!(report.issues.iter().any(|i| matches!(i, Issue::MissingChunk { chunk: c, path, .. } if *c == chunk && path == "small.txt")), "{:?}", report.issues);
}

#[test]
fn verify_detects_damaged_manifest_and_snapshot_objects() {
    let (d, r, p, s, _m) = committed();
    let mid = r.snapshot(&s).unwrap().snapshot.manifest_id;
    fs::write(object_path(&d, &mid), b"{}").unwrap();
    assert!(verify(&r, Some(p))
        .unwrap()
        .issues
        .iter()
        .any(|i| matches!(i, Issue::CorruptManifest { .. })));
    fs::remove_file(object_path(&d, &s)).unwrap();
    assert!(verify(&r, Some(p))
        .unwrap()
        .issues
        .iter()
        .any(|i| matches!(i, Issue::MissingSnapshotObject(_))));
}

#[test]
fn verify_project_scope_ignores_other_projects() {
    let (d, mut r, _p, _s, m) = committed();
    let other = r.create_project("other").unwrap();
    let m2 = manifest(&r, &[("x.txt", b"unrelated")]);
    r.commit(other, MAIN_LINE, &m2, "A", "v1").unwrap();
    fs::remove_file(object_path(&d, &m.entries()[1].chunks[0])).unwrap();
    assert!(verify(&r, Some(other)).unwrap().is_ok());
    assert!(!verify(&r, None).unwrap().is_ok());
}

fn tree(root: &Path) -> Vec<(String, Vec<u8>)> {
    fn rec(base: &Path, dir: &Path, out: &mut Vec<(String, Vec<u8>)>) {
        for e in fs::read_dir(dir).unwrap() {
            let e = e.unwrap();
            if e.file_type().unwrap().is_dir() {
                rec(base, &e.path(), out);
            } else {
                let rel = e
                    .path()
                    .strip_prefix(base)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/");
                out.push((rel, fs::read(e.path()).unwrap()));
            }
        }
    }
    let mut out = Vec::new();
    rec(root, root, &mut out);
    out.sort();
    out
}

#[test]
fn checkout_restores_ingested_folder_byte_for_byte() {
    let (d, mut r) = repo();
    let src = d.path().join("src");
    fs::create_dir_all(src.join("sub/deeper")).unwrap();
    fs::write(src.join("a.txt"), b"alpha").unwrap();
    fs::write(src.join("empty"), b"").unwrap();
    fs::write(src.join("sub/deeper/big.bin"), vec![9u8; 5 * 1024 * 1024]).unwrap();
    let out = ingest_dir(r.blobs(), &src, &IgnoreRules::default(), &[]).unwrap();
    let p = r.create_project("p").unwrap();
    let s = r.commit(p, MAIN_LINE, &out.manifest, "A", "v1").unwrap();

    let dest = d.path().join("restored");
    let report = checkout(&r, &s, &dest).unwrap();
    assert_eq!(report.files, 3);
    assert_eq!(tree(&src), tree(&dest));
}

#[cfg(unix)]
#[test]
fn checkout_restores_executable_bit() {
    use std::os::unix::fs::PermissionsExt;
    let (d, mut r) = repo();
    let src = d.path().join("src");
    fs::create_dir(&src).unwrap();
    fs::write(src.join("run.sh"), b"#!/bin/sh").unwrap();
    fs::set_permissions(src.join("run.sh"), fs::Permissions::from_mode(0o755)).unwrap();
    let out = ingest_dir(r.blobs(), &src, &IgnoreRules::default(), &[]).unwrap();
    let p = r.create_project("p").unwrap();
    let s = r.commit(p, MAIN_LINE, &out.manifest, "A", "v1").unwrap();
    let dest = d.path().join("out");
    checkout(&r, &s, &dest).unwrap();
    assert_ne!(
        fs::metadata(dest.join("run.sh"))
            .unwrap()
            .permissions()
            .mode()
            & 0o100,
        0
    );
}

#[test]
fn checkout_refuses_non_empty_destination() {
    let (d, r, _p, s, _m) = committed();
    let dest = d.path().join("occupied");
    fs::create_dir(&dest).unwrap();
    fs::write(dest.join("existing"), b"keep me").unwrap();
    assert!(matches!(
        checkout(&r, &s, &dest),
        Err(RepoError::Invalid(_))
    ));
    assert_eq!(fs::read(dest.join("existing")).unwrap(), b"keep me");
}

#[test]
fn checkout_reports_missing_chunk() {
    let (d, r, _p, s, m) = committed();
    fs::remove_file(object_path(&d, &m.entries()[0].chunks[0])).unwrap();
    let err = checkout(&r, &s, &d.path().join("out")).unwrap_err();
    assert!(
        matches!(err, RepoError::Store(StoreError::Missing(_))),
        "{err}"
    );
}

#[test]
fn checkout_rejects_path_escape_in_manifest() {
    let (d, mut r) = repo();
    let rec = ingest_reader(r.blobs(), &b"x"[..]).unwrap();
    let evil = Manifest::new(vec![ManifestEntry {
        path: "../escape.txt".into(),
        size: rec.size,
        executable: false,
        file_hash: rec.file_hash,
        chunks: rec.chunks,
    }])
    .unwrap();
    let p = r.create_project("p").unwrap();
    let s = r.commit(p, MAIN_LINE, &evil, "A", "evil").unwrap();
    let dest = d.path().join("out");
    assert!(matches!(
        checkout(&r, &s, &dest),
        Err(RepoError::Invalid(_))
    ));
    assert!(!d.path().join("escape.txt").exists());
}

#[test]
fn gc_finds_orphans_and_keeps_reachable() {
    let (_d, mut r, _p, _s, _m) = committed();
    let before = r.blobs().list().unwrap();
    let orphan = r.blobs().put(b"nobody references me").unwrap().id;

    let plan = gc_plan(&r, Duration::ZERO).unwrap();
    assert_eq!(
        plan.garbage.iter().map(|(h, _)| *h).collect::<Vec<_>>(),
        vec![orphan]
    );
    assert_eq!(plan.reachable, before.len());
    // dry run touched nothing
    assert!(r.blobs().has(&orphan).unwrap());

    assert_eq!(gc_execute(&r, &plan).unwrap(), 1);
    assert!(!r.blobs().has(&orphan).unwrap());
    assert_eq!(r.blobs().list().unwrap(), before);
    assert!(verify(&r, None).unwrap().is_ok());
    let _ = &mut r;
}

#[test]
fn gc_grace_period_protects_young_objects() {
    let (_d, r, _p, _s, _m) = committed();
    r.blobs()
        .put(b"just written, snapshot not committed yet")
        .unwrap();
    let plan = gc_plan(&r, Duration::from_secs(3600)).unwrap();
    assert!(plan.garbage.is_empty());
    assert_eq!(plan.too_young, 1);
}

#[test]
fn gc_refuses_when_index_is_empty_but_store_is_not() {
    let (d, _r, _p, _s, _m) = committed();
    // Simulate pointing a fresh meta.db at an existing object store.
    let fresh = TempDir::new().unwrap();
    let dd = DataDir::init(&fresh.path().join("store")).unwrap();
    let r2 = Repo::open(&dd).unwrap();
    for entry in walk_files(&d.path().join("store/objects")) {
        r2.blobs().put(&fs::read(entry).unwrap()).unwrap();
    }
    assert!(matches!(
        gc_plan(&r2, Duration::ZERO),
        Err(RepoError::Invalid(_))
    ));
}

#[test]
fn gc_aborts_if_a_manifest_is_unreadable() {
    let (d, r, _p, s, _m) = committed();
    let mid = r.snapshot(&s).unwrap().snapshot.manifest_id;
    fs::remove_file(object_path(&d, &mid)).unwrap();
    assert!(matches!(
        gc_plan(&r, Duration::ZERO),
        Err(RepoError::Invalid(_))
    ));
}

fn walk_files(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for e in fs::read_dir(dir).unwrap() {
        let e = e.unwrap();
        if e.file_type().unwrap().is_dir() {
            out.extend(walk_files(&e.path()));
        } else {
            out.push(e.path());
        }
    }
    out
}

/// Tiny deterministic PRNG so the property test needs no extra crate.
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

fn random_bytes(rng: &mut Rng, len: usize) -> Vec<u8> {
    (0..len).map(|_| rng.next() as u8).collect()
}

/// Acceptance test 6: across random fork/snapshot graphs, gc never reports a
/// reachable object as garbage, finds every planted orphan, and leaves every
/// snapshot fully restorable afterwards.
#[test]
fn gc_property_random_fork_graphs() {
    for seed in 1..=25u64 {
        let mut rng = Rng(seed.wrapping_mul(0x9E3779B97F4A7C15) | 1);
        let (_d, mut r) = repo();
        let mut projects = vec![r.create_project("p0").unwrap()];
        // A small shared pool makes chunk dedup across versions/forks likely.
        let mut pool: Vec<Vec<u8>> = (0..6)
            .map(|i| random_bytes(&mut rng, 100 + i * 700))
            .collect();
        pool.push(random_bytes(&mut rng, 600_000)); // multi-chunk file

        for step in 0..30 {
            let pid = projects[rng.below(projects.len())];
            let lines: Vec<String> = r.lines(pid).unwrap().into_iter().map(|(n, _)| n).collect();
            let line = lines[rng.below(lines.len())].clone();
            match rng.below(5) {
                0..=2 => {
                    let mut files: Vec<(String, Vec<u8>)> = Vec::new();
                    for f in 0..1 + rng.below(4) {
                        let mut data = pool[rng.below(pool.len())].clone();
                        if rng.below(3) == 0 {
                            let extra = 1 + rng.below(50);
                            data.extend(random_bytes(&mut rng, extra));
                        }
                        files.push((format!("f{f}.bin"), data));
                    }
                    let refs: Vec<(&str, &[u8])> = files
                        .iter()
                        .map(|(n, d)| (n.as_str(), d.as_slice()))
                        .collect();
                    let m = manifest(&r, &refs);
                    r.commit(pid, &line, &m, "A", &format!("step {step}"))
                        .unwrap();
                }
                3 => {
                    if let Ok(Some(_)) = r.line_head(pid, &line) {
                        let _ = r.fork_line(pid, &line, &format!("l{step}"));
                    }
                }
                _ => {
                    if let Ok(Some(_)) = r.line_head(pid, &line) {
                        if let Ok(np) = r.fork_project(pid, &line, &format!("fork{step}")) {
                            projects.push(np);
                        }
                    }
                }
            }
        }

        // Independent reachability: walk every project's lines through the public API.
        let mut expected: BTreeSet<Hash> = BTreeSet::new();
        for &pid in &projects {
            for (line, head) in r.lines(pid).unwrap() {
                if head.is_none() {
                    continue;
                }
                for info in r.log(pid, &line).unwrap() {
                    expected.insert(info.id);
                    expected.insert(info.snapshot.manifest_id);
                    for e in r.manifest_of(&info.id).unwrap().entries() {
                        expected.extend(e.chunks.iter().copied());
                    }
                }
            }
        }
        let live = r.blobs().list().unwrap();
        assert_eq!(
            live.iter().copied().collect::<BTreeSet<_>>(),
            expected,
            "seed {seed}: store has only reachable objects before orphans"
        );

        let mut orphans = BTreeSet::new();
        for _ in 0..1 + rng.below(5) {
            let len = 10 + rng.below(2000);
            let bytes = random_bytes(&mut rng, len);
            orphans.insert(r.blobs().put(&bytes).unwrap().id);
        }

        let plan = gc_plan(&r, Duration::ZERO).unwrap();
        let garbage: BTreeSet<Hash> = plan.garbage.iter().map(|(h, _)| *h).collect();
        assert!(
            garbage.is_disjoint(&expected),
            "seed {seed}: gc flagged a reachable object"
        );
        assert_eq!(
            garbage, orphans,
            "seed {seed}: gc must find exactly the planted orphans"
        );

        gc_execute(&r, &plan).unwrap();
        assert!(
            verify(&r, None).unwrap().is_ok(),
            "seed {seed}: store damaged by gc"
        );
        for id in r.all_snapshot_ids().unwrap() {
            let dest = _d.path().join(format!("restore-{}", id.to_hex()));
            checkout(&r, &id, &dest).unwrap();
        }
    }
}

#[test]
fn users_sessions_and_previews() {
    let (_d, mut r) = repo();
    r.create_user("alex", "$argon2id$fake").unwrap();
    assert!(matches!(
        r.create_user("alex", "x"),
        Err(RepoError::AlreadyExists(_))
    ));
    assert_eq!(r.user_count().unwrap(), 1);
    let (uid, hash) = r.user_for_login("alex").unwrap().unwrap();
    assert_eq!(hash, "$argon2id$fake");
    assert!(r.user_for_login("nobody").unwrap().is_none());

    // The test clock is fixed at 1_700_000_000.
    r.create_session(uid, "live", 1_700_000_100).unwrap();
    r.create_session(uid, "dead", 1_699_999_999).unwrap();
    assert_eq!(r.session_user("live").unwrap().unwrap().1, "alex");
    assert!(r.session_user("dead").unwrap().is_none());
    assert!(r.session_user("unknown").unwrap().is_none());
    r.purge_expired_sessions().unwrap();
    r.delete_session("live").unwrap();
    assert!(r.session_user("live").unwrap().is_none());

    let h = Hash::of(b"file");
    assert_eq!(r.preview_get(&h, "thumb256").unwrap(), None);
    r.preview_set(&h, "thumb256", "ok", Some("ab/x.jpg"))
        .unwrap();
    assert_eq!(
        r.preview_get(&h, "thumb256").unwrap(),
        Some(("ok".into(), Some("ab/x.jpg".into())))
    );
    r.preview_set(&h, "thumb256", "failed", None).unwrap();
    assert_eq!(
        r.preview_get(&h, "thumb256").unwrap(),
        Some(("failed".into(), None))
    );
}

// ---- M12: roles, invites ----

#[test]
fn first_user_is_admin_and_invites_are_single_use() {
    let (_d, mut r) = repo();
    r.create_user("alex", "$argon2id$fake").unwrap();
    assert_eq!(r.user_by_name("alex").unwrap().unwrap().role, Role::Admin);

    r.add_pending_user("buddy", Role::Member).unwrap();
    let buddy = r.user_by_name("buddy").unwrap().unwrap();
    assert!(buddy.pending && buddy.role == Role::Member);
    assert!(matches!(
        r.add_pending_user("buddy", Role::Member),
        Err(RepoError::AlreadyExists(_))
    ));

    // The test clock is fixed at 1_700_000_000.
    r.create_invite("buddy", "tok-hash", 1_700_000_100).unwrap();
    assert_eq!(r.invite_user("tok-hash").unwrap().as_deref(), Some("buddy"));
    assert_eq!(r.invite_user("other").unwrap(), None);

    let (_, name) = r.consume_invite("tok-hash", "$argon2id$buddy").unwrap();
    assert_eq!(name, "buddy");
    assert!(!r.user_by_name("buddy").unwrap().unwrap().pending);
    assert_eq!(
        r.user_for_login("buddy").unwrap().unwrap().1,
        "$argon2id$buddy"
    );
    assert!(
        matches!(
            r.consume_invite("tok-hash", "x"),
            Err(RepoError::NotFound(_))
        ),
        "single use"
    );
}

#[test]
fn expired_and_replaced_invites_do_not_work() {
    let (_d, mut r) = repo();
    r.add_pending_user("buddy", Role::Member).unwrap();
    r.create_invite("buddy", "old", 1_699_999_999).unwrap();
    assert_eq!(r.invite_user("old").unwrap(), None, "expired");
    assert!(r.consume_invite("old", "x").is_err());

    r.create_invite("buddy", "first", 1_700_000_100).unwrap();
    r.create_invite("buddy", "second", 1_700_000_100).unwrap();
    assert_eq!(
        r.invite_user("first").unwrap(),
        None,
        "a new invite replaces the old one"
    );
    assert!(r.consume_invite("second", "$argon2id$x").is_ok());
}

#[test]
fn pending_users_cannot_hold_sessions_and_password_changes_end_sessions() {
    let (_d, mut r) = repo();
    r.create_user("alex", "$argon2id$a").unwrap();
    let uid = r.user_for_login("alex").unwrap().unwrap().0;
    r.create_session(uid, "s1", 1_700_000_100).unwrap();
    r.create_session(uid, "s2", 1_700_000_100).unwrap();

    r.set_password("alex", "$argon2id$new", Some("s1")).unwrap();
    assert!(
        r.session_user("s1").unwrap().is_some(),
        "the session we kept"
    );
    assert!(
        r.session_user("s2").unwrap().is_none(),
        "other sessions end"
    );
    r.set_password("alex", "$argon2id$newer", None).unwrap();
    assert!(r.session_user("s1").unwrap().is_none());

    // A pending account can't be logged in through a stray session row.
    let pid = r.add_pending_user("pending", Role::Member).unwrap();
    r.create_session(pid, "sp", 1_700_000_100).unwrap();
    assert!(r.session_user("sp").unwrap().is_none());
}

#[test]
fn removing_users_and_protecting_the_last_admin() {
    let (_d, mut r) = repo();
    r.create_user("alex", "$argon2id$a").unwrap();
    r.add_pending_user("buddy", Role::Member).unwrap();
    r.create_invite("buddy", "t", 1_700_000_100).unwrap();

    assert!(
        matches!(r.remove_user("alex"), Err(RepoError::Invalid(_))),
        "last admin"
    );
    assert!(
        matches!(r.set_role("alex", Role::Member), Err(RepoError::Invalid(_))),
        "last admin"
    );

    r.set_role("buddy", Role::Admin).unwrap();
    r.set_role("alex", Role::Member).unwrap();
    r.create_invite("alex", "alex-reset", 1_700_000_100)
        .unwrap();
    assert!(r.remove_user("alex").is_ok());
    assert_eq!(
        r.invite_user("alex-reset").unwrap(),
        None,
        "invites go with the user"
    );
    assert_eq!(
        r.invite_user("t").unwrap().as_deref(),
        Some("buddy"),
        "other invites survive"
    );
    assert!(
        matches!(r.remove_user("buddy"), Err(RepoError::Invalid(_))),
        "now buddy is the last admin"
    );
    assert!(matches!(
        r.remove_user("ghost"),
        Err(RepoError::NotFound(_))
    ));
    assert_eq!(r.list_users().unwrap().len(), 1);
}

// ---- M13: access ----

fn member(r: &mut Repo, name: &str) -> i64 {
    r.create_user_with_role(name, "$argon2id$x", Role::Member)
        .unwrap()
}

#[test]
fn access_levels_and_require() {
    let (_d, mut r) = repo();
    let admin = r
        .create_user_with_role("boss", "$argon2id$x", Role::Admin)
        .unwrap();
    let (olga, vera, sam) = (
        member(&mut r, "olga"),
        member(&mut r, "vera"),
        member(&mut r, "sam"),
    );
    let p = r.create_project_owned("album", olga).unwrap();
    r.set_member(p, "vera", Access::Viewer).unwrap();

    assert_eq!(
        r.access(p, admin, Role::Admin).unwrap(),
        Access::Owner,
        "admins own everything"
    );
    assert_eq!(r.access(p, olga, Role::Member).unwrap(), Access::Owner);
    assert_eq!(r.access(p, vera, Role::Member).unwrap(), Access::Viewer);
    assert_eq!(r.access(p, sam, Role::Member).unwrap(), Access::None);
    assert!(Access::Viewer < Access::Editor && Access::Editor < Access::Owner);

    assert!(r
        .require("album", vera, Role::Member, Access::Viewer)
        .is_ok());
    assert!(matches!(
        r.require("album", vera, Role::Member, Access::Editor),
        Err(RepoError::Forbidden(_))
    ));
    assert!(matches!(
        r.require("album", sam, Role::Member, Access::Viewer),
        Err(RepoError::NotFound(_))
    ));
    assert!(matches!(
        r.require("nope", olga, Role::Member, Access::Viewer),
        Err(RepoError::NotFound(_))
    ));
    // A project you can't see looks exactly like one that doesn't exist.
    let hidden = r
        .require("album", sam, Role::Member, Access::Viewer)
        .unwrap_err()
        .to_string();
    let missing = r
        .require("nope", sam, Role::Member, Access::Viewer)
        .unwrap_err()
        .to_string();
    assert_eq!(hidden.replace("album", "X"), missing.replace("nope", "X"));

    r.set_member(p, "vera", Access::Editor).unwrap();
    assert_eq!(
        r.access(p, vera, Role::Member).unwrap(),
        Access::Editor,
        "re-sharing changes the level"
    );
    r.remove_member(p, "vera").unwrap();
    assert_eq!(r.access(p, vera, Role::Member).unwrap(), Access::None);
    assert!(matches!(
        r.remove_member(p, "vera"),
        Err(RepoError::NotFound(_))
    ));
    assert!(matches!(
        r.set_member(p, "ghost", Access::Viewer),
        Err(RepoError::NotFound(_))
    ));
    assert!(r.set_member(p, "vera", Access::None).is_err());
}

#[test]
fn projects_for_filters_by_access() {
    let (_d, mut r) = repo();
    let (olga, sam) = (member(&mut r, "olga"), member(&mut r, "sam"));
    r.create_project_owned("olgas", olga).unwrap();
    r.create_project("nobodys").unwrap();
    let names =
        |v: Vec<(ProjectInfo, Access)>| v.into_iter().map(|(p, _)| p.name).collect::<Vec<_>>();
    assert_eq!(
        names(r.projects_for(olga, Role::Member).unwrap()),
        ["olgas"]
    );
    assert!(r.projects_for(sam, Role::Member).unwrap().is_empty());
    assert_eq!(
        names(r.projects_for(sam, Role::Admin).unwrap()),
        ["nobodys", "olgas"]
    );
}

#[test]
fn snapshot_ids_only_resolve_inside_their_own_project() {
    let (_d, mut r) = repo();
    let a = r.create_project("a").unwrap();
    let b = r.create_project("b").unwrap();
    let sa = r
        .commit(a, MAIN_LINE, &manifest(&r, &[("x", b"1")]), "A", "a1")
        .unwrap();
    let sb = r
        .commit(b, MAIN_LINE, &manifest(&r, &[("y", b"2")]), "A", "b1")
        .unwrap();

    assert!(r.snapshot_in_project(a, &sa).unwrap());
    assert!(!r.snapshot_in_project(a, &sb).unwrap());
    assert_eq!(r.resolve_in(a, &sa.to_hex()).unwrap(), sa);
    assert_eq!(r.resolve_in(a, "main").unwrap(), sa);
    assert!(matches!(
        r.resolve_in(a, &sb.to_hex()),
        Err(RepoError::NotFound(_))
    ));
    assert!(matches!(
        r.resolve_in(a, &sb.to_hex()[..10]),
        Err(RepoError::NotFound(_))
    ));
    // Forking by a foreign id is refused and creates nothing.
    assert!(r.fork_project(a, &sb.to_hex(), "stolen").is_err());
    assert!(r.fork_line(a, &sb.to_hex(), "stolen").is_err());
    assert!(r.project_id("stolen").is_err());
}

#[test]
fn history_before_a_fork_belongs_to_the_fork_too() {
    let (_d, mut r) = repo();
    let a = r.create_project("a").unwrap();
    let s1 = r
        .commit(a, MAIN_LINE, &manifest(&r, &[("x", b"1")]), "A", "v1")
        .unwrap();
    let s2 = r
        .commit(a, MAIN_LINE, &manifest(&r, &[("x", b"2")]), "A", "v2")
        .unwrap();
    let fork = r.fork_project(a, &s2.to_hex(), "fork").unwrap();
    let s3 = r
        .commit(a, MAIN_LINE, &manifest(&r, &[("x", b"3")]), "A", "v3")
        .unwrap();

    // The fork shares everything up to where it branched (it needed it to be forkable)...
    assert!(r.snapshot_in_project(fork, &s1).unwrap() && r.snapshot_in_project(fork, &s2).unwrap());
    // ...but not what the original did afterwards.
    assert!(!r.snapshot_in_project(fork, &s3).unwrap());
}

#[test]
fn removing_a_user_drops_their_memberships() {
    let (_d, mut r) = repo();
    r.create_user("boss", "$argon2id$x").unwrap();
    let vera = member(&mut r, "vera");
    let p = r.create_project("album").unwrap();
    r.set_member(p, "vera", Access::Viewer).unwrap();
    r.remove_user("vera").unwrap();
    assert!(r.members(p).unwrap().is_empty());
    assert_eq!(r.access(p, vera, Role::Member).unwrap(), Access::None);
}
