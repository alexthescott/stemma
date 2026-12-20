use super::*;
use crate::model::Manifest;
use crate::repo::testkit::by;
use crate::repo::{DataDir, Repo};
use axum::body::Body;
use axum::http::{HeaderMap, StatusCode};
use axum::http::{Method, Request};
use axum::Router;
use http_body_util::BodyExt;
use serde_json::json;
use serde_json::Value;
use tempfile::TempDir;
use tower::ServiceExt;

pub const USER: &str = "alex";
pub const PASSWORD: &str = "correct horse battery";

pub struct Env {
    pub _dir: TempDir,
    pub dd: DataDir,
    pub app: Router,
    pub state: AppState,
}

impl Env {
    /// The same store served again with other options (or after editing its config).
    pub fn with_options(self, opts: ServeOptions) -> Env {
        let dd = DataDir::open(self.dd.root()).unwrap();
        let state = AppState::new(&dd, opts).unwrap();
        Env {
            _dir: self._dir,
            dd,
            app: router(state.clone()),
            state,
        }
    }

    /// Logs in as the admin, at a browser on this computer that has confirmed with a passkey, so
    /// changes to this computer's settings go through. `webauthn_tests` covers the real check.
    pub async fn admin(&self) -> (String, String) {
        let (cookie, csrf) = login(&self.app).await;
        self.state.mark_confirmed(&csrf);
        (cookie, csrf)
    }
}

/// The admin owns every project `setup` made; use [`env_private`] when membership is the point.
pub fn env_with(setup: impl FnOnce(&mut Repo)) -> Env {
    env_build(setup, true)
}

/// Like [`env_with`] but nobody is made an owner: projects belong only to whoever `setup`
/// gave them to, admin or not.
pub fn env_private(setup: impl FnOnce(&mut Repo)) -> Env {
    env_build(setup, false)
}

fn env_build(setup: impl FnOnce(&mut Repo), admin_owns_all: bool) -> Env {
    let dir = TempDir::new().unwrap();
    let dd = DataDir::init(&dir.path().join("store")).unwrap();
    {
        let mut repo = Repo::open(&dd).unwrap();
        repo.create_user(USER, &auth::hash_password(PASSWORD).unwrap())
            .unwrap();
        let admin = repo.user_by_name(USER).unwrap().unwrap().id;
        setup(&mut repo);
        if admin_owns_all {
            for p in repo.projects().unwrap() {
                repo.set_member_by_id(p.id, admin, crate::repo::Access::Owner)
                    .unwrap();
            }
        }
    }
    let state = AppState::new(&dd, ServeOptions::default()).unwrap();
    Env {
        _dir: dir,
        dd,
        app: router(state.clone()),
        state,
    }
}

pub fn env() -> Env {
    env_with(|_| {})
}

pub struct Reply {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: Vec<u8>,
}

impl Reply {
    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.body)
            .unwrap_or_else(|_| panic!("not json: {:?}", String::from_utf8_lossy(&self.body)))
    }
    pub fn header(&self, name: &str) -> &str {
        self.headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
    }
}

#[derive(Default)]
pub struct Req<'a> {
    pub cookie: Option<&'a str>,
    pub csrf: Option<&'a str>,
    pub json: Option<Value>,
    pub extra: Vec<(&'static str, String)>,
    /// Raw request body (uploads); sent as application/octet-stream.
    pub raw: Option<Vec<u8>>,
    /// The `Host` header; `localhost` when unset.
    pub host: Option<&'a str>,
    /// Where the connection comes from; loopback (a browser on this computer) when unset.
    pub from: Option<std::net::SocketAddr>,
}

pub async fn send(app: &Router, method: Method, uri: &str, req: Req<'_>) -> Reply {
    let mut b = Request::builder()
        .method(method)
        .uri(uri)
        .header("host", req.host.unwrap_or("localhost"))
        .extension(axum::extract::ConnectInfo(req.from.unwrap_or_else(|| {
            std::net::SocketAddr::from(([127, 0, 0, 1], 50000))
        })));
    if let Some(c) = req.cookie {
        b = b.header("cookie", format!("{}={c}", session::COOKIE_NAME));
    }
    if let Some(t) = req.csrf {
        b = b.header("x-csrf-token", t);
    }
    for (k, v) in &req.extra {
        b = b.header(*k, v);
    }
    let body = match (req.json, req.raw) {
        (Some(j), _) => {
            b = b.header("content-type", "application/json");
            Body::from(j.to_string())
        }
        (None, Some(raw)) => {
            b = b.header("content-type", "application/octet-stream");
            Body::from(raw)
        }
        (None, None) => Body::empty(),
    };
    let res = app.clone().oneshot(b.body(body).unwrap()).await.unwrap();
    let (parts, body) = res.into_parts();
    Reply {
        status: parts.status,
        headers: parts.headers,
        body: body.collect().await.unwrap().to_bytes().to_vec(),
    }
}

pub async fn get(app: &Router, uri: &str, cookie: &str) -> Reply {
    send(
        app,
        Method::GET,
        uri,
        Req {
            cookie: Some(cookie),
            ..Default::default()
        },
    )
    .await
}

/// [`get`] that says the browser already holds `etag`.
pub async fn get_if_none_match(app: &Router, uri: &str, cookie: &str, etag: &str) -> Reply {
    send(
        app,
        Method::GET,
        uri,
        Req {
            cookie: Some(cookie),
            extra: vec![("if-none-match", etag.to_owned())],
            ..Default::default()
        },
    )
    .await
}

pub async fn post(app: &Router, uri: &str, cookie: &str, csrf: &str, json: Value) -> Reply {
    send(
        app,
        Method::POST,
        uri,
        Req {
            cookie: Some(cookie),
            csrf: Some(csrf),
            json: Some(json),
            ..Default::default()
        },
    )
    .await
}

/// A JSON POST with no session: logins, setup, sign-in ceremonies.
pub async fn post_anon(app: &Router, uri: &str, json: Value) -> Reply {
    send(
        app,
        Method::POST,
        uri,
        Req {
            json: Some(json),
            ..Default::default()
        },
    )
    .await
}

