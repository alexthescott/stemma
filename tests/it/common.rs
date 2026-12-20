//! Shared harness for the end-to-end client tests: a real `stemma serve` process plus helpers
//! to run the real `stemma` client against it.
#![allow(dead_code)]

use serde_json::Value;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

pub const BIN: &str = env!("CARGO_BIN_EXE_stemma");
pub const PASSWORD: &str = "correct horse battery";

pub struct Server {
    child: Child,
    pub port: u16,
}

impl Server {
    /// Stops it now, freeing its port.
    pub fn stop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub fn run(args: &[&str], client_dir: &Path, stdin: Option<&str>) -> Output {
    run_with(args, client_dir, stdin, &[])
}

/// [`run`] with extra environment variables.
pub fn run_with(
    args: &[&str],
    client_dir: &Path,
    stdin: Option<&str>,
    env: &[(&str, &str)],
) -> Output {
    let mut cmd = Command::new(BIN);
    cmd.envs(env.iter().copied());
    cmd.args(args)
        .env("STEMMA_CLIENT_DIR", client_dir)
        .env("STEMMA_CACHE_DIR", client_dir.join("cache"))
        .env_remove("STEMMA_DATA_DIR")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().unwrap();
    {
        let mut pipe = child.stdin.take().unwrap();
        if let Some(text) = stdin {
            pipe.write_all(text.as_bytes()).unwrap();
        }
    }
    child.wait_with_output().unwrap()
}

/// Runs a client command that must succeed; returns stdout + stderr.
pub fn client_ok(client_dir: &Path, args: &[&str]) -> String {
    let out = run(args, client_dir, None);
    assert!(
        out.status.success(),
        "stemma {args:?} failed:\n{}",
        text(&out)
    );
    text(&out)
}

/// Runs a client command that must fail; returns stdout + stderr.
pub fn client_fails(client_dir: &Path, args: &[&str]) -> String {
    let out = run(args, client_dir, None);
    assert!(
        !out.status.success(),
        "stemma {args:?} should have failed:\n{}",
        text(&out)
    );
    text(&out)
}

pub fn text(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

/// [`http`] with an optional bearer token: `(status, body)`.
pub fn raw(port: u16, method: &str, path: &str, bearer: Option<&str>) -> (u16, String) {
    let auth = bearer.map(|t| format!("Bearer {t}"));
    let mut headers = vec![("Host", "127.0.0.1")];
    if let Some(a) = &auth {
        headers.push(("Authorization", a));
    }
    let r = http(port, method, path, &headers, None);
    (r.status, r.body)
}

pub struct Reply {
    pub status: u16,
    pub body: String,
    pub headers: String,
}

impl Reply {
    pub fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap_or_else(|e| panic!("not json ({e}): {}", self.body))
    }
}

/// A small HTTP/1.1 client, so a test does not depend on the client code it is testing.
pub fn http(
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
        req.push_str("Content-Type: application/json\r\n");
    }
    req.push_str(&format!("Content-Length: {}\r\n", payload.len()));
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

pub fn start() -> (tempfile::TempDir, PathBuf, Server) {
    let tmp = tempfile::tempdir().unwrap();
    let store = tmp.path().join("store");
    let client_dir = tmp.path().join("client");
    let init = run(
        &[
            "--data-dir",
            store.to_str().unwrap(),
            "init",
            "--password-stdin",
        ],
        &client_dir,
        Some(&format!("{PASSWORD}\n")),
    );
    assert!(init.status.success(), "{}", text(&init));

    let server = serve(&store);
    (tmp, client_dir, server)
}

/// Starts `stemma serve` on a free port for an initialized store and waits until it answers.
pub fn serve(store: &Path) -> Server {
    let port = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    serve_at(store, port)
}

/// As `serve`, on a given port (to bring a node back at the address its peers know).
pub fn serve_at(store: &Path, port: u16) -> Server {
    let child = Command::new(BIN)
        .args(["--data-dir", store.to_str().unwrap(), "serve", "--bind"])
        .arg(format!("127.0.0.1:{port}"))
        .env_remove("STEMMA_DATA_DIR")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let server = Server { child, port };
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if let Ok(mut s) = TcpStream::connect(("127.0.0.1", port)) {
            let _ = s.write_all(b"GET /healthz HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n");
            let mut b = String::new();
            let _ = s.read_to_string(&mut b);
            if b.contains("200 OK") {
                break;
            }
        }
        assert!(Instant::now() < deadline, "server did not start");
        std::thread::sleep(Duration::from_millis(100));
    }
    server
}

pub fn stored_token(client_dir: &Path) -> String {
    let file = std::fs::read_to_string(client_dir.join("credentials.toml")).unwrap();
    file.lines()
        .find_map(|l| l.trim().strip_prefix("token = "))
        .map(|t| t.trim_matches('"').to_owned())
        .expect("a token is stored")
}

/// A plain TCP relay in front of a test node that counts the bytes the node sends back. A client
/// that talks to the node through it shows how much it actually downloaded.
pub struct CountingProxy {
    pub port: u16,
    from_node: std::sync::Arc<std::sync::atomic::AtomicU64>,
}

impl CountingProxy {
    pub fn new(upstream: u16) -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};
        use std::sync::Arc;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let from_node = Arc::new(AtomicU64::new(0));
        let counter = Arc::clone(&from_node);
        std::thread::spawn(move || {
            for client in listener.incoming().flatten() {
                let Ok(node) = TcpStream::connect(("127.0.0.1", upstream)) else {
                    continue;
                };
                let (mut c_in, mut n_out) =
                    (client.try_clone().unwrap(), node.try_clone().unwrap());
                std::thread::spawn(move || {
                    let _ = std::io::copy(&mut c_in, &mut n_out);
                    let _ = n_out.shutdown(std::net::Shutdown::Write);
                });
                let counter = Arc::clone(&counter);
                let (mut n_in, mut c_out) = (node, client);
                std::thread::spawn(move || {
                    let mut buf = [0u8; 64 * 1024];
                    loop {
                        match n_in.read(&mut buf) {
                            Ok(0) | Err(_) => break,
                            Ok(n) => {
                                counter.fetch_add(n as u64, Ordering::SeqCst);
                                if c_out.write_all(&buf[..n]).is_err() {
                                    break;
                                }
                            }
                        }
                    }
                    let _ = c_out.shutdown(std::net::Shutdown::Write);
                });
            }
        });
        CountingProxy { port, from_node }
    }

    /// Bytes the node has sent through the relay so far.
    pub fn received(&self) -> u64 {
        self.from_node.load(std::sync::atomic::Ordering::SeqCst)
    }
}

/// Every file under `root`, by `/`-separated relative path.
pub fn tree(root: &Path) -> std::collections::BTreeMap<String, Vec<u8>> {
    fn rec(base: &Path, dir: &Path, out: &mut std::collections::BTreeMap<String, Vec<u8>>) {
        for e in std::fs::read_dir(dir).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                rec(base, &p, out);
            } else {
                let rel = p
                    .strip_prefix(base)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/");
                out.insert(rel, std::fs::read(&p).unwrap());
            }
        }
    }
    let mut out = Default::default();
    rec(root, root, &mut out);
    out
}

/// A number no earlier call in this test process returned.
pub fn unique() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    N.fetch_add(1, Ordering::SeqCst)
}

/// [`tree`] as a sorted list.
pub fn tree_sorted(root: &Path) -> Vec<(String, Vec<u8>)> {
    tree(root).into_iter().collect()
}
