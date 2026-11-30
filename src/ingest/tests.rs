use super::*;
use crate::store::LooseFileStore;
use std::fs;
use tempfile::TempDir;

struct Fixture {
    _dir: TempDir,
    root: PathBuf,
    store: LooseFileStore,
}

fn fixture() -> Fixture {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("project");
    fs::create_dir(&root).unwrap();
    let store = LooseFileStore::new(dir.path().join("objects"), dir.path().join("tmp")).unwrap();
    Fixture {
        _dir: dir,
        root,
        store,
    }
}

fn write(root: &Path, rel: &str, data: &[u8]) {
    let p = root.join(rel);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, data).unwrap();
}

fn paths(out: &IngestOutput) -> Vec<&str> {
    out.manifest
        .entries()
        .iter()
        .map(|e| e.path.as_str())
        .collect()
}

fn ingest(f: &Fixture) -> Result<IngestOutput, IngestError> {
    ingest_dir(&f.store, &f.root, &IgnoreRules::default(), &[])
}

#[test]
fn ingests_nested_files_sorted_with_forward_slashes() {
    let f = fixture();
    write(&f.root, "song/mix.wav", b"wav");
    write(&f.root, "README.txt", b"hi");
    write(&f.root, "a/b/c.txt", b"deep");
    let out = ingest(&f).unwrap();
    assert_eq!(paths(&out), ["README.txt", "a/b/c.txt", "song/mix.wav"]);
    assert_eq!((out.files, out.bytes), (3, 9));
}

#[test]
fn same_folder_twice_gives_identical_manifest() {
    let f = fixture();
    write(&f.root, "a.txt", b"one");
    write(&f.root, "d/b.txt", b"two");
    let a = ingest(&f).unwrap();
    let b = ingest(&f).unwrap();
    assert_eq!(a.manifest.id(), b.manifest.id());
}

#[test]
fn default_ignores_apply() {
    let f = fixture();
    write(&f.root, "keep.wav", b"k");
    write(&f.root, ".DS_Store", b"x");
    write(&f.root, "._keep.wav", b"x");
    write(&f.root, "scratch.tmp", b"x");
    write(&f.root, "Thumbs.db", b"x");
    write(&f.root, "Set Project/Backup/old.als", b"x");
    write(&f.root, "Set Project/live.als", b"x");
    assert_eq!(
        paths(&ingest(&f).unwrap()),
        ["Set Project/live.als", "keep.wav"]
    );
}

#[test]
fn custom_ignore_rules() {
    let f = fixture();
    write(&f.root, "a.wav", b"1");
    write(&f.root, "b.bak", b"2");
    let rules = IgnoreRules::new(["*.bak".to_owned()]);
    let out = ingest_dir(&f.store, &f.root, &rules, &[]).unwrap();
    assert_eq!(paths(&out), ["a.wav"]);
}

#[test]
fn data_dir_inside_ingested_folder_is_excluded() {
    let f = fixture();
    write(&f.root, "keep.txt", b"k");
    write(&f.root, "mystore/objects/ab/cd", b"chunk");
    write(&f.root, ".stemma/meta.db", b"db");
    let exclude = [f.root.join("mystore")];
    let out = ingest_dir(&f.store, &f.root, &IgnoreRules::default(), &exclude).unwrap();
    assert_eq!(paths(&out), ["keep.txt"]);
}

#[test]
fn manifest_paths_are_nfc() {
    use unicode_normalization::is_nfc;
    let f = fixture();
    write(&f.root, "caf\u{e9}/take.wav", b"a");
    write(&f.root, "ba\u{301}ss.wav", b"b"); // NFD "á"
    let out = ingest(&f).unwrap();
    assert!(out.manifest.entries().iter().all(|e| is_nfc(&e.path)));
    assert!(paths(&out).contains(&"b\u{e1}ss.wav"));
}

#[cfg(unix)]
#[test]
fn symlinks_are_skipped_not_followed() {
    use std::os::unix::fs::symlink;
    let f = fixture();
    write(&f.root, "real.txt", b"r");
    let outside = f._dir.path().join("outside");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("secret.txt"), b"s").unwrap();
    symlink(f.root.join("real.txt"), f.root.join("link.txt")).unwrap();
    symlink(&outside, f.root.join("linkdir")).unwrap();
    symlink(f.root.join("missing"), f.root.join("dangling")).unwrap();

    let out = ingest(&f).unwrap();
    assert_eq!(paths(&out), ["real.txt"]);
    assert_eq!(out.warnings.len(), 3);
    assert!(out
        .warnings
        .iter()
        .all(|w| matches!(w, Warning::SkippedSymlink(_))));
}

