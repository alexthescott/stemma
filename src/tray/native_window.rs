//! Spike: the web UI in a native window through the system WebView (WKWebView, WebView2).
//! docs/ideas.md, "Native window".

use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder};
use tao::window::WindowBuilder;
use wry::WebViewBuilder;

/// The page's side of the passkey bridge (`stemmaWindow` in src/web/ts/webauthn.ts). Without a
/// `passkey` function the page hides its passkey buttons instead of offering one that fails.
const BRIDGE: &str = r#"
(() => {
  const say = (line) => window.ipc.postMessage(JSON.stringify({ log: String(line) }));
  window.addEventListener('error', (e) => say(`error: ${e.message}`));
  window.addEventListener('unhandledrejection', (e) => say(`rejected: ${e.reason && (e.reason.name + ' ' + e.reason.message)}`));
  window.stemmaSay = say;
  window.addEventListener('DOMContentLoaded', () => say(`loaded ${location.href}`));
  const waiting = new Map();
  let next = 0;
  window.stemmaWindow = {
    passkey: (kind, publicKey) => new Promise((resolve, reject) => {
      next += 1;
      waiting.set(next, { resolve, reject });
      window.ipc.postMessage(JSON.stringify({ passkey: next, kind, publicKey }));
    }),
  };
  window.__stemmaPasskeyDone = (id, ok, value) => {
    const w = waiting.get(id);
    if (!w) return;
    waiting.delete(id);
    if (ok) { w.resolve(JSON.parse(value)); return; }
    const err = new Error('the passkey step did not finish');
    err.name = value;
    w.reject(err);
  };
})();
"#;

enum Msg {
    /// The page asked for a ceremony: its id, `create` or `get`, and the server's options.
    Passkey(u64, String, serde_json::Value),
    /// A ceremony ended: its id, and the credential JSON or the error's name.
    PasskeyDone(u64, Result<String, String>),
}

/// A line the page wants in the window's log (spike diagnostics).
#[derive(serde::Deserialize)]
struct Said {
    log: String,
}

#[derive(serde::Deserialize)]
struct Ask {
    passkey: u64,
    kind: String,
    #[serde(rename = "publicKey")]
    public_key: serde_json::Value,
}

pub fn run(url: &str) -> Result<(), Box<dyn std::error::Error>> {
    let page = url::Url::parse(url)?;
    let event_loop = EventLoopBuilder::<Msg>::with_user_event().build();
    let window = WindowBuilder::new()
        .with_title("Stemma")
        .with_inner_size(tao::dpi::LogicalSize::new(1100.0, 760.0))
        // Spike diagnostics: an automated check runs the window unseen.
        .with_visible(
            !(cfg!(debug_assertions) && std::env::var_os("STEMMA_WINDOW_HIDDEN").is_some()),
        )
        .build(&event_loop)?;
    let to_loop = event_loop.create_proxy();
    let webview = WebViewBuilder::new()
        .with_url(url)
        .with_initialization_script(BRIDGE)
        .with_initialization_script(
            std::env::var("STEMMA_WINDOW_PROBE")
                .ok()
                .filter(|_| cfg!(debug_assertions))
                .unwrap_or_default(),
        )
        .with_ipc_handler(move |req| {
            if let Ok(Said { log }) = serde_json::from_str::<Said>(req.body()) {
                eprintln!("[page] {log}");
            } else if let Ok(ask) = serde_json::from_str::<Ask>(req.body()) {
                eprintln!("[window] passkey {} asked", ask.kind);
                let _ = to_loop.send_event(Msg::Passkey(ask.passkey, ask.kind, ask.public_key));
            }
        })
        .with_devtools(cfg!(debug_assertions))
        .build(&window)?;
    #[cfg(target_os = "macos")]
    {
        use wry::WebViewExtMacOS;
        super::native_panels::install(&webview.webview());
    }
    let proxy = event_loop.create_proxy();
    event_loop.run(move |event, _, flow| {
        *flow = ControlFlow::Wait;
        match event {
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => *flow = ControlFlow::Exit,
            Event::UserEvent(Msg::Passkey(id, kind, options)) => {
                let done = proxy.clone();
                let finish = move |r| {
                    let _ = done.send_event(Msg::PasskeyDone(id, r));
                };
                if let Err(e) = handoff::start(&page, &kind, &options, finish) {
                    eprintln!("[window] could not open the passkey page: {e}");
                    let _ = proxy.send_event(Msg::PasskeyDone(id, Err("NotSupportedError".into())));
                }
            }
            Event::UserEvent(Msg::PasskeyDone(id, result)) => {
                eprintln!(
                    "[window] passkey finished: {}",
                    if result.is_ok() { "ok" } else { "failed" }
                );
                window.set_focus();
                let (ok, value) = match result {
                    Ok(credential) => (true, credential),
                    Err(name) => (false, name),
                };
                let value = serde_json::Value::String(value);
                let _ = webview
                    .evaluate_script(&format!("window.__stemmaPasskeyDone({id}, {ok}, {value})"));
            }
            _ => {}
        }
    })
}

