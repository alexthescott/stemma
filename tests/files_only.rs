//! End to end: two computers share a line on a real server, their folders diverge, and the
//! files-only reconcile flow (`stemma reconcile`) brings them together without losing anything.
//! "Laptop" is folder A, "mac" is folder B; both follow the `main` line.

mod common;
use common::*;
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

struct World {
    tmp: tempfile::TempDir,
    client_dir: PathBuf,
    server: Option<Server>,
    url: String,
    a: PathBuf,
    b: PathBuf,
}

impl World {
    fn client(&self, args: &[&str]) -> std::process::Output {
        run(args, &self.client_dir, None)
    }
    fn ok(&self, args: &[&str]) -> String {
        let out = self.client(args);
        assert!(
            out.status.success(),
            "stemma {args:?} failed:\n{}",
            text(&out)
        );
        text(&out)
    }
    fn fails(&self, args: &[&str]) -> String {
        let out = self.client(args);
        assert!(
            !out.status.success(),
            "stemma {args:?} should fail:\n{}",
            text(&out)
        );
        text(&out)
    }
    fn json(&self, args: &[&str]) -> Value {
        let out = self.client(args);
        assert!(
            out.status.success(),
            "stemma {args:?} failed:\n{}",
            text(&out)
        );
        serde_json::from_slice(&out.stdout)
            .unwrap_or_else(|e| panic!("not json ({e}): {}", text(&out)))
    }
    /// `stemma reconcile <folder> --json ...`
    fn rec(&self, folder: &Path, extra: &[&str]) -> Value {
        let mut args = vec!["reconcile", folder.to_str().unwrap(), "--json"];
        args.extend_from_slice(extra);
        self.json(&args)
    }
    fn put(&self, folder: &Path, rel: &str, data: &[u8]) {
        let p = folder.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, data).unwrap();
    }
    fn sync(&self, folder: &Path) -> String {
        self.ok(&["sync", folder.to_str().unwrap()])
    }
    fn down(&self, folder: &Path) -> String {
        self.ok(&["sync", folder.to_str().unwrap(), "--down"])
    }
    fn lines(&self) -> Vec<String> {
        let token = stored_token(&self.client_dir);
        let (status, body) = raw(
            self.server.as_ref().unwrap().port,
            "GET",
            "/api/projects/scotty",
            Some(&token),
        );
        assert_eq!(status, 200, "{body}");
        let v: Value = serde_json::from_str(&body).unwrap();
        v["lines"]
            .as_array()
            .unwrap()
            .iter()
            .map(|l| l["name"].as_str().unwrap().to_owned())
            .collect()
    }
    /// What the server holds for a line.
    fn server_tree(&self, line: &str) -> BTreeMap<String, Vec<u8>> {
        let out = self
            .tmp
            .path()
            .join(format!("checkout-{}", self.lines().len() + rand()));
        let store = self.tmp.path().join("store");
        let o = run(
            &[
                "--data-dir",
                store.to_str().unwrap(),
                "checkout",
                "scotty",
                line,
                "--to",
                out.to_str().unwrap(),
            ],
            &self.client_dir,
            None,
        );
        assert!(o.status.success(), "{}", text(&o));
        tree(&out)
    }
}

fn rand() -> usize {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static N: AtomicUsize = AtomicUsize::new(0);
    N.fetch_add(1, Ordering::SeqCst)
}

fn tree(root: &Path) -> BTreeMap<String, Vec<u8>> {
    fn rec(base: &Path, dir: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
        for e in fs::read_dir(dir).unwrap() {
            let e = e.unwrap();
            let rel = e
                .path()
                .strip_prefix(base)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            if rel.starts_with(".stemma-trash") {
                continue;
            }
            if e.file_type().unwrap().is_dir() {
                rec(base, &e.path(), out);
            } else {
                out.insert(rel, fs::read(e.path()).unwrap());
            }
        }
    }
    let mut out = BTreeMap::new();
    rec(root, root, &mut out);
    out
}

