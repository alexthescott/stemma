//! End to end: a computer with no store runs `stemma serve` in client mode and its web UI's API
//! (`/api/local/*`) signs in to a real node, follows a project, and reconciles a diverged folder.

use crate::common::*;
use serde_json::{json, Value};
use std::fs;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

struct ClientServer {
    child: Child,
    port: u16,
    token: String,
    client_dir: PathBuf,
}

impl Drop for ClientServer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// `stemma serve` with no data directory configured anywhere (HOME is a temp dir, so no user
/// config file is found either).
fn start_client_mode(client_dir: &Path, home: &Path) -> ClientServer {
    let port = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    let child = Command::new(BIN)
        .args(["serve", "--bind"])
        .arg(format!("127.0.0.1:{port}"))
        .env("STEMMA_CLIENT_DIR", client_dir)
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join("config"))
        .env_remove("APPDATA")
        .env_remove("STEMMA_DATA_DIR")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    // The server makes a new token for every run and leaves it in the address the tray opens.
    let token_file = client_dir.join("local-url");
    loop {
        if TcpStream::connect(("127.0.0.1", port)).is_ok() && token_file.exists() {
            break;
        }
        assert!(Instant::now() < deadline, "client mode did not start");
        std::thread::sleep(Duration::from_millis(100));
    }
    let token = fs::read_to_string(&token_file)
        .unwrap()
        .rsplit_once("?t=")
        .expect("the address carries the token")
        .1
        .trim()
        .to_owned();
    ClientServer {
        child,
        port,
        token,
        client_dir: client_dir.to_path_buf(),
    }
}

struct Reply {
    status: u16,
    body: String,
    headers: String,
}

impl Reply {
    fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap_or_else(|e| panic!("not json ({e}): {}", self.body))
    }
}

/// A small HTTP/1.1 client with a body, so the test does not use the code it is testing.
fn http(
    port: u16,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: Option<&Value>,
) -> Reply {
    let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(60))).unwrap();
    let payload = body
        .map(std::string::ToString::to_string)
        .unwrap_or_default();
    let host = headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("host"))
        .map_or_else(|| format!("127.0.0.1:{port}"), |(_, v)| (*v).to_owned());
    let mut req = format!("{method} {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n");
    for (k, v) in headers
        .iter()
        .filter(|(k, _)| !k.eq_ignore_ascii_case("host"))
    {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    if body.is_some() {
        req.push_str(&format!(
            "Content-Type: application/json\r\nContent-Length: {}\r\n",
            payload.len()
        ));
    }
    req.push_str("\r\n");
    req.push_str(&payload);
    s.write_all(req.as_bytes()).unwrap();
    let mut raw = Vec::new();
    s.read_to_end(&mut raw).unwrap();
    let text = String::from_utf8_lossy(&raw).into_owned();
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    let status = head.split_whitespace().nth(1).unwrap().parse().unwrap();
    let body = if head
        .to_ascii_lowercase()
        .contains("transfer-encoding: chunked")
    {
        unchunk(body)
    } else {
        body.to_owned()
    };
    Reply {
        status,
        body,
        headers: head.to_owned(),
    }
}

/// Decodes a chunked body: `<hex size>\r\n<bytes>\r\n` repeated, ending with a zero size.
fn unchunk(mut rest: &str) -> String {
    let mut out = String::new();
    while let Some((size, after)) = rest.split_once("\r\n") {
        let n = usize::from_str_radix(size.trim(), 16).unwrap_or(0);
        if n == 0 || after.len() < n {
            break;
        }
        out.push_str(&after[..n]);
        rest = after[n..].trim_start_matches("\r\n");
    }
    out
}

impl ClientServer {
    fn cookie(&self) -> String {
        format!("stemma_local={}", self.token)
    }
    fn get(&self, path: &str) -> Reply {
        http(self.port, "GET", path, &[("Cookie", &self.cookie())], None)
    }
    fn post(&self, path: &str, body: Value) -> Reply {
        http(
            self.port,
            "POST",
            path,
            &[
                ("Cookie", &self.cookie()),
                ("X-Stemma-Local", "1"),
                ("Origin", &format!("http://127.0.0.1:{}", self.port)),
            ],
            Some(&body),
        )
    }
}

fn enc(s: &str) -> String {
    s.replace('%', "%25")
        .replace(' ', "%20")
        .replace('&', "%26")
        .replace('#', "%23")
}

struct World {
    tmp: tempfile::TempDir,
    client_dir: PathBuf,
    node: Server,
    ui: ClientServer,
}

impl World {
    fn node_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.node.port)
    }
    fn store(&self, args: &[&str]) {
        let store = self.tmp.path().join("store");
        let mut full = vec!["--data-dir", store.to_str().unwrap()];
        full.extend_from_slice(args);
        let out = run(&full, &self.client_dir, None);
        assert!(out.status.success(), "{args:?}: {}", text(&out));
    }
    /// Saves `files` as the newest version of the project's main line on the node.
    fn node_save(&self, files: &[(&str, &[u8])], message: &str) {
        let dir = self.tmp.path().join(format!("seed-{message}"));
        for (rel, data) in files {
            let p = dir.join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, data).unwrap();
        }
        self.store(&[
            "snapshot",
            "scotty",
            "--dir",
            dir.to_str().unwrap(),
            "-m",
            message,
        ]);
    }
}

fn world() -> World {
    let (tmp, client_dir, node) = start();
    let home = tmp.path().join("home");
    fs::create_dir_all(&home).unwrap();
    let ui = start_client_mode(&client_dir, &home);
    let w = World {
        tmp,
        client_dir,
        node,
        ui,
    };
    w.store(&["project", "create", "scotty"]);
    w.store(&["project", "create", "other-project"]);
    w.node_save(
        &[
            ("song.als", b"v1"),
            ("notes.md", b"# notes\n"),
            ("kick.wav", b"kick-v1"),
        ],
        "first",
    );
    w
}

#[test]
fn the_ui_server_is_closed_to_anyone_without_the_token() {
    let w = world();
    let p = w.ui.port;
    // No cookie.
    assert_eq!(http(p, "GET", "/api/local/overview", &[], None).status, 401);
    assert_eq!(http(p, "GET", "/local.html", &[], None).status, 401);
    // A wrong host name (DNS rebinding) is refused even with the cookie.
    let r = http(
        p,
        "GET",
        "/api/local/overview",
        &[("Cookie", &w.ui.cookie()), ("Host", "evil.example")],
        None,
    );
    assert!(r.status == 403 || r.status == 400, "{}", r.status);
    // Changes need the page's own header.
    let r = http(
        p,
        "POST",
        "/api/local/check",
        &[("Cookie", &w.ui.cookie())],
        Some(&json!({})),
    );
    assert_eq!(r.status, 403);
    // The address with the token trades for a cookie and lands on the page.
    let r = http(p, "GET", &format!("/?t={}", w.ui.token), &[], None);
    assert_eq!(r.status, 303);
    assert!(
        r.headers.contains("set-cookie") && r.headers.contains("/#/folders"),
        "{}",
        r.headers
    );
    // The tray opens the address the server leaves in the config directory.
    let left = fs::read_to_string(w.ui.client_dir.join("local-url"))
        .expect("the server leaves its address");
    assert_eq!(
        left.trim(),
        format!("http://localhost:{p}/?t={}", w.ui.token)
    );
    // With the cookie the main app itself is served (there is no separate page), and the old
    // address still lands on it.
    let app = w.ui.get("/");
    assert_eq!(app.status, 200, "{}", app.body);
    assert!(app.body.contains("id=\"app\""), "{}", app.body);
    let old = w.ui.get("/local.html");
    assert_eq!(old.status, 200);
    assert!(old.body.contains("/#/folders"), "{}", old.body);
    // With no accounts there is no theme to apply: an empty script, not a 404.
    let theme = w.ui.get("/theme.js");
    assert_eq!((theme.status, theme.body.as_str()), (200, ""));
}

