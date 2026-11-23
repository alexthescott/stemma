//! `/api/events`: behind sign-in, an event stream, and told about changes but not reads.

use super::tests::*;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::json;
use std::time::Duration;
use tower::ServiceExt;

/// Opens the stream the way a page does and hands back the response without waiting for it to end.
async fn open(e: &Env, cookie: Option<&str>) -> axum::response::Response {
    let mut b = Request::builder()
        .method(Method::GET)
        .uri("/api/events")
        .header("host", "localhost")
        .extension(axum::extract::ConnectInfo(std::net::SocketAddr::from((
            [127, 0, 0, 1],
            50000,
        ))));
    if let Some(c) = cookie {
        b = b.header("cookie", format!("{}={c}", super::session::COOKIE_NAME));
    }
    e.app
        .clone()
        .oneshot(b.body(Body::empty()).unwrap())
        .await
        .unwrap()
}

/// The text that has arrived so far, waiting a moment for more.
async fn heard(body: &mut Body, want: &str) -> String {
    let mut text = String::new();
    while !text.contains(want) {
        match tokio::time::timeout(Duration::from_secs(5), body.frame()).await {
            Ok(Some(Ok(frame))) => {
                if let Some(data) = frame.data_ref() {
                    text.push_str(&String::from_utf8_lossy(data));
                }
            }
            _ => break,
        }
    }
    text
}

#[tokio::test]
async fn the_stream_needs_a_sign_in() {
    let e = env();
    assert_eq!(open(&e, None).await.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn a_signed_in_page_gets_a_live_uncompressed_stream_that_hears_changes_and_not_reads() {
    let e = env();
    let (cookie, csrf) = e.admin().await;
    let res = open(&e, Some(&cookie)).await;
    assert_eq!(res.status(), StatusCode::OK);
    let ct = res.headers()["content-type"].to_str().unwrap().to_owned();
    assert!(ct.starts_with("text/event-stream"), "{ct}");
    assert!(
        !res.headers().contains_key("content-encoding"),
        "events must not be held back by compression"
    );
    let mut body = res.into_body();
    assert!(heard(&mut body, "event: hello")
        .await
        .contains("event: hello"));

    // A read says nothing...
    get(&e.app, "/api/projects", &cookie).await;
    // ...a change does.
    let made = post(
        &e.app,
        "/api/projects",
        &cookie,
        &csrf,
        json!({"name": "demo"}),
    )
    .await;
    assert!(made.status.is_success(), "{:?}", made.status);
    let text = heard(&mut body, "event: sync").await;
    assert!(text.contains("event: sync"), "{text}");
    // Nothing in an event names what changed.
    assert!(!text.contains("demo"), "{text}");
}

#[tokio::test]
async fn a_refused_change_says_nothing() {
    let e = env();
    let (cookie, csrf) = e.admin().await;
    let res = open(&e, Some(&cookie)).await;
    let mut body = res.into_body();
    heard(&mut body, "event: hello").await;
    let refused = post(&e.app, "/api/projects", &cookie, &csrf, json!({"name": ""})).await;
    assert!(!refused.status.is_success());
    let text = tokio::time::timeout(Duration::from_millis(300), heard(&mut body, "event: sync"))
        .await
        .unwrap_or_default();
    assert!(!text.contains("event: sync"), "{text}");
}

#[tokio::test]
async fn an_event_names_the_page_that_made_the_change_so_it_can_skip_its_own() {
    let e = env();
    let (cookie, csrf) = e.admin().await;
    let mut body = open(&e, Some(&cookie)).await.into_body();
    heard(&mut body, "event: hello").await;
    let made = send(
        &e.app,
        Method::POST,
        "/api/projects",
        Req {
            cookie: Some(&cookie),
            csrf: Some(&csrf),
            json: Some(json!({"name": "demo"})),
            extra: vec![("x-stemma-page", "ab12cd34".to_owned())],
            ..Default::default()
        },
    )
    .await;
    assert!(made.status.is_success());
    let text = heard(&mut body, "ab12cd34").await;
    assert!(text.contains(r#""from":"ab12cd34""#), "{text}");
}
