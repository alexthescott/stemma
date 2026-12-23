//! End to end: two computers share a line on a real server, their folders diverge, and the
//! files-only reconcile flow (`stemma reconcile`) brings them together without losing anything.
//! "Laptop" is folder A, "mac" is folder B; both follow the `main` line.

use crate::common::{self, *};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

struct World {
    tmp: tempfile::TempDir,
    client_dir: PathBuf,
    server: Option<Server>,
    url: String,
    /// Every client call goes through this, so a test can see what was downloaded.
    proxy: CountingProxy,
    a: PathBuf,
    b: PathBuf,
}

impl World {
    fn client(&self, args: &[&str]) -> std::process::Output {
        run(args, &self.client_dir, None)
    }
    fn ok(&self, args: &[&str]) -> String {
        client_ok(&self.client_dir, args)
    }
    fn fails(&self, args: &[&str]) -> String {
        client_fails(&self.client_dir, args)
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
            .join(format!("checkout-{}", self.lines().len() as u64 + unique()));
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

/// The folder's files, leaving out the recovery folder.
fn tree(root: &Path) -> BTreeMap<String, Vec<u8>> {
    let mut t = common::tree(root);
    t.retain(|rel, _| !rel.starts_with(".stemma-trash"));
    t
}

fn s(v: &[(&str, &[u8])]) -> BTreeMap<String, Vec<u8>> {
    v.iter().map(|(k, d)| ((*k).into(), d.to_vec())).collect()
}

fn pattern(len: usize, seed: usize) -> Vec<u8> {
    (0..len)
        .map(|i| u8::try_from((i * 31 + seed) % 251).unwrap())
        .collect()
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
    let proxy = CountingProxy::new(server.port);
    let url = format!("http://127.0.0.1:{}", proxy.port);
    let a = tmp.path().join("laptop");
    let b = tmp.path().join("mac");
    fs::create_dir_all(&a).unwrap();
    fs::create_dir_all(&b).unwrap();
    let w = World {
        tmp,
        client_dir,
        server: Some(server),
        url,
        proxy,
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

/// The plan names the empty folders it makes and removes; a folder-only change used to show as
/// nothing at all, and the folder went without a word.
#[test]
fn the_plan_counts_empty_folders_it_makes_and_removes() {
    let w = world();
    fs::create_dir(w.b.join("Old Takes")).unwrap();
    w.sync(&w.b);
    w.down(&w.a);
    assert!(w.a.join("Old Takes").is_dir());
    fs::remove_dir(w.b.join("Old Takes")).unwrap();
    fs::create_dir_all(w.b.join("Ableton Project Info")).unwrap();
    w.sync(&w.b);
    w.put(&w.a, "bridge.wav", b"mine");

    let preview = w.rec(&w.a, &["--apply"]);
    assert_eq!(
        preview["folders"]["made"],
        serde_json::json!(["Ableton Project Info"])
    );
    assert_eq!(
        preview["folders"]["removed"],
        serde_json::json!(["Old Takes"])
    );
    assert!(w.a.join("Old Takes").is_dir(), "a preview changes nothing");

    let done = w.rec(&w.a, &["--apply", "--yes"]);
    assert_eq!(done["folders"], preview["folders"]);
    assert!(!w.a.join("Old Takes").exists());
    assert!(w.a.join("Ableton Project Info").is_dir());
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

// Moves. Reorganising a project on one computer must not make the others download what they
// already hold: a move arrives as a delete and an add, and the add is copied from the folder.
// The proxy counts what the node sent, so each test pins the network cost, not only the result.

/// Big enough that downloading even one of them would dwarf every manifest and reply.
const SAMPLE: usize = 400_000;
/// What a follow may cost without fetching a sample: manifests, the project, a little JSON.
const CHATTER: u64 = SAMPLE as u64 / 4;

/// Both folders also hold three samples, synced. Returns the world with the proxy count at zero
/// for what follows (read `w.proxy.received()` before and after).
fn world_with_samples() -> World {
    let w = world();
    for (i, name) in ["drums/kick.wav", "drums/snare.wav", "keys/pad.wav"]
        .iter()
        .enumerate()
    {
        w.put(&w.a, name, &pattern(SAMPLE, 10 + i));
    }
    w.sync(&w.a);
    let before = w.proxy.received();
    w.down(&w.b);
    assert!(
        w.proxy.received() - before >= 3 * SAMPLE as u64,
        "a first download is counted (the proxy sees the transfer)"
    );
    assert_eq!(tree(&w.a), tree(&w.b));
    w
}

/// The laptop moves `drums/` under `samples/` and renames the pad, then pushes.
fn reorganise_on_a(w: &World) {
    fs::create_dir_all(w.a.join("samples")).unwrap();
    fs::rename(w.a.join("drums"), w.a.join("samples/drums")).unwrap();
    fs::rename(w.a.join("keys/pad.wav"), w.a.join("keys/pad-warm.wav")).unwrap();
    let out = w.sync(&w.a);
    assert!(
        out.contains("sent 0 files (0 B)"),
        "a move uploads nothing: {out}"
    );
}

#[test]
fn a_followed_move_is_copied_not_downloaded() {
    let w = world_with_samples();
    reorganise_on_a(&w);
    let before = w.proxy.received();
    let out = w.down(&w.b);
    let cost = w.proxy.received() - before;
    assert_eq!(tree(&w.b), tree(&w.a));
    assert!(out.contains("3 moved here without downloading"), "{out}");
    assert!(cost < CHATTER, "downloaded {cost} bytes for a move: {out}");
    assert!(
        !w.b.join("drums").exists(),
        "the emptied folder is tidied away"
    );
    assert!(w.sync(&w.b).contains("Up to date"), "no phantom changes");
}

#[test]
fn a_move_on_a_cold_hash_cache_is_still_free() {
    let w = world_with_samples();
    reorganise_on_a(&w);
    // Whatever the client remembers about file hashes is gone: the scan must hash again.
    for e in fs::read_dir(&w.client_dir).unwrap().flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if name.contains("hash") || name.contains("cache") {
            let _ = fs::remove_file(e.path());
            let _ = fs::remove_dir_all(e.path());
        }
    }
    let before = w.proxy.received();
    let out = w.down(&w.b);
    let cost = w.proxy.received() - before;
    assert_eq!(tree(&w.b), tree(&w.a));
    assert!(cost < CHATTER, "downloaded {cost} bytes for a move: {out}");
}

#[test]
fn bringing_in_a_move_keeps_my_work_and_downloads_nothing_moved() {
    let w = world_with_samples();
    reorganise_on_a(&w);
    // The mac has its own work: an edit to a file the laptop left alone, and a new file.
    w.put(&w.b, "notes.md", b"# notes\nmac's idea\n");
    w.put(&w.b, "idea.wav", b"hum");
    let preview = w.rec(&w.b, &["--apply"]);
    assert!(preview["applied"].is_null());
    let before = w.proxy.received();
    let done = w.rec(&w.b, &["--apply", "--yes"]);
    let cost = w.proxy.received() - before;
    assert_eq!(done["applied"]["moved"], 3, "{done}");
    assert_eq!(done["applied"]["deleted"], 3, "{done}");
    assert_eq!(done["applied"]["kept"], 0, "the node has the old names");
    assert!(cost < CHATTER, "downloaded {cost} bytes for a move: {done}");
    let t = tree(&w.b);
    assert_eq!(t["notes.md"], b"# notes\nmac's idea\n");
    assert_eq!(t["idea.wav"], b"hum");
    assert_eq!(t["samples/drums/kick.wav"], pattern(SAMPLE, 10));
    assert_eq!(t["keys/pad-warm.wav"], pattern(SAMPLE, 12));
    assert!(!t.contains_key("drums/kick.wav") && !t.contains_key("keys/pad.wav"));
}

#[test]
fn take_theirs_after_a_move_downloads_nothing_moved() {
    let w = world_with_samples();
    reorganise_on_a(&w);
    w.put(&w.b, "notes.md", b"# notes\nmac's idea\n");
    let before = w.proxy.received();
    w.rec(&w.b, &["--take-theirs", "--no-push", "--yes"]);
    let cost = w.proxy.received() - before;
    assert_eq!(tree(&w.b), w.server_tree("main"));
    assert!(cost < CHATTER, "downloaded {cost} bytes for a move");
}

/// The laptop moves a sample the mac has edited in place. The mac's bytes are not the node's, so
/// the new name has to be downloaded; the old name is a choice, and choosing theirs keeps the
/// mac's edit in the recovery folder.
#[test]
fn a_move_of_a_file_i_edited_is_a_conflict_and_my_edit_is_kept() {
    let w = world_with_samples();
    reorganise_on_a(&w);
    let mine = pattern(SAMPLE, 99);
    w.put(&w.b, "keys/pad.wav", &mine);
    let v = w.rec(&w.b, &["--apply"]);
    let conflicts = paths(&v["conflicts"]);
    assert_eq!(conflicts, vec!["keys/pad.wav:theirs_deleted"], "{v}");
    let before = w.proxy.received();
    let done = w.rec(
        &w.b,
        &["--apply", "--choose", "keys/pad.wav=theirs", "--yes"],
    );
    let cost = w.proxy.received() - before;
    assert_eq!(done["applied"]["kept"], 1, "{done}");
    assert_eq!(
        done["applied"]["moved"], 2,
        "the drums still move for free: {done}"
    );
    assert!(
        cost >= SAMPLE as u64,
        "the pad is fetched: the folder lacks its bytes"
    );
    assert!(cost < SAMPLE as u64 + CHATTER, "and only the pad: {cost}");
    let trash = done["trash"].as_str().unwrap();
    assert_eq!(
        fs::read(Path::new(trash).join("keys/pad.wav")).unwrap(),
        mine
    );
    assert_eq!(tree(&w.b)["keys/pad-warm.wav"], pattern(SAMPLE, 12));
}

/// Both computers moved the same sample, to different places. Nothing is downloaded and nothing
/// needs a choice: the folder ends up with the sample in both places, theirs and mine.
#[test]
fn both_sides_moved_the_same_file() {
    let w = world_with_samples();
    fs::create_dir_all(w.a.join("a")).unwrap();
    fs::rename(w.a.join("keys/pad.wav"), w.a.join("a/pad.wav")).unwrap();
    w.sync(&w.a);
    fs::create_dir_all(w.b.join("b")).unwrap();
    fs::rename(w.b.join("keys/pad.wav"), w.b.join("b/pad.wav")).unwrap();
    let v = w.rec(&w.b, &["--apply"]);
    assert!(paths(&v["conflicts"]).is_empty(), "{v}");
    let before = w.proxy.received();
    let done = w.rec(&w.b, &["--apply", "--yes"]);
    let cost = w.proxy.received() - before;
    assert_eq!(done["applied"]["moved"], 1, "{done}");
    assert!(cost < CHATTER, "downloaded {cost} bytes");
    let t = tree(&w.b);
    assert_eq!(t["a/pad.wav"], pattern(SAMPLE, 12));
    assert_eq!(t["b/pad.wav"], pattern(SAMPLE, 12));
    assert!(!t.contains_key("keys/pad.wav"));
}

fn set_read_only(file: &Path) {
    let mut p = fs::metadata(file).unwrap().permissions();
    p.set_readonly(true);
    fs::set_permissions(file, p).unwrap();
}

/// Samples copied off a disc or out of a zip are often read-only. Windows then refuses to replace
/// them, which once read as "open in another program" for ever.
#[test]
fn read_only_files_follow_the_line_like_any_other() {
    let w = world_with_samples();
    for name in ["kick.wav", "notes.md", "song.als", "keys/pad.wav"] {
        set_read_only(&w.b.join(name));
    }
    w.put(&w.a, "kick.wav", &pattern(300_000, 7));
    fs::remove_file(w.a.join("notes.md")).unwrap();
    fs::rename(w.a.join("keys/pad.wav"), w.a.join("keys/pad-warm.wav")).unwrap();
    w.sync(&w.a);
    let before = w.proxy.received();
    let out = w.down(&w.b);
    assert_eq!(tree(&w.b), tree(&w.a));
    assert!(out.contains("1 moved here without downloading"), "{out}");
    assert!(
        w.proxy.received() - before < 300_000 + SAMPLE as u64,
        "the read-only file that moved was not downloaded: {out}"
    );

    // With work of my own in it, and theirs chosen: mine is kept first.
    let mine = w.b.join("song.als");
    // Through a new file, as programs that save over a read-only one do.
    fs::remove_file(&mine).unwrap();
    fs::write(&mine, b"mine").unwrap();
    set_read_only(&mine);
    w.put(&w.a, "song.als", b"theirs");
    w.sync(&w.a);
    let v = w.rec(&w.b, &["--apply", "--yes", "--choose", "song.als=theirs"]);
    assert_eq!(v["applied"]["kept"], 1, "{v}");
    assert_eq!(tree(&w.b), tree(&w.a));
}

/// `stems` was a bounced file and is now a folder of stems; `takes/` was a folder and is now one
/// file. Every way of following the line has to manage both.
#[test]
fn a_file_that_became_a_folder_and_a_folder_that_became_a_file_are_followed() {
    let swapped = || {
        let w = world();
        w.put(&w.a, "stems", b"one bounce");
        w.put(&w.a, "takes/1.wav", b"take 1");
        w.put(&w.a, "takes/deep/2.wav", b"take 2");
        w.sync(&w.a);
        w.down(&w.b);
        fs::remove_file(w.a.join("stems")).unwrap();
        w.put(&w.a, "stems/kick.wav", b"kick");
        w.put(&w.a, "stems/deep/snare.wav", b"snare");
        fs::remove_dir_all(w.a.join("takes")).unwrap();
        w.put(&w.a, "takes", b"the comp");
        w.sync(&w.a);
        // What the system leaves in a folder does not hold it back.
        w.put(&w.b, "takes/deep/desktop.ini", b"junk");
        w
    };
    let done = |w: &World| {
        assert_eq!(tree(&w.b), tree(&w.a));
        assert!(w.sync(&w.b).contains("Up to date"), "no phantom changes");
    };
    let w = swapped();
    w.down(&w.b);
    done(&w);

    let w = swapped();
    w.rec(&w.b, &["--apply", "--yes"]);
    done(&w);

    let w = swapped();
    let b = w.b.to_str().unwrap();
    w.ok(&["sync", b, "--down", "--hard", "--yes"]);
    done(&w);

    // Work of mine inside the folder that has to go: named, and nothing is touched.
    let w = swapped();
    w.put(&w.b, "takes/mine.wav", b"only here");
    let before = tree(&w.b);
    let b = w.b.to_str().unwrap();
    let out = w.fails(&["reconcile", b, "--apply", "--yes"]);
    assert!(out.contains("takes/mine.wav"), "{out}");
    assert_eq!(tree(&w.b), before);
}
