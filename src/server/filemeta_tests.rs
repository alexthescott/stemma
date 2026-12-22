use super::access_tests::world;
use super::tests::*;
use crate::repo::Repo;
use axum::http::{Method, StatusCode};
use axum::Router;
use serde_json::{json, Value};

const KICK: &str = "0101010101010101010101010101010101010101010101010101010101010101";

async fn meta(app: &Router, project: &str, who: &(String, String)) -> Reply {
    get(app, &format!("/api/projects/{project}/filemeta"), &who.0).await
}

async fn label(app: &Router, who: &(String, String), color: Value) -> Reply {
    post(
        app,
        "/api/projects/shared/filemeta/label",
        &who.0,
        &who.1,
        json!({"hash": KICK, "color": color}),
    )
    .await
}

async fn note(app: &Router, who: &(String, String), text: &str) -> Reply {
    post(
        app,
        "/api/projects/shared/filemeta/notes",
        &who.0,
        &who.1,
        json!({"hash": KICK, "text": text}),
    )
    .await
}

async fn delete_note(app: &Router, who: &(String, String), id: &str) -> Reply {
    delete_as(
        app,
        &format!("/api/projects/shared/filemeta/notes/{id}"),
        &who.0,
        &who.1,
    )
    .await
}

#[tokio::test]
async fn labels_need_editor_access_and_everyone_who_can_see_sees_them() {
    let w = world().await;
    let app = &w.e.app;
    assert_eq!(
        label(app, &w.vera, json!("green")).await.status,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        label(app, &w.sam, json!("green")).await.status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        label(app, &w.eddie, json!("green")).await.status,
        StatusCode::OK
    );
    assert_eq!(
        label(app, &w.eddie, json!("plaid")).await.status,
        StatusCode::BAD_REQUEST
    );

    let v = meta(app, "shared", &w.vera).await.json();
    assert_eq!(v["labels"][KICK]["color"], "green");
    assert_eq!(v["labels"][KICK]["by"], "eddie");
    assert_eq!(v["can_label"], false);
    assert_eq!(
        meta(app, "shared", &w.eddie).await.json()["can_label"],
        true
    );
    assert_eq!(
        meta(app, "shared", &w.sam).await.status,
        StatusCode::NOT_FOUND
    );
    assert!(meta(app, "secret", &w.admin).await.json()["labels"]
        .as_object()
        .unwrap()
        .is_empty());

    assert_eq!(
        label(app, &w.eddie, Value::Null).await.status,
        StatusCode::OK
    );
    assert!(meta(app, "shared", &w.vera).await.json()["labels"]
        .as_object()
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn viewers_may_write_notes_and_only_the_author_or_an_owner_deletes_them() {
    let w = world().await;
    let app = &w.e.app;
    let r = note(app, &w.vera, "kick is clipping").await;
    assert_eq!(r.status, StatusCode::OK);
    let id = r.json()["note"]["id"].as_str().unwrap().to_owned();
    assert_eq!(note(app, &w.sam, "hi").await.status, StatusCode::NOT_FOUND);
    assert_eq!(
        note(app, &w.vera, "   ").await.status,
        StatusCode::BAD_REQUEST
    );

    let seen = meta(app, "shared", &w.eddie).await.json();
    assert_eq!(seen["notes"][KICK][0]["text"], "kick is clipping");
    assert_eq!(seen["notes"][KICK][0]["author"], "vera");
    assert_eq!(seen["notes"][KICK][0]["mine"], false);
    assert_eq!(
        meta(app, "shared", &w.vera).await.json()["notes"][KICK][0]["mine"],
        true
    );

    assert_eq!(
        delete_note(app, &w.eddie, &id).await.status,
        StatusCode::FORBIDDEN
    );
    assert_eq!(delete_note(app, &w.vera, &id).await.status, StatusCode::OK);
    assert_eq!(
        delete_note(app, &w.vera, &id).await.status,
        StatusCode::NOT_FOUND
    );

    let id2 = note(app, &w.vera, "second").await.json()["note"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(delete_note(app, &w.olga, &id2).await.status, StatusCode::OK);
    assert!(meta(app, "shared", &w.vera).await.json()["notes"]
        .as_object()
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn favorites_are_private_to_each_person() {
    let w = world().await;
    let app = &w.e.app;
    let fav = |who: &(String, String), on: bool| {
        let (c, t) = who.clone();
        async move {
            post(
                app,
                "/api/projects/shared/filemeta/favorite",
                &c,
                &t,
                json!({"hash": KICK, "on": on}),
            )
            .await
        }
    };
    assert_eq!(fav(&w.vera, true).await.status, StatusCode::OK);
    assert_eq!(
        meta(app, "shared", &w.vera).await.json()["favorites"],
        json!([KICK])
    );
    assert_eq!(
        meta(app, "shared", &w.eddie).await.json()["favorites"],
        json!([])
    );
    assert_eq!(fav(&w.vera, false).await.status, StatusCode::OK);
    assert_eq!(
        meta(app, "shared", &w.vera).await.json()["favorites"],
        json!([])
    );
}

#[tokio::test]
async fn a_listen_counts_for_anyone_who_can_see_the_project_and_names_nobody() {
    let w = world().await;
    let app = &w.e.app;
    let listen = |who: &(String, String)| {
        let (c, t) = who.clone();
        async move {
            post(
                app,
                "/api/projects/shared/filemeta/listen",
                &c,
                &t,
                json!({"hash": KICK}),
            )
            .await
        }
    };
    assert_eq!(listen(&w.sam).await.status, StatusCode::NOT_FOUND);
    assert_eq!(listen(&w.vera).await.status, StatusCode::OK);
    assert_eq!(listen(&w.eddie).await.status, StatusCode::OK);
    let seen = meta(app, "shared", &w.vera).await.json();
    assert_eq!(seen["listens"], json!({ KICK: 2 }));
    assert_eq!(
        meta(app, "shared", &w.eddie).await.json()["listens"],
        seen["listens"]
    );
    assert!(!seen.to_string().contains("vera"));
}

#[tokio::test]
async fn changes_need_the_csrf_token_and_a_valid_hash() {
    let w = world().await;
    let app = &w.e.app;
    let r = send(
        app,
        Method::POST,
        "/api/projects/shared/filemeta/label",
        Req {
            cookie: Some(&w.eddie.0),
            json: Some(json!({"hash": KICK, "color": "red"})),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    let r = post(
        app,
        "/api/projects/shared/filemeta/label",
        &w.eddie.0,
        &w.eddie.1,
        json!({"hash": "../../etc", "color": "red"}),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn archived_projects_show_metadata_but_refuse_changes() {
    let w = world().await;
    let app = &w.e.app;
    assert_eq!(
        label(app, &w.eddie, json!("blue")).await.status,
        StatusCode::OK
    );
    let r = post(
        app,
        "/api/projects/shared/archive",
        &w.admin.0,
        &w.admin.1,
        json!({}),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.json());
    let v = meta(app, "shared", &w.admin).await.json();
    assert_eq!(v["labels"][KICK]["color"], "blue");
    assert_eq!(v["can_label"], false);
    assert_eq!(
        label(app, &w.admin, json!("red")).await.status,
        StatusCode::FORBIDDEN
    );
    assert_eq!(note(app, &w.admin, "x").await.status, StatusCode::FORBIDDEN);
}

/// A waveform of `seconds` for `KICK`, as the preview worker would have left it.
async fn seed_waveform(w: &super::access_tests::World, seconds: f64) {
    let kick: crate::model::Hash = KICK.parse().unwrap();
    let dir = w.e.dd.previews_dir().join("wf");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("kick.json"),
        json!({"peaks": [0.1], "duration": seconds}).to_string(),
    )
    .unwrap();
    w.e.state
        .with_repo(move |r| r.preview_set(&kick, "waveform", "ok", Some("wf/kick.json")))
        .await
        .unwrap();
}

async fn comment(
    app: &Router,
    who: &(String, String),
    text: &str,
    at_ms: Option<i64>,
    parent: Option<&str>,
) -> Reply {
    post(
        app,
        "/api/projects/shared/filemeta/notes",
        &who.0,
        &who.1,
        json!({"hash": KICK, "text": text, "at_ms": at_ms, "parent_id": parent}),
    )
    .await
}

#[tokio::test]
async fn comments_sit_inside_the_track_and_replies_go_one_level_deep() {
    let w = world().await;
    let app = &w.e.app;
    seed_waveform(&w, 12.5).await;

    let past = comment(app, &w.vera, "too late", Some(13_000), None).await;
    assert_eq!(past.status, StatusCode::BAD_REQUEST);
    assert_eq!(
        comment(app, &w.vera, "before the start", Some(-5), None)
            .await
            .status,
        StatusCode::BAD_REQUEST
    );
    let end = comment(app, &w.vera, "right at the end", Some(12_500), None).await;
    assert_eq!(end.status, StatusCode::OK, "{:?}", end.json());
    let top = comment(app, &w.vera, "here", Some(3_000), None)
        .await
        .json();
    let id = top["note"]["id"].as_str().unwrap().to_owned();
    assert_eq!(top["note"]["at_ms"], 3_000);

    let reply = comment(app, &w.eddie, "yes", None, Some(&id)).await;
    assert_eq!(reply.status, StatusCode::OK);
    let reply_id = reply.json()["note"]["id"].as_str().unwrap().to_owned();
    assert_eq!(reply.json()["note"]["parent"], id.as_str());
    assert!(
        comment(app, &w.eddie, "no", None, Some(&reply_id))
            .await
            .status
            .is_client_error(),
        "a reply to a reply"
    );
    assert!(
        comment(app, &w.eddie, "no", Some(5), Some(&id))
            .await
            .status
            .is_client_error(),
        "a reply with a time of its own"
    );
    // Someone who can't see the project can't comment on it, and can't learn the track's length
    // by asking for a moment past its end.
    assert_eq!(
        comment(app, &w.sam, "hi", Some(1), None).await.status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        comment(app, &w.sam, "hi", Some(99_000), None).await.status,
        StatusCode::NOT_FOUND
    );
    // The list carries the moment and the parent; deleting the comment takes the reply with it.
    let seen = meta(app, "shared", &w.vera).await.json();
    assert_eq!(seen["notes"][KICK].as_array().unwrap().len(), 3);
    let del = delete_note(app, &w.vera, &id).await;
    assert_eq!(del.status, StatusCode::OK);
    let after = meta(app, "shared", &w.vera).await.json();
    let left: Vec<&str> = after["notes"][KICK]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n["text"].as_str().unwrap())
        .collect();
    assert_eq!(left, ["right at the end"]);
}

#[tokio::test]
async fn erasing_files_or_the_project_removes_their_previews() {
    for whole_project in [false, true] {
        let w = world().await;
        let content = crate::model::Hash::of(b"preview me").to_hex();
        Repo::open(&w.e.dd)
            .map(|mut r| {
                let pid = r.project_id("shared").unwrap();
                crate::repo::testkit::commit_files(
                    &mut r,
                    pid,
                    "main",
                    &[("p.wav", b"preview me")],
                );
            })
            .unwrap();
        let dir = w.e.dd.previews_dir().join(&content[..2]);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join(format!(
            "{content}.{}.json",
            crate::preview::Kind::ALL[0].as_str()
        ));
        std::fs::write(&file, b"{}").unwrap();
        let r = if whole_project {
            delete_as(
                &w.e.app,
                "/api/projects/shared?confirm=shared",
                &w.olga.0,
                &w.olga.1,
            )
            .await
        } else {
            post(
                &w.e.app,
                "/api/projects/shared/purge",
                &w.olga.0,
                &w.olga.1,
                json!({"paths": ["p.wav"], "confirm": "shared"}),
            )
            .await
        };
        assert_eq!(
            r.status,
            StatusCode::OK,
            "{:?}",
            String::from_utf8_lossy(&r.body)
        );
        assert!(!file.exists(), "whole project: {whole_project}");
    }
}
