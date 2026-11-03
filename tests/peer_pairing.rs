//! Two real nodes: pair them with a one-time code over HTTP and check what each side recorded.

mod common;
use common::*;
use std::path::{Path, PathBuf};

struct Nodes {
    tmp: tempfile::TempDir,
    client_dir: PathBuf,
    a: PathBuf,
    url: String,
    _server: Server,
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
        _server: server,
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
        let out = self.ok(&self.a, &["peer", "invite"]);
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

    n.ok(&n.a, &["peer", "allow", "bob", "album"]);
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