/// The passkey page on the window's own origin, so the passkey's signed origin matches, told
/// where to send its answer.
fn handoff_address(
    page: &url::Url,
    kind: &str,
    options: &serde_json::Value,
    reply: &str,
) -> url::Url {
    let mut address = page.clone();
    address.set_path("/passkey.html");
    address.set_query(None);
    let fragment = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("kind", kind)
        .append_pair("options", &options.to_string())
        .append_pair("reply", reply)
        .finish();
    address.set_fragment(Some(&fragment));
    address
}

/// Reads one HTTP request to the handoff listener: the page goes to
/// `/<secret>?ok=1&value=<credential JSON>` (or `ok=0&value=<error name>`). A page under Stemma's
/// content policy may not fetch another address but may go to one. `None` for anything else.
fn read_reply(request: &[u8], secret: &str) -> Option<Result<String, String>> {
    let text = std::str::from_utf8(request).ok()?;
    let (head, _) = text.split_once("\r\n\r\n")?;
    let target = head
        .lines()
        .next()?
        .strip_prefix("GET ")?
        .strip_suffix(" HTTP/1.1")?;
    let query = target.strip_prefix(&format!("/{secret}?"))?;
    let (mut ok, mut value) = (None, None);
    for (k, v) in url::form_urlencoded::parse(query.as_bytes()) {
        match &*k {
            "ok" => ok = Some(v == "1"),
            "value" => value = Some(v.into_owned()),
            _ => {}
        }
    }
    let value = value?;
    Some(if ok? { Ok(value) } else { Err(value) })
}

/// One passkey step in the person's own browser: an app's WebView may not use passkeys, a browser
/// may. The page answers to a one-time listener on loopback (127.0.0.1, reached as `localhost`, the same site as the page, so content blockers see a first-party request) named by a random path.
mod handoff {
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::time::{Duration, Instant};

    /// As long as the server keeps a ceremony (`server::webauthn::Ceremonies`).
    const WAIT: Duration = Duration::from_secs(5 * 60);
    const MOST: usize = 256 * 1024;

