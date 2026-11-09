use super::access_tests::{status, who, world, World};
use super::tests::*;
use axum::http::{Method, StatusCode};
use serde_json::{json, Value};

const OK: StatusCode = StatusCode::OK;
const NO: StatusCode = StatusCode::NOT_FOUND;
const DENIED: StatusCode = StatusCode::FORBIDDEN;

fn enc(s: &str) -> String {
    s.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b == b'.' || b == b'-' {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

/// Uploads `files` as `name` to `line` (creating it from `create_from`), merge-mode. Returns the commit reply.
async fn upload(
    w: &World,
    name: &str,
    line: &str,
    create_from: Option<&str>,
    files: &[(&str, &[u8])],
    message: &str,
) -> Reply {
    let (tok, csrf) = who(w, name);
    let created = post(
        &w.e.app,
        "/api/projects/shared/uploads",
        tok,
        csrf,
        json!({"line": line, "create_from": create_from}),
    )
    .await;
    if created.status != OK {
        return created;
    }
    let id = created.json()["id"].as_str().unwrap().to_owned();
    for (path, data) in files {
        let r = send(
            &w.e.app,
            Method::PUT,
            &format!("/api/uploads/{id}/file?path={}", enc(path)),
            Req {
                cookie: Some(tok),
                csrf: Some(csrf),
                raw: Some(data.to_vec()),
                ..Default::default()
            },
        )
        .await;
        assert_eq!(r.status, OK, "{path}");
    }
    post(
        &w.e.app,
        &format!("/api/uploads/{id}/commit"),
        tok,
        csrf,
        json!({"message": message, "mode": "merge"}),
    )
    .await
}

async fn heads(w: &World) -> std::collections::HashMap<String, String> {
    let d = get(&w.e.app, "/api/projects/shared", &w.admin.0)
        .await
        .json();
    d["lines"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| {
            (
                l["name"].as_str().unwrap().to_owned(),
                l["head"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}

async fn preview(w: &World, name: &str, from: &str, into: &str) -> Reply {
    send(
        &w.e.app,
        Method::GET,
        &format!(
            "/api/projects/shared/merge-preview?from={}&into={}",
            enc(from),
            enc(into)
        ),
        Req {
            cookie: Some(&who(w, name).0),
            ..Default::default()
        },
    )
    .await
}

async fn merge(w: &World, name: &str, body: Value) -> Reply {
    let (tok, csrf) = who(w, name);
    post(&w.e.app, "/api/projects/shared/merge", tok, csrf, body).await
}

async fn tree_paths(w: &World, line: &str) -> Vec<String> {
    let t = get(
        &w.e.app,
        &format!("/api/projects/shared/tree?ref={}", enc(line)),
        &w.admin.0,
    )
    .await
    .json();
    t["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["path"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn an_editors_first_upload_creates_their_own_line() {
    let w = world().await;
    let before = heads(&w).await;
    let r = upload(
        &w,
        "eddie",
        "eddie",
        Some("main"),
        &[("idea.txt", b"hello")],
        "my idea",
    )
    .await;
    assert_eq!(r.status, OK, "{}", String::from_utf8_lossy(&r.body));
    let after = heads(&w).await;
    assert_eq!(after["main"], before["main"], "main is untouched");
    assert_ne!(
        after["eddie"], before["main"],
        "eddie's line has his new version"
    );
    let log = get(&w.e.app, "/api/projects/shared/log?line=eddie", &w.admin.0)
        .await
        .json();
    assert_eq!(log["snapshots"][0]["author"], "eddie");
    assert_eq!(
        log["snapshots"][0]["parents"][0],
        before["main"].as_str(),
        "branched from main's head"
    );
    assert!(tree_paths(&w, "eddie")
        .await
        .contains(&"idea.txt".to_owned()));
    assert!(!tree_paths(&w, "main")
        .await
        .contains(&"idea.txt".to_owned()));

    // Next time the line already exists; create_from is not needed (and not re-applied).
    let again = upload(&w, "eddie", "eddie", None, &[("more.txt", b"x")], "more").await;
    assert_eq!(again.status, OK);
    assert_eq!(
        get(&w.e.app, "/api/projects/shared/log?line=eddie", &w.admin.0)
            .await
            .json()["snapshots"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
}

#[tokio::test]
async fn creating_a_line_by_uploading_is_validated() {
    let w = world().await;
    let secret = get(&w.e.app, "/api/projects/secret/log", &w.admin.0)
        .await
        .json()["snapshots"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    // Unknown line without create_from, unknown source, a hidden project's snapshot id, and viewers.
    assert_eq!(
        upload(&w, "eddie", "ghost", None, &[], "x").await.status,
        NO
    );
    assert_eq!(
        upload(&w, "eddie", "eddie", Some("nonexistent"), &[], "x")
            .await
            .status,
        NO
    );
    assert_eq!(
        upload(&w, "eddie", "eddie", Some(&secret), &[], "x")
            .await
            .status,
        NO
    );
    assert_eq!(
        upload(&w, "vera", "vera", Some("main"), &[], "x")
            .await
            .status,
        DENIED
    );
    assert_eq!(
        upload(&w, "sam", "sam", Some("main"), &[], "x")
            .await
            .status,
        NO
    );
    // Nothing got created by the failed attempts.
    let h = heads(&w).await;
    assert_eq!(h.len(), 1, "{h:?}");
}

#[tokio::test]
async fn owner_fast_forwards_main_to_an_editors_line() {
    let w = world().await;
    upload(
        &w,
        "eddie",
        "eddie",
        Some("main"),
        &[("idea.txt", b"hello")],
        "idea",
    )
    .await;
    let pv = preview(&w, "olga", "eddie", "main").await;
    assert_eq!(pv.status, OK);
    assert_eq!(pv.json()["state"], "fast_forward");

    let before = get(&w.e.app, "/api/projects/shared/log", &w.admin.0)
        .await
        .json()["snapshots"]
        .as_array()
        .unwrap()
        .len();
    let m = merge(&w, "olga", json!({"from": "eddie", "into": "main"})).await;
    assert_eq!(m.status, OK, "{}", String::from_utf8_lossy(&m.body));
    assert_eq!(m.json()["fast_forward"], true);
    let h = heads(&w).await;
    assert_eq!(h["main"], h["eddie"]);
    let after = get(&w.e.app, "/api/projects/shared/log", &w.admin.0)
        .await
        .json()["snapshots"]
        .as_array()
        .unwrap()
        .len();
    assert_eq!(
        after,
        before + 1,
        "main's history now includes eddie's version, no extra merge snapshot"
    );

    assert_eq!(
        preview(&w, "olga", "eddie", "main").await.json()["state"],
        "up_to_date"
    );
    assert_eq!(
        merge(&w, "olga", json!({"from": "eddie", "into": "main"}))
            .await
            .status,
        StatusCode::BAD_REQUEST
    );
}

#[tokio::test]
async fn diverged_lines_need_decisions_and_produce_a_two_parent_merge() {
    let w = world().await;
    // Both change notes.txt (differently); eddie also adds a file, olga changes another.
    upload(
        &w,
        "eddie",
        "eddie",
        Some("main"),
        &[("notes.txt", b"eddie's notes"), ("eddie-only.txt", b"e")],
        "eddie",
    )
    .await;
    let o = upload(
        &w,
        "olga",
        "main",
        None,
        &[
            ("notes.txt", b"olga's notes"),
            ("README.txt", b"olga readme"),
        ],
        "olga",
    )
    .await;
    assert_eq!(o.status, OK);

    let pv = preview(&w, "olga", "eddie", "main").await.json();
    assert_eq!(pv["state"], "diverged");
    assert_eq!(pv["conflicts"].as_array().unwrap().len(), 1);
    assert_eq!(pv["conflicts"][0]["path"], "notes.txt");
    assert!(
        pv["conflicts"][0]["ours"]["size"].is_number()
            && pv["conflicts"][0]["theirs"]["size"].is_number()
    );
    assert_eq!(
        pv["auto"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["path"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["eddie-only.txt"]
    );

    // No decision: refused, nothing changes.
    let heads_before = heads(&w).await;
    let none = merge(&w, "olga", json!({"from": "eddie", "into": "main"})).await;
    assert_eq!(none.status, StatusCode::BAD_REQUEST);
    assert!(none.json()["error"].as_str().unwrap().contains("notes.txt"));
    assert_eq!(heads(&w).await, heads_before);
    // A bad decision value is a clear error.
    let bad = merge(
        &w,
        "olga",
        json!({"from": "eddie", "into": "main", "resolutions": {"notes.txt": "maybe"}}),
    )
    .await;
    assert_eq!(bad.status, StatusCode::BAD_REQUEST);

    let done = merge(&w, "olga", json!({"from": "eddie", "into": "main", "message": "bring in eddie", "resolutions": {"notes.txt": "both"}})).await;
    assert_eq!(done.status, OK, "{}", String::from_utf8_lossy(&done.body));
    assert_eq!(done.json()["fast_forward"], false);
    let log = get(&w.e.app, "/api/projects/shared/log", &w.admin.0)
        .await
        .json();
    let top = &log["snapshots"][0];
    assert_eq!(
        (top["message"].as_str(), top["author"].as_str()),
        (Some("bring in eddie"), Some("olga"))
    );
    assert_eq!(
        top["parents"].as_array().unwrap().len(),
        2,
        "a real merge has two parents"
    );
    let paths = tree_paths(&w, "main").await;
    for expected in [
        "notes.txt",
        "notes (from eddie).txt",
        "eddie-only.txt",
        "README.txt",
    ] {
        assert!(
            paths.contains(&expected.to_owned()),
            "{expected} in {paths:?}"
        );
    }
    let mine = get(
        &w.e.app,
        "/api/projects/shared/file?path=notes.txt",
        &w.admin.0,
    )
    .await;
    assert_eq!(mine.body, b"olga's notes");
    let theirs = get(
        &w.e.app,
        &format!(
            "/api/projects/shared/file?path={}",
            enc("notes (from eddie).txt")
        ),
        &w.admin.0,
    )
    .await;
    assert_eq!(theirs.body, b"eddie's notes");
    assert_eq!(
        heads(&w).await["eddie"],
        heads_before["eddie"],
        "eddie's own line is never touched"
    );
}

#[tokio::test]
async fn default_merge_message() {
    let w = world().await;
    upload(&w, "eddie", "eddie", Some("main"), &[("e.txt", b"e")], "e").await;
    upload(&w, "olga", "main", None, &[("o.txt", b"o")], "o").await;
    assert_eq!(
        merge(&w, "olga", json!({"from": "eddie", "into": "main"}))
            .await
            .status,
        OK
    );
    let log = get(&w.e.app, "/api/projects/shared/log", &w.admin.0)
        .await
        .json();
    assert_eq!(log["snapshots"][0]["message"], "Merge eddie into main");
}

#[tokio::test]
async fn editors_may_only_merge_into_their_own_line() {
    let w = world().await;
    upload(&w, "eddie", "eddie", Some("main"), &[("e.txt", b"e")], "e").await;
    upload(&w, "olga", "main", None, &[("o.txt", b"o")], "o").await;

    // Eddie can't push his work into main...
    assert_eq!(preview(&w, "eddie", "eddie", "main").await.status, DENIED);
    assert_eq!(
        merge(&w, "eddie", json!({"from": "eddie", "into": "main"}))
            .await
            .status,
        DENIED
    );
    // ...but can pull main's updates into his own line.
    let pv = preview(&w, "eddie", "main", "eddie").await;
    assert_eq!(pv.status, OK);
    assert_eq!(pv.json()["state"], "diverged");
    let done = merge(&w, "eddie", json!({"from": "main", "into": "eddie"})).await;
    assert_eq!(done.status, OK, "{}", String::from_utf8_lossy(&done.body));
    let paths = tree_paths(&w, "eddie").await;
    assert!(paths.contains(&"o.txt".to_owned()) && paths.contains(&"e.txt".to_owned()));
    // After that main can fast-forward... no: it has changes eddie's line already contains, so it fast-forwards.
    assert_eq!(
        preview(&w, "olga", "eddie", "main").await.json()["state"],
        "fast_forward"
    );
}

#[tokio::test]
async fn merge_endpoints_respect_roles_and_references() {
    let w = world().await;
    upload(&w, "eddie", "eddie", Some("main"), &[("e.txt", b"e")], "e").await;
    for (name, expect) in [("vera", DENIED), ("sam", NO)] {
        assert_eq!(
            preview(&w, name, "eddie", "main").await.status,
            expect,
            "{name} preview"
        );
        assert_eq!(
            merge(&w, name, json!({"from": "eddie", "into": "main"}))
                .await
                .status,
            expect,
            "{name} merge"
        );
    }
    // Unknown lines / foreign snapshot ids.
    assert_eq!(preview(&w, "olga", "nope", "main").await.status, NO);
    assert_eq!(preview(&w, "olga", "eddie", "nope").await.status, NO);
    let secret = get(&w.e.app, "/api/projects/secret/log", &w.admin.0)
        .await
        .json()["snapshots"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(preview(&w, "olga", &secret, "main").await.status, NO);
    assert_eq!(
        merge(&w, "olga", json!({"from": secret, "into": "main"}))
            .await
            .status,
        NO
    );
    // Writes need CSRF.
    let no_csrf = send(
        &w.e.app,
        Method::POST,
        "/api/projects/shared/merge",
        Req {
            cookie: Some(&w.olga.0),
            json: Some(json!({"from": "eddie", "into": "main"})),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(no_csrf.status, DENIED);
    let _ = status;
}

async fn line_op(w: &World, name: &str, op: &str, body: Value) -> Reply {
    let (tok, csrf) = who(w, name);
    post(
        &w.e.app,
        &format!("/api/projects/shared/{op}"),
        tok,
        csrf,
        body,
    )
    .await
}

#[tokio::test]
async fn deleting_lines_follows_the_merge_rules_and_is_restorable() {
    let w = world().await;
    upload(
        &w,
        "eddie",
        "eddie",
        Some("main"),
        &[("idea.txt", b"hello")],
        "idea",
    )
    .await;

    // An editor's own line cannot go until it is merged somewhere.
    assert_eq!(
        line_op(&w, "eddie", "delete-line", json!({"line": "eddie"}))
            .await
            .status,
        DENIED
    );
    // Main is never deletable; a viewer cannot delete anything.
    assert_eq!(
        line_op(&w, "olga", "delete-line", json!({"line": "main"}))
            .await
            .status,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        line_op(&w, "vera", "delete-line", json!({"line": "eddie"}))
            .await
            .status,
        DENIED
    );

    // The detail says what the line holds, so the UI can warn.
    let d = get(&w.e.app, "/api/projects/shared", &w.admin.0)
        .await
        .json();
    let eddie = d["lines"]
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["name"] == "eddie")
        .unwrap()
        .clone();
    assert_eq!(
        (eddie["merged_into"].clone(), eddie["only_here"].clone()),
        (Value::Null, json!(1))
    );

    // An owner may delete an unmerged line, but must type its name.
    let unconfirmed = line_op(&w, "olga", "delete-line", json!({"line": "eddie"})).await;
    assert_eq!(unconfirmed.status, StatusCode::BAD_REQUEST);
    assert!(heads(&w).await.contains_key("eddie"), "nothing happened");

    // Merge it; now the editor can delete their own line without confirming.
    let m = merge(&w, "olga", json!({"from": "eddie", "into": "main"})).await;
    assert_eq!(m.status, OK);
    let d = get(&w.e.app, "/api/projects/shared", &w.admin.0)
        .await
        .json();
    let eddie = d["lines"]
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["name"] == "eddie")
        .unwrap()
        .clone();
    assert_eq!(
        (eddie["merged_into"].clone(), eddie["only_here"].clone()),
        (json!("main"), json!(0))
    );
    let del = line_op(&w, "eddie", "delete-line", json!({"line": "eddie"})).await;
    assert_eq!(del.status, OK, "{}", String::from_utf8_lossy(&del.body));
    assert!(!heads(&w).await.contains_key("eddie"));

    // It is listed with its time left, and the objects are untouched.
    let l = get(&w.e.app, "/api/projects/shared/deleted-lines", &w.admin.0)
        .await
        .json();
    assert_eq!(l["lines"][0]["name"], "eddie");
    assert_eq!(l["lines"][0]["merged_into"], "main");
    // The clock can tick between deleting and listing, so allow a little under the full window.
    let left = l["lines"][0]["seconds_left"].as_u64().unwrap();
    let full = 14 * 24 * 3600;
    assert!((full - 60..=full).contains(&left), "seconds_left: {left}");

    // Another editor cannot restore it; its owner can; a taken name is refused.
    assert_eq!(
        line_op(&w, "vera", "restore-line", json!({"line": "eddie"}))
            .await
            .status,
        DENIED
    );
    assert_eq!(
        line_op(&w, "eddie", "restore-line", json!({"line": "eddie"}))
            .await
            .status,
        OK
    );
    assert!(heads(&w).await.contains_key("eddie"));
    assert_eq!(
        line_op(&w, "eddie", "delete-line", json!({"line": "eddie"}))
            .await
            .status,
        OK
    );
    assert_eq!(
        line_op(
            &w,
            "olga",
            "fork-line",
            json!({"from": "main", "line": "eddie"})
        )
        .await
        .status,
        OK
    );
    assert_eq!(
        line_op(&w, "eddie", "restore-line", json!({"line": "eddie"}))
            .await
            .status,
        StatusCode::CONFLICT
    );
    // Deleting for good drops only the line.
    assert_eq!(
        line_op(&w, "eddie", "purge-line", json!({"line": "eddie"}))
            .await
            .status,
        OK
    );
    let l = get(&w.e.app, "/api/projects/shared/deleted-lines", &w.admin.0)
        .await
        .json();
    assert!(l["lines"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn a_merge_can_be_undone_and_the_result_is_kept_on_its_own_line() {
    let w = world().await;
    upload(
        &w,
        "eddie",
        "eddie",
        Some("main"),
        &[("idea.txt", b"hello")],
        "idea",
    )
    .await;
    let before = heads(&w).await["main"].clone();
    let m = merge(&w, "olga", json!({"from": "eddie", "into": "main"})).await;
    assert_eq!(m.status, OK);
    assert_eq!(m.json()["previous"], json!(before));
    let after = heads(&w).await["main"].clone();
    assert_ne!(before, after);

    // Only someone who may merge into main may undo it; a version that isn't earlier is refused.
    let body = json!({"line": "main", "to": before});
    assert_eq!(
        line_op(&w, "eddie", "undo-merge", body.clone())
            .await
            .status,
        DENIED
    );
    assert_eq!(
        line_op(
            &w,
            "olga",
            "undo-merge",
            json!({"line": "main", "to": after})
        )
        .await
        .status,
        StatusCode::BAD_REQUEST
    );

    let u = line_op(&w, "olga", "undo-merge", body).await;
    assert_eq!(u.status, OK, "{}", String::from_utf8_lossy(&u.body));
    let saved = u.json()["saved_as"].as_str().unwrap().to_owned();
    let h = heads(&w).await;
    assert_eq!(h["main"], before);
    assert_eq!(h[&saved], after, "the merged result is not lost");
}
