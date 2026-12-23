use super::tests::*;
use crate::net::http::enc;
use crate::repo::testkit::by;
use crate::repo::Repo;
use axum::http::Method;
use axum::http::StatusCode;
use serde_json::{json, Value};
use std::io::Write;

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
        put_upload_file(&self.e.app, id, path, &data, &self.tok, &self.csrf).await
    }

    async fn zip(&self, id: &str, data: Vec<u8>) -> Reply {
        send_bytes(
            &self.e.app,
            Method::POST,
            &format!("/api/uploads/{id}/zip"),
            &self.tok,
            &self.csrf,
            data,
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

    let log = get(&c.e.app, "/api/projects/album/log", &c.tok)
        .await
        .json();
    assert_eq!(log["snapshots"][0]["id"], snap.as_str());
    assert_eq!(log["snapshots"][0]["message"], "Add the new track");
    assert_eq!(log["snapshots"][0]["author"], "alex");
    assert_eq!(log["snapshots"][0]["parents"][0], head_before.as_str());

    let paths = c.tree_paths("album").await;
    assert_eq!(paths.len(), sample_files().len() + 1);
    assert!(
        paths.contains(&"new/track.wav".to_owned()) && paths.contains(&"session.als".to_owned())
    );
    assert!(c.download("album", "new/track.wav").await == big);
    assert_eq!(c.download("album", "notes.txt").await, b"changed notes");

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
    assert_empty!(log["snapshots"][0]["parents"].as_array().unwrap());
    assert_eq!(c.tree_paths("fresh").await, ["a.txt", "empty.bin"]);
    assert_empty!(c.download("fresh", "empty.bin").await);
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
async fn a_name_that_is_both_a_file_and_a_folder_is_a_problem_not_an_internal_error() {
    let c = ctx(album).await;
    // In one upload: `stems` and `stems/x.txt`.
    let id = c.create("album").await;
    c.put(&id, "stems", b"1".to_vec()).await;
    c.put(&id, "stems/x.txt", b"2".to_vec()).await;
    let r = c.commit(&id, "x", "replace").await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", r.json());
    assert!(r.json()["problems"]
        .to_string()
        .contains("stems is both a file and a folder"));
    // A folder under a file the line already has, merged in.
    let id = c.create("album").await;
    c.put(&id, "notes.txt/child.txt", b"3".to_vec()).await;
    let r = c.commit(&id, "x", "merge").await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", r.json());
    assert!(r.json()["problems"]
        .to_string()
        .contains("notes.txt is both"));
    // In replace mode the old notes.txt is gone, so there's no clash.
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
        // A synced folder dropped into the browser brings the copies its syncs set aside.
        ".stemma-trash/20261201-101500/song.wav",
        "Set/.stemma-trash/t1/live.als",
    ] {
        let r = c.put(&id, junk, b"junk".to_vec()).await;
        assert_eq!(r.status, StatusCode::OK, "{junk:?}");
        assert_eq!(r.json()["skipped"], true, "{junk:?}");
    }
    c.put(&id, "Set/live.als", b"keep".to_vec()).await;
    let s = c.summary(&id, "replace").await;
    assert_eq!(
        (s["files"].as_u64(), s["skipped"].as_u64()),
        (Some(1), Some(8))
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
    let leftovers = std::fs::read_dir(c.e.dd.tmp_dir())
        .unwrap()
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().starts_with("upload-"))
        .count();
    assert_eq!(leftovers, 0);
}

#[tokio::test]
async fn a_zip_sent_in_pieces_is_unpacked_when_complete() {
    let c = ctx(|r| {
        r.create_project("p").unwrap();
    })
    .await;
    let id = c.create("p").await;
    let big = pseudo_random(3_000_000, 9);
    let zip = make_zip(&[("Proj/a.txt", b"alpha"), ("Proj/big.bin", &big)]);
    let r = post(
        &c.e.app,
        &format!("/api/uploads/{id}/parts"),
        &c.tok,
        &c.csrf,
        json!({"path": "Proj.zip", "size": zip.len(), "zip": true}),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.json());
    let part = r.json()["part"].as_str().unwrap().to_owned();
    let mut offset = 0u64;
    for piece in zip.chunks(1_000_000) {
        let r = c.part_patch(&id, &part, offset, piece).await;
        assert_eq!(r.status, StatusCode::OK, "{:?}", r.json());
        offset = r.json()["offset"].as_u64().unwrap();
    }
    let r = c.part_finish(&id, &part).await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.json());
    assert_eq!(r.json()["files"], 2);
    assert_eq!(r.json()["stripped_root"], "Proj");
    assert_eq!(
        c.commit(&id, "zip in pieces", "replace").await.status,
        StatusCode::OK
    );
    assert_eq!(c.tree_paths("p").await, ["a.txt", "big.bin"]);
    assert!(c.download("p", "big.bin").await == big);
    assert_eq!(c.part_files(), 0, "the pieces are gone once unpacked");
}

/// Stored-only zips would hide a missing decoder.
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

/// Rewrites the uncompressed size of the zip's only entry, in both the local header and the
/// central directory, as a damaged or hostile archive would have it.
fn claim_size(zip: &mut [u8], size: u32) {
    let find = |sig: &[u8]| zip.windows(4).position(|w| w == sig).unwrap();
    let (local, central) = (find(b"PK\x03\x04"), find(b"PK\x01\x02"));
    zip[local + 22..local + 26].copy_from_slice(&size.to_le_bytes());
    zip[central + 24..central + 28].copy_from_slice(&size.to_le_bytes());
}

