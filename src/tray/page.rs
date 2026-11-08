//! The sync page: a small server on `127.0.0.1` inside the tray process, opened in the browser from
//! the menu. It shows this computer's state (the same status the tray polls) and lets the person
//! set this device's mode. The page never talks to a server itself; it only reads what the tray
//! already has and changes this device's own settings.
//!
//! Std only (no HTTP framework): a few fixed routes, bounded requests, a 5 s timeout per request.
//! Anything other than the loopback host name is refused, which stops DNS rebinding. Every change
//! needs a token that exists only in this process and is handed out in the page itself, so other
//! sites in the browser cannot make the change.

use crate::client::device::{self, Mode};
use crate::client::status::Status;
use serde_json::json;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const HTML: &str = include_str!("page.html");
const TOKEN_PLACEHOLDER: &str = "__STEMMA_TOKEN__";
const MAX_LINE: u64 = 8 * 1024;
const MAX_HEADERS: usize = 64;
const MAX_BODY: usize = 1024;
const IO_TIMEOUT: Duration = Duration::from_secs(5);
/// How long a peer check is reused. Each one runs `stemma peer status --json`.
const PEERS_TTL: Duration = Duration::from_secs(5);

pub struct Page {
    port: u16,
    token: String,
    /// The client config directory, where the device mode is kept.
    dir: PathBuf,
    /// The latest `{ "status": ..., "error": ... }` the tray fetched.
    latest: Mutex<serde_json::Value>,
    /// The last `peer status --json` result and when it was taken (node mode only).
    peers: Mutex<Option<(Instant, serde_json::Value)>>,
}

/// Binds a free loopback port and serves until the process exits.
pub fn start(dir: PathBuf) -> std::io::Result<Arc<Page>> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let port = listener.local_addr()?.port();
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).expect("OS randomness unavailable");
    let token: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    let page = Arc::new(Page {
        port,
        token,
        dir,
        latest: Mutex::new(json!({ "status": null, "error": "checking..." })),
        peers: Mutex::new(None),
    });
    let served = Arc::clone(&page);
    std::thread::spawn(move || {
        for conn in listener.incoming().flatten() {
            let page = Arc::clone(&served);
            std::thread::spawn(move || page.handle(conn));
        }
    });
    Ok(page)
}

impl Page {
    /// The address the menu opens.
    pub fn url(&self) -> String {
        format!("http://127.0.0.1:{}/", self.port)
    }

    /// Records the latest status the tray fetched; the page picks it up on its next poll.
    pub fn set_status(&self, result: &Result<Status, String>) {
        let value = match result {
            Ok(s) => json!({ "status": s, "error": null }),
            Err(e) => json!({ "status": null, "error": e }),
        };
        *self.latest.lock().unwrap_or_else(|e| e.into_inner()) = value;
    }

    fn state_json(&self) -> String {
        let latest = self
            .latest
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let mode = device::load(&self.dir);
        let peers = if mode == Mode::Node {
            self.peers()
        } else {
            serde_json::Value::Null
        };
        json!({
            "mode": mode,
            "status": latest["status"],
            "error": latest["error"],
            "peers": peers,
        })
        .to_string()
    }

    /// This node's copies from its peers, as `stemma peer status --json` reports them. Cached for
    /// a few seconds so the 3-second page poll does not start a process each time.
    fn peers(&self) -> serde_json::Value {
        let mut cache = self.peers.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((at, v)) = cache.as_ref() {
            if at.elapsed() < PEERS_TTL {
                return v.clone();
            }
        }
        let value = run_peer_status().unwrap_or_else(|e| json!({ "error": e }));
        *cache = Some((Instant::now(), value.clone()));
        value
    }

    fn allowed_hosts(&self) -> [String; 2] {
        [
            format!("127.0.0.1:{}", self.port),
            format!("localhost:{}", self.port),
        ]
    }

