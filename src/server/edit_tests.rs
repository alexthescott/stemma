use super::access_tests::world;
use super::tests::*;
use axum::http::StatusCode;
use axum::Router;
use serde_json::{json, Value};

type Who = (String, String);

async fn head(app: &Router, who: &Who, line: &str) -> String {
    let d = get(app, "/api/projects/shared", &who.0).await.json();
    d["lines"]
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["name"] == line)
        .and_then(|l| l["head"].as_str())
        .unwrap_or("")
        .to_owned()
}

async fn full_head(app: &Router, who: &Who, line: &str) -> String {
    get(
        app,
        &format!("/api/projects/shared/tree?ref={line}"),
        &who.0,
    )
    .await
    .json()["snapshot"]
        .as_str()
        .unwrap()
        .to_owned()
}

async fn save(app: &Router, who: &Who, body: Value) -> Reply {
    post(app, "/api/projects/shared/edit", &who.0, &who.1, body).await
}

async fn tree(app: &Router, who: &Who, line: &str) -> Value {
    get(
        app,
        &format!("/api/projects/shared/tree?ref={line}"),
        &who.0,
    )
    .await
    .json()
}

fn paths(t: &Value) -> Vec<String> {
    t["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["path"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn only_editors_can_save_edits() {
    let w = world().await;
    let app = &w.e.app;
    let base = full_head(app, &w.olga, "main").await;
    let body = json!({"line": "main", "base": base, "ops": [{"op": "mkdir", "path": "Takes"}]});
    assert_eq!(
        save(app, &w.vera, body.clone()).await.status,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        save(app, &w.sam, body.clone()).await.status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(save(app, &w.eddie, body).await.status, StatusCode::OK);
}

#[tokio::test]
async fn a_batch_of_changes_becomes_one_version() {
    let w = world().await;
    let app = &w.e.app;
    let _ = head(app, &w.olga, "main").await;
    let base = full_head(app, &w.olga, "main").await;
    let before = get(app, "/api/projects/shared/log", &w.olga.0).await.json()["snapshots"]
        .as_array()
        .unwrap()
        .len();
    let r = save(
        app,
        &w.olga,
        json!({
            "line": "main", "base": base, "message": "tidy up",
            "ops": [
                {"op": "mkdir", "path": "Takes"},
                {"op": "mkdir", "path": "Empty"},
                {"op": "move", "from": "song.wav", "to": "Takes/song.wav"},
                {"op": "move", "from": "notes.txt", "to": "README.txt"},
                {"op": "copy", "from": "dir", "to": "dir copy"},
                {"op": "delete", "path": "evil.html"},
                {"op": "write", "path": "Takes/lyrics.txt", "content": "la la \u{e9}"},
            ],
        }),
    )
    .await;
    assert_eq!(
        r.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&r.body)
    );
    assert_eq!(r.json()["changes"], 7);

    let t = tree(app, &w.olga, "main").await;
    let p = paths(&t);
    assert!(p.contains(&"Takes/song.wav".to_string()));
    assert!(p.contains(&"README.txt".to_string()));
    assert!(p.contains(&"dir copy/\u{fc}n\u{ef}.txt".to_string()));
    assert!(
        p.contains(&"dir/\u{fc}n\u{ef}.txt".to_string()),
        "copy leaves the original"
    );
    assert!(!p.contains(&"song.wav".to_string()));
    assert!(!p.contains(&"evil.html".to_string()));
    assert_eq!(t["dirs"], json!(["Empty"]));

    let log = get(app, "/api/projects/shared/log", &w.olga.0).await.json();
    assert_eq!(log["snapshots"].as_array().unwrap().len(), before + 1);
    assert_eq!(log["snapshots"][0]["message"], "tidy up");

    let f = get(
        app,
        "/api/projects/shared/file?path=Takes/lyrics.txt&ref=main",
        &w.olga.0,
    )
    .await;
    assert_eq!(String::from_utf8(f.body).unwrap(), "la la \u{e9}");
}

#[tokio::test]
async fn a_line_that_moved_is_never_written_over() {
    let w = world().await;
    let app = &w.e.app;
    let stale = full_head(app, &w.olga, "main").await;
    let first = save(
        app,
        &w.olga,
        json!({"line": "main", "base": stale, "ops": [{"op": "mkdir", "path": "A"}]}),
    )
    .await;
    assert_eq!(first.status, StatusCode::OK);
    let r = save(
        app,
        &w.eddie,
        json!({"line": "main", "base": stale, "ops": [{"op": "mkdir", "path": "B"}]}),
    )
    .await;
    assert_eq!(r.status, StatusCode::CONFLICT);
    assert_eq!(r.json()["head"], first.json()["snapshot"]);
    assert_eq!(tree(app, &w.olga, "main").await["dirs"], json!(["A"]));
}

#[tokio::test]
async fn bad_changes_save_nothing() {
    let w = world().await;
    let app = &w.e.app;
    let base = full_head(app, &w.olga, "main").await;
    let olga = &w.olga;
    let b = &base;
    let try_ops = |ops: Value| async move {
        save(app, olga, json!({"line": "main", "base": b, "ops": ops})).await
    };
    let r = try_ops(
        json!([{"op": "mkdir", "path": "Good"}, {"op": "move", "from": "nope", "to": "x"}]),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert!(String::from_utf8_lossy(&r.body).contains("change 2 of 2"));
    assert_eq!(
        try_ops(json!([{"op": "mkdir", "path": "con"}]))
            .await
            .status,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        try_ops(json!([{"op": "move", "from": "notes.txt", "to": "song.wav"}]))
            .await
            .status,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        try_ops(json!([{"op": "mkdir", "path": "../out"}]))
            .await
            .status,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(try_ops(json!([])).await.status, StatusCode::BAD_REQUEST);
    let unchanged = try_ops(json!([{"op": "move", "from": "notes.txt", "to": "x.txt"}, {"op": "move", "from": "x.txt", "to": "notes.txt"}])).await;
    assert_eq!(unchanged.status, StatusCode::CONFLICT);
    assert_eq!(unchanged.json()["code"], "no_changes");
    assert_eq!(
        full_head(app, &w.olga, "main").await,
        base,
        "nothing was saved"
    );
    assert_empty!(tree(app, &w.olga, "main").await["dirs"].as_array().unwrap());
}

#[tokio::test]
async fn an_editor_can_start_a_line_of_their_own_from_the_one_they_are_viewing() {
    let w = world().await;
    let app = &w.e.app;
    let base = full_head(app, &w.eddie, "main").await;
    let r = save(
        app,
        &w.eddie,
        json!({"line": "eddie", "create_from": "main", "base": base,
               "ops": [{"op": "move", "from": "notes.txt", "to": "eddie notes.txt"}]}),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.json()["line"], "eddie");
    assert!(paths(&tree(app, &w.eddie, "eddie").await).contains(&"eddie notes.txt".to_string()));
    assert!(paths(&tree(app, &w.eddie, "main").await).contains(&"notes.txt".to_string()));
    let r = save(
        app,
        &w.eddie,
        json!({"line": "ghost", "base": "", "ops": [{"op": "mkdir", "path": "x"}]}),
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn too_much_text_is_refused() {
    let w = world().await;
    let app = &w.e.app;
    let base = full_head(app, &w.olga, "main").await;
    let big = "x".repeat(9 * 1024 * 1024);
    let r = save(
        app,
        &w.olga,
        json!({"line": "main", "base": base, "ops": [{"op": "write", "path": "big.txt", "content": big}]}),
    )
    .await;
    assert_eq!(r.status, StatusCode::PAYLOAD_TOO_LARGE);
}

#[tokio::test]
async fn a_text_edit_over_two_megabytes_is_saved() {
    let w = world().await;
    let base = full_head(&w.e.app, &w.olga, "main").await;
    let text = "a line of lyrics\n".repeat(200_000); // 3.4 MB, more as JSON
    let r = save(
        &w.e.app,
        &w.olga,
        json!({"line": "main", "base": base, "ops": [{"op": "write", "path": "long.txt", "content": text}]}),
    )
    .await;
    assert_eq!(
        r.status,
        StatusCode::OK,
        "{:?}",
        String::from_utf8_lossy(&r.body)
    );
}

#[tokio::test]
async fn text_edits_count_toward_the_storage_limit() {
    let w = world().await;
    let (tok, csrf) = w.e.admin().await;
    let r = post(
        &w.e.app,
        "/api/storage/limit",
        &tok,
        &csrf,
        json!({"limit_bytes": 10}),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    let base = full_head(&w.e.app, &w.olga, "main").await;
    let r = save(
        &w.e.app,
        &w.olga,
        json!({"line": "main", "base": base, "ops": [{"op": "write", "path": "new.txt", "content": "more words"}]}),
    )
    .await;
    assert_eq!(r.status, StatusCode::INSUFFICIENT_STORAGE);
    assert_eq!(full_head(&w.e.app, &w.olga, "main").await, base);
}
