//! The node this computer is signed in to, reached through this computer's own web UI.
//!
//! Client mode serves the whole app from this binary, but the app's data (projects, files, people,
//! settings) lives on a node. This module forwards every `/api/*` request, except the local
//! `/api/local/*` ones, to the first reachable node, with that node's device token added as a
//! bearer header. The browser never sees the token, and node session cookies are dropped.
//!
//! Which node is tried first is a preference the person sets (`node-order.toml` in the config
//! directory); the rest follow in sign-in order.
//!
//! Listings and small previews are kept on disk (see [`crate::client::webcache`] for which). While
//! a node answers it is still asked every time, so what it refuses stays refused; what it says is
//! unchanged comes from disk. When no node answers, what was kept is served marked
//! `x-stemma-offline`, and everything else answers 503 with `"offline": true` so the page can say so.

use super::files::client_has;
use crate::client::creds::{self, Entry};
use crate::client::webcache::{self, Class, Entry as KeptEntry, Key, Meta, Store, Writer};
use crate::locks::LockOrRecover;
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
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;
use tokio_stream::StreamExt;

const ORDER_FILE: &str = "node-order.toml";
/// Where the project list used to be kept, before there was a cache folder.
const OLD_PROJECTS_CACHE: &str = "projects-cache.json";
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
/// Addresses no longer signed in to (signed out, or folded into another address of the same node)
/// are left out, so an old address never comes back as a choice.
pub fn load_order(cfg: &Path) -> Vec<String> {
    let signed_in = creds::load(cfg).unwrap_or_default();
    std::fs::read_to_string(cfg.join(ORDER_FILE))
        .ok()
        .and_then(|s| toml::from_str::<OrderFile>(&s).ok())
        .map(|f| f.order)
        .unwrap_or_default()
        .into_iter()
        .filter(|s| signed_in.servers.contains_key(s))
        .collect()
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

/// Agents are built once and reused. A ureq agent keeps its open connections (TLS included) in its
/// own pool, so a new agent per request paid a full handshake to the node every time; over a
/// tailnet that was about half a second per call.
static PROBE_AGENT: OnceLock<ureq::Agent> = OnceLock::new();
static STREAM_AGENT: OnceLock<ureq::Agent> = OnceLock::new();

fn shared_agent(
    cell: &'static OnceLock<ureq::Agent>,
    timeout: Option<Duration>,
) -> &'static ureq::Agent {
    cell.get_or_init(|| agent(timeout))
}

fn answers(server: &str) -> bool {
    matches!(
        shared_agent(&PROBE_AGENT, Some(PROBE_TIMEOUT))
            .get(format!("{server}/healthz"))
            .call(),
        Ok(r) if r.status().as_u16() == 200
    )
}

/// The signed-in address doesn't answer, but another address of the same node does.
fn answers_elsewhere(server: &str, e: &Entry) -> bool {
    crate::client::nodes::reachable(server, e).is_ok_and(|u| u.base != server)
}

/// Which node to use right now. The answer is remembered for [`PROBE_TTL`]; once it is older, the
/// answer already known is still used and a fresh round runs on a background thread, so no request
/// waits on a probe after the first.
pub struct Nodes {
    cfg: PathBuf,
    cache: Option<Arc<Store>>,
    last: Arc<Mutex<Option<Probe>>>,
    refreshing: Arc<AtomicBool>,
}

/// The last round of asking the signed-in nodes, answered or not.
struct Probe {
    at: Instant,
    /// Who was asked. Signing in to another node makes the answer out of date.
    asked: Vec<String>,
    found: Option<String>,
}

/// Asks each node in order and keeps the first that answers.
fn probe(all: &[(String, Entry)]) -> Probe {
    Probe {
        at: Instant::now(),
        asked: all.iter().map(|(s, _)| s.clone()).collect(),
        found: all
            .iter()
            .find(|(s, e)| answers(s) || answers_elsewhere(s, e))
            .map(|(s, _)| s.clone()),
    }
}

