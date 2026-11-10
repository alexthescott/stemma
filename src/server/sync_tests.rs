//! The sync handshake: `declare` (what does the server already have?) and committing with a
//! `base` (did the line move while the client was working?).

use super::access_tests::world;
use super::tests::*;
use crate::model::Hash;
use axum::http::{Method, StatusCode};
use axum::Router;
use serde_json::{json, Value};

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

fn hash_of(data: &[u8]) -> String {
    Hash::of(data).to_hex()
}

fn decl(files: &[(&str, &[u8])]) -> Value {
    json!({ "files": files.iter().map(|(p, d)| json!({
        "path": p, "size": d.len(), "file_hash": hash_of(d),
    })).collect::<Vec<_>>() })
}

/// A signed-in caller.
#[derive(Clone)]
struct As {
    tok: String,
    csrf: String,
}

impl As {
    async fn admin_of(e: &Env) -> As {
        let (tok, csrf) = login(&e.app).await;
        As { tok, csrf }
    }
    fn from((tok, csrf): &(String, String)) -> As {
        As {
            tok: tok.clone(),
            csrf: csrf.clone(),
        }
    }

    async fn post(&self, app: &Router, uri: &str, body: Value) -> Reply {
        post(app, uri, &self.tok, &self.csrf, body).await
    }
    async fn get(&self, app: &Router, uri: &str) -> Reply {
        get(app, uri, &self.tok).await
    }
    async fn create(&self, app: &Router, project: &str, body: Value) -> Reply {
        self.post(app, &format!("/api/projects/{project}/uploads"), body)
            .await
    }
    async fn session(&self, app: &Router, project: &str, body: Value) -> (String, Value) {
        let r = self.create(app, project, body).await;
        assert_eq!(
            r.status,
            StatusCode::OK,
            "{}",
            String::from_utf8_lossy(&r.body)
        );
        let j = r.json();
        (j["id"].as_str().unwrap().to_owned(), j)
    }
    async fn declare(&self, app: &Router, id: &str, body: Value) -> Reply {
        self.post(app, &format!("/api/uploads/{id}/declare"), body)
            .await
    }
    async fn put(&self, app: &Router, id: &str, path: &str, data: &[u8]) -> Reply {
        send(
            app,
            Method::PUT,
            &format!("/api/uploads/{id}/file?path={}", enc(path)),
            Req {
                cookie: Some(&self.tok),
                csrf: Some(&self.csrf),
                raw: Some(data.to_vec()),
                ..Default::default()
            },
        )
        .await
    }
    async fn commit(&self, app: &Router, id: &str, body: Value) -> Reply {
        self.post(app, &format!("/api/uploads/{id}/commit"), body)
            .await
    }
    async fn head(&self, app: &Router, project: &str, line: &str) -> Option<String> {
        let d = self
            .get(app, &format!("/api/projects/{project}"))
            .await
            .json();
        d["lines"]
            .as_array()?
            .iter()
            .find(|l| l["name"] == line)
            .and_then(|l| l["head"].as_str().map(str::to_owned))
    }
    /// Every line name in the project, sorted, with its head.
    async fn lines(&self, app: &Router, project: &str) -> Vec<(String, Option<String>)> {
        let d = self
            .get(app, &format!("/api/projects/{project}"))
            .await
            .json();
        let mut out: Vec<_> = d["lines"]
            .as_array()
            .unwrap()
            .iter()
            .map(|l| {
                (
                    l["name"].as_str().unwrap().to_owned(),
                    l["head"].as_str().map(str::to_owned),
                )
            })
            .collect();
        out.sort();
        out
    }
    async fn log_ids(&self, app: &Router, project: &str, line: &str) -> Vec<String> {
        self.get(
            app,
            &format!("/api/projects/{project}/log?line={}", enc(line)),
        )
        .await
        .json()["snapshots"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["id"].as_str().unwrap().to_owned())
            .collect()
    }
    async fn paths(&self, app: &Router, project: &str, line: &str) -> Vec<String> {
        self.get(
            app,
            &format!("/api/projects/{project}/tree?ref={}", enc(line)),
        )
        .await
        .json()["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["path"].as_str().unwrap().to_owned())
            .collect()
    }
    async fn download(&self, app: &Router, project: &str, line: &str, path: &str) -> Vec<u8> {
        self.get(
            app,
            &format!(
                "/api/projects/{project}/file?ref={}&path={}",
                enc(line),
                enc(path)
            ),
        )
        .await
        .body
    }
}

fn need(r: &Reply) -> Vec<String> {
    r.json()["need"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_owned())
        .collect()
}

fn song() -> Vec<u8> {
    (0..3 * 1024 * 1024).map(|i| (i * 31 % 251) as u8).collect()
}

async fn empty_project() -> (Env, As) {
    let e = env();
    let a = As::admin_of(&e).await;
    assert_eq!(
        a.post(&e.app, "/api/projects", json!({"name": "music"}))
            .await
            .status,
        StatusCode::OK
    );
    (e, a)
}

#[tokio::test]
async fn first_sync_needs_everything_and_a_resync_needs_nothing() {
    let (e, a) = empty_project().await;
    let (notes, big) = (b"liner notes".to_vec(), song());
    let files: [(&str, &[u8]); 2] = [("notes.txt", &notes), ("mixes/song.wav", &big)];

    // Nothing there yet: every byte is needed.
    let (id, created) = a.session(&e.app, "music", json!({})).await;
    assert_eq!(created["head"], Value::Null);
    let r = a.declare(&e.app, &id, decl(&files)).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.json()["have"], 0);
    assert_eq!(need(&r), vec!["notes.txt", "mixes/song.wav"]);
    for (p, d) in files {
        assert_eq!(a.put(&e.app, &id, p, d).await.status, StatusCode::OK);
    }
    let r = a
        .commit(
            &e.app,
            &id,
            json!({"mode": "replace", "base": "", "message": "auto: 2 files"}),
        )
        .await;
    assert_eq!(
        r.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&r.body)
    );
    assert_eq!(r.json()["branched"], false);
    assert_eq!(r.json()["line"], "main");
    let v1 = a.head(&e.app, "music", "main").await.unwrap();

    // The same folder again: the server already has all of it, so nothing is sent.
    let (id, created) = a.session(&e.app, "music", json!({})).await;
    assert_eq!(created["head"], v1.as_str());
    let r = a.declare(&e.app, &id, decl(&files)).await;
    assert_eq!(r.json()["have"], 2);
    assert_eq!(r.json()["have_bytes"], (notes.len() + big.len()) as u64);
    assert!(need(&r).is_empty());
    let r = a
        .commit(&e.app, &id, json!({"mode": "replace", "base": v1}))
        .await;
    assert_eq!(r.status, StatusCode::CONFLICT);
    assert!(
        r.json()["error"].as_str().unwrap().contains("no changes"),
        "an identical folder is not a new version"
    );
    assert_eq!(a.head(&e.app, "music", "main").await.unwrap(), v1);

    // One file changed: only that one is needed; the rest is adopted from the last version.
    let changed = b"liner notes, revised".to_vec();
    let files2: [(&str, &[u8]); 2] = [("notes.txt", &changed), ("mixes/song.wav", &big)];
    let (id, _) = a.session(&e.app, "music", json!({})).await;
    let r = a.declare(&e.app, &id, decl(&files2)).await;
    assert_eq!(need(&r), vec!["notes.txt"]);
    assert_eq!(r.json()["have"], 1);
    a.put(&e.app, &id, "notes.txt", &changed).await;
    let r = a
        .commit(&e.app, &id, json!({"mode": "replace", "base": v1}))
        .await;
    assert_eq!(
        r.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&r.body)
    );
    assert_eq!(
        (r.json()["modified"].clone(), r.json()["unchanged"].clone()),
        (json!(1), json!(1))
    );
    // Byte-exact, including the file whose bytes were never re-sent.
    assert!(a.download(&e.app, "music", "main", "mixes/song.wav").await == big);
    assert_eq!(
        a.download(&e.app, "music", "main", "notes.txt").await,
        changed
    );
    assert_eq!(a.log_ids(&e.app, "music", "main").await.len(), 2);
}