#[tokio::test]
async fn a_zip_entry_longer_than_it_claims_is_a_problem_not_a_cut_off_file() {
    let c = ctx(|r| {
        r.create_project("p").unwrap();
    })
    .await;
    let id = c.create("p").await;
    let mut zip = make_zip(&[("take.wav", b"the whole take, every second")]);
    claim_size(&mut zip, 8);
    let r = c.zip(&id, zip).await;
    assert_eq!(
        r.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&r.body)
    );
    let commit = c.commit(&id, "x", "replace").await;
    assert_eq!(
        commit.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "an eight-byte take.wav must not be stored: {}",
        String::from_utf8_lossy(&commit.body)
    );
    assert!(commit.json()["problems"].to_string().contains("take.wav"));
}

#[tokio::test]
async fn zip_names_that_escape_or_cannot_exist_on_windows_are_problems() {
    for bad in [
        "..\\evil.txt",
        "C:\\x.txt",
        "C:/x.txt",
        "CON.txt",
        "a/aux.wav",
        "take?.wav",
    ] {
        let c = ctx(|r| {
            r.create_project("p").unwrap();
        })
        .await;
        let id = c.create("p").await;
        let r = c
            .zip(&id, make_zip(&[("ok.txt", b"fine"), (bad, b"nope")]))
            .await;
        assert_eq!(r.status, StatusCode::OK, "{bad}");
        let commit = c.commit(&id, "x", "replace").await;
        if commit.status == StatusCode::UNPROCESSABLE_ENTITY {
            let log = get(&c.e.app, "/api/projects/p/log", &c.tok).await.json();
            assert!(log["snapshots"].as_array().unwrap().is_empty(), "{bad}");
            continue;
        }
        // Or the name was made safe on the way in (the zip reader drops a drive prefix): then
        // what was stored stays inside the project and can exist on every system.
        assert_eq!(commit.status, StatusCode::OK, "{bad}");
        let tree = get(&c.e.app, "/api/projects/p/tree?ref=main", &c.tok)
            .await
            .json();
        for e in tree["entries"].as_array().unwrap() {
            let path = e["path"].as_str().unwrap();
            assert!(
                path.split('/')
                    .all(|p| p != ".." && crate::ingest::windows_problem(p).is_none()),
                "{bad} was stored as {path:?}"
            );
        }
    }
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
    let anon_create = post_anon(&c.e.app, "/api/projects/album/uploads", json!({})).await;
    assert_eq!(anon_create.status, StatusCode::UNAUTHORIZED);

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
    let r = delete_as(&c.e.app, &format!("/api/uploads/{id}"), &c.tok, &c.csrf).await;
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

impl Ctx {
    async fn part_create(&self, id: &str, path: &str, size: usize) -> Reply {
        post(
            &self.e.app,
            &format!("/api/uploads/{id}/parts"),
            &self.tok,
            &self.csrf,
            json!({"path": path, "size": size}),
        )
        .await
    }

    async fn part_patch(&self, id: &str, part: &str, offset: u64, data: &[u8]) -> Reply {
        send_bytes(
            &self.e.app,
            Method::PATCH,
            &format!("/api/uploads/{id}/parts/{part}?offset={offset}"),
            &self.tok,
            &self.csrf,
            data.to_vec(),
        )
        .await
    }

    async fn part_status(&self, id: &str, part: &str) -> Reply {
        get(
            &self.e.app,
            &format!("/api/uploads/{id}/parts/{part}"),
            &self.tok,
        )
        .await
    }

    async fn part_finish(&self, id: &str, part: &str) -> Reply {
        post(
            &self.e.app,
            &format!("/api/uploads/{id}/parts/{part}/finish"),
            &self.tok,
            &self.csrf,
            json!({}),
        )
        .await
    }

    fn part_files(&self) -> usize {
        std::fs::read_dir(self.e.dd.tmp_dir())
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().starts_with("up-"))
            .count()
    }
}

async fn new_part(c: &Ctx, id: &str, path: &str, size: usize) -> String {
    let r = c.part_create(id, path, size).await;
    assert_eq!(
        r.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&r.body)
    );
    assert_eq!(r.json()["offset"], 0);
    r.json()["part"].as_str().unwrap().to_owned()
}