impl Nodes {
    /// `cache` is the folder for kept answers; without one, nothing is kept.
    pub fn new(cfg: PathBuf, cache: Option<PathBuf>) -> Self {
        let cache = cache.map(|dir| Arc::new(Store::new(&dir)));
        if let Some(store) = cache.clone() {
            let old = cfg.join(OLD_PROJECTS_CACHE);
            std::thread::spawn(move || {
                let _ = std::fs::remove_file(old);
                store.sweep();
            });
        }
        Self {
            cfg,
            cache,
            last: Arc::new(Mutex::new(None)),
            refreshing: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Forgets the last answer, after the preference changes.
    pub fn forget(&self) {
        *self.last.lock_or_recover() = None;
    }

    /// Starts a background probe unless one is already running.
    fn refresh(&self) {
        if self.refreshing.swap(true, Ordering::AcqRel) {
            return;
        }
        let cfg = self.cfg.clone();
        let last = Arc::clone(&self.last);
        let refreshing = Arc::clone(&self.refreshing);
        std::thread::spawn(move || {
            let fresh = probe(&candidates(&cfg));
            *last.lock_or_recover() = Some(fresh);
            refreshing.store(false, Ordering::Release);
        });
    }

    /// The first node that answers, in preference order, or `None` when none does.
    pub fn pick(&self) -> Option<(String, Entry)> {
        let all = candidates(&self.cfg);
        let asked: Vec<String> = all.iter().map(|(s, _)| s.clone()).collect();
        let known = self
            .last
            .lock_or_recover()
            .as_ref()
            .filter(|p| p.asked == asked)
            .map(|p| (p.found.clone(), p.at.elapsed()));
        let server = match known {
            Some((found, age)) => {
                if age >= PROBE_TTL {
                    self.refresh();
                }
                found?
            }
            None => {
                // Nothing known yet for these nodes: this one round has to be waited for.
                let fresh = probe(&all);
                let found = fresh.found.clone();
                *self.last.lock_or_recover() = Some(fresh);
                found?
            }
        };
        all.into_iter().find(|(s, _)| *s == server)
    }

    /// The node list for the page: each signed-in node, its place in the order, and whether it answers.
    pub fn list(&self) -> Value {
        crate::client::nodes::tidy(&self.cfg);
        let all = candidates(&self.cfg);
        let picked = self.pick().map(|(s, _)| s);
        // All at once: one node that is down would otherwise hold up the whole list.
        let reachable: Vec<bool> = std::thread::scope(|scope| {
            let probes: Vec<_> = all
                .iter()
                .map(|(s, e)| scope.spawn(move || answers(s) || answers_elsewhere(s, e)))
                .collect();
            probes
                .into_iter()
                .map(|p| p.join().unwrap_or(false))
                .collect()
        });
        let rows: Vec<Value> = all
            .iter()
            .zip(reachable)
            .enumerate()
            .map(|(i, ((s, e), reachable))| {
                json!({
                    "server": s,
                    "user": e.user,
                    "rank": i + 1,
                    "in_use": picked.as_deref() == Some(s.as_str()),
                    "reachable": reachable,
                })
            })
            .collect();
        json!({ "nodes": rows, "offline": picked.is_none() })
    }
}

/// The answer for when no node answers: what was kept for this address from any signed-in node,
/// in preference order, or 503. Changes and uncacheable addresses are never answered from disk.
fn offline(nodes: &Nodes, url: &str, class: Class) -> Response {
    let kept = nodes
        .cache
        .as_ref()
        .filter(|_| class != Class::Never)
        .and_then(|store| {
            candidates(&nodes.cfg)
                .iter()
                .find_map(|(server, e)| store.lookup(server, &e.user, url))
        });
    if let Some(mut hit) = kept {
        if let Some(body) = webcache::read_all(&mut hit) {
            let content_type = hit
                .entry
                .content_type
                .unwrap_or_else(|| "application/json".to_owned());
            return (
                StatusCode::OK,
                [
                    (header::CONTENT_TYPE, content_type),
                    // Only true while offline: the browser must ask again next time.
                    (header::CACHE_CONTROL, "no-store".to_owned()),
                    (HeaderName::from_static("x-stemma-offline"), "1".to_owned()),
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

async fn offline_answer(nodes: Arc<Nodes>, url: String, class: Class) -> Response {
    tokio::task::spawn_blocking(move || offline(&nodes, &url, class))
        .await
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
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
    rx: mpsc::Receiver<std::io::Result<Bytes>>,
    cur: Bytes,
}

impl Read for ChanReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        while self.cur.is_empty() {
            match self.rx.blocking_recv() {
                Some(Ok(next)) => self.cur = next,
                // The browser's upload broke off; the node must not take this for a whole body.
                Some(Err(e)) => return Err(e),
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
    /// The signed-in address: what kept answers are filed under.
    server: String,
    /// Where the call goes: the signed-in address, or another address of the same node when
    /// that one doesn't answer (see [`crate::client::nodes::reachable`]).
    via: String,
    token: String,
    method: Method,
    path_and_query: String,
    headers: HeaderMap,
}

/// Where the node's answer goes: its head first, then its body in chunks.
struct Answer {
    head: tokio::sync::oneshot::Sender<Result<Head, String>>,
    chunks: mpsc::Sender<Result<Bytes, std::io::Error>>,
    /// Set when this address may be kept.
    cache: Option<Plan>,
}

/// How one request uses the cache.
struct Plan {
    store: Arc<Store>,
    user: String,
    url: String,
    class: Class,
}

fn header_text(headers: &HeaderMap, name: HeaderName) -> Option<String> {
    headers.get(name)?.to_str().ok().map(str::to_owned)
}

/// Sends a body to the browser, keeping a copy if `copy` is set. The copy is published only when
/// the whole body arrived and the browser stayed for all of it.
fn pump(
    reader: &mut dyn Read,
    chunks: &mpsc::Sender<Result<Bytes, std::io::Error>>,
    mut copy: Option<Writer<'_>>,
    announced: Option<u64>,
) {
    let mut buf = vec![0u8; CHUNK];
    loop {
        match reader.read(&mut buf) {
            Ok(0) => {
                if let Some(w) = copy {
                    w.finish(announced);
                }
                return;
            }
            Ok(n) => {
                if copy.as_mut().is_some_and(|w| !w.write(&buf[..n])) {
                    copy = None;
                }
                if chunks
                    .blocking_send(Ok(Bytes::copy_from_slice(&buf[..n])))
                    .is_err()
                {
                    return;
                }
            }
            Err(e) => {
                let _ = chunks.blocking_send(Err(e));
                return;
            }
        }
    }
}

/// Sends the browser's request to the node, with our token and whichever of the browser's headers
/// are safe to pass on. With `own_validator` the question is about our copy, not the browser's: the
/// browser's validator is left out, and `ours` (the kept copy's, if there is one) is sent instead.
fn send_to_node(
    up: &Upstream,
    url: &str,
    own_validator: bool,
    ours: Option<&str>,
    body_rx: mpsc::Receiver<std::io::Result<Bytes>>,
) -> Result<ureq::http::Response<ureq::Body>, String> {
    let mut b = ureq::http::Request::builder()
        .method(up.method.clone())
        .uri(url)
        .header("authorization", format!("Bearer {}", up.token));
    for name in PASS_ON {
        if own_validator && *name == "if-none-match" {
            continue;
        }
        if let Some(v) = up.headers.get(*name) {
            b = b.header(*name, v);
        }
    }
    if let Some(etag) = ours {
        b = b.header("if-none-match", etag);
    }
    let agent = shared_agent(&STREAM_AGENT, None);
    if matches!(up.method, Method::GET | Method::HEAD | Method::DELETE) {
        let req = b.body(()).map_err(|e| e.to_string())?;
        agent.run(req).map_err(|e| e.to_string())
    } else {
        let mut reader = ChanReader {
            rx: body_rx,
            cur: Bytes::new(),
        };
        let req = b
            .body(ureq::SendBody::from_reader(&mut reader))
            .map_err(|e| e.to_string())?;
        agent.run(req).map_err(|e| e.to_string())
    }
}

/// The node's headers that go on to the browser.
fn headers_for_browser(node: &ureq::http::HeaderMap) -> HeaderMap {
    let mut out = HeaderMap::new();
    for name in PASS_BACK {
        if let Some(v) = node.get(*name) {
            if let (Ok(n), Ok(v)) = (
                HeaderName::from_bytes(name.as_bytes()),
                HeaderValue::from_bytes(v.as_bytes()),
            ) {
                out.insert(n, v);
            }
        }
    }
    out
}

/// The headers of an answer that comes from our copy on disk.
fn headers_of_kept(entry: &KeptEntry, size: u64) -> HeaderMap {
    let mut out = HeaderMap::new();
    let stored = [
        (header::CONTENT_TYPE, entry.content_type.clone()),
        (header::CACHE_CONTROL, entry.cache_control.clone()),
        (header::ETAG, entry.etag.clone()),
        (header::CONTENT_LENGTH, Some(size.to_string())),
    ];
    for (name, value) in stored {
        if let Some(v) = value.and_then(|v| HeaderValue::from_str(&v).ok()) {
            out.insert(name, v);
        }
    }
    out
}

/// A writer to keep this answer, when this address is kept and the answer is worth keeping: a
/// validated address is only useful with an ETag to ask about next time.
fn copy_of_answer<'a>(
    plan: Option<&'a Plan>,
    server: &str,
    status: StatusCode,
    meta: &Meta,
) -> Option<Writer<'a>> {
    let p = plan.filter(|p| {
        status == StatusCode::OK && (p.class == Class::LastReceived || meta.etag.is_some())
    })?;
    let meta = Meta {
        etag: meta.etag.clone().filter(|_| p.class == Class::Validated),
        content_type: meta.content_type.clone(),
        cache_control: meta.cache_control.clone(),
    };
    let key = Key {
        server,
        user: &p.user,
        url: &p.url,
    };
    p.store.writer(key, meta)
}

/// Makes the call to the node on a blocking thread and streams its answer back.
fn call_node(up: Upstream, body_rx: mpsc::Receiver<std::io::Result<Bytes>>, answer: Answer) {
    let Answer {
        head: head_tx,
        chunks: chunk_tx,
        cache: plan,
    } = answer;
    let url = format!("{}{}", up.via, up.path_and_query);
    // With a validated address the question to the node is about our copy, not the browser's:
    // with no copy the node must send a body we can keep, even if the browser has one.
    let validated = plan.as_ref().filter(|p| p.class == Class::Validated);
    let mut hit = validated.and_then(|p| p.store.lookup(&up.server, &p.user, &p.url));
    let ours = hit.as_ref().and_then(|h| h.entry.etag.clone());
    let browser_has_ours = ours.as_deref().is_some_and(|e| client_has(&up.headers, e));
    let own_validator = validated.is_some();
    let mut resp = match send_to_node(&up, &url, own_validator, ours.as_deref(), body_rx) {
        Ok(r) => r,
        Err(e) => {
            let _ = head_tx.send(Err(e));
            return;
        }
    };
    let status = StatusCode::from_u16(resp.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    let out = headers_for_browser(resp.headers());
    if matches!(status.as_u16(), 401 | 403 | 404) {
        if let Some(p) = &plan {
            p.store.forget(&up.server, &p.user, &p.url);
        }
    }
    // Unchanged, and the browser does not have it: the answer comes from disk.
    if status == StatusCode::NOT_MODIFIED && !browser_has_ours {
        if let Some(mut kept) = hit.take() {
            let _ = head_tx.send(Ok(Head {
                status: StatusCode::OK,
                headers: headers_of_kept(&kept.entry, kept.size),
            }));
            pump(&mut kept.file, &chunk_tx, None, None);
            return;
        }
    }
    let announced = header_text(&out, header::CONTENT_LENGTH).and_then(|n| n.parse().ok());
    let meta = Meta {
        etag: header_text(&out, header::ETAG),
        content_type: header_text(&out, header::CONTENT_TYPE),
        cache_control: header_text(&out, header::CACHE_CONTROL),
    };
    let _ = head_tx.send(Ok(Head {
        status,
        headers: out,
    }));
    let copy = copy_of_answer(plan.as_ref(), &up.server, status, &meta);
    let mut reader = resp.body_mut().as_reader();
    pump(&mut reader, &chunk_tx, copy, announced);
}

/// Whether (and how) an answer to `req` may be kept in the web cache.
fn cache_class(nodes: &Nodes, req: &Request) -> Class {
    if nodes.cache.is_none() {
        return Class::Never;
    }
    webcache::classify(
        req.method() == Method::GET,
        req.headers().contains_key(header::RANGE),
        req.uri().path(),
        req.uri().query(),
    )
}

/// Streams a request body to the blocking call that forwards it, stopping at the first error.
fn relay_body(body: Body) -> mpsc::Receiver<std::io::Result<Bytes>> {
    let (body_tx, body_rx) = mpsc::channel::<std::io::Result<Bytes>>(8);
    let mut data = body.into_data_stream();
    tokio::spawn(async move {
        while let Some(chunk) = data.next().await {
            let failed = chunk.is_err();
            if body_tx
                .send(chunk.map_err(std::io::Error::other))
                .await
                .is_err()
                || failed
            {
                break;
            }
        }
    });
    body_rx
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
    let class = cache_class(&nodes, &req);
    let picked = {
        let n = nodes.clone();
        tokio::task::spawn_blocking(move || n.pick())
            .await
            .ok()
            .flatten()
    };
    let Some((server, entry)) = picked else {
        return offline_answer(nodes, path_and_query, class).await;
    };

    let (parts, body) = req.into_parts();
    let body_rx = relay_body(body);
    let (head_tx, head_rx) = tokio::sync::oneshot::channel();
    let (chunk_tx, chunk_rx) = mpsc::channel::<Result<Bytes, std::io::Error>>(8);
    let plan = nodes
        .cache
        .clone()
        .filter(|_| class != Class::Never)
        .map(|store| Plan {
            store,
            user: entry.user.clone(),
            url: path_and_query.clone(),
            class,
        });
    let url_for_offline = path_and_query.clone();
    let token = entry.token.clone();
    let server_for_call = server.clone();
    let headers = parts.headers.clone();
    tokio::task::spawn_blocking(move || {
        let via = crate::client::nodes::reachable(&server_for_call, &entry)
            .map(|u| u.base)
            .unwrap_or_else(|_| server_for_call.clone());
        call_node(
            Upstream {
                via,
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
                cache: plan,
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
            offline_answer(nodes, url_for_offline, class).await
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
        let mut signed_in = creds::Credentials::default();
        sign_in(d.path(), &mut signed_in, "https://a.example");
        sign_in(d.path(), &mut signed_in, "https://b.example");
        save_order(d.path(), &order).unwrap();
        assert_eq!(load_order(d.path()), order);
    }

    /// An address left in the order after signing out of it (or after it was folded into another
    /// address of the same node) is not offered again.
    #[test]
    fn an_address_no_longer_signed_in_drops_out_of_the_order() {
        let d = tempfile::tempdir().unwrap();
        let mut signed_in = creds::Credentials::default();
        sign_in(d.path(), &mut signed_in, "https://node.example");
        save_order(
            d.path(),
            &[
                "https://node.example".to_owned(),
                "https://mini.tail0.ts.net".to_owned(),
            ],
        )
        .unwrap();
        assert_eq!(
            load_order(d.path()),
            vec!["https://node.example".to_owned()]
        );
    }

    /// A node answering 500 to everything, and how many connections it has had.
    fn broken_node() -> (String, Arc<std::sync::atomic::AtomicUsize>) {
        use std::io::Write;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = hits.clone();
        std::thread::spawn(move || {
            for mut sock in listener.incoming().flatten() {
                counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let mut buf = [0u8; 2048];
                let _ = std::io::Read::read(&mut sock, &mut buf);
                let _ = sock.write_all(
                    b"HTTP/1.1 500 Oops\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                );
            }
        });
        (format!("http://{addr}"), hits)
    }

    fn sign_in(cfg: &Path, creds_so_far: &mut creds::Credentials, server: &str) {
        creds_so_far.servers.insert(
            server.to_owned(),
            Entry {
                user: "ann".into(),
                token: "t".into(),
                device: "d".into(),
                expires_at: u64::MAX,
                ..Default::default()
            },
        );
        creds::save(cfg, creds_so_far).unwrap();
    }

    #[test]
    fn nodes_that_did_not_answer_are_not_asked_again_for_every_request() {
        use std::sync::atomic::Ordering::SeqCst;
        let cfg = tempfile::tempdir().unwrap();
        let (server, hits) = broken_node();
        let mut signed_in = creds::Credentials::default();
        sign_in(cfg.path(), &mut signed_in, &server);
        let nodes = Nodes::new(cfg.path().to_path_buf(), None);
        assert!(nodes.pick().is_none());
        assert!(nodes.pick().is_none());
        assert_eq!(hits.load(SeqCst), 1, "the answer was not remembered");
        nodes.forget();
        assert!(nodes.pick().is_none());
        assert_eq!(hits.load(SeqCst), 2, "forgetting means asking again");
    }

    #[test]
    fn signing_in_to_another_node_does_not_wait_out_the_last_answer() {
        use std::sync::atomic::Ordering::SeqCst;
        let cfg = tempfile::tempdir().unwrap();
        let (first, _) = broken_node();
        let mut signed_in = creds::Credentials::default();
        sign_in(cfg.path(), &mut signed_in, &first);
        let nodes = Nodes::new(cfg.path().to_path_buf(), None);
        assert!(nodes.pick().is_none());
        let (second, hits) = broken_node();
        sign_in(cfg.path(), &mut signed_in, &second);
        assert!(nodes.pick().is_none());
        assert_eq!(hits.load(SeqCst), 1, "the new node was never asked");
    }

    #[test]
    fn an_upload_that_breaks_off_is_an_error_and_not_a_short_body() {
        let (tx, rx) = mpsc::channel(4);
        tx.try_send(Ok(Bytes::from_static(b"abc"))).unwrap();
        tx.try_send(Err(std::io::Error::other("connection lost")))
            .unwrap();
        let mut reader = ChanReader {
            rx,
            cur: Bytes::new(),
        };
        let mut out = Vec::new();
        assert!(reader.read_to_end(&mut out).is_err());
        assert_eq!(out, b"abc");
    }

    #[test]
    fn with_no_signed_in_node_nothing_is_picked() {
        let d = tempfile::tempdir().unwrap();
        assert!(Nodes::new(d.path().to_path_buf(), None).pick().is_none());
    }

    const NODE: &str = "https://node.example";

    /// A computer signed in to one node, with `urls` kept for it.
    fn signed_in(cfg: &Path, cache: &Path, urls: &[&str]) -> Nodes {
        let mut c = creds::Credentials::default();
        c.servers.insert(
            NODE.to_owned(),
            Entry {
                user: "ann".into(),
                token: "t".into(),
                device: "d".into(),
                expires_at: u64::MAX,
                ..Default::default()
            },
        );
        creds::save(cfg, &c).unwrap();
        let store = Store::new(cache);
        for url in urls {
            let key = Key {
                server: NODE,
                user: "ann",
                url,
            };
            let mut w = store.writer(key, Meta::default()).unwrap();
            assert!(w.write(br#"{"kept":true}"#));
            w.finish(None);
        }
        Nodes::new(cfg.to_path_buf(), Some(cache.to_path_buf()))
    }

    #[test]
    fn offline_what_was_kept_is_served_and_says_so() {
        let (cfg, cache) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let tree = "/api/projects/song/tree?ref=main";
        let nodes = signed_in(cfg.path(), cache.path(), &["/api/projects", tree]);
        for (url, class) in [
            ("/api/projects", Class::LastReceived),
            (tree, Class::Validated),
        ] {
            let r = offline(&nodes, url, class);
            assert_eq!(r.status(), StatusCode::OK);
            assert_eq!(r.headers().get("x-stemma-offline").unwrap(), "1");
            assert_eq!(r.headers().get(header::CACHE_CONTROL).unwrap(), "no-store");
        }
    }

    #[test]
    fn offline_anything_not_kept_answers_503_saying_no_node_answers() {
        let (cfg, cache) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let nodes = signed_in(cfg.path(), cache.path(), &["/api/projects"]);
        // Never seen.
        assert_eq!(
            offline(&nodes, "/api/projects/other", Class::LastReceived).status(),
            StatusCode::SERVICE_UNAVAILABLE
        );
        // Changes are never faked from a cache, even at an address that has a kept answer.
        assert_eq!(
            offline(&nodes, "/api/projects", Class::Never).status(),
            StatusCode::SERVICE_UNAVAILABLE
        );
    }

    #[test]
    fn with_no_cache_folder_offline_is_503() {
        let cfg = tempfile::tempdir().unwrap();
        let nodes = Nodes::new(cfg.path().to_path_buf(), None);
        assert_eq!(
            offline(&nodes, "/api/projects", Class::Never).status(),
            StatusCode::SERVICE_UNAVAILABLE
        );
    }

    #[test]
    fn the_old_project_list_file_is_cleared_once_there_is_a_cache() {
        let (cfg, cache) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let old = cfg.path().join(OLD_PROJECTS_CACHE);
        std::fs::write(&old, "{}").unwrap();
        let _nodes = Nodes::new(cfg.path().to_path_buf(), Some(cache.path().to_path_buf()));
        let deadline = Instant::now() + Duration::from_secs(5);
        while old.exists() {
            assert!(Instant::now() < deadline, "not cleared");
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

#[cfg(test)]
mod stale_probe_tests {
    use super::*;
    use std::sync::atomic::Ordering::SeqCst;

    /// A node that answers `/healthz` with 200, and how many connections it has had.
    fn healthy_node() -> (String, Arc<std::sync::atomic::AtomicUsize>) {
        use std::io::Write;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = hits.clone();
        std::thread::spawn(move || {
            for mut sock in listener.incoming().flatten() {
                counted.fetch_add(1, SeqCst);
                let mut buf = [0u8; 2048];
                let _ = std::io::Read::read(&mut sock, &mut buf);
                let _ = sock.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                );
            }
        });
        (format!("http://{addr}"), hits)
    }

    #[test]
    fn an_expired_answer_is_used_at_once_and_refreshed_in_the_background() {
        let cfg = tempfile::tempdir().unwrap();
        let (server, hits) = healthy_node();
        let mut signed_in = creds::Credentials::default();
        signed_in.servers.insert(
            server.clone(),
            Entry {
                user: "ann".into(),
                token: "t".into(),
                device: "d".into(),
                expires_at: u64::MAX,
                ..Default::default()
            },
        );
        creds::save(cfg.path(), &signed_in).unwrap();
        let nodes = Nodes::new(cfg.path().to_path_buf(), None);
        assert_eq!(nodes.pick().map(|(s, _)| s), Some(server.clone()));
        assert_eq!(hits.load(SeqCst), 1);

        // Make the answer old. The next request must still get the node straight away.
        {
            let mut last = nodes.last.lock().unwrap();
            last.as_mut().unwrap().at = Instant::now() - PROBE_TTL - Duration::from_secs(1);
        }
        assert_eq!(nodes.pick().map(|(s, _)| s), Some(server));

        // And a fresh round runs in the background.
        let deadline = Instant::now() + Duration::from_secs(5);
        while hits.load(SeqCst) < 2 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(hits.load(SeqCst), 2, "the background round did not run");
    }
}

#[cfg(test)]
mod answer_headers_tests {
    use super::*;

    #[test]
    fn only_safe_headers_go_back_to_the_browser() {
        let mut node = ureq::http::HeaderMap::new();
        node.insert("content-type", "text/plain".parse().unwrap());
        node.insert("etag", "\"v1\"".parse().unwrap());
        node.insert("set-cookie", "stemma_session=secret".parse().unwrap());
        node.insert("www-authenticate", "Bearer".parse().unwrap());
        let out = headers_for_browser(&node);
        assert_eq!(out.get("content-type").unwrap(), "text/plain");
        assert_eq!(out.get("etag").unwrap(), "\"v1\"");
        assert!(out.get("set-cookie").is_none());
        assert!(out.get("www-authenticate").is_none());
    }

    #[test]
    fn an_answer_from_disk_carries_what_was_kept_and_its_size() {
        let entry: KeptEntry = serde_json::from_str(
            r#"{"etag":"\"v1\"","content_type":"image/png","cache_control":null,"body":"x"}"#,
        )
        .unwrap();
        let out = headers_of_kept(&entry, 42);
        assert_eq!(out.get("content-type").unwrap(), "image/png");
        assert_eq!(out.get("etag").unwrap(), "\"v1\"");
        assert_eq!(out.get("content-length").unwrap(), "42");
        assert!(out.get("cache-control").is_none());
    }
}
