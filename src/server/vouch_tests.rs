use super::tests::*;
use crate::identity::signin::HomeUser;
use crate::repo::UserId;
use axum::http::{Method, StatusCode};
use serde_json::json;

/// A and B, paired both ways; B lets A sign people in unless `allow` is false.
async fn pair(allow: bool) -> (Env, Env) {
    let (a, b) = (env(), env());
    let (sa, sb) = (a.state.clone(), b.state.clone());
    a.state
        .with_repo(move |r| {
            r.add_bound_peer("pc", sb.node(), Some("http://b.test"))
                .map(|_| ())
        })
        .await
        .unwrap();
    b.state
        .with_repo(move |r| {
            r.add_bound_peer("mac", sa.node(), Some("http://a.test"))?;
            r.set_peer_signin("mac", allow)
        })
        .await
        .unwrap();
    (a, b)
}

fn after<'a>(go: &'a str, marker: &str) -> &'a str {
    go.split_once(marker)
        .unwrap_or_else(|| panic!("{go:?} has no {marker}"))
        .1
}

/// B: start signing in with A. Returns (the request for A, the browser's sign-in cookie).
async fn start(b: &Env, home: &str) -> Reply {
    send(
        &b.app,
        Method::POST,
        "/api/signin/elsewhere",
        Req {
            json: Some(json!({ "home": home })),
            extra: vec![("origin", "http://localhost".into())],
            ..Default::default()
        },
    )
    .await
}

fn state_cookie(r: &Reply) -> String {
    let set = r.header("set-cookie");
    set.strip_prefix("stemma_signin=")
        .and_then(|s| s.split(';').next())
        .unwrap()
        .to_owned()
}

/// A: the signed-in admin vouches for the request; returns the assertion text.
async fn vouch(a: &Env, request: &str) -> Reply {
    let (cookie, csrf) = login(&a.app).await;
    post(
        &a.app,
        "/api/signin/vouch",
        &cookie,
        &csrf,
        json!({ "request": request }),
    )
    .await
}

/// B: finish with the assertion, in a browser holding `state`.
async fn finish(b: &Env, assertion: &str, state: Option<&str>) -> Reply {
    let mut extra = vec![("origin", "http://localhost".to_owned())];
    if let Some(s) = state {
        extra.push(("cookie", format!("stemma_signin={s}")));
    }
    send(
        &b.app,
        Method::POST,
        "/api/signin/from",
        Req {
            json: Some(json!({ "assertion": assertion })),
            extra,
            ..Default::default()
        },
    )
    .await
}

