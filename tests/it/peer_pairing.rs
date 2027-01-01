//! Two real nodes: pair them with a one-time code over HTTP and check what each side recorded.

use crate::common::*;
use std::path::{Path, PathBuf};

struct Nodes {
    tmp: tempfile::TempDir,
    client_dir: PathBuf,
    a: PathBuf,
    url: String,
    server: Server,
}

fn init_store(client_dir: &Path, store: &Path) {
    let out = run(
        &[
            "--data-dir",
            store.to_str().unwrap(),
            "init",
            "--password-stdin",
        ],
        client_dir,
        Some(&format!("{PASSWORD}\n")),
    );
    assert!(out.status.success(), "{}", text(&out));
}

/// Node A is serving; more nodes can be created with `node`.
fn nodes() -> Nodes {
    let (tmp, client_dir, server) = start();
    let a = tmp.path().join("store");
    let url = format!("http://127.0.0.1:{}", server.port);
    Nodes {
        tmp,
        client_dir,
        a,
        url,
        server,
    }
}

impl Nodes {
    fn node(&self, name: &str) -> PathBuf {
        let p = self.tmp.path().join(name);
        init_store(&self.client_dir, &p);
        p
    }

    fn on(&self, store: &Path, args: &[&str]) -> std::process::Output {
        let mut full = vec!["--data-dir", store.to_str().unwrap()];
        full.extend_from_slice(args);
        run(&full, &self.client_dir, None)
    }

    fn ok(&self, store: &Path, args: &[&str]) -> String {
        let out = self.on(store, args);
        assert!(out.status.success(), "{args:?} failed:\n{}", text(&out));
        text(&out)
    }

    /// Allows `peer` to read `project`, turning cloning on first (it starts off between two people's nodes).
    fn allow(&self, peer: &str, project: &str) {
        self.ok(&self.a, &["peer", "cloning", peer, "on"]);
        self.ok(&self.a, &["peer", "allow", peer, project]);
    }

    fn fails(&self, store: &Path, args: &[&str]) -> String {
        let out = self.on(store, args);
        assert!(
            !out.status.success(),
            "{args:?} should have failed:\n{}",
            text(&out)
        );
        text(&out)
    }

    fn invite(&self) -> String {
        self.invite_on(&self.a)
    }

    /// A one-time pairing code from the node with the store `host`.
    fn invite_on(&self, host: &Path) -> String {
        let out = self.ok(host, &["peer", "invite"]);
        out.lines()
            .find_map(|l| l.strip_prefix("Pairing code: "))
            .expect("a code is printed")
            .trim()
            .to_owned()
    }
}

#[test]
fn two_nodes_pair_with_a_code_and_share_nothing_until_allowed() {
    let n = nodes();
    let b = n.node("b");
    n.ok(&n.a, &["project", "create", "album"]);

    let code = n.invite();
    let out = n.ok(&b, &["peer", "add", &n.url, "--code", &code, "--as", "bob"]);
    assert!(out.contains("Paired with"), "{out}");
    // Pairing binds both nodes' ML-DSA keys at once, on both sides.
    assert!(out.contains("Bound post-quantum"), "{out}");

    // B knows A, A knows B, and neither shares anything yet.
    let list_b = n.ok(&b, &["peer", "list"]);
    assert!(
        list_b.contains(&n.url) && list_b.contains("nothing"),
        "{list_b}"
    );
    let list_a = n.ok(&n.a, &["peer", "list"]);
    assert!(
        list_a.contains("bob") && list_a.contains("nothing"),
        "{list_a}"
    );
    assert!(list_a.contains("post-quantum"), "{list_a}");
    assert!(list_b.contains("post-quantum"), "{list_b}");

    // The fingerprint B stored for A is the one A shows for itself, and vice versa.
    let a_fp = n.ok(&n.a, &["node", "show"]);
    let a_fp = a_fp
        .lines()
        .find(|l| l.starts_with("Fingerprint:"))
        .unwrap();
    let a_fp = a_fp.trim_start_matches("Fingerprint:").trim();
    assert!(list_b.contains(a_fp), "{list_b} vs {a_fp}");
    let b_fp = n.ok(&b, &["node", "show"]);
    let b_fp = b_fp
        .lines()
        .find(|l| l.starts_with("Fingerprint:"))
        .unwrap();
    let b_fp = b_fp.trim_start_matches("Fingerprint:").trim();
    assert!(list_a.contains(b_fp), "{list_a} vs {b_fp}");

    n.allow("bob", "album");
    assert!(n.ok(&n.a, &["peer", "list"]).contains("may read: album"));
    n.ok(&n.a, &["peer", "deny", "bob", "album"]);
    assert!(n.ok(&n.a, &["peer", "list"]).contains("nothing"));
    n.fails(&n.a, &["peer", "allow", "bob", "no-such-project"]);
    n.fails(&n.a, &["peer", "allow", "nobody", "album"]);
}

#[test]
fn a_code_works_once_and_a_wrong_code_pairs_nothing() {
    let n = nodes();
    let (b, c) = (n.node("b"), n.node("c"));
    let code = n.invite();
    let out = n.fails(
        &c,
        &["peer", "add", &n.url, "--code", "0123456789abcdef0123"],
    );
    assert!(out.contains("wrong, already used, or expired"), "{out}");
    assert!(n.ok(&c, &["peer", "list"]).contains("No peers"));

    n.ok(&b, &["peer", "add", &n.url, "--code", &code, "--as", "bob"]);
    let out = n.fails(
        &c,
        &["peer", "add", &n.url, "--code", &code, "--as", "carol"],
    );
    assert!(out.contains("wrong, already used, or expired"), "{out}");
    assert!(!n.ok(&n.a, &["peer", "list"]).contains("carol"));
}

#[test]
fn unreachable_nodes_and_clashing_names_are_clear_errors() {
    let n = nodes();
    let b = n.node("b");
    let code = n.invite();
    let out = n.fails(&b, &["peer", "add", "http://127.0.0.1:1", "--code", &code]);
    assert!(out.contains("cannot reach"), "{out}");
    // The failed attempt did not spend the code.
    n.ok(&b, &["peer", "add", &n.url, "--code", &code, "--as", "bob"]);
    // A second node asking for the same name is told so, and keeps its code.
    let c = n.node("c");
    let code2 = n.invite();
    let out = n.fails(
        &c,
        &["peer", "add", &n.url, "--code", &code2, "--as", "bob"],
    );
    assert!(out.contains("already exists"), "{out}");
    n.ok(
        &c,
        &["peer", "add", &n.url, "--code", &code2, "--as", "carol"],
    );
}

