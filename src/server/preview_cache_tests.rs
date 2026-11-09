//! The preview cache screen: what it reports, and that clearing removes derived files only.

use super::auth;
use super::tests::*;
use crate::model::Hash;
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
    // Every kind is listed (so a switched-off one can be switched on), biggest first.
    let kinds = j["kinds"].as_array().unwrap();
    assert_eq!(kinds.len(), crate::preview::KINDS.len());
    assert_eq!(kinds[0]["kind"], "thumb256");
    assert_eq!(kinds[1]["kind"], "waveform");
    assert!(kinds
        .windows(2)
        .all(|w| w[0]["bytes"].as_u64() >= w[1]["bytes"].as_u64()));
    // Waveforms and playback copies start off; the rest on.
    for k in kinds {
        let heavy = k["kind"] == "waveform" || k["kind"] == "audio";
        assert_eq!(k["enabled"], !heavy, "{}", k["kind"]);
    }
    assert_eq!(j["enabled"], true);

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

#[tokio::test]
async fn switched_off_kinds_and_the_global_switch_stop_new_previews_but_serve_the_cache() {
    // Nothing previews `fresh.png` before the switches change. One job makes both thumbnail sizes,
    // so any size of `cover.png` may already be cached, and what is cached is still served.
    let e = media_env(vec![("fresh.png", png_bytes(300, 150))]);
    let (tok, csrf) = login(&e.app).await;
    let set =
        |body: serde_json::Value| post(&e.app, "/api/storage/previews/settings", &tok, &csrf, body);

    // One made while on stays served when its kind is switched off; nothing new is made.
    let on = settled(&e.app, &preview_url("cover.png", "thumb256"), &tok).await;
    assert_eq!(on.status, StatusCode::OK);
    assert_eq!(
        set(json!({"kinds": {"thumb256": false, "thumb1024": false}}))
            .await
            .status,
        StatusCode::OK
    );
    let kept = get(&e.app, &preview_url("cover.png", "thumb256"), &tok).await;
    assert_eq!(kept.status, StatusCode::OK);
    let none = get(&e.app, &preview_url("fresh.png", "thumb1024"), &tok).await;
    assert_eq!(none.status, StatusCode::NOT_FOUND);
    assert_eq!(none.json()["status"], "disabled");
    let listed = get(&e.app, "/api/storage/previews", &tok).await.json();
    let t = listed["kinds"]
        .as_array()
        .unwrap()
        .iter()
        .find(|k| k["kind"] == "thumb1024")
        .unwrap()
        .clone();
    assert_eq!(t["enabled"], false);
    // It persists in config.toml.
    assert!(crate::repo::DataDir::open(e.dd.root())
        .unwrap()
        .config
        .previews_off
        .contains(&"thumb1024".to_owned()));

    // Back on for one kind; the global switch off beats it.
    assert_eq!(
        set(json!({"kinds": {"thumb1024": true}})).await.status,
        StatusCode::OK
    );
    assert_eq!(set(json!({"enabled": false})).await.status, StatusCode::OK);
    let off = get(&e.app, &preview_url("fresh.png", "thumb1024"), &tok).await;
    assert_eq!(off.status, StatusCode::NOT_FOUND);
    assert_eq!(
        get(&e.app, "/api/storage/previews", &tok).await.json()["enabled"],
        false
    );
    assert_eq!(set(json!({"enabled": true})).await.status, StatusCode::OK);
    let again = settled(&e.app, &preview_url("fresh.png", "thumb1024"), &tok).await;
    assert_eq!(again.status, StatusCode::OK);

    let bad = set(json!({"kinds": {"../x": false}})).await;
    assert_eq!(bad.status, StatusCode::BAD_REQUEST);
}
