//! The node this computer is signed in to, reached through this computer's own web UI.
//!
//! Client mode serves the whole app from this binary, but the app's data (projects, files, people,
//! settings) lives on a node. This module forwards every `/api/*` request, except the local
//! `/api/local/*` ones, to the first reachable node, with that node's device token added as a
//! bearer header. The browser never sees the token, and node session cookies are dropped.
//!
//! Which node is tried first is a preference the person sets (`node-order.toml` in the config
//! directory); the rest follow in sign-in order. When no node answers, the project list comes from
//! the last one this computer received (marked `x-stemma-offline`), and everything else answers
//! 503 with `"offline": true` so the page can say so.

use crate::client::creds::{self, Entry};
use axum::body::{Body, Bytes};
use axum::extract::{Request, State};
use axum::http::{header, HeaderMap, HeaderName, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;
use tokio_stream::StreamExt;

const ORDER_FILE: &str = "node-order.toml";
const PROJECTS_CACHE: &str = "projects-cache.json";
/// How long a node that answered (or did not) is remembered before it is asked again.
const PROBE_TTL: Duration = Duration::from_secs(20);
const PROBE_TIMEOUT: Duration = Duration::from_secs(3);
const CHUNK: usize = 64 * 1024;

#[derive(Serialize, Deserialize, Default)]
struct OrderFile {
    #[serde(default)]
    order: Vec<String>,
}

/// The preferred order of nodes, as the person set it. Servers not listed follow, in sign-in order.
pub fn load_order(cfg: &Path) -> Vec<String> {
    std::fs::read_to_string(cfg.join(ORDER_FILE))
        .ok()
        .and_then(|s| toml::from_str::<OrderFile>(&s).ok())
        .map(|f| f.order)
        .unwrap_or_default()
}

pub fn save_order(cfg: &Path, order: &[String]) -> std::io::Result<()> {
    let text = toml::to_string(&OrderFile {
        order: order.to_vec(),
    })
    .map_err(std::io::Error::other)?;
    creds::write_private(cfg, ORDER_FILE, &text).map_err(std::io::Error::other)
}

/// Signed-in nodes in the order to try them: the person's preference first, then the rest.
pub fn candidates(cfg: &Path) -> Vec<(String, Entry)> {
    let signed_in = creds::load(cfg).unwrap_or_default();
    let order = load_order(cfg);
    let mut out: Vec<(String, Entry)> = order
        .iter()
        .filter_map(|s| signed_in.servers.get(s).map(|e| (s.clone(), e.clone())))
        .collect();
    for (s, e) in &signed_in.servers {
        if !order.contains(s) {
            out.push((s.clone(), e.clone()));
        }
    }
    out
}

fn agent(timeout: Option<Duration>) -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_global(timeout)
        .timeout_connect(Some(Duration::from_secs(15)))
        .user_agent(format!("stemma/{}", env!("CARGO_PKG_VERSION")))
        .build()
        .into()
}

fn answers(server: &str) -> bool {
    matches!(
        agent(Some(PROBE_TIMEOUT)).get(format!("{server}/healthz")).call(),
        Ok(r) if r.status().as_u16() == 200
    )
}

/// Which node to use right now, remembered for a short while so every request does not probe.
pub struct Nodes {
    cfg: PathBuf,
    last: Mutex<Option<(Instant, Option<String>)>>,
}

impl Nodes {
    pub fn new(cfg: PathBuf) -> Self {
        Self {
            cfg,
            last: Mutex::new(None),
        }
    }