#[test]
fn set_up_follow_diverge_reconcile_and_push_through_the_web_api() {
    let w = world();
    // Nothing here yet.
    let ov = w.ui.get("/api/local/overview").json();
    assert_eq!(ov["folders"], json!([]));
    assert_eq!(ov["remotes"], json!([]));
    sign_in(&w);
    shared_projects_wait_to_be_brought_in(&w);
    let laptop = w.tmp.path().join("SCOTTY_MUSIC");
    let dir = bring_in_a_folder_with_files_of_its_own(&w, &laptop);
    plays_the_synced_copy(&w, &laptop);
    diverge(&w, &laptop, &dir);
    both_sides_can_be_previewed(&w, &dir);
    reconcile_keeping_both(&w, &laptop, &dir);
    push_then_unfollow(&w, &laptop, &dir);
}

/// Signs in to the node (a wrong password first).
fn sign_in(w: &World) {
    let ui = &w.ui;
    let bad = ui.post(
        "/api/local/connect",
        json!({"url": w.node_url(), "user": "admin", "password": "wrong"}),
    );
    assert_eq!(bad.status, 400, "{}", bad.body);
    let ok = ui.post(
        "/api/local/connect",
        json!({"url": w.node_url(), "user": "admin", "password": PASSWORD}),
    );
    assert_eq!(ok.status, 200, "{}", ok.body);
}

/// Shared projects show as not following until brought in, each with a suggested folder.
fn shared_projects_wait_to_be_brought_in(w: &World) {
    let ui = &w.ui;
    let ov = ui.post("/api/local/check", json!({})).json();
    assert_eq!(ov["remotes"][0]["scope"], "projects");
    let names: Vec<&str> = ov["not_following"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["project"].as_str().unwrap())
        .collect();
    assert!(
        names.contains(&"scotty") && names.contains(&"other-project"),
        "{names:?}"
    );
    // Each comes with a suggested folder (in the home folder here: this test's HOME has no Music).
    let suggested = ov["not_following"][0]["suggested_dir"].as_str().unwrap();
    assert!(
        suggested.starts_with(&w.tmp.path().join("home").display().to_string()),
        "{suggested}"
    );

    // Scope is a label that persists.
    let r = ui.post(
        "/api/local/scope",
        json!({"server": w.node_url(), "scope": "node"}),
    );
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(
        ui.get("/api/local/overview").json()["remotes"][0]["scope"],
        "node"
    );
}

/// Brings `scotty` into `laptop`, which already has a file of its own; returns the folder as the API names it.
fn bring_in_a_folder_with_files_of_its_own(w: &World, laptop: &Path) -> String {
    let ui = &w.ui;
    // Bring scotty in: a folder with files of its own is compared and reconciled first. Its own
    // file (not on the node) stays where it is, ready to push.
    fs::create_dir_all(laptop).unwrap();
    fs::write(laptop.join("mine.txt"), b"already here").unwrap();
    let r = ui.post(
        "/api/local/follow",
        json!({"server": w.node_url(), "project": "scotty", "dir": laptop.to_str().unwrap()}),
    );
    assert_eq!(r.status, 200, "{}", r.body);
    let dir = r.json()["dir"].as_str().unwrap().to_owned();
    assert_eq!(fs::read(laptop.join("mine.txt")).unwrap(), b"already here");
    assert_eq!(fs::read(laptop.join("kick.wav")).unwrap(), b"kick-v1");

    // A project's own page can ask which folders here follow it, and the project list can peek at
    // the last look without waiting for one.
    let p = ui.get("/api/local/project?name=scotty").json();
    assert_eq!(p["folders"].as_array().unwrap().len(), 1, "{p}");
    assert_eq!(p["folders"][0]["state"], "pending");
    assert_eq!(p["folders"][0]["dir"], json!(dir));
    assert_eq!(p["folders"][0]["line"], "main");
    assert_eq!(
        ui.get("/api/local/project?name=other-project").json()["folders"],
        json!([])
    );
    ui.post("/api/local/check", json!({}));
    let peek = ui.get("/api/local/overview?peek=1").json();
    assert_eq!(peek["folders"][0]["project"], "scotty", "{peek}");

    let ov = ui.get("/api/local/overview").json();
    // Its own file is still here, so the folder has changes to push.
    assert_eq!(ov["folders"][0]["state"], "pending");
    assert!(ov["not_following"]
        .as_array()
        .unwrap()
        .iter()
        .all(|p| p["project"] != "scotty"));
    dir
}

/// The web UI plays a node's audio from the synced folder when it holds the same bytes, with
/// ranges for seeking, and says why when it does not.
fn plays_the_synced_copy(w: &World, laptop: &Path) {
    let ui = &w.ui;
    let kick = blake3::hash(b"kick-v1").to_hex().to_string();
    let q = |path: &str, hash: &str, size: usize| {
        format!("project=scotty&path={path}&hash={hash}&size={size}&snapshot=nope")
    };
    let check = ui.get(&format!(
        "/api/local/play/check?{}",
        q("kick.wav", &kick, 7)
    ));
    assert_eq!(check.json(), json!({"found": true}), "{}", check.body);
    let full = ui.get(&format!("/api/local/play?{}", q("kick.wav", &kick, 7)));
    assert_eq!((full.status, full.body.as_str()), (200, "kick-v1"));
    assert!(full
        .headers
        .to_ascii_lowercase()
        .contains("content-type: audio/wav"));
    let part = http(
        ui.port,
        "GET",
        &format!("/api/local/play?{}", q("kick.wav", &kick, 7)),
        &[("Cookie", &ui.cookie()), ("Range", "bytes=5-")],
        None,
    );
    assert_eq!((part.status, part.body.as_str()), (206, "v1"));
    assert!(part.headers.contains("bytes 5-6/7"), "{}", part.headers);

    // Another version of the file: not played, and the page is told why.
    let other = blake3::hash(b"kick-v0").to_hex().to_string();
    let miss = ui
        .get(&format!(
            "/api/local/play/check?{}",
            q("kick.wav", &other, 7)
        ))
        .json();
    assert_eq!(miss["found"], false);
    assert_eq!(miss["reason"], "different");
    assert_eq!(miss["synced_here"], false);
    let refused = ui.get(&format!("/api/local/play?{}", q("kick.wav", &other, 7)));
    assert_eq!(refused.status, 404);
    // Only audio, and only for a project a folder here follows.
    let notes = blake3::hash(b"# notes\n").to_hex().to_string();
    assert_eq!(
        ui.get(&format!("/api/local/play?{}", q("notes.md", &notes, 8)))
            .status,
        400
    );
    let elsewhere = ui
        .get(&format!(
            "/api/local/play/check?project=other-project&path=kick.wav&hash={kick}&size=7"
        ))
        .json();
    assert_eq!(elsewhere["reason"], "not-linked");
    let here = ui.get("/api/local/present?project=scotty").json();
    assert_eq!(here["linked"], true);
    assert!(
        here["hashes"].as_array().unwrap().contains(&json!(kick)),
        "{here}"
    );
    assert_eq!(
        ui.get("/api/local/present?project=other-project").json(),
        json!({"linked": false, "hashes": [], "unsure": []})
    );
    assert!(laptop.join("kick.wav").exists());
}

/// The node and the laptop both change things, `kick.wav` on both sides.
fn diverge(w: &World, laptop: &Path, dir: &str) {
    let ui = &w.ui;
    // Diverge: the node saves new work; the laptop edits a different file and the same one.
    w.node_save(
        &[
            ("song.als", b"v1"),
            ("notes.md", b"# notes\nnode line\n"),
            ("kick.wav", b"kick-node"),
            ("drums.wav", b"drums"),
        ],
        "second",
    );
    fs::write(laptop.join("song.als"), b"v2 laptop").unwrap();
    fs::write(laptop.join("kick.wav"), b"kick-laptop").unwrap();

    let f = ui
        .get(&format!("/api/local/folder?dir={}", enc(dir)))
        .json();
    assert_eq!(f["state"], "diverged");
    assert_eq!(f["plan"]["conflicts"][0]["path"], "kick.wav");
    assert_eq!(f["theirs"][0]["message"], "second");
}

