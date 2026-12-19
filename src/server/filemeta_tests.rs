use super::access_tests::world;
use super::tests::*;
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