fn s(v: &[(&str, &[u8])]) -> BTreeMap<String, Vec<u8>> {
    v.iter().map(|(k, d)| ((*k).into(), d.to_vec())).collect()
}

fn pattern(len: usize, seed: usize) -> Vec<u8> {
    (0..len).map(|i| ((i * 31 + seed) % 251) as u8).collect()
}

fn paths(v: &Value) -> Vec<String> {
    let mut p: Vec<String> = v
        .as_array()
        .unwrap()
        .iter()
        .map(|x| {
            format!(
                "{}:{}",
                x["path"].as_str().unwrap(),
                x["op"].as_str().or(x["kind"].as_str()).unwrap()
            )
        })
        .collect();
    p.sort();
    p
}

/// Both computers start from the same version: song.als, kick.wav, notes.md on `main`.
fn world() -> World {
    let (tmp, client_dir, server) = start();
    let url = format!("http://127.0.0.1:{}", server.port);
    let a = tmp.path().join("laptop");
    let b = tmp.path().join("mac");
    fs::create_dir_all(&a).unwrap();
    fs::create_dir_all(&b).unwrap();
    let w = World {
        tmp,
        client_dir,
        server: Some(server),
        url,
        a,
        b,
    };
    let out = run(
        &[
            "login",
            &w.url,
            "--user",
            "admin",
            "--password-stdin",
            "--device",
            "ci",
        ],
        &w.client_dir,
        Some(&format!("{PASSWORD}\n")),
    );
    assert!(out.status.success(), "{}", text(&out));
    w.put(&w.a, "song.als", b"project v1");
    w.put(&w.a, "kick.wav", &pattern(300_000, 1));
    w.put(&w.a, "notes.md", b"# notes\n");
    w.ok(&[
        "link",
        "scotty",
        "--dir",
        w.a.to_str().unwrap(),
        "--line",
        "main",
        "--create",
    ]);
    w.sync(&w.a);
    w.ok(&[
        "link",
        "scotty",
        "--dir",
        w.b.to_str().unwrap(),
        "--line",
        "main",
    ]);
    w.down(&w.b);
    assert_eq!(tree(&w.a), tree(&w.b));
    w
}

/// The mac saves new work on main; the laptop edits other files and one of the same.
fn diverge(w: &World) {
    w.put(&w.b, "notes.md", b"# notes\nmac added a line\n");
    w.put(&w.b, "kick.wav", &pattern(300_000, 2));
    w.put(&w.b, "drums.wav", &pattern(50_000, 3));
    w.sync(&w.b);
    w.put(&w.a, "song.als", b"project v2 (laptop)");
    w.put(&w.a, "kick.wav", &pattern(300_000, 4));
    w.put(&w.a, "bridge.wav", &pattern(60_000, 5));
}

#[test]
fn a_diverged_folder_reports_all_three_sides() {
    let w = world();
    // Nothing yet: the laptop matches the node.
    assert_eq!(w.rec(&w.a, &[])["state"], "synced");
    diverge(&w);
    let v = w.rec(&w.a, &[]);
    assert_eq!(v["state"], "diverged");
    assert_eq!(
        paths(&v["mine"]),
        vec!["bridge.wav:added", "kick.wav:modified", "song.als:modified"]
    );
    let plan = &v["plan"];
    assert_eq!(
        paths(&plan["apply"]),
        vec!["drums.wav:add", "notes.md:replace"]
    );
    assert_eq!(paths(&plan["conflicts"]), vec!["kick.wav:both_modified"]);
    assert_eq!(
        paths(&plan["mine_only"]),
        vec!["bridge.wav:added", "song.als:modified"]
    );
    assert_eq!(v["theirs"].as_array().unwrap().len(), 1);
    // Looking changes nothing.
    assert!(tree(&w.a).contains_key("bridge.wav") && !tree(&w.a).contains_key("drums.wav"));
}

