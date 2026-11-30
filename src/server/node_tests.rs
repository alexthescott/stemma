//! The Nodes page and Storage view: who may see and change them, and that the numbers and the
//! limit behave.

use super::access_tests::world as access_world;
use super::tests::*;
use axum::http::{Method, StatusCode};
use serde_json::json;

#[tokio::test]
async fn storage_reports_unique_and_shared_bytes_so_forks_do_not_double_count() {
    let e = env_with(|r| {
        commit_samples(r, "album", &sample_files());
        let pid = r.project_id("album").unwrap();
        r.fork_project(pid, "main", "album-remix").unwrap();
        commit_samples(r, "other", &[("a.bin", pseudo_random(2_000_000, 99))]);
    });
    let (tok, _csrf) = e.admin().await;
    let r = get(&e.app, "/api/storage?refresh=true", &tok).await;
    assert_eq!(r.status, StatusCode::OK);
    let j = r.json();
    let by_name = |n: &str| {
        j["projects"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["name"] == n)
            .unwrap_or_else(|| panic!("{n} missing from {j}"))
            .clone()
    };
    let (album, remix, other) = (by_name("album"), by_name("album-remix"), by_name("other"));
    // A fork shares everything with its origin, so neither owns any of it alone.
    assert_eq!(album["total_bytes"], remix["total_bytes"]);
    assert_eq!(album["unique_bytes"], 0);
    assert_eq!(album["shared_bytes"], album["total_bytes"]);
    assert!(album["total_bytes"].as_u64().unwrap() > 3_000_000);
    // An unrelated project owns its bytes alone.
    assert_eq!(other["shared_bytes"], 0);
    assert_eq!(other["unique_bytes"], other["total_bytes"]);
    // Whole-store figures add up: stored bytes = what projects refer to (once) + nothing stray.
    let store = &j["store"];
    let once = album["total_bytes"].as_u64().unwrap() + other["total_bytes"].as_u64().unwrap();
    assert_eq!(
        store["bytes"].as_u64().unwrap(),
        once + store["unreferenced_bytes"].as_u64().unwrap()
    );
    assert_eq!(store["unreferenced_bytes"], 0);
    assert!(store["drive_total_bytes"].as_u64().unwrap() > 0);
    // `stemma init` gave the store the default 500 GB limit.
    assert_eq!(store["limit_bytes"], 500_000_000_000u64);
}

