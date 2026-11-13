use super::tests::*;
use axum::http::{Method, StatusCode};
use axum::Router;
use serde_json::{json, Value};

/// Admin adds `name`; returns the invite token.
async fn add(app: &Router, tok: &str, csrf: &str, name: &str, role: &str) -> String {
    let r = post(
        app,
        "/api/users",
        tok,
        csrf,
        json!({"name": name, "role": role}),
    )
    .await;
    assert_eq!(
        r.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&r.body)
    );
    r.json()["token"].as_str().unwrap().to_owned()
}

async fn accept(app: &Router, token: &str, password: &str) -> Reply {
    send(
        app,
        Method::POST,
        &format!("/api/invites/{token}"),
        Req {
            json: Some(json!({ "password": password })),
            ..Default::default()
        },
    )
    .await
}

fn cookie_of(r: &Reply) -> String {
    r.header("set-cookie")
        .strip_prefix("stemma_session=")
        .and_then(|s| s.split(';').next())
        .unwrap()
        .to_owned()
}

async fn login_as(app: &Router, name: &str, password: &str) -> Reply {
    send(
        app,
        Method::POST,
        "/api/login",
        Req {
            json: Some(json!({"name": name, "password": password})),
            ..Default::default()
        },
    )
    .await
}

/// Admin + an activated member "buddy" (password "buddy-password").
async fn with_buddy() -> (Env, (String, String), (String, String)) {
    let e = env();
    let admin = e.admin().await;
    let token = add(&e.app, &admin.0, &admin.1, "buddy", "member").await;
    let r = accept(&e.app, &token, "buddy-password").await;
    assert_eq!(r.status, StatusCode::OK);
    let buddy = (cookie_of(&r), r.json()["csrf"].as_str().unwrap().to_owned());
    (e, admin, buddy)
}

#[tokio::test]
async fn me_reports_the_role() {
    let e = env();
    let (tok, _) = e.admin().await;
    assert_eq!(get(&e.app, "/api/me", &tok).await.json()["role"], "admin");
}