#[cfg(unix)]
#[test]
fn executable_bit_is_recorded() {
    use std::os::unix::fs::PermissionsExt;
    let f = fixture();
    write(&f.root, "run.sh", b"#!/bin/sh");
    write(&f.root, "plain.txt", b"x");
    fs::set_permissions(f.root.join("run.sh"), fs::Permissions::from_mode(0o755)).unwrap();
    let out = ingest(&f).unwrap();
    let exec: Vec<_> = out
        .manifest
        .entries()
        .iter()
        .map(|e| (e.path.as_str(), e.executable))
        .collect();
    assert_eq!(exec, [("plain.txt", false), ("run.sh", true)]);
}

// Windows itself can't create these names, so this end-to-end case only runs elsewhere
// (path.rs unit tests cover the rules on every platform).
#[cfg(not(windows))]
#[test]
fn windows_invalid_names_reject_everything_and_write_nothing() {
    let f = fixture();
    write(&f.root, "ok.txt", b"fine");
    write(&f.root, "CON.txt", b"bad");
    write(&f.root, "what?.wav", b"bad");
    let err = ingest(&f).unwrap_err();
    let IngestError::Rejected(problems) = &err else {
        panic!("{err}")
    };
    assert_eq!(problems.len(), 2);
    assert!(err.to_string().contains("CON.txt") && err.to_string().contains("what?.wav"));
    assert!(
        f.store.list().unwrap().is_empty(),
        "rejected ingest must not store chunks"
    );
}

/// Case-insensitive filesystems (default macOS) can't hold both files, so the
/// end-to-end check only runs where they can coexist; path.rs covers the logic.
#[test]
fn case_collision_is_rejected_when_filesystem_allows_it() {
    let f = fixture();
    write(&f.root, "drums/Kick.wav", b"1");
    write(&f.root, "drums/kick.wav", b"2");
    let names = fs::read_dir(f.root.join("drums")).unwrap().count();
    if names < 2 {
        return; // case-insensitive filesystem
    }
    let err = ingest(&f).unwrap_err();
    assert!(
        matches!(&err, IngestError::Rejected(p) if matches!(p[0], Problem::CaseCollision { .. }))
    );
    assert!(err.to_string().contains("Kick.wav") && err.to_string().contains("kick.wav"));
}

#[cfg(unix)]
#[test]
fn non_utf8_name_is_rejected_when_filesystem_allows_it() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    let f = fixture();
    let bad = f.root.join(OsStr::from_bytes(b"bad\xff.wav"));
    if fs::write(&bad, b"x").is_err() {
        return; // e.g. APFS refuses invalid UTF-8 names
    }
    let err = ingest(&f).unwrap_err();
    assert!(matches!(&err, IngestError::Rejected(p) if matches!(p[0], Problem::NonUtf8 { .. })));
}

/// Junctions need no special rights; file and directory symlinks need Developer Mode (or admin),
/// so those are only checked when they can be made.
#[cfg(windows)]
#[test]
fn windows_links_and_junctions_are_skipped_not_followed() {
    use std::os::windows::fs::{symlink_dir, symlink_file};
    let f = fixture();
    write(&f.root, "real.txt", b"r");
    let outside = f._dir.path().join("outside");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("secret.txt"), b"s").unwrap();
    let ok = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(f.root.join("junction"))
        .arg(&outside)
        .output()
        .unwrap();
    assert!(ok.status.success(), "{ok:?}");
    let mut expected = 1;
    if symlink_file(f.root.join("real.txt"), f.root.join("link.txt")).is_ok() {
        expected += 1;
    }
    if symlink_dir(&outside, f.root.join("linkdir")).is_ok() {
        expected += 1;
    }
    let out = ingest(&f).unwrap();
    assert_eq!(paths(&out), ["real.txt"]);
    assert_eq!(out.warnings.len(), expected, "{:?}", out.warnings);
    assert!(out
        .warnings
        .iter()
        .all(|w| matches!(w, Warning::SkippedSymlink(_))));
}

