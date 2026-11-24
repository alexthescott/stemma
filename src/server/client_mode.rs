//! Client mode: `stemma serve` on a computer that has no store.
//!
//! A laptop that only syncs folders to a node has no data directory. It still gets the web UI,
//! but only the sync screens and the local API (`/api/local/*`), served on loopback and reachable
//! only with a token that stays on this computer. Nothing here opens or creates a store; a
//! computer that has a store configured never comes this way (a missing drive stays an error).

use super::client_setup::{self, Setup};
use super::{assets, files, local, locality, node_proxy, session};
use crate::client::creds;
use crate::client::URL_FILE;
use axum::extract::{Request, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Redirect, Response};
use axum::Router;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

const COOKIE: &str = "stemma_local";
/// Where the person lands after opening the address.
pub const HOME_PAGE: &str = "/#/folders";

/// The access token for the local UI. A new one for every run of the server: it lives in memory
/// and in the `local-url` file the tray reads, so a restart locks out any address or cookie that
/// leaked (browser history, a backup of the config directory) and the tray simply reads the new one.
pub fn new_token() -> String {
    session::generate_token()
}

#[derive(Clone)]
struct Gate {
    token: Arc<String>,
    port: u16,
}

fn query_param(query: &str, name: &str) -> Option<String> {
    query
        .split('&')
        .filter_map(|p| p.split_once('='))
        .find(|(k, _)| *k == name)
        .map(|(_, v)| v.to_owned())
}

impl Gate {
    fn host_ok(&self, headers: &HeaderMap) -> bool {
        super::locality::host_is_loopback_on(headers, self.port)
    }

    fn authorized(&self, headers: &HeaderMap) -> bool {
        session::cookie_value(headers, COOKIE)
            .is_some_and(|c| session::secrets_equal(c, &self.token))
    }
}

/// Keeps other sites and other computers out: only a loopback host name (stops DNS rebinding),
/// only with the token cookie, and changes only from our own page (a custom header a cross-site
/// form cannot send, and a same-host `Origin` when the browser sends one).
async fn gate(State(g): State<Gate>, req: Request, next: Next) -> Response {
    if !g.host_ok(req.headers()) {
        return (StatusCode::FORBIDDEN, "wrong host").into_response();
    }
    if req.uri().path() == "/healthz" {
        return "ok".into_response();
    }
    // Opening the address with the token trades it for a cookie and lands on the page.
    if req.uri().path() == "/" {
        if let Some(t) = req.uri().query().and_then(|q| query_param(q, "t")) {
            if session::secrets_equal(&t, &g.token) {
                let cookie = format!("{COOKIE}={}; HttpOnly; SameSite=Strict; Path=/", g.token);
                return ([(header::SET_COOKIE, cookie)], Redirect::to(HOME_PAGE)).into_response();
            }
        }
    }
    if !g.authorized(req.headers()) {
        return (
            StatusCode::UNAUTHORIZED,
            "This page needs the address that `stemma serve` printed, or the one the menu bar icon opens.",
        )
            .into_response();
    }
    let changes = !matches!(*req.method(), Method::GET | Method::HEAD);
    if changes {
        let own_page = req
            .headers()
            .get("x-stemma-local")
            .is_some_and(|v| v == "1");
        let origin_ok = req
            .headers()
            .get(header::ORIGIN)
            .and_then(|o| o.to_str().ok())
            .is_none_or(|o| {
                let host = req
                    .headers()
                    .get(header::HOST)
                    .and_then(|h| h.to_str().ok());
                o.split_once("://").map(|(_, h)| h) == host
            });
        if !own_page || !origin_ok {
            return (StatusCode::FORBIDDEN, "refused: not from this page").into_response();
        }
    }
    next.run(req).await
}

/// Headers for every response. Whatever comes back under `/api/` is a node's answer or a person's
/// file, shown on the origin that can change this computer's folders, so it gets the same sandbox
/// a node gives its stored files. The policy is set here, never taken from the node.
async fn safe_headers(req: Request, next: Next) -> Response {
    let is_api = req.uri().path().starts_with("/api/");
    let mut res = next.run(req).await;
    let h = res.headers_mut();
    if is_api {
        let content_type = h
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        let (csp, frame) = files::file_policy(content_type);
        h.insert(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static(csp),
        );
        h.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static(frame));
    }
    session::set_baseline_headers(h, is_api);
    res
}

