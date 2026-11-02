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
    let custom = IgnoreRules::new(["*.bak".to_owned(), "cache/".to_owned()]);
    r.set_ignore_rules(p, &custom).unwrap();
    assert_eq!(r.ignore_rules(p).unwrap(), custom);
}