/// Both sides of a file can be read, and nothing outside the folder.
fn both_sides_can_be_previewed(w: &World, dir: &str) {
    let ui = &w.ui;
    let mine = ui.get(&format!(
        "/api/local/file?dir={}&path=kick.wav&side=mine",
        enc(dir)
    ));
    assert_eq!((mine.status, mine.body.as_str()), (200, "kick-laptop"));
    let theirs = ui.get(&format!(
        "/api/local/file?dir={}&path=kick.wav&side=theirs",
        enc(dir)
    ));
    assert_eq!((theirs.status, theirs.body.as_str()), (200, "kick-node"));
    let outside = ui.get(&format!(
        "/api/local/file?dir={}&path=../../etc/passwd&side=mine",
        enc(dir)
    ));
    assert_eq!(outside.status, 400);
}

/// A conflict needs a choice; keeping both puts the node's copy beside mine.
fn reconcile_keeping_both(w: &World, laptop: &Path, dir: &str) {
    let ui = &w.ui;
    // A conflict needs a choice. The preview changes nothing.
    let r = ui.post("/api/local/apply", json!({"dir": dir, "yes": true}));
    assert_eq!(r.status, 400, "{}", r.body);
    assert!(r.body.contains("kick.wav"));
    let preview = ui.post(
        "/api/local/apply",
        json!({"dir": dir, "choices": {"kick.wav": "both"}, "label": "node"}),
    );
    assert_eq!(preview.status, 200, "{}", preview.body);
    assert!(preview.json()["applied"].is_null());
    assert!(!laptop.join("drums.wav").exists());

    let r = ui.post(
        "/api/local/apply",
        json!({"dir": dir, "choices": {"kick.wav": "both"}, "label": "node", "yes": true}),
    );
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(fs::read(laptop.join("drums.wav")).unwrap(), b"drums");
    assert_eq!(fs::read(laptop.join("kick.wav")).unwrap(), b"kick-laptop");
    assert_eq!(
        fs::read(laptop.join("kick (node).wav")).unwrap(),
        b"kick-node"
    );
    assert_eq!(fs::read(laptop.join("song.als")).unwrap(), b"v2 laptop");

    let f = ui
        .get(&format!("/api/local/folder?dir={}", enc(dir)))
        .json();
    assert_eq!(f["state"], "pending");
}

/// Pushing is a fast-forward; unfollowing forgets the link and keeps the files.
fn push_then_unfollow(w: &World, laptop: &Path, dir: &str) {
    let ui = &w.ui;
    // Push is a plain fast-forward.
    let r = ui.post("/api/local/push", json!({"dir": dir}));
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.json()["branched"], false);
    let ov = ui.get("/api/local/overview").json();
    assert_eq!(ov["folders"][0]["state"], "synced");

    // Unfollowing forgets the link and keeps the files.
    let r = ui.post("/api/local/unfollow", json!({"dir": dir}));
    assert_eq!(r.status, 200);
    assert!(laptop.join("song.als").exists());
    assert_eq!(ui.get("/api/local/overview").json()["folders"], json!([]));
}

#[test]
fn stash_and_take_theirs_work_through_the_web_api() {
    let w = world();
    let ui = &w.ui;
    assert_eq!(
        ui.post(
            "/api/local/connect",
            json!({"url": w.node_url(), "user": "admin", "password": PASSWORD}),
        )
        .status,
        200
    );
    let laptop = w.tmp.path().join("laptop");
    let dir = ui
        .post(
            "/api/local/follow",
            json!({"server": w.node_url(), "project": "scotty", "dir": laptop.to_str().unwrap()}),
        )
        .json()["dir"]
        .as_str()
        .unwrap()
        .to_owned();
    w.node_save(
        &[
            ("song.als", b"v1"),
            ("notes.md", b"# notes\n"),
            ("kick.wav", b"kick-node"),
        ],
        "second",
    );
    fs::write(laptop.join("song.als"), b"mine").unwrap();

    let r = ui.post("/api/local/stash", json!({"dir": dir}));
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(fs::read(laptop.join("song.als")).unwrap(), b"v1");
    assert_eq!(fs::read(laptop.join("kick.wav")).unwrap(), b"kick-node");
    let f = ui
        .get(&format!("/api/local/folder?dir={}", enc(&dir)))
        .json();
    assert_eq!(f["stash"]["files"], 1);

    let r = ui.post("/api/local/reapply", json!({"dir": dir, "yes": true}));
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(fs::read(laptop.join("song.als")).unwrap(), b"mine");
    assert!(ui
        .get(&format!("/api/local/folder?dir={}", enc(&dir)))
        .json()["stash"]
        .is_null());

    // Take theirs after pushing mine to its own line.
    w.node_save(
        &[
            ("song.als", b"v3"),
            ("notes.md", b"# notes\n"),
            ("kick.wav", b"kick-node"),
        ],
        "third",
    );
    let r = ui.post("/api/local/take-theirs", json!({"dir": dir}));
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(fs::read(laptop.join("song.als")).unwrap(), b"v3");
    let f = ui
        .get(&format!("/api/local/folder?dir={}", enc(&dir)))
        .json();
    assert_eq!(f["state"], "synced");
}

/// Polls a background job until it stops running; returns every progress reading along the way.
fn wait_for_job(ui: &ClientServer, id: u64) -> (Value, Vec<Value>) {
    let mut readings = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let j = ui.get(&format!("/api/local/job?id={id}")).json();
        readings.push(j["progress"].clone());
        if j["status"] != "running" {
            return (j, readings);
        }
        assert!(Instant::now() < deadline, "the job never finished: {j}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn bringing_a_project_in_runs_as_a_job_with_progress() {
    let w = world();
    let ui = &w.ui;
    assert_eq!(
        ui.post(
            "/api/local/connect",
            json!({"url": w.node_url(), "user": "admin", "password": PASSWORD}),
        )
        .status,
        200
    );
    // A project with some bytes in it, so progress has something to count.
    w.node_save(
        &[
            ("song.als", &[7u8; 300_000]),
            ("kick.wav", &[9u8; 200_000]),
            ("notes.md", b"# notes\n"),
        ],
        "bigger",
    );
    let dir = w.tmp.path().join("big");
    let r = ui.post(
        "/api/local/follow/start",
        json!({"server": w.node_url(), "project": "scotty", "dir": dir.to_str().unwrap()}),
    );
    assert_eq!(r.status, 200, "{}", r.body);
    let id = r.json()["job"].as_u64().unwrap();

    let (job, readings) = wait_for_job(ui, id);
    assert_eq!(job["status"], "done", "{job}");
    assert!(job["dir"].as_str().unwrap().ends_with("big"));
    // The last reading is complete, and the counters never ran backwards or past the total.
    let last = readings.last().unwrap();
    assert_eq!(last["files_total"], 3);
    assert_eq!(last["files_done"], 3);
    assert_eq!(last["bytes_total"], 500_008);
    assert_eq!(last["bytes_done"], 500_008);
    let mut seen = 0;
    for p in &readings {
        let done = p["bytes_done"].as_u64().unwrap();
        assert!(done >= seen && done <= 500_008, "{readings:?}");
        seen = done;
    }
    assert_eq!(fs::read(dir.join("kick.wav")).unwrap(), vec![9u8; 200_000]);
    // The folder is followed once the job is done.
    assert_eq!(
        ui.get("/api/local/overview").json()["folders"][0]["state"],
        "synced"
    );
}

/// A project nothing was saved to yet: the comparison says every file here is this folder's own,
/// bringing it in just follows it (there is nothing to download), and the first push makes the
/// project's first version. It used to fail with "the line main has no versions yet".
#[test]
fn a_project_with_no_versions_can_be_brought_in_and_pushed_to() {
    let w = world();
    let ui = &w.ui;
    assert_eq!(
        ui.post(
            "/api/local/connect",
            json!({"url": w.node_url(), "user": "admin", "password": PASSWORD}),
        )
        .status,
        200
    );
    let server = w.node_url();
    let enc = |s: &str| s.replace('/', "%2F");

    // A folder that already has work in it.
    let dir = w.tmp.path().join("other");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("idea.wav"), b"first idea").unwrap();
    let c = ui.get(&format!(
        "/api/local/compare?server={}&project=other-project&dir={}&line=main",
        enc(&server),
        enc(dir.to_str().unwrap())
    ));
    assert_eq!(c.status, 200, "{}", c.body);
    let c = c.json();
    assert!(c["head"].is_null(), "{c}");
    assert_eq!(c["files"][0]["path"], "idea.wav");
    assert_eq!(c["files"][0]["status"], "local_only", "{c}");

    let r = ui.post(
        "/api/local/follow/start",
        json!({"server": server, "project": "other-project", "dir": dir.to_str().unwrap()}),
    );
    assert_eq!(r.status, 200, "{}", r.body);
    let (job, _) = wait_for_job(ui, r.json()["job"].as_u64().unwrap());
    assert_eq!(job["status"], "done", "{job}");
    assert_eq!(
        fs::read(dir.join("idea.wav")).unwrap(),
        b"first idea",
        "nothing here was touched"
    );
    let followed = ui.get("/api/local/overview").json()["folders"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["project"] == "other-project")
        .cloned()
        .unwrap();
    assert_eq!(followed["state"], "never_synced", "{followed}");

    // The first push makes the project's first version, and the folder is then in step.
    let folder = followed["dir"].as_str().unwrap().to_owned();
    let p = ui.post("/api/local/push", json!({"dir": folder}));
    assert_eq!(p.status, 200, "{}", p.body);
    assert!(p.json()["snapshot"].is_string(), "{}", p.body);
    let after = ui.get("/api/local/overview").json()["folders"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["project"] == "other-project")
        .cloned()
        .unwrap();
    assert_eq!(after["state"], "synced", "{after}");

    // An empty project into a folder that doesn't exist yet: the folder is made, empty.
    let fresh = w.tmp.path().join("fresh-empty");
    w.store(&["project", "create", "blank"]);
    let r = ui.post(
        "/api/local/follow/start",
        json!({"server": server, "project": "blank", "dir": fresh.to_str().unwrap()}),
    );
    let (job, _) = wait_for_job(ui, r.json()["job"].as_u64().unwrap());
    assert_eq!(job["status"], "done", "{job}");
    assert!(fresh.is_dir());
}

