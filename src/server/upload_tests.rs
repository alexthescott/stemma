use super::tests::*;
use crate::repo::Repo;
use axum::http::Method;
use axum::http::StatusCode;
use serde_json::{json, Value};
use std::io::Write;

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

struct Ctx {
    e: Env,
    tok: String,
    csrf: String,
}

async fn ctx(setup: impl FnOnce(&mut Repo)) -> Ctx {
    let e = env_with(setup);
    let (tok, csrf) = login(&e.app).await;
    Ctx { e, tok, csrf }
}

impl Ctx {
    async fn create(&self, project: &str) -> String {
        let r = post(
            &self.e.app,
            &format!("/api/projects/{project}/uploads"),
            &self.tok,
            &self.csrf,
            json!({}),
        )
        .await;
        assert_eq!(
            r.status,
            StatusCode::OK,
            "{}",
            String::from_utf8_lossy(&r.body)
        );
        r.json()["id"].as_str().unwrap().to_owned()
    }

    async fn put(&self, id: &str, path: &str, data: Vec<u8>) -> Reply {
        send(
            &self.e.app,
            Method::PUT,
            &format!("/api/uploads/{id}/file?path={}", enc(path)),
            Req {
                cookie: Some(&self.tok),
                csrf: Some(&self.csrf),
                raw: Some(data),
                ..Default::default()
            },
        )
        .await
    }

    async fn zip(&self, id: &str, data: Vec<u8>) -> Reply {
        send(
            &self.e.app,
            Method::POST,
            &format!("/api/uploads/{id}/zip"),
            Req {
                cookie: Some(&self.tok),
                csrf: Some(&self.csrf),
                raw: Some(data),
                ..Default::default()
            },
        )
        .await
    }

    async fn summary(&self, id: &str, mode: &str) -> Value {
        let r = get(
            &self.e.app,
            &format!("/api/uploads/{id}?mode={mode}"),
            &self.tok,
        )
        .await;
        assert_eq!(r.status, StatusCode::OK);
        r.json()
    }

    async fn commit(&self, id: &str, message: &str, mode: &str) -> Reply {
        post(
            &self.e.app,
            &format!("/api/uploads/{id}/commit"),
            &self.tok,
            &self.csrf,
            json!({"message": message, "mode": mode}),
        )
        .await
    }

    async fn tree_paths(&self, project: &str) -> Vec<String> {
        let t = get(
            &self.e.app,
            &format!("/api/projects/{project}/tree"),
            &self.tok,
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

    async fn download(&self, project: &str, path: &str) -> Vec<u8> {
        get(
            &self.e.app,
            &format!("/api/projects/{project}/file?path={}", enc(path)),
            &self.tok,
        )
        .await
        .body
    }
}

fn album(r: &mut Repo) {
    commit_samples(r, "album", &sample_files());
}

fn make_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
    use zip::write::SimpleFileOptions;
    let mut zw = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    for (name, data) in entries {
        zw.start_file(
            *name,
            SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored),
        )
        .unwrap();
        zw.write_all(data).unwrap();
    }
    zw.finish().unwrap().into_inner()
}