#[test]
fn a_node_reset_at_the_same_address_is_named_as_a_new_key_and_its_code_is_not_spent() {
    // A re-initialised peer once answered every call with "peer signature not accepted", and
    // pairing again with "already exists: peer", leaving the new node paired on one side only.
    let mut n = nodes();
    let b = n.node("b");
    let code = n.invite();
    n.ok(
        &b,
        &[
            "peer", "add", &n.url, "--code", &code, "--as", "bob", "--name", "mini",
        ],
    );
    let port = n.server.port;
    let fresh = n.tmp.path().join("fresh");
    init_store(&n.client_dir, &fresh);
    n.server.stop();
    n.server = serve_at(&fresh, port);
    n.a = fresh;

    for args in [&["peer", "pull", "mini"][..], &["peer", "check", "mini"]] {
        let out = n.fails(&b, args);
        assert!(
            out.contains("different key") && out.contains("peer remove mini"),
            "{args:?}: {out}"
        );
    }
    let code = n.invite();
    let out = n.fails(&b, &["peer", "add", &n.url, "--code", &code, "--as", "bob"]);
    assert!(
        out.contains("different key") && out.contains("peer remove mini"),
        "{out}"
    );
    // Refused before the code was spent: the new node holds no half of a pairing.
    assert!(n.ok(&n.a, &["peer", "list"]).contains("No peers"));
    n.ok(&b, &["peer", "remove", "mini"]);
    let out = n.ok(
        &b,
        &[
            "peer", "add", &n.url, "--code", &code, "--as", "bob", "--name", "mini",
        ],
    );
    assert!(out.contains("Paired with"), "{out}");
}

#[test]
fn removing_a_peer_unpairs_it() {
    let n = nodes();
    let b = n.node("b");
    let code = n.invite();
    n.ok(&b, &["peer", "add", &n.url, "--code", &code, "--as", "bob"]);
    n.ok(&n.a, &["peer", "remove", "bob"]);
    assert!(n.ok(&n.a, &["peer", "list"]).contains("No peers"));
    n.fails(&n.a, &["peer", "remove", "bob"]);
}

#[test]
fn unpairing_tells_the_other_node_which_removes_its_side_too() {
    let n = nodes();
    let b = n.node("b");
    let code = n.invite();
    n.ok(
        &b,
        &[
            "peer", "add", &n.url, "--code", &code, "--as", "bob", "--name", "alice",
        ],
    );
    assert!(n.ok(&n.a, &["peer", "list"]).contains("bob"));
    let out = n.ok(&b, &["peer", "remove", "alice"]);
    assert!(out.contains("removed its side too"), "{out}");
    assert!(n.ok(&n.a, &["peer", "list"]).contains("No peers"));
}

#[test]
fn the_node_key_is_stable_and_private() {
    let n = nodes();
    let first = n.ok(&n.a, &["node", "show"]);
    let second = n.ok(&n.a, &["node", "show"]);
    assert_eq!(
        first
            .lines()
            .filter(|l| l.starts_with("Public key:"))
            .collect::<Vec<_>>(),
        second
            .lines()
            .filter(|l| l.starts_with("Public key:"))
            .collect::<Vec<_>>()
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(n.a.join("node.key"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}

// ---- pulling over real HTTP ----

use std::fs;

fn write(dir: &Path, rel: &str, data: &[u8]) {
    let p = dir.join(rel);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, data).unwrap();
}

fn noise(len: usize, seed: u64) -> Vec<u8> {
    let mut x = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    (0..len)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 24).to_le_bytes()[0]
        })
        .collect()
}

fn chunk_files(store: &Path) -> Vec<PathBuf> {
    let mut v = Vec::new();
    for shard in fs::read_dir(store.join("objects")).unwrap() {
        for f in fs::read_dir(shard.unwrap().path()).unwrap() {
            v.push(f.unwrap().path());
        }
    }
    v
}

/// A serves `album` (one version), B is paired with it as "alice" and allowed to read it.
fn paired_with_album() -> (Nodes, PathBuf, PathBuf) {
    let n = nodes();
    let b = n.node("b");
    let src = n.tmp.path().join("src");
    write(&src, "song.wav", &noise(2_500_000, 1));
    write(&src, "notes.txt", b"v1");
    n.ok(&n.a, &["project", "create", "album"]);
    n.ok(
        &n.a,
        &[
            "snapshot",
            "album",
            "--dir",
            src.to_str().unwrap(),
            "-m",
            "first",
        ],
    );
    let code = n.invite();
    n.ok(
        &b,
        &[
            "peer", "add", &n.url, "--code", &code, "--as", "bob", "--name", "alice",
        ],
    );
    n.allow("bob", "album");
    (n, b, src)
}

#[test]
fn pulling_clones_then_fetches_only_changes_and_the_result_checks_out() {
    let (n, b, src) = paired_with_album();
    let out = n.ok(&b, &["peer", "pull", "alice"]);
    assert!(
        out.contains("album (new here)") && out.contains("main@alice"),
        "{out}"
    );

    // The mirror line checks out to exactly what A holds; B's own main is still empty.
    let co = n.tmp.path().join("co1");
    n.ok(
        &b,
        &[
            "checkout",
            "album",
            "main@alice",
            "--to",
            co.to_str().unwrap(),
        ],
    );
    assert_eq!(tree(&co), tree(&src));
    let log = n.ok(&b, &["log", "album"]);
    assert!(
        !log.contains("snapshot "),
        "local main has no versions: {log}"
    );
    n.ok(&b, &["verify"]);

    // Nothing new: nothing fetched.
    let out = n.ok(&b, &["peer", "pull", "alice"]);
    assert!(out.contains("0 new version(s), 0 chunk(s)"), "{out}");

    // A changes one small file: B fetches a version and a few chunks, not the song again.
    write(&src, "notes.txt", b"v2 with more words");
    n.ok(
        &n.a,
        &[
            "snapshot",
            "album",
            "--dir",
            src.to_str().unwrap(),
            "-m",
            "second",
        ],
    );
    let out = n.ok(&b, &["peer", "pull", "alice"]);
    assert!(out.contains("1 new version(s), 1 chunk(s)"), "{out}");
    let co2 = n.tmp.path().join("co2");
    n.ok(
        &b,
        &[
            "checkout",
            "album",
            "main@alice",
            "--to",
            co2.to_str().unwrap(),
        ],
    );
    assert_eq!(tree(&co2), tree(&src));
    n.ok(&b, &["verify"]);
}

#[test]
fn only_allowed_projects_are_pulled() {
    let (n, b, _src) = paired_with_album();
    let other = n.tmp.path().join("other");
    write(&other, "secret.txt", b"private");
    n.ok(&n.a, &["project", "create", "private"]);
    n.ok(
        &n.a,
        &[
            "snapshot",
            "private",
            "--dir",
            other.to_str().unwrap(),
            "-m",
            "x",
        ],
    );
    n.ok(&b, &["peer", "pull", "alice"]);
    assert!(n.fails(&b, &["log", "private"]).contains("not found"));
    let out = n.fails(&b, &["peer", "pull", "alice", "private"]);
    assert!(out.contains("does not share"), "{out}");
    // Withdrawing the grant stops further pulls.
    n.ok(&n.a, &["peer", "deny", "bob", "album"]);
    let out = n.fails(&b, &["peer", "pull", "alice"]);
    assert!(out.contains("shares no projects"), "{out}");
}

