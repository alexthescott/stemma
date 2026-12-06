use super::access_tests::{who, world, World};
use super::tests::*;
use axum::http::{Method, StatusCode};
use image::{DynamicImage, Rgb, RgbImage};
use std::io::Cursor;

fn photo(w: u32, h: u32) -> Vec<u8> {
    let img = RgbImage::from_fn(w, h, |x, y| {
        Rgb([
            u8::try_from(x % 256).unwrap(),
            u8::try_from(y % 256).unwrap(),
            90,
        ])
    });
    let mut v = Vec::new();
    DynamicImage::ImageRgb8(img)
        .write_to(&mut Cursor::new(&mut v), image::ImageFormat::Png)
        .unwrap();
    v
}

async fn user_id(w: &World, name: &str) -> i64 {
    let (tok, _) = who(w, name);
    get(&w.e.app, "/api/me", tok).await.json()["id"]
        .as_i64()
        .unwrap()
}

async fn send_raw(w: &World, name: &str, method: Method, raw: Option<Vec<u8>>) -> Reply {
    let (tok, csrf) = who(w, name);
    send(
        &w.e.app,
        method,
        "/api/me/avatar",
        Req {
            cookie: Some(tok.as_str()),
            csrf: Some(csrf.as_str()),
            raw,
            ..Default::default()
        },
    )
    .await
}

#[tokio::test]
async fn people_set_their_own_picture_and_everyone_signed_in_sees_it() {
    let w = world().await;
    let r = send_raw(&w, "vera", Method::PUT, Some(photo(800, 600))).await;
    assert_eq!(r.status, StatusCode::OK);

    let vera = user_id(&w, "vera").await;
    let (eddie_tok, _) = who(&w, "eddie");
    let got = get(&w.e.app, &format!("/api/users/{vera}/avatar"), eddie_tok).await;
    assert_eq!(got.status, StatusCode::OK);
    assert_eq!(got.header("content-type"), "image/png");
    let img = image::load_from_memory(&got.body).unwrap().to_rgba8();
    // Centre-cropped to a square, then scaled.
    assert_eq!((img.width(), img.height()), (256, 256));
}

#[tokio::test]
async fn a_picture_that_is_not_a_picture_is_refused_and_keeps_the_old_one() {
    let w = world().await;
    assert_eq!(
        send_raw(&w, "olga", Method::PUT, Some(photo(40, 40)))
            .await
            .status,
        StatusCode::OK
    );
    let r = send_raw(&w, "olga", Method::PUT, Some(b"not an image".to_vec())).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    let olga = user_id(&w, "olga").await;
    let (tok, _) = who(&w, "admin");
    assert_eq!(
        get(&w.e.app, &format!("/api/users/{olga}/avatar"), tok)
            .await
            .status,
        StatusCode::OK
    );
}

#[tokio::test]
async fn removing_a_picture_falls_back_to_initials_and_a_missing_one_is_404() {
    let w = world().await;
    send_raw(&w, "sam", Method::PUT, Some(photo(64, 64))).await;
    assert_eq!(
        send_raw(&w, "sam", Method::DELETE, None).await.status,
        StatusCode::OK
    );
    let sam = user_id(&w, "sam").await;
    let (tok, _) = who(&w, "admin");
    assert_eq!(
        get(&w.e.app, &format!("/api/users/{sam}/avatar"), tok)
            .await
            .status,
        StatusCode::NOT_FOUND
    );
}

/// A 304 replaces the cached headers, so it must not turn "ask every time" into an hour's cache.
#[tokio::test]
async fn an_unchanged_picture_is_still_asked_for_every_time() {
    let w = world().await;
    send_raw(&w, "vera", Method::PUT, Some(photo(64, 64))).await;
    let (tok, _) = who(&w, "eddie");
    let first = get(&w.e.app, "/api/people/vera/avatar", tok).await;
    let again = send(
        &w.e.app,
        Method::GET,
        "/api/people/vera/avatar",
        Req {
            cookie: Some(tok.as_str()),
            extra: vec![("if-none-match", first.header("etag").to_owned())],
            ..Default::default()
        },
    )
    .await;
    assert_eq!(again.status, StatusCode::NOT_MODIFIED);
    assert_eq!(again.header("cache-control"), "private, no-cache");
    assert_eq!(again.header("etag"), first.header("etag"));
}

#[tokio::test]
async fn signed_out_callers_cannot_read_pictures() {
    let w = world().await;
    let r = send(&w.e.app, Method::GET, "/api/users/1/avatar", Req::default()).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    let r = send(
        &w.e.app,
        Method::GET,
        "/api/people/vera/avatar",
        Req::default(),
    )
    .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn pictures_are_found_by_name_and_a_stranger_has_none() {
    crate::logging::capture();
    let w = world().await;
    send_raw(&w, "vera", Method::PUT, Some(photo(120, 90))).await;
    let (tok, _) = who(&w, "eddie");
    let got = get(&w.e.app, "/api/people/vera/avatar", tok).await;
    assert_eq!(got.status, StatusCode::OK);
    assert_eq!(got.header("content-type"), "image/png");
    assert_eq!(got.header("cache-control"), "private, no-cache");
    for name in ["eddie", "someone-elsewhere"] {
        let (tok, _) = who(&w, "eddie");
        let r = get(&w.e.app, &format!("/api/people/{name}/avatar"), tok).await;
        assert_eq!(r.status, StatusCode::NOT_FOUND, "{name}");
    }
    // Asked for on every page; most people have none. Not a warning.
    let lines = crate::logging::captured();
    assert!(
        !lines
            .iter()
            .any(|l| l.contains("GET /api/people/{name}/avatar → 404")),
        "no picture is not logged: {lines:#?}"
    );
}