#[tokio::test]
async fn upload_summary_and_merge_commit() {
    let c = ctx(album).await;
    let id = c.create("album").await;
    let big = pseudo_random(5 * 1024 * 1024 + 17, 99);
    let song = sample_files()
        .into_iter()
        .find(|(p, _)| *p == "song.wav")
        .unwrap()
        .1;
    assert_eq!(
        c.put(&id, "notes.txt", b"changed notes".to_vec())
            .await
            .status,
        StatusCode::OK
    );
    assert_eq!(
        c.put(&id, "new/track.wav", big.clone()).await.status,
        StatusCode::OK
    );
    assert_eq!(c.put(&id, "song.wav", song).await.status, StatusCode::OK);

    let replace = c.summary(&id, "replace").await;
    assert_eq!(
        (
            replace["added"].as_u64(),
            replace["modified"].as_u64(),
            replace["unchanged"].as_u64()
        ),
        (Some(1), Some(1), Some(1))
    );
    assert_eq!(
        replace["removed"].as_u64(),
        Some(sample_files().len() as u64 - 2)
    );
    assert_eq!(replace["examples"]["added"][0], "new/track.wav");
    let merge = c.summary(&id, "merge").await;
    assert_eq!(merge["removed"], 0);
    assert_eq!(merge["can_commit"], true);

    let head_before = get(&c.e.app, "/api/projects/album", &c.tok).await.json()["lines"][0]["head"]
        .as_str()
        .unwrap()
        .to_owned();
    let done = c.commit(&id, "Add the new track", "merge").await;
    assert_eq!(
        done.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&done.body)
    );
    let snap = done.json()["snapshot"].as_str().unwrap().to_owned();
    assert_eq!(
        (
            done.json()["added"].as_u64(),
            done.json()["modified"].as_u64()
        ),
        (Some(1), Some(1))
    );

    // History: new head, right parent, message and author.
    let log = get(&c.e.app, "/api/projects/album/log", &c.tok)
        .await
        .json();
    assert_eq!(log["snapshots"][0]["id"], snap.as_str());
    assert_eq!(log["snapshots"][0]["message"], "Add the new track");
    assert_eq!(log["snapshots"][0]["author"], "alex");
    assert_eq!(log["snapshots"][0]["parents"][0], head_before.as_str());

    // Merge kept the old files, added the new one, and content is byte-exact.
    let paths = c.tree_paths("album").await;
    assert_eq!(paths.len(), sample_files().len() + 1);
    assert!(
        paths.contains(&"new/track.wav".to_owned()) && paths.contains(&"session.als".to_owned())
    );
    assert!(c.download("album", "new/track.wav").await == big);
    assert_eq!(c.download("album", "notes.txt").await, b"changed notes");

    // The session is consumed.
    assert_eq!(
        c.commit(&id, "again", "merge").await.status,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn replace_mode_makes_the_version_exactly_the_upload() {
    let c = ctx(album).await;
    let id = c.create("album").await;
    c.put(&id, "only.txt", b"just this".to_vec()).await;
    c.put(&id, "dir/also.txt", b"and this".to_vec()).await;
    let done = c.commit(&id, "", "replace").await;
    assert_eq!(done.status, StatusCode::OK);
    assert_eq!(
        done.json()["removed"].as_u64(),
        Some(sample_files().len() as u64)
    );
    assert_eq!(c.tree_paths("album").await, ["dir/also.txt", "only.txt"]);
    let log = get(&c.e.app, "/api/projects/album/log", &c.tok)
        .await
        .json();
    assert_eq!(
        log["snapshots"][0]["message"], "Uploaded 2 files",
        "blank message gets a default"
    );
}

#[tokio::test]
async fn first_upload_into_an_empty_project() {
    let c = ctx(|r| {
        r.create_project("fresh").unwrap();
    })
    .await;
    let id = c.create("fresh").await;
    c.put(&id, "empty.bin", Vec::new()).await;
    c.put(&id, "a.txt", b"a".to_vec()).await;
    assert_eq!(
        c.commit(&id, "first", "replace").await.status,
        StatusCode::OK
    );
    let log = get(&c.e.app, "/api/projects/fresh/log", &c.tok)
        .await
        .json();
    assert_eq!(log["snapshots"].as_array().unwrap().len(), 1);
    assert!(log["snapshots"][0]["parents"]
        .as_array()
        .unwrap()
        .is_empty());
    assert_eq!(c.tree_paths("fresh").await, ["a.txt", "empty.bin"]);
    assert!(c.download("fresh", "empty.bin").await.is_empty());
}

#[tokio::test]
async fn unchanged_upload_cannot_create_an_empty_version() {
    let c = ctx(album).await;
    let id = c.create("album").await;
    for (path, data) in sample_files() {
        assert_eq!(c.put(&id, path, data).await.status, StatusCode::OK);
    }
    let s = c.summary(&id, "replace").await;
    assert_eq!(
        (
            s["added"].as_u64(),
            s["modified"].as_u64(),
            s["removed"].as_u64()
        ),
        (Some(0), Some(0), Some(0))
    );
    assert_eq!(s["can_commit"], false);
    assert_eq!(
        c.commit(&id, "nothing", "replace").await.status,
        StatusCode::CONFLICT
    );
    // The session survives so the user can add more.
    c.put(&id, "extra.txt", b"x".to_vec()).await;
    assert_eq!(
        c.commit(&id, "extra", "replace").await.status,
        StatusCode::OK
    );
}

#[tokio::test]
async fn bad_names_are_reported_and_block_the_commit() {
    let c = ctx(album).await;
    let id = c.create("album").await;
    c.put(&id, "good.txt", b"ok".to_vec()).await;
    for bad in [
        "../escape.txt",
        "/etc/passwd",
        "a//b.txt",
        "CON.txt",
        "what?.wav",
        "trailing.",
        "x/./y",
    ] {
        let r = c.put(&id, bad, b"x".to_vec()).await;
        assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{bad:?}");
    }
    let s = c.summary(&id, "merge").await;
    assert_eq!(s["problems"].as_array().unwrap().len(), 7);
    assert_eq!(s["can_commit"], false);
    let r = c.commit(&id, "x", "merge").await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(r.json()["problems"].as_array().unwrap().len(), 7);
    assert!(
        !c.tree_paths("album").await.contains(&"good.txt".to_owned()),
        "nothing was committed"
    );
}

#[tokio::test]
async fn case_collisions_between_uploaded_files_are_rejected() {
    let c = ctx(album).await;
    let id = c.create("album").await;
    c.put(&id, "drums/Kick.wav", b"1".to_vec()).await;
    c.put(&id, "drums/kick.wav", b"2".to_vec()).await;
    let r = c.commit(&id, "x", "merge").await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);
    let text = r.json()["problems"].to_string();
    assert!(
        text.contains("Kick.wav") && text.contains("kick.wav") && text.contains("letter case"),
        "{text}"
    );
}

