//! The window (`stemma window`), headless: a debug build keeps it unseen and out of the Dock
//! (`STEMMA_WINDOW_TEST`), runs a probe in its page, and prints the passkey page's address
//! instead of opening a browser, so this test plays the browser's part.

use crate::common::*;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

const PROBE: &str = r#"
window.addEventListener('load', async () => {
  const say = (s) => window.ipc.postMessage(JSON.stringify({ say: String(s) }));
  const wait = (ms) => new Promise((r) => setTimeout(r, ms));
  try {
    say(`bridge ${typeof window.stemmaWindow?.passkey}`);
    for (let i = 0; i < 100 && !document.querySelector('input[name=name]'); i++) await wait(100);
    say(`login ${!!document.querySelector('input[name=name]')}`);
    try { await window.stemmaWindow.passkey('get', { challenge: 'Y2hhbGxlbmdl' }); say('first resolved'); }
    catch (e) { say(`first ${e.name}`); }
    say(`second ${JSON.stringify(await window.stemmaWindow.passkey('create', {}))}`);
  } catch (e) { say(`probe failed ${e}`); }
});
"#;

struct Window(Child);

impl Drop for Window {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn next_line(lines: &Receiver<String>, starts: &str) -> String {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let line = lines
            .recv_timeout(left)
            .unwrap_or_else(|_| panic!("the window never printed {starts:?}"));
        if let Some(rest) = line.strip_prefix(starts) {
            return rest.trim().to_owned();
        }
    }
}

/// Plays the browser: answers the window's one-time listener as the passkey page would.
fn answer(page_address: &str, ok: bool, value: &str) {
    let fragment = page_address.split_once('#').unwrap().1;
    let reply = url::form_urlencoded::parse(fragment.as_bytes())
        .find(|(k, _)| k == "reply")
        .unwrap()
        .1
        .into_owned();
    let rest = reply.strip_prefix("http://localhost:").unwrap();
    let (port, path) = rest.split_once('/').unwrap();
    let query = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("ok", if ok { "1" } else { "0" })
        .append_pair("value", value)
        .finish();
    let mut s = TcpStream::connect(("127.0.0.1", port.parse::<u16>().unwrap())).unwrap();
    write!(s, "GET /{path}?{query} HTTP/1.1\r\nHost: localhost\r\n\r\n").unwrap();
    let mut body = String::new();
    let _ = s.read_to_string(&mut body);
    assert!(body.starts_with("HTTP/1.1 200"), "{body}");
}

#[test]
#[ignore = "opens a hidden system WebView: needs a desktop session (run with --ignored)"]
fn the_window_runs_the_passkey_step_in_the_browser_and_closes_with_the_tray() {
    let (tmp, client_dir, server) = start();
    let mut child = Command::new(BIN)
        .args(["window", "--stdin"])
        .env("STEMMA_CLIENT_DIR", &client_dir)
        .env("STEMMA_WINDOW_TEST", "1")
        .env("STEMMA_WINDOW_PROBE", PROBE)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();
    let mut tray = child.stdin.take().unwrap();
    let out = child.stdout.take().unwrap();
    let mut window = Window(child);
    let (tx, lines) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(out).lines().map_while(Result::ok) {
            if tx.send(line).is_err() {
                return;
            }
        }
    });
    // The address comes on standard input, as the tray sends it.
    writeln!(tray, "http://localhost:{}/", server.port).unwrap();

    assert_eq!(next_line(&lines, "probe: bridge"), "function");
    assert_eq!(
        next_line(&lines, "probe: login"),
        "true",
        "the sign-in page loaded"
    );

    // The person cancels in the browser: the page hears the browser's own error.
    let page = next_line(&lines, "passkey page:");
    assert!(
        page.starts_with(&format!("http://localhost:{}/passkey.html#", server.port)),
        "the passkey page is on the window's own origin: {page}"
    );
    answer(&page, false, "NotAllowedError");
    assert_eq!(next_line(&lines, "probe: first"), "NotAllowedError");

    // The passkey is used: the credential comes back to the page as it was sent.
    let page = next_line(&lines, "passkey page:");
    answer(&page, true, r#"{"id":"abc"}"#);
    assert_eq!(next_line(&lines, "probe: second"), r#"{"id":"abc"}"#);

    // The tray quits: its end of the pipe closes, and the window goes with it.
    drop(tray);
    let deadline = Instant::now() + Duration::from_secs(15);
    let status = loop {
        if let Some(s) = window.0.try_wait().unwrap() {
            break s;
        }
        assert!(Instant::now() < deadline, "the window outlived the tray");
        std::thread::sleep(Duration::from_millis(100));
    };
    assert!(status.success(), "{status}");
    drop(tmp);
}
