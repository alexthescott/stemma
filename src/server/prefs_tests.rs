//! Interface preferences over HTTP: per user, validated, CSRF-protected, and applied by
//! `/theme.js` before the page paints.

use super::auth;
use super::tests::*;
use axum::http::{Method, StatusCode};
use axum::Router;
use serde_json::json;

const OTHER: &str = "bo";
const OTHER_PASSWORD: &str = "another long password";

fn two_users() -> Env {
    env_with(|r| {
        r.create_user(OTHER, &auth::hash_password(OTHER_PASSWORD).unwrap())
            .unwrap();
    })
}

async fn login_other(app: &Router) -> (String, String) {
    let r = send(
        app,
        Method::POST,
        "/api/login",
        Req {
            json: Some(json!({"name": OTHER, "password": OTHER_PASSWORD})),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    let cookie = r
        .header("set-cookie")
        .strip_prefix("stemma_session=")
        .and_then(|s| s.split(';').next())
        .unwrap()
        .to_owned();
    (cookie, r.json()["csrf"].as_str().unwrap().to_owned())
}

async fn theme_js(app: &Router, cookie: Option<&str>) -> Reply {
    send(
        app,
        Method::GET,
        "/theme.js",
        Req {
            cookie,
            ..Default::default()
        },
    )
    .await
}

fn text(r: &Reply) -> String {
    String::from_utf8(r.body.clone()).unwrap()
}

#[tokio::test]
async fn prefs_need_a_session_and_csrf() {
    let e = env();
    let r = send(&e.app, Method::GET, "/api/me/prefs", Req::default()).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);

    let (cookie, _) = login(&e.app).await;
    let r = send(
        &e.app,
        Method::POST,
        "/api/me/prefs",
        Req {
            cookie: Some(&cookie),
            json: Some(json!({"theme": "dark"})),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert_eq!(
        get(&e.app, "/api/me/prefs", &cookie).await.json()["theme"],
        "system"
    );
}

#[tokio::test]
async fn defaults_then_saved_values_and_presets_listed() {
    let e = env();
    let (cookie, csrf) = login(&e.app).await;
    let v = get(&e.app, "/api/me/prefs", &cookie).await.json();
    assert_eq!(v["accent"], "signal");
    assert_eq!(v["theme"], "system");
    assert_eq!(v["palette"]["light"]["fill"], "#ff4a1c");
    let ids: Vec<&str> = v["presets"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids[0], "signal");
    assert!(ids.contains(&"none"));

    let v = post(
        &e.app,
        "/api/me/prefs",
        &cookie,
        &csrf,
        json!({"accent": "#3FD0C9", "theme": "dark"}),
    )
    .await
    .json();
    assert_eq!(v["accent"], "#3fd0c9");
    assert_eq!(v["theme"], "dark");
    assert_eq!(v["palette"]["dark"]["fill"], "#3fd0c9");
    // Saving one setting leaves the other alone.
    let v = post(
        &e.app,
        "/api/me/prefs",
        &cookie,
        &csrf,
        json!({"theme": "light"}),
    )
    .await
    .json();
    assert_eq!(
        (v["accent"].as_str(), v["theme"].as_str()),
        (Some("#3fd0c9"), Some("light"))
    );
}

#[tokio::test]
async fn bad_values_are_refused_and_nothing_changes() {
    let e = env();
    let (cookie, csrf) = login(&e.app).await;
    for body in [
        json!({"accent": "orange"}),
        json!({"accent": "#fff"}),
        json!({"accent": "cobalt", "theme": "sepia"}),
    ] {
        let r = post(&e.app, "/api/me/prefs", &cookie, &csrf, body.clone()).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{body}");
    }
    let r = post(
        &e.app,
        "/api/me/prefs",
        &cookie,
        &csrf,
        json!({"font": "comic"}),
    )
    .await;
    assert!(r.status.is_client_error());
    let v = get(&e.app, "/api/me/prefs", &cookie).await.json();
    assert_eq!(
        (v["accent"].as_str(), v["theme"].as_str()),
        (Some("signal"), Some("system"))
    );
}

#[tokio::test]
async fn prefs_are_per_user() {
    let e = two_users();
    let (a, a_csrf) = login(&e.app).await;
    let (b, _) = login_other(&e.app).await;
    post(
        &e.app,
        "/api/me/prefs",
        &a,
        &a_csrf,
        json!({"accent": "acid", "theme": "dark"}),
    )
    .await;
    let v = get(&e.app, "/api/me/prefs", &b).await.json();
    assert_eq!(
        (v["accent"].as_str(), v["theme"].as_str()),
        (Some("signal"), Some("system"))
    );
    assert!(text(&theme_js(&e.app, Some(&b)).await).contains("#ff4a1c"));
    assert!(text(&theme_js(&e.app, Some(&a)).await).contains("#b8f400"));
}

#[tokio::test]
async fn theme_js_applies_the_callers_prefs_or_the_defaults() {
    let e = env();
    // Signed out, or with a cookie that isn't a session: the defaults, no forced theme.
    for cookie in [None, Some("not-a-real-session")] {
        let r = theme_js(&e.app, cookie).await;
        assert_eq!(r.status, StatusCode::OK);
        assert!(r.header("content-type").starts_with("text/javascript"));
        assert_eq!(r.header("cache-control"), "no-store");
        let js = text(&r);
        assert!(js.contains("\"--sig-l\":\"#ff4a1c\""), "{js}");
        assert!(js.contains("documentElement,null,"), "{js}");
    }

    let (cookie, csrf) = login(&e.app).await;
    post(
        &e.app,
        "/api/me/prefs",
        &cookie,
        &csrf,
        json!({"accent": "cobalt", "theme": "dark"}),
    )
    .await;
    let js = text(&theme_js(&e.app, Some(&cookie)).await);
    assert!(js.contains("documentElement,\"dark\","), "{js}");
    assert!(js.contains("\"--sig-l\":\"#2f5bff\""), "{js}");
    assert!(js.contains("\"--on-sig-l\":\"#ffffff\""), "{js}");
    assert!(js.contains("\"--sig-d\":\"#6b88ff\""), "{js}");
}

/// Device-independent settings follow the account: saved once, read back on every device, kept
/// per person, and anything not on the list is refused.
#[tokio::test]
async fn ui_settings_follow_the_account_and_are_validated() {
    let e = two_users();
    let (cookie, csrf) = login(&e.app).await;
    let (other, other_csrf) = login_other(&e.app).await;

    let v = get(&e.app, "/api/me/prefs", &cookie).await.json();
    assert_eq!(v["ui"], json!({}), "nothing chosen yet");

    let v = post(
        &e.app,
        "/api/me/prefs",
        &cookie,
        &csrf,
        json!({"ui": {"fileView": "list", "autoNext": "off", "historyRail": "wide"}}),
    )
    .await
    .json();
    assert_eq!(v["ui"]["fileView"], "list");
    assert_eq!(
        v["ui"]["historyRail"], "wide",
        "the project page remembers a widened history"
    );
    assert_eq!(v["theme"], "system", "the colour settings are untouched");

    // Another device, same account: the same answer. Another person: their own answer.
    assert_eq!(
        get(&e.app, "/api/me/prefs", &cookie).await.json()["ui"]["autoNext"],
        "off"
    );
    assert_eq!(
        get(&e.app, "/api/me/prefs", &other).await.json()["ui"],
        json!({})
    );

    // A value off the list, or a name off the list, stores nothing at all.
    for bad in [
        json!({"ui": {"fileView": "mosaic"}}),
        json!({"ui": {"fileView": "list", "nope": "x"}}),
        json!({"ui": {"historyRail": "huge"}}),
    ] {
        let r = post(&e.app, "/api/me/prefs", &cookie, &csrf, bad).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST);
    }
    assert_eq!(
        get(&e.app, "/api/me/prefs", &cookie).await.json()["ui"]["fileView"],
        "list"
    );
    let _ = other_csrf;
}