pub async fn delete_as(app: &Router, uri: &str, cookie: &str, csrf: &str) -> Reply {
    send(
        app,
        Method::DELETE,
        uri,
        Req {
            cookie: Some(cookie),
            csrf: Some(csrf),
            ..Default::default()
        },
    )
    .await
}

/// A raw body (an upload) sent in a session.
pub async fn send_bytes(
    app: &Router,
    method: Method,
    uri: &str,
    cookie: &str,
    csrf: &str,
    data: Vec<u8>,
) -> Reply {
    send(
        app,
        method,
        uri,
        Req {
            cookie: Some(cookie),
            csrf: Some(csrf),
            raw: Some(data),
            ..Default::default()
        },
    )
    .await
}

/// Sends one file into upload session `id`.
pub async fn put_upload_file(
    app: &Router,
    id: &str,
    path: &str,
    data: &[u8],
    cookie: &str,
    csrf: &str,
) -> Reply {
    send_bytes(
        app,
        Method::PUT,
        &format!(
            "/api/uploads/{id}/file?path={}",
            crate::net::http::enc(path)
        ),
        cookie,
        csrf,
        data.to_vec(),
    )
    .await
}

/// The session cookie a reply set.
pub fn cookie_of(r: &Reply) -> String {
    r.headers
        .get_all("set-cookie")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .find_map(|c| c.strip_prefix("stemma_session="))
        .and_then(|s| s.split(';').next())
        .unwrap()
        .to_owned()
}

/// The reply to a login attempt, whatever it is.
pub async fn try_login(app: &Router, name: &str, password: &str) -> Reply {
    post_anon(
        app,
        "/api/login",
        json!({"name": name, "password": password}),
    )
    .await
}

/// Logs in and returns `(session cookie value, csrf token)`.
pub async fn login_as(app: &Router, name: &str, password: &str) -> (String, String) {
    let r = try_login(app, name, password).await;
    assert_eq!(
        r.status,
        StatusCode::OK,
        "login {name}: {:?}",
        String::from_utf8_lossy(&r.body)
    );
    (cookie_of(&r), r.json()["csrf"].as_str().unwrap().to_owned())
}

/// Logs in as the admin and returns `(session cookie value, csrf token)`.
pub async fn login(app: &Router) -> (String, String) {
    login_as(app, USER, PASSWORD).await
}