#[test]
fn damaged_or_missing_objects_on_the_other_side_pull_nothing_and_a_retry_finishes() {
    let (n, b, _src) = paired_with_album();
    // Damage the biggest chunk on A, as bit rot would.
    let mut files = chunk_files(&n.a);
    files.sort_by_key(|p| fs::metadata(p).unwrap().len());
    let big = files.last().unwrap().clone();
    let good = fs::read(&big).unwrap();
    let mut bad = good.clone();
    bad[0] ^= 0xff;
    fs::write(&big, &bad).unwrap();
    let out = n.fails(&b, &["peer", "pull", "alice"]);
    assert!(out.contains("wrong contents"), "{out}");
    // B recorded nothing: no project appeared.
    let out = n.fails(&b, &["log", "album"]);
    assert!(out.contains("not found"), "{out}");

    // Missing entirely (the drive lost it) is also a clean failure.
    fs::remove_file(&big).unwrap();
    n.fails(&b, &["peer", "pull", "alice"]);
    assert!(n.fails(&b, &["log", "album"]).contains("not found"));

    // Put the chunk back; the next pull completes.
    fs::write(&big, &good).unwrap();
    n.ok(&b, &["peer", "pull", "alice"]);
    n.ok(&b, &["verify"]);
}

// ---- reconciliation ----

#[test]
fn sync_reports_where_you_stand_and_only_moves_lines_when_asked() {
    let (n, b, src) = paired_with_album();
    let versions = |n: &Nodes, b: &Path| {
        n.ok(b, &["log", "album"])
            .lines()
            .filter(|l| l.starts_with("snapshot "))
            .count()
    };

    // First sync: Alice is ahead of Bob's empty main. Reported, not moved.
    let out = n.ok(&b, &["peer", "sync", "alice"]);
    assert!(out.contains("main@alice is ahead"), "{out}");
    assert_eq!(versions(&n, &b), 0);

    // --ff moves it, losslessly; afterwards they match.
    let out = n.ok(&b, &["peer", "sync", "alice", "--ff"]);
    assert!(out.contains("moved forward"), "{out}");
    assert_eq!(versions(&n, &b), 1);
    assert!(n
        .ok(&b, &["peer", "status", "alice"])
        .contains("same as main@alice"));

    // Both sides add a version: diverged. Nothing is moved, even with --ff.
    write(&src, "notes.txt", b"alice's take");
    n.ok(
        &n.a,
        &[
            "snapshot",
            "album",
            "--dir",
            src.to_str().unwrap(),
            "-m",
            "hers",
        ],
    );
    let mine = n.tmp.path().join("mine");
    write(&mine, "other.txt", b"bob's take");
    n.ok(
        &b,
        &[
            "snapshot",
            "album",
            "--dir",
            mine.to_str().unwrap(),
            "-m",
            "his",
        ],
    );
    let out = n.ok(&b, &["peer", "sync", "alice", "--ff"]);
    assert!(out.contains("diverged from main@alice"), "{out}");
    assert_eq!(versions(&n, &b), 2, "Bob's line is exactly as he left it");
    let co = n.tmp.path().join("bobmain");
    n.ok(
        &b,
        &["checkout", "album", "main", "--to", co.to_str().unwrap()],
    );
    assert_eq!(tree(&co), tree(&mine));

    // Alice's lines Bob doesn't have are offered, not created.
    n.ok(
        &n.a,
        &["fork", "album", "--from", "main", "--line", "ideas"],
    );
    let out = n.ok(&b, &["peer", "sync", "alice", "--ff"]);
    assert!(out.contains("no line named \"ideas\" here yet"), "{out}");
    n.ok(
        &b,
        &["fork", "album", "--from", "ideas@alice", "--line", "ideas"],
    );
    assert!(n
        .ok(&b, &["peer", "status"])
        .contains("ideas: same as ideas@alice"));
}

#[test]
fn the_web_ui_data_and_sync_now_work_between_two_serving_nodes() {
    let (n, b, src) = paired_with_album();
    // Bob runs a server too, with its own sign-in.
    let b_server = serve(&b);
    let b_client = n.tmp.path().join("bclient");
    let out = run(
        &[
            "login",
            &format!("http://127.0.0.1:{}", b_server.port),
            "--user",
            "admin",
            "--password-stdin",
            "--device",
            "ci",
        ],
        &b_client,
        Some(&format!("{PASSWORD}\n")),
    );
    assert!(out.status.success(), "{}", text(&out));
    let token = stored_token(&b_client);
    let port = b_server.port;

    // Before any pull there is nothing to sync with.
    let (code, body) = raw(port, "GET", "/api/projects/album", Some(&token));
    assert_eq!(code, 404, "{body}");

    n.ok(&b, &["peer", "pull", "alice"]);
    let (code, body) = raw(port, "GET", "/api/projects/album", Some(&token));
    assert_eq!(code, 200, "{body}");
    assert!(
        body.contains("\"state\":\"fast_forward\"") && body.contains("\"peer\":\"alice\""),
        "{body}"
    );
    let (_, body) = raw(port, "GET", "/api/projects/album/peer-sync", Some(&token));
    assert!(body.contains("\"available\":true"), "{body}");

    // The admin who pulled can see the copy but starts as a viewer (alice did not list them);
    // pressing "sync now" needs more, which Bob's project admins give.
    let (code, body) = raw(port, "POST", "/api/projects/album/peer-sync", Some(&token));
    assert_eq!(code, 403, "{body}");
    n.ok(
        &b,
        &["project", "share", "album", "admin", "--access", "owner"],
    );

    // Alice makes a new version; one click on Bob's server fetches it.
    write(&src, "notes.txt", b"v2 from alice");
    n.ok(
        &n.a,
        &[
            "snapshot",
            "album",
            "--dir",
            src.to_str().unwrap(),
            "-m",
            "second",
        ],
    );
    let (code, body) = raw(port, "POST", "/api/projects/album/peer-sync", Some(&token));
    assert_eq!(code, 202, "{body}");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        let (_, body) = raw(port, "GET", "/api/projects/album/peer-sync", Some(&token));
        if body.contains("\"running\":false") && body.contains("\"finished_at\":1") {
            assert!(body.contains("\"error\":null"), "{body}");
            assert!(body.contains("\"note\":null"), "{body}");
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "sync did not finish: {body}"
        );
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    let co = n.tmp.path().join("co");
    n.ok(
        &b,
        &[
            "checkout",
            "album",
            "main@alice",
            "--to",
            co.to_str().unwrap(),
        ],
    );
    assert_eq!(tree(&co), tree(&src));
}

