//! Shared harness for the end-to-end client tests: a real `stemma serve` process plus helpers
//! to run the real `stemma` client against it.
#![allow(dead_code)]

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

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub fn run(args: &[&str], client_dir: &Path, stdin: Option<&str>) -> Output {
    let mut cmd = Command::new(BIN);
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

pub fn text(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

/// A minimal HTTP/1.1 request, so the test doesn't depend on the client code it is testing.
pub fn raw(port: u16, method: &str, path: &str, bearer: Option<&str>) -> (u16, String) {
    let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    let auth = bearer.map_or(String::new(), |t| format!("Authorization: Bearer {t}\r\n"));
    write!(
        s,
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n{auth}Content-Length: 0\r\nConnection: close\r\n\r\n"
    )
    .unwrap();
    let mut buf = String::new();
    s.read_to_string(&mut buf).unwrap();
    let status = buf.split_whitespace().nth(1).unwrap().parse().unwrap();
    let body = buf.split("\r\n\r\n").nth(1).unwrap_or("").to_owned();
    (status, body)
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