#[tokio::test]
async fn a_person_signs_in_at_b_through_a_and_gets_their_own_account() {
    let (a, b) = pair(true).await;
    let ka = a.state.node().public_hex();
    let homes = send(&b.app, Method::GET, "/api/signin/homes", Req::default())
        .await
        .json();
    assert_eq!(homes["homes"][0]["name"], "mac");

    let s = start(&b, &ka).await;
    assert_eq!(
        s.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&s.body)
    );
    let go = s.json()["go"].as_str().unwrap().to_owned();
    assert!(go.starts_with("http://a.test/#/vouch/"), "{go}");
    let cookie = state_cookie(&s);

    let v = vouch(&a, after(&go, "/#/vouch/")).await;
    assert_eq!(
        v.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&v.body)
    );
    let back = v.json()["go"].as_str().unwrap().to_owned();
    assert!(
        back.starts_with("http://localhost/#/signin-from/"),
        "{back}"
    );
    let assertion = after(&back, "/#/signin-from/").to_owned();

    let done = finish(&b, &assertion, Some(&cookie)).await;
    assert_eq!(
        done.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&done.body)
    );
    // B has its own alex, who is someone else: A's alex gets a name of their own.
    assert_eq!(done.json()["user"], "alex@mac");
    assert_eq!(done.json()["role"], "member");
    let me = get(&b.app, "/api/me", &cookie_of(&done)).await;
    assert_eq!(me.json()["user"], "alex@mac");
    let left: i64 = rusqlite::Connection::open(b.dd.root().join("meta.db"))
        .unwrap()
        .query_row(
            "SELECT MAX(s.expires_at) - strftime('%s','now') FROM sessions s JOIN users u ON u.id = s.user_id WHERE u.name = 'alex@mac'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(
        left <= i64::try_from(super::vouch::VOUCHED_SESSION_SECS).unwrap() + 5,
        "{left}"
    );

    assert_eq!(
        finish(&b, &assertion, Some(&cookie)).await.status,
        StatusCode::FORBIDDEN
    );
    let pw = post_anon(
        &b.app,
        "/api/login",
        json!({ "name": "alex@mac", "password": PASSWORD }),
    )
    .await;
    assert_eq!(pw.status, StatusCode::UNAUTHORIZED);

    b.state.with_repo(|r| r.remove_peer("mac")).await.unwrap();
    assert_eq!(
        get(&b.app, "/api/me", &cookie_of(&done)).await.status,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn an_assertion_only_works_in_the_browser_that_asked_and_at_the_node_it_names() {
    let (a, b) = pair(true).await;
    let ka = a.state.node().public_hex();
    let s = start(&b, &ka).await;
    let cookie = state_cookie(&s);
    let go = s.json()["go"].as_str().unwrap().to_owned();
    let back = vouch(&a, after(&go, "/#/vouch/")).await.json()["go"]
        .as_str()
        .unwrap()
        .to_owned();
    let assertion = after(&back, "/#/signin-from/").to_owned();

    // Someone handed the link, without the browser's own cookie, is not signed in as the sender.
    assert_eq!(
        finish(&b, &assertion, None).await.status,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        finish(&b, &assertion, Some("0123456789abcdef0123456789abcdef"))
            .await
            .status,
        StatusCode::FORBIDDEN
    );
    let c = env();
    assert_eq!(
        finish(&c, &assertion, Some(&cookie)).await.status,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        finish(&b, &assertion, Some(&cookie)).await.status,
        StatusCode::OK
    );
}

#[tokio::test]
async fn nothing_happens_unless_b_lets_a_sign_people_in() {
    let (a, b) = pair(false).await;
    let ka = a.state.node().public_hex();
    let homes = send(&b.app, Method::GET, "/api/signin/homes", Req::default())
        .await
        .json();
    assert_eq!(homes["homes"], json!([]));
    assert_eq!(start(&b, &ka).await.status, StatusCode::FORBIDDEN);

    // Allowed when the sign-in started, withdrawn before it finished: refused.
    b.state
        .with_repo(|r| r.set_peer_signin("mac", true))
        .await
        .unwrap();
    let s = start(&b, &ka).await;
    let cookie = state_cookie(&s);
    let go = s.json()["go"].as_str().unwrap().to_owned();
    let back = vouch(&a, after(&go, "/#/vouch/")).await.json()["go"]
        .as_str()
        .unwrap()
        .to_owned();
    b.state
        .with_repo(|r| r.set_peer_signin("mac", false))
        .await
        .unwrap();
    let r = finish(&b, after(&back, "/#/signin-from/"), Some(&cookie)).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn a_node_vouches_only_for_requests_from_nodes_it_is_paired_with() {
    let (a, _b) = pair(true).await;
    let stranger = env();
    let sa = a.state.clone();
    stranger
        .state
        .with_repo(move |r| {
            r.add_bound_peer("mac", sa.node(), Some("http://a.test"))?;
            r.set_peer_signin("mac", true)
        })
        .await
        .unwrap();
    let s = start(&stranger, &a.state.node().public_hex()).await;
    let go = s.json()["go"].as_str().unwrap().to_owned();
    let v = vouch(&a, after(&go, "/#/vouch/")).await;
    assert_eq!(
        v.status,
        StatusCode::FORBIDDEN,
        "A never paired with this node"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_new_password_at_home_signs_the_person_out_here_too() {
    let (a, b) = pair(true).await;
    // B listens for real, so A's notice travels over HTTP like it would between two computers.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let b_url = format!("http://{}", listener.local_addr().unwrap());
    let app = b.app.clone();
    tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .unwrap();
    });
    let url = b_url.clone();
    a.state
        .with_repo(move |r| r.set_peer_url("pc", Some(&url)))
        .await
        .unwrap();

    let ka = a.state.node().public_hex();
    let s = start(&b, &ka).await;
    let cookie = state_cookie(&s);
    let go = s.json()["go"].as_str().unwrap().to_owned();
    let back = vouch(&a, after(&go, "/#/vouch/")).await.json()["go"]
        .as_str()
        .unwrap()
        .to_owned();
    let done = finish(&b, after(&back, "/#/signin-from/"), Some(&cookie)).await;
    let session = cookie_of(&done);
    assert_eq!(
        get(&b.app, "/api/me", &session).await.status,
        StatusCode::OK
    );

    let (cookie_a, csrf_a) = login(&a.app).await;
    let r = post(
        &a.app,
        "/api/me/password",
        &cookie_a,
        &csrf_a,
        json!({ "current": PASSWORD, "new": "a whole new passphrase" }),
    )
    .await;
    assert_eq!(
        r.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&r.body)
    );
    // The notice goes in the background; it arrives within moments.
    let mut out = false;
    for _ in 0..100 {
        if get(&b.app, "/api/me", &session).await.status == StatusCode::UNAUTHORIZED {
            out = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(
        out,
        "the session A vouched for ended when the password changed at A"
    );
}

/// B starts, A's admin agrees: returns (A, B, B's admin session, the agreement text).
async fn agreed() -> (Env, Env, (String, String), String) {
    let (a, b) = pair(false).await;
    let admin_b = b.admin().await;
    let r = post_from(
        &b,
        &admin_b,
        "/api/nodes/mac/same-account/start",
        json!({}),
        Method::POST,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.json());
    let go = r.json()["go"].as_str().unwrap().to_owned();
    assert!(go.starts_with("http://a.test/#/vouch/"), "{go}");
    let peek = {
        let (cookie, csrf) = login(&a.app).await;
        post(
            &a.app,
            "/api/signin/vouch",
            &cookie,
            &csrf,
            json!({ "request": after(&go, "/#/vouch/"), "peek": true }),
        )
        .await
    };
    assert_eq!(
        peek.json()["purpose"],
        "same-account",
        "the page can say what it is for"
    );
    let v = vouch(&a, after(&go, "/#/vouch/")).await;
    assert_eq!(v.status, StatusCode::OK, "{:?}", v.json());
    let back = v.json()["go"].as_str().unwrap().to_owned();
    assert!(
        back.starts_with("http://localhost/#/same-account/"),
        "{back}"
    );
    let assertion = after(&back, "/#/same-account/").to_owned();
    (a, b, admin_b, assertion)
}

async fn post_from(
    e: &Env,
    who: &(String, String),
    uri: &str,
    body: serde_json::Value,
    method: Method,
) -> Reply {
    send(
        &e.app,
        method,
        uri,
        Req {
            cookie: Some(&who.0),
            csrf: Some(&who.1),
            json: Some(body),
            extra: vec![("origin", "http://localhost".into())],
            ..Default::default()
        },
    )
    .await
}

fn listen(e: &Env) -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let listener = tokio::net::TcpListener::from_std(listener).unwrap();
    let app = e.app.clone();
    tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .unwrap();
    });
    url
}