/// Signs in to the node serving on `port` with a client directory of its own: its token.
fn sign_in(n: &Nodes, port: u16, name: &str) -> String {
    let client = n.tmp.path().join(name);
    let out = run(
        &[
            "login",
            &format!("http://127.0.0.1:{port}"),
            "--user",
            "admin",
            "--password-stdin",
            "--device",
            "ci",
        ],
        &client,
        Some(&format!("{PASSWORD}\n")),
    );
    assert!(out.status.success(), "{}", text(&out));
    stored_token(&client)
}

/// Raw bytes, which [`http`] (JSON only) can't send.
fn put_bytes(port: u16, path: &str, token: &str, body: &[u8]) -> u16 {
    use std::io::{Read, Write};
    let mut s = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
    let head = format!(
        "PUT {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\nAuthorization: Bearer {token}\r\nContent-Type: image/png\r\nContent-Length: {}\r\n\r\n",
        body.len()
    );
    s.write_all(head.as_bytes()).unwrap();
    s.write_all(body).unwrap();
    let mut reply = String::new();
    s.read_to_string(&mut reply).unwrap();
    reply.split_whitespace().nth(1).unwrap().parse().unwrap()
}

/// The album's generated-plate seed and its cover as the node serving on `port` shows them.
fn album_picture(port: u16, token: &str) -> (serde_json::Value, String) {
    let (code, body) = raw(port, "GET", "/api/projects", Some(token));
    assert_eq!(code, 200, "{body}");
    let list: serde_json::Value = serde_json::from_str(&body).unwrap();
    let album = list
        .as_array()
        .or_else(|| list["projects"].as_array())
        .unwrap()
        .iter()
        .find(|p| p["name"] == "album")
        .unwrap_or_else(|| panic!("no album in {body}"))
        .clone();
    let (code, cover) = raw(port, "GET", "/api/projects/album/cover", Some(token));
    assert_eq!(code, 200, "{cover}");
    (album["plate"].clone(), cover)
}

#[test]
fn a_pull_carries_the_projects_picture_between_two_real_nodes() {
    let (n, b, _) = paired_with_album();
    let a_port: u16 = n.url.rsplit(':').next().unwrap().parse().unwrap();
    let a_token = sign_in(&n, a_port, "aclient");
    n.ok(&b, &["peer", "pull", "alice"]);
    for _ in 0..2 {
        let (code, body) = raw(a_port, "POST", "/api/projects/album/plate", Some(&a_token));
        assert_eq!(code, 200, "{body}");
    }
    let png: Vec<u8> = (0..TINY_PNG.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&TINY_PNG[i..i + 2], 16).unwrap())
        .collect();
    assert_eq!(
        put_bytes(a_port, "/api/projects/album/cover", &a_token, &png),
        200
    );

    let out = n.ok(&b, &["peer", "check", "alice"]);
    assert!(
        out.contains("0 new version(s)") && out.contains("newer picture"),
        "{out}"
    );
    let out = n.ok(&b, &["peer", "check", "alice", "--json"]);
    assert!(out.contains("\"picture_differs\":true"), "{out}");

    let out = n.ok(&b, &["peer", "pull", "alice"]);
    assert!(out.contains("picture was replaced by alice's"), "{out}");
    let out = n.ok(&b, &["peer", "check", "alice"]);
    assert!(!out.contains("newer picture"), "{out}");

    let b_server = serve(&b);
    let b_token = sign_in(&n, b_server.port, "bclient");
    let on_a = album_picture(a_port, &a_token);
    let on_b = album_picture(b_server.port, &b_token);
    assert!(on_a.0.is_u64() && !on_a.1.is_empty());
    assert_eq!(on_b, on_a);

    let out = n.ok(&b, &["peer", "pull", "alice", "--json"]);
    assert!(out.contains("\"picture\":\"same\""), "{out}");
}

/// A 4x4 grey PNG.
const TINY_PNG: &str = "89504e470d0a1a0a0000000d49484452000000040000000408000000008c9ac1a20000001a49444154789c6360b0a9d8c22012d07382412365c11d10ef03003e940781875af1080000000049454e44ae426082";

// ---- signed snapshots ----

#[test]
fn versions_are_signed_and_pulled_signatures_name_the_peer() {
    let (n, b, _src) = paired_with_album();
    let log_a = n.ok(&n.a, &["log", "album"]);
    assert!(log_a.contains("signed   by this node"), "{log_a}");

    n.ok(&b, &["peer", "pull", "alice"]);
    let log_b = n.ok(&b, &["log", "album", "--line", "main@alice"]);
    assert!(log_b.contains("signed   by peer alice"), "{log_b}");
    // Bob's own new work is signed by Bob.
    let mine = n.tmp.path().join("mine");
    write(&mine, "x.txt", b"x");
    n.ok(
        &b,
        &[
            "snapshot",
            "album",
            "--dir",
            mine.to_str().unwrap(),
            "-m",
            "mine",
        ],
    );
    assert!(n
        .ok(&b, &["log", "album"])
        .contains("signed   by this node"));
    n.ok(&b, &["verify"]);

    // A stored signature that no longer verifies is reported by verify.
    let db = rusqlite::Connection::open(b.join("meta.db")).unwrap();
    db.execute("UPDATE snapshot_sigs SET sig = ?1", [&"00".repeat(64)])
        .unwrap();
    drop(db);
    let out = n.fails(&b, &["verify"]);
    assert!(
        out.contains("signature") && out.contains("does not verify"),
        "{out}"
    );
    // Without a valid signature the version reads as unsigned, not trusted.
    assert!(n
        .ok(&b, &["log", "album", "--line", "main@alice"])
        .contains("signed   no"));
}

#[test]
fn a_pull_from_an_unpaired_signer_is_flagged_not_refused() {
    let (n, b, _src) = paired_with_album();
    // Bob unpairs Alice, as if the version had reached him through some third node: the
    // signature is still there, but its key is now one he has not paired with.
    n.ok(&b, &["peer", "pull", "alice"]);
    n.ok(&b, &["peer", "remove", "alice"]);
    let log = n.ok(&b, &["log", "album", "--line", "main@alice"]);
    assert!(log.contains("by a key you have not paired with"), "{log}");
}