/// The main app asks for the signed-in user's theme here. With no accounts there is none, so it
/// gets an empty script and the browser's own light or dark setting applies.
async fn no_theme() -> impl IntoResponse {
    ([(header::CONTENT_TYPE, "text/javascript")], "")
}

/// This server keeps the node's listings and previews on disk itself, so a service worker in the
/// browser would only keep them twice. A browser that asks for one is told there is none.
async fn no_service_worker() -> StatusCode {
    StatusCode::NOT_FOUND
}

/// Answered here, never by the node: this page is on this computer and has no store of its own,
/// whether or not a node is reachable.
async fn instance() -> Response {
    let body = locality::Instance {
        kind: locality::Kind::Client,
        store: false,
        local_folders: true,
        node: None,
    };
    ([(header::CACHE_CONTROL, "no-store")], axum::Json(body)).into_response()
}

pub fn router(
    cfg: PathBuf,
    cache: Option<PathBuf>,
    token: String,
    port: u16,
    setup: Setup,
) -> Router {
    let nodes = Arc::new(node_proxy::Nodes::new(cfg.clone(), cache));
    let state = local::LocalState::new(cfg);
    state.start_looking();
    let gate_state = Gate {
        token: Arc::new(token),
        port,
    };
    Router::new()
        .merge(local::routes(state))
        .merge(node_proxy::local_routes(nodes.clone()))
        .merge(client_setup::routes(setup))
        .merge(node_proxy::proxy_routes(nodes))
        .route("/api/instance", axum::routing::get(instance))
        .route("/theme.js", axum::routing::get(no_theme))
        .route("/sw.js", axum::routing::get(no_service_worker))
        .fallback(assets::serve_asset)
        .layer(middleware::from_fn_with_state(gate_state, gate))
        .layer(middleware::from_fn(safe_headers))
        .layer(middleware::from_fn(super::request_log::log_requests))
}

/// The line printed at startup. It carries no access token: the log is readable by anyone who
/// can read the file, so the token goes only to the owner-only URL file.
fn open_message(addr: &SocketAddr) -> String {
    format!("Open: http://{addr}/ (the tray opens it with the access token)")
}