#[test]
fn a_bring_in_that_cannot_start_reports_why_and_an_unknown_job_is_not_found() {
    let w = world();
    let ui = &w.ui;
    assert_eq!(
        ui.post(
            "/api/local/connect",
            json!({"url": w.node_url(), "user": "admin", "password": PASSWORD}),
        )
        .status,
        200
    );
    // A folder path that is a file cannot be read, so the bring-in cannot start.
    let taken = w.tmp.path().join("taken");
    fs::write(&taken, b"not a folder").unwrap();
    let id = ui
        .post(
            "/api/local/follow/start",
            json!({"server": w.node_url(), "project": "scotty", "dir": taken.to_str().unwrap()}),
        )
        .json()["job"]
        .as_u64()
        .unwrap();
    let (job, _) = wait_for_job(ui, id);
    assert_eq!(job["status"], "failed", "{job}");
    assert!(
        job["error"].as_str().unwrap().contains("cannot read"),
        "{job}"
    );
    assert_eq!(ui.get("/api/local/job?id=99999").status, 404);
}

#[test]
fn a_moved_folder_can_be_relinked_and_a_deleted_one_removed() {
    let w = world();
    let ui = &w.ui;
    assert_eq!(
        ui.post(
            "/api/local/connect",
            json!({"url": w.node_url(), "user": "admin", "password": PASSWORD}),
        )
        .status,
        200
    );
    let first = w.tmp.path().join("SCOTTY_MUSIC");
    let dir = ui
        .post(
            "/api/local/follow",
            json!({"server": w.node_url(), "project": "scotty", "dir": first.to_str().unwrap()}),
        )
        .json()["dir"]
        .as_str()
        .unwrap()
        .to_owned();
    let state = |ui: &ClientServer| {
        ui.post("/api/local/check", json!({})).json()["folders"][0]["state"].clone()
    };
    assert_eq!(state(ui), "synced");

    // The folder is moved: it is reported missing, and can be pointed at its new place.
    let moved = w.tmp.path().join("Music").join("renamed");
    fs::create_dir_all(moved.parent().unwrap()).unwrap();
    fs::rename(&first, &moved).unwrap();
    assert_eq!(state(ui), "folder_missing");

    // An empty folder would look like every file was deleted, so it is refused.
    let empty = w.tmp.path().join("empty");
    fs::create_dir_all(&empty).unwrap();
    let r = ui.post(
        "/api/local/relink",
        json!({"dir": dir, "new_dir": empty.to_str().unwrap()}),
    );
    assert_eq!(r.status, 409, "{}", r.body);
    assert!(r.body.contains("empty"), "{}", r.body);

    let r = ui.post(
        "/api/local/relink",
        json!({"dir": dir, "new_dir": moved.to_str().unwrap()}),
    );
    assert_eq!(r.status, 200, "{}", r.body);
    let new_dir = r.json()["dir"].as_str().unwrap().to_owned();
    assert!(new_dir.ends_with("renamed"), "{new_dir}");
    // Everything the link remembered came along: it is in sync again, not "never synced".
    assert_eq!(state(ui), "synced");
    let f = ui
        .get(&format!("/api/local/folder?dir={}", enc(&new_dir)))
        .json();
    assert_eq!(f["mine"], json!([]));
    // Nothing else was linked to the old place any more.
    let r = ui.post(
        "/api/local/relink",
        json!({"dir": dir, "new_dir": moved.to_str().unwrap()}),
    );
    assert_eq!(r.status, 400, "{}", r.body);

    // The folder is deleted for good: the sync can be removed, leaving no state behind.
    fs::remove_dir_all(&moved).unwrap();
    assert_eq!(state(ui), "folder_missing");
    let r = ui.post("/api/local/unfollow", json!({"dir": new_dir}));
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(ui.get("/api/local/overview").json()["folders"], json!([]));
    let leftovers: Vec<String> = fs::read_dir(&w.client_dir)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with("base-") || n.starts_with("cache-") || n.starts_with("stash-"))
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");

    // The project is offered again, and can be brought in to a new folder.
    let ov = ui.get("/api/local/overview").json();
    assert!(ov["not_following"]
        .as_array()
        .unwrap()
        .iter()
        .any(|p| p["project"] == "scotty"));
    let fresh = w.tmp.path().join("fresh");
    let r = ui.post(
        "/api/local/follow",
        json!({"server": w.node_url(), "project": "scotty", "dir": fresh.to_str().unwrap()}),
    );
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(fs::read(fresh.join("kick.wav")).unwrap(), b"kick-v1");
}

/// Reorganizing a folder is not a mass removal; really deleting most of it is, and then the page
/// can push anyway on purpose.
#[test]
fn pushing_a_reorganized_folder_works_and_a_mass_deletion_needs_force() {
    let w = world();
    let ui = &w.ui;
    assert_eq!(
        ui.post(
            "/api/local/connect",
            json!({"url": w.node_url(), "user": "admin", "password": PASSWORD}),
        )
        .status,
        200
    );
    // A project with plenty of files, made on the node.
    w.store(&["project", "create", "library"]);
    let seed = w.tmp.path().join("seed-library");
    for i in 0..40 {
        fs::create_dir_all(&seed).unwrap();
        fs::write(seed.join(format!("track-{i:02}.mp3")), format!("track {i}")).unwrap();
    }
    w.store(&[
        "snapshot",
        "library",
        "--dir",
        seed.to_str().unwrap(),
        "-m",
        "first",
    ]);
    let folder = w.tmp.path().join("MP3_Library");
    let dir = ui
        .post(
            "/api/local/follow",
            json!({"server": w.node_url(), "project": "library", "dir": folder.to_str().unwrap()}),
        )
        .json()["dir"]
        .as_str()
        .unwrap()
        .to_owned();

    // Every file moves into new folders: pushes without force.
    for i in 0..40 {
        let to = folder.join(format!("sorted/{}/track-{i:02}.mp3", i % 4));
        fs::create_dir_all(to.parent().unwrap()).unwrap();
        fs::rename(folder.join(format!("track-{i:02}.mp3")), to).unwrap();
    }
    let r = ui.post("/api/local/push", json!({"dir": dir}));
    assert_eq!(r.status, 200, "{}", r.body);

    // Now really delete most of them: refused, and nothing is sent, until forced.
    for i in 0..30 {
        fs::remove_file(folder.join(format!("sorted/{}/track-{i:02}.mp3", i % 4))).unwrap();
    }
    let r = ui.post("/api/local/push", json!({"dir": dir}));
    assert_eq!(r.status, 409, "{}", r.body);
    assert!(r.body.contains("would remove 30 of 40"), "{}", r.body);
    let r = ui.post("/api/local/push", json!({"dir": dir, "force": true}));
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.json()["removed"], 30);
}