#[test]
fn merging_in_place_keeps_my_work_and_pushes_as_a_fast_forward() {
    let w = world();
    diverge(&w);
    let before = tree(&w.a);

    // A conflict needs a choice, and a preview changes nothing.
    let err = w.fails(&["reconcile", w.a.to_str().unwrap(), "--apply", "--yes"]);
    assert!(err.contains("kick.wav"), "{err}");
    let preview = w.rec(
        &w.a,
        &["--apply", "--choose", "kick.wav=both", "--label", "sam"],
    );
    assert!(preview["applied"].is_null());
    assert_eq!(
        paths(&preview["items"]),
        vec!["drums.wav:add", "kick (sam).wav:add", "notes.md:replace"]
    );
    assert_eq!(tree(&w.a), before);

    let done = w.rec(
        &w.a,
        &[
            "--apply",
            "--choose",
            "kick.wav=both",
            "--label",
            "sam",
            "--yes",
        ],
    );
    assert_eq!(done["applied"]["added"], 2);
    assert_eq!(done["applied"]["replaced"], 1);
    // Everything replaced matched the base, so nothing needed saving aside.
    assert_eq!(done["applied"]["kept"], 0);

    let mine_kick = pattern(300_000, 4);
    let theirs_kick = pattern(300_000, 2);
    let merged = s(&[
        ("song.als", b"project v2 (laptop)"),
        ("notes.md", b"# notes\nmac added a line\n"),
    ]);
    let t = tree(&w.a);
    for (k, v) in &merged {
        assert_eq!(&t[k], v, "{k}");
    }
    assert_eq!(t["kick.wav"], mine_kick);
    assert_eq!(t["kick (sam).wav"], theirs_kick);
    assert_eq!(t["drums.wav"], pattern(50_000, 3));
    assert_eq!(t["bridge.wav"], pattern(60_000, 5));

    // Now the folder sits on the node's newest version, and what differs is my kept work.
    let v = w.rec(&w.a, &[]);
    assert_eq!(v["state"], "pending");
    assert_eq!(
        paths(&v["mine"]),
        vec![
            "bridge.wav:added",
            "kick (sam).wav:added",
            "kick.wav:modified", // mine, kept in place beside theirs
            "song.als:modified"
        ]
    );

    // Pushing is a normal fast-forward: no branch, and the mac can bring it down.
    let out = w.sync(&w.a);
    assert!(
        !out.contains("branch") && !out.contains("own line"),
        "{out}"
    );
    assert!(
        w.lines().iter().all(|l| !l.contains("diverged")),
        "{:?}",
        w.lines()
    );
    assert_eq!(w.server_tree("main"), tree(&w.a));
    w.down(&w.b);
    assert_eq!(tree(&w.b), tree(&w.a));
    assert_eq!(w.rec(&w.a, &[])["state"], "synced");
}

#[test]
fn choosing_theirs_keeps_my_version_in_the_recovery_folder() {
    let w = world();
    diverge(&w);
    let done = w.rec(&w.a, &["--apply", "--choose", "kick.wav=theirs", "--yes"]);
    assert_eq!(done["applied"]["kept"], 1);
    assert_eq!(tree(&w.a)["kick.wav"], pattern(300_000, 2));
    let trash = done["trash"].as_str().unwrap();
    assert_eq!(
        fs::read(Path::new(trash).join("kick.wav")).unwrap(),
        pattern(300_000, 4)
    );
    // Choosing mine keeps the folder's file and brings in the rest.
    let w2 = world();
    diverge(&w2);
    w2.rec(&w2.a, &["--apply", "--choose", "kick.wav=mine", "--yes"]);
    assert_eq!(tree(&w2.a)["kick.wav"], pattern(300_000, 4));
    assert_eq!(tree(&w2.a)["drums.wav"], pattern(50_000, 3));
}