#[tokio::test]
async fn upload_in_pieces_is_byte_exact_and_commits() {
    let c = ctx(|r| {
        r.create_project("p").unwrap();
    })
    .await;
    let id = c.create("p").await;
    let data = pseudo_random(5 * 1024 * 1024 + 321, 11);
    let part = new_part(&c, &id, "Bounces/big.wav", data.len()).await;

    let mut offset = 0usize;
    for piece in data.chunks(1_500_000) {
        let r = c.part_patch(&id, &part, offset as u64, piece).await;
        assert_eq!(
            r.status,
            StatusCode::OK,
            "{}",
            String::from_utf8_lossy(&r.body)
        );
        offset += piece.len();
        assert_eq!(r.json()["offset"], offset);
    }
    assert_eq!(c.part_status(&id, &part).await.json()["offset"], data.len());
    assert_eq!(c.part_files(), 1);

    let done = c.part_finish(&id, &part).await;
    assert_eq!(
        done.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&done.body)
    );
    assert_eq!(done.json()["size"], data.len());
    assert_eq!(
        c.part_files(),
        0,
        "the temp file is gone once the file is staged"
    );

    assert_eq!(
        c.commit(&id, "big one", "replace").await.status,
        StatusCode::OK
    );
    assert!(
        c.download("p", "Bounces/big.wav").await == data,
        "content differs"
    );
    assert_eq!(
        c.part_finish(&id, &part).await.status,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn a_stale_offset_tells_the_client_where_to_resume() {
    let c = ctx(|r| {
        r.create_project("p").unwrap();
    })
    .await;
    let id = c.create("p").await;
    let data = pseudo_random(3_000_000, 4);
    let part = new_part(&c, &id, "a.bin", data.len()).await;
    assert_eq!(
        c.part_patch(&id, &part, 0, &data[..1_000_000]).await.status,
        StatusCode::OK
    );

    // The connection "dropped" and the client retries the first piece: the server says where it is.
    let retry = c.part_patch(&id, &part, 0, &data[..1_000_000]).await;
    assert_eq!(retry.status, StatusCode::CONFLICT);
    assert_eq!(retry.json()["offset"], 1_000_000);
    let ahead = c
        .part_patch(&id, &part, 2_000_000, &data[2_000_000..])
        .await;
    assert_eq!(ahead.status, StatusCode::CONFLICT, "can't skip ahead");
    assert_eq!(ahead.json()["offset"], 1_000_000);

    assert_eq!(
        c.part_patch(&id, &part, 1_000_000, &data[1_000_000..])
            .await
            .status,
        StatusCode::OK
    );
    assert_eq!(c.part_finish(&id, &part).await.status, StatusCode::OK);
    c.commit(&id, "x", "replace").await;
    assert!(c.download("p", "a.bin").await == data);
}

#[tokio::test]
async fn pieces_cannot_exceed_the_declared_size_and_incomplete_files_cannot_finish() {
    let c = ctx(|r| {
        r.create_project("p").unwrap();
    })
    .await;
    let id = c.create("p").await;
    let part = new_part(&c, &id, "a.bin", 100).await;
    assert_eq!(
        c.part_patch(&id, &part, 0, &[1u8; 60]).await.status,
        StatusCode::OK
    );

    let too_much = c.part_patch(&id, &part, 60, &[2u8; 60]).await;
    assert_eq!(too_much.status, StatusCode::BAD_REQUEST);
    assert_eq!(
        c.part_status(&id, &part).await.json()["offset"],
        60,
        "the rejected bytes were rolled back"
    );

    let early = c.part_finish(&id, &part).await;
    assert_eq!(early.status, StatusCode::CONFLICT);
    assert_eq!(early.json()["offset"], 60);

    assert_eq!(
        c.part_patch(&id, &part, 60, &[3u8; 40]).await.status,
        StatusCode::OK
    );
    assert_eq!(c.part_finish(&id, &part).await.status, StatusCode::OK);
    c.commit(&id, "x", "replace").await;
    let mut want = vec![1u8; 60];
    want.extend([3u8; 40]);
    assert_eq!(c.download("p", "a.bin").await, want);
}

#[tokio::test]
async fn pieces_follow_the_same_path_rules_as_other_uploads() {
    let c = ctx(|r| {
        r.create_project("p").unwrap();
    })
    .await;
    let id = c.create("p").await;
    let ignored = c.part_create(&id, ".DS_Store", 10).await;
    assert_eq!(ignored.status, StatusCode::OK);
    assert_eq!(ignored.json()["skipped"], true);
    for bad in ["../x.bin", "CON.wav", "a//b"] {
        assert_eq!(
            c.part_create(&id, bad, 10).await.status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{bad}"
        );
    }
    assert_eq!(c.part_files(), 0, "no temp file for refused paths");
    let s = c.summary(&id, "merge").await;
    assert_eq!(
        (
            s["skipped"].as_u64(),
            s["problems"].as_array().unwrap().len()
        ),
        (Some(1), 3)
    );
}

#[tokio::test]
async fn temp_files_do_not_outlive_the_upload() {
    let c = ctx(|r| {
        r.create_project("p").unwrap();
    })
    .await;
    let id = c.create("p").await;
    let part = new_part(&c, &id, "a.bin", 50).await;
    c.part_patch(&id, &part, 0, &[1u8; 10]).await;
    assert_eq!(c.part_files(), 1);
    let del = delete_as(
        &c.e.app,
        &format!("/api/uploads/{id}/parts/{part}"),
        &c.tok,
        &c.csrf,
    )
    .await;
    assert_eq!(del.status, StatusCode::OK);
    assert_eq!(c.part_files(), 0);

    let p1 = new_part(&c, &id, "b.bin", 50).await;
    let _p2 = new_part(&c, &id, "c.bin", 50).await;
    c.part_patch(&id, &p1, 0, &[1u8; 10]).await;
    assert_eq!(c.part_files(), 2);
    let abort = delete_as(&c.e.app, &format!("/api/uploads/{id}"), &c.tok, &c.csrf).await;
    assert_eq!(abort.status, StatusCode::OK);
    assert_eq!(c.part_files(), 0);

    let id = c.create("p").await;
    c.put(&id, "real.txt", b"x".to_vec()).await;
    let _dangling = new_part(&c, &id, "never-finished.bin", 50).await;
    assert_eq!(c.part_files(), 1);
    assert_eq!(c.commit(&id, "x", "replace").await.status, StatusCode::OK);
    assert_eq!(c.part_files(), 0);
    assert_eq!(
        c.tree_paths("p").await,
        ["real.txt"],
        "the unfinished file isn't in the version"
    );
}

#[tokio::test]
async fn stale_temp_files_are_swept_at_startup() {
    let e = env();
    let tmp = e.dd.tmp_dir();
    for name in [
        "up-abc.part",
        "upload-xyz.zip",
        "pv-123-0.png",
        "drop-1",
        "out-1",
        "cv-abc-out.mp3",
        "job-7.progress",
        "keep-me.txt",
        "12-3.tmp",
    ] {
        std::fs::write(tmp.join(name), b"x").unwrap();
    }
    let two_days_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(48 * 3600);
    for name in ["12-4.tmp", "12-5.clone", "backup-12-ab.part", "mine-2.tmp"] {
        let f = std::fs::File::create(tmp.join(name)).unwrap();
        f.set_modified(two_days_ago).unwrap();
    }
    let _again = super::AppState::new(&e.dd, super::ServeOptions::default()).unwrap();
    let mut left: Vec<String> = std::fs::read_dir(&tmp)
        .unwrap()
        .map(|f| f.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    left.sort();
    // A fresh object file may be another command's, still being written.
    assert_eq!(left, ["12-3.tmp", "keep-me.txt", "mine-2.tmp"]);
}

#[tokio::test]
async fn piece_endpoints_are_protected() {
    let c = ctx(|r| {
        r.create_project("p").unwrap();
    })
    .await;
    let id = c.create("p").await;
    let part = new_part(&c, &id, "a.bin", 10).await;

    let no_csrf = send(
        &c.e.app,
        Method::PATCH,
        &format!("/api/uploads/{id}/parts/{part}?offset=0"),
        Req {
            cookie: Some(&c.tok),
            raw: Some(vec![1]),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(no_csrf.status, StatusCode::FORBIDDEN);
    let anon = send(
        &c.e.app,
        Method::PATCH,
        &format!("/api/uploads/{id}/parts/{part}?offset=0"),
        Req {
            raw: Some(vec![1]),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(anon.status, StatusCode::UNAUTHORIZED);
    assert_eq!(
        c.part_status(&id, "nonexistent").await.status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        c.part_patch("0123456789abcdef0123456789abcdef", &part, 0, b"x")
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        c.part_status(&id, &part).await.json()["offset"],
        0,
        "nothing was written by the refused requests"
    );
}

fn album_with_folders(r: &mut Repo) {
    let rec = crate::store::ingest_reader(r.blobs(), &b"song"[..]).unwrap();
    let entry = crate::model::ManifestEntry {
        path: "song.wav".into(),
        size: rec.size,
        executable: false,
        file_hash: rec.file_hash,
        chunks: rec.chunks,
    };
    let m = crate::model::Manifest::with_dirs(vec![entry], vec!["Bounces".into()]).unwrap();
    let pid = r.create_project("album").unwrap();
    r.commit(pid, crate::repo::MAIN_LINE, &m, by("Alex", "first take"))
        .unwrap();
}

#[tokio::test]
async fn an_upload_keeps_the_empty_folders_unless_it_replaces_everything() {
    let c = ctx(album_with_folders).await;
    let dirs = |c: &Ctx| {
        let (app, tok) = (c.e.app.clone(), c.tok.clone());
        async move { get(&app, "/api/projects/album/tree", &tok).await.json()["dirs"].clone() }
    };
    assert_eq!(dirs(&c).await, json!(["Bounces"]));

    let id = c.create("album").await;
    c.put(&id, "new.txt", b"hello".to_vec()).await;
    assert_eq!(c.commit(&id, "", "merge").await.status, StatusCode::OK);
    assert_eq!(
        dirs(&c).await,
        json!(["Bounces"]),
        "adding files keeps the folder"
    );

    let id = c.create("album").await;
    c.put(&id, "only.txt", b"just this".to_vec()).await;
    assert_eq!(c.commit(&id, "", "replace").await.status, StatusCode::OK);
    assert_eq!(
        dirs(&c).await,
        json!([]),
        "a full replacement is exactly what was uploaded"
    );
}

#[tokio::test]
async fn a_replacing_upload_keeps_the_empty_folders_it_declares_and_drops_the_rest() {
    let c = ctx(album_with_folders).await;
    let tree = |c: &Ctx| {
        let (app, tok) = (c.e.app.clone(), c.tok.clone());
        async move { get(&app, "/api/projects/album/tree", &tok).await.json()["dirs"].clone() }
    };

    // Declared: the version gains the folder (and the old one goes, as the folder no longer has it).
    let id = c.create("album").await;
    c.put(&id, "song.wav", b"song".to_vec()).await;
    let r = c
        .declare_dirs(
            &id,
            json!(["Ableton Project Info", "Samples/Empty", ".DS_Store/x"]),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);
    let sum = get(&c.e.app, &format!("/api/uploads/{id}?mode=replace"), &c.tok)
        .await
        .json();
    assert_eq!(sum["folders_added"], 2);
    assert_eq!(sum["folders_removed"], 1);
    assert_eq!(sum["can_commit"], true, "a folder-only change is a change");
    assert_eq!(c.commit(&id, "", "replace").await.status, StatusCode::OK);
    assert_eq!(
        tree(&c).await,
        json!(["Ableton Project Info", "Samples/Empty"])
    );

    // The same folders again change nothing.
    let id = c.create("album").await;
    c.put(&id, "song.wav", b"song".to_vec()).await;
    c.declare_dirs(&id, json!(["Samples/Empty", "Ableton Project Info"]))
        .await;
    let same = c.commit(&id, "", "replace").await;
    assert_eq!(same.status, StatusCode::CONFLICT);
    assert_eq!(same.json()["code"], "no_changes", "clients go by the code");

    // Only folders differ: still a version. A folder that now has a file in it is no longer empty.
    let id = c.create("album").await;
    c.put(&id, "song.wav", b"song".to_vec()).await;
    c.put(&id, "Samples/Empty/a.wav", b"a".to_vec()).await;
    c.declare_dirs(&id, json!(["Ableton Project Info"])).await;
    assert_eq!(c.commit(&id, "", "replace").await.status, StatusCode::OK);
    assert_eq!(tree(&c).await, json!(["Ableton Project Info"]));

    // Names a Windows machine could not hold are refused like file names.
    let id = c.create("album").await;
    c.put(&id, "song.wav", b"song".to_vec()).await;
    c.declare_dirs(&id, json!(["bad|name"])).await;
    assert_eq!(
        c.commit(&id, "", "replace").await.status,
        StatusCode::UNPROCESSABLE_ENTITY
    );
}

fn blake(b: &[u8]) -> String {
    blake3::hash(b).to_hex().to_string()
}

impl Ctx {
    async fn declare(&self, id: &str, path: &str, data: &[u8]) -> Value {
        let r = post(
            &self.e.app,
            &format!("/api/uploads/{id}/declare"),
            &self.tok,
            &self.csrf,
            json!({"files": [{"path": path, "size": data.len(), "file_hash": blake(data)}]}),
        )
        .await;
        assert_eq!(r.status, StatusCode::OK);
        r.json()
    }

    async fn declare_dirs(&self, id: &str, dirs: Value) -> crate::server::tests::Reply {
        post(
            &self.e.app,
            &format!("/api/uploads/{id}/declare"),
            &self.tok,
            &self.csrf,
            json!({ "dirs": dirs }),
        )
        .await
    }

    async fn part_with_hash(&self, id: &str, path: &str, data: &[u8]) -> Value {
        post(
            &self.e.app,
            &format!("/api/uploads/{id}/parts"),
            &self.tok,
            &self.csrf,
            json!({"path": path, "size": data.len(), "file_hash": blake(data)}),
        )
        .await
        .json()
    }
}

#[tokio::test]
async fn declaring_a_file_the_session_already_received_does_not_ask_for_it_again() {
    let c = ctx(|r| {
        r.create_project("p").unwrap();
    })
    .await;
    let id = c.create("p").await;
    assert_eq!(
        c.declare(&id, "a.wav", b"sent").await["need"],
        json!(["a.wav"])
    );
    c.put(&id, "a.wav", b"sent".to_vec()).await;

    let again = c.declare(&id, "a.wav", b"sent").await;
    assert_eq!(again["need"], json!([]));
    assert_eq!(
        (again["staged"].clone(), again["staged_bytes"].clone()),
        (json!(1), json!(4))
    );

    let changed = c.declare(&id, "a.wav", b"edited").await;
    assert_eq!(changed["need"], json!(["a.wav"]));
    assert_eq!(changed["staged"], json!(0));
    let summary = get(&c.e.app, &format!("/api/uploads/{id}"), &c.tok).await;
    assert!(
        !summary.json().to_string().contains("\"a.wav\":"),
        "{}",
        summary.json()
    );
}

#[tokio::test]
async fn a_big_file_cut_off_carries_on_with_the_same_part() {
    let c = ctx(|r| {
        r.create_project("p").unwrap();
    })
    .await;
    let id = c.create("p").await;
    let data = vec![3u8; 100];
    let first = c.part_with_hash(&id, "big.wav", &data).await;
    let part = first["part"].as_str().unwrap().to_owned();
    assert_eq!(first["offset"], 0);
    c.part_patch(&id, &part, 0, &data[..40]).await;

    let again = c.part_with_hash(&id, "big.wav", &data).await;
    assert_eq!(
        (again["part"].as_str().unwrap(), again["offset"].clone()),
        (part.as_str(), json!(40))
    );
    assert_eq!(c.part_files(), 1, "no second copy on disk");

    let other = c.part_with_hash(&id, "big.wav", &[4u8; 100]).await;
    assert_ne!(other["part"].as_str().unwrap(), part);
    assert_eq!(other["offset"], 0);
    let unnamed = c.part_create(&id, "big.wav", 100).await.json();
    assert_ne!(unnamed["part"].as_str().unwrap(), part);
}

#[tokio::test]
async fn a_part_whose_bytes_are_not_the_declared_file_is_refused_and_dropped() {
    let c = ctx(|r| {
        r.create_project("p").unwrap();
    })
    .await;
    let id = c.create("p").await;
    let declared = vec![3u8; 100];
    let made = c.part_with_hash(&id, "big.wav", &declared).await;
    let part = made["part"].as_str().unwrap().to_owned();
    // A resumed attempt that picked up the wrong file, or bytes damaged on the way.
    c.part_patch(&id, &part, 0, &[4u8; 100]).await;

    let r = c.part_finish(&id, &part).await;
    assert_eq!(
        r.status,
        StatusCode::CONFLICT,
        "{}",
        String::from_utf8_lossy(&r.body)
    );
    let summary = get(&c.e.app, &format!("/api/uploads/{id}"), &c.tok).await;
    assert!(
        !summary.json().to_string().contains("big.wav"),
        "{}",
        summary.json()
    );
    let again = c.part_with_hash(&id, "big.wav", &declared).await;
    assert_ne!(again["part"].as_str().unwrap(), part);
    assert_eq!(again["offset"], 0);
}

impl Ctx {
    async fn delete(&self, uri: &str) -> Reply {
        delete_as(&self.e.app, uri, &self.tok, &self.csrf).await
    }
}

#[tokio::test]
async fn room_held_for_a_part_comes_back_when_the_part_is_given_up() {
    let c = ctx(|r| {
        r.create_project("p").unwrap();
    })
    .await;
    // Room is counted from announced sizes until the store is measured again (a minute later),
    // so a part that never arrives must hand its share back or it blocks everyone's uploads.
    crate::repo::DataDir::open(c.e.dd.root())
        .unwrap()
        .set_storage_limit(Some(1_000_000))
        .unwrap();
    let big = 600_000;

    let id = c.create("p").await;
    let part = new_part(&c, &id, "a.wav", big).await;
    let del = c.delete(&format!("/api/uploads/{id}/parts/{part}")).await;
    assert_eq!(del.status, StatusCode::OK);
    let part = new_part(&c, &id, "a.wav", big).await;
    // A part whose bytes turned out not to be the announced file.
    c.part_patch(&id, &part, 0, &vec![1u8; big]).await;
    let refused = post(
        &c.e.app,
        &format!("/api/uploads/{id}/parts"),
        &c.tok,
        &c.csrf,
        json!({"path": "b.wav", "size": big, "file_hash": blake(&vec![2u8; big])}),
    )
    .await;
    assert_eq!(
        refused.status,
        StatusCode::INSUFFICIENT_STORAGE,
        "two big parts do not fit"
    );
    assert_eq!(
        c.delete(&format!("/api/uploads/{id}")).await.status,
        StatusCode::OK
    );
    let id = c.create("p").await;
    let wrong = c.part_with_hash(&id, "b.wav", &vec![2u8; big]).await;
    let wrong = wrong["part"].as_str().unwrap().to_owned();
    c.part_patch(&id, &wrong, 0, &vec![3u8; big]).await;
    assert_eq!(
        c.part_finish(&id, &wrong).await.status,
        StatusCode::CONFLICT
    );
    new_part(&c, &id, "c.wav", big).await;
}

/// Hands a file over through a drop slot, as a sync client on this computer does: the "client"
/// clones (or, where the temp folder cannot clone, copies) the file into the slot it was given.
async fn hand_over(c: &Ctx, id: &str, path: &str, data: &[u8], claim: Option<&str>) -> Reply {
    let r = post(
        &c.e.app,
        &format!("/api/uploads/{id}/drop"),
        &c.tok,
        &c.csrf,
        json!({"path": path, "size": data.len()}),
    )
    .await;
    assert_eq!(
        r.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&r.body)
    );
    let (slot, at) = (
        r.json()["slot"].as_str().unwrap().to_owned(),
        r.json()["at"].as_str().unwrap().to_owned(),
    );
    let src = c.e._dir.path().join("working.wav");
    std::fs::write(&src, data).unwrap();
    let at = std::path::Path::new(&at);
    assert!(
        at.starts_with(c.e.dd.tmp_dir()),
        "the server names the slot, in its own tmp/"
    );
    if crate::platform::clone::clone_file(&src, at).unwrap()
        == crate::platform::clone::Cloned::Unsupported
    {
        std::fs::copy(&src, at).unwrap();
    }
    let hash = crate::model::Hash::of(data).to_hex();
    post(
        &c.e.app,
        &format!("/api/uploads/{id}/drop/{slot}"),
        &c.tok,
        &c.csrf,
        json!({"file_hash": claim.unwrap_or(&hash), "size": data.len()}),
    )
    .await
}

#[tokio::test]
async fn a_client_on_this_computer_hands_a_big_file_over_as_a_clone() {
    let c = ctx(album).await;
    let id = c.create("album").await;
    let take = pseudo_random(6 * 1024 * 1024 + 3, 7);
    let r = hand_over(&c, &id, "takes/take 1.wav", &take, None).await;
    assert_eq!(
        r.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&r.body)
    );
    assert_eq!(
        r.json()["file_hash"],
        crate::model::Hash::of(&take).to_hex()
    );
    if cfg!(target_os = "macos") {
        assert_eq!(r.json()["shared"], true, "APFS shares space");
    }
    assert_eq!(
        c.commit(&id, "handed over", "merge").await.status,
        StatusCode::OK
    );
    assert!(c
        .tree_paths("album")
        .await
        .contains(&"takes/take 1.wav".to_owned()));
    assert_eq!(c.download("album", "takes/take 1.wav").await, take);
    let leftovers: Vec<_> = std::fs::read_dir(c.e.dd.tmp_dir())
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().starts_with("drop-"))
        .collect();
    assert!(leftovers.is_empty(), "a used slot is removed");
}

#[tokio::test]
async fn a_handover_whose_file_changed_is_refused_and_nothing_is_staged() {
    let c = ctx(album).await;
    let id = c.create("album").await;
    let take = pseudo_random(5 * 1024 * 1024, 8);
    let other = crate::model::Hash::of(b"what the client hashed before the edit").to_hex();
    let r = hand_over(&c, &id, "take.wav", &take, Some(&other)).await;
    assert_eq!(r.status, StatusCode::CONFLICT);
    assert_eq!(c.summary(&id, "merge").await["added"].as_u64(), Some(0));
}

#[tokio::test]
async fn only_a_request_from_this_computer_gets_a_slot_and_only_for_big_files() {
    let c = ctx(album).await;
    let id = c.create("album").await;
    let url = format!("/api/uploads/{id}/drop");
    let ask = |from: Option<std::net::SocketAddr>, size: usize| {
        send(
            &c.e.app,
            Method::POST,
            &url,
            Req {
                cookie: Some(&c.tok),
                csrf: Some(&c.csrf),
                json: Some(json!({"path": "take.wav", "size": size})),
                from,
                ..Default::default()
            },
        )
    };
    let lan = Some(std::net::SocketAddr::from(([192, 168, 1, 5], 50000)));
    assert_eq!(ask(lan, 8 << 20).await.status, StatusCode::FORBIDDEN);
    assert_eq!(ask(None, 1000).await.status, StatusCode::BAD_REQUEST);
    // Behind a proxy on this computer (a tunnel): not this computer's own request.
    let proxied = send(
        &c.e.app,
        Method::POST,
        &format!("/api/uploads/{id}/drop"),
        Req {
            cookie: Some(&c.tok),
            csrf: Some(&c.csrf),
            json: Some(json!({"path": "take.wav", "size": 8 << 20})),
            extra: vec![("x-forwarded-for", "203.0.113.9".to_owned())],
            ..Default::default()
        },
    )
    .await;
    assert_eq!(proxied.status, StatusCode::FORBIDDEN);
}

#[cfg(unix)]
#[tokio::test]
async fn a_symlink_in_the_slot_is_never_followed() {
    let c = ctx(album).await;
    let id = c.create("album").await;
    let r = post(
        &c.e.app,
        &format!("/api/uploads/{id}/drop"),
        &c.tok,
        &c.csrf,
        json!({"path": "take.wav", "size": 8 << 20}),
    )
    .await;
    let (slot, at) = (
        r.json()["slot"].as_str().unwrap().to_owned(),
        r.json()["at"].as_str().unwrap().to_owned(),
    );
    let secret = c.e._dir.path().join("secret");
    std::fs::write(&secret, vec![1u8; 8 << 20]).unwrap();
    std::os::unix::fs::symlink(&secret, &at).unwrap();
    let r = post(
        &c.e.app,
        &format!("/api/uploads/{id}/drop/{slot}"),
        &c.tok,
        &c.csrf,
        json!({"file_hash": crate::model::Hash::of(&vec![1u8; 8 << 20]).to_hex(), "size": 8 << 20}),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert!(secret.exists());
}

#[tokio::test]
async fn a_stored_clone_is_lent_only_to_this_computer_and_goes_when_done() {
    let c = ctx(album).await;
    let id = c.create("album").await;
    let take = pseudo_random(6 * 1024 * 1024 + 1, 21);
    let r = hand_over(&c, &id, "take.wav", &take, None).await;
    assert_eq!(r.status, StatusCode::OK);
    let shared = r.json()["shared"] == true;
    assert_eq!(c.commit(&id, "v", "merge").await.status, StatusCode::OK);

    let lend = |from: Option<std::net::SocketAddr>, path: &'static str| {
        send(
            &c.e.app,
            Method::POST,
            "/api/projects/album/clone-out",
            Req {
                cookie: Some(&c.tok),
                csrf: Some(&c.csrf),
                json: Some(json!({ "path": path })),
                from,
                ..Default::default()
            },
        )
    };
    let lan = Some(std::net::SocketAddr::from(([192, 168, 1, 5], 50000)));
    assert_eq!(lend(lan, "take.wav").await.status, StatusCode::FORBIDDEN);
    assert_eq!(
        lend(None, "no-such.wav").await.status,
        StatusCode::NOT_FOUND
    );
    let r = lend(None, "take.wav").await;
    if !shared {
        // This temp folder cannot clone: nothing to lend, the client downloads.
        assert_eq!(r.status, StatusCode::NOT_FOUND);
        return;
    }
    assert_eq!(
        r.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&r.body)
    );
    let at = std::path::PathBuf::from(r.json()["at"].as_str().unwrap());
    assert!(at.starts_with(c.e.dd.tmp_dir()));
    assert_eq!(std::fs::read(&at).unwrap(), take);
    let slot = r.json()["slot"].as_str().unwrap().to_owned();
    let done = send(
        &c.e.app,
        Method::DELETE,
        &format!("/api/clone-out/{slot}"),
        Req {
            cookie: Some(&c.tok),
            csrf: Some(&c.csrf),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(done.status, StatusCode::OK);
    assert!(!at.exists(), "the lent clone is removed");
}

#[cfg(unix)]
#[tokio::test]
async fn a_part_that_cannot_be_created_hands_its_room_back() {
    use std::os::unix::fs::PermissionsExt;
    let c = ctx(|r| {
        r.create_project("p").unwrap();
    })
    .await;
    let id = c.create("p").await;
    let tmp = c.e.state.0.tmp_dir.clone();
    let before = c.e.state.0.storage.added();
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o500)).unwrap();
    let r = post(
        &c.e.app,
        &format!("/api/uploads/{id}/parts"),
        &c.tok,
        &c.csrf,
        json!({"path": "big.wav", "size": 5_000_000}),
    )
    .await;
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(
        r.status,
        StatusCode::INTERNAL_SERVER_ERROR,
        "{:?}",
        r.json()
    );
    assert_eq!(c.e.state.0.storage.added(), before);
}

#[tokio::test]
#[allow(clippy::await_holding_lock)] // deliberately: the held repo keeps the commit waiting
async fn a_commit_dropped_mid_way_that_fails_leaves_the_upload_to_retry() {
    let c = ctx(|r| {
        r.create_project("p").unwrap();
    })
    .await;
    let id = c.create("p").await;
    put_upload_file(&c.e.app, &id, "a.txt", b"alpha", &c.tok, &c.csrf).await;
    let stale = crate::model::Hash::of(b"a head the line never had").to_hex();
    let body = json!({"message": "m", "mode": "replace", "base": stale});
    {
        // Hold the repo so the commit waits in its blocking task; then drop the request.
        let held = c.e.state.0.repo.lock().unwrap();
        let uri = format!("/api/uploads/{id}/commit");
        let req = post(&c.e.app, &uri, &c.tok, &c.csrf, body.clone());
        let timed_out = tokio::time::timeout(std::time::Duration::from_millis(100), req).await;
        assert!(timed_out.is_err(), "the commit should still be waiting");
        drop(held);
    }
    // The dropped commit finds the line moved and puts the upload back, so a retry gets the same
    // 409 rather than "no such upload".
    let mut r = None;
    for _ in 0..100 {
        let reply = post(
            &c.e.app,
            &format!("/api/uploads/{id}/commit"),
            &c.tok,
            &c.csrf,
            body.clone(),
        )
        .await;
        if reply.status != StatusCode::NOT_FOUND {
            r = Some(reply);
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    let r = r.expect("the upload never came back");
    assert_eq!(r.status, StatusCode::CONFLICT, "{:?}", r.json());
}

#[tokio::test]
async fn an_upload_whose_content_left_the_store_is_refused_and_can_be_sent_again() {
    let e = env_with(|r| {
        r.create_project("album").unwrap();
    });
    let (tok, csrf) = login(&e.app).await;
    let r = post(
        &e.app,
        "/api/projects/album/uploads",
        &tok,
        &csrf,
        json!({"line": "main"}),
    )
    .await;
    let id = r.json()["id"].as_str().unwrap().to_owned();
    for (path, data) in [("keep.txt", &b"keep"[..]), ("lost.txt", b"lost")] {
        let r = put_upload_file(&e.app, &id, path, data, &tok, &csrf).await;
        assert_eq!(r.status, StatusCode::OK);
    }
    e.state.blobs().sync_barrier().unwrap();
    let blobs = Repo::open(&e.dd).unwrap();
    assert!(blobs
        .blobs()
        .delete(&crate::model::Hash::of(b"lost"))
        .unwrap());

    let commit = format!("/api/uploads/{id}/commit");
    let r = post(&e.app, &commit, &tok, &csrf, json!({"mode": "merge"})).await;
    assert_eq!(r.status, StatusCode::CONFLICT);
    let r = put_upload_file(&e.app, &id, "lost.txt", b"lost", &tok, &csrf).await;
    assert_eq!(r.status, StatusCode::OK, "the upload is still open");
    let r = post(&e.app, &commit, &tok, &csrf, json!({"mode": "merge"})).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.json()["added"], 2);
}

/// A purge that waited behind other work must still see an upload that arrived, or began saving,
/// while it waited.
#[tokio::test(flavor = "multi_thread")]
async fn a_purge_keeps_what_an_upload_staged_while_it_waited_for_the_database() {
    let e = env_with(|r| {
        commit_samples(r, "album", &[("a.wav", b"take one".to_vec())]);
        r.create_project("other").unwrap();
    });
    let (tok, csrf) = login(&e.app).await;
    let chunk = crate::model::Hash::of(b"take one");
    let r = post(
        &e.app,
        "/api/projects/other/uploads",
        &tok,
        &csrf,
        json!({"line": "main"}),
    )
    .await;
    let id = r.json()["id"].as_str().unwrap().to_owned();

    let (held, is_held) = std::sync::mpsc::channel();
    let (release, released) = std::sync::mpsc::channel::<()>();
    let st = e.state.clone();
    let busy = tokio::spawn(async move {
        st.with_repo(move |_| {
            held.send(()).unwrap();
            released.recv().unwrap();
            Ok(())
        })
        .await
        .unwrap();
    });
    tokio::task::spawn_blocking(move || is_held.recv().unwrap())
        .await
        .unwrap();
    let purge = {
        let (app, tok, csrf) = (e.app.clone(), tok.clone(), csrf.clone());
        tokio::spawn(async move {
            post(
                &app,
                "/api/projects/album/purge",
                &tok,
                &csrf,
                json!({"paths": ["a.wav"], "confirm": "album"}),
            )
            .await
        })
    };
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    let r = put_upload_file(&e.app, &id, "a.wav", b"take one", &tok, &csrf).await;
    assert_eq!(r.status, StatusCode::OK);
    // Storing it again refreshed its age; put it back, so only the upload protects it.
    crate::repo::testkit::age_object(e.dd.root(), &chunk, 7200);
    release.send(()).unwrap();
    busy.await.unwrap();
    assert_eq!(purge.await.unwrap().status, StatusCode::OK);
    assert!(Repo::open(&e.dd).unwrap().blobs().has(&chunk).unwrap());
}

/// Free room under a limit, as the upload code counts it: the largest file still accepted.
async fn set_limit(c: &Ctx, bytes: u64) {
    let (tok, csrf) = c.e.admin().await;
    let r = post(
        &c.e.app,
        "/api/storage/limit",
        &tok,
        &csrf,
        json!({ "limit_bytes": bytes }),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
}

#[tokio::test]
async fn a_body_that_does_not_say_its_size_still_meets_the_storage_limit() {
    let c = ctx(|r| {
        r.create_project("p").unwrap();
    })
    .await;
    let id = c.create("p").await;
    set_limit(&c, 100_000).await;
    // These requests carry no Content-Length.
    let r = c.put(&id, "big.wav", pseudo_random(200_000, 1)).await;
    assert_eq!(r.status, StatusCode::INSUFFICIENT_STORAGE);
    let r = c.zip(&id, pseudo_random(200_000, 2)).await;
    assert_eq!(r.status, StatusCode::INSUFFICIENT_STORAGE);
    // The refused ones gave their room back.
    let r = c.put(&id, "ok.wav", pseudo_random(60_000, 3)).await;
    assert_eq!(r.status, StatusCode::OK);
    let r = c.put(&id, "more.wav", pseudo_random(60_000, 4)).await;
    assert_eq!(r.status, StatusCode::INSUFFICIENT_STORAGE);
}

#[tokio::test]
async fn a_zip_sent_in_pieces_gives_its_own_room_back_once() {
    let c = ctx(|r| {
        r.create_project("p").unwrap();
    })
    .await;
    let id = c.create("p").await;
    set_limit(&c, 200_000).await;
    let zip = make_zip(&[("a.wav", &pseudo_random(60_000, 5))]);
    let r = post(
        &c.e.app,
        &format!("/api/uploads/{id}/parts"),
        &c.tok,
        &c.csrf,
        json!({"path": "x.zip", "size": zip.len(), "zip": true}),
    )
    .await;
    let part = r.json()["part"].as_str().unwrap().to_owned();
    c.part_patch(&id, &part, 0, &zip).await;
    let first = c.part_finish(&id, &part).await;
    assert_eq!(first.status, StatusCode::OK, "{}", first.json());
    assert_eq!(first.json()["files"], 1);
    assert_eq!(c.part_finish(&id, &part).await.json(), first.json());
    // 60 kB are staged. Handing the archive's room back twice would let 160 kB more in.
    let r = c.put(&id, "b.wav", pseudo_random(160_000, 6)).await;
    assert_eq!(r.status, StatusCode::INSUFFICIENT_STORAGE);
}

#[tokio::test]
async fn finishing_a_part_twice_gives_the_same_answer() {
    let c = ctx(|r| {
        r.create_project("p").unwrap();
    })
    .await;
    let id = c.create("p").await;
    let data = pseudo_random(5_000, 7);
    let part = new_part(&c, &id, "a.wav", data.len()).await;
    c.part_patch(&id, &part, 0, &data).await;
    let first = c.part_finish(&id, &part).await;
    assert_eq!(first.status, StatusCode::OK);
    let again = c.part_finish(&id, &part).await;
    assert_eq!(again.status, StatusCode::OK, "{}", again.json());
    assert_eq!(again.json(), first.json());
    assert_eq!(c.part_files(), 0);
    // A part that never existed is not taken for one that is done.
    let r = c.part_finish(&id, "nope").await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
}