    pub fn start(
        page: &url::Url,
        kind: &str,
        options: &serde_json::Value,
        finish: impl FnOnce(Result<String, String>) + Send + 'static,
    ) -> std::io::Result<()> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        listener.set_nonblocking(true)?;
        let mut bytes = [0u8; 16];
        getrandom::fill(&mut bytes).map_err(std::io::Error::other)?;
        let secret: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        let reply = format!(
            "http://localhost:{}/{secret}",
            listener.local_addr()?.port()
        );
        let address = super::handoff_address(page, kind, options, &reply);
        if cfg!(debug_assertions) {
            eprintln!("[window] passkey page answers at {reply}");
        }
        match std::env::var("STEMMA_WINDOW_BROWSER")
            .ok()
            .filter(|_| cfg!(debug_assertions))
        {
            // Spike diagnostics: a test opens the page itself.
            Some(_) => eprintln!("[window] passkey page at {address}"),
            None => crate::platform::open_url(address.as_str())?,
        }
        std::thread::spawn(move || {
            let until = Instant::now() + WAIT;
            while Instant::now() < until {
                match listener.accept() {
                    Ok((stream, _)) => {
                        eprintln!("[window] passkey page connected");
                        if let Some(result) = answer(stream, &secret) {
                            finish(result);
                            return;
                        }
                    }
                    Err(_) => std::thread::sleep(Duration::from_millis(100)),
                }
            }
            finish(Err("NotAllowedError".into()));
        });
        Ok(())
    }

    fn answer(mut stream: TcpStream, secret: &str) -> Option<Result<String, String>> {
        stream.set_nonblocking(false).ok()?;
        stream.set_read_timeout(Some(Duration::from_secs(5))).ok()?;
        let mut request = Vec::new();
        let mut chunk = [0u8; 8192];
        let result = loop {
            if let Some(r) = super::read_reply(&request, secret) {
                break Some(r);
            }
            match stream.read(&mut chunk) {
                Ok(0) | Err(_) => break None,
                Ok(n) if request.len() + n > MOST => break None,
                Ok(n) => request.extend_from_slice(&chunk[..n]),
            }
        };
        if result.is_none() {
            let shown = String::from_utf8_lossy(&request);
            eprintln!(
                "[window] not an answer ({} bytes): {:?}",
                request.len(),
                shown.lines().next()
            );
        }
        let page = match &result {
            Some(Ok(_)) => "done. you can close this tab and go back to stemma.",
            Some(Err(_)) => "cancelled. you can close this tab.",
            None => "this address is not waiting for anything.",
        };
        let status = if result.is_some() {
            "200 OK"
        } else {
            "404 Not Found"
        };
        let body = format!(
            "<!doctype html><meta charset=utf-8><title>Stemma passkey</title>\
             <body style=\"font:16px ui-monospace,monospace;background:#000;color:#ddd;padding:2em\">\
             <p>{page}</p>"
        );
        let _ = write!(
            stream,
            "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\n\
             Content-Security-Policy: default-src 'none'; style-src 'unsafe-inline'\r\n\
             Referrer-Policy: no-referrer\r\nCache-Control: no-store\r\n\
             Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_passkey_page_opens_on_the_windows_own_origin() {
        let page = url::Url::parse("http://localhost:18480/#/settings").unwrap();
        let reply = "http://localhost:5000/abc";
        let a = handoff_address(
            &page,
            "get",
            &serde_json::json!({"challenge": "a&b=c"}),
            reply,
        );
        assert_eq!(a.origin(), page.origin());
        assert_eq!(a.path(), "/passkey.html");
        let back: std::collections::HashMap<_, _> =
            url::form_urlencoded::parse(a.fragment().unwrap().as_bytes()).collect();
        assert_eq!(back["kind"], "get");
        assert_eq!(back["options"], r#"{"challenge":"a&b=c"}"#);
        assert_eq!(back["reply"], reply);
    }

    #[test]
    fn only_the_secret_path_with_an_answer_is_one() {
        let get = |target: &str| format!("GET {target} HTTP/1.1\r\nHost: x\r\n\r\n");
        let done = get("/s3cret?ok=1&value=%7B%22id%22%3A%22x%22%7D");
        assert_eq!(
            read_reply(done.as_bytes(), "s3cret"),
            Some(Ok(r#"{"id":"x"}"#.into()))
        );
        let failed = get("/s3cret?ok=0&value=NotAllowedError");
        assert_eq!(
            read_reply(failed.as_bytes(), "s3cret"),
            Some(Err("NotAllowedError".into()))
        );
        assert_eq!(read_reply(done.as_bytes(), "other"), None);
        assert_eq!(read_reply(get("/s3cret?ok=1").as_bytes(), "s3cret"), None);
        assert_eq!(read_reply(get("/favicon.ico").as_bytes(), "s3cret"), None);
        let post = done.replacen("GET", "POST", 1);
        assert_eq!(read_reply(post.as_bytes(), "s3cret"), None);
    }
}
