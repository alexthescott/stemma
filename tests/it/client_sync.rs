//! End to end: link a real folder to a project on a real server and sync it, with the real client.

use crate::common::*;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

struct World {
    tmp: tempfile::TempDir,
    client_dir: PathBuf,
    server: Server,
    url: String,
    folder: PathBuf,
}

impl World {
    /// Someone else adds a version (`theirs.txt`) to `shared`'s line while this folder is away.
    fn someone_else_commits(&self) {
        let other = self.tmp.path().join("other");
        fs::create_dir_all(&other).unwrap();
        fs::write(other.join("theirs.txt"), b"their work").unwrap();
        self.store_ok(&[
            "snapshot",
            "shared",
            "--dir",
            other.to_str().unwrap(),
            "--line",
            LINE,
            "-m",
            "someone else",
        ]);
    }

    fn store(&self) -> PathBuf {
        self.tmp.path().join("store")
    }

    fn ok(&self, args: &[&str]) -> String {
        client_ok(&self.client_dir, args)
    }

    fn fails(&self, args: &[&str]) -> String {
        client_fails(&self.client_dir, args)
    }

    /// Runs a server-side (local store) command.
    fn store_cmd(&self, args: &[&str]) -> std::process::Output {
        let store = self.store();
        let mut full = vec!["--data-dir", store.to_str().unwrap()];
        full.extend_from_slice(args);
        run(&full, &self.client_dir, None)
    }

    fn store_ok(&self, args: &[&str]) -> String {
        let out = self.store_cmd(args);
        assert!(
            out.status.success(),
            "stemma {args:?} failed:\n{}",
            text(&out)
        );
        text(&out)
    }

    fn login(&self) {
        let out = run(
            &[
                "login",
                &self.url,
                "--user",
                "admin",
                "--password-stdin",
                "--device",
                "ci",
            ],
            &self.client_dir,
            Some(&format!("{PASSWORD}\n")),
        );
        assert!(out.status.success(), "{}", text(&out));
    }

    fn link(&self, project: &str) -> String {
        self.ok(&[
            "link",
            project,
            "--dir",
            self.folder.to_str().unwrap(),
            "--create",
        ])
    }

    fn put(&self, rel: &str, data: &[u8]) {
        let p = self.folder.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, data).unwrap();
    }

    /// What the server holds for a line, checked out into a fresh directory.
    fn server_tree(&self, project: &str, line: &str) -> BTreeMap<String, Vec<u8>> {
        let out = self.tmp.path().join(format!("checkout-{}", unique()));
        self.store_ok(&["checkout", project, line, "--to", out.to_str().unwrap()]);
        tree(&out)
    }

    fn versions(&self, project: &str, line: &str) -> usize {
        let out = self.store_cmd(&["log", project, "--line", line]);
        text(&out)
            .lines()
            .filter(|l| l.starts_with("snapshot "))
            .count()
    }
}

fn start_world() -> World {
    let (tmp, client_dir, server) = start();
    let url = format!("http://127.0.0.1:{}", server.port);
    let folder = tmp.path().join("music");
    fs::create_dir_all(&folder).unwrap();
    World {
        tmp,
        client_dir,
        server,
        url,
        folder,
    }
}

fn signed_in_world() -> World {
    let w = start_world();
    w.login();
    w
}

fn pattern(len: usize, seed: usize) -> Vec<u8> {
    (0..len)
        .map(|i| u8::try_from((i * 31 + seed) % 251).unwrap())
        .collect()
}

const LINE: &str = "admin@ci";

#[test]
fn first_sync_no_op_resync_then_edits_renames_and_deletes() {
    let w = signed_in_world();
    w.put("song.als", b"project file v1");
    w.put("Samples/kick.wav", &pattern(3 * 1024 * 1024, 1));
    w.put("docs/readme.md", b"# my album\n");
    w.put(".DS_Store", b"junk");
    w.put("Backup/old.als", b"autosave");
    #[cfg(unix)]
    {
        w.put("bad|name.txt", b"windows cannot have this");
        std::os::unix::fs::symlink("/etc/hosts", w.folder.join("link-to-hosts")).unwrap();
    }

    let linked = w.link("music");
    assert!(
        linked.contains("Created project") && linked.contains(LINE),
        "{linked}"
    );

    // First sync: everything real goes up; junk, the bad name and the symlink do not, with warnings.
    let out = w.ok(&["sync"]);
    assert!(out.contains("Synced") && out.contains("3 new"), "{out}");
    #[cfg(unix)]
    {
        assert!(
            out.contains("bad|name.txt") && out.contains("Windows"),
            "{out}"
        );
        assert!(out.contains("symlink"), "{out}");
    }
    let expect: BTreeMap<String, Vec<u8>> = [
        ("song.als", b"project file v1".to_vec()),
        ("Samples/kick.wav", pattern(3 * 1024 * 1024, 1)),
        ("docs/readme.md", b"# my album\n".to_vec()),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_owned(), v))
    .collect();
    assert!(
        w.server_tree("music", LINE) == expect,
        "server content differs from the folder"
    );
    assert_eq!(w.versions("music", LINE), 1);
    assert_eq!(w.versions("music", "main"), 0, "main is untouched");
    assert!(text(&w.store_cmd(&["verify"])).contains("all OK"));

    // Nothing changed: nothing is sent and no version is made.
    let out = w.ok(&["sync"]);
    assert!(out.contains("Up to date"), "{out}");
    assert_eq!(w.versions("music", LINE), 1);

    // Edit one file, add one, rename one, delete one.
    let mut kick = pattern(3 * 1024 * 1024, 1);
    kick[1_000_000] ^= 0xff;
    w.put("Samples/kick.wav", &kick);
    w.put("new.txt", b"brand new");
    fs::rename(
        w.folder.join("docs/readme.md"),
        w.folder.join("docs/README-final.md"),
    )
    .unwrap();
    fs::remove_file(w.folder.join("song.als")).unwrap();
    let out = w.ok(&["sync"]);
    assert!(
        out.contains("2 new") && out.contains("1 changed") && out.contains("2 removed"),
        "{out}"
    );
    assert!(
        out.contains("sent 2 files"),
        "only the edited and the new file travel; the rename is free: {out}"
    );
    let expect: BTreeMap<String, Vec<u8>> = [
        ("Samples/kick.wav", kick),
        ("new.txt", b"brand new".to_vec()),
        ("docs/README-final.md", b"# my album\n".to_vec()),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_owned(), v))
    .collect();
    assert!(
        w.server_tree("music", LINE) == expect,
        "server content differs after the edits"
    );
    assert_eq!(
        w.versions("music", LINE),
        2,
        "history keeps the old version"
    );
    // Syncing never touches the local folder.
    assert!(w.folder.join("Backup/old.als").exists() && w.folder.join(".DS_Store").exists());
    assert!(text(&w.store_cmd(&["verify"])).contains("all OK"));
}