#[tokio::test]
async fn renamed_files_cost_no_bytes() {
    let (e, a) = empty_project().await;
    let big = song();
    let (id, _) = a.session(&e.app, "music", json!({})).await;
    a.declare(&e.app, &id, decl(&[("old/name.wav", &big)]))
        .await;
    a.put(&e.app, &id, "old/name.wav", &big).await;
    assert_eq!(
        a.commit(&e.app, &id, json!({"mode": "replace"}))
            .await
            .status,
        StatusCode::OK
    );

    let (id, _) = a.session(&e.app, "music", json!({})).await;
    let r = a
        .declare(&e.app, &id, decl(&[("new/place/name-v2.wav", &big)]))
        .await;
    assert!(
        need(&r).is_empty(),
        "same content under a new path is adopted: {:?}",
        r.json()
    );
    let r = a.commit(&e.app, &id, json!({"mode": "replace"})).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(
        a.paths(&e.app, "music", "main").await,
        vec!["new/place/name-v2.wav"]
    );
    assert!(
        a.download(&e.app, "music", "main", "new/place/name-v2.wav")
            .await
            == big
    );
}

#[tokio::test]
async fn a_new_device_line_starts_from_main_and_leaves_it_alone() {
    let e = env_with(|r| commit_samples(r, "album", &sample_files()));
    let a = As::admin_of(&e).await;
    let main_head = a.head(&e.app, "album", "main").await.unwrap();

    // The laptop's first sync: its line is created from main, and everything main has is free.
    let (id, created) = a
        .session(
            &e.app,
            "album",
            json!({"line": "alex@laptop", "create_from": "main"}),
        )
        .await;
    assert_eq!(created["head"], main_head.as_str());
    let files: Vec<(&str, Vec<u8>)> = sample_files();
    let mut declared: Vec<(&str, &[u8])> = files.iter().map(|(p, d)| (*p, d.as_slice())).collect();
    let fresh = b"a new demo".to_vec();
    declared.push(("demo.txt", &fresh));
    let r = a.declare(&e.app, &id, decl(&declared)).await;
    assert_eq!(need(&r), vec!["demo.txt"], "{:?}", r.json());
    a.put(&e.app, &id, "demo.txt", &fresh).await;
    let r = a
        .commit(
            &e.app,
            &id,
            json!({"mode": "replace", "base": main_head, "message": "auto"}),
        )
        .await;
    assert_eq!(
        r.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&r.body)
    );
    assert_eq!(r.json()["line"], "alex@laptop");

    assert_eq!(
        a.head(&e.app, "album", "main").await.unwrap(),
        main_head,
        "main never moved"
    );
    let on_line = a.paths(&e.app, "album", "alex@laptop").await;
    assert!(on_line.contains(&"demo.txt".to_owned()) && on_line.len() == files.len() + 1);
    assert_eq!(a.log_ids(&e.app, "album", "alex@laptop").await.len(), 2);
}

