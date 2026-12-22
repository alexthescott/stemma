//! The web UI in a window of its own, through the system WebView (WKWebView, WebView2).
//! Why it works this way: docs/architecture.md, "The window".

use std::io::BufRead;
use tao::event::{Event, StartCause, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy};
use tao::window::{Window, WindowBuilder};
use wry::{NewWindowResponse, WebView, WebViewBuilder};

/// The page's side of the passkey bridge (`stemmaWindow` in src/web/ts/webauthn.ts). Without a
/// `passkey` function the page hides its passkey buttons instead of offering one that fails.
const BRIDGE: &str = r#"
(() => {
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

/// Where the window's address comes from.
pub enum Source {
    /// Given once (`stemma window --url`).
    Url(String),
    /// One address a line on standard input, from the tray: the first opens the window, each
    /// later one brings it to the front (and loads it if it differs), and the end of input
    /// closes it, so quitting the tray quits the window. An address on a command line would show
    /// the local access token to anyone listing processes.
    Stdin,
}

enum Msg {
    /// From the tray: show this address.
    Show(String),
    /// The tray is gone.
    Gone,
    /// The page asked for a ceremony: its id, `create` or `get`, and the server's options.
    Passkey(u64, String, serde_json::Value),
    /// A ceremony ended: its id, and the credential JSON or the error's name.
    PasskeyDone(u64, Result<String, String>),
    /// Debug builds' headless check: the probe has finished.
    ProbeDone,
}

#[derive(serde::Deserialize)]
struct Ask {
    passkey: u64,
    kind: String,
    #[serde(rename = "publicKey")]
    public_key: serde_json::Value,
}

/// Debug builds only: the window stays unseen and never takes focus, the passkey page's address
/// is printed instead of opened, and `STEMMA_WINDOW_PROBE` runs in the page and may say things
/// and end the window. `tests/it/window.rs` drives it.
fn test_mode() -> bool {
    cfg!(debug_assertions) && std::env::var_os("STEMMA_WINDOW_TEST").is_some()
}

/// Only web addresses: the window never opens a file or any other scheme.
fn web_address(url: &str) -> Option<url::Url> {
    url::Url::parse(url)
        .ok()
        .filter(|u| matches!(u.scheme(), "http" | "https"))
}

/// Whether the window itself goes to `target`: the page's own origin, or the page-made kinds
/// (`about:`, `blob:`, `data:`) that never leave it. Anything else opens in the browser.
fn stays_in_window(page: &url::Url, target: &str) -> bool {
    if ["about:", "blob:", "data:"]
        .iter()
        .any(|s| target.starts_with(s))
    {
        return true;
    }
    url::Url::parse(target).is_ok_and(|t| t.origin() == page.origin())
}

/// Opens `target` in the person's browser when it is a web address.
fn to_browser(target: &str) {
    if web_address(target).is_none() {
        return;
    }
    if let Err(e) = crate::platform::open_url(target) {
        log_warn!("window", "could not open a link in the browser: {e}");
    }
}

fn event_loop() -> tao::event_loop::EventLoop<Msg> {
    let mut builder = EventLoopBuilder::<Msg>::with_user_event();
    // `main` runs the CLI on a big-stack thread; a Windows message loop belongs to its thread.
    #[cfg(target_os = "windows")]
    {
        use tao::platform::windows::EventLoopBuilderExtWindows;
        builder.with_any_thread(true);
    }
    #[cfg_attr(not(target_os = "macos"), expect(unused_mut))]
    let mut event_loop = builder.build();
    #[cfg(target_os = "macos")]
    if test_mode() {
        use tao::platform::macos::{ActivationPolicy, EventLoopExtMacOS};
        event_loop.set_activation_policy(ActivationPolicy::Prohibited);
    }
    event_loop
}

pub fn run(source: Source) -> Result<(), Box<dyn std::error::Error>> {
    let event_loop = event_loop();
    let first = match source {
        Source::Url(u) => u,
        Source::Stdin => {
            let mut lines = std::io::BufReader::new(std::io::stdin()).lines();
            let first = lines
                .next()
                .transpose()?
                .ok_or("no address came on standard input")?;
            let proxy = event_loop.create_proxy();
            std::thread::spawn(move || follow_tray(lines, &proxy));
            first
        }
    };
    let first = first.trim().to_owned();
    let mut page = web_address(&first).ok_or("the window opens only web addresses")?;
    let menu = app_menu();
    let window = WindowBuilder::new()
        .with_title("Stemma")
        .with_inner_size(tao::dpi::LogicalSize::new(1100.0, 760.0))
        .with_min_inner_size(tao::dpi::LogicalSize::new(360.0, 480.0))
        .with_visible(!test_mode())
        .build(&event_loop)?;
    let webview = build_webview(&window, &first, &page, event_loop.create_proxy())?;
    #[cfg(target_os = "macos")]
    {
        use wry::WebViewExtMacOS;
        super::native_panels::install(&webview.webview());
    }
    log_info!("window", "opened");
    let mut given = first;
    let proxy = event_loop.create_proxy();
    event_loop.run(move |event, _, flow| {
        *flow = ControlFlow::Wait;
        let _ = &menu; // the menu lives as long as the window
        match event {
            Event::NewEvents(StartCause::Init) =>
            {
                #[cfg(target_os = "macos")]
                if let Some(m) = &menu {
                    m.init_for_nsapp();
                }
            }
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            }
            | Event::UserEvent(Msg::Gone | Msg::ProbeDone) => *flow = ControlFlow::Exit,
            Event::UserEvent(Msg::Show(url)) => {
                let url = url.trim().to_owned();
                // A new address (the local server restarted with a new token) is loaded; the
                // same one only brings the window forward, keeping the person's place.
                if url != given {
                    if let Some(u) = web_address(&url) {
                        let _ = webview.load_url(&url);
                        page = u;
                        given = url;
                    }
                }
                if !test_mode() {
                    window.set_visible(true);
                    window.set_minimized(false);
                    window.set_focus();
                }
            }
            Event::UserEvent(Msg::Passkey(id, kind, options)) => {
                let done = proxy.clone();
                let finish = move |r| {
                    let _ = done.send_event(Msg::PasskeyDone(id, r));
                };
                if let Err(e) = handoff::start(&page, &kind, &options, finish) {
                    log_warn!("window", "could not open the passkey page: {e}");
                    let _ = proxy.send_event(Msg::PasskeyDone(id, Err("NotSupportedError".into())));
                }
            }
            Event::UserEvent(Msg::PasskeyDone(id, result)) => {
                if !test_mode() {
                    window.set_focus();
                }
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

fn follow_tray(lines: impl Iterator<Item = std::io::Result<String>>, proxy: &EventLoopProxy<Msg>) {
    for line in lines {
        let Ok(line) = line else { break };
        if proxy.send_event(Msg::Show(line)).is_err() {
            return;
        }
    }
    let _ = proxy.send_event(Msg::Gone);
}

fn build_webview(
    window: &Window,
    url: &str,
    page: &url::Url,
    proxy: EventLoopProxy<Msg>,
) -> wry::Result<WebView> {
    let origin = page.clone();
    let probe = std::env::var("STEMMA_WINDOW_PROBE")
        .ok()
        .filter(|_| test_mode())
        .unwrap_or_default();
    WebViewBuilder::new()
        .with_url(url)
        .with_initialization_script(BRIDGE)
        .with_initialization_script(probe)
        // Links elsewhere (help pages, a release page) open in the browser, not in the window.
        .with_navigation_handler(move |target| {
            let stays = stays_in_window(&origin, &target);
            if !stays {
                to_browser(&target);
            }
            stays
        })
        .with_new_window_req_handler(|target, _| {
            to_browser(&target);
            NewWindowResponse::Deny
        })
        .with_download_completed_handler(|_, path, ok| {
            if !ok {
                log_warn!("window", "a download did not finish");
            } else if let Some(p) = path {
                log_info!("window", "downloaded to {}", p.display());
            }
        })
        .with_ipc_handler(move |req| on_page_message(req.body(), &proxy))
        .with_devtools(cfg!(debug_assertions))
        .build(window)
}

fn on_page_message(body: &str, proxy: &EventLoopProxy<Msg>) {
    if let Ok(ask) = serde_json::from_str::<Ask>(body) {
        let _ = proxy.send_event(Msg::Passkey(ask.passkey, ask.kind, ask.public_key));
        return;
    }
    if !test_mode() {
        return;
    }
    // The headless check's probe: `{"say": "..."}` is printed, `{"quit": true}` ends the window.
    let Ok(v) = serde_json::from_str::<serde_json::Value>(body) else {
        return;
    };
    if let Some(said) = v["say"].as_str() {
        println!("probe: {said}");
    }
    if v["quit"] == true {
        let _ = proxy.send_event(Msg::ProbeDone);
    }
}

/// macOS gives an app's copy, paste and quit shortcuts through its menu bar, so the window has
/// the usual application, Edit and Window menus. Windows needs none.
#[cfg(target_os = "macos")]
fn app_menu() -> Option<tray_icon::menu::Menu> {
    use tray_icon::menu::{Menu, PredefinedMenuItem as P, Submenu};
    let build = || -> Result<Menu, tray_icon::menu::Error> {
        let app = Submenu::with_items(
            "Stemma",
            true,
            &[
                &P::about(Some("About Stemma"), None),
                &P::separator(),
                &P::hide(None),
                &P::hide_others(None),
                &P::show_all(None),
                &P::separator(),
                &P::close_window(Some("Close Window")),
                // Only this window: the tray's Quit Stemma stops everything.
                &P::quit(Some("Close Stemma Window")),
            ],
        )?;
        let edit = Submenu::with_items(
            "Edit",
            true,
            &[
                &P::undo(None),
                &P::redo(None),
                &P::separator(),
                &P::cut(None),
                &P::copy(None),
                &P::paste(None),
                &P::select_all(None),
            ],
        )?;
        let window = Submenu::with_items(
            "Window",
            true,
            &[&P::minimize(None), &P::maximize(None), &P::fullscreen(None)],
        )?;
        Menu::with_items(&[&app, &edit, &window])
    };
    build()
        .inspect_err(|e| log_warn!("window", "no menu bar: {e}"))
        .ok()
}

#[cfg(not(target_os = "macos"))]
fn app_menu() -> Option<()> {
    None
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
/// may. The page answers to a one-time listener on loopback (127.0.0.1, reached as `localhost`,
/// the same site as the page, so content blockers see a first-party request) at a random path.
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
        if super::test_mode() {
            println!("passkey page: {address}");
        } else {
            crate::platform::open_url(address.as_str())?;
        }
        std::thread::spawn(move || {
            let until = Instant::now() + WAIT;
            while Instant::now() < until {
                match listener.accept() {
                    Ok((stream, _)) => {
                        if let Some(result) = answer(stream, &secret) {
                            finish(result);
                            return;
                        }
                    }
                    Err(_) => std::thread::sleep(Duration::from_millis(100)),
                }
            }
            log_info!("window", "the passkey page did not answer in time");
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

    #[test]
    fn only_the_pages_own_origin_stays_in_the_window() {
        let page = url::Url::parse("http://localhost:9000/#/projects").unwrap();
        assert!(stays_in_window(
            &page,
            "http://localhost:9000/api/x?download=1"
        ));
        assert!(stays_in_window(&page, "about:blank"));
        assert!(stays_in_window(&page, "blob:http://localhost:9000/abc"));
        assert!(!stays_in_window(&page, "http://localhost:9001/"));
        assert!(!stays_in_window(&page, "https://localhost:9000/"));
        assert!(!stays_in_window(&page, "https://github.com/x/releases"));
        assert!(!stays_in_window(&page, "file:///etc/passwd"));
    }

    #[test]
    fn the_window_opens_only_web_addresses() {
        assert!(web_address("http://127.0.0.1:9000/?t=1").is_some());
        assert!(web_address("https://studio.example.ts.net/").is_some());
        assert!(web_address("file:///Users/x").is_none());
        assert!(web_address("javascript:alert(1)").is_none());
        assert!(web_address("not a url").is_none());
    }
}
