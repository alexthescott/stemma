//! End to end: a real `stemma serve` process and the real `stemma login/whoami/logout` client.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_stemma");
const PASSWORD: &str = "correct horse battery";

struct Server {
    child: Child,
    port: u16,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn run(args: &[&str], client_dir: &Path, stdin: Option<&str>) -> Output {
    let mut cmd = Command::new(BIN);
    cmd.args(args)
        .env("STEMMA_CLIENT_DIR", client_dir)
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

fn text(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

/// A minimal HTTP/1.1 request, so the test doesn't depend on the client code it is testing.
fn raw(port: u16, method: &str, path: &str, bearer: Option<&str>) -> (u16, String) {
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

fn start() -> (tempfile::TempDir, PathBuf, Server) {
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
    (tmp, client_dir, server)
}

fn stored_token(client_dir: &Path) -> String {
    let file = std::fs::read_to_string(client_dir.join("credentials.toml")).unwrap();
    file.lines()
        .find_map(|l| l.trim().strip_prefix("token = "))
        .map(|t| t.trim_matches('"').to_owned())
        .expect("a token is stored")
}

#[test]
fn login_whoami_logout_against_a_real_server() {
    let (_tmp, client_dir, server) = start();
    let url = format!("http://127.0.0.1:{}", server.port);

    // Nothing signed in yet.
    let out = run(&["whoami"], &client_dir, None);
    assert!(!out.status.success());
    assert!(text(&out).contains("not signed in"), "{}", text(&out));

    // A wrong password stores nothing.
    let out = run(
        &["login", &url, "--user", "admin", "--password-stdin"],
        &client_dir,
        Some("not the password\n"),
    );
    assert!(!out.status.success());
    assert!(
        text(&out).contains("invalid name or password"),
        "{}",
        text(&out)
    );
    assert!(!client_dir.join("credentials.toml").exists());

    // The right one signs in and says so.
    let out = run(
        &[
            "login",
            &url,
            "--user",
            "admin",
            "--password-stdin",
            "--device",
            "test laptop",
        ],
        &client_dir,
        Some(&format!("{PASSWORD}\n")),
    );
    assert!(out.status.success(), "{}", text(&out));
    assert!(
        text(&out).contains("Signed in") && text(&out).contains("test laptop"),
        "{}",
        text(&out)
    );
    let token = stored_token(&client_dir);
    assert!(token.starts_with("stm_") && token.len() == 68, "{token}");
    assert!(!text(&out).contains(&token), "the secret is never printed");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(client_dir.join("credentials.toml"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    let out = run(&["whoami"], &client_dir, None);
    assert!(out.status.success(), "{}", text(&out));
    assert!(text(&out).contains("admin (admin)"), "{}", text(&out));

    // The server really knows this device, and the list never contains the secret.
    let (status, body) = raw(server.port, "GET", "/api/tokens", Some(&token));
    assert_eq!(status, 200);
    assert!(
        body.contains("test laptop") && !body.contains(&token),
        "{body}"
    );

    // Signing in again replaces this device's token instead of piling them up.
    let out = run(
        &[
            "login",
            &url,
            "--user",
            "admin",
            "--password-stdin",
            "--device",
            "test laptop",
        ],
        &client_dir,
        Some(&format!("{PASSWORD}\n")),
    );
    assert!(out.status.success(), "{}", text(&out));
    let new_token = stored_token(&client_dir);
    assert_ne!(new_token, token);
    assert_eq!(
        raw(server.port, "GET", "/api/me", Some(&token)).0,
        401,
        "old token revoked"
    );
    let (_, body) = raw(server.port, "GET", "/api/tokens", Some(&new_token));
    assert_eq!(body.matches("\"name\"").count(), 1, "{body}");

    // Revoked on the server (e.g. from the Devices page): the client says what to do.
    assert_eq!(
        raw(
            server.port,
            "DELETE",
            "/api/tokens/current",
            Some(&new_token)
        )
        .0,
        200
    );
    let out = run(&["whoami"], &client_dir, None);
    assert!(!out.status.success());
    assert!(
        text(&out).contains("no longer valid") && text(&out).contains("stemma login"),
        "{}",
        text(&out)
    );

    // Logout forgets the sign-in and revokes the token.
    let out = run(
        &["login", &url, "--user", "admin", "--password-stdin"],
        &client_dir,
        Some(&format!("{PASSWORD}\n")),
    );
    assert!(out.status.success(), "{}", text(&out));
    let live = stored_token(&client_dir);
    let out = run(&["logout"], &client_dir, None);
    assert!(out.status.success(), "{}", text(&out));
    assert_eq!(raw(server.port, "GET", "/api/me", Some(&live)).0, 401);
    assert!(
        !std::fs::read_to_string(client_dir.join("credentials.toml"))
            .unwrap()
            .contains(&live)
    );
    assert!(!run(&["whoami"], &client_dir, None).status.success());
}

#[test]
fn the_client_refuses_cleartext_to_the_public_internet_and_reports_unreachable_servers() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("client");
    // No network is needed: this is refused before anything is sent.
    let out = run(
        &[
            "login",
            "http://files.example.com",
            "--user",
            "x",
            "--password-stdin",
        ],
        &dir,
        Some("pw\n"),
    );
    assert!(!out.status.success());
    assert!(
        text(&out).contains("--insecure") && text(&out).contains("files.example.com"),
        "{}",
        text(&out)
    );
    assert!(!dir.join("credentials.toml").exists());

    for bad in [
        "not-a-url",
        "ftp://x",
        "https://host/with/path",
        "https://user:pw@host",
    ] {
        let out = run(
            &["login", bad, "--user", "x", "--password-stdin"],
            &dir,
            Some("pw\n"),
        );
        assert!(!out.status.success(), "{bad}");
    }

    // A private address that nothing listens on is a clear error, not a hang or a panic.
    let out = run(
        &[
            "login",
            "http://127.0.0.1:1",
            "--user",
            "x",
            "--password-stdin",
        ],
        &dir,
        Some("pw\n"),
    );
    assert!(!out.status.success());
    assert!(text(&out).contains("cannot reach"), "{}", text(&out));
}
