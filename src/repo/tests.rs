use super::testkit::{manifest, repo};
use super::*;
use crate::ingest::IgnoreRules;
use crate::model::ManifestEntry;
use crate::repo::lines::LINE_RETENTION_SECS;
use crate::repo::merge::{conflict_copy_name, three_way};
use crate::repo::testkit::{age_object, by, commit_files};
use crate::repo::tokens::MAX_TOKENS_PER_USER;
use crate::repo::verify::Issue;
use crate::repo::AutoKind;
use crate::repo::Confirmed;
use crate::repo::UserId;
use crate::store::ingest_reader;
use std::sync::Arc;
use tempfile::TempDir;

fn object_count(repo: &Repo) -> usize {
    repo.blobs().list().unwrap().len()
}

#[test]
fn project_starts_with_empty_main_line() {
    let (_d, mut r) = repo();
    let p = r.create_project("album").unwrap();
    assert_eq!(r.line_head(p, MAIN_LINE).unwrap(), None);
    assert_empty!(r.log(p, MAIN_LINE).unwrap());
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
    let s1 = r.commit(p, MAIN_LINE, &m1, by("Alex", "first")).unwrap();
    let m2 = manifest(&r, &[("a.txt", b"two")]);
    let s2 = r.commit(p, MAIN_LINE, &m2, by("Alex", "second")).unwrap();

    assert_eq!(r.line_head(p, MAIN_LINE).unwrap(), Some(s2));
    let info = r.snapshot(&s2).unwrap();
    assert_eq!(info.snapshot.parents, vec![s1]);
    assert_empty!(r.snapshot(&s1).unwrap().snapshot.parents);

    let log = r.log(p, MAIN_LINE).unwrap();
    assert_eq!(log.len(), 2);
    assert_eq!(r.manifest_of(&s1).unwrap(), m1);

    let on_disk = Snapshot::decode(&r.blobs().get(&s2).unwrap()).unwrap();
    assert_eq!(on_disk, info.snapshot);
    assert_eq!(on_disk.id(), s2);
}

#[test]
fn same_input_gives_identical_ids() {
    let (_d, mut r) = repo();
    let files: &[(&str, &[u8])] = &[("song/mix.wav", b"wavdata"), ("notes.txt", b"hi")];
    let a = r.create_project("a").unwrap();
    let b = r.create_project("b").unwrap();
    let ma = manifest(&r, files);
    let mb = manifest(&r, files);
    assert_eq!(ma.id(), mb.id());
    let sa = r.commit(a, MAIN_LINE, &ma, by("Alex", "v1")).unwrap();
    let sb = r.commit(b, MAIN_LINE, &mb, by("Alex", "v1")).unwrap();
    assert_eq!(sa, sb);
}

#[test]
fn fork_project_copies_nothing() {
    let (_d, mut r) = repo();
    let p = r.create_project("album").unwrap();
    let big = vec![7u8; 3 * 1024 * 1024];
    let m = manifest(&r, &[("big.bin", &big), ("small.txt", b"x")]);
    let s = r.commit(p, MAIN_LINE, &m, by("Alex", "v1")).unwrap();

    let before = r.blobs().list().unwrap();
    let forked = r.fork_project(p, &s.to_hex(), "album-remix").unwrap();
    assert_eq!(r.blobs().list().unwrap(), before);

    assert_eq!(r.line_head(forked, MAIN_LINE).unwrap(), Some(s));
    assert_eq!(r.manifest_of(&s).unwrap(), m);
}

