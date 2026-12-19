use super::access_tests::{status, world, World};
use super::tests::*;
use axum::http::{Method, StatusCode};
use image::{DynamicImage, Rgb, RgbImage};
use std::io::Cursor;

fn photo() -> Vec<u8> {
    let img = RgbImage::from_fn(
        800,
        600,
        |x, y| Rgb([u8::try_from((x + y) / 6).unwrap(); 3]),
    );
    let mut v = Vec::new();
    DynamicImage::ImageRgb8(img)
        .write_to(&mut Cursor::new(&mut v), image::ImageFormat::Png)
        .unwrap();
    v
}

async fn put(w: &World, name: &str, uri: &str, raw: Vec<u8>) -> Reply {
    let (tok, csrf) = super::access_tests::who(w, name);
    send_bytes(&w.e.app, Method::PUT, uri, tok, csrf, raw).await
}

const COVER: &str = "/api/projects/shared/cover";

#[tokio::test]
async fn editors_set_a_cover_and_everyone_with_access_sees_a_dithered_plate() {
    let w = world().await;
    assert_eq!(
        put(&w, "eddie", COVER, photo()).await.status,
        StatusCode::OK
    );

    let (tok, _) = super::access_tests::who(&w, "vera");
    let r = get(&w.e.app, COVER, tok).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.header("content-type"), "image/png");
    assert_eq!(r.header("x-content-type-options"), "nosniff");
    let plate = image::load_from_memory(&r.body).unwrap().to_luma_alpha8();
    assert_eq!((plate.width(), plate.height()), (640, 480));
    assert!(plate.pixels().all(|p| p.0 == [0, 255] || p.0 == [0, 0]));

    let list = get(&w.e.app, "/api/projects", tok).await.json();
    let shared = list["projects"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "shared")
        .unwrap();
    assert!(shared["cover"].is_u64());

    let etag = r.header("etag").to_owned();
    let again = get_if_none_match(&w.e.app, COVER, tok, &etag).await;
    assert_eq!(again.status, StatusCode::NOT_MODIFIED);
}

#[tokio::test]
async fn viewers_and_strangers_cannot_change_it_or_even_see_it_exists() {
    let w = world().await;
    assert_eq!(
        put(&w, "vera", COVER, photo()).await.status,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        put(&w, "sam", COVER, photo()).await.status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        status(&w, "vera", Method::DELETE, COVER, None).await,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        status(&w, "sam", Method::GET, COVER, None).await,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        status(&w, "olga", Method::GET, COVER, None).await,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn cover_writes_need_csrf() {
    let w = world().await;
    let (tok, _) = super::access_tests::who(&w, "olga");
    let r = send(
        &w.e.app,
        Method::PUT,
        COVER,
        Req {
            cookie: Some(tok),
            raw: Some(photo()),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn not_a_picture_is_a_clear_400_and_keeps_the_old_cover() {
    let w = world().await;
    assert_eq!(put(&w, "olga", COVER, photo()).await.status, StatusCode::OK);
    let bad = put(&w, "olga", COVER, b"<svg onload=alert(1)/>".to_vec()).await;
    assert_eq!(bad.status, StatusCode::BAD_REQUEST);
    assert!(bad.json()["error"].as_str().unwrap().contains("picture"));
    assert_eq!(
        status(&w, "olga", Method::GET, COVER, None).await,
        StatusCode::OK
    );
}

#[tokio::test]
async fn removing_the_cover_falls_back_to_none() {
    let w = world().await;
    put(&w, "olga", COVER, photo()).await;
    assert_eq!(
        status(&w, "eddie", Method::DELETE, COVER, None).await,
        StatusCode::OK
    );
    assert_eq!(
        status(&w, "olga", Method::GET, COVER, None).await,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn deleting_a_project_takes_its_cover_with_it() {
    let w = world().await;
    put(&w, "olga", COVER, photo()).await;
    let s = status(
        &w,
        "olga",
        Method::DELETE,
        "/api/projects/shared?confirm=shared",
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(
        status(&w, "olga", Method::GET, COVER, None).await,
        StatusCode::NOT_FOUND
    );
}

fn plate_of(v: &serde_json::Value) -> u64 {
    v["projects"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "shared")
        .unwrap()["plate"]
        .as_u64()
        .unwrap()
}

#[tokio::test]
async fn editors_reroll_a_plate_and_everyone_sees_the_new_one() {
    let w = world().await;
    let uri = "/api/projects/shared/plate";
    let (vera, _) = super::access_tests::who(&w, "vera");
    let before = plate_of(&get(&w.e.app, "/api/projects", vera).await.json());

    assert_eq!(
        status(&w, "vera", Method::POST, uri, None).await,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        status(&w, "sam", Method::POST, uri, None).await,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        plate_of(&get(&w.e.app, "/api/projects", vera).await.json()),
        before
    );

    assert_eq!(
        status(&w, "eddie", Method::POST, uri, None).await,
        StatusCode::OK
    );
    let after = plate_of(&get(&w.e.app, "/api/projects", vera).await.json());
    assert_ne!(after, before);
}