    fn handle(&self, stream: TcpStream) {
        let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
        let _ = stream.set_write_timeout(Some(IO_TIMEOUT));
        let Ok(read_half) = stream.try_clone() else {
            return;
        };
        let mut reader = BufReader::new(read_half);
        let mut out = stream;
        let Some((request_line, headers)) = read_head(&mut reader) else {
            return respond(
                &mut out,
                "400 Bad Request",
                "text/plain",
                &[],
                b"bad request",
            );
        };

        let host = header(&headers, "host").unwrap_or("");
        if !self.allowed_hosts().iter().any(|h| h == host) {
            return respond(
                &mut out,
                "403 Forbidden",
                "text/plain",
                &[],
                b"forbidden host",
            );
        }

        let mut parts = request_line.split_whitespace();
        let (method, path) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
        match (method, path) {
            ("GET", "/") => {
                let html = HTML.replace(TOKEN_PLACEHOLDER, &self.token);
                respond(
                    &mut out,
                    "200 OK",
                    "text/html; charset=utf-8",
                    &[
                        ("Cache-Control", "no-store"),
                        ("Content-Security-Policy", CSP),
                        ("X-Content-Type-Options", "nosniff"),
                        ("X-Frame-Options", "DENY"),
                        ("Referrer-Policy", "no-referrer"),
                    ],
                    html.as_bytes(),
                );
            }
            ("GET", "/api/state") => respond(
                &mut out,
                "200 OK",
                "application/json",
                &[("Cache-Control", "no-store")],
                self.state_json().as_bytes(),
            ),
            // The web app's own stylesheet and font, so this page is the same design language.
            ("GET", "/style.css") => respond(
                &mut out,
                "200 OK",
                "text/css; charset=utf-8",
                &[("Cache-Control", "max-age=3600")],
                STYLE_CSS.as_bytes(),
            ),
            ("GET", "/fonts/vt323.woff2") => respond(
                &mut out,
                "200 OK",
                "font/woff2",
                &[("Cache-Control", "max-age=86400")],
                FONT_VT323,
            ),
            ("POST", "/api/mode") => self.set_mode(&mut out, &mut reader, &headers),
            _ => respond(&mut out, "404 Not Found", "text/plain", &[], b"not found"),
        }
    }

    fn set_mode(
        &self,
        out: &mut TcpStream,
        reader: &mut BufReader<TcpStream>,
        headers: &[(String, String)],
    ) {
        let origin_ok = header(headers, "origin").is_none_or(|o| {
            self.allowed_hosts()
                .iter()
                .any(|h| o == format!("http://{h}"))
        });
        let token_ok = header(headers, "x-stemma-token") == Some(self.token.as_str());
        if !origin_ok || !token_ok {
            return respond(out, "403 Forbidden", "text/plain", &[], b"forbidden");
        }
        let len = header(headers, "content-length")
            .and_then(|v| v.parse::<usize>().ok())
            .unwrap_or(0);
        if len == 0 || len > MAX_BODY {
            return respond(out, "400 Bad Request", "text/plain", &[], b"bad body");
        }
        let mut body = vec![0u8; len];
        if reader.read_exact(&mut body).is_err() {
            return respond(out, "400 Bad Request", "text/plain", &[], b"bad body");
        }
        let mode = serde_json::from_slice::<serde_json::Value>(&body)
            .ok()
            .and_then(|v| v["mode"].as_str().map(str::to_owned))
            .and_then(|m| match m.as_str() {
                "folder" => Some(Mode::Folder),
                "node" => Some(Mode::Node),
                _ => None,
            });
        let Some(mode) = mode else {
            return respond(out, "400 Bad Request", "text/plain", &[], b"unknown mode");
        };
        match device::save(&self.dir, mode) {
            Ok(()) => respond(
                out,
                "200 OK",
                "application/json",
                &[("Cache-Control", "no-store")],
                self.state_json().as_bytes(),
            ),
            Err(e) => respond(
                out,
                "500 Internal Server Error",
                "text/plain",
                &[],
                e.to_string().as_bytes(),
            ),
        }
    }
}

/// Runs this same binary as `stemma peer status --json` (the node's own store).
fn run_peer_status() -> Result<serde_json::Value, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let mut cmd = std::process::Command::new(exe);
    cmd.args(["peer", "status", "--json"])
        .stdin(std::process::Stdio::null());
    crate::service::schtasks::no_window(&mut cmd);
    let out = cmd.output().map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_owned());
    }
    serde_json::from_slice(&out.stdout).map_err(|e| format!("peer status was not understood: {e}"))
}

const CSP: &str = "default-src 'none'; script-src 'unsafe-inline'; style-src 'self'; \
font-src 'self'; connect-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'";
/// The web app's stylesheet and display font, bundled into the binary.
const STYLE_CSS: &str = include_str!("../web/assets/style.css");
const FONT_VT323: &[u8] = include_bytes!("../web/assets/fonts/vt323.woff2");

/// Reads the request line and headers, each line and the whole head bounded.
fn read_head(reader: &mut BufReader<TcpStream>) -> Option<(String, Vec<(String, String)>)> {
    let mut lines = Vec::new();
    let mut total = 0usize;
    loop {
        let mut line = String::new();
        let n = (&mut *reader).take(MAX_LINE).read_line(&mut line).ok()?;
        total += n;
        if n == 0 || total > MAX_LINE as usize * 2 || !line.ends_with('\n') {
            return None;
        }
        let line = line.trim_end();
        if line.is_empty() {
            break;
        }
        lines.push(line.to_owned());
        if lines.len() > MAX_HEADERS {
            return None;
        }
    }
    let request_line = lines.first()?.clone();
    let headers = lines[1..]
        .iter()
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_owned()))
        .collect();
    Some((request_line, headers))
}