// ---- end to end with a realistic folder, and gc safety ----

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one scenario over a costly paired-node setup"
)]
fn a_realistic_session_folder_survives_the_trip_byte_for_byte() {
    let n = nodes();
    let b = n.node("b");
    let src = n.tmp.path().join("session");
    // Several chunks' worth of audio, nested folders, an empty file, a non-ASCII name, a script.
    write(&src, "Session.als", &noise(40_000, 1));
    write(&src, "Samples/Kick.wav", &noise(900_000, 2));
    write(&src, "Samples/Pads/Pad long.wav", &noise(9_000_000, 3));
    write(&src, "Bounces/mix \u{e9}t\u{e9}.wav", &noise(5_000_000, 4));
    write(&src, "empty.txt", b"");
    write(&src, "export.sh", b"#!/bin/sh\necho hi\n");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(src.join("export.sh"), fs::Permissions::from_mode(0o755)).unwrap();
    }
    n.ok(&n.a, &["project", "create", "song"]);
    n.ok(
        &n.a,
        &[
            "snapshot",
            "song",
            "--dir",
            src.to_str().unwrap(),
            "-m",
            "v1",
        ],
    );
    let code = n.invite();
    n.ok(
        &b,
        &[
            "peer", "add", &n.url, "--code", &code, "--as", "bob", "--name", "alice",
        ],
    );
    n.allow("bob", "song");

    let out = n.ok(&b, &["peer", "pull", "alice"]);
    assert!(out.contains("1 new version(s)"), "{out}");
    let co = n.tmp.path().join("co");
    n.ok(
        &b,
        &[
            "checkout",
            "song",
            "main@alice",
            "--to",
            co.to_str().unwrap(),
        ],
    );
    assert_eq!(tree(&co), tree(&src));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(co.join("export.sh"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o111, 0o111, "executable bit survives");
    }
    n.ok(&b, &["verify"]);
    assert!(n
        .ok(&b, &["log", "song", "--line", "main@alice"])
        .contains("signed   by peer alice"));

    // Re-recording a small change in the big file moves only the chunks around the change.
    let mut pad = fs::read(src.join("Samples/Pads/Pad long.wav")).unwrap();
    for byte in pad.iter_mut().skip(4_000_000).take(64) {
        *byte ^= 0xff;
    }
    fs::write(src.join("Samples/Pads/Pad long.wav"), &pad).unwrap();
    n.ok(
        &n.a,
        &[
            "snapshot",
            "song",
            "--dir",
            src.to_str().unwrap(),
            "-m",
            "v2",
        ],
    );
    let out = n.ok(&b, &["peer", "pull", "alice"]);
    let chunks: usize = out
        .split(" chunk(s)")
        .next()
        .and_then(|s| s.rsplit(", ").next())
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(usize::MAX);
    assert!(
        chunks <= 3,
        "a 64-byte edit should cost a few chunks, got {chunks}: {out}"
    );
    let co2 = n.tmp.path().join("co2");
    n.ok(
        &b,
        &[
            "checkout",
            "song",
            "main@alice",
            "--to",
            co2.to_str().unwrap(),
        ],
    );
    assert_eq!(tree(&co2), tree(&src));
    n.ok(&b, &["verify"]);
}

#[test]
fn gc_keeps_everything_that_was_pulled_even_after_unpairing() {
    let (n, b, src) = paired_with_album();
    n.ok(&b, &["peer", "pull", "alice"]);
    n.ok(&b, &["peer", "remove", "alice"]);
    // Zero grace: anything unreachable would be removed right now.
    let out = n.ok(&b, &["gc", "--delete", "--grace-secs", "0"]);
    assert!(out.contains("; 0 unreachable ("), "{out}");
    let co = n.tmp.path().join("co");
    n.ok(
        &b,
        &[
            "checkout",
            "album",
            "main@alice",
            "--to",
            co.to_str().unwrap(),
        ],
    );
    assert_eq!(tree(&co), tree(&src));
    n.ok(&b, &["verify"]);
}

#[test]
fn gc_clears_the_leftovers_of_a_failed_pull_and_only_those() {
    let (n, b, src) = paired_with_album();
    // Bob already has an unrelated project with its own data.
    let mine = n.tmp.path().join("mine");
    write(&mine, "own.wav", &noise(700_000, 9));
    n.ok(&b, &["project", "create", "own"]);
    n.ok(
        &b,
        &[
            "snapshot",
            "own",
            "--dir",
            mine.to_str().unwrap(),
            "-m",
            "mine",
        ],
    );

    // A pull that fails part-way leaves verified objects behind but no database rows.
    let mut files = chunk_files(&n.a);
    files.sort_by_key(|p| fs::metadata(p).unwrap().len());
    let big = files.last().unwrap().clone();
    let good = fs::read(&big).unwrap();
    fs::remove_file(&big).unwrap();
    n.fails(&b, &["peer", "pull", "alice"]);
    let leftovers = chunk_files(&b).len();

    let out = n.ok(&b, &["gc", "--delete", "--grace-secs", "0"]);
    assert!(
        !out.contains("; 0 unreachable ("),
        "leftovers are garbage: {out}"
    );
    assert!(chunk_files(&b).len() < leftovers);
    // Bob's own data is untouched, and the pull completes once the peer is whole again.
    let co = n.tmp.path().join("own-co");
    n.ok(
        &b,
        &["checkout", "own", "main", "--to", co.to_str().unwrap()],
    );
    assert_eq!(tree(&co), tree(&mine));
    fs::write(&big, &good).unwrap();
    n.ok(&b, &["peer", "pull", "alice"]);
    let co2 = n.tmp.path().join("co2");
    n.ok(
        &b,
        &[
            "checkout",
            "album",
            "main@alice",
            "--to",
            co2.to_str().unwrap(),
        ],
    );
    assert_eq!(tree(&co2), tree(&src));
    n.ok(&b, &["verify"]);
}

// ---- pushing over real HTTP ----

/// B has cloned A's `album` and then made a line `feature` with new work of its own, in `work`.
fn bob_with_feature() -> (Nodes, PathBuf, PathBuf) {
    let (n, b, src) = paired_with_album();
    n.ok(&b, &["peer", "pull", "alice"]);
    n.ok(
        &b,
        &["fork", "album", "--from", "main@alice", "--line", "feature"],
    );
    let work = n.tmp.path().join("work");
    for (p, d) in tree(&src) {
        write(&work, &p, &d);
    }
    write(&work, "extra.wav", &noise(1_500_000, 7));
    write(&work, "notes.txt", b"bob's version");
    n.ok(
        &b,
        &[
            "snapshot",
            "album",
            "--dir",
            work.to_str().unwrap(),
            "--line",
            "feature",
            "-m",
            "bob's feature",
        ],
    );
    (n, b, work)
}

