use super::auth;
use super::tests::*;
use axum::http::{Method, StatusCode};
use serde_json::json;

const OTHER: &str = "bo";
const OTHER_PASSWORD: &str = "another long password";

fn song_and_two_people() -> Env {
    env_with(|r| {
        r.create_project("song").unwrap();
        r.create_project("demo").unwrap();
        r.create_user(OTHER, &auth::hash_password(OTHER_PASSWORD).unwrap())
            .unwrap();
        let bo = r.user_by_name(OTHER).unwrap().unwrap().id;
        let demo = r.project_id("demo").unwrap();
        r.set_member_by_id(demo, bo, crate::repo::Access::Editor)
            .unwrap();
    })
}

#[tokio::test]
async fn folders_are_only_their_owners() {
    let e = song_and_two_people();
    let (cookie, csrf) = login(&e.app).await;
    let f = post(
        &e.app,
        "/api/project-folders",
        &cookie,
        &csrf,
        json!({"name": "mixes"}),
    )
    .await
    .json();
    assert_eq!(f["name"], "mixes");
    let id = f["id"].as_i64().unwrap();
    let r = post(
        &e.app,
        "/api/projects/demo/folder",
        &cookie,
        &csrf,
        json!({"folder": id}),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);

    let v = get(&e.app, "/api/projects", &cookie).await.json();
    assert_eq!(v["folders"], json!([{"id": id, "name": "mixes"}]));
    let demo = v["projects"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "demo")
        .unwrap();
    assert_eq!(demo["folder"], id);

    // Bo shares the project but not the folder, and can't reach it by id.
    let (bc, bx) = login_as(&e.app, OTHER, OTHER_PASSWORD).await;
    let v = get(&e.app, "/api/projects", &bc).await.json();
    assert_eq!(v["folders"], json!([]));
    assert_eq!(v["projects"][0]["folder"], json!(null));
    let r = post(
        &e.app,
        "/api/projects/demo/folder",
        &bc,
        &bx,
        json!({"folder": id}),
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    let r = post(
        &e.app,
        &format!("/api/project-folders/{id}"),
        &bc,
        &bx,
        json!({"name": "mine"}),
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    let r = send(
        &e.app,
        Method::DELETE,
        &format!("/api/project-folders/{id}"),
        Req {
            cookie: Some(&bc),
            csrf: Some(&bx),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    // A project Bo can't see can't be filed either.
    let own = post(
        &e.app,
        "/api/project-folders",
        &bc,
        &bx,
        json!({"name": "mine"}),
    )
    .await
    .json();
    let r = post(
        &e.app,
        "/api/projects/song/folder",
        &bc,
        &bx,
        json!({"folder": own["id"]}),
    )
    .await;
    assert_ne!(r.status, StatusCode::OK);

    // Still Alex's, unchanged.
    let v = get(&e.app, "/api/projects", &cookie).await.json();
    assert_eq!(v["folders"], json!([{"id": id, "name": "mixes"}]));
}

#[tokio::test]
async fn deleting_a_folder_keeps_its_projects() {
    let e = song_and_two_people();
    let (cookie, csrf) = login(&e.app).await;
    let id = post(
        &e.app,
        "/api/project-folders",
        &cookie,
        &csrf,
        json!({"name": "old"}),
    )
    .await
    .json()["id"]
        .as_i64()
        .unwrap();
    post(
        &e.app,
        "/api/projects/song/folder",
        &cookie,
        &csrf,
        json!({"folder": id}),
    )
    .await;
    let r = send(
        &e.app,
        Method::DELETE,
        &format!("/api/project-folders/{id}"),
        Req {
            cookie: Some(&cookie),
            csrf: Some(&csrf),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    let v = get(&e.app, "/api/projects", &cookie).await.json();
    assert_eq!(v["folders"], json!([]));
    assert_eq!(v["projects"].as_array().unwrap().len(), 2);
    assert!(v["projects"]
        .as_array()
        .unwrap()
        .iter()
        .all(|p| p["folder"].is_null()));
}