    /// Forgets the last answer, after the preference changes.
    pub fn forget(&self) {
        *self.last.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    /// The first node that answers, in preference order, or `None` when none does.
    pub fn pick(&self) -> Option<(String, Entry)> {
        let found = {
            let last = self.last.lock().unwrap_or_else(|e| e.into_inner());
            match &*last {
                Some((at, server)) if at.elapsed() < PROBE_TTL => server.clone(),
                _ => None,
            }
        };
        let all = candidates(&self.cfg);
        let chosen = match found {
            Some(s) if all.iter().any(|(x, _)| *x == s) => Some(s),
            _ => {
                let s = all.iter().find(|(s, _)| answers(s)).map(|(s, _)| s.clone());
                *self.last.lock().unwrap_or_else(|e| e.into_inner()) =
                    Some((Instant::now(), s.clone()));
                s
            }
        };
        let server = chosen?;
        all.into_iter().find(|(s, _)| *s == server)
    }

    /// The node list for the page: each signed-in node, its place in the order, and whether it answers.
    pub fn list(&self) -> Value {
        let all = candidates(&self.cfg);
        let picked = self.pick().map(|(s, _)| s);
        let rows: Vec<Value> = all
            .iter()
            .enumerate()
            .map(|(i, (s, e))| {
                json!({
                    "server": s,
                    "user": e.user,
                    "rank": i + 1,
                    "in_use": picked.as_deref() == Some(s.as_str()),
                    "reachable": answers(s),
                })
            })
            .collect();
        json!({ "nodes": rows, "offline": picked.is_none() })
    }
}

/// Keeps the projects list from the last time a node answered, for when none does.
fn save_projects(cfg: &Path, server: &str, body: &[u8]) {
    let body = String::from_utf8_lossy(body).into_owned();
    let v = json!({ "server": server, "body": body });
    let _ = creds::write_private(cfg, PROJECTS_CACHE, &v.to_string());
}

fn cached_projects(cfg: &Path) -> Option<Vec<u8>> {
    let text = std::fs::read_to_string(cfg.join(PROJECTS_CACHE)).ok()?;
    let v: Value = serde_json::from_str(&text).ok()?;
    v["body"].as_str().map(|s| s.as_bytes().to_vec())
}

fn offline(cfg: &Path, path: &str, is_get: bool) -> Response {
    if is_get && path == "/api/projects" {
        if let Some(body) = cached_projects(cfg) {
            return (
                StatusCode::OK,
                [
                    (header::CONTENT_TYPE, "application/json"),
                    (HeaderName::from_static("x-stemma-offline"), "1"),
                ],
                body,
            )
                .into_response();
        }
    }
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(json!({
            "error": "no node is reachable from this computer",
            "offline": true,
        })),
    )
        .into_response()
}

/// Headers that are safe to pass from the node to the browser.
const PASS_BACK: &[&str] = &[
    "content-type",
    "content-length",
    "content-range",
    "accept-ranges",
    "content-disposition",
    "etag",
    "last-modified",
    "cache-control",
];

/// Headers the browser may send on to the node. Cookies and the local token are never among them.
const PASS_ON: &[&str] = &[
    "content-type",
    "content-length",
    "accept",
    "range",
    "if-range",
    "if-none-match",
    "if-modified-since",
    "x-upload-content-length",
    "x-upload-offset",
    "upload-offset",
];

/// The request body, pulled from an async channel by the blocking HTTP client.
struct ChanReader {
    rx: mpsc::Receiver<Bytes>,
    cur: Bytes,
}

impl Read for ChanReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        while self.cur.is_empty() {
            match self.rx.blocking_recv() {
                Some(next) => self.cur = next,
                None => return Ok(0),
            }
        }
        let n = buf.len().min(self.cur.len());
        buf[..n].copy_from_slice(&self.cur[..n]);
        self.cur = self.cur.slice(n..);
        Ok(n)
    }
}

/// What the node answered: its status and the headers to pass on.
struct Head {
    status: StatusCode,
    headers: HeaderMap,
}

/// One request to a node, as the browser made it.
struct Upstream {
    server: String,
    token: String,
    method: Method,
    path_and_query: String,
    headers: HeaderMap,
}

/// Where the node's answer goes: its head first, then its body in chunks.
struct Answer {
    head: tokio::sync::oneshot::Sender<Result<Head, String>>,
    chunks: mpsc::Sender<Result<Bytes, std::io::Error>>,
    /// Set for the project list: the whole answer is kept for when no node answers.
    cache: Option<(PathBuf, String)>,
}