#[test]
fn choosing_a_folder_lists_only_folders() {
    let w = world();
    let base = w.tmp.path().join("browse");
    fs::create_dir_all(base.join("Music")).unwrap();
    fs::create_dir_all(base.join(".hidden")).unwrap();
    fs::write(base.join("file.txt"), b"x").unwrap();
    let r = w.ui.get(&format!(
        "/api/local/browse?path={}",
        enc(base.to_str().unwrap())
    ));
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.json()["dirs"], json!(["Music"]));

    // A project's default folder does not exist until it is brought in; choosing it must still
    // open (at the closest folder that does exist) rather than fail.
    let missing = base.join("Music").join("MP3_Library");
    let r = w.ui.get(&format!(
        "/api/local/browse?path={}",
        enc(missing.to_str().unwrap())
    ));
    assert_eq!(r.status, 200, "{}", r.body);
    assert!(
        r.json()["path"].as_str().unwrap().ends_with("Music"),
        "{}",
        r.body
    );
}

#[test]
fn a_configured_but_missing_store_still_refuses_to_serve() {
    // Client mode is only for computers with no store configured. A drive that is unplugged
    // must stay an error, never a quiet switch to sync-only.
    let tmp = tempfile::tempdir().unwrap();
    let out = run(
        &[
            "--data-dir",
            tmp.path().join("missing").to_str().unwrap(),
            "serve",
            "--bind",
            "127.0.0.1:0",
        ],
        &tmp.path().join("client"),
        None,
    );
    assert!(!out.status.success(), "{}", text(&out));
}

#[test]
fn a_folder_with_files_is_compared_then_reconciled_before_it_is_followed() {
    let w = world();
    let ui = &w.ui;
    assert_eq!(
        ui.post(
            "/api/local/connect",
            json!({"url": w.node_url(), "user": "admin", "password": PASSWORD}),
        )
        .status,
        200
    );
    // This computer already has part of the project: one identical file, one that differs, one
    // only here.
    let dir = w.tmp.path().join("mac-copy");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("notes.md"), b"# notes\n").unwrap();
    fs::write(dir.join("kick.wav"), b"kick-local").unwrap();
    fs::write(dir.join("extra.wav"), b"only here").unwrap();
    let d = enc(dir.to_str().unwrap());
    let cmp = ui.get(&format!(
        "/api/local/compare?server={}&project=scotty&dir={d}",
        enc(&w.node_url())
    ));
    assert_eq!(cmp.status, 200, "{}", cmp.body);
    let statuses: std::collections::BTreeMap<String, String> = cmp.json()["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| {
            (
                f["path"].as_str().unwrap().to_owned(),
                f["status"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    assert_eq!(statuses["song.als"], "node_only");
    assert_eq!(statuses["notes.md"], "same");
    assert_eq!(statuses["kick.wav"], "differs");
    assert_eq!(statuses["extra.wav"], "local_only");
    // Nothing moved yet.
    assert_eq!(fs::read(dir.join("kick.wav")).unwrap(), b"kick-local");
    assert!(!dir.join("song.als").exists());

    // A conflict with no choice refuses to bring the project in.
    let r = ui.post(
        "/api/local/follow/start",
        json!({"server": w.node_url(), "project": "scotty", "dir": dir.to_str().unwrap()}),
    );
    let (job, _) = wait_for_job(ui, r.json()["job"].as_u64().unwrap());
    assert_eq!(job["status"], "failed", "{job}");
    assert_eq!(fs::read(dir.join("kick.wav")).unwrap(), b"kick-local");

    // Keeping mine for the conflict brings in the rest and keeps the folder's own files.
    let r = ui.post(
        "/api/local/follow/start",
        json!({
            "server": w.node_url(),
            "project": "scotty",
            "dir": dir.to_str().unwrap(),
            "choices": {"kick.wav": "mine"}
        }),
    );
    let (job, _) = wait_for_job(ui, r.json()["job"].as_u64().unwrap());
    assert_eq!(job["status"], "done", "{job}");
    assert_eq!(fs::read(dir.join("song.als")).unwrap(), b"v1");
    assert_eq!(fs::read(dir.join("kick.wav")).unwrap(), b"kick-local");
    assert_eq!(fs::read(dir.join("extra.wav")).unwrap(), b"only here");
    // Folded in, the folder counts as the node's version: its own work is ready to push, not
    // silently pushed.
    let state = ui.get("/api/local/overview").json()["folders"][0]["state"].clone();
    assert_eq!(state, "pending");
}

#[test]
fn bringing_in_a_folder_that_was_already_synced_is_refused_at_once() {
    let w = world();
    let ui = &w.ui;
    assert_eq!(
        ui.post(
            "/api/local/connect",
            json!({"url": w.node_url(), "user": "admin", "password": PASSWORD}),
        )
        .status,
        200
    );
    let dir = w.tmp.path().join("synced-already");
    let id = ui
        .post(
            "/api/local/follow/start",
            json!({"server": w.node_url(), "project": "scotty", "dir": dir.to_str().unwrap()}),
        )
        .json()["job"]
        .as_u64()
        .unwrap();
    let (done, _) = wait_for_job(ui, id);
    assert_eq!(done["status"], "done");
    // The folder is known by its canonical path, the one the page uses.
    let dir = done["dir"].as_str().unwrap().to_owned();

    // Refused at once, before anything is brought in.
    let r = ui.post("/api/local/adopt", json!({"dir": dir, "choices": {}}));
    assert_eq!(r.status, 409, "{}", r.body);
    assert!(r.body.contains("synced before"), "{}", r.body);
}

#[test]
fn bringing_in_a_never_synced_folder_reports_progress() {
    let w = world();
    let ui = &w.ui;
    assert_eq!(
        ui.post(
            "/api/local/connect",
            json!({"url": w.node_url(), "user": "admin", "password": PASSWORD}),
        )
        .status,
        200
    );
    w.node_save(
        &[("song.als", &[7u8; 300_000]), ("notes.md", b"# notes\n")],
        "bigger",
    );
    // Not synced yet, but with files in it, so it is brought in by adopting the line.
    let dir = w.tmp.path().join("never-synced");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("notes.md"), b"# notes\n").unwrap();
    fs::write(dir.join("extra.wav"), b"only here").unwrap();
    let r = ui.post(
        "/api/local/follow/start",
        json!({"server": w.node_url(), "project": "scotty", "dir": dir.to_str().unwrap()}),
    );
    assert_eq!(r.status, 200, "{}", r.body);
    let id = r.json()["job"].as_u64().unwrap();
    let (job, readings) = wait_for_job(ui, id);
    assert_eq!(job["status"], "done", "{job}");
    // The page shows "preparing…" until the totals are known; they must reach the job.
    let last = readings.last().unwrap();
    assert_eq!(last["files_total"], 1, "{readings:?}");
    assert_eq!(last["bytes_total"], 300_000, "{readings:?}");
    // Each file that lands is named, so the page can mark it as downloaded.
    assert_eq!(last["finished"], json!(["song.als"]), "{readings:?}");
}

#[test]
fn nothing_is_reported_as_syncing_when_nothing_is() {
    let w = world();
    let r = w.ui.get("/api/local/activity");
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.json()["jobs"], json!([]));
    assert_eq!(r.json()["busy"], json!([]));
}

