//! Reaching a node from elsewhere: which addresses it answers at, HTTPS for public ones, whose
//! address a proxy may report, and the passkey that changes to this computer need.

use super::tests::{env, get, login, post, send, Env, Req};
use super::webauthn_tests::{origin, register};
use axum::http::{Method, StatusCode};
use serde_json::{json, Value};
use webauthn_authenticator_rs::softpasskey::SoftPasskey;
use webauthn_authenticator_rs::WebauthnAuthenticator;
use webauthn_rs::prelude::{RequestChallengeResponse, Url};

const LIMIT: &str = "/api/storage/limit";

fn limit_body() -> Value {
    json!({ "limit_bytes": 123_000_000_000u64 })
}

/// The same store with `public_urls` (and anything else) set in its config.toml.
fn public_env(edit: impl FnOnce(&mut crate::repo::StoreConfig)) -> Env {
    let e = env();
    let mut cfg = e.dd.config.clone();
    cfg.public_urls = vec!["https://node.sndbyte.link".to_owned()];
    edit(&mut cfg);
    std::fs::write(
        e.dd.root().join("config.toml"),
        toml::to_string(&cfg).unwrap(),
    )
    .unwrap();
    e.with_options(Default::default())
}

async fn change_limit(
    e: &Env,
    cookie: &str,
    csrf: &str,
    extra: Vec<(&'static str, String)>,
) -> (StatusCode, Value) {
    let r = send(
        &e.app,
        Method::POST,
        LIMIT,
        Req {
            cookie: Some(cookie),
            csrf: Some(csrf),
            json: Some(limit_body()),
            extra,
            ..Default::default()
        },
    )
    .await;
    let body = serde_json::from_slice(&r.body).unwrap_or(Value::Null);
    (r.status, body)
}

/// Runs the passkey check from `at` and returns the finish reply.
async fn confirm_from(
    e: &Env,
    cookie: &str,
    csrf: &str,
    auth: &mut SoftPasskey,
    at: Url,
) -> super::tests::Reply {
    let start = post(
        &e.app,
        "/api/webauthn/confirm/start",
        cookie,
        csrf,
        json!({}),
    )
    .await;
    assert_eq!(start.status, StatusCode::OK, "{:?}", start.json());
    let start = start.json();
    let rcr: RequestChallengeResponse = serde_json::from_value(start["options"].clone()).unwrap();
    let cred = auth
        .do_authentication(at, rcr)
        .expect("authenticator signs");
    post(
        &e.app,
        "/api/webauthn/confirm/finish",
        cookie,
        csrf,
        json!({ "state_id": start["state_id"], "credential": cred }),
    )
    .await
}

// ---- changes to this computer need a localhost passkey ----

#[tokio::test]
async fn changing_this_computer_needs_a_passkey_but_reading_does_not() {
    let e = env();
    let (cookie, csrf) = login(&e.app).await;
    let (status, body) = change_limit(&e, &cookie, &csrf, vec![]).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["needs"], "passkey", "the page knows to ask for one");
    assert_eq!(
        get(&e.app, "/api/storage", &cookie).await.status,
        StatusCode::OK
    );
    assert_eq!(
        get(&e.app, "/api/users", &cookie).await.status,
        StatusCode::OK
    );
    // Every kind of change is covered, not only the storage limit.
    for (method, uri, body) in [
        (
            Method::POST,
            "/api/users",
            json!({"name": "sam", "role": "member"}),
        ),
        (Method::DELETE, "/api/users/nobody", json!({})),
        (
            Method::POST,
            "/api/users/nobody/role",
            json!({"role": "admin"}),
        ),
        (Method::POST, "/api/nodes/invite", json!({})),
        (Method::POST, "/api/storage/previews/clear", json!({})),
        (
            Method::POST,
            "/api/storage/previews/settings",
            json!({"enabled": false}),
        ),
    ] {
        let r = send(
            &e.app,
            method.clone(),
            uri,
            Req {
                cookie: Some(&cookie),
                csrf: Some(&csrf),
                json: Some(body),
                ..Default::default()
            },
        )
        .await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{method} {uri}");
        assert_eq!(r.json()["needs"], "passkey", "{method} {uri}");
    }
}