#[test]
fn big_files_go_up_in_pieces_byte_for_byte() {
    let w = signed_in_world();
    let big = pattern(40 * 1024 * 1024 + 12_345, 7); // over the piece threshold, not a multiple of the piece size
    w.put("mix/final.wav", &big);
    w.put("tiny.txt", b"t");
    w.link("big");
    // Bytes over HTTP, not a clone handed over: this is about the pieces.
    let out = run_with(&["sync"], &w.client_dir, None, &[("STEMMA_NO_CLONES", "1")]);
    assert!(out.status.success(), "{}", text(&out));
    let out = text(&out);
    assert!(out.contains("Synced") && out.contains("2 new"), "{out}");
    assert!(!w.store().join("files").exists(), "nothing was handed over");
    let t = w.server_tree("big", LINE);
    assert!(t["mix/final.wav"] == big, "40 MB file differs");
    assert_eq!(t["tiny.txt"], b"t");
    // And a second round costs nothing.
    assert!(w.ok(&["sync"]).contains("Up to date"));
}

/// A folder on the node's own computer and volume: big files are handed over as clones and share
/// disk space with the folder; small ones are sent. Where the temp folder cannot clone, the bytes
/// are sent and the result is the same.
#[test]
fn big_files_on_this_computer_are_handed_over_as_clones() {
    let w = signed_in_world();
    let take = pattern(9 * 1024 * 1024 + 5, 3);
    w.put("Samples/take.wav", &take);
    w.put("song.als", b"project");
    w.link("handed");
    let out = w.ok(&["sync"]);
    assert!(out.contains("Synced") && out.contains("2 new"), "{out}");
    let t = w.server_tree("handed", LINE);
    assert!(t["Samples/take.wav"] == take, "the take differs");
    assert_eq!(t["song.als"], b"project");
    if cfg!(target_os = "macos") {
        assert!(
            w.store().join("files").is_dir(),
            "APFS: the take is a clone"
        );
    }
    // Editing the take in place never changes the version already synced.
    fs::write(
        w.folder.join("Samples/take.wav"),
        pattern(9 * 1024 * 1024 + 5, 4),
    )
    .unwrap();
    let t = w.server_tree("handed", LINE);
    assert!(t["Samples/take.wav"] == take);
    let out = w.ok(&["sync"]);
    assert!(out.contains("Synced"), "{out}");
    let edited = w.server_tree("handed", LINE)["Samples/take.wav"].clone();
    assert!(edited != take);

    // Brought down into a second folder on this computer: a clone of the node's copy where the
    // drive allows, and in any case exactly the stored bytes, with nothing left in the store's tmp.
    let second = w.tmp.path().join("second");
    fs::create_dir_all(&second).unwrap();
    let s = second.to_str().unwrap();
    w.ok(&["link", "handed", "--dir", s]);
    let out = w.ok(&["sync", "--down", s]);
    assert!(out.contains("2 files written"), "{out}");
    assert!(fs::read(second.join("Samples/take.wav")).unwrap() == edited);
    fs::write(second.join("Samples/take.wav"), b"scribbled over").unwrap();
    assert!(w.server_tree("handed", LINE)["Samples/take.wav"] == edited);
    let lent: Vec<_> = fs::read_dir(w.store().join("tmp"))
        .unwrap()
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().starts_with("out-"))
        .collect();
    assert!(lent.is_empty(), "lent clones are given back");
}

#[test]
fn an_emptied_folder_is_refused_until_forced() {
    let w = signed_in_world();
    for i in 0..30 {
        w.put(
            &format!("takes/take-{i:02}.wav"),
            format!("take {i}").as_bytes(),
        );
    }
    w.link("takes");
    w.ok(&["sync"]);
    assert_eq!(w.versions("takes", LINE), 1);

    // Small deletions are normal.
    for i in 0..5 {
        fs::remove_file(w.folder.join(format!("takes/take-{i:02}.wav"))).unwrap();
    }
    assert!(w.ok(&["sync"]).contains("5 removed"));
    assert_eq!(w.versions("takes", LINE), 2);

    // Most of the folder vanishing (an unplugged drive, a wrong path) is not.
    for i in 5..28 {
        fs::remove_file(w.folder.join(format!("takes/take-{i:02}.wav"))).unwrap();
    }
    let err = w.fails(&["sync"]);
    assert!(
        err.contains("--force") && err.contains("unplugged"),
        "{err}"
    );
    assert_eq!(w.versions("takes", LINE), 2, "nothing was saved");
    assert_eq!(
        w.server_tree("takes", LINE).len(),
        25,
        "the server still has everything"
    );

    // Even removing every file is refused, and --force is the explicit way through.
    for i in 28..30 {
        fs::remove_file(w.folder.join(format!("takes/take-{i:02}.wav"))).unwrap();
    }
    assert!(w.fails(&["sync"]).contains("--force"));
    let out = w.ok(&["sync", "--force"]);
    assert!(out.contains("25 removed"), "{out}");
    assert_eq!(w.versions("takes", LINE), 3);
}

