use super::access_tests::world;
use super::tests::*;
use axum::http::{Method, StatusCode};
use axum::Router;
use serde_json::{json, Value};

const PW: &str = "listen-only-please";

async fn enable(app: &Router, who: &(String, String), on: bool) -> StatusCode {
    post(
        app,
        "/api/projects/shared/shares/enable",
        &who.0,
        &who.1,
        json!({ "on": on }),
    )
    .await
    .status
}

async fn create(app: &Router, who: &(String, String), body: Value) -> Reply {
    post(app, "/api/projects/shared/shares", &who.0, &who.1, body).await
}

async fn visit(app: &Router, method: Method, uri: &str, body: Option<Value>) -> Reply {
    send(
        app,
        method,
        uri,
        Req {
            json: body,
            ..Default::default()
        },
    )
    .await
}

async fn unlock(app: &Router, url: &str, password: &str) -> Reply {
    visit(
        app,
        Method::POST,
        &format!("{url}/unlock"),
        Some(json!({ "password": password })),
    )
    .await
}

/// A link on the shared project, opened with its password: `(url, unlock token)`.
async fn opened(app: &Router, who: &(String, String), body: Value) -> (String, String) {
    let made = create(app, who, body).await;
    assert_eq!(made.status, StatusCode::OK, "{:?}", made.json());
    let url = made.json()["url"].as_str().unwrap().to_owned();
    let u = unlock(app, &url, PW).await.json()["unlock"]
        .as_str()
        .unwrap()
        .to_owned();
    (url, u)
}

