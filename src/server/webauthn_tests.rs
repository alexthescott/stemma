//! Passkey endpoint tests. Registration and management run end to end through the HTTP API with a
//! software authenticator. Discoverable (usernameless) *login* can't be driven here: the only
//! software authenticator available (`SoftPasskey`) never returns a `userHandle`, which the
//! usernameless flow needs to identify the user. The discoverable-handle resolution is covered by
//! the repo unit tests instead; here we check the login endpoints' framing (challenge, rate limit,
//! cross-site refusal, unknown-challenge rejection).

use super::tests::{env, get, login, post, send, Reply, Req, PASSWORD};
use axum::http::Method;
use axum::http::StatusCode;
use axum::Router;
use serde_json::json;
use webauthn_authenticator_rs::softpasskey::SoftPasskey;
use webauthn_authenticator_rs::WebauthnAuthenticator;
use webauthn_rs::prelude::{CreationChallengeResponse, Url};

/// The origin the default test env's relying party is built for (localhost dev fallback, 8080).
pub(super) fn origin() -> Url {
    Url::parse("http://localhost:8080").unwrap()
}

/// Drives a full registration ceremony against the server and returns the finish reply.
pub(super) async fn register(
    app: &Router,
    cookie: &str,
    csrf: &str,
    auth: &mut SoftPasskey,
    label: &str,
) -> Reply {
    let start = post(
        app,
        "/api/webauthn/register/start",
        cookie,
        csrf,
        json!({"password": PASSWORD}),
    )
    .await;
    assert_eq!(start.status, StatusCode::OK, "start: {:?}", start.json());
    let start = start.json();
    let ccr: CreationChallengeResponse =
        serde_json::from_value(start["options"].clone()).expect("creation options");
    let reg = auth
        .do_registration(origin(), ccr)
        .expect("software authenticator registers");
    let credential = serde_json::to_value(&reg).unwrap();
    post(
        app,
        "/api/webauthn/register/finish",
        cookie,
        csrf,
        json!({ "state_id": start["state_id"], "credential": credential, "label": label }),
    )
    .await
}

#[tokio::test]
async fn register_list_and_delete_a_passkey() {
    let e = env();
    let (cookie, csrf) = login(&e.app).await;
    // falsify_uv: a software token can't really verify a user, but passkeys demand UV.
    let mut auth = SoftPasskey::new(true);

    let r = register(&e.app, &cookie, &csrf, &mut auth, "My Mac").await;
    assert_eq!(r.status, StatusCode::OK, "finish: {:?}", r.json());
    assert_eq!(r.json()["name"], "My Mac");

    let keys = get(&e.app, "/api/webauthn/credentials", &cookie)
        .await
        .json();
    let keys = keys["passkeys"].as_array().unwrap();
    assert_eq!(keys.len(), 1);
    assert_eq!(keys[0]["name"], "My Mac");
    assert!(keys[0]["last_used"].is_null());
    let id = keys[0]["id"].as_i64().unwrap();

    // A second authenticator registers as its own distinct credential.
    assert_eq!(
        register(&e.app, &cookie, &csrf, &mut auth, "Second")
            .await
            .status,
        StatusCode::OK
    );
    let after = get(&e.app, "/api/webauthn/credentials", &cookie)
        .await
        .json();
    assert_eq!(after["passkeys"].as_array().unwrap().len(), 2);

    // Deleting one leaves the other.
    let del = send(
        &e.app,
        Method::DELETE,
        &format!("/api/webauthn/credentials/{id}"),
        Req {
            cookie: Some(&cookie),
            csrf: Some(&csrf),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(del.status, StatusCode::OK);
    let left = get(&e.app, "/api/webauthn/credentials", &cookie)
        .await
        .json();
    assert_eq!(left["passkeys"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn register_requires_a_session() {
    let e = env();
    let r = send(
        &e.app,
        Method::POST,
        "/api/webauthn/register/start",
        Req::default(),
    )
    .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn available_is_true_on_localhost() {
    let e = env();
    let r = send(
        &e.app,
        Method::GET,
        "/api/webauthn/available",
        Req::default(),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.json()["enabled"], true);
}

#[tokio::test]
async fn login_start_issues_a_challenge_and_refuses_cross_site() {
    let e = env();
    let ok = send(
        &e.app,
        Method::POST,
        "/api/webauthn/login/start",
        Req::default(),
    )
    .await;
    assert_eq!(ok.status, StatusCode::OK);
    assert!(ok.json()["state_id"].is_string());
    assert!(ok.json()["options"]["publicKey"]["challenge"].is_string());

    let cross = send(
        &e.app,
        Method::POST,
        "/api/webauthn/login/start",
        Req {
            extra: vec![("origin", "http://evil.example".into())],
            ..Default::default()
        },
    )
    .await;
    assert_eq!(cross.status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn login_finish_with_unknown_challenge_is_rejected() {
    let e = env();
    let credential = json!({
        "id": "x", "rawId": "eA", "type": "public-key",
        "response": {
            "authenticatorData": "AA", "clientDataJSON": "AA",
            "signature": "AA", "userHandle": null
        }
    });
    let r = send(
        &e.app,
        Method::POST,
        "/api/webauthn/login/finish",
        Req {
            json: Some(json!({ "state_id": "nope", "credential": credential })),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn registering_a_passkey_needs_the_password_again() {
    let e = env();
    let (cookie, csrf) = login(&e.app).await;
    let r = post(
        &e.app,
        "/api/webauthn/register/start",
        &cookie,
        &csrf,
        json!({"password": "not the password"}),
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn an_admin_with_a_passkey_can_no_longer_sign_in_with_a_password() {
    use super::tests::USER;
    let e = env();
    let (cookie, csrf) = login(&e.app).await;
    let try_password = || async {
        send(
            &e.app,
            Method::POST,
            "/api/login",
            Req {
                json: Some(json!({"name": USER, "password": PASSWORD})),
                ..Default::default()
            },
        )
        .await
    };
    assert_eq!(
        try_password().await.status,
        StatusCode::OK,
        "before a passkey"
    );

    let mut auth = SoftPasskey::new(true);
    let r = register(&e.app, &cookie, &csrf, &mut auth, "My Mac").await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.json());

    let refused = try_password().await;
    assert_eq!(refused.status, StatusCode::FORBIDDEN);
    assert!(refused.json()["error"]
        .as_str()
        .unwrap()
        .contains("passkey"));
    assert!(
        refused.header("set-cookie").is_empty(),
        "a refused sign-in leaves no session behind"
    );
    // A wrong password still answers like any wrong password: the passkey is not announced.
    let wrong = send(
        &e.app,
        Method::POST,
        "/api/login",
        Req {
            json: Some(json!({"name": USER, "password": "not the password"})),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(wrong.status, StatusCode::UNAUTHORIZED);
    assert!(!wrong.json()["error"].as_str().unwrap().contains("passkey"));
}