#[tokio::test]
async fn uploads_collide_with_existing_files_case_insensitively_in_merge_mode() {
    let c = ctx(album).await;
    let id = c.create("album").await;
    c.put(&id, "NOTES.TXT", b"shouting".to_vec()).await;
    let r = c.commit(&id, "x", "merge").await;
    assert_eq!(
        r.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "notes.txt already exists"
    );
    // In replace mode the old file is gone, so there's no clash.
    assert_eq!(c.commit(&id, "x", "replace").await.status, StatusCode::OK);
}

#[tokio::test]
async fn ignored_files_are_skipped_not_stored() {
    let c = ctx(|r| {
        r.create_project("p").unwrap();
    })
    .await;
    let id = c.create("p").await;
    for junk in [
        ".DS_Store",
        "sub/.DS_Store",
        "Set/Backup/old.als",
        "scratch.tmp",
        "Icon\r",
        "__MACOSX/x",
    ] {
        let r = c.put(&id, junk, b"junk".to_vec()).await;
        assert_eq!(r.status, StatusCode::OK, "{junk:?}");
        assert_eq!(r.json()["skipped"], true, "{junk:?}");
    }
    c.put(&id, "Set/live.als", b"keep".to_vec()).await;
    let s = c.summary(&id, "replace").await;
    assert_eq!(
        (s["files"].as_u64(), s["skipped"].as_u64()),
        (Some(1), Some(6))
    );
    c.commit(&id, "x", "replace").await;
    assert_eq!(c.tree_paths("p").await, ["Set/live.als"]);
}