#[tokio::test]
async fn only_an_owner_turns_links_on_and_nothing_is_made_while_they_are_off() {
    let w = world().await;
    let app = &w.e.app;
    let body = json!({ "password": PW, "days": 7 });
    assert_eq!(
        create(app, &w.eddie, body.clone()).await.status,
        StatusCode::FORBIDDEN,
        "off by default"
    );
    assert_eq!(enable(app, &w.eddie, true).await, StatusCode::FORBIDDEN);
    assert_eq!(enable(app, &w.vera, true).await, StatusCode::FORBIDDEN);
    assert_eq!(enable(app, &w.sam, true).await, StatusCode::NOT_FOUND);
    assert_eq!(enable(app, &w.olga, true).await, StatusCode::OK);
    assert_eq!(
        create(app, &w.vera, body.clone()).await.status,
        StatusCode::FORBIDDEN,
        "a viewer can't"
    );
    assert_eq!(
        create(app, &w.sam, body.clone()).await.status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(create(app, &w.eddie, body).await.status, StatusCode::OK);
}

#[tokio::test]
async fn a_link_needs_a_decent_password_a_bounded_expiry_and_a_real_file() {
    let w = world().await;
    let app = &w.e.app;
    enable(app, &w.olga, true).await;
    for body in [
        json!({ "password": "short", "days": 7 }),
        json!({ "password": PW, "days": 0 }),
        json!({ "password": PW, "days": 366 }),
        json!({ "password": PW, "days": 7, "path": "nope.wav" }),
    ] {
        let r = create(app, &w.eddie, body.clone()).await;
        assert!(r.status.is_client_error(), "{body} gave {}", r.status);
    }
    assert!(
        create(app, &w.eddie, json!({ "password": PW }))
            .await
            .status
            .is_client_error(),
        "an expiry is required"
    );
}

#[tokio::test]
async fn a_visitor_needs_the_password_and_then_sees_only_what_was_shared() {
    let w = world().await;
    let app = &w.e.app;
    enable(app, &w.olga, true).await;
    let (url, u) = opened(
        app,
        &w.eddie,
        json!({ "password": PW, "days": 7, "path": "notes.txt", "allow_download": true }),
    )
    .await;

    let wrong = unlock(app, &url, "not the password").await;
    assert_eq!(wrong.status, StatusCode::UNAUTHORIZED);
    assert!(
        wrong.headers.get("set-cookie").is_none(),
        "a visitor never gets a session"
    );
    let no_unlock = visit(app, Method::GET, &format!("{url}/info"), None).await;
    assert_eq!(no_unlock.status, StatusCode::UNAUTHORIZED);

    let info = visit(app, Method::GET, &format!("{url}/info?u={u}"), None).await;
    assert_eq!(info.status, StatusCode::OK);
    let listed: Vec<String> = info.json()["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["path"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(listed, ["notes.txt"]);

    let file = visit(
        app,
        Method::GET,
        &format!("{url}/file?u={u}&path=notes.txt"),
        None,
    )
    .await;
    assert_eq!(file.status, StatusCode::OK);
    assert_eq!(file.body, b"hello notes");
    assert!(file.header("cache-control").contains("no-store"));
    // Another file of the same version, a path trick, another project's file: none of it.
    for path in [
        "song.wav",
        "../secret/plans.txt",
        "plans.txt",
        "dir/ün\u{ef}.txt",
    ] {
        let r = visit(
            app,
            Method::GET,
            &format!("{url}/file?u={u}&path={path}"),
            None,
        )
        .await;
        assert!(
            r.status == StatusCode::NOT_FOUND || r.status == StatusCode::BAD_REQUEST,
            "{path}: {}",
            r.status
        );
    }
}

#[tokio::test]
async fn downloads_only_when_the_link_allows_them() {
    let w = world().await;
    let app = &w.e.app;
    enable(app, &w.olga, true).await;
    let (play, pu) = opened(app, &w.eddie, json!({ "password": PW, "days": 7 })).await;
    let (dl, du) = opened(
        app,
        &w.eddie,
        json!({ "password": PW, "days": 7, "allow_download": true }),
    )
    .await;
    let uri = |url: &str, u: &str| format!("{url}/file?u={u}&path=notes.txt&download=1");
    assert_eq!(
        visit(app, Method::GET, &uri(&play, &pu), None).await.status,
        StatusCode::FORBIDDEN
    );
    let got = visit(app, Method::GET, &uri(&dl, &du), None).await;
    assert_eq!(got.status, StatusCode::OK);
    assert!(got.header("content-disposition").starts_with("attachment"));
}

#[tokio::test]
async fn without_downloads_a_link_serves_only_what_the_page_can_play_or_show() {
    let w = world().await;
    let app = &w.e.app;
    enable(app, &w.olga, true).await;
    let (play, pu) = opened(app, &w.eddie, json!({ "password": PW, "days": 7 })).await;
    let (dl, du) = opened(
        app,
        &w.eddie,
        json!({ "password": PW, "days": 7, "allow_download": true }),
    )
    .await;
    // No `download` flag anywhere: leaving it out used to get the file.
    for (path, playable) in [
        ("song.wav", true),
        ("logo.svg", true),
        ("session.als", false),
        ("notes.txt", false),
        ("evil.html", false),
    ] {
        let want = if playable {
            StatusCode::OK
        } else {
            StatusCode::FORBIDDEN
        };
        for method in [Method::GET, Method::HEAD] {
            let uri = format!("{play}/file?u={pu}&path={path}");
            let r = visit(app, method.clone(), &uri, None).await;
            assert_eq!(r.status, want, "{method} {path}");
        }
        let r = visit(
            app,
            Method::GET,
            &format!("{dl}/file?u={du}&path={path}"),
            None,
        )
        .await;
        assert_eq!(r.status, StatusCode::OK, "{path} with downloads on");
    }
    let als = visit(
        app,
        Method::GET,
        &format!("{dl}/file?u={du}&path=session.als"),
        None,
    )
    .await;
    assert_eq!(als.body, b"project file");
}

#[tokio::test]
async fn an_unlock_opens_only_its_own_link() {
    let w = world().await;
    let app = &w.e.app;
    enable(app, &w.olga, true).await;
    let (a, ua) = opened(app, &w.eddie, json!({ "password": PW, "days": 7 })).await;
    let (b, _) = opened(app, &w.eddie, json!({ "password": PW, "days": 7 })).await;
    assert_ne!(a, b);
    assert_eq!(
        visit(app, Method::GET, &format!("{b}/info?u={ua}"), None)
            .await
            .status,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn revoking_or_switching_off_ends_a_link_at_once() {
    let w = world().await;
    let app = &w.e.app;
    enable(app, &w.olga, true).await;
    let (url, u) = opened(app, &w.eddie, json!({ "password": PW, "days": 7 })).await;
    let info = format!("{url}/info?u={u}");
    assert_eq!(
        visit(app, Method::GET, &info, None).await.status,
        StatusCode::OK
    );
    let listed = get(app, "/api/projects/shared/shares", &w.eddie.0)
        .await
        .json();
    let id = listed["links"][0]["id"].as_i64().unwrap();
    assert!(!listed.to_string().contains(url.trim_start_matches("/s/")));
    let gone = delete_as(
        app,
        &format!("/api/projects/shared/shares/{id}"),
        &w.eddie.0,
        &w.eddie.1,
    )
    .await;
    assert_eq!(gone.status, StatusCode::OK);
    assert_eq!(
        visit(app, Method::GET, &info, None).await.status,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(unlock(app, &url, PW).await.status, StatusCode::UNAUTHORIZED);

    let (url, u) = opened(app, &w.eddie, json!({ "password": PW, "days": 7 })).await;
    enable(app, &w.olga, false).await;
    assert_eq!(
        visit(app, Method::GET, &format!("{url}/info?u={u}"), None)
            .await
            .status,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn guessing_a_password_runs_into_a_limit() {
    let w = world().await;
    let app = &w.e.app;
    enable(app, &w.olga, true).await;
    let (url, _) = opened(app, &w.eddie, json!({ "password": PW, "days": 7 })).await;
    let mut limited = false;
    for i in 0..15 {
        let r = unlock(app, &url, &format!("guess number {i}")).await;
        if r.status == StatusCode::TOO_MANY_REQUESTS {
            limited = true;
            break;
        }
        assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    }
    assert!(limited, "fifteen wrong guesses were all answered");
    assert_eq!(
        unlock(app, &url, PW).await.status,
        StatusCode::TOO_MANY_REQUESTS,
        "even the right one waits"
    );
}

#[tokio::test]
async fn an_unknown_token_looks_like_a_wrong_password() {
    let w = world().await;
    let app = &w.e.app;
    let r = unlock(app, "/s/0000", PW).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    assert_eq!(
        visit(app, Method::GET, "/s/0000/info?u=x", None)
            .await
            .status,
        StatusCode::UNAUTHORIZED
    );
    // The page is the same whatever the address.
    let page = visit(app, Method::GET, "/s/0000", None).await;
    assert_eq!(page.status, StatusCode::OK);
    assert!(page.header("content-type").starts_with("text/html"));
    assert!(page
        .header("content-security-policy")
        .contains("script-src 'self'"));
}

#[tokio::test]
async fn a_purge_ends_a_link_to_the_purged_file_and_takes_it_out_of_the_others() {
    let w = world().await;
    let app = &w.e.app;
    enable(app, &w.olga, true).await;
    let (to_notes, un) = opened(
        app,
        &w.olga,
        json!({ "password": PW, "days": 7, "path": "notes.txt" }),
    )
    .await;
    let (to_all, ua) = opened(app, &w.olga, json!({ "password": PW, "days": 7 })).await;
    let (to_song, us) = opened(
        app,
        &w.olga,
        json!({ "password": PW, "days": 7, "path": "song.wav" }),
    )
    .await;
    let purged = post(
        app,
        "/api/projects/shared/purge",
        &w.olga.0,
        &w.olga.1,
        json!({ "paths": ["notes.txt"], "confirm": "shared" }),
    )
    .await;
    assert_eq!(purged.status, StatusCode::OK, "{:?}", purged.json());
    // The old objects stay until gc, but no link reaches them.
    let status = |uri: String| async move { visit(app, Method::GET, &uri, None).await.status };
    assert_eq!(
        status(format!("{to_notes}/info?u={un}")).await,
        StatusCode::UNAUTHORIZED
    );
    assert_ne!(
        status(format!("{to_notes}/file?u={un}&path=notes.txt")).await,
        StatusCode::OK
    );
    let all = visit(app, Method::GET, &format!("{to_all}/info?u={ua}"), None).await;
    assert_eq!(all.status, StatusCode::OK);
    assert!(
        !all.json().to_string().contains("notes.txt"),
        "{:?}",
        all.json()
    );
    assert_ne!(
        status(format!("{to_all}/file?u={ua}&path=notes.txt")).await,
        StatusCode::OK
    );
    // A link to a file the purge left alone keeps working.
    assert_eq!(
        status(format!("{to_song}/file?u={us}&path=song.wav")).await,
        StatusCode::OK
    );
}