#[test]
fn pushing_needs_a_grant_and_lands_as_a_mirror_without_moving_the_hosts_lines() {
    let (n, b, work) = bob_with_feature();
    let main_before = n.ok(&n.a, &["log", "album"]);

    // No grant yet: the host's project looks like it doesn't exist for pushes.
    let err = n.fails(&b, &["peer", "push", "alice", "album", "--line", "feature"]);
    assert!(err.contains("does not accept pushes"), "{err}");

    n.ok(&n.a, &["peer", "allow-push", "bob", "album"]);
    // A dry run says what would go and sends nothing.
    let dry = n.ok(
        &b,
        &[
            "peer",
            "push",
            "alice",
            "album",
            "--line",
            "feature",
            "--dry-run",
        ],
    );
    assert!(dry.contains("Would send 1 version(s)"), "{dry}");
    n.fails(&n.a, &["log", "album", "--line", "feature@bob"]);

    let out = n.ok(&b, &["peer", "push", "alice", "album", "--line", "feature"]);
    assert!(out.contains("feature@bob"), "{out}");

    // The host can read exactly what Bob pushed, byte for byte, and verify is clean.
    let co = n.tmp.path().join("co-host");
    n.ok(
        &n.a,
        &[
            "checkout",
            "album",
            "feature@bob",
            "--to",
            co.to_str().unwrap(),
        ],
    );
    assert_eq!(tree(&co), tree(&work));
    n.ok(&n.a, &["verify"]);
    // The host's own main did not move.
    assert_eq!(n.ok(&n.a, &["log", "album"]), main_before);
    // And it sees the push as a copy it may merge.
    let status = n.ok(&n.a, &["peer", "status", "bob"]);
    assert!(status.contains("feature"), "{status}");

    // Pushing again sends nothing.
    let again = n.ok(&b, &["peer", "push", "alice", "album", "--line", "feature"]);
    assert!(again.contains("Pushed 0 version(s), 0 piece(s)"), "{again}");

    // Taking the grant away stops further pushes.
    n.ok(&n.a, &["peer", "deny-push", "bob", "album"]);
    let err = n.fails(&b, &["peer", "push", "alice", "album", "--line", "feature"]);
    assert!(err.contains("does not accept pushes"), "{err}");
}

#[test]
fn a_push_larger_than_the_hosts_storage_limit_is_refused_and_sends_nothing() {
    let (n, b, _work) = bob_with_feature();
    n.ok(&n.a, &["peer", "allow-push", "bob", "album"]);
    // A already holds more than 1 MB, so there is no room left under this limit.
    n.ok(&n.a, &["storage", "--limit", "1MB"]);
    let before = chunk_files(&n.a).len();
    let err = n.fails(&b, &["peer", "push", "alice", "album", "--line", "feature"]);
    assert!(err.contains("not enough room"), "{err}");
    assert_eq!(chunk_files(&n.a).len(), before, "nothing was stored");
    n.fails(&n.a, &["log", "album", "--line", "feature@bob"]);
}

#[test]
fn check_shows_what_is_new_without_downloading_and_fetch_respects_the_limit() {
    let (n, b, src) = paired_with_album();
    let stored = |p: &Path| -> u64 {
        chunk_files(p)
            .iter()
            .map(|f| fs::metadata(f).unwrap().len())
            .sum()
    };
    let before = chunk_files(&b).len();
    let out = n.ok(&b, &["peer", "check", "alice"]);
    assert!(out.contains("album (new here): 1 new version(s)"), "{out}");
    assert_eq!(chunk_files(&b).len(), before, "check downloads nothing");
    let json = n.ok(&b, &["peer", "check", "alice", "--json"]);
    let v: serde_json::Value = serde_json::from_str(json.trim()).unwrap();
    assert_eq!(v["projects"][0]["snapshots"], 1);

    // A fetch that cannot fit under this node's own limit stops before downloading.
    n.ok(&b, &["storage", "--limit", "1MB"]);
    let err = n.fails(&b, &["peer", "pull", "alice"]);
    assert!(err.contains("not enough room"), "{err}");
    // At most the tiny version and file-list objects were kept (gc can drop them); no file data.
    assert!(stored(&b) < 10_000, "{} bytes stored", stored(&b));
    n.fails(&b, &["log", "album"]);
    n.ok(&b, &["storage", "--limit", "none"]);
    n.ok(&b, &["peer", "pull", "alice"]);
    let co = n.tmp.path().join("co");
    n.ok(
        &b,
        &[
            "checkout",
            "album",
            "main@alice",
            "--to",
            co.to_str().unwrap(),
        ],
    );
    assert_eq!(tree(&co), tree(&src));
}

#[test]
fn giving_your_address_when_linking_lets_the_other_side_reach_you() {
    let n = nodes();
    let b = n.node("b");
    // B links to A and says where A can find B.
    let code = n.invite();
    n.ok(
        &b,
        &[
            "peer",
            "add",
            &n.url,
            "--code",
            &code,
            "--as",
            "bob",
            "--name",
            "alice",
            "--my-url",
            "http://100.64.0.77:9000",
        ],
    );
    let list = n.ok(&n.a, &["peer", "list"]);
    assert!(
        list.contains("bob") && list.contains("http://100.64.0.77:9000"),
        "{list}"
    );
    // Without it the host has no address for the joiner.
    let code = n.invite();
    let c = n.node("c");
    n.ok(
        &c,
        &[
            "peer", "add", &n.url, "--code", &code, "--as", "carol", "--name", "alice",
        ],
    );
    assert!(n.ok(&n.a, &["peer", "list"]).contains("(no address)"));
    // A bad address is refused by the host and nothing is paired.
    let code = n.invite();
    let d = n.node("d");
    let err = n.fails(
        &d,
        &[
            "peer", "add", &n.url, "--code", &code, "--as", "dave", "--name", "alice", "--my-url",
            "nonsense",
        ],
    );
    assert!(
        err.contains("not valid") || err.contains("address"),
        "{err}"
    );
    assert!(!n.ok(&n.a, &["peer", "list"]).contains("dave"));
}

#[test]
fn cloning_is_off_between_two_people_until_the_node_admin_turns_it_on() {
    let n = nodes();
    let b = n.node("b");
    n.ok(&n.a, &["project", "create", "album"]);
    let code = n.invite();
    n.ok(&b, &["peer", "add", &n.url, "--code", &code, "--as", "bob"]);

    let why = n.fails(&n.a, &["peer", "allow", "bob", "album"]);
    assert!(why.contains("cloning is off"), "{why}");
    let on = n.ok(&n.a, &["peer", "cloning", "bob", "on"]);
    assert!(on.contains("is on"), "{on}");
    n.ok(&n.a, &["peer", "allow", "bob", "album"]);
    // Off again: what was allowed stays allowed, new grants are refused, and `default` is off.
    n.ok(&n.a, &["peer", "cloning", "bob", "off"]);
    assert!(n.ok(&n.a, &["peer", "list"]).contains("album"));
    n.fails(&n.a, &["peer", "allow", "bob", "album"]);
    let d = n.ok(&n.a, &["peer", "cloning", "bob", "default"]);
    assert!(d.contains("is off") && d.contains("default"), "{d}");
    n.fails(&n.a, &["peer", "cloning", "bob", "sideways"]);
}