/// Makes the call to the node on a blocking thread and streams its answer back.
fn call_node(up: Upstream, body_rx: mpsc::Receiver<Bytes>, answer: Answer) {
    let Upstream {
        server,
        token,
        method,
        path_and_query,
        headers,
    } = up;
    let Answer {
        head: head_tx,
        chunks: chunk_tx,
        cache: cache_projects,
    } = answer;
    let url = format!("{server}{path_and_query}");
    let agent = agent(None);
    let send_headers = |mut b: ureq::http::request::Builder| {
        b = b.header("authorization", format!("Bearer {token}"));
        for name in PASS_ON {
            if let Some(v) = headers.get(*name) {
                b = b.header(*name, v);
            }
        }
        b
    };
    let result = if matches!(method, Method::GET | Method::HEAD | Method::DELETE) {
        let b = send_headers(
            ureq::http::Request::builder()
                .method(method.clone())
                .uri(&url),
        );
        match b.body(()) {
            Ok(req) => agent.run(req).map_err(|e| e.to_string()),
            Err(e) => Err(e.to_string()),
        }
    } else {
        let mut reader = ChanReader {
            rx: body_rx,
            cur: Bytes::new(),
        };
        let b = send_headers(
            ureq::http::Request::builder()
                .method(method.clone())
                .uri(&url),
        );
        match b.body(ureq::SendBody::from_reader(&mut reader)) {
            Ok(req) => agent.run(req).map_err(|e| e.to_string()),
            Err(e) => Err(e.to_string()),
        }
    };
    let mut resp = match result {
        Ok(r) => r,
        Err(e) => {
            let _ = head_tx.send(Err(e));
            return;
        }
    };
    let status = StatusCode::from_u16(resp.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    let mut out = HeaderMap::new();
    for name in PASS_BACK {
        if let Some(v) = resp.headers().get(*name) {
            if let (Ok(n), Ok(v)) = (
                HeaderName::from_bytes(name.as_bytes()),
                HeaderValue::from_bytes(v.as_bytes()),
            ) {
                out.insert(n, v);
            }
        }
    }
    let _ = head_tx.send(Ok(Head {
        status,
        headers: out,
    }));
    let mut reader = resp.body_mut().as_reader();
    if let Some((cfg, server)) = cache_projects.filter(|_| status == StatusCode::OK) {
        let mut all = Vec::new();
        if reader.read_to_end(&mut all).is_ok() {
            save_projects(&cfg, &server, &all);
            let _ = chunk_tx.blocking_send(Ok(Bytes::from(all)));
        }
        return;
    }
    let mut buf = vec![0u8; CHUNK];
    loop {
        match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                if chunk_tx
                    .blocking_send(Ok(Bytes::copy_from_slice(&buf[..n])))
                    .is_err()
                {
                    break;
                }
            }
            Err(e) => {
                let _ = chunk_tx.blocking_send(Err(e));
                break;
            }
        }
    }
}

/// Forwards one request to the first reachable node.
async fn forward(State(nodes): State<Arc<Nodes>>, req: Request) -> Response {
    let path = req.uri().path().to_owned();
    if path == "/api/local" || path.starts_with("/api/local/") {
        return StatusCode::NOT_FOUND.into_response();
    }
    let path_and_query = req
        .uri()
        .path_and_query()
        .map_or_else(|| path.clone(), |pq| pq.as_str().to_owned());
    let method = req.method().clone();
    let is_get = method == Method::GET;
    let cfg = nodes.cfg.clone();
    let picked = {
        let n = nodes.clone();
        tokio::task::spawn_blocking(move || n.pick())
            .await
            .ok()
            .flatten()
    };
    let Some((server, entry)) = picked else {
        return offline(&cfg, &path, is_get);
    };

    let (parts, body) = req.into_parts();
    let (body_tx, body_rx) = mpsc::channel::<Bytes>(8);
    let mut data = body.into_data_stream();
    tokio::spawn(async move {
        while let Some(Ok(chunk)) = data.next().await {
            if body_tx.send(chunk).await.is_err() {
                break;
            }
        }
    });
    let (head_tx, head_rx) = tokio::sync::oneshot::channel();
    let (chunk_tx, chunk_rx) = mpsc::channel::<Result<Bytes, std::io::Error>>(8);
    let cache_projects = (is_get && path == "/api/projects").then(|| (cfg.clone(), server.clone()));
    let token = entry.token.clone();
    let server_for_call = server.clone();
    let headers = parts.headers.clone();
    tokio::task::spawn_blocking(move || {
        call_node(
            Upstream {
                server: server_for_call,
                token,
                method,
                path_and_query,
                headers,
            },
            body_rx,
            Answer {
                head: head_tx,
                chunks: chunk_tx,
                cache: cache_projects,
            },
        );
    });

    match head_rx.await {
        Ok(Ok(head)) => {
            let mut resp = Response::new(Body::from_stream(ReceiverStream::new(chunk_rx)));
            *resp.status_mut() = head.status;
            *resp.headers_mut() = head.headers;
            resp
        }
        _ => {
            // The node stopped answering between the check and the call: say so, and forget it.
            nodes.forget();
            offline(&cfg, &path, is_get)
        }
    }
}

