use super::*;
use axum::body::Body;
use axum::http::{Method, Request};
use http_body_util::BodyExt;
use serde_json::Value;
use tempfile::TempDir;
use tower::ServiceExt;

pub const USER: &str = "alex";
pub const PASSWORD: &str = "correct horse battery";

pub struct Env {
    pub _dir: TempDir,
    pub dd: DataDir,
    pub app: Router,
}

/// Fresh store with one user; `setup` can add projects/snapshots before the server starts.
pub fn env_with(setup: impl FnOnce(&mut Repo)) -> Env {
    let dir = TempDir::new().unwrap();
    let dd = DataDir::init(&dir.path().join("store")).unwrap();
    {
        let mut repo = Repo::open(&dd).unwrap();
        repo.create_user(USER, &auth::hash_password(PASSWORD).unwrap())
            .unwrap();
        setup(&mut repo);
    }
    let app = router(AppState::new(&dd, ServeOptions::default()).unwrap());
    Env { _dir: dir, dd, app }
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
}

pub async fn send(app: &Router, method: Method, uri: &str, req: Req<'_>) -> Reply {
    let mut b = Request::builder()
        .method(method)
        .uri(uri)
        .header("host", "localhost");
    if let Some(c) = req.cookie {
        b = b.header("cookie", format!("{}={c}", session::COOKIE_NAME));
    }
    if let Some(t) = req.csrf {
        b = b.header("x-csrf-token", t);
    }
    for (k, v) in &req.extra {
        b = b.header(*k, v);
    }
    let body = match req.json {
        Some(j) => {
            b = b.header("content-type", "application/json");
            Body::from(j.to_string())
        }
        None => Body::empty(),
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

/// Logs in and returns `(session cookie value, csrf token)`.
pub async fn login(app: &Router) -> (String, String) {
    let r = send(
        app,
        Method::POST,
        "/api/login",
        Req {
            json: Some(json!({"name": USER, "password": PASSWORD})),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(
        r.status,
        StatusCode::OK,
        "{:?}",
        String::from_utf8_lossy(&r.body)
    );
    let set = r.header("set-cookie").to_owned();
    let token = set
        .strip_prefix("stemma_session=")
        .and_then(|s| s.split(';').next())
        .unwrap()
        .to_owned();
    (token, r.json()["csrf"].as_str().unwrap().to_owned())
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
async fn login_session_and_logout_flow() {
    let e = env();
    let r = send(
        &e.app,
        Method::POST,
        "/api/login",
        Req {
            json: Some(json!({"name": USER, "password": PASSWORD})),
            ..Default::default()
        },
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

    // Logout needs the CSRF token...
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

    // ...and with it the session dies server-side.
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
        let r = send(
            &e.app,
            Method::POST,
            "/api/login",
            Req {
                json: Some(json!({"name": name, "password": pw})),
                ..Default::default()
            },
        )
        .await;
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
        let r = send(
            &e.app,
            Method::POST,
            "/api/login",
            Req {
                json: Some(json!({"name": USER, "password": "nope"})),
                ..Default::default()
            },
        )
        .await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    }
    let r = send(
        &e.app,
        Method::POST,
        "/api/login",
        Req {
            json: Some(json!({"name": USER, "password": PASSWORD})),
            ..Default::default()
        },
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