#[tokio::test]
async fn members_see_only_their_projects_and_no_store_figures() {
    let w = access_world().await;
    let r = get(&w.e.app, "/api/storage", &w.sam.0).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.json()["projects"], json!([]), "sam has access to nothing");
    assert!(r.json().get("store").is_none());
    let r = get(&w.e.app, "/api/storage", &w.vera.0).await;
    let names: Vec<_> = r.json()["projects"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["name"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        names,
        ["shared"],
        "the other project's size is not revealed"
    );
    // Not even a refresh or the limit is theirs to touch.
    let r = post(
        &w.e.app,
        "/api/storage/limit",
        &w.olga.0,
        &w.olga.1,
        json!({"limit_bytes": 5}),
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn the_admin_can_set_and_clear_the_limit_and_it_is_kept_in_config() {
    let e = env();
    let (tok, csrf) = e.admin().await;
    let r = post(
        &e.app,
        "/api/storage/limit",
        &tok,
        &csrf,
        json!({"limit_bytes": 123_000_000_000u64}),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    let j = get(&e.app, "/api/storage", &tok).await.json();
    assert_eq!(j["store"]["limit_bytes"], 123_000_000_000u64);
    let reopened = crate::repo::DataDir::open(e.dd.root()).unwrap();
    assert_eq!(reopened.config.storage_limit_bytes, Some(123_000_000_000));
    let r = post(
        &e.app,
        "/api/storage/limit",
        &tok,
        &csrf,
        json!({"limit_bytes": null}),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    let j = get(&e.app, "/api/storage", &tok).await.json();
    assert!(j["store"]["limit_bytes"].is_null());
    let r = post(
        &e.app,
        "/api/storage/limit",
        &tok,
        &csrf,
        json!({"limit_bytes": 0}),
    )
    .await;
    assert_eq!(
        r.status,
        StatusCode::BAD_REQUEST,
        "zero would refuse everything"
    );
}

#[tokio::test]
async fn uploads_that_do_not_fit_under_the_limit_are_refused_before_anything_is_stored() {
    let e = env_with(|r| {
        commit_samples(r, "album", &[("a.txt", b"hi".to_vec())]);
    });
    let (tok, csrf) = e.admin().await;
    let r = post(
        &e.app,
        "/api/storage/limit",
        &tok,
        &csrf,
        json!({"limit_bytes": 1000}),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    let r = post(
        &e.app,
        "/api/projects/album/uploads",
        &tok,
        &csrf,
        json!({}),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    let id = r.json()["id"].as_str().unwrap().to_owned();
    let before = e.dd.objects_dir();
    let count = |p: &std::path::Path| walk(p);
    let n0 = count(&before);
    let data = vec![3u8; 50_000];
    let put = |path: &str, data: Vec<u8>| {
        let len = data.len().to_string();
        let (app, tok, csrf, id) = (e.app.clone(), tok.clone(), csrf.clone(), id.clone());
        let path = path.to_owned();
        async move {
            send(
                &app,
                Method::PUT,
                &format!("/api/uploads/{id}/file?path={path}"),
                Req {
                    cookie: Some(&tok),
                    csrf: Some(&csrf),
                    raw: Some(data),
                    extra: vec![("content-length", len)],
                    ..Default::default()
                },
            )
            .await
        }
    };
    let r = put("big.bin", data).await;
    assert_eq!(
        r.status,
        StatusCode::INSUFFICIENT_STORAGE,
        "{:?}",
        String::from_utf8_lossy(&r.body)
    );
    assert!(r.json()["error"]
        .as_str()
        .unwrap()
        .contains("Not enough room"));
    assert_eq!(count(&before), n0, "nothing reached the store");
    // Lifting the limit lets the same file through.
    post(
        &e.app,
        "/api/storage/limit",
        &tok,
        &csrf,
        json!({"limit_bytes": null}),
    )
    .await;
    assert_eq!(
        put("big.bin", vec![3u8; 50_000]).await.status,
        StatusCode::OK
    );
}

fn walk(p: &std::path::Path) -> usize {
    std::fs::read_dir(p)
        .unwrap()
        .map(|e| {
            let p = e.unwrap().path();
            if p.is_dir() {
                walk(&p)
            } else {
                1
            }
        })
        .sum()
}

#[tokio::test]
async fn only_admins_see_nodes_and_only_in_the_browser_may_they_change_them() {
    let w = access_world().await;
    for who in [&w.olga, &w.vera, &w.sam] {
        let r = get(&w.e.app, "/api/nodes", &who.0).await;
        assert_eq!(r.status, StatusCode::FORBIDDEN);
        let r = post(&w.e.app, "/api/nodes/invite", &who.0, &who.1, json!({})).await;
        assert_eq!(r.status, StatusCode::FORBIDDEN);
        let r = post(
            &w.e.app,
            "/api/nodes/bob/grants",
            &who.0,
            &who.1,
            json!({"project": "shared", "push": true}),
        )
        .await;
        assert_eq!(r.status, StatusCode::FORBIDDEN);
        let r = post(
            &w.e.app,
            "/api/nodes/bob/jobs",
            &who.0,
            &who.1,
            json!({"action": "check"}),
        )
        .await;
        assert_eq!(r.status, StatusCode::FORBIDDEN);
    }
    let r = get(&w.e.app, "/api/nodes", &w.admin.0).await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.json()["node"]["fingerprint"].as_str().unwrap().len() == 19);
}

#[tokio::test]
async fn directions_are_set_per_project_and_per_peer() {
    let e = env_with(|r| {
        r.create_project("album").unwrap();
        r.create_project("demo").unwrap();
        r.add_peer("bob", &"ab".repeat(32), Some("http://100.64.0.2:8080"))
            .unwrap();
    });
    let (tok, csrf) = e.admin().await;
    let list = || async { get(&e.app, "/api/nodes", &tok).await.json() };
    let names = |v: &serde_json::Value| -> Vec<String> {
        v.as_array()
            .unwrap()
            .iter()
            .map(|p| p["name"].as_str().unwrap().to_owned())
            .collect()
    };
    let j = list().await;
    assert_eq!(
        names(&j["peers"][0]["may_read"]),
        Vec::<String>::new(),
        "nothing shared by default"
    );
    assert_eq!(
        names(
            &j["projects"]
                .as_array()
                .unwrap()
                .iter()
                .map(|n| json!({"name": n}))
                .collect::<Vec<_>>()
                .into()
        ),
        ["album", "demo"]
    );

    // Between two people's nodes cloning starts off: reading is refused until the admin allows it.
    let r = post(
        &e.app,
        "/api/nodes/bob/grants",
        &tok,
        &csrf,
        json!({"project": "album", "read": true}),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{:?}", r.json());
    assert!(r.json()["error"]
        .as_str()
        .unwrap()
        .contains("cloning is off"));
    let r = post(
        &e.app,
        "/api/nodes/bob/cloning",
        &tok,
        &csrf,
        json!({"allowed": true}),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    // Fetch-from-me for album, push-into-me for demo: two different directions.
    let r = post(
        &e.app,
        "/api/nodes/bob/grants",
        &tok,
        &csrf,
        json!({"project": "album", "read": true}),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    let r = post(
        &e.app,
        "/api/nodes/bob/grants",
        &tok,
        &csrf,
        json!({"project": "demo", "push": true}),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    let j = list().await;
    assert_eq!(names(&j["peers"][0]["may_read"]), ["album"]);
    assert_eq!(names(&j["peers"][0]["may_push"]), ["demo"]);
    // Taking one away leaves the other.
    post(
        &e.app,
        "/api/nodes/bob/grants",
        &tok,
        &csrf,
        json!({"project": "album", "read": false}),
    )
    .await;
    let j = list().await;
    assert_eq!(names(&j["peers"][0]["may_read"]), Vec::<String>::new());
    assert_eq!(names(&j["peers"][0]["may_push"]), ["demo"]);
    // Unknown peer / project are clear errors, not silent no-ops.
    let r = post(
        &e.app,
        "/api/nodes/nobody/grants",
        &tok,
        &csrf,
        json!({"project": "demo", "push": true}),
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    let r = post(
        &e.app,
        "/api/nodes/bob/grants",
        &tok,
        &csrf,
        json!({"project": "nope", "push": true}),
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn invites_unpairing_and_job_argument_checks() {
    let e = env_with(|r| {
        r.create_project("album").unwrap();
        r.add_peer("bob", &"cd".repeat(32), Some("http://100.64.0.2:8080"))
            .unwrap();
    });
    let (tok, csrf) = e.admin().await;
    let r = post(&e.app, "/api/nodes/invite", &tok, &csrf, json!({})).await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.json()["code"].as_str().unwrap().len() >= 8);
    // Jobs refuse anything that could be read as a command-line option, and unknown actions.
    for body in [
        json!({"action": "fetch", "project": "--help"}),
        json!({"action": "push", "project": "album", "lines": ["--evil"]}),
        json!({"action": "push"}),
        json!({"action": "rm -rf"}),
    ] {
        let r = post(&e.app, "/api/nodes/bob/jobs", &tok, &csrf, body.clone()).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{body}");
    }
    let r = post(
        &e.app,
        "/api/nodes/ghost/jobs",
        &tok,
        &csrf,
        json!({"action": "check"}),
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    assert_eq!(
        get(&e.app, "/api/nodes/jobs/nope", &tok).await.status,
        StatusCode::NOT_FOUND
    );
    // Unpairing removes the node.
    let r = send(
        &e.app,
        Method::DELETE,
        "/api/nodes/bob",
        Req {
            cookie: Some(&tok),
            csrf: Some(&csrf),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(
        get(&e.app, "/api/nodes", &tok).await.json()["peers"],
        json!([])
    );
}

#[tokio::test]
async fn a_node_without_an_address_says_so_instead_of_failing() {
    let e = env_with(|r| {
        r.add_peer("bob", &"ef".repeat(32), None).unwrap();
    });
    let (tok, _csrf) = e.admin().await;
    let r = get(&e.app, "/api/nodes/bob/remote", &tok).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.json()["reachable"], false);
    assert!(r.json()["error"].as_str().unwrap().contains("no address"));
}

#[tokio::test]
async fn a_node_that_never_answers_is_reported_unreachable_within_seconds() {
    // Accepts the connection (the OS does) and never says a word: a node that hangs.
    let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = silent.local_addr().unwrap();
    let e = env_with(move |r| {
        r.add_peer("bob", &"ef".repeat(32), Some(&format!("http://{addr}")))
            .unwrap();
    });
    let (tok, _csrf) = e.admin().await;
    let began = std::time::Instant::now();
    let limit = crate::net::http::CHECK_TIMEOUT + std::time::Duration::from_secs(4);
    let r = tokio::time::timeout(limit, get(&e.app, "/api/nodes/bob/remote", &tok)).await;
    drop(silent); // ends the connection, so a check still waiting finishes too
    let r = r.unwrap_or_else(|_| panic!("the check was still waiting after {limit:?}"));
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.json()["reachable"], false);
    assert!(began.elapsed() < limit);
}

#[tokio::test]
async fn a_nodes_address_can_be_changed_cleared_and_must_be_valid() {
    let e = env_with(|r| {
        r.add_peer("bob", &"ab".repeat(32), Some("http://100.64.0.2:8080"))
            .unwrap();
    });
    let (tok, csrf) = e.admin().await;
    let url_of = |j: &serde_json::Value| j["peer"]["url"].clone();
    let r = post(
        &e.app,
        "/api/nodes/bob/address",
        &tok,
        &csrf,
        json!({"url": "http://100.64.0.9:8080"}),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(url_of(&r.json()), "http://100.64.0.9:8080");
    for bad in ["not a url", "ftp://x", "http://x/with/path"] {
        let r = post(
            &e.app,
            "/api/nodes/bob/address",
            &tok,
            &csrf,
            json!({"url": bad}),
        )
        .await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{bad}");
    }
    // The bad ones changed nothing; an empty address clears it.
    let j = get(&e.app, "/api/nodes", &tok).await.json();
    assert_eq!(j["peers"][0]["url"], "http://100.64.0.9:8080");
    let r = post(
        &e.app,
        "/api/nodes/bob/address",
        &tok,
        &csrf,
        json!({"url": ""}),
    )
    .await;
    assert!(url_of(&r.json()).is_null());
    let r = post(
        &e.app,
        "/api/nodes/nobody/address",
        &tok,
        &csrf,
        json!({"url": "http://x:1"}),
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
}

/// A zip is charged for what it unpacks to, not for its compressed size: a few hundred bytes of
/// deflate can stand for far more than the limit allows.
#[tokio::test]
async fn a_zip_that_expands_past_the_limit_is_refused_before_anything_is_stored() {
    use std::io::Write;
    use zip::write::SimpleFileOptions;
    let e = env_with(|r| {
        commit_samples(r, "album", &[("a.txt", b"hi".to_vec())]);
    });
    let (tok, csrf) = e.admin().await;
    let limit = |v: serde_json::Value| {
        let (app, tok, csrf) = (e.app.clone(), tok.clone(), csrf.clone());
        async move {
            post(
                &app,
                "/api/storage/limit",
                &tok,
                &csrf,
                json!({ "limit_bytes": v }),
            )
            .await
        }
    };
    assert_eq!(limit(json!(1000)).await.status, StatusCode::OK);
    let r = post(
        &e.app,
        "/api/projects/album/uploads",
        &tok,
        &csrf,
        json!({}),
    )
    .await;
    let id = r.json()["id"].as_str().unwrap().to_owned();

    let mut zw = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    zw.start_file(
        "bomb.bin",
        SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated),
    )
    .unwrap();
    zw.write_all(&vec![7u8; 200_000]).unwrap();
    let bytes = zw.finish().unwrap().into_inner();
    assert!(bytes.len() < 500, "the zip itself is tiny: {}", bytes.len());

    let n0 = walk(&e.dd.objects_dir());
    let zip = |data: Vec<u8>| {
        let (app, tok, csrf, id) = (e.app.clone(), tok.clone(), csrf.clone(), id.clone());
        async move {
            send(
                &app,
                Method::POST,
                &format!("/api/uploads/{id}/zip"),
                Req {
                    cookie: Some(&tok),
                    csrf: Some(&csrf),
                    raw: Some(data),
                    ..Default::default()
                },
            )
            .await
        }
    };
    let r = zip(bytes.clone()).await;
    assert_eq!(
        r.status,
        StatusCode::INSUFFICIENT_STORAGE,
        "{:?}",
        String::from_utf8_lossy(&r.body)
    );
    assert_eq!(walk(&e.dd.objects_dir()), n0, "nothing reached the store");
    // With the limit lifted the same zip is accepted.
    assert_eq!(limit(json!(null)).await.status, StatusCode::OK);
    assert_eq!(zip(bytes).await.status, StatusCode::OK);
}

#[tokio::test]
async fn the_update_check_is_for_signed_in_admins_only() {
    let e = env();
    let r = send(&e.app, Method::POST, "/api/update-check", Req::default()).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn the_projects_page_can_ask_which_projects_are_arriving() {
    use crate::peer::arriving::{ArrivalFile, Arriving, Current};
    let w = access_world().await;
    let admin = &w.admin;
    // Nothing is arriving when nothing is running.
    let r = get(&w.e.app, "/api/arriving", &admin.0).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.json()["arriving"], json!([]));

    // A running fetch with a progress file shows its new projects: one receiving, one waiting.
    let id = super::nodes::register_test_job(&w.e.state, "bob", "fetch");
    let dir = w.e.dd.root().join("tmp");
    std::fs::create_dir_all(&dir).unwrap();
    ArrivalFile::at(dir.join(format!("job-{id}.progress"))).write(
        &Arriving {
            current: Some(Current {
                name: "Song".into(),
                done: 1_000,
                total: 4_000,
            }),
            waiting: vec!["Album".into()],
        },
        true,
    );
    let rows = get(&w.e.app, "/api/arriving", &admin.0).await.json()["arriving"].clone();
    assert_eq!(rows[0]["name"], "Song");
    assert_eq!(
        (rows[0]["done"].as_u64(), rows[0]["total"].as_u64()),
        (Some(1_000), Some(4_000))
    );
    assert_eq!(rows[0]["peer"], "bob");
    assert_eq!(
        (rows[1]["name"].clone(), rows[1]["state"].clone()),
        (json!("Album"), json!("waiting"))
    );

    // Only the admin's fetch, only while it runs, and a check is not an arrival.
    assert_eq!(
        get(&w.e.app, "/api/arriving", &w.olga.0).await.status,
        StatusCode::FORBIDDEN
    );
    super::nodes::finish_test_job(&w.e.state, &id);
    assert_eq!(
        get(&w.e.app, "/api/arriving", &admin.0).await.json()["arriving"],
        json!([])
    );
}

#[tokio::test]
async fn only_a_project_admin_can_dismiss_a_removal_and_only_for_its_own_project() {
    use crate::repo::RemovalEvent;
    let w = access_world().await;
    let (shared, secret) =
        w.e.state
            .with_repo(|r| {
                let (s, x) = (r.project_id("shared")?, r.project_id("secret")?);
                r.record_removal(
                    "peerkey",
                    s,
                    RemovalEvent::LineDeleted {
                        line: "old",
                        old_head: "aa",
                    },
                )?;
                r.record_removal(
                    "peerkey",
                    x,
                    RemovalEvent::LineDeleted {
                        line: "old",
                        old_head: "bb",
                    },
                )?;
                let first = |r: &mut crate::repo::Repo, p| {
                    Ok::<i64, crate::repo::RepoError>(r.removals(p, false)?[0].id)
                };
                Ok((first(r, s)?, first(r, x)?))
            })
            .await
            .unwrap();
    let url = |p: &str, id: i64| format!("/api/projects/{p}/removals/{id}/dismiss");
    let dismiss = |who: &(String, String), p: &str, id: i64| {
        let (app, uri, who) = (w.e.app.clone(), url(p, id), who.clone());
        async move { post(&app, &uri, &who.0, &who.1, json!({})).await.status }
    };
    // An editor and a viewer cannot; neither can a project's owner reach another project's.
    assert_eq!(
        dismiss(&w.eddie, "shared", shared).await,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        dismiss(&w.vera, "shared", shared).await,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        dismiss(&w.olga, "shared", secret).await,
        StatusCode::NOT_FOUND
    );
    // The owner can; it stays on record and no longer shows.
    assert_eq!(dismiss(&w.olga, "shared", shared).await, StatusCode::OK);
    let (open, all) =
        w.e.state
            .with_repo(|r| {
                let s = r.project_id("shared")?;
                Ok((r.removals(s, false)?.len(), r.removals(s, true)?.len()))
            })
            .await
            .unwrap();
    assert_eq!((open, all), (0, 1));
}