#[test]
fn diverging_forks_are_separate_heads() {
    let (_d, mut r) = repo();
    let p = r.create_project("album").unwrap();
    let s1 = r
        .commit(p, MAIN_LINE, &manifest(&r, &[("a", b"1")]), by("A", "v1"))
        .unwrap();
    r.fork_line(p, MAIN_LINE, "remix").unwrap();
    let s2 = r
        .commit(
            p,
            MAIN_LINE,
            &manifest(&r, &[("a", b"2")]),
            by("A", "main v2"),
        )
        .unwrap();
    let s3 = r
        .commit(
            p,
            "remix",
            &manifest(&r, &[("a", b"3")]),
            by("A", "remix v2"),
        )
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
        .commit(p, MAIN_LINE, &manifest(&r, &[("a", b"1")]), by("A", "v1"))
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

/// A browser drops `.` and `..` from a URL path, so a project or node with one of those names could
/// be listed but never opened (and its page took the sync overview down with it). Lines are sent in
/// a query string and keep any name.
#[test]
fn names_that_are_a_url_dot_segment_are_refused_where_they_would_sit_in_a_path() {
    let (_d, mut r) = repo();
    for bad in [".", ".."] {
        assert!(
            matches!(r.create_project(bad), Err(RepoError::Invalid(_))),
            "project {bad:?}"
        );
        assert!(super::validate_user_name(bad).is_err(), "user {bad:?}");
        assert!(
            r.add_pending_user(bad, Role::Member).is_err(),
            "invited user {bad:?}"
        );
        assert!(
            r.create_user_with_role(bad, "hash", Role::Member).is_err(),
            "created user {bad:?}"
        );
        assert!(super::validate_name("peer", bad).is_err(), "peer {bad:?}");
    }
    // Names that merely contain dots are ordinary.
    for ok in ["...", ".hidden", "v1.2", "a..b"] {
        assert!(r.create_project(ok).is_ok(), "project {ok:?}");
        assert!(super::validate_user_name(ok).is_ok(), "user {ok:?}");
    }
    assert!(super::validate_name("line", "..").is_ok());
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
        r.commit(p, MAIN_LINE, &m, by("A", "v1")).unwrap()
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

use crate::ingest::ingest_dir;
use std::collections::{BTreeSet, HashMap, HashSet};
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
        .map(|i| (i.wrapping_mul(2654435761) >> 13).to_le_bytes()[0])
        .collect();
    let m = manifest(&r, &[("big.bin", &big), ("small.txt", b"hello")]);
    let s = r.commit(p, MAIN_LINE, &m, by("A", "v1")).unwrap();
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
fn a_damaged_chunk_stays_damaged_until_set_aside_and_then_heals() {
    let (d, r, _p, _s, m) = committed();
    let bad = m.entries()[1].chunks[0]; // small.txt
    let good = m.entries()[0].chunks[0];
    fs::write(object_path(&d, &bad), b"bit rot").unwrap();
    // Storing the same content again does not fix it: the store sees the name and moves on.
    ingest_reader(r.blobs(), &b"hello"[..]).unwrap();
    let report = verify(&r, None).unwrap();
    assert_eq!(report.damaged(), vec![bad]);

    let dd = DataDir::open(&d.path().join("store")).unwrap();
    assert!(
        quarantine(&dd, &[good]).unwrap().is_empty(),
        "an object that checks out stays"
    );
    assert!(object_path(&d, &good).is_file());
    assert_eq!(quarantine(&dd, &report.damaged()).unwrap(), vec![bad]);
    assert!(!object_path(&d, &bad).exists());
    let kept = d.path().join("store").join(QUARANTINE).join(bad.to_hex());
    assert_eq!(
        fs::read(kept).unwrap(),
        b"bit rot",
        "set aside, not deleted"
    );

    ingest_reader(r.blobs(), &b"hello"[..]).unwrap();
    let after = verify(&r, None).unwrap();
    assert!(after.is_ok(), "{:?}", after.issues);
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
    r.commit(other, MAIN_LINE, &m2, by("A", "v1")).unwrap();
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
    let s = r
        .commit(p, MAIN_LINE, &out.manifest, by("A", "v1"))
        .unwrap();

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
    let s = r
        .commit(p, MAIN_LINE, &out.manifest, by("A", "v1"))
        .unwrap();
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
fn checkout_rejects_unsafe_paths_in_manifest() {
    // `..` escapes on every OS; `\\` and `:` are a separator and a drive prefix on Windows only.
    for bad in ["../escape.txt", "a\\..\\..\\escape.txt", "c:escape.txt"] {
        let (d, mut r) = repo();
        let rec = ingest_reader(r.blobs(), &b"x"[..]).unwrap();
        let evil = Manifest::new(vec![ManifestEntry {
            path: bad.into(),
            size: rec.size,
            executable: false,
            file_hash: rec.file_hash,
            chunks: rec.chunks,
        }])
        .unwrap();
        let p = r.create_project("p").unwrap();
        let s = r.commit(p, MAIN_LINE, &evil, by("A", "evil")).unwrap();
        let dest = d.path().join("out");
        assert!(
            matches!(checkout(&r, &s, &dest), Err(RepoError::Invalid(_))),
            "{bad:?} was checked out"
        );
        assert!(!d.path().join("escape.txt").exists());
    }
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
    assert_empty!(plan.garbage);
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
        usize::try_from(self.next() % n as u64).unwrap()
    }
}

fn random_bytes(rng: &mut Rng, len: usize) -> Vec<u8> {
    (0..len).map(|_| rng.next().to_le_bytes()[0]).collect()
}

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
                    r.commit(pid, &line, &m, by("A", &format!("step {step}")))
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
fn reset_sign_in_forgets_passkeys_tokens_and_sessions() {
    let (_d, mut r) = repo();
    r.create_user_with_role("alex", "$argon2id$a", Role::Admin)
        .unwrap();
    let uid = r.user_for_login("alex").unwrap().unwrap().0;
    r.create_session(uid, "s1", 1_700_000_100).unwrap();
    r.add_credential(uid, "aa", "{}", "lost phone", "localhost")
        .unwrap();
    r.create_invite("alex", "inv", 1_700_000_100).unwrap();

    // Changing the password alone leaves the passkey, which is what kept a locked-out admin out.
    r.set_password("alex", "$argon2id$b", None).unwrap();
    assert!(r.has_passkey_for(uid, "localhost").unwrap());

    r.reset_sign_in("alex", "$argon2id$c").unwrap();
    assert_empty!(r.credentials_for_user(uid).unwrap());
    assert!(r.session_user("s1").unwrap().is_none());
    assert_eq!(r.invite_user("inv").unwrap(), None);
    assert_eq!(r.user_for_login("alex").unwrap().unwrap().1, "$argon2id$c");
    assert!(matches!(
        r.reset_sign_in("nobody", "$argon2id$d"),
        Err(RepoError::NotFound(_))
    ));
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

#[test]
fn renaming_a_user_keeps_role_and_sessions() {
    let (_d, mut r) = repo();
    let id = r
        .create_user_with_role("admin", "$argon2id$a", Role::Admin)
        .unwrap();
    r.add_pending_user("buddy", Role::Member).unwrap();
    r.create_session(id, "s1", 1_700_000_100).unwrap();

    r.rename_user("admin", "alex").unwrap();
    let u = r.user_by_name("alex").unwrap().unwrap();
    assert_eq!((u.id, u.role), (id, Role::Admin));
    assert!(r.user_by_name("admin").unwrap().is_none());
    assert_eq!(
        r.session_user("s1").unwrap(),
        Some((id, "alex".to_string(), Role::Admin)),
        "still signed in, under the new name"
    );

    assert!(matches!(
        r.rename_user("alex", "buddy"),
        Err(RepoError::AlreadyExists(_))
    ));
    assert!(matches!(
        r.rename_user("alex", "has space"),
        Err(RepoError::Invalid(_))
    ));
    assert!(matches!(
        r.rename_user("ghost", "x"),
        Err(RepoError::NotFound(_))
    ));
    r.rename_user("alex", "alex").unwrap();
}

fn member(r: &mut Repo, name: &str) -> UserId {
    r.create_user_with_role(name, "$argon2id$x", Role::Member)
        .unwrap()
}

fn as_member(user_id: UserId) -> Who {
    Who {
        user_id,
        role: Role::Member,
    }
}

fn as_admin(user_id: UserId) -> Who {
    Who {
        user_id,
        role: Role::Admin,
    }
}

/// "album", owned by olga and shown to vera; sam is a member with no share, boss an admin.
struct Album {
    _dir: tempfile::TempDir,
    r: Repo,
    p: ProjectId,
    admin: UserId,
    olga: UserId,
    vera: UserId,
    sam: UserId,
}

fn album_shown_to_vera() -> Album {
    let (dir, mut r) = repo();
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
    Album {
        _dir: dir,
        r,
        p,
        admin,
        olga,
        vera,
        sam,
    }
}

#[test]
fn access_comes_only_from_a_membership() {
    let Album {
        r,
        p,
        admin,
        olga,
        vera,
        sam,
        ..
    } = album_shown_to_vera();
    assert_eq!(
        r.access(p, as_admin(admin)).unwrap(),
        Access::None,
        "being an admin grants no access to other people's projects"
    );
    assert_eq!(r.access(p, as_member(olga)).unwrap(), Access::Owner);
    assert_eq!(r.access(p, as_member(vera)).unwrap(), Access::Viewer);
    assert_eq!(r.access(p, as_member(sam)).unwrap(), Access::None);
    assert!(Access::Viewer < Access::Editor && Access::Editor < Access::Owner);
}

#[test]
fn require_refuses_too_little_and_hides_what_you_cannot_see() {
    let Album {
        r,
        admin,
        olga,
        vera,
        sam,
        ..
    } = album_shown_to_vera();
    assert!(r.require("album", as_member(vera), Access::Viewer).is_ok());
    assert!(matches!(
        r.require("album", as_member(vera), Access::Editor),
        Err(RepoError::Forbidden(_))
    ));
    for who in [as_member(sam), as_admin(admin)] {
        assert!(matches!(
            r.require("album", who, Access::Viewer),
            Err(RepoError::NotFound(_))
        ));
    }
    assert!(matches!(
        r.require("nope", as_member(olga), Access::Viewer),
        Err(RepoError::NotFound(_))
    ));
    // A project you can't see looks exactly like one that doesn't exist.
    let hidden = r
        .require("album", as_member(sam), Access::Viewer)
        .unwrap_err()
        .to_string();
    let missing = r
        .require("nope", as_member(sam), Access::Viewer)
        .unwrap_err()
        .to_string();
    assert_eq!(hidden.replace("album", "X"), missing.replace("nope", "X"));
}

#[test]
fn sharing_again_changes_the_level_and_removing_ends_it() {
    let Album { mut r, p, vera, .. } = album_shown_to_vera();
    r.set_member(p, "vera", Access::Editor).unwrap();
    assert_eq!(r.access(p, as_member(vera)).unwrap(), Access::Editor);
    r.remove_member(p, "vera").unwrap();
    assert_eq!(r.access(p, as_member(vera)).unwrap(), Access::None);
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
fn a_project_always_keeps_an_owner() {
    let (_d, mut r) = repo();
    let (olga, _vera) = (member(&mut r, "olga"), member(&mut r, "vera"));
    let p = r.create_project_owned("album", olga).unwrap();
    assert_eq!(r.owners(p).unwrap(), ["olga"]);
    assert!(matches!(
        r.set_member(p, "olga", Access::Editor),
        Err(RepoError::Invalid(_))
    ));
    assert!(matches!(
        r.remove_member(p, "olga"),
        Err(RepoError::Invalid(_))
    ));
    // With a second owner (owners can be plural) she may step down; the creator may not.
    r.set_member(p, "vera", Access::Owner).unwrap();
    assert_eq!(r.owners(p).unwrap(), ["olga", "vera"]);
    r.remove_member(p, "vera").unwrap();
    assert_eq!(r.owners(p).unwrap(), ["olga"]);
}

#[test]
fn cli_owner_defaults_to_the_only_admin() {
    let (_d, mut r) = repo();
    let boss = r
        .create_user_with_role("boss", "$argon2id$x", Role::Admin)
        .unwrap();
    member(&mut r, "olga");
    assert_eq!(r.cli_owner(None).unwrap(), boss);
    r.create_user_with_role("second", "$argon2id$x", Role::Admin)
        .unwrap();
    assert!(matches!(r.cli_owner(None), Err(RepoError::Invalid(_))));
    assert!(r.cli_owner(Some("olga")).is_ok());
    assert!(matches!(
        r.cli_owner(Some("ghost")),
        Err(RepoError::NotFound(_))
    ));
}

#[test]
fn migration_hands_ownerless_projects_to_admins() {
    use rusqlite::Connection;
    let conn = Connection::open_in_memory().unwrap();
    for m in &crate::db::MIGRATIONS[..18] {
        conn.execute_batch(m).unwrap();
    }
    conn.execute_batch(
        "INSERT INTO users (id, name, password_hash, created_at, role) VALUES
            (1,'boss','x',0,'admin'), (2,'olga','x',0,'member');
         INSERT INTO projects (id, name, created_at, uid) VALUES (1,'orphan',0,'a'), (2,'owned',0,'b');
         INSERT INTO project_members VALUES (2, 2, 'owner');",
    )
    .unwrap();
    conn.execute_batch(crate::db::MIGRATIONS[18]).unwrap();
    let owners = |p: i64| -> Vec<UserId> {
        let mut s = conn
            .prepare("SELECT user_id FROM project_members WHERE project_id = ?1 AND role='owner' ORDER BY 1")
            .unwrap();
        s.query_map([p], |r| r.get(0))
            .unwrap()
            .map(|x| x.unwrap())
            .collect()
    };
    assert_eq!(owners(1), [UserId::for_test(1)], "orphan goes to the admin");
    assert_eq!(
        owners(2),
        [UserId::for_test(2)],
        "an owned project is left alone"
    );
}

#[test]
fn a_reader_sees_commits_and_cannot_write() {
    let dir = tempfile::tempdir().unwrap();
    let dd = DataDir::init(&dir.path().join("store")).unwrap();
    let mut writer = Repo::open(&dd).unwrap();
    let mut reader = Repo::open_reader(&dd).unwrap();
    assert_empty!(reader.projects().unwrap());
    writer.create_project("album").unwrap();
    assert_eq!(reader.projects().unwrap().len(), 1);
    assert!(reader.create_project("sneaky").is_err());
    assert_eq!(writer.projects().unwrap().len(), 1);
}

#[test]
fn projects_for_filters_by_access() {
    let (_d, mut r) = repo();
    let (olga, sam) = (member(&mut r, "olga"), member(&mut r, "sam"));
    r.create_project_owned("olgas", olga).unwrap();
    r.create_project("nobodys").unwrap();
    let names =
        |v: Vec<(ProjectInfo, Access)>| v.into_iter().map(|(p, _)| p.name).collect::<Vec<_>>();
    assert_eq!(names(r.projects_for(as_member(olga)).unwrap()), ["olgas"]);
    assert_empty!(r.projects_for(as_member(sam)).unwrap());
    // An admin is just another person here: nothing is theirs until it is shared with them.
    let boss = r
        .create_user_with_role("boss", "$argon2id$x", Role::Admin)
        .unwrap();
    assert_empty!(r.projects_for(as_admin(boss)).unwrap());
    r.set_member(r.project_id("olgas").unwrap(), "boss", Access::Viewer)
        .unwrap();
    assert_eq!(names(r.projects_for(as_admin(boss)).unwrap()), ["olgas"]);
}

#[test]
fn snapshot_ids_only_resolve_inside_their_own_project() {
    let (_d, mut r) = repo();
    let a = r.create_project("a").unwrap();
    let b = r.create_project("b").unwrap();
    let sa = r
        .commit(a, MAIN_LINE, &manifest(&r, &[("x", b"1")]), by("A", "a1"))
        .unwrap();
    let sb = r
        .commit(b, MAIN_LINE, &manifest(&r, &[("y", b"2")]), by("A", "b1"))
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
    assert!(r.fork_project(a, &sb.to_hex(), "stolen").is_err());
    assert!(r.fork_line(a, &sb.to_hex(), "stolen").is_err());
    assert!(r.project_id("stolen").is_err());
}

#[test]
fn history_before_a_fork_belongs_to_the_fork_too() {
    let (_d, mut r) = repo();
    let a = r.create_project("a").unwrap();
    let s1 = r
        .commit(a, MAIN_LINE, &manifest(&r, &[("x", b"1")]), by("A", "v1"))
        .unwrap();
    let s2 = r
        .commit(a, MAIN_LINE, &manifest(&r, &[("x", b"2")]), by("A", "v2"))
        .unwrap();
    let fork = r.fork_project(a, &s2.to_hex(), "fork").unwrap();
    let s3 = r
        .commit(a, MAIN_LINE, &manifest(&r, &[("x", b"3")]), by("A", "v3"))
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
    assert_empty!(r.members(p).unwrap());
    assert_eq!(r.access(p, as_member(vera)).unwrap(), Access::None);
}

#[test]
fn a_sole_owner_cannot_be_removed_until_someone_else_owns_the_project() {
    let (_d, mut r) = repo();
    r.create_user("boss", "$argon2id$x").unwrap();
    member(&mut r, "vera");
    member(&mut r, "sam");
    let p = r.create_project("album").unwrap();
    r.set_member(p, "vera", Access::Owner).unwrap();
    r.set_member(p, "sam", Access::Editor).unwrap();
    let kim = member(&mut r, "kim");
    r.set_member(p, "kim", Access::Editor).unwrap();
    r.remove_user("kim").unwrap();
    assert_eq!(r.access(p, as_member(kim)).unwrap(), Access::None);
    let err = r.remove_user("vera").unwrap_err().to_string();
    assert!(err.contains("album"), "names the project: {err}");
    assert!(
        r.user_by_name("vera").unwrap().is_some(),
        "nothing was removed"
    );
    assert_eq!(r.members(p).unwrap().len(), 2, "memberships untouched");
    r.set_member(p, "sam", Access::Owner).unwrap();
    r.remove_user("vera").unwrap();
    // Now sam is the only owner, so sam is protected in turn.
    r.remove_user("sam").unwrap_err();
}

fn put(r: &mut Repo, p: ProjectId, line: &str, files: &[(&str, &[u8])], msg: &str) -> Hash {
    let m = manifest(r, files);
    r.commit(p, line, &m, by("A", msg)).unwrap()
}

fn tree_of(r: &Repo, snap: &Hash) -> Vec<(String, Vec<u8>)> {
    let m = r.manifest_of(snap).unwrap();
    m.entries()
        .iter()
        .map(|e| {
            let mut data = Vec::new();
            crate::store::write_file(r.blobs(), &e.chunks, &mut data).unwrap();
            (e.path.clone(), data)
        })
        .collect()
}

fn t(files: &[(&str, &str)]) -> Vec<(String, Vec<u8>)> {
    files
        .iter()
        .map(|(p, d)| (p.to_string(), d.as_bytes().to_vec()))
        .collect()
}

#[test]
fn fast_forward_and_up_to_date() {
    let (_d, mut r) = repo();
    let p = r.create_project("album").unwrap();
    let v1 = put(&mut r, p, MAIN_LINE, &[("a", b"1")], "v1");
    r.fork_line(p, MAIN_LINE, "alt").unwrap();
    let v2 = put(&mut r, p, "alt", &[("a", b"2")], "alt v2");
    let before = r.all_snapshot_ids().unwrap().len();

    let pv = r.merge_preview(p, MAIN_LINE, "alt").unwrap();
    assert_eq!(
        (pv.state, pv.ours, pv.theirs),
        (MergeState::FastForward, Some(v1), v2)
    );

    let out = r
        .apply_merge(p, MAIN_LINE, "alt", &HashMap::new(), by("A", "ignored"))
        .unwrap();
    assert!(out.fast_forward);
    assert_eq!(out.snapshot, v2);
    assert_eq!(r.line_head(p, MAIN_LINE).unwrap(), Some(v2));
    assert_eq!(
        r.all_snapshot_ids().unwrap().len(),
        before,
        "a fast-forward creates no snapshot"
    );

    assert_eq!(
        r.merge_preview(p, MAIN_LINE, "alt").unwrap().state,
        MergeState::UpToDate
    );
    assert!(matches!(
        r.apply_merge(
            p,
            MAIN_LINE,
            "alt",
            &HashMap::new(),
            CommitInfo {
                author: "A",
                message: "x"
            }
        ),
        Err(RepoError::Invalid(_))
    ));
    assert_eq!(
        r.merge_preview(p, "alt", MAIN_LINE).unwrap().state,
        MergeState::UpToDate
    );
}

#[test]
fn cannot_fast_forward_a_line_that_has_its_own_changes() {
    let (_d, mut r) = repo();
    let p = r.create_project("album").unwrap();
    put(&mut r, p, MAIN_LINE, &[("a", b"1")], "v1");
    r.fork_line(p, MAIN_LINE, "alt").unwrap();
    let alt = put(&mut r, p, "alt", &[("a", b"2")], "alt");
    put(&mut r, p, MAIN_LINE, &[("a", b"3")], "main");
    assert!(matches!(
        r.fast_forward(p, MAIN_LINE, &alt),
        Err(RepoError::Invalid(_))
    ));
}

#[test]
fn clean_diverged_merge_takes_each_sides_changes() {
    let (_d, mut r) = repo();
    let p = r.create_project("album").unwrap();
    let base = put(&mut r, p, MAIN_LINE, &[("a", b"1"), ("b", b"1")], "base");
    r.fork_line(p, MAIN_LINE, "alt").unwrap();
    let main2 = put(
        &mut r,
        p,
        MAIN_LINE,
        &[("a", b"main-edit"), ("b", b"1"), ("m", b"main-new")],
        "main",
    );
    let alt2 = put(
        &mut r,
        p,
        "alt",
        &[("a", b"1"), ("b", b"alt-edit"), ("x", b"alt-new")],
        "alt",
    );

    let pv = r.merge_preview(p, MAIN_LINE, "alt").unwrap();
    assert_eq!(pv.state, MergeState::Diverged);
    assert_eq!(pv.base, Some(base));
    assert_empty!(pv.conflicts);
    let auto: Vec<_> = pv.auto.iter().map(|c| (c.path.as_str(), &c.kind)).collect();
    assert_eq!(auto, [("b", &AutoKind::Modified), ("x", &AutoKind::Added)]);

    let out = r
        .apply_merge(
            p,
            MAIN_LINE,
            "alt",
            &HashMap::new(),
            by("Alex", "merge alt"),
        )
        .unwrap();
    assert!(!out.fast_forward);
    let info = r.snapshot(&out.snapshot).unwrap().snapshot;
    assert_eq!(
        info.parents,
        vec![main2, alt2],
        "two parents: ours first, then theirs"
    );
    assert_eq!(r.line_head(p, MAIN_LINE).unwrap(), Some(out.snapshot));
    assert_eq!(
        tree_of(&r, &out.snapshot),
        t(&[
            ("a", "main-edit"),
            ("b", "alt-edit"),
            ("m", "main-new"),
            ("x", "alt-new")
        ])
    );
    assert_eq!(r.line_head(p, "alt").unwrap(), Some(alt2));
    assert_eq!(r.log(p, MAIN_LINE).unwrap().len(), 4);

    // Everything downstream copes with two-parent snapshots.
    assert!(verify(&r, None).unwrap().is_ok());
    let plan = gc_plan(&r, std::time::Duration::ZERO).unwrap();
    assert!(
        plan.garbage.is_empty(),
        "nothing reachable through the merge may be collected"
    );
}

#[test]
fn already_merged_changes_do_not_conflict_again() {
    let (_d, mut r) = repo();
    let p = r.create_project("album").unwrap();
    put(&mut r, p, MAIN_LINE, &[("a", b"1")], "base");
    r.fork_line(p, MAIN_LINE, "alt").unwrap();
    put(&mut r, p, MAIN_LINE, &[("a", b"1"), ("m", b"m")], "main");
    let alt2 = put(&mut r, p, "alt", &[("a", b"alt-edit")], "alt 2");
    r.apply_merge(p, MAIN_LINE, "alt", &HashMap::new(), by("A", "first merge"))
        .unwrap();

    // alt moves on; only the new change should show up (the base is alt2, not the original).
    let alt3 = put(
        &mut r,
        p,
        "alt",
        &[("a", b"alt-edit"), ("n", b"n")],
        "alt 3",
    );
    let pv = r.merge_preview(p, MAIN_LINE, "alt").unwrap();
    assert_eq!(pv.state, MergeState::Diverged);
    assert_eq!(pv.base, Some(alt2));
    assert_empty!(pv.conflicts);
    assert_eq!(
        pv.auto.iter().map(|c| c.path.as_str()).collect::<Vec<_>>(),
        ["n"]
    );
    let out = r
        .apply_merge(
            p,
            MAIN_LINE,
            "alt",
            &HashMap::new(),
            by("A", "second merge"),
        )
        .unwrap();
    assert_eq!(r.snapshot(&out.snapshot).unwrap().snapshot.parents[1], alt3);
    assert_eq!(
        tree_of(&r, &out.snapshot),
        t(&[("a", "alt-edit"), ("m", "m"), ("n", "n")])
    );
}

#[test]
fn conflicts_need_a_decision_for_every_file() {
    let (_d, mut r) = repo();
    let p = r.create_project("album").unwrap();
    put(
        &mut r,
        p,
        MAIN_LINE,
        &[
            ("song.wav", b"v0"),
            ("gone.txt", b"keep?"),
            ("same.txt", b"s"),
        ],
        "base",
    );
    r.fork_line(p, MAIN_LINE, "alt").unwrap();
    // main: edits song, edits gone.txt, adds both.txt
    put(
        &mut r,
        p,
        MAIN_LINE,
        &[
            ("song.wav", b"main-take"),
            ("gone.txt", b"edited on main"),
            ("same.txt", b"s"),
            ("both.txt", b"main-both"),
        ],
        "main",
    );
    // alt: edits song differently, deletes gone.txt, adds both.txt differently
    put(
        &mut r,
        p,
        "alt",
        &[
            ("song.wav", b"alt-take"),
            ("same.txt", b"s"),
            ("both.txt", b"alt-both"),
        ],
        "alt",
    );

    let pv = r.merge_preview(p, MAIN_LINE, "alt").unwrap();
    let paths: Vec<&str> = pv.conflicts.iter().map(|c| c.path.as_str()).collect();
    assert_eq!(paths, ["both.txt", "gone.txt", "song.wav"]);
    assert!(pv.conflicts[1].theirs.is_none(), "deleted on their side");

    let head = r.line_head(p, MAIN_LINE).unwrap();
    let mut res = HashMap::new();
    res.insert("song.wav".to_owned(), Resolution::Theirs);
    let err = r
        .apply_merge(p, MAIN_LINE, "alt", &res, by("A", "m"))
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("2 conflicting") && err.contains("both.txt") && err.contains("gone.txt"),
        "{err}"
    );
    assert_eq!(r.line_head(p, MAIN_LINE).unwrap(), head);

    res.insert("gone.txt".to_owned(), Resolution::Theirs); // accept the deletion
    res.insert("both.txt".to_owned(), Resolution::Both);
    let out = r
        .apply_merge(p, MAIN_LINE, "alt", &res, by("A", "resolved"))
        .unwrap();
    assert_eq!(
        tree_of(&r, &out.snapshot),
        t(&[
            ("both (from alt).txt", "alt-both"),
            ("both.txt", "main-both"),
            ("same.txt", "s"),
            ("song.wav", "alt-take")
        ])
    );
}

#[test]
fn keep_ours_and_keep_both_when_the_other_side_deleted() {
    let (_d, mut r) = repo();
    let p = r.create_project("album").unwrap();
    put(
        &mut r,
        p,
        MAIN_LINE,
        &[("x", b"base"), ("y", b"base")],
        "base",
    );
    r.fork_line(p, MAIN_LINE, "alt").unwrap();
    put(
        &mut r,
        p,
        MAIN_LINE,
        &[("x", b"main"), ("y", b"main")],
        "main",
    );
    put(&mut r, p, "alt", &[], "alt deletes both");
    let res: HashMap<_, _> = [
        ("x".to_owned(), Resolution::Ours),
        ("y".to_owned(), Resolution::Both),
    ]
    .into();
    let out = r
        .apply_merge(p, MAIN_LINE, "alt", &res, by("A", "m"))
        .unwrap();
    assert_eq!(
        tree_of(&r, &out.snapshot),
        t(&[("x", "main"), ("y", "main")]),
        "nothing to copy when they deleted it"
    );
}

#[test]
fn identical_changes_on_both_sides_are_not_conflicts() {
    let (_d, mut r) = repo();
    let p = r.create_project("album").unwrap();
    put(&mut r, p, MAIN_LINE, &[("a", b"1")], "base");
    r.fork_line(p, MAIN_LINE, "alt").unwrap();
    put(
        &mut r,
        p,
        MAIN_LINE,
        &[("a", b"same-edit"), ("new", b"same-new")],
        "main",
    );
    put(
        &mut r,
        p,
        "alt",
        &[
            ("a", b"same-edit"),
            ("new", b"same-new"),
            ("only-alt", b"x"),
        ],
        "alt",
    );
    let pv = r.merge_preview(p, MAIN_LINE, "alt").unwrap();
    assert!(
        pv.conflicts.is_empty(),
        "same content on both sides dedups, it doesn't conflict"
    );
    assert_eq!(pv.auto.len(), 1);
}

#[test]
fn conflict_copy_names() {
    let none = HashSet::new();
    assert_eq!(
        conflict_copy_name("mix.wav", "alt", &none),
        "mix (from alt).wav"
    );
    assert_eq!(
        conflict_copy_name("a/b/mix.wav", "alt", &none),
        "a/b/mix (from alt).wav"
    );
    assert_eq!(
        conflict_copy_name("README", "alt", &none),
        "README (from alt)"
    );
    assert_eq!(
        conflict_copy_name(".hidden", "alt", &none),
        ".hidden (from alt)"
    );
    assert_eq!(
        conflict_copy_name("v1.2.final.wav", "alt", &none),
        "v1.2.final (from alt).wav"
    );
    assert_eq!(
        conflict_copy_name("a/mix.wav", "sam/night: 2", &none),
        "a/mix (from sam-night- 2).wav",
        "a line name with a slash must not make a folder"
    );
    let taken: HashSet<String> = [
        "mix (from alt).wav".to_owned(),
        "mix (from alt 2).wav".to_owned(),
    ]
    .into();
    assert_eq!(
        conflict_copy_name("mix.wav", "alt", &taken),
        "mix (from alt 3).wav"
    );
}

#[test]
fn three_way_without_a_common_ancestor() {
    let (_d, r) = repo();
    let ours = manifest(
        &r,
        &[("same", b"s"), ("differs", b"mine"), ("only-ours", b"o")],
    );
    let theirs = manifest(
        &r,
        &[
            ("same", b"s"),
            ("differs", b"theirs"),
            ("only-theirs", b"t"),
        ],
    );
    let out = three_way(None, &ours, &theirs);
    assert_eq!(
        out.conflicts
            .iter()
            .map(|c| c.path.as_str())
            .collect::<Vec<_>>(),
        ["differs"]
    );
    let merged: Vec<&str> = out.merged.iter().map(|e| e.path.as_str()).collect();
    assert_eq!(merged, ["only-ours", "only-theirs", "same"]);
}

#[test]
fn merge_base_is_none_across_unrelated_histories() {
    let (_d, mut r) = repo();
    let a = r.create_project("a").unwrap();
    let b = r.create_project("b").unwrap();
    let sa = put(&mut r, a, MAIN_LINE, &[("x", b"1")], "a");
    let sb = put(&mut r, b, MAIN_LINE, &[("y", b"2")], "b");
    assert_eq!(r.merge_base(&sa, &sb).unwrap(), None);
    assert_eq!(r.merge_base(&sa, &sa).unwrap(), Some(sa));
    assert!(!r.is_ancestor(&sa, &sb).unwrap());
}

#[test]
fn merging_a_foreign_snapshot_id_is_refused() {
    let (_d, mut r) = repo();
    let a = r.create_project("a").unwrap();
    let b = r.create_project("b").unwrap();
    put(&mut r, a, MAIN_LINE, &[("x", b"1")], "a");
    let sb = put(&mut r, b, MAIN_LINE, &[("y", b"2")], "b");
    assert!(matches!(
        r.merge_preview(a, MAIN_LINE, &sb.to_hex()),
        Err(RepoError::NotFound(_))
    ));
}

#[test]
fn merge_checks_out_to_real_files() {
    let (d, mut r) = repo();
    let p = r.create_project("album").unwrap();
    put(&mut r, p, MAIN_LINE, &[("a", b"1")], "base");
    r.fork_line(p, MAIN_LINE, "alt").unwrap();
    put(&mut r, p, MAIN_LINE, &[("a", b"1"), ("m", b"m")], "main");
    put(&mut r, p, "alt", &[("a", b"1"), ("x", b"x")], "alt");
    let out = r
        .apply_merge(p, MAIN_LINE, "alt", &HashMap::new(), by("A", "m"))
        .unwrap();
    let dest = d.path().join("restored");
    checkout(&r, &out.snapshot, &dest).unwrap();
    let mut names: Vec<String> = fs::read_dir(&dest)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(names, ["a", "m", "x"]);
}

#[test]
fn log_lists_children_before_parents_even_within_one_second() {
    // The test clock is fixed, so every snapshot here has the same timestamp.
    let (_d, mut r) = repo();
    let p = r.create_project("album").unwrap();
    let base = put(&mut r, p, MAIN_LINE, &[("a", b"1")], "base");
    r.fork_line(p, MAIN_LINE, "alt").unwrap();
    let m2 = put(&mut r, p, MAIN_LINE, &[("a", b"1"), ("m", b"m")], "main 2");
    let a2 = put(&mut r, p, "alt", &[("a", b"1"), ("x", b"x")], "alt 2");
    let merged = r
        .apply_merge(p, MAIN_LINE, "alt", &HashMap::new(), by("A", "merge"))
        .unwrap()
        .snapshot;

    let order: Vec<Hash> = r
        .log(p, MAIN_LINE)
        .unwrap()
        .into_iter()
        .map(|i| i.id)
        .collect();
    assert_eq!(order.len(), 4);
    let pos = |h: &Hash| order.iter().position(|x| x == h).unwrap();
    assert_eq!(order[0], merged, "the merge is listed first");
    assert!(pos(&merged) < pos(&m2) && pos(&merged) < pos(&a2));
    assert!(pos(&m2) < pos(&base) && pos(&a2) < pos(&base));
    assert_eq!(order[3], base, "the root is last");
    assert_eq!(
        order,
        r.log(p, MAIN_LINE)
            .unwrap()
            .into_iter()
            .map(|i| i.id)
            .collect::<Vec<_>>()
    );
}

fn chunk_ids(r: &Repo, m: &Manifest) -> Vec<Hash> {
    let _ = r;
    m.entries().iter().flat_map(|e| e.chunks.clone()).collect()
}

#[test]
fn deleting_a_project_removes_its_history_but_never_touches_objects() {
    let (_d, mut r) = repo();
    let p = r.create_project("album").unwrap();
    let m1 = manifest(&r, &[("a.txt", b"one"), ("b.txt", b"shared")]);
    r.commit(p, MAIN_LINE, &m1, by("Alex", "first")).unwrap();
    let keep = r.create_project("other").unwrap();
    let m2 = manifest(&r, &[("b.txt", b"shared")]);
    r.commit(keep, MAIN_LINE, &m2, by("Alex", "kept")).unwrap();
    let before = object_count(&r);

    let plan = r.plan_delete_project(p).unwrap();
    assert_eq!(plan.snapshots_removed, 1);
    assert_eq!(r.projects().unwrap().len(), 2);

    let done = r.delete_project(Confirmed::for_test(p)).unwrap();
    assert_eq!(done, plan, "the plan is what happens");
    assert!(r.project_id("album").is_err());
    assert_eq!(r.projects().unwrap().len(), 1);
    assert_eq!(object_count(&r), before, "deleting never removes files");

    // gc then reclaims exactly what only the deleted project used, and none of what is shared.
    let gc = gc_plan(&r, Duration::ZERO).unwrap();
    let garbage: std::collections::HashSet<Hash> = gc.garbage.iter().map(|(h, _)| *h).collect();
    let unique = chunk_ids(&r, &m1)
        .into_iter()
        .filter(|c| !chunk_ids(&r, &m2).contains(c))
        .collect::<Vec<_>>();
    assert_not_empty!(unique);
    assert!(unique.iter().all(|c| garbage.contains(c)));
    assert!(chunk_ids(&r, &m2).iter().all(|c| !garbage.contains(c)));
    assert!(verify(&r, None).unwrap().is_ok());
}

#[test]
fn deleting_the_origin_keeps_every_fork_whole() {
    let (_d, mut r) = repo();
    let a = r.create_project("origin").unwrap();
    let m1 = manifest(&r, &[("song.wav", b"take one"), ("keep.txt", b"k")]);
    let s1 = r.commit(a, MAIN_LINE, &m1, by("Alex", "one")).unwrap();
    let m2 = manifest(&r, &[("song.wav", b"take two"), ("keep.txt", b"k")]);
    let s2 = r.commit(a, MAIN_LINE, &m2, by("Alex", "two")).unwrap();
    let m3 = manifest(&r, &[("song.wav", b"take three"), ("keep.txt", b"k")]);
    r.commit(a, MAIN_LINE, &m3, by("Alex", "three (not forked)"))
        .unwrap();

    // A chain of forks: origin -> b (at s2) -> c (at b's head, after b adds its own version).
    let b = r.fork_project(a, &s2.to_hex(), "fork-b").unwrap();
    let mb = manifest(&r, &[("song.wav", b"b's take"), ("keep.txt", b"k")]);
    let sb = r.commit(b, MAIN_LINE, &mb, by("Bea", "b adds")).unwrap();
    let c = r.fork_project(b, &sb.to_hex(), "fork-c").unwrap();

    let plan = r.delete_project(Confirmed::for_test(a)).unwrap();
    assert_eq!(plan.snapshots_kept, 2, "s1 and s2 are history of the forks");
    assert_eq!(plan.snapshots_removed, 1, "only the unforked 'three' goes");

    let log_b: Vec<_> = r.log(b, MAIN_LINE).unwrap().iter().map(|s| s.id).collect();
    assert_eq!(log_b, vec![sb, s2, s1]);
    assert_eq!(r.log(c, MAIN_LINE).unwrap().len(), 3);
    assert!(verify(&r, Some(b)).unwrap().is_ok());
    assert!(verify(&r, Some(c)).unwrap().is_ok());
    assert!(verify(&r, None).unwrap().is_ok());
    assert_eq!(r.manifest_of(&s1).unwrap().entries().len(), 2);

    // Nothing any fork needs is garbage; only the unforked version's own bytes are.
    let gc = gc_plan(&r, Duration::ZERO).unwrap();
    let garbage: std::collections::HashSet<Hash> = gc.garbage.iter().map(|(h, _)| *h).collect();
    for m in [&m1, &m2, &mb] {
        assert!(chunk_ids(&r, m).iter().all(|c| !garbage.contains(c)));
    }
    assert!(chunk_ids(&r, &m3).iter().any(|c| garbage.contains(c)));

    r.delete_project(Confirmed::for_test(b)).unwrap();
    assert_eq!(r.log(c, MAIN_LINE).unwrap().len(), 3);
    r.delete_project(Confirmed::for_test(c)).unwrap();
    assert_empty!(r.projects().unwrap());
    r.create_project("origin").unwrap();
}

#[test]
fn deleting_a_fork_leaves_its_origin_alone() {
    let (_d, mut r) = repo();
    let a = r.create_project("origin").unwrap();
    let m = manifest(&r, &[("a.txt", b"x")]);
    let s = r.commit(a, MAIN_LINE, &m, by("Alex", "one")).unwrap();
    let f = r.fork_project(a, &s.to_hex(), "fork").unwrap();
    let plan = r.delete_project(Confirmed::for_test(f)).unwrap();
    assert_eq!((plan.snapshots_removed, plan.snapshots_kept), (0, 0));
    assert_eq!(r.log(a, MAIN_LINE).unwrap().len(), 1);
    assert!(verify(&r, None).unwrap().is_ok());
}

#[test]
fn deleting_an_empty_or_unknown_project() {
    let (_d, mut r) = repo();
    let p = r.create_project("empty").unwrap();
    let plan = r.delete_project(Confirmed::for_test(p)).unwrap();
    assert_eq!((plan.snapshots_removed, plan.snapshots_kept), (0, 0));
    assert!(matches!(
        r.delete_project(Confirmed::for_test(p)),
        Err(RepoError::NotFound(_))
    ));
}

#[test]
fn tokens_are_capped_per_user_and_expired_ones_make_room() {
    let (_d, mut r) = repo(); // clock is fixed at 1_700_000_000
    r.create_user("alex", "$argon2id$stub").unwrap();
    let uid = r.user_by_name("alex").unwrap().unwrap().id;
    let now = r.now();
    for i in 0..MAX_TOKENS_PER_USER {
        r.create_api_token(uid, &format!("hash{i}"), "laptop", now + 1000)
            .unwrap();
    }
    assert!(matches!(
        r.create_api_token(uid, "one-too-many", "laptop", now + 1000),
        Err(RepoError::Invalid(_))
    ));
    assert_eq!(r.list_api_tokens(uid).unwrap().len(), 50);

    r.create_user_with_role("sam", "$argon2id$stub", Role::Member)
        .unwrap();
    let sam = r.user_by_name("sam").unwrap().unwrap().id;
    r.create_api_token(sam, "sams", "phone", now + 1000)
        .unwrap();

    // Revoking frees a slot; expired tokens are swept when a new one is minted.
    let first = r.list_api_tokens(uid).unwrap().last().unwrap().id;
    assert!(r.revoke_api_token(uid, first).unwrap());
    r.create_api_token(uid, "fits-now", "laptop", now + 1000)
        .unwrap();
    assert!(
        !r.revoke_api_token(sam, first).unwrap(),
        "not someone else's"
    );
}

#[test]
fn token_lookup_honours_expiry_and_only_touches_last_used_occasionally() {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Arc;
    let clock = Arc::new(AtomicU64::new(1_700_000_000));
    let (_d, r) = repo();
    let c = clock.clone();
    let mut r = r.with_clock(move || c.load(Ordering::SeqCst));
    r.create_user("alex", "$argon2id$stub").unwrap();
    let uid = r.user_by_name("alex").unwrap().unwrap().id;
    r.create_api_token(uid, "h", "laptop", 1_700_000_000 + 3600)
        .unwrap();

    let owner = r.api_token_owner("h").unwrap().unwrap();
    assert_eq!((owner.user_id, owner.user.as_str()), (uid, "alex"));
    let used = r.list_api_tokens(uid).unwrap()[0].last_used;
    assert_eq!(used, Some(1_700_000_000));

    clock.store(1_700_000_010, Ordering::SeqCst); // within the throttle: no write
    r.api_token_owner("h").unwrap().unwrap();
    assert_eq!(r.list_api_tokens(uid).unwrap()[0].last_used, used);
    clock.store(1_700_000_100, Ordering::SeqCst); // past it: updated
    r.api_token_owner("h").unwrap().unwrap();
    assert_eq!(
        r.list_api_tokens(uid).unwrap()[0].last_used,
        Some(1_700_000_100)
    );

    clock.store(1_700_000_000 + 3600, Ordering::SeqCst); // exactly at expiry: gone
    assert!(r.api_token_owner("h").unwrap().is_none());
    assert!(r.api_token_owner("never-existed").unwrap().is_none());
}

#[test]
fn token_names_are_validated() {
    assert!(crate::repo::validate_token_name("Alex's laptop").is_ok());
    assert!(crate::repo::validate_token_name("日本語のノート").is_ok());
    for bad in ["", "   ", "a\nb", "a\0b", &"x".repeat(81)] {
        assert!(crate::repo::validate_token_name(bad).is_err(), "{bad:?}");
    }
}

fn manifest_chunks(r: &Repo, m: &Manifest, path: &str) -> HashSet<Hash> {
    let _ = r;
    m.entries()
        .iter()
        .filter(|e| e.path == path)
        .flat_map(|e| e.chunks.clone())
        .collect()
}

#[test]
fn archiving_hides_a_project_but_keeps_everything() {
    let (_d, mut r) = repo();
    let olga = member(&mut r, "olga");
    let p = r.create_project_owned("album", olga).unwrap();
    let m = manifest(&r, &[("a.txt", b"one")]);
    r.commit(p, MAIN_LINE, &m, by("Alex", "first")).unwrap();
    let before = object_count(&r);

    r.archive_project(p).unwrap();
    assert!(r.projects().unwrap().is_empty(), "hidden from the list");
    assert!(r.is_archived(p).unwrap());
    assert!(matches!(
        r.require("album", as_member(olga), Access::Viewer),
        Err(RepoError::Forbidden(m)) if m.contains("archived")
    ));
    assert!(r
        .require_incl_archived("album", as_member(olga), Access::Owner)
        .is_ok());
    let listed = r.archived_projects_for(as_member(olga)).unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].project.name, "album");
    assert_eq!(r.archived_projects_all().unwrap().len(), 1);
    assert!(matches!(
        r.create_project("album"),
        Err(RepoError::AlreadyExists(_))
    ));
    assert!(r.archive_project(p).is_err());
    // Nothing was removed, and gc still sees its history as reachable.
    assert_eq!(object_count(&r), before);
    assert_empty!(gc_plan(&r, Duration::ZERO).unwrap().garbage);

    r.restore_project(p).unwrap();
    assert_eq!(r.projects().unwrap().len(), 1);
    assert!(r.require("album", as_member(olga), Access::Owner).is_ok());
    assert!(r.restore_project(p).is_err());
    assert_eq!(r.log(p, MAIN_LINE).unwrap().len(), 1, "history intact");
}

#[test]
fn permanent_delete_frees_only_what_nothing_else_reaches() {
    let (_d, mut r) = repo();
    let p = r.create_project("album").unwrap();
    let m1 = manifest(
        &r,
        &[("a.txt", b"only mine"), ("b.txt", b"shared with live")],
    );
    r.commit(p, MAIN_LINE, &m1, by("Alex", "first")).unwrap();
    let live = r.create_project("live").unwrap();
    let m2 = manifest(&r, &[("b.txt", b"shared with live")]);
    r.commit(live, MAIN_LINE, &m2, by("Alex", "kept")).unwrap();

    let (plan, freed) = r
        .delete_project_and_reclaim(Confirmed::for_test(p), &Default::default(), Duration::ZERO)
        .unwrap();
    assert_eq!(plan.snapshots_removed, 1);
    assert!(freed.objects_removed > 0 && freed.bytes_freed > 0);
    assert!(freed.skipped.is_none());
    for c in chunk_ids(&r, &m2) {
        assert!(r.blobs().has(&c).unwrap(), "shared chunk must survive");
    }
    assert!(r
        .manifest_of(&r.line_head(live, MAIN_LINE).unwrap().unwrap())
        .is_ok());
    assert_empty!(gc_plan(&r, Duration::ZERO).unwrap().garbage);
}

#[test]
fn permanent_delete_keeps_what_an_archived_project_or_a_staged_upload_needs() {
    let (_d, mut r) = repo();
    let p = r.create_project("album").unwrap();
    let m1 = manifest(
        &r,
        &[
            ("a.txt", b"mine"),
            ("b.txt", b"also archived"),
            ("c.txt", b"staged"),
        ],
    );
    r.commit(p, MAIN_LINE, &m1, by("Alex", "first")).unwrap();
    let old = r.create_project("old").unwrap();
    let m2 = manifest(&r, &[("b.txt", b"also archived")]);
    r.commit(old, MAIN_LINE, &m2, by("Alex", "x")).unwrap();
    r.archive_project(old).unwrap();
    let staged: std::collections::HashSet<Hash> = manifest_chunks(&r, &m1, "c.txt");

    r.delete_project_and_reclaim(Confirmed::for_test(p), &staged, Duration::ZERO)
        .unwrap();
    for c in chunk_ids(&r, &m2).into_iter().chain(staged) {
        assert!(r.blobs().has(&c).unwrap());
    }
    assert!(r.restore_project(old).is_ok());
}

#[test]
fn permanent_delete_leaves_young_objects_for_gc() {
    let (_d, mut r) = repo();
    let p = r.create_project("album").unwrap();
    let m = manifest(&r, &[("a.txt", b"fresh")]);
    r.commit(p, MAIN_LINE, &m, by("Alex", "first")).unwrap();
    let (_, freed) = r
        .delete_project_and_reclaim(
            Confirmed::for_test(p),
            &Default::default(),
            Duration::from_secs(3600),
        )
        .unwrap();
    assert_eq!(freed.objects_removed, 0);
    assert!(freed.too_young > 0);
    for c in chunk_ids(&r, &m) {
        assert!(r.blobs().has(&c).unwrap(), "young files stay for gc");
    }
}

fn paths_of(r: &Repo, snap: &Hash) -> Vec<String> {
    r.manifest_of(snap)
        .unwrap()
        .entries()
        .iter()
        .map(|e| e.path.clone())
        .collect()
}

fn no_protect() -> HashSet<Hash> {
    HashSet::new()
}

/// v1 has no `dir`, v2 adds it, v3 removed it again locally.
fn purge_fixture(r: &mut Repo) -> (ProjectId, Manifest, [Hash; 3]) {
    let p = r.create_project("album").unwrap();
    let m1 = manifest(r, &[("a.txt", b"alpha"), ("c.txt", b"gamma")]);
    let m2 = manifest(
        r,
        &[
            ("a.txt", b"alpha"),
            ("c.txt", b"gamma"),
            ("dir/b.wav", b"SECRET-b"),
            ("dir/sub/d.wav", b"SECRET-d"),
        ],
    );
    let m3 = manifest(
        r,
        &[("a.txt", b"alpha"), ("c.txt", b"gamma"), ("e.txt", b"echo")],
    );
    let v1 = r.commit(p, MAIN_LINE, &m1, by("Alex", "one")).unwrap();
    let v2 = r.commit(p, MAIN_LINE, &m2, by("Alex", "two")).unwrap();
    let v3 = r.commit(p, MAIN_LINE, &m3, by("Alex", "three")).unwrap();
    (p, m2, [v1, v2, v3])
}

#[test]
fn purge_erases_paths_from_every_version_and_frees_only_their_files() {
    let (_d, mut r) = repo();
    let (p, m2, [v1, v2, v3]) = purge_fixture(&mut r);
    let secret = manifest_chunks(&r, &m2, "dir/b.wav");
    let secret2 = manifest_chunks(&r, &m2, "dir/sub/d.wav");
    let m3_chunks: HashSet<Hash> = r
        .manifest_of(&v3)
        .unwrap()
        .entries()
        .iter()
        .flat_map(|e| e.chunks.clone())
        .collect();

    let plan = r.plan_purge(p, &["dir".into()], &no_protect()).unwrap();
    assert_eq!(plan.files_matched, 2);
    assert_eq!(plan.versions_containing, 1, "only v2 had them");
    assert_eq!(
        plan.versions_rewritten, 2,
        "v2, and v3 built on it; v1 is untouched"
    );
    assert_eq!(plan.lines_updated, 1);
    assert_eq!(plan.versions_removed, 2);
    assert!(plan.bytes_freed > 0 && plan.held_by_projects.is_empty());
    assert_eq!(r.line_head(p, MAIN_LINE).unwrap(), Some(v3));
    assert!(secret.iter().all(|c| r.blobs().has(c).unwrap()));

    let (done_plan, done) = r
        .purge(
            Confirmed::for_test(p),
            &["dir/".into()],
            &no_protect(),
            Duration::ZERO,
        )
        .unwrap();
    assert_eq!(done_plan.versions_rewritten, plan.versions_rewritten);
    assert_eq!(done.objects_removed, plan.objects_freed);
    assert_eq!(done.bytes_freed, plan.bytes_freed);

    let head = r.line_head(p, MAIN_LINE).unwrap().unwrap();
    assert_ne!(head, v3, "history was rewritten");
    let hist = r.log(p, MAIN_LINE).unwrap();
    assert_eq!(hist.len(), 3, "still three versions, same messages");
    let msgs: Vec<_> = hist.iter().map(|s| s.snapshot.message.clone()).collect();
    assert_eq!(msgs, ["three", "two", "one"]);
    assert_eq!(
        hist[2].id, v1,
        "a version that never had the files keeps its id"
    );
    for s in &hist {
        assert!(
            paths_of(&r, &s.id).iter().all(|p| !p.starts_with("dir/")),
            "{:?}",
            s.id
        );
    }
    assert_eq!(paths_of(&r, &head), ["a.txt", "c.txt", "e.txt"]);
    assert_eq!(hist[0].snapshot.parents, vec![hist[1].id]);
    assert_eq!(hist[1].snapshot.parents, vec![v1]);
    assert!(r.snapshot(&v2).is_err() && r.snapshot(&v3).is_err());
    assert_eq!(r.resolve_alias(v3).unwrap(), head);
    assert_eq!(r.resolve_alias(v2).unwrap(), hist[1].id);
    assert!(secret
        .iter()
        .chain(&secret2)
        .all(|c| !r.blobs().has(c).unwrap()));
    assert!(m3_chunks.iter().all(|c| r.blobs().has(c).unwrap()));
    assert!(
        gc_plan(&r, Duration::ZERO).unwrap().garbage.is_empty(),
        "nothing left to collect"
    );
    assert_eq!(done.unreferenced_files.len(), 2);
    assert_eq!(
        r.signatures_of(&head).unwrap().len(),
        2,
        "this node's Ed25519 and ML-DSA"
    );
}

/// As if the power went before the objects were freed: a second purge would find nothing to do.
#[test]
fn a_purge_cut_short_has_already_erased_the_notes_and_left_its_record() {
    let (_d, mut r) = repo();
    r.create_user("alex", "x").unwrap();
    let (user, _) = r.user_for_login("alex").unwrap().unwrap();
    let (p, m2, _) = purge_fixture(&mut r);
    let file = |m: &Manifest, path: &str| {
        let e = m.entries().iter().find(|e| e.path == path).unwrap();
        e.file_hash
    };
    let gone = file(&m2, "dir/b.wav");
    r.add_note(p, &gone, user, "alex", "the vocal take")
        .unwrap();
    let plan = r.plan_purge(p, &["dir".into()], &no_protect()).unwrap();
    r.write_rewritten_history(p, &plan).unwrap();

    let left: i64 = r
        .conn
        .query_row(
            "SELECT COUNT(*) FROM file_notes WHERE text != ''",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(left, 0);
    let recorded: i64 = r
        .conn
        .query_row("SELECT COUNT(*) FROM history_purges", [], |row| row.get(0))
        .unwrap();
    assert_eq!(recorded, 1);
}

#[test]
fn a_project_whose_owner_cannot_be_recorded_is_not_made_at_all() {
    let (_d, mut r) = repo();
    assert!(r
        .create_project_owned("orphan", UserId::for_test(999))
        .is_err());
    assert_empty!(r.projects().unwrap());
}

#[test]
fn purge_keeps_chunks_a_rewritten_but_unchanged_version_still_uses() {
    let (_d, mut r) = repo();
    let p = r.create_project("album").unwrap();
    let m1 = manifest(&r, &[("a.txt", b"alpha"), ("dir/b.wav", b"SHARED")]);
    let m2 = manifest(&r, &[("a.txt", b"alpha"), ("copy.wav", b"SHARED")]);
    r.commit(p, MAIN_LINE, &m1, by("Alex", "one")).unwrap();
    r.commit(p, MAIN_LINE, &m2, by("Alex", "two")).unwrap();
    let shared = manifest_chunks(&r, &m2, "copy.wav");

    r.purge(
        Confirmed::for_test(p),
        &["dir".into()],
        &no_protect(),
        Duration::ZERO,
    )
    .unwrap();

    let head = r.line_head(p, MAIN_LINE).unwrap().unwrap();
    assert_eq!(paths_of(&r, &head), ["a.txt", "copy.wav"]);
    assert!(
        shared.iter().all(|c| r.blobs().has(c).unwrap()),
        "the head's copy.wav shares its chunks with the purged file"
    );
}

#[test]
fn resolve_alias_reports_a_database_error_instead_of_no_alias() {
    let (_d, r) = repo();
    let id = Hash::of(b"some snapshot");
    assert_eq!(r.resolve_alias(id).unwrap(), id);
    r.conn
        .execute_batch("ALTER TABLE snapshot_aliases RENAME TO gone")
        .unwrap();
    assert!(r.resolve_alias(id).is_err());
}

#[test]
fn purge_matches_whole_path_components_only() {
    let (_d, mut r) = repo();
    let p = r.create_project("album").unwrap();
    let m = manifest(
        &r,
        &[
            ("dir/x.txt", b"1"),
            ("dir2/y.txt", b"2"),
            ("directory.txt", b"3"),
            ("dir.txt", b"4"),
        ],
    );
    r.commit(p, MAIN_LINE, &m, by("Alex", "v")).unwrap();
    r.purge(
        Confirmed::for_test(p),
        &["dir".into()],
        &no_protect(),
        Duration::ZERO,
    )
    .unwrap();
    let head = r.line_head(p, MAIN_LINE).unwrap().unwrap();
    assert_eq!(
        paths_of(&r, &head),
        ["dir.txt", "dir2/y.txt", "directory.txt"]
    );
    r.purge(
        Confirmed::for_test(p),
        &["dir.txt".into()],
        &no_protect(),
        Duration::ZERO,
    )
    .unwrap();
    let head = r.line_head(p, MAIN_LINE).unwrap().unwrap();
    assert_eq!(paths_of(&r, &head), ["dir2/y.txt", "directory.txt"]);
}

#[test]
fn purge_rejects_bad_input_and_does_nothing_when_nothing_matches() {
    let (_d, mut r) = repo();
    let (p, _, [_, _, v3]) = purge_fixture(&mut r);
    for bad in ["", "/", "  ", "../x", "a/../b"] {
        assert!(
            matches!(
                r.purge(
                    Confirmed::for_test(p),
                    &[bad.into()],
                    &no_protect(),
                    Duration::ZERO
                ),
                Err(RepoError::Invalid(_))
            ),
            "{bad:?}"
        );
    }
    assert!(r
        .purge(Confirmed::for_test(p), &[], &no_protect(), Duration::ZERO)
        .is_err());
    assert!(matches!(
        r.purge(
            Confirmed::for_test(p),
            &["nope".into()],
            &no_protect(),
            Duration::ZERO
        ),
        Err(RepoError::NotFound(_))
    ));
    assert!(r
        .plan_purge(p, &["nope".into()], &no_protect())
        .unwrap()
        .is_empty());
    assert_eq!(
        r.line_head(p, MAIN_LINE).unwrap(),
        Some(v3),
        "nothing changed"
    );
}

#[test]
fn purge_leaves_a_fork_alone_and_says_who_still_holds_the_files() {
    let (_d, mut r) = repo();
    let (p, m2, [_, v2, _]) = purge_fixture(&mut r);
    let secret = manifest_chunks(&r, &m2, "dir/b.wav");
    let fork = r.fork_project(p, &v2.to_hex(), "album-fork").unwrap();
    let fork_head = r.line_head(fork, MAIN_LINE).unwrap().unwrap();

    let plan = r.plan_purge(p, &["dir".into()], &no_protect()).unwrap();
    assert_eq!(plan.held_by_projects, ["album-fork"]);
    // Only the origin's own old version objects can go; the fork still reaches the files.
    assert!(plan.bytes_freed < 1000);
    r.purge(
        Confirmed::for_test(p),
        &["dir".into()],
        &no_protect(),
        Duration::ZERO,
    )
    .unwrap();

    assert_eq!(r.line_head(fork, MAIN_LINE).unwrap(), Some(fork_head));
    assert!(paths_of(&r, &fork_head).contains(&"dir/b.wav".to_string()));
    assert_eq!(r.log(fork, MAIN_LINE).unwrap().len(), 2);
    assert!(secret.iter().all(|c| r.blobs().has(c).unwrap()));
    let head = r.line_head(p, MAIN_LINE).unwrap().unwrap();
    assert!(!paths_of(&r, &head).iter().any(|x| x.starts_with("dir/")));
    let (_, done) = r
        .purge(
            Confirmed::for_test(fork),
            &["dir".into()],
            &no_protect(),
            Duration::ZERO,
        )
        .unwrap();
    assert!(done.bytes_freed > 0);
    assert!(secret.iter().all(|c| !r.blobs().has(c).unwrap()));
}

#[test]
fn purge_never_rewrites_a_mirrored_line() {
    let (_d, mut r) = repo();
    let (p, _, [_, v2, _]) = purge_fixture(&mut r);
    r.fork_line(p, &v2.to_hex(), "bob-mirror").unwrap();
    r.conn
        .execute(
            "UPDATE lines SET remote_peer = 'abc' WHERE name = 'bob-mirror'",
            [],
        )
        .unwrap();
    let plan = r.plan_purge(p, &["dir".into()], &no_protect()).unwrap();
    assert_eq!(plan.held_by_mirror_lines, ["bob-mirror"]);
    r.purge(
        Confirmed::for_test(p),
        &["dir".into()],
        &no_protect(),
        Duration::ZERO,
    )
    .unwrap();
    assert_eq!(
        r.line_head(p, "bob-mirror").unwrap(),
        Some(v2),
        "mirror untouched"
    );
    assert!(paths_of(&r, &v2).contains(&"dir/b.wav".to_string()));
    assert!(
        r.snapshot(&v2).is_ok(),
        "its history is kept for the mirror"
    );
}

#[test]
fn purge_rewrites_every_line_and_merge_parents() {
    let (_d, mut r) = repo();
    let (p, _, [v1, _, _]) = purge_fixture(&mut r);
    r.fork_line(p, &v1.to_hex(), "side").unwrap();
    let ms = manifest(
        &r,
        &[
            ("a.txt", b"alpha"),
            ("c.txt", b"gamma"),
            ("dir/z.wav", b"SECRET-z"),
        ],
    );
    let side = r.commit(p, "side", &ms, by("Alex", "side work")).unwrap();
    let mm = manifest(
        &r,
        &[
            ("a.txt", b"alpha"),
            ("dir/z.wav", b"SECRET-z"),
            ("e.txt", b"echo"),
        ],
    );
    let main_head = r.line_head(p, MAIN_LINE).unwrap().unwrap();
    let merged = r
        .commit_merge(p, MAIN_LINE, [main_head, side], &mm, by("Alex", "merge"))
        .unwrap();

    let plan = r.plan_purge(p, &["dir".into()], &no_protect()).unwrap();
    assert_eq!(plan.lines_updated, 2);
    r.purge(
        Confirmed::for_test(p),
        &["dir".into()],
        &no_protect(),
        Duration::ZERO,
    )
    .unwrap();
    let head = r.line_head(p, MAIN_LINE).unwrap().unwrap();
    let side_head = r.line_head(p, "side").unwrap().unwrap();
    assert_ne!(head, merged);
    assert_ne!(side_head, side);
    let info = r.snapshot(&head).unwrap();
    assert_eq!(info.snapshot.parents.len(), 2, "still a merge");
    assert!(info.snapshot.parents.contains(&side_head));
    for s in [&head, &side_head] {
        assert!(!paths_of(&r, s).iter().any(|x| x.starts_with("dir/")));
    }
    assert_empty!(gc_plan(&r, Duration::ZERO).unwrap().garbage);
}

#[test]
fn purge_keeps_protected_and_recent_objects() {
    let (_d, mut r) = repo();
    let (p, m2, _) = purge_fixture(&mut r);
    let staged = manifest_chunks(&r, &m2, "dir/b.wav");
    let other = manifest_chunks(&r, &m2, "dir/sub/d.wav");
    let (plan, done) = r
        .purge(
            Confirmed::for_test(p),
            &["dir".into()],
            &staged,
            Duration::ZERO,
        )
        .unwrap();
    assert!(
        staged.iter().all(|c| r.blobs().has(c).unwrap()),
        "staged upload chunks stay"
    );
    assert!(other.iter().all(|c| !r.blobs().has(c).unwrap()));
    assert!(done.objects_removed > 0 && plan.objects_freed == done.objects_removed);

    let (_d2, mut r2) = repo();
    let (p2, m, _) = purge_fixture(&mut r2);
    let recent = manifest_chunks(&r2, &m, "dir/b.wav");
    let (_, done) = r2
        .purge(
            Confirmed::for_test(p2),
            &["dir".into()],
            &no_protect(),
            Duration::from_secs(3600),
        )
        .unwrap();
    assert_eq!(done.objects_removed, 0);
    assert!(done.too_young > 0);
    assert!(
        recent.iter().all(|c| r2.blobs().has(c).unwrap()),
        "young files wait for gc"
    );
}

#[test]
fn purge_keeps_a_chunk_that_a_kept_file_shares() {
    let (_d, mut r) = repo();
    let p = r.create_project("album").unwrap();
    // The same bytes under two names: purging one must not break the other.
    let m = manifest(
        &r,
        &[
            ("keep/same.wav", b"identical bytes"),
            ("drop/same.wav", b"identical bytes"),
        ],
    );
    r.commit(p, MAIN_LINE, &m, by("Alex", "v")).unwrap();
    let shared = manifest_chunks(&r, &m, "drop/same.wav");
    r.purge(
        Confirmed::for_test(p),
        &["drop".into()],
        &no_protect(),
        Duration::ZERO,
    )
    .unwrap();
    assert!(shared.iter().all(|c| r.blobs().has(c).unwrap()));
    let head = r.line_head(p, MAIN_LINE).unwrap().unwrap();
    assert_eq!(paths_of(&r, &head), ["keep/same.wav"]);
}

#[test]
fn remove_paths_makes_a_new_version_and_keeps_the_old_ones() {
    let (_d, mut r) = repo();
    let (p, _, [_, v2, _]) = purge_fixture(&mut r);
    // The latest version has no `dir`, so there is nothing to remove there.
    assert!(matches!(
        r.remove_paths(p, MAIN_LINE, &["dir".into()], by("Alex", "x")),
        Err(RepoError::NotFound(_))
    ));
    let v4 = r
        .remove_paths(p, MAIN_LINE, &["e.txt".into()], by("Alex", "Removed e.txt"))
        .unwrap();
    assert_eq!(r.line_head(p, MAIN_LINE).unwrap(), Some(v4));
    assert_eq!(paths_of(&r, &v4), ["a.txt", "c.txt"]);
    assert_eq!(r.log(p, MAIN_LINE).unwrap().len(), 4);
    assert!(paths_of(&r, &v2).contains(&"dir/b.wav".to_string()));
    assert!(r
        .remove_paths(p, "nope", &["a.txt".into()], by("Alex", "x"))
        .is_err());
}

#[test]
fn webauthn_handle_is_stable_and_maps_back_to_the_user() {
    let (_d, mut r) = repo();
    r.create_user("alex", "$argon2id$fake").unwrap();
    let uid = r.user_for_login("alex").unwrap().unwrap().0;

    assert!(r.user_by_webauthn_handle("whatever").unwrap().is_none());
    let handle = r.ensure_webauthn_handle(uid).unwrap();
    assert_eq!(handle.len(), 32, "16 random bytes, hex");
    assert_eq!(r.ensure_webauthn_handle(uid).unwrap(), handle, "stable");

    let (found_id, name, role) = r.user_by_webauthn_handle(&handle).unwrap().unwrap();
    assert_eq!((found_id, name.as_str(), role), (uid, "alex", Role::Admin));

    // An invited-but-unfinished account (empty password) never resolves for login.
    r.add_pending_user("sam", Role::Member).unwrap();
    let sam = r.user_for_login("sam").unwrap().unwrap().0;
    let sam_handle = r.ensure_webauthn_handle(sam).unwrap();
    assert!(r.user_by_webauthn_handle(&sam_handle).unwrap().is_none());
}

#[test]
fn credential_crud_and_uniqueness() {
    let (_d, mut r) = repo();
    r.create_user("alex", "$argon2id$fake").unwrap();
    let uid = r.user_for_login("alex").unwrap().unwrap().0;

    assert_empty!(r.credentials_for_user(uid).unwrap());
    let id = r
        .add_credential(uid, "aabb", "{\"k\":1}", "iPhone", "localhost")
        .unwrap();
    assert!(matches!(
        r.add_credential(uid, "aabb", "{\"k\":2}", "again", "localhost"),
        Err(RepoError::AlreadyExists(_)),
    ));

    let creds = r.credentials_for_user(uid).unwrap();
    assert_eq!(creds.len(), 1);
    assert_eq!(creds[0].name, "iPhone");
    assert_eq!(creds[0].last_used, None);

    let stored = r.stored_passkeys_for_user(uid).unwrap();
    assert_eq!(stored[0].cred_id, "aabb");
    assert_eq!(stored[0].passkey_json, "{\"k\":1}");

    r.update_credential("aabb", "{\"k\":9}").unwrap();
    let stored = r.stored_passkeys_for_user(uid).unwrap();
    assert_eq!(stored[0].passkey_json, "{\"k\":9}");
    assert_eq!(
        r.credentials_for_user(uid).unwrap()[0].last_used,
        Some(1_700_000_000)
    );

    r.create_user("sam", "$argon2id$fake").unwrap();
    let sam = r.user_for_login("sam").unwrap().unwrap().0;
    assert!(
        !r.delete_credential(sam, id).unwrap(),
        "not sam's credential"
    );
    assert!(r.delete_credential(uid, id).unwrap());
    assert_empty!(r.credentials_for_user(uid).unwrap());
}

#[test]
fn a_passkey_counts_only_for_the_address_it_was_made_for() {
    let (_d, mut r) = repo();
    r.create_user("alex", "$argon2id$fake").unwrap();
    let uid = r.user_for_login("alex").unwrap().unwrap().0;
    assert!(!r.has_passkey_for(uid, "localhost").unwrap());

    r.add_credential(uid, "aa", "{}", "laptop", "studio.example.ts.net")
        .unwrap();
    assert!(r.has_passkey_for(uid, "studio.example.ts.net").unwrap());
    assert!(!r.has_passkey_for(uid, "localhost").unwrap());

    // A passkey stored before rp_id was recorded is a localhost one.
    r.conn
        .execute(
            "INSERT INTO webauthn_credentials (user_id, cred_id, passkey, name, created_at)
             VALUES (?1, 'bb', '{}', 'old', 0)",
            [uid],
        )
        .unwrap();
    assert!(r.has_passkey_for(uid, "localhost").unwrap());
}

#[test]
fn the_node_has_a_passkey_only_for_the_address_one_was_made_for() {
    let (_d, mut r) = repo();
    r.create_user("alex", "$argon2id$fake").unwrap();
    let uid = r.user_for_login("alex").unwrap().unwrap().0;
    assert!(!r.any_passkey_for("localhost").unwrap());

    r.add_credential(uid, "aa", "{}", "laptop", "studio.example.ts.net")
        .unwrap();
    assert!(r.any_passkey_for("studio.example.ts.net").unwrap());
    assert!(!r.any_passkey_for("localhost").unwrap());
}

#[test]
fn removing_a_user_removes_their_passkeys() {
    let (_d, mut r) = repo();
    r.create_user("alex", "$argon2id$fake").unwrap();
    // An admin so `alex` (also admin) can be removed without hitting the last-admin guard.
    r.create_user_with_role("boss", "$argon2id$fake", Role::Admin)
        .unwrap();
    let uid = r.user_for_login("alex").unwrap().unwrap().0;
    r.add_credential(uid, "cc", "{}", "key", "localhost")
        .unwrap();
    r.remove_user("alex").unwrap();
    // The id is freed; a fresh user with the same row id must not inherit old passkeys.
    assert_empty!(r.stored_passkeys_for_user(uid).unwrap());
}

#[test]
fn project_log_is_the_whole_graph_children_before_parents() {
    let (_d, mut r) = repo();
    let p = r.create_project("song").unwrap();
    let base = r
        .commit(p, MAIN_LINE, &manifest(&r, &[("a", b"1")]), by("t", "base"))
        .unwrap();
    r.fork_line(p, "main", "alt").unwrap();
    let m = r
        .commit(
            p,
            MAIN_LINE,
            &manifest(&r, &[("a", b"2")]),
            by("t", "main work"),
        )
        .unwrap();
    let a = r
        .commit(p, "alt", &manifest(&r, &[("a", b"3")]), by("t", "alt work"))
        .unwrap();

    assert_eq!(r.log(p, MAIN_LINE).unwrap().len(), 2);
    let all = r.project_log(p).unwrap();
    let ids: Vec<_> = all.iter().map(|i| i.id).collect();
    assert_eq!(ids.len(), 3);
    for id in [base, m, a] {
        assert_eq!(ids.iter().filter(|i| **i == id).count(), 1);
    }
    assert_eq!(*ids.last().unwrap(), base, "the shared ancestor comes last");
    let q = r.create_project("empty").unwrap();
    assert_empty!(r.project_log(q).unwrap());
}

fn manifest_with_dirs(repo: &Repo, files: &[(&str, &[u8])], dirs: &[&str]) -> Manifest {
    let base = manifest(repo, files);
    Manifest::with_dirs(
        base.entries().to_vec(),
        dirs.iter().map(|d| (*d).to_owned()).collect(),
    )
    .unwrap()
}

#[test]
fn checkout_recreates_empty_folders() {
    let (d, mut r) = repo();
    let p = r.create_project("album").unwrap();
    let m = manifest_with_dirs(&r, &[("a.txt", b"x")], &["Bounces", "Takes/Old"]);
    let snap = r
        .commit(p, MAIN_LINE, &m, by("Alex", "with folders"))
        .unwrap();
    let out = d.path().join("out");
    crate::repo::checkout(&r, &snap, &out).unwrap();
    assert!(out.join("a.txt").is_file());
    assert!(out.join("Bounces").is_dir());
    assert!(out.join("Takes/Old").is_dir());
    assert_eq!(std::fs::read_dir(out.join("Bounces")).unwrap().count(), 0);
}

#[test]
fn removing_and_purging_paths_keeps_other_empty_folders() {
    let (_d, mut r) = repo();
    let p = r.create_project("album").unwrap();
    let m = manifest_with_dirs(
        &r,
        &[("a.txt", b"x"), ("b.txt", b"y")],
        &["Bounces", "Gone/Sub"],
    );
    r.commit(p, MAIN_LINE, &m, by("Alex", "v1")).unwrap();
    let v2 = r
        .remove_paths(p, MAIN_LINE, &["b.txt".into()], by("Alex", "rm b"))
        .unwrap();
    assert_eq!(r.manifest_of(&v2).unwrap().dirs(), ["Bounces", "Gone/Sub"]);
    let v3 = r
        .remove_paths(p, MAIN_LINE, &["Gone".into()], by("Alex", "rm Gone"))
        .unwrap();
    assert_eq!(r.manifest_of(&v3).unwrap().dirs(), ["Bounces"]);
}

#[test]
fn merge_keeps_folders_either_side_added_unless_the_other_deleted_them() {
    let (_d, r) = repo();
    let base = manifest_with_dirs(&r, &[("a.txt", b"x")], &["Old", "Both"]);
    let ours = manifest_with_dirs(&r, &[("a.txt", b"x")], &["Old", "Both", "OursNew"]);
    let theirs = manifest_with_dirs(&r, &[("a.txt", b"x")], &["Both", "TheirsNew"]);
    let m = three_way(Some(&base), &ours, &theirs);
    // "Old" was deleted by them (we left it alone), so it goes; both new ones stay.
    assert_eq!(m.dirs, ["Both", "OursNew", "TheirsNew"]);
    // A folder that now has a file in it, or is a file's name, is no longer a separate folder.
    let files = vec![ManifestEntry {
        path: "OursNew".into(),
        ..base.entries()[0].clone()
    }];
    assert_eq!(
        crate::repo::fit_dirs(vec!["OursNew".into(), "Fine".into()], &files),
        ["Fine"]
    );
}

#[test]
fn the_creator_cannot_be_demoted_or_removed() {
    let (_d, mut r) = repo();
    let (olga, sam) = (member(&mut r, "olga"), member(&mut r, "sam"));
    let p = r.create_project_owned("olgas", olga).unwrap();
    r.set_member_by_id(p, sam, Access::Owner).unwrap();
    let demoted = r.set_member(p, "olga", Access::Editor).unwrap_err();
    assert!(
        demoted.to_string().contains("always stays its owner"),
        "{demoted}"
    );
    assert!(r.remove_member(p, "olga").is_err());
    r.set_member_by_id(p, sam, Access::Editor).unwrap();
    // projects from before the column existed (NULL) pin nobody
    let q = r.create_project("old").unwrap();
    r.set_member_by_id(q, sam, Access::Owner).unwrap();
    r.set_member_by_id(q, olga, Access::Owner).unwrap();
    r.set_member_by_id(q, sam, Access::Editor).unwrap();
}

#[test]
fn standing_says_where_a_line_was_merged_and_what_only_it_holds() {
    let (_d, mut r) = repo();
    let p = r.create_project("album").unwrap();
    put(&mut r, p, MAIN_LINE, &[("a", b"1")], "v1");
    r.fork_line(p, MAIN_LINE, "eddie").unwrap();
    put(&mut r, p, "eddie", &[("a", b"2")], "e1");
    put(&mut r, p, "eddie", &[("a", b"3")], "e2");

    let find = |r: &Repo, n: &str| {
        r.line_standings(p)
            .unwrap()
            .into_iter()
            .find(|l| l.name == n)
            .unwrap()
    };
    let e = find(&r, "eddie");
    assert_eq!((e.merged_into.clone(), e.only_here), (None, 2));

    r.apply_merge(p, MAIN_LINE, "eddie", &HashMap::new(), by("A", "m"))
        .unwrap();
    let e = find(&r, "eddie");
    assert_eq!(e.merged_into.as_deref(), Some(MAIN_LINE));
    assert_eq!(e.only_here, 0);
    assert!(
        find(&r, MAIN_LINE).merged_into.is_none(),
        "main is never reported as merged into anything"
    );
}

#[test]
fn delete_line_keeps_every_snapshot_and_object_and_restores() {
    let (_d, mut r) = repo();
    let p = r.create_project("album").unwrap();
    put(&mut r, p, MAIN_LINE, &[("a", b"1")], "v1");
    r.fork_line(p, MAIN_LINE, "idea").unwrap();
    let head = put(&mut r, p, "idea", &[("a", b"idea-only")], "i1");
    let (snaps, objs) = (r.all_snapshot_ids().unwrap(), object_count(&r));

    assert!(matches!(
        r.delete_line(p, MAIN_LINE, "A"),
        Err(RepoError::Invalid(_))
    ));
    r.delete_line(p, "idea", "A").unwrap();
    assert!(r.lines(p).unwrap().iter().all(|(n, _)| n != "idea"));
    assert_eq!(r.all_snapshot_ids().unwrap(), snaps, "no snapshot removed");
    assert_eq!(object_count(&r), objs, "no object removed");
    assert!(
        gc_plan(&r, Duration::ZERO).unwrap().garbage.is_empty(),
        "gc still sees the deleted line's versions as reachable"
    );

    let d = r.deleted_lines(p).unwrap();
    assert_eq!(
        (d.len(), d[0].name.as_str(), d[0].only_here),
        (1, "idea", 1)
    );
    assert_eq!(d[0].head, Some(head));
    assert_eq!(d[0].seconds_left, LINE_RETENTION_SECS);

    assert_eq!(r.restore_line(p, "idea", None).unwrap(), "idea");
    assert_eq!(r.line_head(p, "idea").unwrap(), Some(head));
    assert_empty!(r.deleted_lines(p).unwrap());
}

#[test]
fn restore_refuses_a_taken_name_but_accepts_another() {
    let (_d, mut r) = repo();
    let p = r.create_project("album").unwrap();
    put(&mut r, p, MAIN_LINE, &[("a", b"1")], "v1");
    r.fork_line(p, MAIN_LINE, "idea").unwrap();
    r.delete_line(p, "idea", "A").unwrap();
    r.fork_line(p, MAIN_LINE, "idea").unwrap();
    assert!(matches!(
        r.restore_line(p, "idea", None),
        Err(RepoError::AlreadyExists(_))
    ));
    assert_eq!(
        r.restore_line(p, "idea", Some("idea-old")).unwrap(),
        "idea-old"
    );
}

#[test]
fn deleted_lines_expire_after_fourteen_days_and_can_be_purged_early() {
    use std::sync::atomic::{AtomicU64, Ordering};
    let now = Arc::new(AtomicU64::new(1_700_000_000));
    let dir = TempDir::new().unwrap();
    let dd = DataDir::init(&dir.path().join("store")).unwrap();
    let c = now.clone();
    let mut r = Repo::open(&dd)
        .unwrap()
        .with_clock(move || c.load(Ordering::SeqCst));
    let p = r.create_project("album").unwrap();
    put(&mut r, p, MAIN_LINE, &[("a", b"1")], "v1");
    for n in ["old", "soon", "early"] {
        r.fork_line(p, MAIN_LINE, n).unwrap();
        r.delete_line(p, n, "A").unwrap();
    }
    r.purge_deleted_line(p, "early").unwrap();
    assert!(matches!(
        r.purge_deleted_line(p, "early"),
        Err(RepoError::NotFound(_))
    ));

    now.fetch_add(LINE_RETENTION_SECS - 1, Ordering::SeqCst);
    assert_eq!(
        r.deleted_lines(p).unwrap().len(),
        2,
        "one second short of 14 days"
    );
    now.fetch_add(1, Ordering::SeqCst);
    assert!(
        r.deleted_lines(p).unwrap().is_empty(),
        "hidden once expired"
    );
    assert!(matches!(
        r.restore_line(p, "old", None),
        Err(RepoError::NotFound(_))
    ));
    assert_eq!(r.purge_expired_lines().unwrap(), 2);
    assert!(
        gc_plan(&r, Duration::ZERO).unwrap().garbage.is_empty(),
        "purging a line deletes no versions"
    );
}

#[test]
fn a_files_history_holds_only_the_versions_that_changed_it() {
    let (_d, mut r) = repo();
    let p = r.create_project("album").unwrap();
    let v1 = put(
        &mut r,
        p,
        "main",
        &[("song.wav", b"a"), ("notes.txt", b"1")],
        "start",
    );
    put(
        &mut r,
        p,
        "main",
        &[("song.wav", b"a"), ("notes.txt", b"2")],
        "notes only",
    );
    let v3 = put(
        &mut r,
        p,
        "main",
        &[("song.wav", b"b"), ("notes.txt", b"2")],
        "new mix",
    );
    put(
        &mut r,
        p,
        "main",
        &[("song.wav", b"b"), ("notes.txt", b"3")],
        "notes again",
    );
    let v5 = put(&mut r, p, "main", &[("notes.txt", b"3")], "song removed");
    let ids = |path: &str| -> Vec<Hash> {
        let log = r.log(p, "main").unwrap();
        r.steps_of(log)
            .and_then(|s| s.touching(&Default::default(), r.blobs(), path))
            .unwrap()
            .into_iter()
            .map(|i| i.id)
            .collect()
    };
    assert_eq!(
        ids("song.wav"),
        vec![v5, v3, v1],
        "newest first, nothing else"
    );
    assert_eq!(ids("notes.txt").len(), 3, "added, then changed twice");
    assert_empty!(ids("never-there.wav"));
}

#[test]
fn a_folders_history_counts_changes_anywhere_inside_it_and_merges_count_once() {
    let (_d, mut r) = repo();
    let p = r.create_project("album").unwrap();
    let v1 = put(
        &mut r,
        p,
        "main",
        &[("stems/a.wav", b"a"), ("mix.wav", b"m")],
        "start",
    );
    put(
        &mut r,
        p,
        "main",
        &[("stems/a.wav", b"a"), ("mix.wav", b"m2")],
        "mix only",
    );
    let v3 = put(
        &mut r,
        p,
        "main",
        &[("stems/a.wav", b"a2"), ("mix.wav", b"m2")],
        "stem",
    );
    let ids: Vec<Hash> = {
        let log = r.log(p, "main").unwrap();
        r.steps_of(log)
            .and_then(|s| s.touching(&Default::default(), r.blobs(), "stems/"))
            .unwrap()
            .into_iter()
            .map(|i| i.id)
            .collect()
    };
    assert_eq!(ids, vec![v3, v1]);
    // "stems" must not match a sibling that only starts with the same letters.
    put(
        &mut r,
        p,
        "main",
        &[
            ("stems/a.wav", b"a2"),
            ("mix.wav", b"m2"),
            ("stems2/x.wav", b"x"),
        ],
        "other",
    );
    let log = r.log(p, "main").unwrap();
    assert_eq!(
        r.steps_of(log)
            .and_then(|s| s.touching(&Default::default(), r.blobs(), "stems"))
            .unwrap()
            .len(),
        2
    );
}

// A damaged history never leads to deleting what it might still need.

/// Two projects sharing a file; the other project's manifest object is then lost.
fn shared_with_a_damaged_neighbour() -> (TempDir, Repo, ProjectId, Vec<Hash>) {
    let (d, mut r) = repo();
    let p = r.create_project("album").unwrap();
    let m1 = manifest(
        &r,
        &[("a.txt", b"only mine"), ("b.txt", b"shared with live")],
    );
    r.commit(p, MAIN_LINE, &m1, by("Alex", "first")).unwrap();
    let live = r.create_project("live").unwrap();
    let m2 = manifest(&r, &[("b.txt", b"shared with live")]);
    let s2 = r.commit(live, MAIN_LINE, &m2, by("Alex", "kept")).unwrap();
    let mid = r.snapshot(&s2).unwrap().snapshot.manifest_id;
    fs::remove_file(object_path(&d, &mid)).unwrap();
    let all = r.blobs().list().unwrap();
    (d, r, p, all)
}

#[test]
fn gc_refuses_when_an_indexed_snapshot_object_is_missing() {
    let (d, r, _p, s, _m) = committed();
    fs::remove_file(object_path(&d, &s)).unwrap();
    let before = r.blobs().list().unwrap().len();
    assert!(matches!(
        gc_plan(&r, Duration::ZERO),
        Err(RepoError::Invalid(m)) if m.contains("missing")
    ));
    assert_eq!(r.blobs().list().unwrap().len(), before);
}

#[test]
fn deleting_a_project_frees_nothing_while_another_projects_history_is_unreadable() {
    let (_d, mut r, p, all) = shared_with_a_damaged_neighbour();
    let (plan, freed) = r
        .delete_project_and_reclaim(Confirmed::for_test(p), &Default::default(), Duration::ZERO)
        .unwrap();
    assert_eq!(plan.snapshots_removed, 1, "the delete itself goes ahead");
    assert!(freed.skipped.is_some(), "{freed:?}");
    assert_eq!(freed.objects_removed, 0);
    for id in &all {
        assert!(r.blobs().has(id).unwrap(), "{id} was removed");
    }
}

#[test]
fn a_purge_refuses_while_another_projects_history_is_unreadable() {
    let (_d, mut r, p, all) = shared_with_a_damaged_neighbour();
    let head = r.line_head(p, MAIN_LINE).unwrap();
    let err = r
        .purge(
            Confirmed::for_test(p),
            &["b.txt".into()],
            &no_protect(),
            Duration::ZERO,
        )
        .unwrap_err();
    assert!(err.to_string().contains("refusing to purge"), "{err}");
    assert_eq!(
        r.line_head(p, MAIN_LINE).unwrap(),
        head,
        "history untouched"
    );
    for id in &all {
        assert!(r.blobs().has(id).unwrap(), "{id} was removed");
    }
}

#[test]
fn a_store_with_history_refuses_to_make_a_new_identity() {
    use crate::identity::{KEY_FILE, PQ_KEY_FILE};
    let (d, r, ..) = committed();
    let root = d.path().join("store");
    let id = r.node.id();
    drop(r);

    for file in [KEY_FILE, PQ_KEY_FILE] {
        let saved = fs::read(root.join(file)).unwrap();
        fs::remove_file(root.join(file)).unwrap();
        let dd = DataDir::open(&root).unwrap();
        let err = Repo::open(&dd).err().expect("refused").to_string();
        assert!(err.contains(file) && err.contains("backup"), "{err}");
        assert!(!root.join(file).exists(), "no new key was made");
        fs::write(root.join(file), saved).unwrap();
    }
    let dd = DataDir::open(&root).unwrap();
    assert_eq!(
        Repo::open(&dd).unwrap().node.id(),
        id,
        "the same node again"
    );
}

#[test]
fn a_new_store_and_a_pre_mldsa_store_still_get_their_keys() {
    use crate::identity::{KEY_FILE, PQ_KEY_FILE};
    // Unsigned history (from before ML-DSA): the missing ML-DSA key is made, as on upgrade.
    let (d, r, ..) = committed();
    let root = d.path().join("store");
    r.conn
        .execute(
            "DELETE FROM snapshot_sigs WHERE signer LIKE 'mldsa87:%'",
            [],
        )
        .unwrap();
    drop(r);
    fs::remove_file(root.join(PQ_KEY_FILE)).unwrap();
    Repo::open(&DataDir::open(&root).unwrap()).unwrap();
    assert!(root.join(PQ_KEY_FILE).exists());

    // An empty store simply gets a key.
    let (d, r) = repo();
    drop(r);
    let root = d.path().join("store");
    fs::remove_file(root.join(KEY_FILE)).unwrap();
    Repo::open(&DataDir::open(&root).unwrap()).unwrap();
    assert!(root.join(KEY_FILE).exists());
}

#[test]
fn verify_reads_the_database_itself_too() {
    let (_d, r, ..) = committed();
    assert_eq!(r.database_damage().unwrap(), None);
    assert!(!verify(&r, None)
        .unwrap()
        .issues
        .iter()
        .any(|i| matches!(i, Issue::Database(_))));
}

#[test]
fn gc_keeps_an_object_that_was_stored_again_after_the_plan() {
    let (d, mut r) = repo();
    let store = d.path().join("store");
    let p = r.create_project("album").unwrap();
    commit_files(&mut r, p, MAIN_LINE, &[("a.txt", b"kept")]);
    let hour = Duration::from_secs(3600);
    let orphan = r.blobs().put(b"orphan").unwrap().id;
    age_object(&store, &orphan, 7200);
    let plan = gc_plan(&r, hour).unwrap();
    assert_eq!(plan.garbage.len(), 1);

    // An upload takes the same content up again while the plan is on the screen.
    r.blobs().put(b"orphan").unwrap();
    assert_eq!(gc_execute(&r, &plan).unwrap(), 0);
    assert!(r.blobs().has(&orphan).unwrap());

    age_object(&store, &orphan, 7200);
    assert_eq!(gc_execute(&r, &plan).unwrap(), 1);
}

#[test]
fn a_project_whose_files_were_played_can_be_deleted() {
    let (_d, mut r) = repo();
    let p = r.create_project("album").unwrap();
    commit_files(&mut r, p, MAIN_LINE, &[("take.wav", b"sound")]);
    r.add_listen(p, &Hash::of(b"sound")).unwrap();
    r.delete_project(Confirmed::for_test(p)).unwrap();
    assert_empty!(r.projects().unwrap());
}

/// A new table that points at projects must be emptied by `delete_project`, or the delete fails
/// as soon as someone uses the feature.
#[test]
fn deleting_a_project_empties_every_table_that_points_at_it() {
    let (_d, r) = repo();
    let tables: Vec<String> = r
        .conn
        .query_all(
            "SELECT DISTINCT m.name FROM sqlite_master m, pragma_foreign_key_list(m.name) f
             WHERE m.type = 'table' AND f.\"table\" = 'projects' AND f.on_delete != 'CASCADE'
             ORDER BY m.name",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(tables.len() > 5, "{tables:?}");
    let source = include_str!("delete.rs");
    for t in tables {
        assert!(
            source.contains(&format!("\"{t}\"")) || source.contains(&format!("FROM {t} ")),
            "delete_project leaves rows in {t}"
        );
    }
}

#[test]
fn permanent_delete_names_the_contents_nothing_holds_any_more() {
    let (_d, mut r) = repo();
    let p = r.create_project("album").unwrap();
    commit_files(&mut r, p, MAIN_LINE, &[("a", b"mine"), ("b", b"both")]);
    let live = r.create_project("live").unwrap();
    commit_files(&mut r, live, MAIN_LINE, &[("b", b"both")]);
    let (_, freed) = r
        .delete_project_and_reclaim(Confirmed::for_test(p), &no_protect(), Duration::ZERO)
        .unwrap();
    assert_eq!(freed.unreferenced_files, [Hash::of(b"mine")]);
}

/// The command line and the server share the database, so a line can move between working a
/// version out and saving it.
#[test]
fn a_line_another_process_moved_is_never_written_over() {
    let (_d, mut r) = repo();
    let p = r.create_project("album").unwrap();
    let first = commit_files(&mut r, p, MAIN_LINE, &[("a", b"1")]);
    r.fork_line(p, MAIN_LINE, "side").unwrap();
    let side = commit_files(&mut r, p, "side", &[("a", b"1"), ("s", b"side")]);
    let theirs = commit_files(&mut r, p, MAIN_LINE, &[("a", b"1"), ("new", b"theirs")]);

    let stale = manifest(&r, &[("a", b"2")]);
    let info = || by("t", "stale");
    assert!(r
        .commit_onto(p, MAIN_LINE, Some(first), &stale, info())
        .is_err());
    assert!(r
        .commit_merge(p, MAIN_LINE, [first, side], &stale, info())
        .is_err());
    assert!(r.move_head(p, MAIN_LINE, Some(first), &side).is_err());
    assert_eq!(r.line_head(p, MAIN_LINE).unwrap(), Some(theirs));
    r.commit_onto(p, MAIN_LINE, Some(theirs), &stale, info())
        .unwrap();
}

/// Reading before writing in one transaction fails at once ("database is locked") if another
/// connection wrote in between, unless the transaction asked to write from the start.
#[test]
fn a_transaction_waits_for_another_writer_instead_of_failing() {
    let (d, mut r) = repo();
    let p = r.create_project("album").unwrap();
    let dd = DataDir::open(&d.path().join("store")).unwrap();
    let other = std::thread::spawn(move || {
        let mut o = Repo::open(&dd).unwrap();
        for i in 0..40 {
            o.create_empty_line(p, &format!("theirs{i}")).unwrap();
        }
    });
    for i in 0..40 {
        r.create_empty_line(p, &format!("mine{i}")).unwrap();
    }
    other.join().unwrap();
    assert_eq!(r.lines(p).unwrap().len(), 81);
}