#[tokio::test]
async fn invite_flow_end_to_end() {
    let e = env();
    let (tok, csrf) = e.admin().await;
    let token = add(&e.app, &tok, &csrf, "buddy", "member").await;

    // The link shows who it is for, without logging anyone in.
    let info = send(
        &e.app,
        Method::GET,
        &format!("/api/invites/{token}"),
        Req::default(),
    )
    .await;
    assert_eq!(info.json()["user"], "buddy");

    // A pending account cannot log in yet, whatever password is tried.
    assert_eq!(
        login_as(&e.app, "buddy", "").await.status,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        login_as(&e.app, "buddy", "anything at all").await.status,
        StatusCode::UNAUTHORIZED
    );

    // Weak passwords are refused and don't spend the invite.
    assert_eq!(
        accept(&e.app, &token, "short").await.status,
        StatusCode::BAD_REQUEST
    );

    let ok = accept(&e.app, &token, "buddy-password").await;
    assert_eq!(ok.status, StatusCode::OK);
    assert!(ok.header("set-cookie").contains("HttpOnly"));
    let me = get(&e.app, "/api/me", &cookie_of(&ok)).await.json();
    assert_eq!(
        (me["user"].as_str(), me["role"].as_str()),
        (Some("buddy"), Some("member"))
    );

    // Single use, and it can't be probed any more.
    assert_eq!(
        accept(&e.app, &token, "another-password").await.status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        send(
            &e.app,
            Method::GET,
            &format!("/api/invites/{token}"),
            Req::default()
        )
        .await
        .status,
        StatusCode::NOT_FOUND
    );

    // Normal login works with the chosen password.
    assert_eq!(
        login_as(&e.app, "buddy", "buddy-password").await.status,
        StatusCode::OK
    );
    assert_eq!(
        login_as(&e.app, "buddy", "wrong-password").await.status,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn expired_invites_are_refused() {
    let e = env();
    let (tok, csrf) = e.admin().await;
    add(&e.app, &tok, &csrf, "buddy", "member").await;
    {
        let mut repo = crate::repo::Repo::open(&e.dd).unwrap();
        repo.create_invite("buddy", &super::session::token_hash("stale-token"), 1)
            .unwrap();
    }
    assert_eq!(
        send(
            &e.app,
            Method::GET,
            "/api/invites/stale-token",
            Req::default()
        )
        .await
        .status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        accept(&e.app, "stale-token", "buddy-password").await.status,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn members_cannot_manage_users() {
    let (e, _admin, (btok, bcsrf)) = with_buddy().await;
    assert_eq!(
        get(&e.app, "/api/users", &btok).await.status,
        StatusCode::FORBIDDEN
    );
    for (uri, body) in [
        ("/api/users", json!({"name": "x"})),
        ("/api/users/buddy/invite", json!({})),
        ("/api/users/buddy/role", json!({"role": "admin"})),
    ] {
        let r = post(&e.app, uri, &btok, &bcsrf, body).await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{uri}");
    }
    let del = send(
        &e.app,
        Method::DELETE,
        "/api/users/buddy",
        Req {
            cookie: Some(&btok),
            csrf: Some(&bcsrf),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(del.status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn admin_lists_users_and_writes_need_csrf() {
    let (e, (atok, acsrf), _) = with_buddy().await;
    let list = get(&e.app, "/api/users", &atok).await.json();
    let names: Vec<&str> = list["users"]
        .as_array()
        .unwrap()
        .iter()
        .map(|u| u["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["alex", "buddy"]);
    assert_eq!(list["users"][1]["pending"], false);

    let no_csrf = send(
        &e.app,
        Method::POST,
        "/api/users",
        Req {
            cookie: Some(&atok),
            json: Some(json!({"name": "sneaky"})),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(no_csrf.status, StatusCode::FORBIDDEN);
    let dup = post(
        &e.app,
        "/api/users",
        &atok,
        &acsrf,
        json!({"name": "buddy"}),
    )
    .await;
    assert_eq!(dup.status, StatusCode::CONFLICT);
    let bad_name = post(
        &e.app,
        "/api/users",
        &atok,
        &acsrf,
        json!({"name": "has space"}),
    )
    .await;
    assert_eq!(bad_name.status, StatusCode::BAD_REQUEST);
    let bad_role = post(
        &e.app,
        "/api/users",
        &atok,
        &acsrf,
        json!({"name": "z", "role": "root"}),
    )
    .await;
    assert_eq!(bad_role.status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn removing_a_user_kills_their_sessions() {
    let (e, (atok, acsrf), (btok, _)) = with_buddy().await;
    assert_eq!(get(&e.app, "/api/me", &btok).await.status, StatusCode::OK);
    let del = send(
        &e.app,
        Method::DELETE,
        "/api/users/buddy",
        Req {
            cookie: Some(&atok),
            csrf: Some(&acsrf),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(del.status, StatusCode::OK);
    assert_eq!(
        get(&e.app, "/api/me", &btok).await.status,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        login_as(&e.app, "buddy", "buddy-password").await.status,
        StatusCode::UNAUTHORIZED
    );

    // You can't remove yourself or demote the only admin.
    let me = send(
        &e.app,
        Method::DELETE,
        "/api/users/alex",
        Req {
            cookie: Some(&atok),
            csrf: Some(&acsrf),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(me.status, StatusCode::BAD_REQUEST);
    let demote = post(
        &e.app,
        "/api/users/alex/role",
        &atok,
        &acsrf,
        json!({"role": "member"}),
    )
    .await;
    assert_eq!(demote.status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn promoting_changes_what_a_user_may_do() {
    let (e, (atok, acsrf), (btok, _)) = with_buddy().await;
    assert_eq!(
        get(&e.app, "/api/users", &btok).await.status,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        post(
            &e.app,
            "/api/users/buddy/role",
            &atok,
            &acsrf,
            json!({"role": "admin"})
        )
        .await
        .status,
        StatusCode::OK
    );
    assert_eq!(
        get(&e.app, "/api/users", &btok).await.status,
        StatusCode::OK,
        "same session, new role"
    );
}

#[tokio::test]
async fn changing_your_password() {
    let (e, _, (btok, bcsrf)) = with_buddy().await;
    let other = cookie_of(&login_as(&e.app, "buddy", "buddy-password").await);

    let wrong = post(
        &e.app,
        "/api/me/password",
        &btok,
        &bcsrf,
        json!({"current": "nope-nope", "new": "brand-new-password"}),
    )
    .await;
    assert_eq!(wrong.status, StatusCode::FORBIDDEN);
    let weak = post(
        &e.app,
        "/api/me/password",
        &btok,
        &bcsrf,
        json!({"current": "buddy-password", "new": "tiny"}),
    )
    .await;
    assert_eq!(weak.status, StatusCode::BAD_REQUEST);

    let ok = post(
        &e.app,
        "/api/me/password",
        &btok,
        &bcsrf,
        json!({"current": "buddy-password", "new": "brand-new-password"}),
    )
    .await;
    assert_eq!(ok.status, StatusCode::OK);
    assert_eq!(
        get(&e.app, "/api/me", &btok).await.status,
        StatusCode::OK,
        "this session stays"
    );
    assert_eq!(
        get(&e.app, "/api/me", &other).await.status,
        StatusCode::UNAUTHORIZED,
        "other sessions end"
    );
    assert_eq!(
        login_as(&e.app, "buddy", "buddy-password").await.status,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        login_as(&e.app, "buddy", "brand-new-password").await.status,
        StatusCode::OK
    );
}

/// Renaming your own account works from any browser, not just one on the node's computer.
#[tokio::test]
async fn changing_your_name_from_another_computer() {
    let (e, (atok, _), (btok, bcsrf)) = with_buddy().await;
    let rename = |name: &str, current: &str| {
        let body = json!({"name": name, "current": current});
        let (app, tok, csrf) = (e.app.clone(), btok.clone(), bcsrf.clone());
        async move {
            send(
                &app,
                Method::POST,
                "/api/me/name",
                Req {
                    cookie: Some(&tok),
                    csrf: Some(&csrf),
                    json: Some(body),
                    host: Some("stemma.example.com"),
                    from: Some(std::net::SocketAddr::from(([203, 0, 113, 7], 50000))),
                    ..Default::default()
                },
            )
            .await
        }
    };

    assert_eq!(
        rename("buddy2", "nope-nope").await.status,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        rename("has space", "buddy-password").await.status,
        StatusCode::BAD_REQUEST
    );
    let admin = get(&e.app, "/api/me", &atok).await.json()["user"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        rename(&admin, "buddy-password").await.status,
        StatusCode::CONFLICT,
        "a name that is taken"
    );

    let ok = rename("buddy2", "buddy-password").await;
    assert_eq!(
        ok.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&ok.body)
    );
    assert_eq!(
        get(&e.app, "/api/me", &btok).await.json()["user"],
        "buddy2",
        "same session, new name"
    );
    assert_eq!(
        login_as(&e.app, "buddy", "buddy-password").await.status,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        login_as(&e.app, "buddy2", "buddy-password").await.status,
        StatusCode::OK
    );

    // A token left on a laptop can't rename the account.
    let minted = send(
        &e.app,
        Method::POST,
        "/api/token-login",
        Req {
            json: Some(json!({"name": "buddy2", "password": "buddy-password", "device": "laptop"})),
            ..Default::default()
        },
    )
    .await;
    let token = minted.json()["token"].as_str().unwrap().to_owned();
    let by_token = send(
        &e.app,
        Method::POST,
        "/api/me/name",
        Req {
            json: Some(json!({"name": "buddy3", "current": "buddy-password"})),
            extra: vec![("authorization", format!("Bearer {token}"))],
            ..Default::default()
        },
    )
    .await;
    assert_eq!(by_token.status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn reinvite_resets_a_forgotten_password() {
    let (e, (atok, acsrf), (btok, _)) = with_buddy().await;
    let r = post(&e.app, "/api/users/buddy/invite", &atok, &acsrf, json!({})).await;
    assert_eq!(r.status, StatusCode::OK);
    let token = r.json()["token"].as_str().unwrap().to_owned();
    // Until it is used, nothing changes.
    assert_eq!(
        login_as(&e.app, "buddy", "buddy-password").await.status,
        StatusCode::OK
    );
    assert_eq!(
        accept(&e.app, &token, "reset-password-1").await.status,
        StatusCode::OK
    );
    assert_eq!(
        get(&e.app, "/api/me", &btok).await.status,
        StatusCode::UNAUTHORIZED,
        "old sessions end"
    );
    assert_eq!(
        login_as(&e.app, "buddy", "buddy-password").await.status,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        login_as(&e.app, "buddy", "reset-password-1").await.status,
        StatusCode::OK
    );
    let unknown = post(&e.app, "/api/users/ghost/invite", &atok, &acsrf, json!({})).await;
    assert_eq!(unknown.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn guessing_invite_tokens_is_rate_limited() {
    let e = env();
    for i in 0..5 {
        let r = accept(&e.app, &format!("guess-{i}"), "long-enough-password").await;
        assert_eq!(r.status, StatusCode::NOT_FOUND);
    }
    let r = accept(&e.app, "guess-6", "long-enough-password").await;
    assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS);
    let _: Value = r.json();
}

#[tokio::test]
async fn login_and_invite_responses_say_who_and_what_role() {
    let e = env();
    let admin = login_as(&e.app, "alex", PASSWORD).await;
    assert_eq!(
        (admin.json()["user"].as_str(), admin.json()["role"].as_str()),
        (Some("alex"), Some("admin"))
    );
    let (tok, csrf) = e.admin().await;
    let token = add(&e.app, &tok, &csrf, "buddy", "member").await;
    let joined = accept(&e.app, &token, "buddy-password").await;
    assert_eq!(
        (
            joined.json()["user"].as_str(),
            joined.json()["role"].as_str()
        ),
        (Some("buddy"), Some("member"))
    );
}