#[test]
fn stash_sets_changes_aside_and_reapply_puts_them_back() {
    let w = world();
    diverge(&w);
    let r = w.rec(&w.a, &["--stash"]);
    assert_eq!(r["stashed"], 3); // song.als, kick.wav, bridge.wav
                                 // The folder is now exactly the node's newest version.
    assert_eq!(tree(&w.a), w.server_tree("main"));
    let v = w.rec(&w.a, &[]);
    assert_eq!(v["state"], "synced");
    assert_eq!(v["stash"]["files"], 3);
    // A second stash is refused while one waits.
    w.put(&w.a, "scratch.txt", b"x");
    let err = w.fails(&["reconcile", w.a.to_str().unwrap(), "--stash"]);
    assert!(err.contains("already a stash"), "{err}");
    fs::remove_file(w.a.join("scratch.txt")).unwrap();

    // Reapplying needs a choice for the file both sides changed.
    let err = w.fails(&["reconcile", w.a.to_str().unwrap(), "--reapply", "--yes"]);
    assert!(err.contains("kick.wav"), "{err}");
    let done = w.rec(&w.a, &["--reapply", "--choose", "kick.wav=both", "--yes"]);
    assert!(done["applied"].is_object());
    let t = tree(&w.a);
    assert_eq!(t["song.als"], b"project v2 (laptop)");
    assert_eq!(t["bridge.wav"], pattern(60_000, 5));
    assert_eq!(t["kick.wav"], pattern(300_000, 2)); // the node's stays in place
    assert_eq!(t["kick (mine).wav"], pattern(300_000, 4)); // mine beside it
    assert!(w.rec(&w.a, &[])["stash"].is_null());
    // And it pushes.
    w.sync(&w.a);
    assert_eq!(w.server_tree("main"), tree(&w.a));
}

#[test]
fn take_theirs_pushes_my_work_to_its_own_line_first() {
    let w = world();
    diverge(&w);
    let before_lines = w.lines();
    let err = w.fails(&["reconcile", w.a.to_str().unwrap(), "--take-theirs"]);
    assert!(err.contains("--yes"), "{err}");
    assert_eq!(tree(&w.a)["song.als"], b"project v2 (laptop)");

    w.rec(&w.a, &["--take-theirs", "--yes"]);
    assert_eq!(tree(&w.a), w.server_tree("main"));
    // My changes were not lost: they are on a new line on the node.
    let new: Vec<String> = w
        .lines()
        .into_iter()
        .filter(|l| !before_lines.contains(l))
        .collect();
    assert_eq!(new.len(), 1, "{:?}", w.lines());
    let mine = w.server_tree(&new[0]);
    assert_eq!(mine["song.als"], b"project v2 (laptop)");
    assert_eq!(mine["bridge.wav"], pattern(60_000, 5));
    // The folder still follows main and is clean.
    assert_eq!(w.rec(&w.a, &[])["state"], "synced");
}

#[test]
fn take_theirs_without_pushing_keeps_my_files_in_the_recovery_folder() {
    let w = world();
    diverge(&w);
    let before_lines = w.lines();
    let r = w.rec(&w.a, &["--take-theirs", "--no-push", "--yes"]);
    assert_eq!(tree(&w.a), w.server_tree("main"));
    assert_eq!(w.lines(), before_lines);
    let kept = r["kept"].as_str().expect("a recovery folder");
    assert_eq!(
        fs::read(Path::new(kept).join("song.als")).unwrap(),
        b"project v2 (laptop)"
    );
}

#[test]
fn offline_the_cached_base_still_lists_what_changed_here() {
    let mut w = world();
    // One online look fills the cache of the base version's file list.
    assert_eq!(w.rec(&w.a, &[])["state"], "synced");
    w.put(&w.a, "song.als", b"edited offline");
    w.put(&w.a, "new.wav", b"new");
    drop(w.server.take());
    let v = w.rec(&w.a, &[]);
    assert_eq!(v["state"], "offline");
    assert_eq!(
        paths(&v["mine"]),
        vec!["new.wav:added", "song.als:modified"]
    );
    assert!(v["detail"].is_string());
}