#[tokio::test]
async fn zip_upload_unpacks_strips_root_and_skips_junk() {
    let c = ctx(|r| {
        r.create_project("p").unwrap();
    })
    .await;
    let id = c.create("p").await;
    let zip = make_zip(&[
        ("Proj/a.txt", b"alpha"),
        ("Proj/sub/b.bin", &pseudo_random(2_000_000, 5)),
        ("Proj/.DS_Store", b"junk"),
        ("__MACOSX/Proj/._a.txt", b"junk"),
    ]);
    let r = c.zip(&id, zip).await;
    assert_eq!(
        r.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&r.body)
    );
    assert_eq!(r.json()["stripped_root"], "Proj");
    assert_eq!(r.json()["files"], 2);
    let s = c.summary(&id, "replace").await;
    assert_eq!(s["stripped_root"], "Proj");
    assert_eq!(s["skipped"], 2);
    assert_eq!(
        c.commit(&id, "from zip", "replace").await.status,
        StatusCode::OK
    );
    assert_eq!(c.tree_paths("p").await, ["a.txt", "sub/b.bin"]);
    assert_eq!(c.download("p", "a.txt").await, b"alpha");
    assert!(c.download("p", "sub/b.bin").await == pseudo_random(2_000_000, 5));
    // The spooled zip must not be left behind in tmp/.
    let leftovers = std::fs::read_dir(c.e.dd.tmp_dir())
        .unwrap()
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().starts_with("upload-"))
        .count();
    assert_eq!(leftovers, 0);
}

/// Zips from macOS, Windows and `zip` are deflate-compressed; stored-only zips would hide a missing decoder.
#[tokio::test]
async fn deflate_compressed_zips_are_unpacked() {
    use zip::write::SimpleFileOptions;
    let c = ctx(|r| {
        r.create_project("p").unwrap();
    })
    .await;
    let id = c.create("p").await;
    let text = "the same line over and over\n".repeat(5000);
    let mut zw = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    zw.start_file(
        "Session/take.txt",
        SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated),
    )
    .unwrap();
    zw.write_all(text.as_bytes()).unwrap();
    zw.start_file(
        "Session/raw.bin",
        SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored),
    )
    .unwrap();
    zw.write_all(b"stored").unwrap();
    let bytes = zw.finish().unwrap().into_inner();
    assert!(
        bytes.len() < text.len() / 5,
        "the text entry really is compressed"
    );

    let r = c.zip(&id, bytes).await;
    assert_eq!(
        r.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&r.body)
    );
    assert_eq!(c.commit(&id, "x", "replace").await.status, StatusCode::OK);
    assert_eq!(c.download("p", "take.txt").await, text.as_bytes());
    assert_eq!(c.download("p", "raw.bin").await, b"stored");
}

#[tokio::test]
async fn zip_without_a_single_root_keeps_paths_as_is() {
    let c = ctx(|r| {
        r.create_project("p").unwrap();
    })
    .await;
    let id = c.create("p").await;
    let r = c
        .zip(&id, make_zip(&[("a.txt", b"1"), ("dir/b.txt", b"2")]))
        .await;
    assert_eq!(r.json()["stripped_root"], Value::Null);
    c.commit(&id, "x", "replace").await;
    assert_eq!(c.tree_paths("p").await, ["a.txt", "dir/b.txt"]);
}