#[tokio::test]
async fn a_localhost_passkey_unlocks_changes_for_that_session_only() {
    let e = env();
    let (cookie, csrf) = login(&e.app).await;
    // Signed in before the passkey exists: once it does, an admin's password no longer opens a session.
    let (other, other_csrf) = login(&e.app).await;
    let mut auth = SoftPasskey::new(true);
    let r = register(&e.app, &cookie, &csrf, &mut auth, "this mac").await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.json());

    let r = confirm_from(&e, &cookie, &csrf, &mut auth, origin()).await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.json());
    assert_eq!(
        change_limit(&e, &cookie, &csrf, vec![]).await.0,
        StatusCode::OK
    );

    // Another session of the same admin has not confirmed.
    assert_eq!(
        change_limit(&e, &other, &other_csrf, vec![]).await.0,
        StatusCode::FORBIDDEN
    );
}

#[tokio::test]
async fn a_passkey_signed_for_another_origin_does_not_confirm() {
    let e = env();
    let (cookie, csrf) = login(&e.app).await;
    let mut auth = SoftPasskey::new(true);
    register(&e.app, &cookie, &csrf, &mut auth, "this mac").await;
    // The relying party is http://localhost:8080; a signature over any other origin is refused
    // by the server itself, not only by the browser.
    let elsewhere = Url::parse("http://localhost:9999").unwrap();
    let r = confirm_from(&e, &cookie, &csrf, &mut auth, elsewhere).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert_eq!(
        change_limit(&e, &cookie, &csrf, vec![]).await.0,
        StatusCode::FORBIDDEN
    );
}

#[tokio::test]
async fn without_a_passkey_the_page_is_told_to_add_one() {
    let e = env();
    let (cookie, csrf) = login(&e.app).await;
    let r = post(
        &e.app,
        "/api/webauthn/confirm/start",
        &cookie,
        &csrf,
        json!({}),
    )
    .await;
    assert_eq!(r.status, StatusCode::CONFLICT);
}