/// Reorganizing a folder moves every file to a new path. By path that looks like every file was
/// removed, but the files are all still here: nothing is lost, so it must not be refused.
#[test]
fn moving_files_into_new_folders_is_not_a_mass_removal() {
    let w = signed_in_world();
    for i in 0..40 {
        w.put(
            &format!("library/track-{i:02}.mp3"),
            format!("track {i}").as_bytes(),
        );
    }
    w.link("library");
    w.ok(&["sync"]);
    assert_eq!(w.versions("library", LINE), 1);

    // Every file moves into new folders, and a few new ones appear.
    for i in 0..40 {
        let from = w.folder.join(format!("library/track-{i:02}.mp3"));
        let to = w.folder.join(format!("sorted/{}/track-{i:02}.mp3", i % 4));
        fs::create_dir_all(to.parent().unwrap()).unwrap();
        fs::rename(from, to).unwrap();
    }
    for i in 0..3 {
        w.put(
            &format!("sorted/new-{i}.mp3"),
            format!("new {i}").as_bytes(),
        );
    }
    // No --force: 40 of 40 paths are gone, but none of the files are.
    let out = w.ok(&["sync"]);
    assert!(out.contains("Synced"), "{out}");
    assert_eq!(w.versions("library", LINE), 2);
    let on_server = w.server_tree("library", LINE);
    assert_eq!(on_server.len(), 43);
    assert_eq!(on_server["sorted/3/track-39.mp3"], b"track 39");
    // The moved files were adopted by content, not uploaded again.
    assert!(out.contains("3 file"), "only the 3 new files go up: {out}");
}

/// Moves do not hide real deletions: removing most of the files is still refused.
#[test]
fn moving_some_files_and_deleting_most_is_still_refused() {
    let w = signed_in_world();
    for i in 0..40 {
        w.put(
            &format!("library/track-{i:02}.mp3"),
            format!("track {i}").as_bytes(),
        );
    }
    w.link("library");
    w.ok(&["sync"]);
    for i in 0..40 {
        let from = w.folder.join(format!("library/track-{i:02}.mp3"));
        if i < 10 {
            let to = w.folder.join(format!("moved/track-{i:02}.mp3"));
            fs::create_dir_all(to.parent().unwrap()).unwrap();
            fs::rename(from, to).unwrap();
        } else if i < 36 {
            fs::remove_file(from).unwrap(); // 26 genuinely gone
        }
    }
    let err = w.fails(&["sync"]);
    assert!(err.contains("would remove 26 of"), "{err}");
    assert_eq!(w.versions("library", LINE), 1, "nothing was saved");
}

#[test]
fn a_line_that_moved_on_the_server_is_branched_never_overwritten() {
    let w = signed_in_world();
    w.put("song.als", b"v1");
    w.put("keep.txt", b"keep");
    w.link("shared");
    w.ok(&["sync"]);

    // Someone else adds a version on our line while we are away.
    w.someone_else_commits();
    assert_eq!(w.versions("shared", LINE), 2);

    w.put("song.als", b"v2 from the laptop");
    let out = w.ok(&["sync"]);
    assert!(
        out.contains("own line") && out.contains("diverged"),
        "{out}"
    );
    // Their version is the tip of our old line, untouched.
    assert_eq!(
        w.server_tree("shared", LINE).keys().collect::<Vec<_>>(),
        vec!["theirs.txt"]
    );
    assert_eq!(w.versions("shared", LINE), 2);

    // The link follows the new line, which holds our work and grows from where we started.
    let links = w.ok(&["links"]);
    let new_line = links
        .split('"')
        .find(|s| s.starts_with(&format!("{LINE}-diverged-")))
        .unwrap_or_else(|| panic!("no diverged line in: {links}"))
        .to_owned();
    let t = w.server_tree("shared", &new_line);
    assert_eq!(t["song.als"], b"v2 from the laptop");
    assert_eq!(t["keep.txt"], b"keep");
    assert!(!t.contains_key("theirs.txt"));
    assert_eq!(w.versions("shared", &new_line), 2, "v1 then our v2");

    // From here syncing is smooth again: no more branching.
    w.put("more.txt", b"more");
    let out = w.ok(&["sync"]);
    assert!(!out.contains("own line"), "{out}");
    assert_eq!(w.versions("shared", &new_line), 3);
    assert_eq!(w.versions("shared", LINE), 2);
}

#[test]
fn a_populated_main_gives_a_new_device_line_a_free_start() {
    let w = signed_in_world();
    let seed = w.tmp.path().join("seed");
    fs::create_dir_all(seed.join("Samples")).unwrap();
    fs::write(seed.join("song.als"), b"on the server already").unwrap();
    fs::write(seed.join("Samples/kick.wav"), pattern(2 * 1024 * 1024, 3)).unwrap();
    w.store_ok(&["project", "create", "album"]);
    w.store_ok(&[
        "snapshot",
        "album",
        "--dir",
        seed.to_str().unwrap(),
        "-m",
        "first",
    ]);

    // The laptop's folder is the same content (say it was downloaded earlier).
    w.put("song.als", b"on the server already");
    w.put("Samples/kick.wav", &pattern(2 * 1024 * 1024, 3));
    w.ok(&["link", "album", "--dir", w.folder.to_str().unwrap()]);
    let out = w.ok(&["sync"]);
    assert!(
        out.contains("Up to date"),
        "identical content needs no new version: {out}"
    );

    // A change goes on the device line, started from main's version; main never moves.
    w.put("demo.txt", b"a new demo");
    let out = w.ok(&["sync"]);
    assert!(
        out.contains("1 new") && out.contains("sent 1 file"),
        "{out}"
    );
    assert_eq!(w.versions("album", "main"), 1);
    assert_eq!(w.versions("album", LINE), 2, "main's version, then ours");
    let t = w.server_tree("album", LINE);
    assert_eq!(t.len(), 3);
    assert_eq!(t["demo.txt"], b"a new demo");
}