#[tokio::test]
async fn zip_slip_entries_are_rejected() {
    let c = ctx(|r| {
        r.create_project("p").unwrap();
    })
    .await;
    let id = c.create("p").await;
    let r = c
        .zip(
            &id,
            make_zip(&[
                ("ok.txt", b"fine"),
                ("../../evil.txt", b"pwned"),
                ("/abs/evil.txt", b"pwned"),
            ]),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);
    let commit = c.commit(&id, "x", "replace").await;
    assert_eq!(commit.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(commit.json()["problems"]
        .to_string()
        .contains("unsafe path"));
    let log = get(&c.e.app, "/api/projects/p/log", &c.tok).await.json();
    assert!(
        log["snapshots"].as_array().unwrap().is_empty(),
        "nothing was committed"
    );
}

#[tokio::test]
async fn non_zip_bytes_are_a_clean_400() {
    let c = ctx(|r| {
        r.create_project("p").unwrap();
    })
    .await;
    let id = c.create("p").await;
    let r = c.zip(&id, b"this is not a zip archive".to_vec()).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert!(r.json()["error"].as_str().unwrap().contains("zip"));
}

#[tokio::test]
async fn upload_endpoints_are_protected() {
    let c = ctx(album).await;
    let id = c.create("album").await;

    // CSRF is required on every write.
    let no_csrf = send(
        &c.e.app,
        Method::PUT,
        &format!("/api/uploads/{id}/file?path=a.txt"),
        Req {
            cookie: Some(&c.tok),
            raw: Some(b"x".to_vec()),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(no_csrf.status, StatusCode::FORBIDDEN);
    // Login is required.
    let anon = send(
        &c.e.app,
        Method::PUT,
        &format!("/api/uploads/{id}/file?path=a.txt"),
        Req {
            raw: Some(b"x".to_vec()),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(anon.status, StatusCode::UNAUTHORIZED);
    let anon_create = send(
        &c.e.app,
        Method::POST,
        "/api/projects/album/uploads",
        Req {
            json: Some(json!({})),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(anon_create.status, StatusCode::UNAUTHORIZED);

    // Unknown ids and unknown projects/lines.
    assert_eq!(
        c.put("0123456789abcdef0123456789abcdef", "a.txt", b"x".to_vec())
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    let missing_project = post(
        &c.e.app,
        "/api/projects/nope/uploads",
        &c.tok,
        &c.csrf,
        json!({}),
    )
    .await;
    assert_eq!(missing_project.status, StatusCode::NOT_FOUND);
    let missing_line = post(
        &c.e.app,
        "/api/projects/album/uploads",
        &c.tok,
        &c.csrf,
        json!({"line": "ghost"}),
    )
    .await;
    assert_eq!(missing_line.status, StatusCode::NOT_FOUND);
    let bad_mode = get(&c.e.app, &format!("/api/uploads/{id}?mode=bogus"), &c.tok).await;
    assert_eq!(bad_mode.status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn abort_discards_the_session_and_changes_nothing() {
    let c = ctx(album).await;
    let id = c.create("album").await;
    c.put(&id, "x.txt", b"x".to_vec()).await;
    let r = send(
        &c.e.app,
        Method::DELETE,
        &format!("/api/uploads/{id}"),
        Req {
            cookie: Some(&c.tok),
            csrf: Some(&c.csrf),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(
        get(&c.e.app, &format!("/api/uploads/{id}"), &c.tok)
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(c.tree_paths("album").await.len(), sample_files().len());
}

#[tokio::test]
async fn uploading_to_a_specific_line_leaves_main_alone() {
    let c = ctx(album).await;
    let line = post(
        &c.e.app,
        "/api/projects/album/fork-line",
        &c.tok,
        &c.csrf,
        json!({"from": "main", "line": "alt"}),
    )
    .await;
    assert_eq!(line.status, StatusCode::OK);
    let r = post(
        &c.e.app,
        "/api/projects/album/uploads",
        &c.tok,
        &c.csrf,
        json!({"line": "alt"}),
    )
    .await;
    let id = r.json()["id"].as_str().unwrap().to_owned();
    c.put(&id, "alt-only.txt", b"x".to_vec()).await;
    assert_eq!(
        c.commit(&id, "on alt", "merge").await.status,
        StatusCode::OK
    );
    let detail = get(&c.e.app, "/api/projects/album", &c.tok).await.json();
    let heads: std::collections::HashMap<_, _> = detail["lines"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| {
            (
                l["name"].as_str().unwrap().to_owned(),
                l["head"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    assert_ne!(heads["alt"], heads["main"]);
    let main_tree = get(&c.e.app, "/api/projects/album/tree?ref=main", &c.tok)
        .await
        .json();
    assert!(!main_tree["entries"].to_string().contains("alt-only.txt"));
    let alt_tree = get(&c.e.app, "/api/projects/album/tree?ref=alt", &c.tok)
        .await
        .json();
    assert!(alt_tree["entries"].to_string().contains("alt-only.txt"));
}