async fn peer_of(e: &Env, name: &'static str) -> crate::repo::Peer {
    e.state
        .with_read(move |r| r.peer_by_name(name))
        .await
        .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pairing_as_ones_own_node_goes_through_the_home_node_and_ends_up_same_on_both_sides() {
    let (a, b, admin_b, assertion) = agreed().await;
    let a_url = listen(&a);
    b.state
        .with_repo(move |r| r.set_peer_url("mac", Some(&a_url)))
        .await
        .unwrap();
    assert_eq!(peer_of(&a, "pc").await.kind, crate::repo::PeerKind::Other);
    assert_eq!(peer_of(&b, "mac").await.kind, crate::repo::PeerKind::Other);

    let done = post_from(
        &b,
        &admin_b,
        "/api/nodes/mac/same-account/finish",
        json!({ "assertion": assertion }),
        Method::POST,
    )
    .await;
    assert_eq!(done.status, StatusCode::OK, "{:?}", done.json());
    let (pa, pb) = (peer_of(&a, "pc").await, peer_of(&b, "mac").await);
    assert_eq!(pa.kind, crate::repo::PeerKind::Same, "A believes it");
    assert_eq!(pb.kind, crate::repo::PeerKind::Same);
    assert!(
        pb.signin_allowed,
        "the person can now sign in at B through A"
    );
    // The person has an account at B, found by A's key and id; a member until B's admin says more.
    let person = done.json()["person"].as_str().unwrap().to_owned();
    let p2 = person.clone();
    let id = b
        .state
        .with_read(move |r| r.user_by_name(&p2))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(id.role, crate::repo::Role::Member);
    // B's pairing with A is the person's own now, so B's admin may make them an admin there ...
    let who = person.clone();
    b.state
        .with_repo(move |r| r.set_role(&who, crate::repo::Role::Admin))
        .await
        .unwrap();

    let again = post_from(
        &b,
        &admin_b,
        "/api/nodes/mac/same-account/finish",
        json!({ "assertion": assertion }),
        Method::POST,
    )
    .await;
    assert_eq!(again.status, StatusCode::FORBIDDEN);

    // Setting it back to a different person's works from B and tells A (B listens, too).
    let b_url = listen(&b);
    a.state
        .with_repo(move |r| r.set_peer_url("pc", Some(&b_url)))
        .await
        .unwrap();
    let back = post_from(
        &b,
        &admin_b,
        "/api/nodes/mac/kind",
        json!({ "kind": "other" }),
        Method::POST,
    )
    .await;
    assert_eq!(back.status, StatusCode::OK, "{:?}", back.json());
    assert_eq!(back.json()["told"], true);
    assert_eq!(peer_of(&b, "mac").await.kind, crate::repo::PeerKind::Other);
    assert_eq!(peer_of(&a, "pc").await.kind, crate::repo::PeerKind::Other);
    // ... and saying it is someone else's node takes that away at once.
    let role = b
        .state
        .with_read(move |r| r.user_by_name(&person))
        .await
        .unwrap()
        .unwrap()
        .role;
    assert_eq!(role, crate::repo::Role::Member);
}

#[tokio::test]
async fn only_a_node_admin_can_agree_that_a_node_is_their_own() {
    let (a, b) = pair(false).await;
    let admin_b = b.admin().await;
    let r = post_from(
        &b,
        &admin_b,
        "/api/nodes/mac/same-account/start",
        json!({}),
        Method::POST,
    )
    .await;
    let go = r.json()["go"].as_str().unwrap().to_owned();
    // A member of A, signed in there, is refused: it would hand B their projects.
    let hash = super::auth::hash_password(PASSWORD).unwrap();
    a.state
        .with_repo(move |r| {
            r.create_user_with_role("sam", &hash, crate::repo::Role::Member)
                .map(|_| ())
        })
        .await
        .unwrap();
    let login = post_anon(
        &a.app,
        "/api/login",
        json!({"name": "sam", "password": PASSWORD}),
    )
    .await;
    assert_eq!(login.status, StatusCode::OK);
    let cookie = cookie_of(&login);
    let csrf = login.json()["csrf"].as_str().unwrap().to_owned();
    for peek in [true, false] {
        let r = post(
            &a.app,
            "/api/signin/vouch",
            &cookie,
            &csrf,
            json!({ "request": after(&go, "/#/vouch/"), "peek": peek }),
        )
        .await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{:?}", r.json());
    }
}

#[tokio::test]
async fn a_pairing_agreement_is_never_a_sign_in_and_a_sign_in_is_never_a_pairing() {
    let (a, b, admin_b, assertion) = agreed().await;
    // At the sign-in address it is refused for its purpose, whatever else is right.
    let r = finish(&b, &assertion, Some("0123456789abcdef0123456789abcdef")).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{:?}", r.json());
    let c = env();
    let cadmin = c.admin().await;
    let r = post_from(
        &c,
        &cadmin,
        "/api/nodes/mac/same-account/finish",
        json!({ "assertion": assertion }),
        Method::POST,
    )
    .await;
    assert_ne!(r.status, StatusCode::OK);
    b.state
        .with_repo(|r| r.set_peer_signin("mac", true))
        .await
        .unwrap();
    let ka = a.state.node().public_hex();
    let s = start(&b, &ka).await;
    let go = s.json()["go"].as_str().unwrap().to_owned();
    let plain = vouch(&a, after(&go, "/#/vouch/")).await.json()["go"]
        .as_str()
        .unwrap()
        .to_owned();
    let r = post_from(
        &b,
        &admin_b,
        "/api/nodes/mac/same-account/finish",
        json!({ "assertion": after(&plain, "/#/signin-from/") }),
        Method::POST,
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{:?}", r.json());
    assert_eq!(peer_of(&b, "mac").await.kind, crate::repo::PeerKind::Other);
}

#[tokio::test]
async fn pairing_starts_only_at_the_node_and_needs_an_address_to_send_the_browser_to() {
    let (_a, b) = pair(false).await;
    let (cookie, csrf) = login(&b.app).await;
    let r = send(
        &b.app,
        Method::POST,
        "/api/nodes/mac/same-account/start",
        Req {
            cookie: Some(&cookie),
            csrf: Some(&csrf),
            json: Some(json!({})),
            extra: vec![
                ("origin", "http://localhost".into()),
                ("x-forwarded-for", "198.51.100.4".into()),
            ],
            ..Default::default()
        },
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    b.state
        .with_repo(|r| r.set_peer_url("mac", None))
        .await
        .unwrap();
    let admin = b.admin().await;
    let r = post_from(
        &b,
        &admin,
        "/api/nodes/mac/same-account/start",
        json!({}),
        Method::POST,
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{:?}", r.json());
}

/// Signs the person in at B through A, from a browser that says it is at `host`.
async fn sign_in_from(a: &Env, b: &Env, host: &'static str) -> Reply {
    let origin = format!("http://{host}");
    let ka = a.state.node().public_hex();
    let s = send(
        &b.app,
        Method::POST,
        "/api/signin/elsewhere",
        Req {
            json: Some(json!({ "home": ka })),
            host: Some(host),
            extra: vec![("origin", origin.clone())],
            ..Default::default()
        },
    )
    .await;
    let go = s.json()["go"].as_str().unwrap().to_owned();
    let cookie = state_cookie(&s);
    let v = vouch(a, after(&go, "/#/vouch/")).await;
    let back = v.json()["go"].as_str().unwrap().to_owned();
    let assertion = after(&back, "/#/signin-from/").to_owned();
    send(
        &b.app,
        Method::POST,
        "/api/signin/from",
        Req {
            json: Some(json!({ "assertion": assertion })),
            host: Some(host),
            extra: vec![
                ("origin", origin),
                ("cookie", format!("stemma_signin={cookie}")),
            ],
            ..Default::default()
        },
    )
    .await
}

#[tokio::test]
async fn an_admin_who_signs_in_through_their_own_node_at_this_computer_may_change_it_for_a_while() {
    let (a, b) = pair(true).await;
    // Another person's node: a member, however they got there.
    let first = sign_in_from(&a, &b, "localhost").await;
    assert_eq!(first.json()["role"], "member");
    b.state
        .with_repo(|r| {
            r.set_peer_kind("mac", crate::repo::PeerKind::Same)?;
            r.set_role("alex@mac", crate::repo::Role::Admin)
        })
        .await
        .unwrap();
    // At this computer, signing in through their node is the confirmation.
    let here = sign_in_from(&a, &b, "localhost").await;
    assert_eq!(here.json()["role"], "admin");
    let me = get(&b.app, "/api/me", &cookie_of(&here)).await.json();
    assert!(me["admin_mode_secs"].as_u64().unwrap() > 0, "{me}");
    // Elsewhere it is not: they are an admin, but cannot change this computer from there.
    let there = sign_in_from(&a, &b, "b.test").await;
    assert_eq!(there.json()["role"], "admin");
    let me = get(&b.app, "/api/me", &cookie_of(&there)).await.json();
    assert_eq!(me["admin_mode_secs"], 0, "{me}");
    let ask = post(
        &b.app,
        "/api/webauthn/confirm/start",
        &cookie_of(&here),
        here.json()["csrf"].as_str().unwrap(),
        json!({}),
    )
    .await;
    assert_eq!(ask.status, StatusCode::CONFLICT);
    assert!(
        ask.json()["error"]
            .as_str()
            .unwrap()
            .contains("sign in again through mac"),
        "{}",
        ask.json()
    );
}

const HENRY_PW: &str = "henry-password-1";

/// A is the host where Henry (a member who owns "songs") has an account; B is his own node, whose
/// admin stands for his account there. A lets B vouch for people.
async fn henry_moves() -> (Env, Env, (String, String)) {
    let (a, b) = pair(false).await;
    a.state
        .with_repo(|r| {
            let id = r.create_user_with_role(
                "henry",
                &crate::server::auth::hash_password(HENRY_PW).unwrap(),
                crate::repo::Role::Member,
            )?;
            let p = r.create_project("songs")?;
            r.set_member(p, "henry", crate::repo::Access::Owner)?;
            r.create_api_token(id, "tokhash", "laptop", r.now() + 1000)?;
            r.set_peer_signin("pc", true)?;
            Ok(())
        })
        .await
        .unwrap();
    let henry = login_as(&a.app, "henry", HENRY_PW).await;
    (a, b, henry)
}

async fn move_start(a: &Env, who: &(String, String), password: &str) -> Reply {
    let home = a
        .state
        .with_read(|r| Ok(r.peer_by_name("pc")?.pubkey))
        .await
        .unwrap();
    post_from(
        a,
        who,
        "/api/account/move/start",
        json!({ "home": home, "password": password }),
        Method::POST,
    )
    .await
}

async fn move_answer(b: &Env, go: &str) -> String {
    let v = vouch(b, after(go, "/#/vouch/")).await;
    assert_eq!(v.status, StatusCode::OK, "{:?}", v.json());
    let back = v.json()["go"].as_str().unwrap().to_owned();
    assert!(back.starts_with("http://localhost/#/move-home/"), "{back}");
    after(&back, "/#/move-home/").to_owned()
}

async fn move_finish(a: &Env, who: &(String, String), assertion: &str, nonce: &str) -> Reply {
    send(
        &a.app,
        Method::POST,
        "/api/account/move/finish",
        Req {
            csrf: Some(&who.1),
            json: Some(json!({ "assertion": assertion })),
            extra: vec![
                ("origin", "http://localhost".into()),
                (
                    "cookie",
                    format!("stemma_session={}; stemma_move={nonce}", who.0),
                ),
            ],
            ..Default::default()
        },
    )
    .await
}

fn move_nonce(r: &Reply) -> String {
    r.header("set-cookie")
        .strip_prefix("stemma_move=")
        .and_then(|s| s.split(';').next())
        .unwrap()
        .to_owned()
}

#[tokio::test]
async fn a_member_moves_their_account_home_to_their_own_node() {
    let (a, b, henry) = henry_moves().await;
    a.state
        .with_repo(|r| r.set_peer_cloning("pc", Some(true)))
        .await
        .unwrap();
    let s = move_start(&a, &henry, HENRY_PW).await;
    assert_eq!(s.status, StatusCode::OK, "{:?}", s.json());
    let go = s.json()["go"].as_str().unwrap().to_owned();
    assert!(go.starts_with("http://b.test/#/vouch/"), "{go}");
    let assertion = move_answer(&b, &go).await;
    let done = move_finish(&a, &henry, &assertion, &move_nonce(&s)).await;
    assert_eq!(done.status, StatusCode::OK, "{:?}", done.json());
    assert_eq!(done.json()["offered"], json!(["songs"]));

    assert_eq!(
        get(&a.app, "/api/me", &henry.0).await.status,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        try_login(&a.app, "henry", HENRY_PW).await.status,
        StatusCode::UNAUTHORIZED
    );
    let kb = b.state.node().public_hex();
    let (id, name, tokens, offered) = a
        .state
        .with_repo(move |r| {
            let (id, name) = r.linked_user(&kb, HomeUser::new(1), "alex", "pc")?;
            let allowed = r.peer_by_name("pc")?;
            let offered: Vec<String> = r
                .peer_projects(allowed.id)?
                .into_iter()
                .map(|p| p.0)
                .collect();
            Ok((id, name, r.list_api_tokens(id)?.len(), offered))
        })
        .await
        .unwrap();
    assert_eq!(name, "henry");
    assert_eq!(tokens, 1);
    assert_eq!(offered, vec!["songs".to_owned()]);
    assert!(id > UserId::for_test(0));
}

#[tokio::test]
async fn a_move_needs_the_password_the_right_browser_and_a_member_account() {
    let (a, b, henry) = henry_moves().await;
    let wrong = move_start(&a, &henry, "not-the-password").await;
    assert_eq!(wrong.status, StatusCode::UNAUTHORIZED);
    let s = move_start(&a, &henry, HENRY_PW).await;
    let go = s.json()["go"].as_str().unwrap().to_owned();
    let assertion = move_answer(&b, &go).await;
    let other_browser =
        move_finish(&a, &henry, &assertion, "0123456789abcdef0123456789abcdef").await;
    assert_eq!(other_browser.status, StatusCode::FORBIDDEN);
    let as_signin = finish(&b, &assertion, Some(&move_nonce(&s))).await;
    assert_eq!(as_signin.status, StatusCode::BAD_REQUEST);
    // The wrong tries spent nothing: the right browser still finishes it, once.
    let ok = move_finish(&a, &henry, &assertion, &move_nonce(&s)).await;
    assert_eq!(ok.status, StatusCode::OK, "{:?}", ok.json());
    let again = move_finish(&a, &henry, &assertion, &move_nonce(&s)).await;
    assert_ne!(again.status, StatusCode::OK);
}

#[tokio::test]
async fn an_admin_or_a_node_not_allowed_to_vouch_cannot_take_an_account() {
    let (a, _b, henry) = henry_moves().await;
    let admin = a.admin().await;
    let r = move_start(&a, &admin, PASSWORD).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    a.state
        .with_repo(|r| r.set_peer_signin("pc", false))
        .await
        .unwrap();
    let r = move_start(&a, &henry, HENRY_PW).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn a_node_admins_cloning_switch_outranks_the_offer_of_projects_after_a_move() {
    let (a, b, henry) = henry_moves().await;
    let s = move_start(&a, &henry, HENRY_PW).await;
    let go = s.json()["go"].as_str().unwrap().to_owned();
    let assertion = move_answer(&b, &go).await;
    let done = move_finish(&a, &henry, &assertion, &move_nonce(&s)).await;
    assert_eq!(done.status, StatusCode::OK, "{:?}", done.json());
    assert_eq!(done.json()["offered"], json!([]));
    assert_eq!(done.json()["skipped"], json!(["songs"]));
}