#[tokio::test]
async fn a_hash_cannot_pull_in_a_file_from_a_project_you_cannot_see() {
    let w = world().await;
    let secret = b"the secret plan".to_vec(); // lives only in the admin-only project "secret"
    let eddie = As::from(&w.eddie);
    let (id, _) = eddie.session(&w.e.app, "shared", json!({})).await;
    let r = eddie
        .declare(&w.e.app, &id, decl(&[("stolen.txt", &secret)]))
        .await;
    assert_eq!(
        need(&r),
        vec!["stolen.txt"],
        "the server must ask for the bytes, not adopt them"
    );
    assert_eq!(r.json()["have"], 0);
    // Even the admin gets no cross-project shortcut: adoption is scoped to this project.
    let admin = As::from(&w.admin);
    let (id, _) = admin.session(&w.e.app, "shared", json!({})).await;
    let r = admin
        .declare(&w.e.app, &id, decl(&[("copy.txt", &secret)]))
        .await;
    assert_eq!(need(&r), vec!["copy.txt"]);
}

#[tokio::test]
async fn declared_names_are_checked_like_uploaded_ones() {
    let (e, a) = empty_project().await;
    let (id, _) = a.session(&e.app, "music", json!({})).await;
    let ok = b"fine".to_vec();
    let r = a
        .declare(
            &e.app,
            &id,
            decl(&[
                ("good.txt", &ok),
                ("bad|name.txt", &ok),
                ("ends-with-dot.", &ok),
                (".DS_Store", &ok),
                ("../escape", &ok),
            ]),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);
    let j = r.json();
    assert_eq!(need(&r), vec!["good.txt"]);
    assert_eq!(
        j["skipped"], 1,
        ".DS_Store is junk, skipped like any upload"
    );
    assert_eq!(j["rejected"].as_array().unwrap().len(), 3, "{j}");
    // A rejected name blocks the commit exactly as it does for a normal upload.
    a.put(&e.app, &id, "good.txt", &ok).await;
    let r = a.commit(&e.app, &id, json!({"mode": "replace"})).await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(!r.json()["problems"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn bad_declarations_are_rejected_without_side_effects() {
    let (e, a) = empty_project().await;
    let (id, _) = a.session(&e.app, "music", json!({})).await;
    for hash in ["", "abc", &"G".repeat(64), &"A".repeat(64), &"a".repeat(63)] {
        let r = a
            .declare(
                &e.app,
                &id,
                json!({"files": [{"path": "x", "size": 1, "file_hash": hash}]}),
            )
            .await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{hash:?}");
    }
    let too_many: Vec<Value> = (0..5001)
        .map(|i| json!({"path": format!("f{i}"), "size": 1, "file_hash": "0".repeat(64)}))
        .collect();
    let r = a.declare(&e.app, &id, json!({ "files": too_many })).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    let r = a
        .post(
            &e.app,
            &format!("/api/uploads/{id}/declare"),
            json!({"nope": 1}),
        )
        .await;
    assert!(r.status.is_client_error());
    // Nothing was staged by any of that.
    let r = a.commit(&e.app, &id, json!({"mode": "replace"})).await;
    assert_eq!(
        r.status,
        StatusCode::CONFLICT,
        "empty upload: nothing to save"
    );
}

#[tokio::test]
async fn size_mismatches_and_missing_chunks_fall_back_to_asking_for_bytes() {
    let (e, a) = empty_project().await;
    let small = b"just a small file".to_vec(); // one chunk, so its chunk id is its file hash
    let (id, _) = a.session(&e.app, "music", json!({})).await;
    a.declare(&e.app, &id, decl(&[("small.txt", &small)])).await;
    a.put(&e.app, &id, "small.txt", &small).await;
    assert_eq!(
        a.commit(&e.app, &id, json!({"mode": "replace"}))
            .await
            .status,
        StatusCode::OK
    );

    // Right hash, wrong size claimed: don't trust it.
    let (id, _) = a.session(&e.app, "music", json!({})).await;
    let r = a
        .declare(&e.app, &id, json!({"files": [{"path": "small.txt", "size": small.len() + 1, "file_hash": hash_of(&small)}]}))
        .await;
    assert_eq!(need(&r), vec!["small.txt"]);

    // The chunk is gone from disk (a partial node): adopting would commit a hole, so ask for it.
    let h = hash_of(&small);
    let chunk = e.dd.root().join("objects").join(&h[..2]).join(&h[2..]);
    assert!(chunk.exists(), "{}", chunk.display());
    std::fs::remove_file(&chunk).unwrap();
    let (id, _) = a.session(&e.app, "music", json!({})).await;
    let r = a.declare(&e.app, &id, decl(&[("small.txt", &small)])).await;
    assert_eq!(need(&r), vec!["small.txt"]);
    assert_eq!(
        a.put(&e.app, &id, "small.txt", &small).await.status,
        StatusCode::OK
    );
    assert_eq!(
        a.commit(&e.app, &id, json!({"mode": "replace", "base": ""}))
            .await
            .status,
        StatusCode::CONFLICT,
        "line has moved since empty"
    );
}

#[tokio::test]
async fn declaring_twice_does_not_double_count_and_changes_win() {
    let (e, a) = empty_project().await;
    let (v1, v2) = (b"version one".to_vec(), b"version two!".to_vec());
    let (id, _) = a.session(&e.app, "music", json!({})).await;
    a.declare(&e.app, &id, decl(&[("a.txt", &v1)])).await;
    a.put(&e.app, &id, "a.txt", &v1).await;
    assert_eq!(
        a.commit(&e.app, &id, json!({"mode": "replace"}))
            .await
            .status,
        StatusCode::OK
    );

    // Declare a.txt unchanged (adopted), then declare it again as changed in the same session.
    let (id, _) = a.session(&e.app, "music", json!({})).await;
    assert!(need(&a.declare(&e.app, &id, decl(&[("a.txt", &v1)])).await).is_empty());
    assert_eq!(
        need(&a.declare(&e.app, &id, decl(&[("a.txt", &v2)])).await),
        vec!["a.txt"]
    );
    // The stale adoption of v1 must be gone: committing without the new bytes leaves nothing staged.
    let r = a.commit(&e.app, &id, json!({"mode": "replace"})).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(
        r.json()["removed"],
        1,
        "a.txt is not in the upload any more"
    );
    // (The client always uploads what it was told it needs; this checks the server never keeps old content.)
    assert!(a.paths(&e.app, "music", "main").await.is_empty());
}

#[tokio::test]
async fn only_editors_with_their_own_live_session_can_declare() {
    let w = world().await;
    let (admin, eddie, vera, sam, olga) = (
        As::from(&w.admin),
        As::from(&w.eddie),
        As::from(&w.vera),
        As::from(&w.sam),
        As::from(&w.olga),
    );
    let (id, _) = eddie.session(&w.e.app, "shared", json!({})).await;
    let body = decl(&[("x.txt", b"x")]);

    // Viewers and strangers can't even open an upload; nobody can use someone else's.
    assert_eq!(
        vera.create(&w.e.app, "shared", json!({})).await.status,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        sam.create(&w.e.app, "shared", json!({})).await.status,
        StatusCode::NOT_FOUND
    );
    for who in [&admin, &vera, &sam, &olga] {
        assert_eq!(
            who.declare(&w.e.app, &id, body.clone()).await.status,
            StatusCode::NOT_FOUND
        );
    }
    // No session, no CSRF, no luck.
    let r = send(
        &w.e.app,
        Method::POST,
        &format!("/api/uploads/{id}/declare"),
        Req {
            json: Some(body.clone()),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    let r = send(
        &w.e.app,
        Method::POST,
        &format!("/api/uploads/{id}/declare"),
        Req {
            cookie: Some(&eddie.tok),
            json: Some(body.clone()),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);

    // It works for its owner, and stops the moment their access is taken away.
    assert_eq!(
        eddie.declare(&w.e.app, &id, body.clone()).await.status,
        StatusCode::OK
    );
    let r = send(
        &w.e.app,
        Method::DELETE,
        "/api/projects/shared/members/eddie",
        Req {
            cookie: Some(&olga.tok),
            csrf: Some(&olga.csrf),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(
        eddie.declare(&w.e.app, &id, body).await.status,
        StatusCode::NOT_FOUND
    );
}

/// Two uploads against the same line: the first commits, so the second's `base` is stale.
async fn moved_line() -> (Env, As, String, String, String) {
    let e = env_with(|r| commit_samples(r, "album", &sample_files()));
    let a = As::admin_of(&e).await;
    let v1 = a.head(&e.app, "album", "main").await.unwrap();
    // The laptop starts working from v1...
    let (laptop, created) = a.session(&e.app, "album", json!({})).await;
    assert_eq!(created["head"], v1.as_str());
    // ...and meanwhile someone saves v2 on main.
    let (other, _) = a.session(&e.app, "album", json!({})).await;
    a.put(&e.app, &other, "from-someone-else.txt", b"newer work")
        .await;
    let r = a
        .commit(&e.app, &other, json!({"mode": "merge", "base": v1}))
        .await;
    assert_eq!(
        r.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&r.body)
    );
    let v2 = a.head(&e.app, "album", "main").await.unwrap();
    assert_ne!(v1, v2);
    (e, a, laptop, v1, v2)
}

#[tokio::test]
async fn a_stale_base_is_refused_and_nothing_is_overwritten() {
    let (e, a, laptop, v1, v2) = moved_line().await;
    a.put(&e.app, &laptop, "laptop-only.txt", b"from the laptop")
        .await;
    let r = a
        .commit(&e.app, &laptop, json!({"mode": "replace", "base": v1}))
        .await;
    assert_eq!(r.status, StatusCode::CONFLICT);
    let j = r.json();
    assert_eq!(
        j["head"],
        v2.as_str(),
        "the client is told where the line is now"
    );
    assert!(j["error"].as_str().unwrap().contains("changed"), "{j}");
    assert_eq!(
        a.head(&e.app, "album", "main").await.unwrap(),
        v2,
        "main untouched"
    );
    assert!(a
        .paths(&e.app, "album", "main")
        .await
        .contains(&"from-someone-else.txt".to_owned()));
    // The upload is still there to retry with: a matching base goes through.
    let r = a
        .commit(&e.app, &laptop, json!({"mode": "merge", "base": v2}))
        .await;
    assert_eq!(
        r.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&r.body)
    );
}

#[tokio::test]
async fn branching_on_mismatch_keeps_both_histories() {
    let (e, a, laptop, v1, v2) = moved_line().await;
    a.put(&e.app, &laptop, "laptop-only.txt", b"from the laptop")
        .await;
    let r = a
        .commit(
            &e.app,
            &laptop,
            json!({"mode": "merge", "base": v1, "on_mismatch": "branch", "message": "auto"}),
        )
        .await;
    assert_eq!(
        r.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&r.body)
    );
    let j = r.json();
    assert_eq!(j["branched"], true);
    let line = j["line"].as_str().unwrap().to_owned();
    assert_eq!(line, format!("main-diverged-{}", &v1[..8]));

    assert_eq!(
        a.head(&e.app, "album", "main").await.unwrap(),
        v2,
        "main still holds the newer work"
    );
    // The new line grows from what the laptop actually started with (v1), not from v2.
    let ids = a.log_ids(&e.app, "album", &line).await;
    assert_eq!(ids.len(), 2);
    assert_eq!(ids[1], v1);
    let paths = a.paths(&e.app, "album", &line).await;
    assert!(
        paths.contains(&"laptop-only.txt".to_owned())
            && !paths.contains(&"from-someone-else.txt".to_owned())
    );

    // A second diverged upload from the same base gets its own line instead of clobbering the first.
    let (again, _) = a.session(&e.app, "album", json!({})).await;
    a.put(&e.app, &again, "second.txt", b"second try").await;
    let r = a
        .commit(
            &e.app,
            &again,
            json!({"mode": "merge", "base": v1, "on_mismatch": "branch"}),
        )
        .await;
    assert_eq!(r.json()["line"], format!("{line}-2"));
}

#[tokio::test]
async fn base_and_on_mismatch_are_validated() {
    let w = world().await;
    let admin = As::from(&w.admin);
    let (id, _) = admin.session(&w.e.app, "shared", json!({})).await;
    admin.put(&w.e.app, &id, "n.txt", b"n").await;
    let secret_snapshot = w.secret_snapshot.clone();

    for body in [
        json!({"mode": "merge", "base": "not-hex"}),
        json!({"mode": "merge", "base": "ABCDEF"}),
        json!({"mode": "merge", "base": "a".repeat(63)}),
        json!({"mode": "merge", "on_mismatch": "explode"}),
    ] {
        assert_eq!(
            admin.commit(&w.e.app, &id, body.clone()).await.status,
            StatusCode::BAD_REQUEST,
            "{body}"
        );
    }
    // A snapshot from another project is not a valid base to branch from (and says nothing about it).
    let r = admin
        .commit(
            &w.e.app,
            &id,
            json!({"mode": "merge", "base": secret_snapshot, "on_mismatch": "branch"}),
        )
        .await;
    assert_eq!(
        r.status,
        StatusCode::NOT_FOUND,
        "{}",
        String::from_utf8_lossy(&r.body)
    );
    // An unknown id behaves the same way.
    let r = admin
        .commit(
            &w.e.app,
            &id,
            json!({"mode": "merge", "base": "0".repeat(64), "on_mismatch": "branch"}),
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    // In the default "fail" mode a wrong base is just a conflict, whatever it names.
    let r = admin
        .commit(
            &w.e.app,
            &id,
            json!({"mode": "merge", "base": secret_snapshot}),
        )
        .await;
    assert_eq!(r.status, StatusCode::CONFLICT);
    // "I saw an empty line" can't be branched from, since there is nothing to branch from.
    let r = admin
        .commit(
            &w.e.app,
            &id,
            json!({"mode": "merge", "base": "", "on_mismatch": "branch"}),
        )
        .await;
    assert_eq!(r.status, StatusCode::CONFLICT);
    // After all the refusals the upload is intact and commits normally without a base.
    assert_eq!(
        admin
            .commit(&w.e.app, &id, json!({"mode": "merge"}))
            .await
            .status,
        StatusCode::OK
    );
}

#[tokio::test]
async fn uploads_report_the_hash_the_server_computed() {
    let (e, a) = empty_project().await;
    let (id, _) = a.session(&e.app, "music", json!({})).await;
    let data = song();
    let r = a.put(&e.app, &id, "mix.wav", &data).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(
        r.json()["file_hash"],
        hash_of(&data).as_str(),
        "a client can tell the file changed while it was sent"
    );
    // The same for a file sent in pieces.
    let r = a
        .post(
            &e.app,
            &format!("/api/uploads/{id}/parts"),
            json!({"path": "big.bin", "size": data.len()}),
        )
        .await;
    let part = r.json()["part"].as_str().unwrap().to_owned();
    let r = send(
        &e.app,
        Method::PATCH,
        &format!("/api/uploads/{id}/parts/{part}?offset=0"),
        Req {
            cookie: Some(&a.tok),
            csrf: Some(&a.csrf),
            raw: Some(data.clone()),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(
        r.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&r.body)
    );
    let r = a
        .post(
            &e.app,
            &format!("/api/uploads/{id}/parts/{part}/finish"),
            json!({}),
        )
        .await;
    assert_eq!(r.json()["file_hash"], hash_of(&data).as_str());
}

#[tokio::test]
async fn an_empty_line_can_be_created_when_there_is_nothing_to_start_from() {
    let (e, a) = empty_project().await;
    // Without asking for it, a missing line is still an error (typos stay typos).
    let r = a
        .create(&e.app, "music", json!({"line": "alex@laptop"}))
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    let r = a
        .create(
            &e.app,
            "music",
            json!({"line": "alex@laptop", "create_empty": true}),
        )
        .await;
    assert_eq!(
        r.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&r.body)
    );
    assert_eq!(r.json()["head"], Value::Null);
    assert_eq!(a.head(&e.app, "music", "alex@laptop").await, None);
    // Asking again for a line that exists just uses it (no error, nothing replaced).
    let r = a
        .create(
            &e.app,
            "music",
            json!({"line": "alex@laptop", "create_empty": true}),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);
    // Bad names are refused the same way as for any line.
    let r = a
        .create(
            &e.app,
            "music",
            json!({"line": "bad\nname", "create_empty": true}),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    // Viewers can't create lines this way.
    let w = world().await;
    let vera = As::from(&w.vera);
    let r = vera
        .create(
            &w.e.app,
            "shared",
            json!({"line": "vera-line", "create_empty": true}),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
}

/// A device whose folder is exactly its last synced version, while the line has moved on, has
/// nothing to save. It must be told so without creating a diverged line (the bug: the branch was
/// created before the server checked for changes, leaving an empty copy of the line behind).
#[tokio::test]
async fn an_unchanged_device_behind_the_line_branches_nothing() {
    let (e, a, _laptop, v1, v2) = moved_line().await;
    let lines_before = a.lines(&e.app, "album").await;
    // The laptop's folder is still exactly v1.
    let (same, _) = a.session(&e.app, "album", json!({})).await;
    for (path, data) in sample_files() {
        a.put(&e.app, &same, path, &data).await;
    }
    let r = a
        .commit(
            &e.app,
            &same,
            json!({"mode": "replace", "base": v1, "on_mismatch": "branch", "message": "auto"}),
        )
        .await;
    assert_eq!(
        r.status,
        StatusCode::CONFLICT,
        "{}",
        String::from_utf8_lossy(&r.body)
    );
    assert!(
        r.json()["error"].as_str().unwrap().contains("no changes"),
        "{}",
        r.json()
    );
    assert_eq!(
        a.lines(&e.app, "album").await,
        lines_before,
        "no diverged line was created"
    );
    assert_eq!(a.head(&e.app, "album", "main").await.unwrap(), v2);
}

#[tokio::test]
async fn a_computer_that_remembers_a_purged_version_still_syncs_cleanly() {
    let e = env_with(|r| commit_samples(r, "album", &sample_files()));
    let a = As::admin_of(&e).await;
    let v1 = a.head(&e.app, "album", "main").await.unwrap();
    // The laptop opens an upload based on v1...
    let (laptop, created) = a.session(&e.app, "album", json!({})).await;
    assert_eq!(created["head"], v1.as_str());
    a.put(&e.app, &laptop, "laptop.txt", b"from the laptop")
        .await;

    // ...and meanwhile a file is erased from history, which gives every version a new id.
    let r = a
        .post(
            &e.app,
            "/api/projects/album/purge",
            json!({"paths": ["notes.txt"], "confirm": "album"}),
        )
        .await;
    assert_eq!(
        r.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&r.body)
    );
    let v1_new = a.head(&e.app, "album", "main").await.unwrap();
    assert_ne!(v1, v1_new);

    // Its base is the old id. It is recognised as "the line as I saw it", not as a conflict.
    let r = a
        .commit(&e.app, &laptop, json!({"mode": "merge", "base": v1}))
        .await;
    assert_eq!(
        r.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&r.body)
    );
    assert_eq!(r.json()["branched"], false);
    let paths = a.paths(&e.app, "album", "main").await;
    assert!(paths.contains(&"laptop.txt".to_owned()));
    assert!(!paths.contains(&"notes.txt".to_owned()), "stays erased");
}

/// The one-call sync overview says the same as the per-project calls it replaces, and shows a
/// person only the projects they can see.
#[tokio::test]
async fn sync_overview_matches_the_per_project_calls() {
    use super::access_tests::world;
    let w = world().await;
    let overview = get(&w.e.app, "/api/sync/overview", &w.admin.0).await;
    assert_eq!(overview.status, StatusCode::OK);
    let rows = overview.json()["projects"].as_array().unwrap().clone();
    let names: Vec<&str> = rows.iter().map(|r| r["name"].as_str().unwrap()).collect();
    assert!(
        names.contains(&"shared") && names.contains(&"secret"),
        "{names:?}"
    );

    for row in &rows {
        let name = row["name"].as_str().unwrap();
        let detail = get(&w.e.app, &format!("/api/projects/{name}"), &w.admin.0).await;
        assert_eq!(row["detail"], detail.json(), "detail of {name}");
        let list = get(&w.e.app, "/api/projects", &w.admin.0).await.json();
        let listed = list["projects"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["name"] == name)
            .unwrap();
        for key in [
            "access",
            "owners",
            "member_count",
            "forked_from",
            "cover",
            "lines",
        ] {
            assert_eq!(row[key], listed[key], "{key} of {name}");
        }
        for line in detail.json()["lines"].as_array().unwrap() {
            let line_name = line["name"].as_str().unwrap();
            if !line["remote"].is_null() || line["head"].is_null() {
                assert!(
                    row["heads"].get(line_name).is_none(),
                    "{name}/{line_name} has no head row"
                );
                continue;
            }
            let log = get(
                &w.e.app,
                &format!("/api/projects/{name}/log?line={line_name}"),
                &w.admin.0,
            )
            .await
            .json();
            assert_eq!(
                row["heads"][line_name], log["snapshots"][0],
                "head of {name}/{line_name}"
            );
        }
    }

    let vera = get(&w.e.app, "/api/sync/overview", &w.vera.0).await;
    let vera_json = vera.json();
    let seen: Vec<&str> = vera_json["projects"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        seen,
        vec!["shared"],
        "vera sees only the project she was given"
    );
}
