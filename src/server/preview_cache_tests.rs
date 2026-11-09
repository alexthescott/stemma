//! The preview cache screen: what it reports, and that clearing removes derived files only.

use super::tests::*;
use super::{auth, Hash};
use axum::http::StatusCode;
use serde_json::json;

fn put(dir: &std::path::Path, seed: u8, kind: &str, size: usize) -> std::path::PathBuf {
    let hex = Hash::of(&[seed]).to_hex();
    let shard = dir.join(&hex[..2]);
    std::fs::create_dir_all(&shard).unwrap();
    let path = shard.join(format!("{hex}.{kind}.json"));
    std::fs::write(&path, vec![b'x'; size]).unwrap();
    path
}

#[tokio::test]
async fn the_cache_is_listed_by_kind_and_cleared_without_touching_anything_else() {
    let e = env_with(|r| {
        r.create_user("bo", &auth::hash_password("another long password").unwrap())
            .unwrap();
    });
    let dir = e.dd.previews_dir();
    let wave = put(&dir, 1, "waveform", 10);
    let thumb = put(&dir, 2, "thumb256", 100);
    let stray = dir.join("notes.txt");
    std::fs::write(&stray, "mine").unwrap();
    let (cookie, csrf) = login(&e.app).await;

    let r = get(&e.app, "/api/storage/previews", &cookie).await;
    assert_eq!(r.status, StatusCode::OK);
    let j = r.json();
    assert_eq!(
        (j["files"].as_u64(), j["bytes"].as_u64()),
        (Some(2), Some(110))
    );
    assert_eq!(j["kinds"].as_array().unwrap().len(), 2);

    let bad = post(
        &e.app,
        "/api/storage/previews/clear",
        &cookie,
        &csrf,
        json!({"kind": "../x"}),
    )
    .await;
    assert_eq!(bad.status, StatusCode::BAD_REQUEST);

    let one = post(
        &e.app,
        "/api/storage/previews/clear",
        &cookie,
        &csrf,
        json!({"kind": "waveform"}),
    )
    .await;
    assert_eq!(one.status, StatusCode::OK);
    assert_eq!(one.json()["files"], 1);
    assert!(!wave.exists() && thumb.exists());

    let all = post(
        &e.app,
        "/api/storage/previews/clear",
        &cookie,
        &csrf,
        json!({}),
    )
    .await;
    assert_eq!(
        (all.json()["files"].as_u64(), all.json()["bytes"].as_u64()),
        (Some(1), Some(100))
    );
    assert!(!thumb.exists() && stray.exists(), "only preview files go");
}

#[tokio::test]
async fn only_an_admin_sees_or_clears_the_cache() {
    let e = env_with(|r| {
        r.create_user_with_role(
            "bo",
            &auth::hash_password("another long password").unwrap(),
            crate::repo::Role::Member,
        )
        .unwrap();
    });
    let thumb = put(&e.dd.previews_dir(), 2, "thumb256", 100);
    let r = send(
        &e.app,
        axum::http::Method::POST,
        "/api/login",
        Req {
            json: Some(json!({"name": "bo", "password": "another long password"})),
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
    assert_eq!(
        get(&e.app, "/api/storage/previews", &cookie).await.status,
        StatusCode::FORBIDDEN
    );
    let c = post(
        &e.app,
        "/api/storage/previews/clear",
        &cookie,
        &csrf,
        json!({}),
    )
    .await;
    assert_eq!(c.status, StatusCode::FORBIDDEN);
    assert!(thumb.exists());
}
