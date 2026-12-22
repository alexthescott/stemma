use super::tests::*;
use crate::preview::convert::{supports, Target};
use crate::preview::ffmpeg::MediaTools;
use crate::repo::{Access, Role};
use axum::http::StatusCode;
use axum::Router;
use serde_json::{json, Value};
use std::time::Duration;

/// One second of a 24-bit, 48 kHz stereo sine as a wav.
fn tone_wav() -> Vec<u8> {
    let (rate, channels, bytes) = (48_000u32, 2u16, 3u16);
    let frames = rate;
    let data_len = frames * u32::from(channels) * u32::from(bytes);
    let mut out = Vec::new();
    out.extend(b"RIFF");
    out.extend((36 + data_len).to_le_bytes());
    out.extend(b"WAVEfmt ");
    out.extend(16u32.to_le_bytes());
    out.extend(1u16.to_le_bytes());
    out.extend(channels.to_le_bytes());
    out.extend(rate.to_le_bytes());
    out.extend((rate * u32::from(channels * bytes)).to_le_bytes());
    out.extend((channels * bytes).to_le_bytes());
    out.extend((bytes * 8).to_le_bytes());
    out.extend(b"data");
    out.extend(data_len.to_le_bytes());
    for i in 0..frames {
        let v = (f64::from(i) * 440.0 * std::f64::consts::TAU / f64::from(rate)).sin();
        #[allow(clippy::cast_possible_truncation)]
        let s = (v * 4_000_000.0) as i32;
        for _ in 0..channels {
            out.extend(&s.to_le_bytes()[..3]);
        }
    }
    out
}

struct Cast {
    e: Env,
    owner: (String, String),
    viewer: (String, String),
    stranger: (String, String),
}

async fn cast() -> Cast {
    let hash = crate::server::auth::hash_password("pw-long-enough-1").unwrap();
    let e = env_with(move |r| {
        commit_samples(
            r,
            "band",
            &[
                ("take.wav", tone_wav()),
                ("broken.mov", b"not a movie at all".to_vec()),
                ("notes.txt", b"hi".to_vec()),
            ],
        );
        for (name, access) in [
            ("olga", Some(Access::Owner)),
            ("vera", Some(Access::Viewer)),
            ("sam", None),
        ] {
            r.create_user_with_role(name, &hash, Role::Member).unwrap();
            if let Some(a) = access {
                let pid = r.project_id("band").unwrap();
                r.set_member(pid, name, a).unwrap();
            }
        }
    });
    let owner = login_as(&e.app, "olga", "pw-long-enough-1").await;
    let viewer = login_as(&e.app, "vera", "pw-long-enough-1").await;
    let stranger = login_as(&e.app, "sam", "pw-long-enough-1").await;
    Cast {
        e,
        owner,
        viewer,
        stranger,
    }
}

async fn start(app: &Router, who: &(String, String), path: &str, format: &str) -> Reply {
    post(
        app,
        "/api/projects/band/convert",
        &who.0,
        &who.1,
        json!({"path": path, "format": format}),
    )
    .await
}