#[test]
fn linking_has_sensible_rules() {
    let w = start_world();
    // Not signed in yet.
    let err = w.fails(&["link", "music", "--dir", w.folder.to_str().unwrap()]);
    assert!(err.contains("not signed in"), "{err}");
    w.login();
    // No such project, and no folder.
    let err = w.fails(&["link", "ghost", "--dir", w.folder.to_str().unwrap()]);
    assert!(err.contains("--create"), "{err}");
    let err = w.fails(&[
        "link",
        "music",
        "--dir",
        w.tmp.path().join("nope").to_str().unwrap(),
        "--create",
    ]);
    assert!(err.contains("cannot use"), "{err}");
    // Nothing linked means nothing to sync.
    assert!(w.fails(&["sync"]).contains("no folders are linked"));

    w.put("a.txt", b"a");
    w.link("music");
    // The same folder, or one inside it, can't be linked a second time.
    let again = w.fails(&[
        "link",
        "other",
        "--dir",
        w.folder.to_str().unwrap(),
        "--create",
    ]);
    assert!(again.contains("already linked"), "{again}");
    let inner = w.folder.join("inner");
    fs::create_dir_all(&inner).unwrap();
    let nested = w.fails(&[
        "link",
        "inner",
        "--dir",
        inner.to_str().unwrap(),
        "--create",
    ]);
    assert!(nested.contains("overlaps"), "{nested}");
    assert!(w.ok(&["links"]).contains("music"));
    // A refused link makes no project on the node, --create or not.
    let projects = w.ok(&["projects"]);
    assert!(
        !projects.contains("other  [") && !projects.contains("inner  ["),
        "{projects}"
    );

    // Sync, then unlink: nothing is deleted anywhere.
    w.ok(&["sync"]);
    let out = w.ok(&["unlink", "music"]);
    assert!(out.contains("Nothing was deleted"), "{out}");
    assert!(w.folder.join("a.txt").exists());
    assert_eq!(w.versions("music", LINE), 1, "the server keeps its history");
    assert!(w.ok(&["links"]).contains("No folders are linked"));
    assert!(w.fails(&["unlink", "music"]).contains("no linked folder"));
    // And it can be linked again later, picking up where the server is.
    w.ok(&["link", "music", "--dir", w.folder.to_str().unwrap()]);
    assert!(w.ok(&["sync"]).contains("Up to date"));
}

#[test]
fn a_viewer_cannot_link_or_sync_a_folder_up() {
    let w = signed_in_world();
    w.store_ok(&["project", "create", "private-album"]);
    let out = run(
        &[
            "--data-dir",
            w.store().to_str().unwrap(),
            "user",
            "add",
            "vera",
        ],
        &w.client_dir,
        None,
    );
    assert!(out.status.success(), "{}", text(&out));
    let out = run(
        &[
            "--data-dir",
            w.store().to_str().unwrap(),
            "user",
            "passwd",
            "vera",
            "--password-stdin",
        ],
        &w.client_dir,
        Some("vera-long-password\n"),
    );
    assert!(out.status.success(), "{}", text(&out));
    w.store_ok(&[
        "project",
        "share",
        "private-album",
        "vera",
        "--access",
        "viewer",
    ]);

    let vera_dir = w.tmp.path().join("vera-config");
    let out = run(
        &[
            "login",
            &w.url,
            "--user",
            "vera",
            "--password-stdin",
            "--device",
            "vera-pc",
        ],
        &vera_dir,
        Some("vera-long-password\n"),
    );
    assert!(out.status.success(), "{}", text(&out));
    let err = run(
        &["link", "private-album", "--dir", w.folder.to_str().unwrap()],
        &vera_dir,
        None,
    );
    assert!(!err.status.success());
    assert!(text(&err).contains("view access"), "{}", text(&err));
    // A project she cannot see at all looks like it does not exist.
    w.store_ok(&["project", "create", "hidden"]);
    let err = run(
        &["link", "hidden", "--dir", w.folder.to_str().unwrap()],
        &vera_dir,
        None,
    );
    assert!(!err.status.success());
    assert!(text(&err).contains("no project"), "{}", text(&err));
}

#[test]
fn sync_tells_you_when_you_are_signed_out_or_the_token_was_revoked() {
    let w = signed_in_world();
    w.put("a.txt", b"a");
    w.link("music");
    w.ok(&["sync"]);

    // Revoked on the server (say from the Devices page).
    let token = stored_token(&w.client_dir);
    assert_eq!(
        raw(w.server.port, "DELETE", "/api/tokens/current", Some(&token)).0,
        200
    );
    let err = w.fails(&["sync"]);
    assert!(
        err.contains("no longer valid") && err.contains("stemma login"),
        "{err}"
    );

    // Signed out entirely.
    w.login();
    w.ok(&["logout"]);
    let err = w.fails(&["sync"]);
    assert!(err.contains("not signed in"), "{err}");
}