fn header<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(k, _)| k == name)
        .map(|(_, v)| v.as_str())
}

fn respond(
    out: &mut TcpStream,
    status: &str,
    content_type: &str,
    extra: &[(&str, &str)],
    body: &[u8],
) {
    let mut head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n",
        body.len()
    );
    for (k, v) in extra {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str("\r\n");
    let _ = out.write_all(head.as_bytes());
    let _ = out.write_all(body);
    let _ = out.flush();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw(port: u16, request: &str) -> String {
        let mut s = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
        s.write_all(request.as_bytes()).unwrap();
        let mut reply = String::new();
        s.read_to_string(&mut reply).unwrap();
        reply
    }

    fn token_of(html: &str) -> String {
        let at = html.find("const TOKEN = \"").expect("token in page") + 15;
        html[at..].split('"').next().unwrap().to_owned()
    }

    fn post(port: u16, token: Option<&str>, origin: Option<&str>, body: &str) -> String {
        let mut req = format!(
            "POST /api/mode HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n",
            body.len()
        );
        if let Some(t) = token {
            req.push_str(&format!("X-Stemma-Token: {t}\r\n"));
        }
        if let Some(o) = origin {
            req.push_str(&format!("Origin: {o}\r\n"));
        }
        req.push_str("\r\n");
        req.push_str(body);
        raw(port, &req)
    }

    #[test]
    fn serves_page_state_and_changes_mode_only_with_token() {
        let dir = tempfile::tempdir().unwrap();
        let page = start(dir.path().to_path_buf()).unwrap();
        let port = page.port;
        page.set_status(&Err("checking...".into()));

        let home = raw(
            port,
            &format!("GET / HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n"),
        );
        assert!(home.starts_with("HTTP/1.1 200 OK"));
        assert!(home.contains("Content-Security-Policy"));
        let token = token_of(&home);
        assert_eq!(token.len(), 64);

        let state = raw(
            port,
            &format!("GET /api/state HTTP/1.1\r\nHost: localhost:{port}\r\n\r\n"),
        );
        assert!(state.contains("\"mode\":\"folder\""));

        // Wrong host name (DNS rebinding) and foreign host are refused.
        let evil = raw(port, "GET / HTTP/1.1\r\nHost: evil.example\r\n\r\n");
        assert!(evil.starts_with("HTTP/1.1 403"));

        // Changing the mode needs the token and a loopback origin.
        assert!(post(port, None, None, r#"{"mode":"node"}"#).starts_with("HTTP/1.1 403"));
        assert!(post(port, Some("nope"), None, r#"{"mode":"node"}"#).starts_with("HTTP/1.1 403"));
        assert!(post(
            port,
            Some(&token),
            Some("https://evil.example"),
            r#"{"mode":"node"}"#
        )
        .starts_with("HTTP/1.1 403"));
        assert_eq!(device::load(dir.path()), Mode::Folder);

        let ok = post(
            port,
            Some(&token),
            Some(&format!("http://127.0.0.1:{port}")),
            r#"{"mode":"node"}"#,
        );
        assert!(ok.starts_with("HTTP/1.1 200 OK"), "{ok}");
        assert_eq!(device::load(dir.path()), Mode::Node);

        assert!(post(port, Some(&token), None, r#"{"mode":"banana"}"#).starts_with("HTTP/1.1 400"));
        assert!(
            post(port, Some(&token), None, &"x".repeat(MAX_BODY + 1)).starts_with("HTTP/1.1 400")
        );
    }

    #[test]
    fn serves_the_web_apps_stylesheet_and_font() {
        let dir = tempfile::tempdir().unwrap();
        let page = start(dir.path().to_path_buf()).unwrap();
        let port = page.port;
        let css = raw(
            port,
            &format!("GET /style.css HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n"),
        );
        assert!(css.starts_with("HTTP/1.1 200 OK"));
        assert!(css.contains("text/css"));
        assert!(css.contains(".sync-page"));
        let mut s = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
        s.write_all(
            format!("GET /fonts/vt323.woff2 HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n").as_bytes(),
        )
        .unwrap();
        let mut font = Vec::new();
        s.read_to_end(&mut font).unwrap();
        let head = String::from_utf8_lossy(&font[..font.len().min(200)]).to_string();
        assert!(head.starts_with("HTTP/1.1 200 OK"));
        assert!(head.contains("font/woff2"));
        assert!(font.len() > 1000);
    }
}
