//! End-to-end CLI test: init -> project -> snapshot -> fork -> checkout -> verify -> gc.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

fn stemma(data: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_stemma"))
        .arg("--data-dir")
        .arg(data)
        .args(args)
        .env_remove("STEMMA_DATA_DIR")
        // Beside the store, inside the test's temp dir, never the real ~/Library/Caches.
        .env("STEMMA_CACHE_DIR", data.with_extension("cache"))
        .output()
        .unwrap()
}

fn ok(data: &Path, args: &[&str]) -> String {
    let out = stemma(data, args);
    assert!(
        out.status.success(),
        "stemma {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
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
fn full_workflow() {
    let tmp = tempfile::tempdir().unwrap();
    let data: PathBuf = tmp.path().join("store");
    let src = tmp.path().join("session");
    fs::create_dir_all(src.join("Samples")).unwrap();
    fs::write(src.join("song.als"), b"project file v1").unwrap();
    fs::write(src.join("Samples/kick.wav"), vec![1u8; 2 * 1024 * 1024]).unwrap();
    fs::write(src.join(".DS_Store"), b"junk").unwrap();

    // init (password via stdin)
    let mut child = Command::new(env!("CARGO_BIN_EXE_stemma"))
        .arg("--data-dir")
        .arg(&data)
        .args(["init", "--password-stdin"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"correct horse battery\n")
        .unwrap();
    assert!(child.wait_with_output().unwrap().status.success());
    // a second init must refuse
    let again = Command::new(env!("CARGO_BIN_EXE_stemma"))
        .arg("--data-dir")
        .arg(&data)
        .args(["init", "--password-stdin"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(!again.status.success());

    ok(&data, &["project", "create", "album"]);
    let snap1 = ok(
        &data,
        &[
            "snapshot",
            "album",
            "--dir",
            src.to_str().unwrap(),
            "-m",
            "first",
            "--author",
            "Alex",
        ],
    );
    let id1 = snap1.split_whitespace().next().unwrap().to_owned();
    assert_eq!(id1.len(), 64);
    assert!(snap1.contains("2 files"), "{snap1}");

    // second version
    fs::write(src.join("song.als"), b"project file v2").unwrap();
    ok(
        &data,
        &[
            "snapshot",
            "album",
            "--dir",
            src.to_str().unwrap(),
            "-m",
            "second",
            "--author",
            "Alex",
        ],
    );
    let log = ok(&data, &["log", "album"]);
    assert!(log.contains("first") && log.contains("second"));

    // fork a line from v1 and a whole project from v1
    ok(
        &data,
        &["fork", "album", "--from", &id1[..12], "--line", "alt"],
    );
    ok(
        &data,
        &[
            "fork-project",
            "album",
            "--from",
            "alt",
            "--name",
            "album-remix",
        ],
    );
    let projects = ok(&data, &["project", "list"]);
    assert!(
        projects.contains("album-remix") && projects.contains("forked from"),
        "{projects}"
    );

    // checkout v1 and the current main; compare against the sources
    let out1 = tmp.path().join("out1");
    ok(
        &data,
        &["checkout", "album", &id1, "--to", out1.to_str().unwrap()],
    );
    let t = tree(&out1);
    assert_eq!(t.len(), 2);
    assert_eq!(
        t[0],
        ("Samples/kick.wav".to_owned(), vec![1u8; 2 * 1024 * 1024])
    );
    assert_eq!(t[1], ("song.als".to_owned(), b"project file v1".to_vec()));

    let out2 = tmp.path().join("out2");
    ok(
        &data,
        &["checkout", "album", "main", "--to", out2.to_str().unwrap()],
    );
    assert_eq!(tree(&out2)[1].1, b"project file v2");

    // checkout into a non-empty dir is refused
    assert!(!stemma(
        &data,
        &["checkout", "album", "main", "--to", out2.to_str().unwrap()]
    )
    .status
    .success());

    // verify clean, then gc dry-run finds nothing and deletes nothing
    assert!(ok(&data, &["verify"]).contains("all OK"));
    let gc = ok(&data, &["gc", "--grace-secs", "0"]);
    assert!(
        gc.contains("0 unreachable") && gc.contains("dry run"),
        "{gc}"
    );

    // corrupt a chunk: verify must fail and name the problem
    let victim = walk(&data.join("objects"))
        .into_iter()
        .max_by_key(|p| fs::metadata(p).unwrap().len())
        .unwrap();
    fs::write(&victim, b"corrupted").unwrap();
    let v = stemma(&data, &["verify"]);
    assert!(!v.status.success());
    assert!(String::from_utf8_lossy(&v.stdout).contains("PROBLEM"));
}

fn walk(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for e in fs::read_dir(dir).unwrap() {
        let e = e.unwrap();
        if e.file_type().unwrap().is_dir() {
            out.extend(walk(&e.path()));
        } else {
            out.push(e.path());
        }
    }
    out
}

#[test]
fn refuses_to_run_against_missing_store() {
    let tmp = tempfile::tempdir().unwrap();
    let missing = tmp.path().join("unplugged-drive/stemma");
    let out = stemma(&missing, &["project", "list"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("not an initialized"));
    assert!(!missing.exists(), "must not create a fresh store");
}

// Windows cannot create a file named CON.txt to set the test up.
#[cfg(not(windows))]
#[test]
fn rejects_unusable_folder_with_clear_message_and_stores_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let data = tmp.path().join("store");
    let src = tmp.path().join("bad");
    fs::create_dir(&src).unwrap();
    fs::write(src.join("CON.txt"), b"x").unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_stemma"))
        .arg("--data-dir")
        .arg(&data)
        .args(["init", "--password-stdin"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"longenoughpw\n")
        .unwrap();
    assert!(child.wait().unwrap().success());
    ok(&data, &["project", "create", "p"]);
    let out = stemma(
        &data,
        &["snapshot", "p", "--dir", src.to_str().unwrap(), "-m", "x"],
    );
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("CON.txt") && err.contains("reserved"), "{err}");
    assert_empty!(walk(&data.join("objects")));
}

#[test]
fn user_management_commands() {
    let tmp = tempfile::tempdir().unwrap();
    let data = tmp.path().join("store");
    let mut child = Command::new(env!("CARGO_BIN_EXE_stemma"))
        .arg("--data-dir")
        .arg(&data)
        .args(["init", "--password-stdin"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"longenoughpw\n")
        .unwrap();
    assert!(child.wait().unwrap().success());

    // The account created by init is an admin.
    let list = ok(&data, &["user", "list"]);
    assert!(list.contains("admin") && list.contains("admin "), "{list}");

    let added = ok(
        &data,
        &["user", "add", "buddy", "--base-url", "https://hub.example"],
    );
    assert!(added.contains("https://hub.example/#/invite/"), "{added}");
    let token = added
        .split("/#/invite/")
        .nth(1)
        .unwrap()
        .lines()
        .next()
        .unwrap()
        .trim();
    assert_eq!(token.len(), 64);
    assert!(ok(&data, &["user", "list"]).contains("invited, not set up yet"));
    // Adding twice, or with a bad name, fails.
    assert!(!stemma(&data, &["user", "add", "buddy"]).status.success());
    assert!(!stemma(&data, &["user", "add", "bad name"]).status.success());

    // A fresh link replaces the old one.
    let again = ok(&data, &["user", "invite", "buddy"]);
    assert!(!again.contains(token));

    // Set a password directly, promote, then protect the last admin.
    let mut pw = Command::new(env!("CARGO_BIN_EXE_stemma"))
        .arg("--data-dir")
        .arg(&data)
        .args(["user", "passwd", "buddy", "--password-stdin"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    pw.stdin
        .take()
        .unwrap()
        .write_all(b"buddy-password\n")
        .unwrap();
    assert!(pw.wait_with_output().unwrap().status.success());
    assert!(!ok(&data, &["user", "list"]).contains("not set up yet"));
    ok(&data, &["user", "role", "buddy", "admin"]);
    ok(&data, &["user", "role", "admin", "member"]);
    assert!(
        !stemma(&data, &["user", "remove", "buddy"]).status.success(),
        "last admin"
    );
    ok(&data, &["user", "remove", "admin"]);
    assert!(!ok(&data, &["user", "list"]).contains("admin   "));
}

#[test]
fn project_delete_is_a_dry_run_until_confirmed_and_never_removes_files() {
    let tmp = tempfile::tempdir().unwrap();
    let data: PathBuf = tmp.path().join("store");
    let src = tmp.path().join("session");
    fs::create_dir_all(&src).unwrap();
    fs::write(src.join("song.als"), b"project file").unwrap();
    let mut init = Command::new(env!("CARGO_BIN_EXE_stemma"))
        .args(["init", "--password-stdin", "--data-dir"])
        .arg(&data)
        .env_remove("STEMMA_DATA_DIR")
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    init.stdin
        .take()
        .unwrap()
        .write_all(b"correct horse battery\n")
        .unwrap();
    assert!(init.wait().unwrap().success());
    ok(&data, &["project", "create", "album"]);
    ok(
        &data,
        &[
            "snapshot",
            "album",
            "--dir",
            src.to_str().unwrap(),
            "-m",
            "one",
        ],
    );
    let objects = |d: &Path| walk_count(&d.join("objects"));
    let before = objects(&data);

    // Dry run by default.
    let out = ok(&data, &["project", "delete", "album"]);
    assert!(
        out.contains("would delete") && out.contains("dry run"),
        "{out}"
    );
    assert!(ok(&data, &["project", "list"]).contains("album"));

    // --yes deletes the history but every object file stays for `gc` to decide on.
    let out = ok(&data, &["project", "delete", "album", "--yes"]);
    assert!(out.contains("deleted project"), "{out}");
    assert!(!ok(&data, &["project", "list"]).contains("album"));
    assert_eq!(objects(&data), before);
    assert!(!stemma(&data, &["project", "delete", "album", "--yes"])
        .status
        .success());
}

fn walk_count(dir: &Path) -> usize {
    fs::read_dir(dir)
        .unwrap()
        .map(|e| {
            let p = e.unwrap().path();
            if p.is_dir() {
                walk_count(&p)
            } else {
                1
            }
        })
        .sum()
}

fn init_store(data: &Path) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_stemma"))
        .arg("--data-dir")
        .arg(data)
        .args(["init", "--password-stdin"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"longenoughpw\n")
        .unwrap();
    assert!(child.wait().unwrap().success());
}

fn snap(data: &Path, dir: &Path, line: &str, msg: &str) {
    ok(
        data,
        &[
            "snapshot",
            "song",
            "--dir",
            dir.to_str().unwrap(),
            "--line",
            line,
            "-m",
            msg,
            "--author",
            "t",
        ],
    );
}

#[test]
fn merge_is_a_dry_run_until_confirmed_and_conflicts_need_a_choice() {
    let tmp = tempfile::tempdir().unwrap();
    let data = tmp.path().join("store");
    init_store(&data);
    ok(&data, &["project", "create", "song"]);
    let work = tmp.path().join("work");
    fs::create_dir_all(&work).unwrap();
    fs::write(work.join("mix.txt"), "v1").unwrap();
    fs::write(work.join("drums.txt"), "d1").unwrap();
    snap(&data, &work, "main", "base");
    ok(&data, &["fork", "song", "--from", "main", "--line", "alt"]);

    // main changes the mix; alt changes the mix differently, and adds a file.
    fs::write(work.join("mix.txt"), "main mix").unwrap();
    snap(&data, &work, "main", "main work");
    fs::write(work.join("mix.txt"), "alt mix").unwrap();
    fs::write(work.join("bass.txt"), "b1").unwrap();
    snap(&data, &work, "alt", "alt work");

    // Preview: shows the auto change and the conflict, and changes nothing.
    let log_before = ok(&data, &["log", "song"]);
    let out = ok(&data, &["merge", "song", "alt"]);
    assert!(out.contains("adds bass.txt"), "{out}");
    assert!(
        out.contains("CONFLICT mix.txt") && out.contains("CHOOSE"),
        "{out}"
    );
    assert!(out.contains("dry run"), "{out}");
    assert_eq!(ok(&data, &["log", "song"]), log_before);

    // Confirmed but unresolved: refused, still nothing changed.
    let refused = stemma(&data, &["merge", "song", "alt", "--yes"]);
    assert!(!refused.status.success());
    assert!(String::from_utf8_lossy(&refused.stderr).contains("conflicts"));
    assert_eq!(ok(&data, &["log", "song"]), log_before);

    // A path that is not a conflict is an error, not ignored.
    let bad = stemma(&data, &["merge", "song", "alt", "--ours", "drums.txt"]);
    assert!(!bad.status.success());

    // Resolved: a merge version with both parents; checkout has both sides' work.
    let out = ok(
        &data,
        &[
            "merge",
            "song",
            "alt",
            "--theirs",
            "mix.txt",
            "--yes",
            "-m",
            "merge alt",
        ],
    );
    assert!(out.contains("merged into"), "{out}");
    let log = ok(&data, &["log", "song"]);
    assert!(log.contains("merge alt"));
    let to = tmp.path().join("out");
    ok(
        &data,
        &["checkout", "song", "main", "--to", to.to_str().unwrap()],
    );
    assert_eq!(fs::read_to_string(to.join("mix.txt")).unwrap(), "alt mix");
    assert_eq!(fs::read_to_string(to.join("bass.txt")).unwrap(), "b1");

    // Merging again has nothing to do.
    let again = ok(&data, &["merge", "song", "alt", "--yes"]);
    assert!(again.contains("nothing to do"), "{again}");
}

#[test]
fn merge_fast_forwards_and_take_settles_every_conflict() {
    let tmp = tempfile::tempdir().unwrap();
    let data = tmp.path().join("store");
    init_store(&data);
    ok(&data, &["project", "create", "song"]);
    let work = tmp.path().join("work");
    fs::create_dir_all(&work).unwrap();
    fs::write(work.join("a.txt"), "1").unwrap();
    snap(&data, &work, "main", "base");
    ok(&data, &["fork", "song", "--from", "main", "--line", "alt"]);
    fs::write(work.join("a.txt"), "2").unwrap();
    snap(&data, &work, "alt", "alt only");

    let out = ok(&data, &["merge", "song", "alt", "--yes"]);
    assert!(out.contains("moved forward"), "{out}");

    // Now diverge both ways on the same file and settle with --take ours.
    fs::write(work.join("a.txt"), "main3").unwrap();
    snap(&data, &work, "main", "main again");
    fs::write(work.join("a.txt"), "alt3").unwrap();
    snap(&data, &work, "alt", "alt again");
    ok(&data, &["merge", "song", "alt", "--take", "ours", "--yes"]);
    let to = tmp.path().join("out");
    ok(
        &data,
        &["checkout", "song", "main", "--to", to.to_str().unwrap()],
    );
    assert_eq!(fs::read_to_string(to.join("a.txt")).unwrap(), "main3");
}

#[test]
fn snapshot_within_limit_refuses_before_storing_anything() {
    let tmp = tempfile::tempdir().unwrap();
    let data = tmp.path().join("store");
    let src = tmp.path().join("session");
    fs::create_dir_all(&src).unwrap();
    // Bytes that do not repeat, so chunking cannot deduplicate them.
    let noise = |seed: u64, n: usize| -> Vec<u8> {
        let mut x = seed;
        (0..n)
            .map(|_| {
                x = x
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                (x >> 56) as u8
            })
            .collect()
    };
    fs::write(src.join("take1.wav"), noise(1, 600_000)).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_stemma"))
        .arg("--data-dir")
        .arg(&data)
        .args(["init", "--password-stdin"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"longenoughpw\n")
        .unwrap();
    assert!(child.wait().unwrap().success());
    ok(&data, &["project", "create", "p"]);
    ok(&data, &["storage", "--limit", "1MB"]);
    let dir = src.to_str().unwrap();
    let snap = |msg: &str, flag: bool| {
        let mut args = vec!["snapshot", "p", "--dir", dir, "-m", msg];
        if flag {
            args.push("--within-limit");
        }
        stemma(&data, &args)
    };
    assert!(snap("one", true).status.success(), "600 kB fits under 1 MB");

    // Another 600 kB would pass the limit: refused, and the store is exactly as it was.
    fs::write(src.join("take2.wav"), noise(2, 600_000)).unwrap();
    let before = walk(&data.join("objects"));
    let out = snap("two", true);
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("nothing stored") && err.contains("Not enough room"),
        "{err}"
    );
    assert_eq!(walk(&data.join("objects")), before, "nothing was written");
    let log = ok(&data, &["log", "p"]);
    assert!(
        log.contains("one") && !log.contains("two"),
        "no new version: {log}"
    );

    // Only new bytes count: the same folder as the last version adds nothing.
    fs::remove_file(src.join("take2.wav")).unwrap();
    assert!(snap("same", true).status.success());

    // Without the flag the owner's snapshot is kept, with a warning.
    fs::write(src.join("take2.wav"), noise(2, 600_000)).unwrap();
    let out = snap("two anyway", false);
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("warning: the store now holds"));
}

/// Puts an object no snapshot refers to into the store, as an interrupted commit would leave.
fn plant_orphan(data: &Path, bytes: &[u8]) -> PathBuf {
    let hex = blake3::hash(bytes).to_hex();
    let dir = data.join("objects").join(&hex[..2]);
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join(&hex[2..]);
    fs::write(&path, bytes).unwrap();
    path
}

#[test]
fn gc_deletes_nothing_unless_asked_and_never_what_is_under_an_hour_old() {
    let tmp = tempfile::tempdir().unwrap();
    let data = tmp.path().join("store");
    let mut init = Command::new(env!("CARGO_BIN_EXE_stemma"))
        .arg("--data-dir")
        .arg(&data)
        .args(["init", "--password-stdin"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    init.stdin
        .take()
        .unwrap()
        .write_all(b"correct horse battery\n")
        .unwrap();
    assert!(init.wait().unwrap().success());
    let src = tmp.path().join("session");
    fs::create_dir_all(&src).unwrap();
    fs::write(src.join("song.als"), b"v1").unwrap();
    ok(&data, &["project", "create", "album"]);
    let dir = src.to_str().unwrap();
    ok(
        &data,
        &[
            "snapshot", "album", "--dir", dir, "-m", "v1", "--author", "A",
        ],
    );
    let orphan = plant_orphan(&data, b"left by an interrupted commit");

    // No --delete: a report only, even with no grace at all.
    let out = ok(&data, &["gc", "--grace-secs", "0"]);
    assert!(
        orphan.exists(),
        "gc without --delete removed something: {out}"
    );
    // --delete with the default grace: the orphan is minutes old, so it may be about to be used.
    ok(&data, &["gc", "--delete"]);
    assert!(
        orphan.exists(),
        "the default grace must protect a fresh object"
    );
    // Only both together remove it, and nothing else goes with it.
    ok(&data, &["gc", "--delete", "--grace-secs", "0"]);
    assert!(!orphan.exists());
    assert!(ok(&data, &["verify"]).contains("all OK"));
}

#[test]
fn store_commands_refuse_a_missing_store_and_create_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let data = tmp.path().join("not-mounted");
    for args in [
        &["verify"][..],
        &["gc"],
        &["gc", "--delete", "--grace-secs", "0"],
        &["previews", "prune"],
        &["project", "list"],
    ] {
        let out = stemma(&data, args);
        assert!(!out.status.success(), "stemma {args:?} succeeded");
        assert!(!data.exists(), "stemma {args:?} created the folder");
    }
}

#[test]
fn verify_moves_a_damaged_object_aside_only_when_asked_and_a_new_upload_heals_it() {
    let tmp = tempfile::tempdir().unwrap();
    let data = tmp.path().join("store");
    init_store(&data);
    let src = tmp.path().join("session");
    fs::create_dir_all(&src).unwrap();
    fs::write(src.join("kick.wav"), b"kick drum").unwrap();
    ok(&data, &["project", "create", "song"]);
    snap(&data, &src, "main", "v1");
    let hex = blake3::hash(b"kick drum").to_hex();
    let object = data.join("objects").join(&hex[..2]).join(&hex[2..]);
    fs::write(&object, b"kick drun").unwrap(); // a flipped bit on the drive

    let out = stemma(&data, &["verify"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).contains("--repair"));
    assert_eq!(
        fs::read(&object).unwrap(),
        b"kick drun",
        "plain verify only reports"
    );

    let out = stemma(&data, &["verify", "--repair"]);
    assert!(
        !out.status.success(),
        "the store is still missing the object"
    );
    assert!(!object.exists());
    let kept = data.join("quarantine").join(hex.as_str());
    assert_eq!(fs::read(kept).unwrap(), b"kick drun");

    snap(&data, &src, "main", "v1 again");
    assert!(ok(&data, &["verify"]).contains("all OK"));
}

#[test]
fn a_second_snapshot_skips_unchanged_files_unless_asked_to_rehash() {
    let tmp = tempfile::tempdir().unwrap();
    let data = tmp.path().join("store");
    let src = tmp.path().join("song");
    fs::create_dir(&src).unwrap();
    for (name, body) in [("a.wav", &b"alpha"[..]), ("b.wav", b"bravo")] {
        fs::write(src.join(name), body).unwrap();
        // Old enough that the cache trusts it (it skips files modified in the last 2 s).
        fs::File::options()
            .write(true)
            .open(src.join(name))
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000))
            .unwrap();
    }
    let mut child = Command::new(env!("CARGO_BIN_EXE_stemma"))
        .arg("--data-dir")
        .arg(&data)
        .args(["init", "--password-stdin"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"longenoughpw\n")
        .unwrap();
    assert!(child.wait().unwrap().success());
    ok(&data, &["project", "create", "p"]);
    let dir = src.to_str().unwrap();
    let first = ok(&data, &["snapshot", "p", "--dir", dir, "-m", "one"]);
    assert!(first.contains("0 unchanged"), "{first}");
    let second = ok(&data, &["snapshot", "p", "--dir", dir, "-m", "two"]);
    assert!(second.contains("2 unchanged"), "{second}");
    let forced = ok(
        &data,
        &["snapshot", "p", "--dir", dir, "-m", "three", "--rehash"],
    );
    assert!(forced.contains("0 unchanged"), "{forced}");
    // The cache lives where the test put it, never in the real user cache.
    assert_eq!(walk(&data.with_extension("cache")).len(), 1);
    ok(&data, &["verify"]);
}