/// Explorer can't make these names, but other tools (WSL, a `\\?\` path, a zip) can, and they
/// must be refused the same way as on other systems.
#[cfg(windows)]
#[test]
fn windows_reserved_names_made_through_verbatim_paths_are_rejected() {
    let f = fixture();
    write(&f.root, "ok.txt", b"fine");
    // std's canonicalize returns the `\\?\C:\...` form, in which Windows takes names literally.
    let verbatim = |name: &str| {
        let mut p = fs::canonicalize(&f.root).unwrap().into_os_string();
        p.push("\\");
        p.push(name);
        std::path::PathBuf::from(p)
    };
    fs::write(verbatim("CON.txt"), b"bad").unwrap();
    fs::write(verbatim("take 1."), b"bad").unwrap();
    let err = ingest(&f).unwrap_err();
    let IngestError::Rejected(problems) = &err else {
        panic!("{err}")
    };
    assert_eq!(problems.len(), 2, "{err}");
    assert_eq!(f.store.list().unwrap(), Vec::<crate::model::Hash>::new());
    // Clean up the names normal paths can't delete.
    fs::remove_file(verbatim("CON.txt")).unwrap();
    fs::remove_file(verbatim("take 1.")).unwrap();
}

/// Windows file names are UTF-16 and may hold an unpaired surrogate, which has no UTF-8 form:
/// the Windows counterpart of a non-UTF-8 name.
#[cfg(windows)]
#[test]
fn unpaired_surrogate_name_is_rejected() {
    use std::os::windows::ffi::OsStringExt;
    let f = fixture();
    let name: Vec<u16> = "bad"
        .encode_utf16()
        .chain([0xD800])
        .chain(".wav".encode_utf16())
        .collect();
    fs::write(f.root.join(std::ffi::OsString::from_wide(&name)), b"x").unwrap();
    let err = ingest(&f).unwrap_err();
    assert!(matches!(&err, IngestError::Rejected(p) if matches!(p[0], Problem::NonUtf8 { .. })));
}

#[test]
fn unchanged_files_keep_their_executable_bit_where_the_os_has_none() {
    let f = fixture();
    write(&f.root, "run.sh", b"#!/bin/sh");
    write(&f.root, "edited.sh", b"v1");
    write(&f.root, "plain.txt", b"x");
    let first = ingest(&f).unwrap().manifest;
    // As if the first version came from a Mac where both scripts were executable.
    let entries = first
        .entries()
        .iter()
        .map(|e| {
            let mut e = e.clone();
            e.executable = e.path.ends_with(".sh");
            e
        })
        .collect();
    let previous = crate::model::Manifest::new(entries).unwrap();
    write(&f.root, "edited.sh", b"v2");
    write(&f.root, "new.sh", b"new");
    let mut scanned = ingest(&f).unwrap().manifest;
    // What a scan reports where there is no executable bit.
    scanned = crate::model::Manifest::new(
        scanned
            .entries()
            .iter()
            .map(|e| {
                let mut e = e.clone();
                e.executable = false;
                e
            })
            .collect(),
    )
    .unwrap();
    let kept = super::inherit_executable(scanned, &previous).unwrap();
    let exec: Vec<_> = kept
        .entries()
        .iter()
        .map(|e| (e.path.as_str(), e.executable))
        .collect();
    assert_eq!(
        exec,
        [
            ("edited.sh", false),
            ("new.sh", false),
            ("plain.txt", false),
            ("run.sh", true)
        ]
    );
}

#[test]
fn empty_files_and_empty_folder() {
    let f = fixture();
    assert_empty!(paths(&ingest(&f).unwrap()));
    write(&f.root, "empty.txt", b"");
    let out = ingest(&f).unwrap();
    assert_eq!(out.manifest.entries()[0].size, 0);
    assert_empty!(out.manifest.entries()[0].chunks);
}

#[test]
fn not_a_directory() {
    let f = fixture();
    let err = ingest_dir(&f.store, &f.root.join("nope"), &IgnoreRules::default(), &[]).unwrap_err();
    assert!(matches!(err, IngestError::NotADirectory(_)));
}