#[derive(Deserialize)]
struct OrderBody {
    order: Vec<String>,
}

async fn get_nodes(State(nodes): State<Arc<Nodes>>) -> Json<Value> {
    let n = nodes.clone();
    Json(
        tokio::task::spawn_blocking(move || n.list())
            .await
            .unwrap_or(Value::Null),
    )
}

async fn put_order(State(nodes): State<Arc<Nodes>>, Json(b): Json<OrderBody>) -> Response {
    let cfg = nodes.cfg.clone();
    let known: Vec<String> = candidates(&cfg).into_iter().map(|(s, _)| s).collect();
    if let Some(unknown) = b.order.iter().find(|s| !known.contains(s)) {
        return (
            StatusCode::BAD_REQUEST,
            format!("{unknown} is not a node this computer is signed in to"),
        )
            .into_response();
    }
    if let Err(e) = save_order(&cfg, &b.order) {
        return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response();
    }
    nodes.forget();
    StatusCode::NO_CONTENT.into_response()
}

/// The node list and the preference, under `/api/local/nodes`. These are local routes.
pub fn local_routes<S>(nodes: Arc<Nodes>) -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    Router::new()
        .route("/api/local/nodes", get(get_nodes))
        .route("/api/local/nodes/order", post(put_order))
        .with_state(nodes)
}

/// Every other `/api` request goes to the node.
pub fn proxy_routes<S>(nodes: Arc<Nodes>) -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    Router::new()
        .route("/api/{*rest}", any(forward))
        .with_state(nodes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_preferred_order_is_kept_across_restarts() {
        let d = tempfile::tempdir().unwrap();
        assert!(load_order(d.path()).is_empty());
        let order = vec![
            "https://b.example".to_owned(),
            "https://a.example".to_owned(),
        ];
        save_order(d.path(), &order).unwrap();
        assert_eq!(load_order(d.path()), order);
    }

    #[test]
    fn with_no_signed_in_node_nothing_is_picked() {
        let d = tempfile::tempdir().unwrap();
        assert!(Nodes::new(d.path().to_path_buf()).pick().is_none());
    }

    #[test]
    fn offline_the_project_list_is_the_last_one_received_and_says_so() {
        let d = tempfile::tempdir().unwrap();
        save_projects(d.path(), "https://node.example", br#"{"projects":[]}"#);
        let r = offline(d.path(), "/api/projects", true);
        assert_eq!(r.status(), StatusCode::OK);
        assert_eq!(r.headers().get("x-stemma-offline").unwrap(), "1");
    }

    #[test]
    fn offline_anything_else_answers_503_saying_no_node_answers() {
        let d = tempfile::tempdir().unwrap();
        assert_eq!(
            offline(d.path(), "/api/storage", true).status(),
            StatusCode::SERVICE_UNAVAILABLE
        );
        // Changes are never faked from a cache.
        assert_eq!(
            offline(d.path(), "/api/projects", false).status(),
            StatusCode::SERVICE_UNAVAILABLE
        );
    }
}