/// `stemma watch` as a real process only looks: it reports a folder that needs attention and
/// never sends a version or touches a file, however long the folder sits changed.
#[test]
fn watch_only_looks_and_never_sends_or_changes_anything() {
    use std::io::Read;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    let w = signed_in_world();
    w.put("song.als", b"v1");
    w.link("music");
    w.ok(&["sync"]);
    assert_eq!(w.versions("music", LINE), 1);

    struct Kill(std::process::Child);
    impl Drop for Kill {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let mut guard = Kill(
        Command::new(BIN)
            .args(["watch", "--interval", "1"])
            .env("STEMMA_CLIENT_DIR", &w.client_dir)
            .env_remove("STEMMA_DATA_DIR")
            .stdin(Stdio::null())
            // `watch` reports through the log (stderr), one timestamped line per change.
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut out = guard.0.stderr.take().unwrap();
    let (tx, rx) = std::sync::mpsc::channel::<String>();
    std::thread::spawn(move || {
        let mut buf = [0u8; 4096];
        while let Ok(n) = out.read(&mut buf) {
            if n == 0
                || tx
                    .send(String::from_utf8_lossy(&buf[..n]).into_owned())
                    .is_err()
            {
                break;
            }
        }
    });
    let mut seen = String::new();
    let mut wait_for = |needle: &str| {
        let deadline = Instant::now() + Duration::from_secs(60);
        while !seen.contains(needle) {
            assert!(
                Instant::now() < deadline,
                "never saw {needle:?} in:\n{seen}"
            );
            if let Ok(s) = rx.recv_timeout(Duration::from_millis(500)) {
                seen.push_str(&s);
            }
        }
    };
    wait_for("in sync");

    // Edit and wait several rounds: it says so, but sends nothing.
    w.put("song.als", b"v2 with more");
    w.put("take2.wav", &pattern(200_000, 3));
    wait_for("changed here, not pushed");
    std::thread::sleep(Duration::from_secs(4));
    assert_eq!(
        w.versions("music", LINE),
        1,
        "watch must not send a version"
    );
    assert_eq!(
        fs::read(w.folder.join("song.als")).unwrap(),
        b"v2 with more"
    );
    // A manual sync is still needed, and works.
    assert!(w.ok(&["sync"]).contains("Synced"));
    assert_eq!(w.versions("music", LINE), 2);
}

/// `stemma sync --down`: a second folder that shares a line follows it, only while it is clean.
#[test]
fn down_follows_the_line_only_onto_a_clean_folder() {
    let w = signed_in_world();
    let a = w.folder.clone();
    let b = w.tmp.path().join("second-computer");
    fs::create_dir_all(&b).unwrap();
    let (a_str, b_str) = (a.to_str().unwrap(), b.to_str().unwrap());

    w.put("song.als", b"v1");
    w.put("Samples/kick.wav", &pattern(2 * 1024 * 1024, 7));
    w.put("old.txt", b"will go");
    w.ok(&[
        "link", "duet", "--dir", a_str, "--create", "--line", "shared",
    ]);
    w.ok(&["sync", a_str]);

    // The second folder is empty and has never synced: the first download fills it.
    w.ok(&["link", "duet", "--dir", b_str, "--line", "shared"]);
    let out = w.ok(&["sync", "--down", b_str]);
    assert!(out.contains("3 files written"), "{out}");
    assert!(tree(&b) == tree(&a), "second folder matches the first");
    assert!(w.ok(&["sync", "--down", b_str]).contains("Up to date"));
    // What was downloaded is exactly what is on the server: syncing up has nothing to say.
    assert!(w.ok(&["sync", b_str]).contains("Up to date"));
    assert_eq!(w.versions("duet", "shared"), 1);

    // The first folder changes things; the second follows (edit, add, delete, nested folder).
    let mut kick = pattern(2 * 1024 * 1024, 7);
    kick[500_000] ^= 1;
    w.put("Samples/kick.wav", &kick);
    w.put("Bounces/mix/final.wav", &pattern(300_000, 9));
    fs::remove_file(a.join("old.txt")).unwrap();
    w.ok(&["sync", a_str]);
    let out = w.ok(&["sync", "--down", b_str]);
    assert!(
        out.contains("2 files written") && out.contains("1 removed"),
        "{out}"
    );
    assert!(tree(&b) == tree(&a));
    assert!(
        w.ok(&["sync", b_str]).contains("Up to date"),
        "no phantom changes"
    );
    assert!(
        tree(&b).keys().all(|k| !k.contains("stemma-part")),
        "no temp files left"
    );

    // Unsynced local work in the second folder: the server moves on, and --down touches nothing.
    w.put("song.als", b"v3 from the first computer");
    w.ok(&["sync", a_str]);
    fs::write(b.join("song.als"), b"my own edit").unwrap();
    fs::write(b.join("idea.wav"), b"new idea").unwrap();
    let before = tree(&b);
    let err = w.fails(&["sync", "--down", b_str]);
    assert!(
        err.contains("not synced yet") && err.contains("song.als") && err.contains("idea.wav"),
        "{err}"
    );
    assert!(tree(&b) == before, "the folder was left alone");

    // `sync` saves the local work on its own line instead of overwriting the incoming work.
    let out = w.ok(&["sync", b_str]);
    assert!(out.contains("nothing was overwritten"), "{out}");
    assert_eq!(
        w.server_tree("duet", "shared")
            .get("song.als")
            .map(Vec::as_slice),
        Some(&b"v3 from the first computer"[..])
    );
    let links = w.ok(&["links"]);
    assert!(
        links.contains("shared-diverged-"),
        "the second folder now follows its own line:\n{links}"
    );
    assert!(text(&w.store_cmd(&["verify"])).contains("all OK"));
}

/// Every folder under `root`, `/`-separated and sorted, empty or not.
fn folders(root: &Path) -> Vec<String> {
    fn walk(dir: &Path, prefix: &str, out: &mut Vec<String>) {
        for e in fs::read_dir(dir).unwrap().flatten() {
            if e.path().is_dir() {
                let rel = format!("{prefix}{}", e.file_name().to_string_lossy());
                out.push(rel.clone());
                walk(&e.path(), &format!("{rel}/"), out);
            }
        }
    }
    let mut out = Vec::new();
    walk(root, "", &mut out);
    out.sort();
    out
}

/// An Ableton project made on one computer opens on another: its empty `Ableton Project Info`
/// folder (the mark Live looks for) has to arrive, and folders dropped later have to leave.
#[test]
fn empty_folders_travel_both_ways_and_removals_follow() {
    let w = signed_in_world();
    let a = w.folder.clone();
    let b = w.tmp.path().join("second-computer");
    fs::create_dir_all(&b).unwrap();
    let (a_str, b_str) = (a.to_str().unwrap(), b.to_str().unwrap());

    w.put("MiddleEffort.als", b"set");
    w.put("Samples/Imported/track_1.wav", &pattern(100_000, 3));
    fs::create_dir_all(a.join("Ableton Project Info")).unwrap();
    // A folder Finder has only scribbled in is empty as far as syncing goes.
    w.put("Bounces/.DS_Store", b"junk");
    w.ok(&[
        "link", "duet", "--dir", a_str, "--create", "--line", "shared",
    ]);
    w.ok(&["sync", a_str]);

    let checkout = w.tmp.path().join("checkout-one");
    w.store_ok(&[
        "checkout",
        "duet",
        "shared",
        "--to",
        checkout.to_str().unwrap(),
    ]);
    assert_eq!(
        folders(&checkout),
        [
            "Ableton Project Info",
            "Bounces",
            "Samples",
            "Samples/Imported"
        ],
        "the node's version has the empty folders"
    );

    // The second computer gets the marker folder along with the files.
    w.ok(&["link", "duet", "--dir", b_str, "--line", "shared"]);
    w.ok(&["sync", "--down", b_str]);
    assert!(b.join("Ableton Project Info").is_dir());
    assert!(b.join("Bounces").is_dir());
    assert!(
        w.ok(&["sync", b_str]).contains("Up to date"),
        "what came down is what the node holds"
    );
    assert!(w.ok(&["sync", a_str]).contains("Up to date"));
    assert_eq!(w.versions("duet", "shared"), 1);

    // A folder-only change is a version of its own, and the removal reaches the other side.
    fs::remove_dir(a.join("Ableton Project Info")).unwrap();
    fs::create_dir(a.join("Stems")).unwrap();
    let out = w.ok(&["sync", a_str]);
    assert!(out.contains("empty folders: 1 added, 1 removed"), "{out}");
    assert_eq!(w.versions("duet", "shared"), 2);
    let out = w.ok(&["sync", "--down", b_str]);
    assert!(out.contains("empty folders: 1 made, 1 removed"), "{out}");
    assert!(!b.join("Ableton Project Info").exists());
    assert!(b.join("Stems").is_dir());
    assert!(b.join("Bounces").is_dir(), "still in the version");

    // A folder that gains a file stops being a folder entry, and arrives as part of the file.
    fs::write(b.join("Stems/vocal.wav"), b"sung").unwrap();
    w.ok(&["sync", b_str]);
    w.ok(&["sync", "--down", a_str]);
    assert_eq!(fs::read(a.join("Stems/vocal.wav")).unwrap(), b"sung");

    // A removed folder goes only while it is empty: one holding a file the sync ignores (so it
    // looks empty to the scan) keeps that file, and the folder with it.
    fs::create_dir(a.join("Ideas")).unwrap();
    w.ok(&["sync", a_str]);
    w.ok(&["sync", "--down", b_str]);
    fs::write(b.join("Ideas/riff.tmp"), b"riff").unwrap();
    fs::remove_dir(a.join("Ideas")).unwrap();
    w.ok(&["sync", a_str]);
    w.ok(&["sync", "--down", b_str]);
    assert_eq!(fs::read(b.join("Ideas/riff.tmp")).unwrap(), b"riff");
    assert!(text(&w.store_cmd(&["verify"])).contains("all OK"));
}

#[test]
fn down_leaves_files_the_project_ignores_alone() {
    let w = signed_in_world();
    let a = w.folder.clone();
    let b = w.tmp.path().join("second-computer");
    fs::create_dir_all(&b).unwrap();
    let (a_str, b_str) = (a.to_str().unwrap(), b.to_str().unwrap());
    w.put("song.als", b"v1");
    w.ok(&[
        "link", "duet", "--dir", a_str, "--create", "--line", "shared",
    ]);
    w.ok(&["sync", a_str]);
    w.ok(&["link", "duet", "--dir", b_str, "--line", "shared"]);
    w.ok(&["sync", "--down", b_str]);
    w.store_ok(&["project", "ignore", "duet", "--add", "*.asd"]);

    // The DAW leaves an analysis file the project skips: it is not unsynced work.
    fs::write(b.join("song.asd"), b"peaks").unwrap();
    assert!(w.ok(&["sync", b_str]).contains("Up to date"));
    w.put("song.als", b"v2");
    w.ok(&["sync", a_str]);
    let out = w.ok(&["sync", "--down", b_str]);
    assert!(out.contains("1 file written"), "{out}");
    assert_eq!(fs::read(b.join("song.als")).unwrap(), b"v2");
    assert_eq!(fs::read(b.join("song.asd")).unwrap(), b"peaks");
}

/// Whether names that differ only in case are the same file here (APFS and NTFS by default).
fn case_insensitive(dir: &Path) -> bool {
    let probe = dir.join("CaseProbe");
    fs::write(&probe, b"").unwrap();
    let same = dir.join("caseprobe").exists();
    fs::remove_file(probe).unwrap();
    same
}

/// Another computer renames `Kick.wav` to `kick.wav`. On a case-insensitive drive the old and
/// new names are the same file: following the rename must not delete it.
#[test]
fn a_case_only_rename_from_elsewhere_keeps_the_file() {
    let w = signed_in_world();
    if !case_insensitive(w.tmp.path()) {
        eprintln!("skipped: this drive tells names apart by case");
        return;
    }
    let a = w.folder.clone();
    let b = w.tmp.path().join("second-computer");
    let c = w.tmp.path().join("third-computer");
    let kick = pattern(300_000, 21);
    w.put("Kick.wav", &kick);
    w.put("song.als", b"v1");
    let a_str = a.to_str().unwrap();
    w.ok(&[
        "link", "duet", "--dir", a_str, "--create", "--line", "shared",
    ]);
    w.ok(&["sync", a_str]);
    for d in [&b, &c] {
        fs::create_dir_all(d).unwrap();
        let s = d.to_str().unwrap();
        w.ok(&["link", "duet", "--dir", s, "--line", "shared"]);
        w.ok(&["sync", "--down", s]);
    }

    fs::rename(a.join("Kick.wav"), a.join("kick.wav")).unwrap();
    w.ok(&["sync", a_str]);
    assert!(w.server_tree("duet", "shared").contains_key("kick.wav"));

    // Following the line (soft), and making the folder match (hard).
    w.ok(&["sync", "--down", b.to_str().unwrap()]);
    w.ok(&["sync", "--down", "--hard", "--yes", c.to_str().unwrap()]);
    for d in [&b, &c] {
        assert!(
            fs::read(d.join("kick.wav")).ok().as_deref() == Some(&kick[..]),
            "{}: {:?}",
            d.display(),
            visible_names(d)
        );
        assert_eq!(
            visible_names(d),
            ["kick.wav", "song.als"],
            "{}",
            d.display()
        );
        assert!(
            w.ok(&["sync", d.to_str().unwrap()]).contains("Up to date"),
            "{}",
            d.display()
        );
    }
}

/// Another computer renames the folder `Samples/` to `samples/` (and, inside it, `Kick.wav` to
/// `kick.wav`). On a case-insensitive drive the folder here must take the new spelling too, or
/// the next scan reports every file in it as moved back.
#[test]
fn a_case_only_folder_rename_from_elsewhere_is_followed() {
    let w = signed_in_world();
    if !case_insensitive(w.tmp.path()) {
        eprintln!("skipped: this drive tells names apart by case");
        return;
    }
    let a = w.folder.clone();
    let b = w.tmp.path().join("second-computer");
    let c = w.tmp.path().join("third-computer");
    let kick = pattern(300_000, 22);
    let snare = pattern(200_000, 23);
    w.put("Samples/Drums/Kick.wav", &kick);
    w.put("Samples/Drums/snare.wav", &snare);
    w.put("Samples/notes.txt", b"notes");
    w.put("song.als", b"v1");
    let a_str = a.to_str().unwrap();
    w.ok(&[
        "link", "trio", "--dir", a_str, "--create", "--line", "shared",
    ]);
    w.ok(&["sync", a_str]);
    for d in [&b, &c] {
        fs::create_dir_all(d).unwrap();
        let s = d.to_str().unwrap();
        w.ok(&["link", "trio", "--dir", s, "--line", "shared"]);
        w.ok(&["sync", "--down", s]);
    }

    fs::rename(a.join("Samples"), a.join("samples")).unwrap();
    fs::rename(a.join("samples/Drums"), a.join("samples/drums")).unwrap();
    fs::rename(
        a.join("samples/drums/Kick.wav"),
        a.join("samples/drums/kick.wav"),
    )
    .unwrap();
    w.ok(&["sync", a_str]);
    let tree = w.server_tree("trio", "shared");
    assert!(tree.contains_key("samples/drums/kick.wav"), "{tree:?}");

    // Following the line (soft), and making the folder match (hard).
    w.ok(&["sync", "--down", b.to_str().unwrap()]);
    w.ok(&["sync", "--down", "--hard", "--yes", c.to_str().unwrap()]);
    for d in [&b, &c] {
        let at = d.display();
        assert_eq!(visible_names(d), ["samples", "song.als"], "{at}");
        assert_eq!(
            visible_names(&d.join("samples")),
            ["drums", "notes.txt"],
            "{at}"
        );
        assert_eq!(
            visible_names(&d.join("samples/drums")),
            ["kick.wav", "snare.wav"],
            "{at}"
        );
        assert!(
            fs::read(d.join("samples/drums/kick.wav")).unwrap() == kick,
            "{at}"
        );
        assert!(
            fs::read(d.join("samples/drums/snare.wav")).unwrap() == snare,
            "{at}"
        );
        assert!(
            w.ok(&["sync", d.to_str().unwrap()]).contains("Up to date"),
            "{at}"
        );
        assert!(
            !d.join(".stemma-trash").exists(),
            "{at}: nothing was replaced"
        );
    }
}

#[test]
fn down_needs_a_line_with_versions_and_rejects_force() {
    let w = signed_in_world();
    w.put("a.txt", b"a");
    w.ok(&[
        "link",
        "empty",
        "--dir",
        w.folder.to_str().unwrap(),
        "--create",
    ]);
    let err = w.fails(&["sync", "--down"]);
    assert!(err.contains("no versions on the server yet"), "{err}");
    assert!(
        w.fails(&["sync", "--down", "--force"])
            .contains("cannot be used"),
        "--force makes no sense with --down"
    );
}

#[test]
fn status_remote_reports_pending_behind_and_diverged() {
    let w = signed_in_world();
    w.put("song.als", b"v1");
    w.link("shared");
    w.ok(&["sync"]);

    let state = |w: &World| -> String {
        let out = w.ok(&["status", "--remote", "--json"]);
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        v["folders"][0]["state"].as_str().unwrap().to_owned()
    };
    assert_eq!(state(&w), "synced");

    w.put("song.als", b"v2");
    assert_eq!(state(&w), "pending");
    // Status is read-only: the edit was not synced by looking.
    assert_eq!(w.versions("shared", LINE), 1);
    w.ok(&["sync"]);
    assert_eq!(state(&w), "synced");

    w.someone_else_commits();
    assert_eq!(state(&w), "behind");
    w.put("mine.txt", b"unsynced");
    assert_eq!(state(&w), "diverged");
}

#[test]
fn status_remote_counts_as_the_page_does() {
    let w = signed_in_world();
    w.put("song.als", b"v1");
    w.link("shared");
    w.ok(&["sync"]);
    let folder = || -> serde_json::Value {
        let out = w.ok(&["status", "--remote", "--json"]);
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        v["folders"][0].clone()
    };
    // What the project ignores is not unsynced work.
    w.store_ok(&["project", "ignore", "shared", "--add", "*.bak"]);
    w.put("song.bak", b"old");
    assert_eq!(folder()["state"], "synced");
    // An empty folder is.
    fs::create_dir(w.folder.join("Takes")).unwrap();
    assert_eq!(folder()["state"], "pending");
}

#[test]
fn a_push_whose_answer_was_lost_leaves_the_folder_in_step() {
    let w = signed_in_world();
    w.put("song.als", b"v1");
    w.link("shared");
    w.ok(&["sync"]);
    let links = w.client_dir.join("links.toml");
    let before = fs::read(&links).unwrap();
    w.put("song.als", b"v2");
    w.ok(&["sync"]);
    // The node saved v2 but this computer never heard: its link still names v1.
    fs::write(&links, before).unwrap();

    assert!(w.ok(&["sync"]).contains("Up to date"));
    let out = w.ok(&["status", "--remote", "--json"]);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["folders"][0]["state"], "synced", "{out}");
    assert_eq!(w.versions("shared", LINE), 2, "nothing saved twice");
}

#[test]
fn purge_erases_files_from_every_version_and_the_folder_keeps_syncing() {
    let w = signed_in_world();
    w.put("song.als", b"project file");
    w.put("Secret/take1.wav", &pattern(2 * 1024 * 1024, 9));
    w.put("Secret/notes.txt", b"private");
    w.link("music");
    w.ok(&["sync"]);
    // Delete it locally and sync: a new version without it. Older versions still have it.
    fs::remove_dir_all(w.folder.join("Secret")).unwrap();
    let out = w.ok(&["sync"]);
    assert!(out.contains("2 removed"), "{out}");
    assert_eq!(w.versions("music", LINE), 2);

    // The dry run says what it would do and changes nothing.
    let out = w.ok(&["purge", "music", "Secret"]);
    assert!(
        out.contains("2 file(s)") && out.contains("dry run: nothing erased"),
        "{out}"
    );
    assert_eq!(w.versions("music", LINE), 2);

    let out = w.ok(&["purge", "music", "Secret", "--yes"]);
    assert!(out.contains("Erased"), "{out}");
    // Still two versions, and none of them contains the folder any more.
    assert_eq!(w.versions("music", LINE), 2);
    let log = text(&w.store_cmd(&["log", "music", "--line", LINE]));
    for id in log
        .lines()
        .filter(|l| l.starts_with("snapshot "))
        .filter_map(|l| l.split_whitespace().nth(1))
    {
        let out = w.tmp.path().join(format!("co-{id}"));
        w.store_ok(&["checkout", "music", id, "--to", out.to_str().unwrap()]);
        let t = tree(&out);
        assert!(t.keys().all(|k| !k.starts_with("Secret/")), "{id}: {t:?}");
        assert!(t.contains_key("song.als"));
    }
    assert!(text(&w.store_cmd(&["verify"])).contains("all OK"));

    // The folder's remembered version was rewritten, but it is not seen as out of date or
    // diverged: the next edit just becomes the next version on the same line.
    w.put("new.txt", b"after the purge");
    let out = w.ok(&["sync"]);
    assert!(
        out.contains("Synced") && !out.contains("diverged") && !out.contains("branch"),
        "{out}"
    );
    assert_eq!(w.versions("music", LINE), 3);
    assert!(w.server_tree("music", LINE).contains_key("new.txt"));

    // The one-step form. Without --yes it syncs the deletion and previews the erase.
    w.put("Takes/bad.wav", &pattern(1024 * 1024, 3));
    w.ok(&["sync"]);
    fs::remove_dir_all(w.folder.join("Takes")).unwrap();
    let out = w.ok(&["sync", "--hard"]);
    assert!(
        out.contains("1 removed") && out.contains("dry run: nothing erased"),
        "{out}"
    );
    // The file is still in older versions: only the preview ran.
    assert_eq!(w.versions("music", LINE), 5);

    // With --yes it erases too.
    w.put("Takes2/bad.wav", &pattern(1024 * 1024, 4));
    w.ok(&["sync"]);
    fs::remove_dir_all(w.folder.join("Takes2")).unwrap();
    let out = w.ok(&["sync", "--hard", "--yes"]);
    assert!(out.contains("Erased"), "{out}");
    let log = text(&w.store_cmd(&["log", "music", "--line", LINE]));
    for id in log
        .lines()
        .filter(|l| l.starts_with("snapshot "))
        .filter_map(|l| l.split_whitespace().nth(1))
    {
        let out = w.tmp.path().join(format!("co2-{id}"));
        w.store_ok(&["checkout", "music", id, "--to", out.to_str().unwrap()]);
        let t = tree(&out);
        assert!(t.keys().all(|k| !k.starts_with("Takes2/")), "{id}: {t:?}");
    }
    assert!(text(&w.store_cmd(&["verify"])).contains("all OK"));
}

#[test]
fn hard_pull_mirrors_the_server_and_moves_things_to_the_trash_never_deleting() {
    let w = signed_in_world();
    w.put("song.als", b"project file v1");
    w.put("Samples/kick.wav", &pattern(2 * 1024 * 1024, 5));
    w.put("docs/readme.md", b"# readme\n");
    w.link("music");
    w.ok(&["sync"]);
    // The project skips *.asd files; a hard pull must leave such local files alone.
    w.store_ok(&["project", "ignore", "music", "--add", "*.asd"]);

    // Make a mess locally: edit one, delete one, add one the server never had, add an ignored one.
    w.put("song.als", b"edited on this computer");
    fs::remove_file(w.folder.join("Samples/kick.wav")).unwrap();
    w.put("extra/take.wav", b"never synced");
    w.put("peaks.asd", b"skipped by the project's rules");

    // The preview changes nothing and says what would happen, including the warning.
    let out = w.ok(&["sync", "--down", "--hard"]);
    assert!(
        out.contains("dry run: nothing changed")
            && out.contains("extra/take.wav")
            && out.contains("Samples/kick.wav")
            && out.contains("WARNING"),
        "{out}"
    );
    assert_eq!(
        fs::read(w.folder.join("song.als")).unwrap(),
        b"edited on this computer"
    );
    assert!(!w.folder.join(".stemma-trash").exists());
    assert!(!w.folder.join("Samples/kick.wav").exists());

    // --yes makes the folder match the server exactly.
    let out = w.ok(&["sync", "--down", "--hard", "--yes"]);
    assert!(out.contains("Done:") && out.contains("Trash:"), "{out}");
    assert_eq!(
        fs::read(w.folder.join("song.als")).unwrap(),
        b"project file v1"
    );
    assert_eq!(
        fs::read(w.folder.join("Samples/kick.wav")).unwrap(),
        pattern(2 * 1024 * 1024, 5)
    );
    assert!(
        !w.folder.join("extra").exists(),
        "the emptied folder is gone"
    );
    assert!(
        w.folder.join("peaks.asd").exists(),
        "a file the project ignores is not 'extra'"
    );
    // Nothing was deleted: the edit and the unsynced file are in the trash, byte for byte.
    let trashed = tree(&w.folder.join(".stemma-trash"));
    let find = |name: &str| {
        trashed
            .iter()
            .find(|(k, _)| k.ends_with(name))
            .map(|(_, v)| v.clone())
    };
    assert_eq!(
        find("song.als").as_deref(),
        Some(&b"edited on this computer"[..])
    );
    assert_eq!(
        find("extra/take.wav").as_deref(),
        Some(&b"never synced"[..])
    );

    // Already identical now, and an ordinary sync sees nothing to send (the trash is invisible).
    let out = w.ok(&["sync", "--down", "--hard"]);
    assert!(out.contains("Already identical"), "{out}");
    let out = w.ok(&["sync"]);
    assert!(out.contains("Up to date"), "{out}");
    assert_eq!(w.versions("music", LINE), 1, "no version was made");
    assert!(text(&w.store_cmd(&["verify"])).contains("all OK"));
}

/// The names in `d`, sorted, leaving out hidden ones.
fn visible_names(d: &Path) -> Vec<String> {
    let mut v: Vec<String> = fs::read_dir(d)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| !n.starts_with('.'))
        .collect();
    v.sort();
    v
}