/// Every file the web cache holds a body in.
fn kept_bodies(client_dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let web = client_dir.join("cache/web");
    let dirs = |p: &Path| -> Vec<PathBuf> {
        fs::read_dir(p)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .collect()
    };
    for account in dirs(&web) {
        for shard in dirs(&account.join("bodies")) {
            out.extend(dirs(&shard));
        }
    }
    out
}

/// Waits for `n` kept bodies: a copy is published just after the browser has the last byte.
fn wait_kept(client_dir: &Path, n: usize) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while kept_bodies(client_dir).len() < n {
        assert!(Instant::now() < deadline, "fewer than {n} answers kept");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn tiny_png() -> Vec<u8> {
    let mut out = std::io::Cursor::new(Vec::new());
    image::RgbImage::from_pixel(64, 64, image::Rgb([200, 40, 40]))
        .write_to(&mut out, image::ImageFormat::Png)
        .unwrap();
    out.into_inner()
}

fn connected_with_art() -> World {
    let w = world();
    w.node_save(
        &[("art.png", &tiny_png()), ("notes.md", b"# notes\n")],
        "art",
    );
    let r = w.ui.post(
        "/api/local/connect",
        json!({"url": w.node_url(), "user": "admin", "password": PASSWORD}),
    );
    assert_eq!(r.status, 200, "{}", r.body);
    w
}

const TREE: &str = "/api/projects/scotty/tree?ref=main";
const THUMB: &str = "/api/projects/scotty/preview?ref=main&path=art.png&kind=thumb256";

/// Asks until the node has made the thumbnail.
fn wait_for_thumb(ui: &ClientServer) -> Reply {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let r = ui.get(THUMB);
        if r.status != 202 {
            return r;
        }
        assert!(Instant::now() < deadline, "the thumbnail never came");
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn listings_and_previews_are_kept_and_still_shown_when_no_node_answers() {
    let w = connected_with_art();
    let ui = &w.ui;
    let log = "/api/projects/scotty/log?line=main";
    let detail = "/api/projects/scotty";
    for url in ["/api/projects", detail, log, TREE] {
        assert_eq!(ui.get(url).status, 200, "{url}");
    }
    assert_eq!(wait_for_thumb(ui).status, 200);
    wait_kept(&w.client_dir, 5);
    // The old file in the config folder is gone for good.
    assert!(!w.client_dir.join("projects-cache.json").exists());

    // Originals are never kept.
    let before = kept_bodies(&w.client_dir).len();
    let file = ui.get("/api/projects/scotty/file?ref=main&path=notes.md");
    assert_eq!((file.status, file.body.as_str()), (200, "# notes\n"));
    assert_eq!(kept_bodies(&w.client_dir).len(), before);

    // Unchanged on the node: the bytes come from disk. Changing our copy proves which one is sent.
    let tree = ui.get(TREE);
    let body = kept_bodies(&w.client_dir)
        .into_iter()
        .find(|p| fs::read(p).is_ok_and(|b| b == tree.body.as_bytes()))
        .expect("the tree is kept");
    fs::write(&body, br#"{"from":"disk"}"#).unwrap();
    let again = ui.get(TREE);
    assert_eq!(again.status, 200, "{}", again.headers);
    assert_eq!(again.body, r#"{"from":"disk"}"#);

    // A browser that already has it gets a 304, with no body.
    let etag = again
        .headers
        .lines()
        .find_map(|l| {
            l.to_ascii_lowercase()
                .strip_prefix("etag: ")
                .map(str::to_owned)
        })
        .expect("an etag");
    let r = http(
        ui.port,
        "GET",
        TREE,
        &[("Cookie", &ui.cookie()), ("If-None-Match", &etag)],
        None,
    );
    assert_eq!((r.status, r.body.as_str()), (304, ""));

    // A new version is a new answer, not the kept one.
    w.node_save(&[("new.md", b"new")], "second");
    let fresh = ui.get(TREE);
    assert_eq!(fresh.status, 200);
    wait_kept(&w.client_dir, 6);
    assert!(
        fresh.json()["entries"].to_string().contains("new.md"),
        "{}",
        fresh.body
    );

    // No node: what was seen is still here, and says it is the kept copy.
    let tree_before = ui.get(TREE).body;
    let World {
        node,
        ui,
        tmp: _tmp,
        ..
    } = w;
    drop(node);
    let offline = ui.get(TREE);
    assert_eq!(offline.status, 200, "{}", offline.body);
    assert_eq!(offline.body, tree_before);
    assert!(offline
        .headers
        .to_ascii_lowercase()
        .contains("x-stemma-offline"));
    for url in ["/api/projects", detail, log, THUMB] {
        let r = ui.get(url);
        assert_eq!(r.status, 200, "{url}: {}", r.body);
        assert!(
            r.headers.to_ascii_lowercase().contains("x-stemma-offline"),
            "{url}"
        );
    }
    // Never seen, or never kept: says no node answers.
    for url in [
        "/api/projects/other-project",
        "/api/me",
        "/api/projects/scotty/file?ref=main&path=notes.md",
    ] {
        let r = ui.get(url);
        assert_eq!(r.status, 503, "{url}: {}", r.body);
        assert_eq!(r.json()["offline"], true, "{url}");
    }
}

#[test]
fn signing_out_clears_what_was_kept_for_that_node() {
    let w = connected_with_art();
    assert_eq!(w.ui.get(TREE).status, 200);
    assert_eq!(wait_for_thumb(&w.ui).status, 200);
    wait_kept(&w.client_dir, 2);
    let out = run(&["logout"], &w.client_dir, None);
    assert!(out.status.success(), "{}", text(&out));
    assert!(
        kept_bodies(&w.client_dir).is_empty(),
        "signing out keeps nothing"
    );
}

#[test]
fn a_kept_answer_is_dropped_when_the_node_refuses_it() {
    let w = connected_with_art();
    let ui = &w.ui;
    let log = "/api/projects/other-project/log?line=main";
    let r = ui.get(log);
    assert_eq!(r.status, 200, "{}", r.body);
    wait_kept(&w.client_dir, 1);
    let gone = http(
        ui.port,
        "DELETE",
        "/api/projects/other-project?confirm=other-project",
        &[("Cookie", &ui.cookie()), ("X-Stemma-Local", "1")],
        None,
    );
    assert!(gone.status < 300, "{}: {}", gone.status, gone.body);
    assert_eq!(ui.get(log).status, 404);

    // With the node gone there is no stale copy to bring it back.
    let World {
        node,
        ui,
        tmp: _tmp,
        ..
    } = w;
    drop(node);
    assert_eq!(ui.get(log).status, 503);
}

// ---- a transfer that was cut off ----

/// The one followed folder's id, from the lock file its first sync left.
fn only_link_id(client_dir: &Path) -> String {
    fs::read_dir(client_dir)
        .unwrap()
        .flatten()
        .find_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            name.strip_prefix("link-")?
                .strip_suffix(".lock")
                .map(str::to_owned)
        })
        .expect("a followed folder")
}

fn follow_scotty(w: &World) -> PathBuf {
    let dir = w.tmp.path().join("scotty-here");
    let r = w.ui.post(
        "/api/local/follow/start",
        json!({"server": w.node_url(), "project": "scotty", "dir": dir.to_str().unwrap()}),
    );
    assert_eq!(r.status, 200, "{}", r.body);
    let job = r.json()["job"].as_u64().unwrap();
    let (j, _) = wait_for_job(&w.ui, job);
    assert_eq!(j["status"], "done", "{j}");
    fs::canonicalize(dir).unwrap()
}

#[test]
fn an_interrupted_pull_is_shown_with_what_arrived_and_carries_on_from_the_button() {
    let w = connected_with_art();
    let dir = follow_scotty(&w);
    let dir_s = dir.to_str().unwrap();
    assert_eq!(
        w.ui.get("/api/local/overview").json()["folders"][0]["interrupted"],
        Value::Null
    );

    w.node_save(&[("later.md", b"from the node")], "newer");
    let id = only_link_id(&w.client_dir);
    fs::create_dir_all(w.client_dir.join("transfers")).unwrap();
    fs::write(
        w.client_dir
            .join(format!("transfers/{id}.interrupted.json")),
        json!({"op": "pull", "error": "timed out", "at": 1, "files_done": 3, "files_total": 9,
               "bytes_done": 30, "bytes_total": 90})
        .to_string(),
    )
    .unwrap();

    // Both pages say so, straight away, even though the overview itself is reused for an hour.
    let row = w.ui.get("/api/local/overview").json()["folders"][0]["interrupted"].clone();
    assert_eq!(
        (row["direction"].clone(), row["files_done"].clone()),
        (json!("down"), json!(3))
    );
    let detail =
        w.ui.get(&format!("/api/local/folder?dir={}", enc(dir_s)))
            .json();
    assert_eq!(detail["interrupted"]["error"], "timed out");

    let r = w.ui.post("/api/local/resume", json!({"dir": dir_s}));
    assert_eq!(r.status, 200, "{}", r.body);
    let (j, _) = wait_for_job(&w.ui, r.json()["job"].as_u64().unwrap());
    assert_eq!(j["status"], "done", "{j}");
    assert_eq!(fs::read(dir.join("later.md")).unwrap(), b"from the node");
    assert!(!w
        .client_dir
        .join(format!("transfers/{id}.interrupted.json"))
        .exists());
    assert_eq!(
        w.ui.get("/api/local/overview").json()["folders"][0]["interrupted"],
        Value::Null
    );

    // With nothing interrupted there is nothing to resume.
    assert_eq!(
        w.ui.post("/api/local/resume", json!({"dir": dir_s})).status,
        409
    );
}

/// Opens an upload on the node with `staged` already received, as a push that was cut off leaves it.
fn cut_off_push(w: &World, staged: &str, data: &str) -> String {
    let token = stored_token(&w.client_dir);
    let bearer = format!("Bearer {token}");
    let headers = [("Authorization", bearer.as_str())];
    let r = http(
        w.node.port,
        "POST",
        "/api/projects/scotty/uploads",
        &headers,
        Some(&json!({"line": "main"})),
    );
    assert_eq!(r.status, 200, "{}", r.body);
    let sid = r.json()["id"].as_str().unwrap().to_owned();
    let body: Value = serde_json::from_str(data).unwrap();
    let path = format!("/api/uploads/{sid}/file?path={staged}");
    let r = http(w.node.port, "PUT", &path, &headers, Some(&body));
    assert_eq!(r.status, 200, "{}", r.body);
    sid
}

fn remember_session(w: &World, sid: &str, paths: &[&str]) {
    let id = only_link_id(&w.client_dir);
    fs::create_dir_all(w.client_dir.join("transfers")).unwrap();
    fs::write(
        w.client_dir.join(format!("transfers/{id}.upload.json")),
        json!({"server": w.node_url(), "project": "scotty", "line": "main",
               "session": sid, "paths": paths})
        .to_string(),
    )
    .unwrap();
}

fn node_paths(w: &World) -> String {
    let (_, body) = raw(
        w.node.port,
        "GET",
        "/api/projects/scotty/tree?ref=main",
        Some(&stored_token(&w.client_dir)),
    );
    body
}

#[test]
fn a_push_that_was_cut_off_sends_only_what_the_node_is_still_missing() {
    let w = connected_with_art();
    let dir = follow_scotty(&w);
    let sent = r#"{"a":1}"#;
    fs::write(dir.join("sent.json"), sent).unwrap();
    fs::write(dir.join("other.md"), "not sent yet").unwrap();
    let sid = cut_off_push(&w, "sent.json", sent);
    remember_session(&w, &sid, &["sent.json", "other.md"]);

    let out = run(&["sync", dir.to_str().unwrap()], &w.client_dir, None);
    let said = text(&out);
    assert!(out.status.success(), "{said}");
    assert!(said.contains("Uploading 1 file"), "{said}");
    let tree = node_paths(&w);
    assert!(
        tree.contains("sent.json") && tree.contains("other.md"),
        "{tree}"
    );
    let id = only_link_id(&w.client_dir);
    assert!(!w
        .client_dir
        .join(format!("transfers/{id}.upload.json"))
        .exists());
}

#[test]
fn a_file_deleted_after_a_push_was_cut_off_does_not_come_back() {
    let w = connected_with_art();
    let dir = follow_scotty(&w);
    fs::write(dir.join("keep.md"), "kept").unwrap();
    let ghost = r#"{"deleted":"since"}"#;
    let sid = cut_off_push(&w, "ghost.json", ghost);
    remember_session(&w, &sid, &["ghost.json", "keep.md"]);

    let out = run(&["sync", dir.to_str().unwrap()], &w.client_dir, None);
    assert!(out.status.success(), "{}", text(&out));
    let tree = node_paths(&w);
    assert!(tree.contains("keep.md"), "{tree}");
    assert!(!tree.contains("ghost.json"), "{tree}");
}

#[test]
fn a_folder_whose_line_was_merged_or_deleted_says_so_and_never_loses_files() {
    let w = world();
    let ui = &w.ui;
    let ok = ui.post(
        "/api/local/connect",
        json!({"url": w.node_url(), "user": "admin", "password": PASSWORD}),
    );
    assert_eq!(ok.status, 200, "{}", ok.body);

    // The folder follows a line that has not moved off main, so it counts as merged into main.
    w.store(&["fork", "scotty", "--from", "main", "--line", "idea"]);
    let laptop = w.tmp.path().join("SCOTTY");
    let r = ui.post(
        "/api/local/follow",
        json!({"server": w.node_url(), "project": "scotty", "dir": laptop.to_str().unwrap(), "line": "idea"}),
    );
    assert_eq!(r.status, 200, "{}", r.body);
    let dir = r.json()["dir"].as_str().unwrap().to_owned();
    let folder = || {
        ui.get(&format!("/api/local/folder?dir={}", enc(&dir)))
            .json()
    };
    let f = folder();
    assert_eq!(
        (f["state"].clone(), f["merged_into"].clone()),
        (json!("synced"), json!("main"))
    );

    // Main moves on; the folder still reads as merged, and still in sync with its own line.
    w.node_save(
        &[
            ("song.als", b"v1"),
            ("notes.md", b"# notes\n"),
            ("kick.wav", b"kick-v1"),
            ("new.wav", b"x"),
        ],
        "second",
    );
    assert_eq!(folder()["merged_into"], "main");

    // The line is deleted on the node: the folder says so and keeps every file, including edits.
    fs::write(laptop.join("kick.wav"), b"edited here").unwrap();
    w.store(&["delete-line", "scotty", "idea"]);
    let f = folder();
    assert_eq!(f["state"], "line_gone", "{f}");
    assert_eq!(f["mine"].as_array().unwrap().len(), 1);
    assert_eq!(fs::read(laptop.join("kick.wav")).unwrap(), b"edited here");
    let ov = ui.post("/api/local/check", json!({})).json();
    assert_eq!(ov["folders"][0]["state"], "line_gone");

    // Restoring the line puts the folder back where it was.
    let r = ui.post("/api/local/restore-line", json!({"dir": dir}));
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(folder()["state"], "pending");

    // Or follow main instead: nothing changes on disk, and the folder shows how it differs.
    w.store(&["delete-line", "scotty", "idea"]);
    let missing = ui.post(
        "/api/local/follow-line",
        json!({"dir": dir, "line": "idea"}),
    );
    assert_eq!(
        missing.status, 409,
        "a line that does not exist cannot be followed"
    );
    let r = ui.post(
        "/api/local/follow-line",
        json!({"dir": dir, "line": "main"}),
    );
    assert_eq!(r.status, 200, "{}", r.body);
    let f = folder();
    assert_eq!(
        (f["state"].clone(), f["line"].clone()),
        (json!("diverged"), json!("main")),
        "{f}"
    );
    assert_eq!(fs::read(laptop.join("kick.wav")).unwrap(), b"edited here");
}

#[test]
fn the_scope_chosen_on_the_page_is_kept_and_shown() {
    let w = world();
    let ui = &w.ui;
    let ok = ui.post(
        "/api/local/connect",
        json!({"url": w.node_url(), "user": "admin", "password": PASSWORD}),
    );
    assert_eq!(ok.status, 200, "{}", ok.body);
    let ov = ui.post("/api/local/check", json!({})).json();
    let server = ov["remotes"][0]["server"].as_str().unwrap().to_owned();
    let r = ui.post(
        "/api/local/scope",
        json!({"server": server, "scope": "node"}),
    );
    assert_eq!(r.status, 200, "{}", r.body);
    let ov = ui.get("/api/local/overview").json();
    assert_eq!(ov["remotes"][0]["scope"], "node", "{ov}");
}

#[test]
fn safe_moves_are_planned_together_and_run_only_as_planned() {
    let w = world();
    let ui = &w.ui;
    let ok = ui.post(
        "/api/local/connect",
        json!({"url": w.node_url(), "user": "admin", "password": PASSWORD}),
    );
    assert_eq!(ok.status, 200, "{}", ok.body);
    let laptop = w.tmp.path().join("SCOTTY_MUSIC");
    fs::create_dir_all(&laptop).unwrap();
    fs::write(laptop.join("mine.txt"), b"already here").unwrap();
    let r = ui.post(
        "/api/local/follow",
        json!({"server": w.node_url(), "project": "scotty", "dir": laptop.to_str().unwrap()}),
    );
    assert_eq!(r.status, 200, "{}", r.body);
    let dir = r.json()["dir"].as_str().unwrap().to_owned();

    // The folder has a file of its own: pushing it is a safe move, and nothing is skipped.
    let plan = ui.post("/api/local/batch/plan", json!({})).json();
    assert_eq!(plan["skipped"], json!([]), "{plan}");
    assert_eq!(plan["moves"].as_array().unwrap().len(), 1, "{plan}");
    assert_eq!(plan["moves"][0]["kind"], "push");
    assert_eq!(plan["moves"][0]["dir"], json!(dir));

    // A plan is for the folder as it was: after another change it is refused, and nothing moves.
    fs::write(laptop.join("extra.txt"), b"added since").unwrap();
    let stale = ui.post("/api/local/batch/run", json!({"moves": plan["moves"]}));
    assert_eq!(stale.status, 409, "{}", stale.body);
    assert_eq!(
        ui.post("/api/local/check", json!({})).json()["folders"][0]["state"],
        "pending"
    );

    let plan = ui.post("/api/local/batch/plan", json!({})).json();
    let run = ui.post("/api/local/batch/run", json!({"moves": plan["moves"]}));
    assert_eq!(run.status, 200, "{}", run.body);
    assert_eq!(run.json()["results"][0]["ok"], true, "{}", run.body);
    assert_eq!(
        ui.get("/api/local/overview").json()["folders"][0]["state"],
        "synced"
    );
    let nothing = ui.post("/api/local/batch/plan", json!({})).json();
    assert_eq!(nothing["moves"], json!([]));
    assert_eq!(
        ui.post("/api/local/batch/run", json!({"moves": []})).status,
        400
    );

    // The node moves on and no longer has the folder's own files: bringing that in would delete
    // them, so it is not a safe move. It is listed as skipped, with why, and nothing is deleted.
    w.node_save(&[("song.als", b"v1"), ("drums.wav", b"drums")], "second");
    let plan = ui.post("/api/local/batch/plan", json!({})).json();
    assert_eq!(plan["moves"], json!([]), "{plan}");
    assert!(
        plan["skipped"][0]["reason"]
            .as_str()
            .unwrap()
            .contains("delete"),
        "{plan}"
    );
    assert!(laptop.join("mine.txt").exists());

    // A version that only adds is safe: it is brought in.
    w.node_save(
        &[
            ("song.als", b"v1"),
            ("drums.wav", b"drums"),
            ("mine.txt", b"already here"),
            ("extra.txt", b"added since"),
            ("notes.md", b"# notes\n"),
            ("kick.wav", b"kick-v1"),
            ("bass.wav", b"bass"),
        ],
        "third",
    );
    let plan = ui.post("/api/local/batch/plan", json!({})).json();
    assert_eq!(plan["moves"][0]["kind"], "bring_in", "{plan}");
    let run = ui.post("/api/local/batch/run", json!({"moves": plan["moves"]}));
    assert_eq!(run.status, 200, "{}", run.body);
    assert_eq!(run.json()["results"][0]["ok"], true, "{}", run.body);
    assert_eq!(fs::read(laptop.join("bass.wav")).unwrap(), b"bass");
}

/// The node reorganised the project. For a folder that only fell behind, that is a safe move:
/// the moved files are copied from where they are, so the batch brings it in without a review,
/// and the plan names each move instead of listing the old names under "will be deleted".
#[test]
fn a_move_on_the_node_is_a_safe_move_and_the_plan_says_moved() {
    let w = world();
    let ui = &w.ui;
    let r = ui.post(
        "/api/local/connect",
        json!({"url": w.node_url(), "user": "admin", "password": PASSWORD}),
    );
    assert_eq!(r.status, 200, "{}", r.body);
    let laptop = w.tmp.path().join("laptop");
    let dir = ui
        .post(
            "/api/local/follow",
            json!({"server": w.node_url(), "project": "scotty", "dir": laptop.to_str().unwrap()}),
        )
        .json()["dir"]
        .as_str()
        .unwrap()
        .to_owned();
    w.node_save(
        &[
            ("song.als", b"v1"),
            ("notes.md", b"# notes\n"),
            ("samples/drums/kick.wav", b"kick-v1"),
            ("new.wav", b"brand new"),
        ],
        "reorganised",
    );
    ui.post("/api/local/check", json!({}));

    let preview = ui.post("/api/local/apply", json!({"dir": dir}));
    assert_eq!(preview.status, 200, "{}", preview.body);
    let p = preview.json();
    let item = |path: &str| {
        p["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["path"] == path)
            .cloned()
            .unwrap_or_else(|| panic!("{path} in {p}"))
    };
    assert_eq!(item("samples/drums/kick.wav")["from"], "kick.wav");
    assert_eq!(item("kick.wav")["moved"], true);
    assert!(item("new.wav")["from"].is_null());
    assert_eq!(p["download_bytes"], 9, "only new.wav comes from the node");

    let plan = ui.post("/api/local/batch/plan", json!({})).json();
    assert_eq!(plan["skipped"], json!([]), "{plan}");
    assert_eq!(plan["moves"][0]["kind"], "bring_in", "{plan}");
    let r = ui.post("/api/local/batch/run", json!({"moves": plan["moves"]}));
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.json()["results"][0]["ok"], true, "{}", r.body);
    assert_eq!(
        fs::read(laptop.join("samples/drums/kick.wav")).unwrap(),
        b"kick-v1"
    );
    assert!(!laptop.join("kick.wav").exists());
    assert_eq!(fs::read(laptop.join("new.wav")).unwrap(), b"brand new");
}

/// A real removal on the node still waits for the person to look.
#[test]
fn a_removal_on_the_node_still_needs_a_review() {
    let w = world();
    let ui = &w.ui;
    ui.post(
        "/api/local/connect",
        json!({"url": w.node_url(), "user": "admin", "password": PASSWORD}),
    );
    let laptop = w.tmp.path().join("laptop");
    ui.post(
        "/api/local/follow",
        json!({"server": w.node_url(), "project": "scotty", "dir": laptop.to_str().unwrap()}),
    );
    w.node_save(
        &[("song.als", b"v1"), ("notes.md", b"# notes\n")],
        "no kick",
    );
    ui.post("/api/local/check", json!({}));
    let plan = ui.post("/api/local/batch/plan", json!({})).json();
    assert_eq!(plan["moves"], json!([]), "{plan}");
    assert!(
        plan["skipped"][0]["reason"]
            .as_str()
            .unwrap()
            .contains("delete 1 file"),
        "{plan}"
    );
}