#[tokio::test]
async fn confirmed_or_not_a_browser_elsewhere_cannot_change_this_computer() {
    let e = env();
    let (cookie, csrf) = e.admin().await;
    for extra in [
        vec![("cf-connecting-ip", "198.51.100.4".to_owned())],
        vec![("x-forwarded-for", "198.51.100.4".to_owned())],
        vec![("origin", "https://node.sndbyte.link".to_owned())],
    ] {
        let (status, body) = change_limit(&e, &cookie, &csrf, extra.clone()).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{extra:?}");
        assert_ne!(
            body["needs"], "passkey",
            "{extra:?}: no passkey can help here"
        );
    }
    // Nor can it start a passkey check.
    let r = send(
        &e.app,
        Method::POST,
        "/api/webauthn/confirm/start",
        Req {
            cookie: Some(&cookie),
            csrf: Some(&csrf),
            json: Some(json!({})),
            host: Some("node.sndbyte.link"),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn members_cannot_confirm() {
    let e = super::tests::env_with(|r| {
        r.create_user_with_role(
            "sam",
            &super::auth::hash_password("sam's long password").unwrap(),
            crate::repo::Role::Member,
        )
        .unwrap();
    });
    let r = send(
        &e.app,
        Method::POST,
        "/api/login",
        Req {
            json: Some(json!({"name": "sam", "password": "sam's long password"})),
            ..Default::default()
        },
    )
    .await;
    let cookie = r
        .header("set-cookie")
        .strip_prefix("stemma_session=")
        .and_then(|s| s.split(';').next())
        .unwrap()
        .to_owned();
    let csrf = r.json()["csrf"].as_str().unwrap().to_owned();
    let r = post(
        &e.app,
        "/api/webauthn/confirm/start",
        &cookie,
        &csrf,
        json!({}),
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
}

// ---- which addresses a public node answers at ----

#[tokio::test]
async fn a_public_node_refuses_names_it_was_not_given() {
    let e = public_env(|_| {});
    for host in ["evil.example", "203.0.113.7:9000", "sndbyte.link"] {
        let r = send(
            &e.app,
            Method::GET,
            "/healthz",
            Req {
                host: Some(host),
                ..Default::default()
            },
        )
        .await;
        assert_eq!(r.status, StatusCode::MISDIRECTED_REQUEST, "{host}");
    }
    for host in ["localhost:9000", "192.168.1.20:9000", "mac-mini.local:9000"] {
        let r = send(
            &e.app,
            Method::GET,
            "/healthz",
            Req {
                host: Some(host),
                ..Default::default()
            },
        )
        .await;
        assert_eq!(r.status, StatusCode::OK, "{host}");
    }
}

#[tokio::test]
async fn the_public_address_is_only_served_over_https() {
    let e = public_env(|_| {});
    let plain = send(
        &e.app,
        Method::GET,
        "/projects?x=1",
        Req {
            host: Some("node.sndbyte.link"),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(plain.status, StatusCode::PERMANENT_REDIRECT);
    assert_eq!(
        plain.header("location"),
        "https://node.sndbyte.link/projects?x=1"
    );

    let login = send(
        &e.app,
        Method::POST,
        "/api/login",
        Req {
            host: Some("node.sndbyte.link"),
            json: Some(json!({"name": super::tests::USER, "password": super::tests::PASSWORD})),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(
        login.status,
        StatusCode::FORBIDDEN,
        "a password never crosses plain HTTP"
    );

    let tls = send(
        &e.app,
        Method::POST,
        "/api/login",
        Req {
            host: Some("node.sndbyte.link"),
            json: Some(json!({"name": super::tests::USER, "password": super::tests::PASSWORD})),
            extra: vec![("x-forwarded-proto", "https".into())],
            ..Default::default()
        },
    )
    .await;
    assert_eq!(tls.status, StatusCode::OK);
    assert!(tls.header("set-cookie").contains("; Secure"));
    let hsts = tls.header("strict-transport-security");
    assert!(hsts.contains("max-age=") && hsts.contains("includeSubDomains"));
}

#[tokio::test]
async fn a_bad_public_url_stops_the_server_from_starting() {
    let e = env();
    let mut cfg = e.dd.config.clone();
    cfg.public_urls = vec!["http://node.sndbyte.link".to_owned()];
    std::fs::write(
        e.dd.root().join("config.toml"),
        toml::to_string(&cfg).unwrap(),
    )
    .unwrap();
    let dd = crate::repo::DataDir::open(e.dd.root()).unwrap();
    let err = super::AppState::new(&dd, Default::default())
        .err()
        .expect("refused");
    assert!(err.to_string().contains("https://"), "{err}");
}

/// The static page on the bare domain (`sndbyte.link`) is the same *site* as the node
/// (`node.sndbyte.link`), so SameSite cookies alone don't keep it out. The session cookie stays
/// with the node's own name, and a change from the sibling page has no CSRF token to send.
#[tokio::test]
async fn a_sibling_page_on_the_bare_domain_gets_neither_the_cookie_nor_a_change() {
    let e = public_env(|_| {});
    let tls = vec![("x-forwarded-proto", "https".to_owned())];
    let r = send(
        &e.app,
        Method::POST,
        "/api/login",
        Req {
            host: Some("node.sndbyte.link"),
            json: Some(json!({"name": super::tests::USER, "password": super::tests::PASSWORD})),
            extra: tls.clone(),
            ..Default::default()
        },
    )
    .await;
    let set = r.header("set-cookie").to_ascii_lowercase();
    assert!(!set.contains("domain="), "host-only cookie: {set}");
    let cookie = set
        .strip_prefix("stemma_session=")
        .and_then(|s| s.split(';').next())
        .unwrap()
        .to_owned();
    let mut sibling = tls.clone();
    sibling.push(("origin", "https://sndbyte.link".to_owned()));
    let r = send(
        &e.app,
        Method::POST,
        "/api/projects",
        Req {
            host: Some("node.sndbyte.link"),
            cookie: Some(&cookie),
            json: Some(json!({"name": "planted"})),
            extra: sibling.clone(),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "no CSRF token, no change");
    let r = send(
        &e.app,
        Method::POST,
        "/api/login",
        Req {
            host: Some("node.sndbyte.link"),
            json: Some(json!({"name": super::tests::USER, "password": super::tests::PASSWORD})),
            extra: sibling,
            ..Default::default()
        },
    )
    .await;
    assert_eq!(
        r.status,
        StatusCode::FORBIDDEN,
        "no signing in from the sibling page"
    );
}

// ---- slow clients ----

/// A client that sends its headers a little at a time is cut off at the deadline instead of
/// holding a connection (and a slot) forever; an ordinary request on the same server works and
/// sees its own address.
#[tokio::test]
async fn a_client_trickling_its_headers_is_cut_off() {
    use std::io::{Read, Write};
    use std::time::{Duration, Instant};
    let app =
        axum::Router::new().route(
            "/who",
            axum::routing::get(
                |axum::extract::ConnectInfo(peer): axum::extract::ConnectInfo<
                    std::net::SocketAddr,
                >| async move { peer.ip().to_string() },
            ),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(super::serve_on(
        listener,
        app,
        Duration::from_millis(300),
        async {
            let _ = stopped.await;
        },
    ));

    let ok = tokio::task::spawn_blocking(move || {
        let mut s = std::net::TcpStream::connect(addr).unwrap();
        s.write_all(b"GET /who HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
            .unwrap();
        let mut out = String::new();
        s.read_to_string(&mut out).unwrap();
        out
    })
    .await
    .unwrap();
    assert!(
        ok.starts_with("HTTP/1.1 200") && ok.ends_with("127.0.0.1"),
        "{ok}"
    );

    let cut = tokio::task::spawn_blocking(move || {
        let mut s = std::net::TcpStream::connect(addr).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        s.write_all(b"GET /who HTTP/1.1\r\nHost: loc").unwrap();
        let start = Instant::now();
        let mut buf = [0u8; 256];
        // The server closes the connection (possibly after a 408) well before our 5 s.
        let _ = s.read(&mut buf);
        start.elapsed()
    })
    .await
    .unwrap();
    assert!(cut < Duration::from_secs(3), "held for {cut:?}");
    let _ = stop.send(());
    server.await.unwrap();
}

// ---- whose address a proxy may report ----

async fn bad_login(e: &Env, n: usize, from: std::net::SocketAddr, visitor: &str) -> StatusCode {
    send(
        &e.app,
        Method::POST,
        "/api/login",
        Req {
            json: Some(json!({"name": format!("nobody{n}"), "password": "wrong password"})),
            extra: vec![("cf-connecting-ip", visitor.to_owned())],
            from: Some(from),
            ..Default::default()
        },
    )
    .await
    .status
}

#[tokio::test]
async fn the_configured_client_ip_header_gives_each_visitor_their_own_limit() {
    let e = public_env(|c| c.client_ip_header = Some("cf-connecting-ip".to_owned()));
    let tunnel = std::net::SocketAddr::from(([127, 0, 0, 1], 50000));
    let mut n = 0;
    while bad_login(&e, n, tunnel, "198.51.100.1").await != StatusCode::TOO_MANY_REQUESTS {
        n += 1;
        assert!(n < 50, "the limiter never tripped");
    }
    // A different visitor through the same tunnel is not locked out with them.
    assert_eq!(
        bad_login(&e, n + 1, tunnel, "198.51.100.2").await,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn the_client_ip_header_is_ignored_from_other_machines() {
    let e = public_env(|c| c.client_ip_header = Some("cf-connecting-ip".to_owned()));
    let lan = std::net::SocketAddr::from(([192, 168, 1, 50], 50000));
    let mut n = 0;
    // Someone on the network varying the header still shares one limit: their own address.
    while bad_login(&e, n, lan, &format!("198.51.100.{n}")).await != StatusCode::TOO_MANY_REQUESTS {
        n += 1;
        assert!(n < 50, "a forged header dodged the limiter");
    }
}

#[tokio::test]
async fn an_invite_points_at_the_address_that_reaches_the_most_people() {
    // Configured tailnet first: the public address still comes first, and an admin at localhost
    // is never handed a localhost link to send to someone else.
    let e = public_env(|c| {
        c.public_urls = vec![
            "https://mini.tail1234.ts.net".to_owned(),
            "https://node.sndbyte.link".to_owned(),
        ];
    });
    let (cookie, csrf) = e.admin().await;
    for (uri, body) in [
        ("/api/users", json!({ "name": "sam" })),
        ("/api/users/sam/invite", json!({})),
    ] {
        let r = send(
            &e.app,
            Method::POST,
            uri,
            Req {
                cookie: Some(&cookie),
                csrf: Some(&csrf),
                json: Some(body),
                host: Some("localhost:9000"),
                ..Default::default()
            },
        )
        .await;
        assert_eq!(
            r.status,
            StatusCode::OK,
            "{uri}: {}",
            String::from_utf8_lossy(&r.body)
        );
        let addrs = r.json()["addresses"].clone();
        assert_eq!(
            addrs[0],
            json!({ "url": "https://node.sndbyte.link", "reach": "internet" }),
            "{uri}"
        );
        assert_eq!(
            addrs[1],
            json!({ "url": "https://mini.tail1234.ts.net", "reach": "tailnet" }),
            "{uri}"
        );
        let last = addrs.as_array().unwrap().last().unwrap().clone();
        assert_eq!(last["reach"], "this-computer", "{uri}");
    }
}

// ---- choosing who can reach this node, from the page ----

/// A store whose server remembers its reach in a user config of its own.
fn reach_env() -> (Env, tempfile::TempDir) {
    let cfg = tempfile::tempdir().unwrap();
    let e = env().with_options(super::ServeOptions {
        user_config: Some(cfg.path().join("config.toml")),
        // A port nothing on this computer serves: whatever `tailscale serve` does here (a real
        // node on 8080, say) is not this test's node.
        passkey_localhost_port: Some(1),
        ..Default::default()
    });
    (e, cfg)
}

#[tokio::test]
async fn a_public_address_chosen_on_the_page_applies_without_a_restart() {
    let (e, cfg) = reach_env();
    let (cookie, csrf) = e.admin().await;
    let r = get(&e.app, "/api/reach", &cookie).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.json()["mode"], "local");
    // A node is a host even when its config was never written (started with --data-dir).
    assert_eq!(r.json()["role"], "host");
    // Any host name is answered while no public address is set.
    async fn elsewhere(e: &Env) -> super::tests::Reply {
        send(
            &e.app,
            Method::GET,
            "/healthz",
            Req {
                host: Some("someone-elses.example.org"),
                ..Default::default()
            },
        )
        .await
    }
    assert_eq!(elsewhere(&e).await.status, StatusCode::OK);

    let r = post(
        &e.app,
        "/api/reach",
        &cookie,
        &csrf,
        json!({ "mode": "public", "public_url": "https://node.example.com/", "client_ip_header": "CF-Connecting-IP" }),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.json());
    let j = r.json();
    assert_eq!(j["mode"], "public");
    assert_eq!(j["public_urls"], json!(["https://node.example.com"]));
    assert!(j["addresses"]
        .as_array()
        .unwrap()
        .contains(&json!("https://node.example.com")));
    // Now only its own names are answered, at once.
    assert_eq!(elsewhere(&e).await.status, StatusCode::MISDIRECTED_REQUEST);
    // Remembered for the next install and start, beside the store.
    let saved = std::fs::read_to_string(cfg.path().join("config.toml")).unwrap();
    assert!(saved.contains("mode = \"public\""), "{saved}");
    let store = std::fs::read_to_string(e.dd.root().join("config.toml")).unwrap();
    assert!(store.contains("cf-connecting-ip"), "{store}");

    // Back to this computer only: the address it added goes.
    let r = post(
        &e.app,
        "/api/reach",
        &cookie,
        &csrf,
        json!({ "mode": "local" }),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.json());
    assert_eq!(r.json()["public_urls"], json!([]));
    assert_eq!(elsewhere(&e).await.status, StatusCode::OK);
}

#[tokio::test]
async fn choosing_reach_needs_a_passkey_and_a_real_address() {
    let (e, _cfg) = reach_env();
    let (cookie, csrf) = login(&e.app).await;
    let r = post(
        &e.app,
        "/api/reach",
        &cookie,
        &csrf,
        json!({ "mode": "local" }),
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    let (cookie, csrf) = e.admin().await;
    for body in [
        json!({ "mode": "public" }),
        json!({ "mode": "public", "public_url": "http://node.example.com" }),
        json!({ "mode": "public", "public_url": "https://node.example.com/a/path" }),
        json!({ "mode": "everywhere" }),
    ] {
        let r = post(&e.app, "/api/reach", &cookie, &csrf, body.clone()).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{body}");
    }
}

#[tokio::test]
async fn admin_mode_is_visible_and_can_be_left() {
    let e = env();
    let (cookie, csrf) = login(&e.app).await;
    let left = |c: String| {
        let app = e.app.clone();
        async move { get(&app, "/api/me", &c).await.json()["admin_mode_secs"].as_u64() }
    };
    assert_eq!(
        left(cookie.clone()).await,
        Some(0),
        "not in it after signing in"
    );

    e.state.mark_confirmed(&csrf);
    let secs = left(cookie.clone()).await.unwrap();
    assert!(
        secs > 0 && secs <= crate::server::state::CONFIRMATION_TTL.as_secs(),
        "{secs}"
    );
    assert_eq!(
        change_limit(&e, &cookie, &csrf, vec![]).await.0,
        StatusCode::OK
    );

    let r = post(
        &e.app,
        "/api/webauthn/confirm/leave",
        &cookie,
        &csrf,
        json!({}),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(left(cookie.clone()).await, Some(0));
    assert_eq!(
        change_limit(&e, &cookie, &csrf, vec![]).await.0,
        StatusCode::FORBIDDEN,
        "leaving ends the right to change the machine"
    );
}

// ---- a node admin acts at the node, except for changes that only reduce harm ----

const PEER_KEY: &str = "cdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcd";

fn elsewhere() -> Vec<(&'static str, String)> {
    vec![("x-forwarded-for", "198.51.100.4".to_owned())]
}

async fn change(
    e: &Env,
    cookie: &str,
    csrf: &str,
    method: Method,
    uri: &str,
    body: Value,
    extra: Vec<(&'static str, String)>,
) -> super::tests::Reply {
    send(
        &e.app,
        method,
        uri,
        Req {
            cookie: Some(cookie),
            csrf: Some(csrf),
            json: Some(body),
            extra,
            ..Default::default()
        },
    )
    .await
}

fn paired(e: &Env) {
    let mut r = crate::repo::Repo::open(&e.dd).unwrap();
    r.add_peer("bob", PEER_KEY, None).unwrap();
}

fn peer_state(e: &Env) -> crate::repo::Peer {
    crate::repo::Repo::open(&e.dd)
        .unwrap()
        .peer_by_name("bob")
        .unwrap()
}

#[tokio::test]
async fn from_another_device_an_admin_may_turn_things_off_but_never_on() {
    let e = env();
    paired(&e);
    {
        let mut r = crate::repo::Repo::open(&e.dd).unwrap();
        r.set_peer_signin("bob", true).unwrap();
        r.set_peer_cloning("bob", Some(true)).unwrap();
        r.set_peer_kind("bob", crate::repo::PeerKind::Same).unwrap();
    }
    // A signed-in admin who has not confirmed a passkey, on a device that is not the node.
    let (cookie, csrf) = login(&e.app).await;
    let far = elsewhere();

    // On is refused, whoever asks and from wherever.
    for (uri, body) in [
        ("/api/nodes/bob/signin", json!({"allowed": true})),
        ("/api/nodes/bob/cloning", json!({"allowed": true})),
        ("/api/nodes/bob/cloning", json!({"allowed": null})),
        ("/api/nodes/bob/kind", json!({"kind": "same"})),
        (
            "/api/nodes/bob/grants",
            json!({"project": "x", "read": true}),
        ),
    ] {
        let r = change(
            &e,
            &cookie,
            &csrf,
            Method::POST,
            uri,
            body.clone(),
            far.clone(),
        )
        .await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{uri} {body}");
    }
    let p = peer_state(&e);
    assert!(p.signin_allowed && p.cloning == Some(true) && p.kind == crate::repo::PeerKind::Same);

    // Off is allowed.
    let r = change(
        &e,
        &cookie,
        &csrf,
        Method::POST,
        "/api/nodes/bob/signin",
        json!({"allowed": false}),
        far.clone(),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.json());
    let r = change(
        &e,
        &cookie,
        &csrf,
        Method::POST,
        "/api/nodes/bob/cloning",
        json!({"allowed": false}),
        far.clone(),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.json());
    let p = peer_state(&e);
    assert!(!p.signin_allowed);
    assert_eq!(p.cloning, Some(false));
    assert!(!p.cloning_allowed());

    // Unpairing too, but not any other change.
    let r = change(
        &e,
        &cookie,
        &csrf,
        Method::POST,
        "/api/nodes/bob/address",
        json!({"url": "http://x:1"}),
        far.clone(),
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    let r = change(
        &e,
        &cookie,
        &csrf,
        Method::DELETE,
        "/api/nodes/bob",
        json!({}),
        far.clone(),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.json());
    assert!(crate::repo::Repo::open(&e.dd)
        .unwrap()
        .list_peers()
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn a_member_cannot_use_the_harm_reducing_changes() {
    let e = env();
    paired(&e);
    let w = super::access_tests::world().await;
    let _ = e;
    let r = change(
        &w.e,
        &w.sam.0,
        &w.sam.1,
        Method::POST,
        "/api/nodes/x/cloning",
        json!({"allowed": false}),
        elsewhere(),
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn at_the_node_turning_cloning_on_needs_the_passkey_and_off_does_not() {
    let e = env();
    paired(&e);
    let (cookie, csrf) = login(&e.app).await; // local, not confirmed
    let r = change(
        &e,
        &cookie,
        &csrf,
        Method::POST,
        "/api/nodes/bob/cloning",
        json!({"allowed": true}),
        vec![],
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert_eq!(r.json()["needs"], "passkey");
    let r = change(
        &e,
        &cookie,
        &csrf,
        Method::POST,
        "/api/nodes/bob/cloning",
        json!({"allowed": false}),
        vec![],
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    let (cookie, csrf) = e.admin().await; // confirmed
    let r = change(
        &e,
        &cookie,
        &csrf,
        Method::POST,
        "/api/nodes/bob/cloning",
        json!({"allowed": true}),
        vec![],
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.json());
    assert_eq!(r.json()["peer"]["cloning_allowed"], true);
}

#[tokio::test]
async fn a_copy_from_another_node_can_be_removed_only_at_the_node_and_only_a_copy() {
    let e = super::tests::env_with(|r| {
        super::tests::commit_samples(r, "theirs", &super::tests::sample_files());
        super::tests::commit_samples(r, "mine", &super::tests::sample_files());
        let pid = r.project_id("theirs").unwrap();
        let head = r.line_head(pid, "main").unwrap().unwrap();
        r.set_mirror_line(pid, "main@bob", "main", PEER_KEY, &head)
            .unwrap();
    });
    let uid_of = |name: &str| {
        crate::repo::Repo::open(&e.dd)
            .unwrap()
            .project_uid(name)
            .unwrap()
    };
    let (theirs, mine) = (uid_of("theirs"), uid_of("mine"));
    let (cookie, csrf) = e.admin().await;

    // The listing names copies only.
    let r = get(&e.app, "/api/storage/copies", &cookie).await;
    let names: Vec<_> = r.json()["copies"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["name"].clone())
        .collect();
    assert_eq!(names, [json!("theirs")]);

    // From another device, even a confirmed session is refused.
    let uri = format!("/api/storage/copies/{theirs}/remove");
    let r = change(
        &e,
        &cookie,
        &csrf,
        Method::POST,
        &uri,
        json!({"confirm": "theirs"}),
        elsewhere(),
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    // Without a passkey at the node it asks for one.
    let (plain, plain_csrf) = login(&e.app).await;
    let r = change(
        &e,
        &plain,
        &plain_csrf,
        Method::POST,
        &uri,
        json!({"confirm": "theirs"}),
        vec![],
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert_eq!(r.json()["needs"], "passkey");

    // At the node, the name must be typed, and a project made here is not a copy.
    let r = change(
        &e,
        &cookie,
        &csrf,
        Method::POST,
        &uri,
        json!({"confirm": "wrong"}),
        vec![],
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{:?}", r.json());
    let mine_uri = format!("/api/storage/copies/{mine}/remove");
    let r = change(
        &e,
        &cookie,
        &csrf,
        Method::POST,
        &mine_uri,
        json!({"confirm": "mine"}),
        vec![],
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    let r = change(
        &e,
        &cookie,
        &csrf,
        Method::POST,
        &uri,
        json!({"confirm": "theirs"}),
        vec![],
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.json());
    let repo = crate::repo::Repo::open(&e.dd).unwrap();
    assert!(repo.project_id("theirs").is_err());
    assert!(repo.project_id("mine").is_ok());
}