async fn finished(app: &Router, who: &(String, String), id: &str) -> Value {
    for _ in 0..300 {
        let s = get(app, &format!("/api/conversions/{id}"), &who.0)
            .await
            .json();
        if s["state"] == "done" || s["state"] == "failed" {
            return s;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("conversion {id} never finished");
}

/// Converting needs ffmpeg with the mp3 encoder; without one these tests have nothing to check.
fn can_make_mp3() -> bool {
    MediaTools::detect()
        .ffmpeg
        .is_some_and(|bin| supports(&bin, Target::Mp3))
}

async fn head_of(app: &Router, who: &(String, String)) -> String {
    get(app, "/api/projects/band/tree?ref=main", &who.0)
        .await
        .json()["snapshot"]
        .as_str()
        .unwrap()
        .to_owned()
}

#[tokio::test]
async fn what_cannot_be_converted_is_refused_before_anything_runs() {
    let c = cast().await;
    let app = &c.e.app;
    for (path, format, status) in [
        ("notes.txt", "mp3", StatusCode::BAD_REQUEST),
        ("take.wav", "wav", StatusCode::BAD_REQUEST),
        ("take.wav", "flac", StatusCode::BAD_REQUEST),
        ("missing.wav", "mp3", StatusCode::NOT_FOUND),
    ] {
        assert_eq!(
            start(app, &c.owner, path, format).await.status,
            status,
            "{path} to {format}"
        );
    }
    // Someone outside the project learns nothing, not even that the file exists.
    let r = start(app, &c.stranger, "take.wav", "mp3").await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_file_is_converted_downloaded_and_saved_into_the_project() {
    if !can_make_mp3() {
        return;
    }
    let c = cast().await;
    let app = &c.e.app;
    let r = start(app, &c.owner, "take.wav", "mp3").await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{:?}", r.json());
    let id = r.json()["id"].as_str().unwrap().to_owned();
    assert_eq!(r.json()["name"], "take.mp3");

    let s = finished(app, &c.owner, &id).await;
    assert_eq!(s["state"], "done", "{s}");
    assert_eq!(s["progress"], 1.0);
    let size = s["size"].as_u64().unwrap();

    let file = get(app, &format!("/api/conversions/{id}/file"), &c.owner.0).await;
    assert_eq!(file.status, StatusCode::OK);
    assert_eq!(file.header("content-type"), "audio/mpeg");
    assert!(file.header("content-disposition").contains("attachment"));
    assert!(file.header("content-disposition").contains("take.mp3"));
    assert_eq!(file.body.len() as u64, size);
    assert!(file.body.starts_with(b"ID3"), "an mp3 with its tags first");

    // Someone else can't see or fetch it, even knowing the id.
    for uri in [
        format!("/api/conversions/{id}"),
        format!("/api/conversions/{id}/file"),
    ] {
        assert_eq!(
            get(app, &uri, &c.viewer.0).await.status,
            StatusCode::NOT_FOUND
        );
    }

    let base = head_of(app, &c.owner).await;
    let saved = post(
        app,
        "/api/projects/band/edit",
        &c.owner.0,
        &c.owner.1,
        json!({"line": "main", "base": base,
               "ops": [{"op": "converted", "path": "mixes/take.mp3", "id": id}]}),
    )
    .await;
    assert_eq!(saved.status, StatusCode::OK, "{:?}", saved.json());
    let stored = get(
        app,
        "/api/projects/band/file?path=mixes/take.mp3&ref=main",
        &c.owner.0,
    )
    .await;
    assert_eq!(stored.body, file.body);
}

#[tokio::test]
async fn a_viewer_may_convert_to_download_but_not_save() {
    if !can_make_mp3() {
        return;
    }
    let c = cast().await;
    let app = &c.e.app;
    let r = start(app, &c.viewer, "take.wav", "mp3").await;
    assert_eq!(r.status, StatusCode::ACCEPTED);
    let id = r.json()["id"].as_str().unwrap().to_owned();
    assert_eq!(finished(app, &c.viewer, &id).await["state"], "done");
    let got = get(app, &format!("/api/conversions/{id}/file"), &c.viewer.0).await;
    assert_eq!(got.status, StatusCode::OK);

    let base = head_of(app, &c.viewer).await;
    let saved = post(
        app,
        "/api/projects/band/edit",
        &c.viewer.0,
        &c.viewer.1,
        json!({"line": "main", "base": base,
               "ops": [{"op": "converted", "path": "take.mp3", "id": id}]}),
    )
    .await;
    assert_eq!(saved.status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn a_save_naming_someone_elses_or_an_unknown_conversion_saves_nothing() {
    if !can_make_mp3() {
        return;
    }
    let c = cast().await;
    let app = &c.e.app;
    // The viewer's conversion can't be saved by the owner: ids are per person.
    let id = start(app, &c.viewer, "take.wav", "mp3").await.json()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    finished(app, &c.viewer, &id).await;
    let base = head_of(app, &c.owner).await;
    for bad in [id.as_str(), "0123456789abcdef01234567"] {
        let saved = post(
            app,
            "/api/projects/band/edit",
            &c.owner.0,
            &c.owner.1,
            json!({"line": "main", "base": base,
                   "ops": [{"op": "converted", "path": "take.mp3", "id": bad}]}),
        )
        .await;
        assert_eq!(saved.status, StatusCode::GONE, "{bad}");
    }
    assert_eq!(head_of(app, &c.owner).await, base);
}

#[tokio::test]
async fn a_file_ffmpeg_cannot_read_fails_with_a_plain_message() {
    if !can_make_mp3() {
        return;
    }
    let c = cast().await;
    let app = &c.e.app;
    let id = start(app, &c.owner, "broken.mov", "mp3").await.json()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let s = finished(app, &c.owner, &id).await;
    assert_eq!(s["state"], "failed");
    let msg = s["error"].as_str().unwrap();
    assert!(
        !msg.contains("cv-") && !msg.contains('/'),
        "no paths: {msg}"
    );
    // Nothing is left behind in tmp/.
    let left: Vec<_> = std::fs::read_dir(c.e.dd.tmp_dir())
        .unwrap()
        .flatten()
        .filter(|f| f.file_name().to_string_lossy().starts_with("cv-"))
        .collect();
    assert!(left.is_empty(), "{left:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_conversion_counts_toward_the_storage_limit() {
    if !can_make_mp3() {
        return;
    }
    let c = cast().await;
    let (tok, csrf) = c.e.admin().await;
    let r = post(
        &c.e.app,
        "/api/storage/limit",
        &tok,
        &csrf,
        json!({"limit_bytes": 10}),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    let r = start(&c.e.app, &c.owner, "take.wav", "mp3").await;
    assert_eq!(r.status, StatusCode::ACCEPTED);
    let s = finished(&c.e.app, &c.owner, r.json()["id"].as_str().unwrap()).await;
    assert_eq!(s["state"], "failed");
    assert!(s["error"].as_str().unwrap().contains("limit"), "{s}");
}
