//! API tokens: minting, using, revoking, and everything that must NOT work.

use super::access_tests::world;
use super::tests::*;
use super::{auth, session};
use crate::repo::Role;
use axum::http::{Method, StatusCode};
use axum::Router;
use serde_json::{json, Value};

const PW: &str = "token-test-password";

async fn mint(app: &Router, name: &str, password: &str, device: &str) -> Reply {
    send(
        app,
        Method::POST,
        "/api/token-login",
        Req {
            json: Some(json!({"name": name, "password": password, "device": device})),
            ..Default::default()
        },
    )
    .await
}

/// A fresh token for `name`.
async fn token_for(app: &Router, name: &str, password: &str) -> String {
    let r = mint(app, name, password, "test device").await;
    assert_eq!(
        r.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&r.body)
    );
    r.json()["token"].as_str().unwrap().to_owned()
}

async fn with_token(
    app: &Router,
    method: Method,
    uri: &str,
    token: &str,
    body: Option<Value>,
) -> Reply {
    send(
        app,
        method,
        uri,
        Req {
            json: body,
            extra: vec![("authorization", format!("Bearer {token}"))],
            ..Default::default()
        },
    )
    .await
}

fn db(e: &Env) -> rusqlite::Connection {
    rusqlite::Connection::open(e.dd.root().join("meta.db")).unwrap()
}

#[tokio::test]
async fn minting_returns_a_secret_once_and_stores_only_its_hash() {
    let e = env();
    let r = mint(&e.app, USER, PASSWORD, "Alex's laptop").await;
    assert_eq!(r.status, StatusCode::OK);
    let j = r.json();
    let token = j["token"].as_str().unwrap();
    assert!(session::looks_like_api_token(token), "{token}");
    assert_eq!(j["user"], USER);
    assert_eq!(j["role"], "admin");
    assert!(j["expires_at"].as_u64().unwrap() > 1_700_000_000 + 360 * 24 * 3600);
    assert!(
        r.headers.get("set-cookie").is_none(),
        "no cookie for programs"
    );
    assert_eq!(r.header("cache-control"), "no-store");

    let stored: Vec<String> = db(&e)
        .prepare("SELECT token_hash FROM api_tokens")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(stored, vec![session::token_hash(token)]);
    assert!(!stored.iter().any(|h| h.contains(token)));

    // Each sign-in is its own token.
    assert_ne!(token_for(&e.app, USER, PASSWORD).await, token);
}

/// A device learns which node it signed in to, so two addresses of one node are one node to it.
/// This computer's own loopback address is never offered: on the device it means something else.
#[tokio::test]
async fn token_login_names_the_node_and_where_else_it_answers() {
    let e = env();
    let j = mint(&e.app, USER, PASSWORD, "pc").await.json();
    let node = j["node"].as_str().unwrap();
    assert_eq!(node.len(), 64, "{node}");
    let addresses = j["addresses"].as_array().unwrap();
    assert!(addresses
        .iter()
        .all(|a| !a.as_str().unwrap().contains("localhost")));

    // The same answer, later, for a device that signed in before nodes said who they are.
    let token = j["token"].as_str().unwrap();
    let again = with_token(&e.app, Method::GET, "/api/node", token, None).await;
    assert_eq!(again.status, StatusCode::OK);
    assert_eq!(again.json()["node"], node);
    // And the key is public, so a device can check an address before sending its token there.
    let inst = send(&e.app, Method::GET, "/api/instance", Req::default()).await;
    assert_eq!(inst.json()["node"], node);
}