/// A node with no browser at its own computer has no passkey, so the command line is all it has.
#[test]
fn signing_in_through_a_peer_and_its_address_are_set_without_a_browser() {
    let n = nodes();
    let b = n.node("b");
    let code = n.invite();
    n.ok(&b, &["peer", "add", &n.url, "--code", &code, "--as", "bob"]);
    // Asked of the running server, which must see each change at once.
    let homes = || {
        let r = ureq::get(&format!("{}/api/signin/homes", n.url))
            .call()
            .unwrap();
        r.into_body().read_to_string().unwrap()
    };

    let on = n.ok(&n.a, &["peer", "signin", "bob", "on"]);
    assert!(on.contains("peer address bob"), "{on}");
    assert!(!homes().contains("bob"), "no address to send anyone to");
    n.ok(&n.a, &["peer", "address", "bob", "http://100.64.0.9:8080"]);
    assert!(homes().contains("bob"));
    let list = n.ok(&n.a, &["peer", "list"]);
    assert!(
        list.contains("http://100.64.0.9:8080") && list.contains("may sign"),
        "{list}"
    );

    n.ok(&n.a, &["peer", "signin", "bob", "off"]);
    assert!(!homes().contains("bob"));
    n.ok(&n.a, &["peer", "address", "bob", "--clear"]);
    assert!(n.ok(&n.a, &["peer", "list"]).contains("(no address)"));

    n.fails(&n.a, &["peer", "address", "bob", "nonsense"]);
    n.fails(&n.a, &["peer", "address", "bob"]);
    n.fails(
        &n.a,
        &["peer", "address", "nobody", "http://100.64.0.9:8080"],
    );
    n.fails(&n.a, &["peer", "signin", "nobody", "on"]);
}

#[test]
fn a_pull_tells_the_server_which_new_projects_are_arriving_and_how_far() {
    let (n, b, _src) = paired_with_album();
    let progress = n.tmp.path().join("job.progress");
    let out = std::process::Command::new(BIN)
        .args(["--data-dir", b.to_str().unwrap(), "peer", "pull", "alice"])
        .env("STEMMA_CLIENT_DIR", &n.client_dir)
        .env("STEMMA_PULL_PROGRESS", &progress)
        .env_remove("STEMMA_DATA_DIR")
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", text(&out));
    let left: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&progress).unwrap()).unwrap();
    assert_eq!(left["current"]["name"], "album");
    let (done, total) = (
        left["current"]["done"].as_u64().unwrap(),
        left["current"]["total"].as_u64().unwrap(),
    );
    assert!(total > 2_000_000 && done > 2_000_000, "{left}");
    assert_eq!(left["waiting"], serde_json::json!([]));
}

// ---- two nodes with a synced folder each, and a chain of three ----

/// A laptop (its own client dir) signed in to the node on `port` as that node's admin.
fn laptop(n: &Nodes, name: &str, port: u16) -> PathBuf {
    let dir = n.tmp.path().join(name);
    let out = run(
        &[
            "login",
            &format!("http://127.0.0.1:{port}"),
            "--user",
            "admin",
            "--password-stdin",
            "--device",
            name,
        ],
        &dir,
        Some(&format!("{PASSWORD}\n")),
    );
    assert!(out.status.success(), "{}", text(&out));
    dir
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one round trip over two nodes and two laptops"
)]
fn a_folder_synced_to_one_node_reaches_a_folder_synced_to_another_and_back() {
    let n = nodes();
    let alice = laptop(&n, "alice-laptop", n.server.port);
    let f = n.tmp.path().join("alice-music");
    let fs_ = f.to_str().unwrap();
    write(&f, "song.als", b"v1");
    write(&f, "Samples/kick.wav", &noise(2_000_000, 3));
    write(&f, "old.txt", b"will go");
    client_ok(
        &alice,
        &[
            "link", "album", "--dir", fs_, "--create", "--line", "shared",
        ],
    );
    client_ok(&alice, &["sync", fs_]);

    // Bob's node pairs with Alice's, pulls, and starts its own `shared` from hers.
    let b = n.node("b");
    let code = n.invite();
    n.ok(
        &b,
        &[
            "peer", "add", &n.url, "--code", &code, "--as", "bob", "--name", "alice",
        ],
    );
    n.allow("bob", "album");
    n.ok(&b, &["peer", "pull", "alice"]);
    n.ok(
        &b,
        &[
            "fork",
            "album",
            "--from",
            "shared@alice",
            "--line",
            "shared",
        ],
    );
    // A pulled copy belongs to Alice's people; Bob's admin starts as a viewer and needs editor
    // access to sync a folder up.
    n.ok(
        &b,
        &["project", "share", "album", "admin", "--access", "editor"],
    );

    // Bob's laptop, signed in to his own node, downloads exactly Alice's folder.
    let b_server = serve(&b);
    let bob = laptop(&n, "bob-laptop", b_server.port);
    let g = n.tmp.path().join("bob-music");
    fs::create_dir_all(&g).unwrap();
    let gs = g.to_str().unwrap();
    client_ok(&bob, &["link", "album", "--dir", gs, "--line", "shared"]);
    let out = client_ok(&bob, &["sync", "--down", gs]);
    assert!(out.contains("3 files written"), "{out}");
    assert_eq!(tree(&g), tree(&f));
    assert!(
        client_ok(&bob, &["sync", gs]).contains("Up to date"),
        "no phantom changes after the trip"
    );

    // Bob edits, adds and deletes; his node takes it as a new version of his `shared`.
    let mut kick = noise(2_000_000, 3);
    kick[700_000] ^= 1;
    write(&g, "Samples/kick.wav", &kick);
    write(&g, "Bounces/mix.wav", &noise(300_000, 4));
    fs::remove_file(g.join("old.txt")).unwrap();
    client_ok(&bob, &["sync", gs]);
    // Alice's node knows nothing of it yet, so her folder has nothing to fetch.
    assert!(client_ok(&alice, &["sync", "--down", fs_]).contains("Up to date"));

    // Alice's node pairs the other way round, as `docs/sync.md` says, to pull from Bob's. Each
    // node keeps its one record of the other, whatever names this pairing asks for, so Bob's
    // grant goes to "alice" and Alice pulls from "bob".
    let code = n.invite_on(&b);
    let b_url = format!("http://127.0.0.1:{}", b_server.port);
    let out = n.ok(
        &n.a,
        &[
            "peer",
            "add",
            &b_url,
            "--code",
            &code,
            "--as",
            "alicenode",
            "--name",
            "bobnode",
        ],
    );
    assert!(
        out.contains("Already paired with this node as \"bob\""),
        "{out}"
    );
    let list = n.ok(&b, &["peer", "list"]);
    assert!(
        list.contains("alice ") && !list.contains("alicenode"),
        "one record per node:\n{list}"
    );
    n.ok(&b, &["peer", "cloning", "alice", "on"]);
    n.ok(&b, &["peer", "allow", "alice", "album"]);
    // A's pairing brought Bob's address, so A can now reach him.
    assert!(n.ok(&n.a, &["peer", "list"]).contains(&b_url));
    let out = n.ok(&n.a, &["peer", "sync", "bob", "--ff"]);
    // Bob's later pulls keep the access he gave himself.
    n.ok(&b, &["peer", "pull", "alice"]);
    assert!(client_ok(&bob, &["sync", gs]).contains("Up to date"));
    assert!(out.contains("moved forward"), "{out}");
    let out = client_ok(&alice, &["sync", "--down", fs_]);
    assert!(
        out.contains("2 files written") && out.contains("1 removed"),
        "{out}"
    );
    assert_eq!(tree(&f), tree(&g));
    assert!(client_ok(&alice, &["sync", fs_]).contains("Up to date"));

    // Both change the same file and sync to their own node: diverged. Neither node moves the
    // other's work onto its line, and neither folder is touched.
    write(&f, "song.als", b"alice's take");
    client_ok(&alice, &["sync", fs_]);
    write(&g, "song.als", b"bob's take");
    client_ok(&bob, &["sync", gs]);
    let out = n.ok(&b, &["peer", "sync", "alice", "--ff"]);
    assert!(out.contains("diverged from shared@alice"), "{out}");
    let out = n.ok(&n.a, &["peer", "sync", "bob", "--ff"]);
    assert!(out.contains("diverged from shared@bob"), "{out}");
    assert!(client_ok(&bob, &["sync", "--down", gs]).contains("Up to date"));
    assert!(client_ok(&alice, &["sync", "--down", fs_]).contains("Up to date"));
    assert_eq!(fs::read(g.join("song.als")).unwrap(), b"bob's take");
    assert_eq!(fs::read(f.join("song.als")).unwrap(), b"alice's take");
    n.ok(&n.a, &["verify"]);
    n.ok(&b, &["verify"]);
}