#[tokio::test]
async fn api_requires_login() {
    let e = env();
    let r = send(&e.app, Method::GET, "/api/me", Req::default()).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    let r = get(&e.app, "/api/me", "not-a-real-token").await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn static_page_served_with_security_headers() {
    let e = env();
    let r = send(&e.app, Method::GET, "/", Req::default()).await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.header("content-type").starts_with("text/html"));
    assert_eq!(r.header("x-content-type-options"), "nosniff");
    assert_eq!(r.header("x-frame-options"), "DENY");
    assert!(r
        .header("content-security-policy")
        .contains("script-src 'self'"));
    assert_eq!(
        send(&e.app, Method::GET, "/nope.txt", Req::default())
            .await
            .status,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn malformed_api_bodies_get_a_generic_error_not_serde_text() {
    let e = env();
    for body in [json!({"name": USER}), json!({"name": 5, "password": []})] {
        let r = post_anon(&e.app, "/api/login", body).await;
        assert!(r.status.is_client_error(), "{}", r.status);
        assert_eq!(r.json()["error"], "invalid request body");
        let text = String::from_utf8_lossy(&r.body).to_lowercase();
        assert!(
            !text.contains("field") && !text.contains("password"),
            "{text}"
        );
    }
}

#[tokio::test]
async fn malformed_share_link_requests_get_a_generic_error_too() {
    let e = env();
    let check = |r: &Reply| {
        assert!(r.status.is_client_error(), "{}", r.status);
        assert_eq!(r.json()["error"], "invalid request body");
        let text = String::from_utf8_lossy(&r.body).to_lowercase();
        for w in ["field", "password", "serde", "deserialize"] {
            assert!(!text.contains(w), "{text}");
        }
    };
    for body in [json!({"wrong": 1}), json!({"password": 123})] {
        check(&post_anon(&e.app, "/s/0000/unlock", body).await);
    }
    let raw = Req {
        raw: Some(b"x".to_vec()),
        ..Default::default()
    };
    check(&send(&e.app, Method::POST, "/s/0000/unlock", raw).await);
    let r = send(&e.app, Method::GET, "/s/0000/info?u=a&u=b", Req::default()).await;
    assert!(!String::from_utf8_lossy(&r.body).contains("field"));
    assert_eq!(r.header("cache-control"), "no-store");
}

#[tokio::test]
async fn pages_carry_a_permissions_policy() {
    let e = env();
    let r = send(&e.app, Method::GET, "/", Req::default()).await;
    assert!(r.header("permissions-policy").contains("camera=()"));
}

#[tokio::test]
async fn login_session_and_logout_flow() {
    let e = env();
    let r = post_anon(
        &e.app,
        "/api/login",
        json!({"name": USER, "password": PASSWORD}),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    let cookie = r.header("set-cookie").to_owned();
    assert!(
        cookie.contains("HttpOnly")
            && cookie.contains("SameSite=Lax")
            && !cookie.contains("Secure")
    );

    let (token, csrf) = login(&e.app).await;
    let me = get(&e.app, "/api/me", &token).await;
    assert_eq!(me.status, StatusCode::OK);
    assert_eq!(me.json()["user"], "alex");
    assert_eq!(me.json()["csrf"], csrf);

    let denied = send(
        &e.app,
        Method::POST,
        "/api/logout",
        Req {
            cookie: Some(&token),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(denied.status, StatusCode::FORBIDDEN);
    let wrong = send(
        &e.app,
        Method::POST,
        "/api/logout",
        Req {
            cookie: Some(&token),
            csrf: Some("bad"),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(wrong.status, StatusCode::FORBIDDEN);
    assert_eq!(
        get(&e.app, "/api/me", &token).await.status,
        StatusCode::OK,
        "still logged in"
    );

    let ok = send(
        &e.app,
        Method::POST,
        "/api/logout",
        Req {
            cookie: Some(&token),
            csrf: Some(&csrf),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(ok.status, StatusCode::OK);
    assert!(ok.header("set-cookie").contains("Max-Age=0"));
    assert_eq!(
        get(&e.app, "/api/me", &token).await.status,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn bad_credentials_rejected_identically() {
    let e = env();
    for (name, pw) in [(USER, "wrong password"), ("nobody", PASSWORD)] {
        let r = post_anon(&e.app, "/api/login", json!({"name": name, "password": pw})).await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED);
        assert_eq!(r.json()["error"], "invalid name or password");
        assert!(r.headers.get("set-cookie").is_none());
    }
}

#[tokio::test]
async fn cross_site_login_refused() {
    let e = env();
    let r = send(
        &e.app,
        Method::POST,
        "/api/login",
        Req {
            json: Some(json!({"name": USER, "password": PASSWORD})),
            extra: vec![("origin", "http://evil.example".into())],
            ..Default::default()
        },
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn login_is_rate_limited() {
    let e = env();
    for _ in 0..5 {
        let r = post_anon(
            &e.app,
            "/api/login",
            json!({"name": USER, "password": "nope"}),
        )
        .await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    }
    let r = post_anon(
        &e.app,
        "/api/login",
        json!({"name": USER, "password": PASSWORD}),
    )
    .await;
    assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS);
    assert!(r.header("retry-after").parse::<u64>().unwrap() > 0);
}

#[tokio::test]
async fn secure_cookie_behind_https_proxy() {
    let e = env();
    let r = send(
        &e.app,
        Method::POST,
        "/api/login",
        Req {
            json: Some(json!({"name": USER, "password": PASSWORD})),
            extra: vec![("x-forwarded-proto", "https".into())],
            ..Default::default()
        },
    )
    .await;
    assert!(r.header("set-cookie").contains("; Secure"));
}

use crate::model::ManifestEntry;
use crate::repo::MAIN_LINE;
use crate::store::ingest_reader;

pub fn pseudo_random(len: usize, mut seed: u64) -> Vec<u8> {
    let mut v = Vec::with_capacity(len + 8);
    while v.len() < len {
        seed ^= seed >> 12;
        seed ^= seed << 25;
        seed ^= seed >> 27;
        v.extend_from_slice(&seed.wrapping_mul(0x2545F4914F6CDD1D).to_le_bytes());
    }
    v.truncate(len);
    v
}

pub fn sample_files() -> Vec<(&'static str, Vec<u8>)> {
    vec![
        ("song.wav", pseudo_random(3 * 1024 * 1024 + 123, 7)),
        ("notes.txt", b"hello notes".to_vec()),
        ("evil.html", b"<script>alert(1)</script>".to_vec()),
        (
            "logo.svg",
            b"<svg xmlns='http://www.w3.org/2000/svg'><script>alert(1)</script></svg>".to_vec(),
        ),
        ("empty.bin", Vec::new()),
        ("dir/\u{fc}n\u{ef}.txt", b"unicode name".to_vec()),
        ("session.als", b"project file".to_vec()),
    ]
}

pub fn commit_samples(repo: &mut Repo, project: &str, files: &[(&str, Vec<u8>)]) {
    let entries = files
        .iter()
        .map(|(path, data)| {
            let rec = ingest_reader(repo.blobs(), &data[..]).unwrap();
            ManifestEntry {
                path: (*path).into(),
                size: rec.size,
                executable: false,
                file_hash: rec.file_hash,
                chunks: rec.chunks,
            }
        })
        .collect();
    let m = Manifest::new(entries).unwrap();
    let pid = repo.create_project(project).unwrap();
    repo.commit(pid, MAIN_LINE, &m, by("Alex", "first take"))
        .unwrap();
}

fn album_env() -> Env {
    env_with(|r| commit_samples(r, "album", &sample_files()))
}

fn file_url(path: &str) -> String {
    format!(
        "/api/projects/album/file?path={}",
        path.replace('/', "%2F").replace(' ', "%20")
    )
}

fn expected(path: &str) -> Vec<u8> {
    sample_files()
        .into_iter()
        .find(|(p, _)| *p == path)
        .unwrap()
        .1
}

#[tokio::test]
async fn project_endpoints_list_detail_log_tree() {
    let e = album_env();
    let (tok, _) = login(&e.app).await;

    let list = get(&e.app, "/api/projects", &tok).await.json();
    assert_eq!(list["projects"][0]["name"], "album");

    let detail = get(&e.app, "/api/projects/album", &tok).await.json();
    assert_eq!(detail["lines"][0]["name"], "main");
    let head = detail["lines"][0]["head"].as_str().unwrap().to_owned();

    let log = get(&e.app, "/api/projects/album/log", &tok).await.json();
    assert_eq!(log["snapshots"][0]["id"], head.as_str());
    assert_eq!(log["snapshots"][0]["message"], "first take");
    // `all` asks for the whole graph; for a one-line project that is the same history.
    let graph = get(&e.app, "/api/projects/album/log?all=1", &tok)
        .await
        .json();
    assert_eq!(graph["snapshots"], log["snapshots"]);
    assert_eq!(
        get(&e.app, "/api/projects/nope/log?all=1", &tok)
            .await
            .status,
        StatusCode::NOT_FOUND
    );

    let tree = get(&e.app, "/api/projects/album/tree?ref=main", &tok)
        .await
        .json();
    assert_eq!(tree["snapshot"], head.as_str());
    let first = get(&e.app, "/api/projects/album/tree?ref=main", &tok).await;
    let etag = first.header("etag").to_owned();
    assert_eq!(etag, format!("\"tree-{head}\""));
    let again = get_if_none_match(&e.app, "/api/projects/album/tree?ref=main", &tok, &etag).await;
    assert_eq!(again.status, StatusCode::NOT_MODIFIED);
    assert_empty!(again.body);
    let entries = tree["entries"].as_array().unwrap();
    assert_eq!(entries.len(), sample_files().len());
    let wav = entries.iter().find(|e| e["path"] == "song.wav").unwrap();
    assert_eq!(
        (wav["kind"].as_str(), wav["size"].as_u64()),
        (Some("audio"), Some(3 * 1024 * 1024 + 123))
    );

    let by_id = get(
        &e.app,
        &format!("/api/projects/album/tree?ref={}", &head[..10]),
        &tok,
    )
    .await;
    assert_eq!(by_id.status, StatusCode::OK);
    assert_eq!(
        get(&e.app, "/api/projects/nope", &tok).await.status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        get(&e.app, "/api/projects/album/tree?ref=zzzzzz", &tok)
            .await
            .status,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn file_download_is_byte_exact_with_safe_headers() {
    let e = album_env();
    let (tok, _) = login(&e.app).await;
    for (path, data) in sample_files() {
        let r = get(&e.app, &file_url(path), &tok).await;
        assert_eq!(r.status, StatusCode::OK, "{path}");
        assert!(r.body == data, "{path}: body differs");
        assert_eq!(r.header("content-length"), data.len().to_string());
        assert_eq!(r.header("accept-ranges"), "bytes");
        assert_eq!(r.header("x-content-type-options"), "nosniff");
        assert!(r.header("content-security-policy").contains("sandbox"));
    }
}

#[tokio::test]
async fn content_types_and_dispositions() {
    let e = album_env();
    let (tok, _) = login(&e.app).await;
    let wav = get(&e.app, &file_url("song.wav"), &tok).await;
    assert_eq!(wav.header("content-type"), "audio/wav");
    assert!(wav.header("content-disposition").starts_with("inline;"));

    let html = get(&e.app, &file_url("evil.html"), &tok).await;
    assert_eq!(html.header("content-type"), "text/plain; charset=utf-8");
    let svg = get(&e.app, &file_url("logo.svg"), &tok).await;
    assert_eq!(svg.header("content-type"), "image/svg+xml");
    assert!(svg.header("content-security-policy").contains("sandbox"));

    assert!(get(&e.app, &file_url("session.als"), &tok)
        .await
        .header("content-disposition")
        .starts_with("attachment;"));
    let forced = get(
        &e.app,
        &format!("{}&download=1", file_url("notes.txt")),
        &tok,
    )
    .await;
    assert!(forced
        .header("content-disposition")
        .starts_with("attachment;"));
    let uni = get(&e.app, &file_url("dir/\u{fc}n\u{ef}.txt"), &tok).await;
    assert!(uni
        .header("content-disposition")
        .contains("filename*=UTF-8''%C3%BCn%C3%AF.txt"));
}

#[tokio::test]
async fn pdfs_are_inline_and_framable_only_by_the_app() {
    let pdf = b"%PDF-1.4\n%%EOF\n".to_vec();
    let e = env_with(|r| commit_samples(r, "album", &[("liner notes.pdf", pdf.clone())]));
    let (tok, _) = login(&e.app).await;
    let r = get(&e.app, &file_url("liner notes.pdf"), &tok).await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.body == pdf);
    assert_eq!(r.header("content-type"), "application/pdf");
    assert!(r.header("content-disposition").starts_with("inline;"));
    assert_eq!(r.header("x-frame-options"), "SAMEORIGIN");
    let csp = r.header("content-security-policy");
    assert!(csp.contains("frame-ancestors 'self'") && csp.contains("default-src 'none'"));
    let e = album_env();
    let (tok, _) = login(&e.app).await;
    let svg = get(&e.app, &file_url("logo.svg"), &tok).await;
    assert_eq!(svg.header("x-frame-options"), "DENY");
    assert!(svg
        .header("content-security-policy")
        .contains("frame-ancestors 'none'"));
}

#[tokio::test]
async fn range_requests_slice_across_chunk_boundaries() {
    let e = album_env();
    let (tok, _) = login(&e.app).await;
    let data = expected("song.wav");
    let n = data.len() as u64;
    let cases: Vec<(String, u64, u64)> = vec![
        ("bytes=0-0".into(), 0, 0),
        ("bytes=0-99".into(), 0, 99),
        ("bytes=100-199".into(), 100, 199),
        ("bytes=1000000-2500000".into(), 1_000_000, 2_500_000), // spans several chunks
        ("bytes=3000000-".into(), 3_000_000, n - 1),
        ("bytes=-500".into(), n - 500, n - 1),
        (format!("bytes={}-{}", n - 1, n + 1000), n - 1, n - 1),
    ];
    for (header, a, b) in cases {
        let r = send(
            &e.app,
            Method::GET,
            &file_url("song.wav"),
            Req {
                cookie: Some(&tok),
                extra: vec![("range", header.clone())],
                ..Default::default()
            },
        )
        .await;
        assert_eq!(r.status, StatusCode::PARTIAL_CONTENT, "{header}");
        assert_eq!(
            r.header("content-range"),
            format!("bytes {a}-{b}/{n}"),
            "{header}"
        );
        assert_eq!(r.header("content-length"), (b - a + 1).to_string());
        assert!(
            r.body == data[usize::try_from(a).unwrap()..=usize::try_from(b).unwrap()],
            "{header}: wrong bytes"
        );
    }
}

#[tokio::test]
async fn unsatisfiable_range_is_416() {
    let e = album_env();
    let (tok, _) = login(&e.app).await;
    let n = expected("song.wav").len();
    let r = send(
        &e.app,
        Method::GET,
        &file_url("song.wav"),
        Req {
            cookie: Some(&tok),
            extra: vec![("range", format!("bytes={n}-"))],
            ..Default::default()
        },
    )
    .await;
    assert_eq!(r.status, StatusCode::RANGE_NOT_SATISFIABLE);
    assert_eq!(r.header("content-range"), format!("bytes */{n}"));
}

#[tokio::test]
async fn etag_gives_304() {
    let e = album_env();
    let (tok, _) = login(&e.app).await;
    let first = get(&e.app, &file_url("notes.txt"), &tok).await;
    let etag = first.header("etag").to_owned();
    assert_not_empty!(etag);
    let again = get_if_none_match(&e.app, &file_url("notes.txt"), &tok, &etag).await;
    assert_eq!(again.status, StatusCode::NOT_MODIFIED);
    assert_empty!(again.body);
}

#[tokio::test]
async fn paths_are_manifest_lookups_never_filesystem_paths() {
    let e = album_env();
    let (tok, _) = login(&e.app).await;
    for bad in [
        "../meta.db",
        "..%2F..%2Fmeta.db",
        "/etc/passwd",
        "dir/../notes.txt",
        "nope.txt",
        "",
    ] {
        let r = get(
            &e.app,
            &format!("/api/projects/album/file?path={bad}"),
            &tok,
        )
        .await;
        assert_eq!(r.status, StatusCode::NOT_FOUND, "{bad:?}");
    }
}

#[tokio::test]
async fn missing_chunk_is_503_not_a_crash() {
    let e = album_env();
    let (tok, _) = login(&e.app).await;
    let repo = Repo::open(&e.dd).unwrap();
    let pid = repo.project_id("album").unwrap();
    let snap = repo.resolve(pid, "main").unwrap();
    let chunk = repo
        .manifest_of(&snap)
        .unwrap()
        .entries()
        .iter()
        .find(|x| x.path == "notes.txt")
        .unwrap()
        .chunks[0];
    repo.blobs().delete(&chunk).unwrap();
    let r = get(&e.app, &file_url("notes.txt"), &tok).await;
    assert_eq!(r.status, StatusCode::SERVICE_UNAVAILABLE);
}

#[tokio::test]
async fn zip_contains_every_file_byte_exact() {
    use std::io::Read;
    let e = album_env();
    let (tok, _) = login(&e.app).await;
    let r = get(&e.app, "/api/projects/album/zip?ref=main", &tok).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.header("content-type"), "application/zip");
    assert!(r.header("content-disposition").starts_with("attachment;"));

    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(r.body)).unwrap();
    assert_eq!(archive.len(), sample_files().len());
    for (path, data) in sample_files() {
        let mut f = archive
            .by_name(path)
            .unwrap_or_else(|_| panic!("{path} missing from zip"));
        let mut got = Vec::new();
        f.read_to_end(&mut got).unwrap();
        assert!(got == data, "{path} differs in zip");
    }
}

#[tokio::test]
async fn a_folder_zip_holds_only_that_folder_under_its_own_name() {
    use std::io::Read;
    let files: Vec<(&str, Vec<u8>)> = vec![
        ("a/b/c.txt", b"c".to_vec()),
        ("a/b/d/e.txt", b"e".to_vec()),
        ("a/z.txt", b"z".to_vec()),
        ("ab/x.txt", b"x".to_vec()), // shares the text "a" but is another folder
        ("top.txt", b"t".to_vec()),
    ];
    let e = env_with(|r| commit_samples(r, "album", &files));
    let (tok, _) = login(&e.app).await;
    let r = get(&e.app, "/api/projects/album/zip?ref=main&path=a%2Fb", &tok).await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(
        r.header("content-disposition").contains("album-b-"),
        "{}",
        r.header("content-disposition")
    );
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(r.body)).unwrap();
    let mut names: Vec<String> = archive
        .file_names()
        .map(|n| n.unwrap().into_owned())
        .collect();
    names.sort();
    assert_eq!(names, ["b/c.txt", "b/d/e.txt"]);
    let mut got = String::new();
    archive
        .by_name("b/d/e.txt")
        .unwrap()
        .read_to_string(&mut got)
        .unwrap();
    assert_eq!(got, "e");

    let r = get(&e.app, "/api/projects/album/zip?ref=main&path=a%2F", &tok).await;
    let archive = zip::ZipArchive::new(std::io::Cursor::new(r.body)).unwrap();
    let mut names: Vec<_> = archive
        .file_names()
        .map(|n| n.unwrap().into_owned())
        .collect();
    names.sort();
    assert_eq!(names, ["a/b/c.txt", "a/b/d/e.txt", "a/z.txt"]);
}

#[tokio::test]
async fn a_folder_zip_refuses_paths_that_are_not_folders_of_that_version() {
    let e = album_env();
    let (tok, _) = login(&e.app).await;
    let zip = |path: &str| format!("/api/projects/album/zip?ref=main&path={path}");
    for (path, want) in [
        ("nope", StatusCode::NOT_FOUND),
        ("song.wav", StatusCode::NOT_FOUND), // a file, not a folder
        ("di", StatusCode::NOT_FOUND),       // only part of a folder's name
        ("..%2Fdir", StatusCode::BAD_REQUEST),
        ("dir%2F..%2Fdir", StatusCode::BAD_REQUEST),
        ("dir%5Cx", StatusCode::BAD_REQUEST),
        ("", StatusCode::BAD_REQUEST),
        ("%2F", StatusCode::BAD_REQUEST),
    ] {
        assert_eq!(get(&e.app, &zip(path), &tok).await.status, want, "{path:?}");
    }
    assert_eq!(get(&e.app, &zip("dir"), &tok).await.status, StatusCode::OK);
}

#[tokio::test]
async fn write_endpoints_need_csrf_and_work_with_it() {
    let e = album_env();
    let (tok, csrf) = login(&e.app).await;

    let no_csrf = send(
        &e.app,
        Method::POST,
        "/api/projects/album/fork-line",
        Req {
            cookie: Some(&tok),
            json: Some(json!({"from": "main", "line": "alt"})),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(no_csrf.status, StatusCode::FORBIDDEN);
    let detail = get(&e.app, "/api/projects/album", &tok).await.json();
    assert_eq!(detail["lines"].as_array().unwrap().len(), 1);

    let before = Repo::open(&e.dd).unwrap().blobs().list().unwrap().len();
    let line = post(
        &e.app,
        "/api/projects/album/fork-line",
        &tok,
        &csrf,
        json!({"from": "main", "line": "alt"}),
    )
    .await;
    assert_eq!(line.status, StatusCode::OK);
    assert_eq!(
        Repo::open(&e.dd).unwrap().blobs().list().unwrap().len(),
        before,
        "fork copies nothing"
    );
    let dup = post(
        &e.app,
        "/api/projects/album/fork-line",
        &tok,
        &csrf,
        json!({"from": "main", "line": "alt"}),
    )
    .await;
    assert_eq!(dup.status, StatusCode::CONFLICT);
    let detail = get(&e.app, "/api/projects/album", &tok).await.json();
    assert_eq!(detail["lines"].as_array().unwrap().len(), 2);

    let created = post(
        &e.app,
        "/api/projects",
        &tok,
        &csrf,
        json!({"name": "new one"}),
    )
    .await;
    assert_eq!(created.status, StatusCode::OK);
    let bad = post(&e.app, "/api/projects", &tok, &csrf, json!({"name": " "})).await;
    assert_eq!(bad.status, StatusCode::BAD_REQUEST);
    for name in ["a/b", "a\\b"] {
        let r = post(
            &e.app,
            "/api/projects",
            &tok,
            &csrf,
            json!({ "name": name }),
        )
        .await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{name:?}");
    }
}

#[tokio::test]
async fn nfd_paths_find_the_nfc_file() {
    let e = env_with(|r| commit_samples(r, "album", &[("caf\u{e9}.txt", b"x".to_vec())]));
    let (tok, _) = login(&e.app).await;
    let nfc = get(&e.app, "/api/projects/album/file?path=caf%C3%A9.txt", &tok).await;
    let nfd = get(&e.app, "/api/projects/album/file?path=cafe%CC%81.txt", &tok).await;
    assert_eq!(nfc.status, StatusCode::OK);
    assert_eq!(nfd.status, StatusCode::OK);
    assert_eq!(nfd.body, nfc.body);
}

#[tokio::test]
async fn file_endpoints_require_login() {
    let e = album_env();
    for uri in [
        file_url("notes.txt"),
        "/api/projects/album/zip".to_owned(),
        "/api/projects".to_owned(),
    ] {
        let r = send(&e.app, Method::GET, &uri, Req::default()).await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED, "{uri}");
    }
}

use std::time::Duration;

/// Polls a preview URL until it stops answering 202 (pending).
pub async fn settled(app: &Router, uri: &str, tok: &str) -> Reply {
    for _ in 0..200 {
        let r = get(app, uri, tok).await;
        if r.status != StatusCode::ACCEPTED {
            return r;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("preview never settled: {uri}");
}

pub fn preview_url(path: &str, kind: &str) -> String {
    format!("/api/projects/media/preview?path={path}&kind={kind}")
}

pub fn png_bytes(w: u32, h: u32) -> Vec<u8> {
    let img = image::RgbImage::from_fn(w, h, |x, y| {
        image::Rgb([(x % 251) as u8, (y % 241) as u8, 128])
    });
    let mut out = std::io::Cursor::new(Vec::new());
    img.write_to(&mut out, image::ImageFormat::Png).unwrap();
    out.into_inner()
}

pub fn media_env(extra: Vec<(&'static str, Vec<u8>)>) -> Env {
    let mut files = vec![
        ("cover.png", png_bytes(1200, 600)),
        ("bad.png", b"this is not a png".to_vec()),
        ("notes.txt", b"hello".to_vec()),
        ("session.als", b"als".to_vec()),
    ];
    files.extend(extra);
    env_with(move |r| commit_samples(r, "media", &files))
}

#[tokio::test]
async fn image_thumbnails_are_generated_cached_and_regenerated() {
    let e = media_env(vec![]);
    let (tok, _) = login(&e.app).await;

    let t256 = settled(&e.app, &preview_url("cover.png", "thumb256"), &tok).await;
    assert_eq!(t256.status, StatusCode::OK);
    assert_eq!(t256.header("content-type"), "image/jpeg");
    let img = image::load_from_memory(&t256.body).unwrap();
    assert_eq!((img.width(), img.height()), (256, 128));

    let t1024 = settled(&e.app, &preview_url("cover.png", "thumb1024"), &tok).await;
    let img = image::load_from_memory(&t1024.body).unwrap();
    assert_eq!((img.width(), img.height()), (1024, 512));

    let repo = Repo::open(&e.dd).unwrap();
    let pid = repo.project_id("media").unwrap();
    let snap = repo.resolve(pid, "main").unwrap();
    let hash = repo
        .manifest_of(&snap)
        .unwrap()
        .entries()
        .iter()
        .find(|x| x.path == "cover.png")
        .unwrap()
        .file_hash;
    assert_eq!(
        repo.preview_get(&hash, "thumb256").unwrap().unwrap().0,
        "ok"
    );
    let again = get(&e.app, &preview_url("cover.png", "thumb256"), &tok).await;
    assert_eq!(again.status, StatusCode::OK);
    let part = send(
        &e.app,
        Method::GET,
        &preview_url("cover.png", "thumb256"),
        Req {
            cookie: Some(&tok),
            extra: vec![("range", "bytes=0-9".into())],
            ..Default::default()
        },
    )
    .await;
    assert_eq!(part.status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(part.body, t256.body[..10]);

    // previews/ is disposable: wipe it and the next request regenerates.
    std::fs::remove_dir_all(e.dd.previews_dir()).unwrap();
    std::fs::create_dir_all(e.dd.previews_dir()).unwrap();
    let regenerated = settled(&e.app, &preview_url("cover.png", "thumb256"), &tok).await;
    assert_eq!(regenerated.status, StatusCode::OK);
    assert_eq!(regenerated.body, t256.body);
}

#[tokio::test]
async fn failed_previews_are_recorded_and_not_retried_automatically() {
    crate::logging::capture();
    let e = media_env(vec![]);
    let (tok, _) = login(&e.app).await;
    let url = preview_url("bad.png", "thumb256");

    let first = settled(&e.app, &url, &tok).await;
    assert_eq!(first.status, StatusCode::FAILED_DEPENDENCY);
    assert_eq!(first.json()["status"], "failed");

    for _ in 0..3 {
        let r = get(&e.app, &url, &tok).await;
        assert_eq!(r.status, StatusCode::FAILED_DEPENDENCY);
    }
    // The worker logged the failure when it happened; the page asking again is not news.
    let lines = crate::logging::captured();
    assert!(
        !lines.iter().any(|l| l.contains("/preview → 424")),
        "a known failed preview is not logged on every request: {lines:#?}"
    );
    let repo = Repo::open(&e.dd).unwrap();
    let pid = repo.project_id("media").unwrap();
    let snap = repo.resolve(pid, "main").unwrap();
    let hash = repo
        .manifest_of(&snap)
        .unwrap()
        .entries()
        .iter()
        .find(|x| x.path == "bad.png")
        .unwrap()
        .file_hash;
    assert_eq!(
        repo.preview_get(&hash, "thumb256").unwrap().unwrap().0,
        "failed"
    );

    let retry = get(&e.app, &format!("{url}&retry=1"), &tok).await;
    assert_eq!(retry.status, StatusCode::ACCEPTED);
    assert_eq!(
        settled(&e.app, &url, &tok).await.status,
        StatusCode::FAILED_DEPENDENCY
    );
}

#[tokio::test]
async fn unsupported_and_invalid_preview_requests() {
    let e = media_env(vec![]);
    let (tok, _) = login(&e.app).await;
    for (path, kind) in [
        ("notes.txt", "thumb256"),
        ("session.als", "waveform"),
        ("cover.png", "waveform"),
        ("notes.txt", "audio"),
    ] {
        let r = get(&e.app, &preview_url(path, kind), &tok).await;
        assert_eq!(r.status, StatusCode::NOT_FOUND, "{path} {kind}");
        assert_eq!(r.json()["status"], "unsupported");
    }
    assert_eq!(
        get(&e.app, &preview_url("cover.png", "bogus"), &tok)
            .await
            .status,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        get(&e.app, &preview_url("missing.png", "thumb256"), &tok)
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    let anon = send(
        &e.app,
        Method::GET,
        &preview_url("cover.png", "thumb256"),
        Req::default(),
    )
    .await;
    assert_eq!(anon.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn status_reports_ffmpeg_availability() {
    let e = env();
    let (tok, _) = login(&e.app).await;
    let s = get(&e.app, "/api/status", &tok).await.json();
    assert!(s["ffmpeg"].is_boolean() && s["ffprobe"].is_boolean());
    assert_eq!(
        s["ffmpeg"],
        crate::preview::ffmpeg::MediaTools::detect()
            .ffmpeg
            .is_some()
    );
}

#[tokio::test]
async fn audio_waveform_and_proxy_end_to_end() {
    use crate::preview::ffmpeg::{self, MediaTools};
    let Some(bin) = MediaTools::detect().ffmpeg else {
        return;
    };
    let dir = TempDir::new().unwrap();
    let wav = dir.path().join("tone.wav");
    ffmpeg::run(
        &bin,
        &[
            std::ffi::OsStr::new("-f"),
            std::ffi::OsStr::new("lavfi"),
            std::ffi::OsStr::new("-i"),
            std::ffi::OsStr::new("sine=frequency=220:duration=3"),
            wav.as_os_str(),
        ],
        Duration::from_secs(30),
    )
    .unwrap();
    let e = media_env(vec![
        ("stems/tone.wav", std::fs::read(&wav).unwrap()),
        ("loop.mp3", b"not really mp3".to_vec()),
    ]);
    let (tok, csrf) = e.admin().await;
    // Waveforms and playback copies start switched off; this test is about making them.
    let on = post(
        &e.app,
        "/api/storage/previews/settings",
        &tok,
        &csrf,
        json!({"kinds": {"waveform": true, "audio": true}}),
    )
    .await;
    assert_eq!(on.status, StatusCode::OK);

    let wave = settled(&e.app, &preview_url("stems%2Ftone.wav", "waveform"), &tok).await;
    assert_eq!(
        wave.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&wave.body)
    );
    assert_eq!(wave.header("content-type"), "application/json");
    let v = wave.json();
    assert!((v["duration"].as_f64().unwrap() - 3.0).abs() < 0.1);
    assert_not_empty!(v["peaks"].as_array().unwrap());

    let proxy = settled(&e.app, &preview_url("stems%2Ftone.wav", "audio"), &tok).await;
    assert_eq!(proxy.status, StatusCode::OK);
    assert_eq!(proxy.header("content-type"), "audio/mp4");
    assert!(proxy.body.len() > 1000);
    assert_eq!(&proxy.body[4..8], b"ftyp", "valid MP4 container");

    if MediaTools::detect().ffprobe.is_some() {
        let meta = settled(&e.app, &preview_url("stems%2Ftone.wav", "meta"), &tok).await;
        assert_eq!(meta.status, StatusCode::OK);
        let m = meta.json();
        assert!((m["duration"].as_f64().unwrap() - 3.0).abs() < 0.1);
        assert!(m["sample_rate"].as_f64().unwrap() > 0.0);
    }

    // Browser-friendly formats get a waveform but no proxy.
    let r = get(&e.app, &preview_url("loop.mp3", "audio"), &tok).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn audio_cover_is_extracted_when_embedded_and_failed_when_not() {
    use crate::preview::ffmpeg::{self, MediaTools};
    let Some(bin) = MediaTools::detect().ffmpeg else {
        return;
    };
    let dir = TempDir::new().unwrap();
    let art = dir.path().join("art.png");
    image::RgbImage::from_fn(64, 64, |x, y| {
        image::Rgb([
            u8::try_from(x * 4).unwrap(),
            u8::try_from(y * 4).unwrap(),
            90,
        ])
    })
    .save(&art)
    .unwrap();
    let os = std::ffi::OsStr::new;
    let (plain, tagged) = (dir.path().join("plain.mp3"), dir.path().join("tagged.mp3"));
    for (out, with_art) in [(&plain, false), (&tagged, true)] {
        let mut args = vec![os("-f"), os("lavfi"), os("-i"), os("sine=duration=1")];
        if with_art {
            args.extend([
                os("-i"),
                art.as_os_str(),
                os("-map"),
                os("0:a"),
                os("-map"),
                os("1:v"),
            ]);
            args.extend([os("-c:v"), os("mjpeg"), os("-id3v2_version"), os("3")]);
        }
        args.push(out.as_os_str());
        if ffmpeg::run(&bin, &args, Duration::from_secs(30)).is_err() {
            return; // this ffmpeg has no mp3 encoder
        }
    }
    let e = media_env(vec![
        ("tagged.mp3", std::fs::read(&tagged).unwrap()),
        ("plain.mp3", std::fs::read(&plain).unwrap()),
    ]);
    let (tok, _) = login(&e.app).await;
    let cover = settled(&e.app, &preview_url("tagged.mp3", "cover"), &tok).await;
    assert_eq!(cover.status, StatusCode::OK);
    assert_eq!(cover.header("content-type"), "image/jpeg");
    let none = settled(&e.app, &preview_url("plain.mp3", "cover"), &tok).await;
    assert_eq!(none.status, StatusCode::FAILED_DEPENDENCY);
}

#[tokio::test]
async fn a_build_s_assets_can_be_kept_for_good_but_only_that_build_s() {
    let e = env();
    let page = send(&e.app, Method::GET, "/", Req::default()).await;
    assert_eq!(page.header("cache-control"), "no-cache");
    let html = String::from_utf8_lossy(&page.body).into_owned();
    let start = html.find("/v/").expect("the page names versioned assets");
    let id = html[start + 3..].split('/').next().unwrap().to_owned();

    let pinned = format!("/v/{id}/app.js");
    assert!(html.contains(&format!("\"{pinned}\"")), "{html}");
    let asset = send(&e.app, Method::GET, &pinned, Req::default()).await;
    assert_eq!(asset.status, StatusCode::OK);
    assert!(asset.header("cache-control").contains("immutable"));
    let plain = send(&e.app, Method::GET, "/app.js", Req::default()).await;
    assert_eq!(asset.body, plain.body);

    let old = send(&e.app, Method::GET, "/v/earlier/app.js", Req::default()).await;
    assert_eq!(old.status, StatusCode::OK);
    assert_eq!(old.header("cache-control"), "no-cache");

    let bad = format!("/v/{id}/../../Cargo.toml");
    assert_eq!(
        send(&e.app, Method::GET, &bad, Req::default()).await.status,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn static_assets_revalidate_with_etag_and_compress_text() {
    let e = env();
    let first = send(&e.app, Method::GET, "/app.js", Req::default()).await;
    assert_eq!(first.status, StatusCode::OK);
    let etag = first.header("etag").to_string();
    assert!(etag.starts_with('"') && etag.len() > 10, "etag: {etag}");
    assert_eq!(first.header("cache-control"), "no-cache");

    let again = send(
        &e.app,
        Method::GET,
        "/app.js",
        Req {
            extra: vec![("if-none-match", etag.clone())],
            ..Default::default()
        },
    )
    .await;
    assert_eq!(again.status, StatusCode::NOT_MODIFIED);
    assert_empty!(again.body);

    let gz = send(
        &e.app,
        Method::GET,
        "/style.css",
        Req {
            extra: vec![("accept-encoding", "gzip".to_string())],
            ..Default::default()
        },
    )
    .await;
    assert_eq!(gz.header("content-encoding"), "gzip");

    let png = send(
        &e.app,
        Method::GET,
        "/dither/d50.png",
        Req {
            extra: vec![("accept-encoding", "gzip".to_string())],
            ..Default::default()
        },
    )
    .await;
    assert_eq!(png.header("content-encoding"), "");
}

#[tokio::test]
async fn the_log_names_refusals_by_route_and_never_holds_secrets() {
    crate::logging::capture();
    let e = album_env();
    let (tok, csrf) = login(&e.app).await;
    let invite = "invite-secret-4f9a1c0d";
    let r = send(
        &e.app,
        Method::GET,
        &format!("/api/invites/{invite}"),
        Req::default(),
    )
    .await;
    assert!(r.status.is_client_error(), "{}", r.status);
    let zip = "/api/projects/album/zip?ref=main&path=nope&t=query-secret-77e1";
    assert_eq!(get(&e.app, zip, &tok).await.status, StatusCode::NOT_FOUND);
    for _ in 0..7 {
        post_anon(
            &e.app,
            "/api/login",
            json!({"name": USER, "password": "wrong-pw-secret-31b"}),
        )
        .await;
    }
    let lines = crate::logging::captured();
    assert!(
        lines.iter().any(|l| l.contains("/api/invites/{token}")),
        "a refusal is logged by its route pattern: {lines:#?}"
    );
    assert!(
        lines.iter().any(
            |l| l.contains("/api/projects/{project}/zip → 404") && l.contains("no such folder")
        ),
        "with the reason: {lines:#?}"
    );
    for secret in [
        PASSWORD,
        &tok,
        &csrf,
        invite,
        "query-secret-77e1",
        "wrong-pw-secret-31b",
    ] {
        assert!(
            !lines.iter().any(|l| l.contains(secret)),
            "{secret:?} reached the log: {lines:#?}"
        );
    }
}

#[tokio::test]
async fn a_files_history_lists_only_versions_that_changed_it() {
    let e = album_env();
    let (tok, _) = login(&e.app).await;
    let count = |r: Reply| r.json()["snapshots"].as_array().unwrap().len();
    let all = count(get(&e.app, "/api/projects/album/log?line=main", &tok).await);
    assert!(all >= 1);
    let some = sample_files()[0].0;
    let one = count(
        get(
            &e.app,
            &format!(
                "/api/projects/album/log?line=main&path={}",
                some.replace('/', "%2F").replace(' ', "%20")
            ),
            &tok,
        )
        .await,
    );
    assert_eq!(one, 1, "the version that added it");
    let none = count(
        get(
            &e.app,
            "/api/projects/album/log?line=main&path=nope.wav",
            &tok,
        )
        .await,
    );
    assert_eq!(none, 0);
}