#[tokio::test]
async fn token_login_is_as_strict_as_the_browser_login() {
    let e = env();
    // Wrong password and unknown user look identical, and mint nothing.
    let a = mint(&e.app, USER, "not the password", "x").await;
    let b = mint(&e.app, "nobody", "not the password", "x").await;
    assert_eq!(a.status, StatusCode::UNAUTHORIZED);
    assert_eq!((a.status, &a.body), (b.status, &b.body));
    let count: i64 = db(&e)
        .query_row("SELECT COUNT(*) FROM api_tokens", [], |r| r.get(0))
        .unwrap();
    assert_eq!(count, 0);

    // Bad lifetimes and device names are refused before the password is even checked.
    for body in [
        json!({"name": USER, "password": PASSWORD, "expires_days": 0}),
        json!({"name": USER, "password": PASSWORD, "expires_days": 99999}),
        json!({"name": USER, "password": PASSWORD, "device": ""}),
        json!({"name": USER, "password": PASSWORD, "device": "a\nb"}),
        json!({"name": USER, "password": PASSWORD, "device": "x".repeat(81)}),
    ] {
        let r = send(
            &e.app,
            Method::POST,
            "/api/token-login",
            Req {
                json: Some(body.clone()),
                ..Default::default()
            },
        )
        .await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{body}");
    }

    // A browser on another site can't drive it.
    let r = send(
        &e.app,
        Method::POST,
        "/api/token-login",
        Req {
            json: Some(json!({"name": USER, "password": PASSWORD})),
            extra: vec![("origin", "https://evil.example".into())],
            ..Default::default()
        },
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn token_login_shares_the_login_rate_limit() {
    let e = env();
    for _ in 0..5 {
        assert_eq!(
            mint(&e.app, USER, "wrong password", "x").await.status,
            StatusCode::UNAUTHORIZED
        );
    }
    let r = mint(&e.app, USER, PASSWORD, "x").await;
    assert_eq!(
        r.status,
        StatusCode::TOO_MANY_REQUESTS,
        "even the right password waits"
    );
    assert!(r.header("retry-after").parse::<u64>().unwrap() > 0);
    // Failures through the browser login count against the same budget.
    let e = env();
    for _ in 0..5 {
        let r = send(
            &e.app,
            Method::POST,
            "/api/login",
            Req {
                json: Some(json!({"name": USER, "password": "wrong password"})),
                ..Default::default()
            },
        )
        .await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    }
    assert_eq!(
        mint(&e.app, USER, PASSWORD, "x").await.status,
        StatusCode::TOO_MANY_REQUESTS
    );
}

#[tokio::test]
async fn a_token_authenticates_without_csrf_and_cookies_still_need_it() {
    let e = env();
    let token = token_for(&e.app, USER, PASSWORD).await;
    let me = with_token(&e.app, Method::GET, "/api/me", &token, None).await;
    assert_eq!(me.status, StatusCode::OK);
    assert_eq!(me.json()["user"], USER);
    assert_eq!(me.json()["csrf"], "", "tokens have no CSRF token");

    // Writes work with the token alone...
    let r = with_token(
        &e.app,
        Method::POST,
        "/api/projects",
        &token,
        Some(json!({"name": "from-laptop"})),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(
        get(&e.app, "/api/projects/from-laptop", &e.admin().await.0)
            .await
            .status,
        StatusCode::OK
    );

    // ...but a cookie session without the CSRF header is still refused.
    let (cookie, csrf) = e.admin().await;
    let r = send(
        &e.app,
        Method::POST,
        "/api/projects",
        Req {
            cookie: Some(&cookie),
            json: Some(json!({"name": "no-csrf"})),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert_eq!(
        post(
            &e.app,
            "/api/projects",
            &cookie,
            &csrf,
            json!({"name": "with-csrf"})
        )
        .await
        .status,
        StatusCode::OK
    );
}

/// A fresh server (so a fresh rate-limit budget), a good token, and a good session cookie.
async fn fresh() -> (Env, String, String) {
    let e = env();
    let good = token_for(&e.app, USER, PASSWORD).await;
    let (cookie, _) = e.admin().await;
    (e, good, cookie)
}

async fn assert_unauthorized(app: &Router, token: &str) {
    let r = with_token(app, Method::GET, "/api/me", token, None).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED, "{:.30}", token);
}

#[tokio::test]
async fn malformed_and_unknown_tokens_are_unauthorized() {
    // Four failures per batch stays under the five-failure lockout, which has its own test.
    let (e, good, cookie) = fresh().await;
    for t in [
        String::new(),
        "x".into(),
        session::generate_api_token(),
        good.replacen("stm_", "stx_", 1),
    ] {
        assert_unauthorized(&e.app, &t).await;
    }
    let (e, good, cookie2) = fresh().await;
    for t in [
        cookie, // a session cookie value is not an API token
        good[..good.len() - 1].to_owned(),
        format!("{good}0"),
        good.to_uppercase(),
    ] {
        assert_unauthorized(&e.app, &t).await;
    }
    assert!(!cookie2.is_empty());
    // The real one still works.
    assert_eq!(
        with_token(&e.app, Method::GET, "/api/me", &good, None)
            .await
            .status,
        StatusCode::OK
    );
}

#[tokio::test]
async fn only_the_bearer_scheme_in_the_authorization_header_counts() {
    let (e, good, _) = fresh().await;
    for scheme in ["Basic", "Token", "bearer-x"] {
        let r = send(
            &e.app,
            Method::GET,
            "/api/me",
            Req {
                extra: vec![("authorization", format!("{scheme} {good}"))],
                ..Default::default()
            },
        )
        .await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED, "{scheme}");
    }
    // Case-insensitive scheme is fine (RFC 7235).
    let r = send(
        &e.app,
        Method::GET,
        "/api/me",
        Req {
            extra: vec![("authorization", format!("bEaReR {good}"))],
            ..Default::default()
        },
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    // The token is not accepted in the query string or in a cookie.
    let r = send(
        &e.app,
        Method::GET,
        &format!("/api/me?token={good}"),
        Req::default(),
    )
    .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    let r = send(
        &e.app,
        Method::GET,
        "/api/me",
        Req {
            extra: vec![("cookie", format!("stemma_session={good}"))],
            ..Default::default()
        },
    )
    .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn a_bad_token_beside_a_good_cookie_is_still_unauthorized() {
    let (e, _good, cookie) = fresh().await;
    let r = send(
        &e.app,
        Method::GET,
        "/api/me",
        Req {
            cookie: Some(&cookie),
            extra: vec![("authorization", "Bearer stm_nope".into())],
            ..Default::default()
        },
    )
    .await;
    assert_eq!(
        r.status,
        StatusCode::UNAUTHORIZED,
        "no silent fallback to the cookie"
    );
    // Without the bad header the cookie works.
    assert_eq!(get(&e.app, "/api/me", &cookie).await.status, StatusCode::OK);
}

#[tokio::test]
async fn guessing_tokens_is_rate_limited() {
    let e = env();
    for _ in 0..5 {
        let r = with_token(
            &e.app,
            Method::GET,
            "/api/me",
            &session::generate_api_token(),
            None,
        )
        .await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    }
    let r = with_token(
        &e.app,
        Method::GET,
        "/api/me",
        &session::generate_api_token(),
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS);
    assert!(r.header("retry-after").parse::<u64>().unwrap() > 0);
}

#[tokio::test]
async fn expired_and_revoked_tokens_stop_working() {
    let e = env();
    let a = token_for(&e.app, USER, PASSWORD).await;
    let b = token_for(&e.app, USER, PASSWORD).await;
    let (cookie, csrf) = e.admin().await;

    // Revoke `a` by id from the list (a cookie session may manage tokens).
    let list = get(&e.app, "/api/tokens", &cookie).await.json();
    let id_of_a = db(&e)
        .query_row(
            "SELECT id FROM api_tokens WHERE token_hash = ?1",
            [session::token_hash(&a)],
            |r| r.get::<_, i64>(0),
        )
        .unwrap();
    assert_eq!(list["tokens"].as_array().unwrap().len(), 2);
    let del = send(
        &e.app,
        Method::DELETE,
        &format!("/api/tokens/{id_of_a}"),
        Req {
            cookie: Some(&cookie),
            csrf: Some(&csrf),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(del.status, StatusCode::OK);
    assert_eq!(
        with_token(&e.app, Method::GET, "/api/me", &a, None)
            .await
            .status,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        with_token(&e.app, Method::GET, "/api/me", &b, None)
            .await
            .status,
        StatusCode::OK
    );
    // Revoking again is a clean 404.
    let del = send(
        &e.app,
        Method::DELETE,
        &format!("/api/tokens/{id_of_a}"),
        Req {
            cookie: Some(&cookie),
            csrf: Some(&csrf),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(del.status, StatusCode::NOT_FOUND);

    // Expiry: push it into the past.
    db(&e)
        .execute("UPDATE api_tokens SET expires_at = 1", [])
        .unwrap();
    assert_eq!(
        with_token(&e.app, Method::GET, "/api/me", &b, None)
            .await
            .status,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn listing_never_leaks_secrets_and_tracks_use() {
    let e = env();
    let token = token_for(&e.app, USER, PASSWORD).await;
    let first = with_token(&e.app, Method::GET, "/api/tokens", &token, None).await;
    assert_eq!(first.status, StatusCode::OK);
    let body = String::from_utf8_lossy(&first.body).into_owned();
    assert!(
        !body.contains(&token)
            && !body.contains(&session::token_hash(&token))
            && !body.contains("stm_"),
        "{body}"
    );
    let t = &first.json()["tokens"][0];
    assert_eq!(t["name"], "test device");
    assert_eq!(t["current"], true);
    assert!(
        t["last_used"].as_u64().is_some(),
        "using it recorded the time"
    );
    for field in ["id", "created_at", "expires_at"] {
        assert!(t.get(field).is_some(), "{field}");
    }
    // The same listing from a cookie session marks nothing as current.
    let (cookie, _) = e.admin().await;
    assert_eq!(
        get(&e.app, "/api/tokens", &cookie).await.json()["tokens"][0]["current"],
        false
    );
}

#[tokio::test]
async fn a_token_can_sign_itself_out_but_a_cookie_cannot_use_current() {
    let e = env();
    let token = token_for(&e.app, USER, PASSWORD).await;
    let other = token_for(&e.app, USER, PASSWORD).await;
    let (cookie, csrf) = e.admin().await;
    let r = send(
        &e.app,
        Method::DELETE,
        "/api/tokens/current",
        Req {
            cookie: Some(&cookie),
            csrf: Some(&csrf),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(
        r.status,
        StatusCode::BAD_REQUEST,
        "a cookie has no 'current' token"
    );
    let r = with_token(&e.app, Method::DELETE, "/api/tokens/current", &token, None).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(
        with_token(&e.app, Method::GET, "/api/me", &token, None)
            .await
            .status,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        with_token(&e.app, Method::GET, "/api/me", &other, None)
            .await
            .status,
        StatusCode::OK,
        "other devices unaffected"
    );
    assert_eq!(
        with_token(
            &e.app,
            Method::DELETE,
            "/api/tokens/not-a-number",
            &other,
            None
        )
        .await
        .status,
        StatusCode::BAD_REQUEST
    );
}

#[tokio::test]
async fn you_cannot_see_or_revoke_someone_elses_tokens() {
    let hash = auth::hash_password(PW).unwrap();
    let e = env_with(|r| {
        r.create_user_with_role("buddy", &hash, Role::Member)
            .unwrap();
    });
    let admin = token_for(&e.app, USER, PASSWORD).await;
    let buddy = token_for(&e.app, "buddy", PW).await;
    let buddy_id: i64 = db(&e)
        .query_row(
            "SELECT id FROM api_tokens WHERE token_hash = ?1",
            [session::token_hash(&buddy)],
            |r| r.get(0),
        )
        .unwrap();
    // The admin's list holds only the admin's tokens...
    let list = with_token(&e.app, Method::GET, "/api/tokens", &admin, None)
        .await
        .json();
    assert_eq!(list["tokens"].as_array().unwrap().len(), 1);
    // ...and even an admin can't revoke the buddy's token through this endpoint.
    let r = with_token(
        &e.app,
        Method::DELETE,
        &format!("/api/tokens/{buddy_id}"),
        &admin,
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    assert_eq!(
        with_token(&e.app, Method::GET, "/api/me", &buddy, None)
            .await
            .status,
        StatusCode::OK
    );
}

#[tokio::test]
async fn a_new_password_or_removing_the_user_ends_every_token() {
    let hash = auth::hash_password(PW).unwrap();
    let e = env_with(|r| {
        r.create_user_with_role("buddy", &hash, Role::Member)
            .unwrap();
    });
    let admin_tok = token_for(&e.app, USER, PASSWORD).await;
    let buddy_a = token_for(&e.app, "buddy", PW).await;
    let buddy_b = token_for(&e.app, "buddy", PW).await;
    let alex_a = token_for(&e.app, USER, PASSWORD).await;

    // Alex changes their password (cookie session): all of Alex's tokens die, the buddy's don't.
    let (cookie, csrf) = e.admin().await;
    let r = post(
        &e.app,
        "/api/me/password",
        &cookie,
        &csrf,
        json!({"current": PASSWORD, "new": "a brand new passphrase"}),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    for t in [&admin_tok, &alex_a] {
        assert_eq!(
            with_token(&e.app, Method::GET, "/api/me", t, None)
                .await
                .status,
            StatusCode::UNAUTHORIZED
        );
    }
    assert_eq!(
        with_token(&e.app, Method::GET, "/api/me", &buddy_a, None)
            .await
            .status,
        StatusCode::OK
    );

    // Admin removes the buddy: both their tokens die with them, and nothing is left behind.
    let (cookie, csrf) = {
        let r = send(
            &e.app,
            Method::POST,
            "/api/login",
            Req {
                json: Some(json!({"name": USER, "password": "a brand new passphrase"})),
                ..Default::default()
            },
        )
        .await;
        let tok = r
            .header("set-cookie")
            .strip_prefix("stemma_session=")
            .and_then(|s| s.split(';').next())
            .unwrap()
            .to_owned();
        (tok, r.json()["csrf"].as_str().unwrap().to_owned())
    };
    e.state.mark_confirmed(&csrf);
    let r = send(
        &e.app,
        Method::DELETE,
        "/api/users/buddy",
        Req {
            cookie: Some(&cookie),
            csrf: Some(&csrf),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(
        r.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&r.body)
    );
    for t in [&buddy_a, &buddy_b] {
        assert_eq!(
            with_token(&e.app, Method::GET, "/api/me", t, None)
                .await
                .status,
            StatusCode::UNAUTHORIZED
        );
    }
    let left: i64 = db(&e)
        .query_row(
            "SELECT COUNT(*) FROM api_tokens WHERE user_id NOT IN (SELECT id FROM users)",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(left, 0);
}

#[tokio::test]
async fn tokens_carry_exactly_their_owners_permissions() {
    let w = world().await;
    let app = &w.e.app;
    let pw = "access-test-password";
    let admin = token_for(app, USER, PASSWORD).await;
    let (olga, eddie, vera, sam) = (
        token_for(app, "olga", pw).await,
        token_for(app, "eddie", pw).await,
        token_for(app, "vera", pw).await,
        token_for(app, "sam", pw).await,
    );
    let st = |tok: &str, method: Method, uri: &str, body: Option<Value>| {
        let (tok, uri) = (tok.to_owned(), uri.to_owned());
        async move { with_token(app, method, &uri, &tok, body).await.status }
    };
    // Reading: sam can't even tell "shared" exists; every member of it can read.
    for (who, tok, want) in [
        ("admin", &admin, 200),
        ("olga", &olga, 200),
        ("eddie", &eddie, 200),
        ("vera", &vera, 200),
        ("sam", &sam, 404),
    ] {
        assert_eq!(
            st(tok, Method::GET, "/api/projects/shared", None)
                .await
                .as_u16(),
            want,
            "{who} read"
        );
    }
    // The secret project is invisible to everyone but the admin.
    for tok in [&olga, &eddie, &vera, &sam] {
        assert_eq!(
            st(tok, Method::GET, "/api/projects/secret", None).await,
            StatusCode::NOT_FOUND
        );
    }
    assert_eq!(
        st(&admin, Method::GET, "/api/projects/secret", None).await,
        StatusCode::OK
    );
    // Writing: a viewer can't start an upload, an editor can, a stranger gets a 404.
    let up = |tok: String| async move {
        with_token(
            app,
            Method::POST,
            "/api/projects/shared/uploads",
            &tok,
            Some(json!({"line": "main"})),
        )
        .await
        .status
    };
    assert_eq!(up(vera.clone()).await, StatusCode::FORBIDDEN);
    assert_eq!(up(sam.clone()).await, StatusCode::NOT_FOUND);
    assert!(up(eddie.clone()).await.is_success());
    // Sharing is owner-only; deleting is owner-only; user management is admin-only.
    assert_eq!(
        st(&eddie, Method::GET, "/api/projects/shared/members", None).await,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        st(&olga, Method::GET, "/api/projects/shared/members", None).await,
        StatusCode::OK
    );
    assert_eq!(
        st(
            &eddie,
            Method::DELETE,
            "/api/projects/shared?confirm=shared",
            None
        )
        .await,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        st(&olga, Method::GET, "/api/users", None).await,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        st(&admin, Method::GET, "/api/users", None).await,
        StatusCode::OK
    );
    // The people list reveals nobody to a member beyond what the UI already shows (no tokens, no hashes).
    let body = String::from_utf8_lossy(
        &with_token(app, Method::GET, "/api/people", &sam, None)
            .await
            .body,
    )
    .into_owned();
    assert!(!body.contains("stm_") && !body.contains("argon2"), "{body}");
}

#[tokio::test]
async fn a_token_cannot_change_accounts_or_add_passkeys() {
    let e = env();
    let token = token_for(&e.app, USER, PASSWORD).await;
    // Reading is fine for an admin token...
    let r = with_token(&e.app, Method::GET, "/api/users", &token, None).await;
    assert_eq!(r.status, StatusCode::OK);
    // ...but a reset link for any account, or a new way in, needs a person at a browser.
    let r = with_token(
        &e.app,
        Method::POST,
        &format!("/api/users/{USER}/invite"),
        &token,
        Some(json!({})),
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{:?}", r.json());
    let r = with_token(
        &e.app,
        Method::POST,
        "/api/webauthn/register/start",
        &token,
        Some(json!({"password": PASSWORD})),
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{:?}", r.json());
}