#[test]
fn in_a_chain_of_three_only_the_middle_nodes_own_lines_travel_on() {
    let (n, b, src) = paired_with_album();
    n.ok(&b, &["peer", "sync", "alice", "--ff"]);
    let b_server = serve(&b);
    let b_url = format!("http://127.0.0.1:{}", b_server.port);

    // Carol pairs with Bob only, never with Alice.
    let c = n.node("c");
    let code = n.invite_on(&b);
    n.ok(
        &c,
        &[
            "peer", "add", &b_url, "--code", &code, "--as", "carol", "--name", "bob",
        ],
    );
    n.ok(&b, &["peer", "cloning", "carol", "on"]);
    n.ok(&b, &["peer", "allow", "carol", "album"]);
    let out = n.ok(&c, &["peer", "pull", "bob"]);
    assert!(out.contains("main@bob"), "{out}");

    // Bob's own main arrives with Alice's files byte for byte; his mirror of Alice does not.
    let co = n.tmp.path().join("carol-co1");
    n.ok(
        &c,
        &[
            "checkout",
            "album",
            "main@bob",
            "--to",
            co.to_str().unwrap(),
        ],
    );
    assert_eq!(tree(&co), tree(&src));
    let status = n.ok(&c, &["peer", "status"]);
    assert!(
        !status.contains("@alice"),
        "a mirror was passed on:\n{status}"
    );
    n.fails(&c, &["log", "album", "--line", "main@alice"]);
    n.fails(&c, &["log", "album", "--line", "main@alice@bob"]);
    // Alice signed the version and Carol has never paired with her: flagged, not refused.
    let log = n.ok(&c, &["log", "album", "--line", "main@bob"]);
    assert!(log.contains("by a key you have not paired with"), "{log}");
    n.ok(&c, &["verify"]);

    // Alice adds a version. It reaches Carol only once Bob has taken it onto his own line.
    write(&src, "notes.txt", b"v2 from alice");
    n.ok(
        &n.a,
        &[
            "snapshot",
            "album",
            "--dir",
            src.to_str().unwrap(),
            "-m",
            "second",
        ],
    );
    let out = n.ok(&c, &["peer", "pull", "bob"]);
    assert!(out.contains("0 new version(s)"), "{out}");
    n.ok(&b, &["peer", "pull", "alice"]);
    let out = n.ok(&c, &["peer", "pull", "bob"]);
    assert!(
        out.contains("0 new version(s)"),
        "a pulled mirror is not passed on: {out}"
    );
    n.ok(&b, &["peer", "sync", "alice", "--ff"]);
    let out = n.ok(&c, &["peer", "pull", "bob"]);
    assert!(out.contains("1 new version(s), 1 chunk(s)"), "{out}");
    let co2 = n.tmp.path().join("carol-co2");
    n.ok(
        &c,
        &[
            "checkout",
            "album",
            "main@bob",
            "--to",
            co2.to_str().unwrap(),
        ],
    );
    assert_eq!(tree(&co2), tree(&src));
    n.ok(&c, &["verify"]);
}

/// Two of a person's computers often have the same name, and nobody types `--as`.
#[test]
fn three_nodes_of_the_same_name_pair_without_being_told_other_names() {
    let n = nodes();
    let (b, c) = (n.node("b"), n.node("c"));
    n.ok(&b, &["peer", "add", &n.url, "--code", &n.invite()]);
    let out = n.ok(&c, &["peer", "add", &n.url, "--code", &n.invite()]);
    let me = out
        .lines()
        .find_map(|l| l.split_once("stemma peer allow "))
        .and_then(|(_, rest)| rest.split_whitespace().next())
        .unwrap()
        .to_owned();
    assert!(me.ends_with("-2"), "{out}");
    let list = n.ok(&n.a, &["peer", "list"]);
    assert!(list.contains(&format!("{me} ")), "{me}: {list}");

    // c now knows a by that name too, so b needs another one there.
    let b_server = serve(&b);
    let b_url = format!("http://127.0.0.1:{}", b_server.port);
    let out = n.ok(&c, &["peer", "add", &b_url, "--code", &n.invite_on(&b)]);
    assert!(out.contains("-2\" at"), "{out}");
    assert_eq!(
        n.ok(&c, &["peer", "list"]).matches("last seen").count(),
        2,
        "both are listed"
    );
}

/// A clash here once came after the other node had spent its code and recorded this one: it was
/// paired with nobody, and the code was gone.
#[test]
fn a_name_taken_on_the_joining_side_leaves_no_half_of_a_pairing() {
    let n = nodes();
    let (b, c) = (n.node("b"), n.node("c"));
    n.ok(
        &c,
        &[
            "peer",
            "add",
            &n.url,
            "--code",
            &n.invite(),
            "--name",
            "studio",
        ],
    );
    let b_server = serve(&b);
    let b_url = format!("http://127.0.0.1:{}", b_server.port);
    let code = n.invite_on(&b);
    let add = |name: &str| {
        n.on(
            &c,
            &["peer", "add", &b_url, "--code", &code, "--name", name],
        )
    };
    let refused = add("studio");
    let out = text(&refused);
    assert!(
        !refused.status.success() && out.contains("already exists"),
        "{out}"
    );
    assert!(n.ok(&b, &["peer", "list"]).contains("No peers"));
    let ok = add("studio two");
    assert!(ok.status.success(), "the code still works: {}", text(&ok));
}