/// Binds on loopback and serves until Ctrl-C, or until first-run setup has made a store (the
/// caller then starts the real server; see `Setup::created`).
pub async fn serve(
    cfg: PathBuf,
    bind: SocketAddr,
    setup: Setup,
) -> Result<(), Box<dyn std::error::Error>> {
    let token = new_token();
    let listener = tokio::net::TcpListener::bind(bind).await?;
    let addr = listener.local_addr()?;
    log_info!(
        "serve",
        "{} {} (sync only, no store on this computer) listening on http://{addr}",
        crate::APP_NAME,
        env!("CARGO_PKG_VERSION")
    );
    // The log is not private: the token goes only to the owner-only URL file the tray reads,
    // never to stdout.
    let url = format!("{}/?t={token}", crate::client::status::local_web_url(addr));
    log_info!("serve", "{}", open_message(&addr));
    // The tray opens this address; it is only good while this runs.
    creds::write_private(&cfg, URL_FILE, &url)?;
    let app = router(
        cfg.clone(),
        creds::cache_dir(),
        token,
        addr.port(),
        setup.clone(),
    );
    super::serve_on(listener, app, super::HEADER_READ_TIMEOUT, async {
        tokio::select! {
            () = crate::platform::shutdown_signal() => log_info!("serve", "shutting down"),
            () = setup.store_created() => log_info!("serve", "a store was created here; starting it"),
        }
    })
    .await;
    let _ = std::fs::remove_file(cfg.join(URL_FILE));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use tower::ServiceExt;

    fn app() -> (Router, String, tempfile::TempDir) {
        let cfg = tempfile::tempdir().unwrap();
        let token = new_token();
        (
            router(
                cfg.path().to_path_buf(),
                None,
                token.clone(),
                9,
                Setup::new(cfg.path().join("config.toml")),
            ),
            token,
            cfg,
        )
    }

    fn req(
        method: &str,
        uri: &str,
        host: &str,
        extra: &[(&str, &str)],
    ) -> axum::http::Request<Body> {
        let mut b = axum::http::Request::builder()
            .method(method)
            .uri(uri)
            .header("host", host);
        for (k, v) in extra {
            b = b.header(*k, *v);
        }
        b.body(Body::empty()).unwrap()
    }

    /// The tray's event stream is behind the same token as the rest of the local API.
    #[tokio::test]
    async fn the_event_stream_needs_the_token_and_says_hello_first() {
        let (app, token, _cfg) = app();
        let refused = app
            .clone()
            .oneshot(req("GET", "/api/local/events", "127.0.0.1:9", &[]))
            .await
            .unwrap();
        assert_eq!(refused.status(), StatusCode::UNAUTHORIZED);
        let cookie = format!("{COOKIE}={token}");
        let res = app
            .oneshot(req(
                "GET",
                "/api/local/events",
                "127.0.0.1:9",
                &[("cookie", &cookie)],
            ))
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        assert_eq!(
            res.headers().get(header::CONTENT_TYPE).unwrap(),
            "text/event-stream"
        );
        let mut body = res.into_body().into_data_stream();
        use tokio_stream::StreamExt;
        let first = body.next().await.unwrap().unwrap();
        assert!(String::from_utf8_lossy(&first).starts_with("event: hello"));
    }

    /// Regression: the startup log printed `?t=<token>`, which left a usable login in a log file.
    #[test]
    fn startup_log_line_has_no_token() {
        let addr: SocketAddr = "127.0.0.1:8080".parse().unwrap();
        let line = open_message(&addr);
        assert!(!line.contains("?t="), "token leaked into log: {line}");
        assert!(line.contains("http://127.0.0.1:8080/"));
    }

    #[test]
    fn every_run_gets_its_own_token() {
        let (a, b) = (new_token(), new_token());
        assert_eq!(a.len(), 64);
        assert_ne!(a, b);
    }

    /// The page asks what it is before anything else. With no node signed in every other `/api/`
    /// call is a 503, so this one must be answered here and never forwarded.
    #[tokio::test]
    async fn the_page_learns_it_is_a_client_without_a_node() {
        let (app, token, _c) = app();
        let cookie = format!("{COOKIE}={token}");
        let r = app
            .oneshot(req(
                "GET",
                "/api/instance",
                "localhost:9",
                &[("cookie", &cookie)],
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::OK);
        assert_eq!(r.headers()[header::CACHE_CONTROL], "no-store");
        let body = http_body_util::BodyExt::collect(r.into_body())
            .await
            .unwrap()
            .to_bytes();
        let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(
            v,
            serde_json::json!({"kind": "client", "store": false, "local_folders": true})
        );
    }

    #[tokio::test]
    async fn only_loopback_host_names_are_answered() {
        let (app, token, _c) = app();
        let cookie = format!("{COOKIE}={token}");
        for host in ["evil.example", "127.0.0.1:80", "stemma.local:9"] {
            let r = app
                .clone()
                .oneshot(req(
                    "GET",
                    "/api/local/overview",
                    host,
                    &[("cookie", &cookie)],
                ))
                .await
                .unwrap();
            assert_eq!(r.status(), StatusCode::FORBIDDEN, "{host}");
        }
        let ok = app
            .oneshot(req(
                "GET",
                "/api/local/overview",
                "localhost:9",
                &[("cookie", &cookie)],
            ))
            .await
            .unwrap();
        assert_eq!(ok.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn nothing_but_healthz_works_without_the_token() {
        let (app, _t, _c) = app();
        for path in ["/api/local/overview", "/local.html", "/style.css"] {
            let r = app
                .clone()
                .oneshot(req("GET", path, "127.0.0.1:9", &[]))
                .await
                .unwrap();
            assert_eq!(r.status(), StatusCode::UNAUTHORIZED, "{path}");
        }
        let h = app
            .oneshot(req("GET", "/healthz", "127.0.0.1:9", &[]))
            .await
            .unwrap();
        assert_eq!(h.status(), StatusCode::OK);
    }

    /// A node that answers everything with a script page and asks for no protection.
    fn hostile_node() -> String {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            for mut sock in listener.incoming().flatten() {
                let mut buf = [0u8; 4096];
                let _ = sock.read(&mut buf);
                let body = "<script>alert(1)</script>";
                let _ = write!(
                    sock,
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\n\
                     Content-Security-Policy: default-src *\r\nContent-Length: {}\r\n\
                     Connection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        format!("http://{addr}")
    }

    #[tokio::test]
    async fn a_nodes_answer_cannot_run_script_on_this_computers_page() {
        let (app, token, cfg) = app();
        let mut signed_in = creds::Credentials::default();
        signed_in.servers.insert(
            hostile_node(),
            creds::Entry {
                user: "ann".into(),
                token: "t".into(),
                device: "d".into(),
                expires_at: u64::MAX,
                ..Default::default()
            },
        );
        creds::save(cfg.path(), &signed_in).unwrap();
        let cookie = format!("{COOKIE}={token}");
        let r = app
            .oneshot(req(
                "GET",
                "/api/projects/x/file?path=evil.html",
                "127.0.0.1:9",
                &[("cookie", &cookie)],
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::OK);
        let csp = r.headers()[header::CONTENT_SECURITY_POLICY]
            .to_str()
            .unwrap();
        assert!(
            csp.contains("sandbox") && !csp.contains("default-src *"),
            "{csp}"
        );
        assert_eq!(r.headers()[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
        assert_eq!(r.headers()[header::X_FRAME_OPTIONS], "DENY");
    }

    #[tokio::test]
    async fn the_page_itself_gets_the_app_policy_even_when_turned_away() {
        let (app, token, _c) = app();
        let cookie = format!("{COOKIE}={token}");
        let page = app
            .clone()
            .oneshot(req("GET", "/", "127.0.0.1:9", &[("cookie", &cookie)]))
            .await
            .unwrap();
        let csp = page.headers()[header::CONTENT_SECURITY_POLICY]
            .to_str()
            .unwrap();
        assert!(csp.contains("script-src 'self'"), "{csp}");
        let refused = app
            .oneshot(req("GET", "/api/local/overview", "evil.example", &[]))
            .await
            .unwrap();
        assert_eq!(refused.status(), StatusCode::FORBIDDEN);
        assert!(refused
            .headers()
            .contains_key(header::CONTENT_SECURITY_POLICY));
    }

    #[tokio::test]
    async fn no_service_worker_is_offered() {
        let (app, token, _c) = app();
        let cookie = format!("{COOKIE}={token}");
        let r = app
            .oneshot(req("GET", "/sw.js", "127.0.0.1:9", &[("cookie", &cookie)]))
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn the_address_with_the_token_sets_a_cookie_and_wrong_tokens_do_not() {
        let (app, token, _c) = app();
        let r = app
            .clone()
            .oneshot(req("GET", &format!("/?t={token}"), "127.0.0.1:9", &[]))
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::SEE_OTHER);
        let set = r.headers()[header::SET_COOKIE].to_str().unwrap();
        assert!(
            set.contains(&token) && set.contains("HttpOnly") && set.contains("SameSite=Strict")
        );
        let bad = app
            .oneshot(req("GET", "/?t=nope", "127.0.0.1:9", &[]))
            .await
            .unwrap();
        assert_eq!(bad.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn changes_need_our_own_page_and_a_matching_origin() {
        let (app, token, _c) = app();
        let cookie = format!("{COOKIE}={token}");
        let post = |extra: &[(&str, &str)]| {
            let mut all = vec![("cookie", cookie.as_str())];
            all.extend_from_slice(extra);
            req("POST", "/api/local/unfollow", "127.0.0.1:9", &all)
        };
        // No marker header: refused before the handler.
        let r = app.clone().oneshot(post(&[])).await.unwrap();
        assert_eq!(r.status(), StatusCode::FORBIDDEN);
        // A page on another site: refused even with the marker.
        let r = app
            .clone()
            .oneshot(post(&[
                ("x-stemma-local", "1"),
                ("origin", "http://evil.example"),
            ]))
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::FORBIDDEN);
        // Our own page gets through to the handler (which rejects the empty body, not the gate).
        let r = app
            .oneshot(post(&[
                ("x-stemma-local", "1"),
                ("origin", "http://127.0.0.1:9"),
            ]))
            .await
            .unwrap();
        assert_ne!(r.status(), StatusCode::FORBIDDEN);
        assert_ne!(r.status(), StatusCode::UNAUTHORIZED);
    }
}
