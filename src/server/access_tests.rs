//! Role x endpoint matrix for per-project access, plus the ways people try to get around it.

use super::tests::*;
use super::{auth, router, session, AppState, ServeOptions};
use crate::repo::{Access, Role};
use axum::http::{Method, StatusCode};
use axum::Router;
use serde_json::{json, Value};

const PW: &str = "access-test-password";

pub(super) struct World {
    pub(super) e: Env,
    pub(super) admin: (String, String),
    pub(super) olga: (String, String),  // owner of "shared"
    pub(super) eddie: (String, String), // editor of "shared"
    pub(super) vera: (String, String),  // viewer of "shared"
    pub(super) sam: (String, String),   // member with no access to anything
    pub(super) secret_snapshot: String, // a snapshot id that only exists in "secret"
}

async fn login_as(app: &Router, name: &str) -> (String, String) {
    let r = send(
        app,
        Method::POST,
        "/api/login",
        Req {
            json: Some(json!({"name": name, "password": PW})),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "login {name}");
    let tok = r
        .header("set-cookie")
        .strip_prefix("stemma_session=")
        .and_then(|s| s.split(';').next())
        .unwrap()
        .to_owned();
    (tok, r.json()["csrf"].as_str().unwrap().to_owned())
}

pub(super) async fn world() -> World {
    let hash = auth::hash_password(PW).unwrap();
    let e = env_with(|r| {
        commit_samples(r, "shared", &sample_files());
        commit_samples(r, "secret", &[("plans.txt", b"the secret plan".to_vec())]);
        for (name, access) in [
            ("olga", Some(Access::Owner)),
            ("eddie", Some(Access::Editor)),
            ("vera", Some(Access::Viewer)),
            ("sam", None),
        ] {
            r.create_user_with_role(name, &hash, Role::Member).unwrap();
            if let Some(a) = access {
                let pid = r.project_id("shared").unwrap();
                r.set_member(pid, name, a).unwrap();
            }
        }
    });
    let admin = e.admin().await;
    let secret_snapshot = get(&e.app, "/api/projects/secret/log", &admin.0)
        .await
        .json()["snapshots"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let (olga, eddie, vera, sam) = (
        login_as(&e.app, "olga").await,
        login_as(&e.app, "eddie").await,
        login_as(&e.app, "vera").await,
        login_as(&e.app, "sam").await,
    );
    World {
        e,
        admin,
        olga,
        eddie,
        vera,
        sam,
        secret_snapshot,
    }
}

pub(super) fn who<'a>(w: &'a World, name: &str) -> &'a (String, String) {
    match name {
        "admin" => &w.admin,
        "olga" => &w.olga,
        "eddie" => &w.eddie,
        "vera" => &w.vera,
        "sam" => &w.sam,
        _ => unreachable!(),
    }
}

pub(super) async fn status(
    w: &World,
    name: &str,
    method: Method,
    uri: &str,
    body: Option<Value>,
) -> StatusCode {
    let (tok, csrf) = who(w, name);
    send(
        &w.e.app,
        method.clone(),
        uri,
        Req {
            cookie: Some(tok),
            csrf: (method != Method::GET).then_some(csrf.as_str()),
            json: body,
            ..Default::default()
        },
    )
    .await
    .status
}

/// GET as `name`, returning the JSON body.
async fn status_json(w: &World, name: &str, uri: &str) -> Value {
    let (tok, _) = who(w, name);
    send(
        &w.e.app,
        Method::GET,
        uri,
        Req {
            cookie: Some(tok),
            ..Default::default()
        },
    )
    .await
    .json()
}

const OK: StatusCode = StatusCode::OK;
const NO: StatusCode = StatusCode::NOT_FOUND; // hidden: you can't even tell it exists
const DENIED: StatusCode = StatusCode::FORBIDDEN;

#[tokio::test]
async fn read_endpoints_need_viewer() {
    let w = world().await;
    let reads = [
        "/api/projects/shared",
        "/api/projects/shared/log",
        "/api/projects/shared/tree",
        "/api/projects/shared/file?path=notes.txt",
        "/api/projects/shared/zip",
        "/api/projects/shared/preview?path=notes.txt&kind=thumb256",
    ];
    for uri in reads {
        for (who, expect) in [
            ("admin", OK),
            ("olga", OK),
            ("eddie", OK),
            ("vera", OK),
            ("sam", NO),
        ] {
            let got = status(&w, who, Method::GET, uri, None).await;
            // notes.txt can't be thumbnailed: for people who may look, "unsupported" (404) is the right answer.
            let expect = if uri.contains("preview") && expect == OK {
                NO
            } else {
                expect
            };
            assert_eq!(got, expect, "{who} GET {uri}");
        }
    }
}

#[tokio::test]
async fn nobody_but_admins_sees_the_secret_project() {
    let w = world().await;
    for uri in [
        "/api/projects/secret",
        "/api/projects/secret/log",
        "/api/projects/secret/tree",
        "/api/projects/secret/file?path=plans.txt",
        "/api/projects/secret/zip",
        "/api/projects/secret/members",
    ] {
        for who in ["olga", "eddie", "vera", "sam"] {
            assert_eq!(
                status(&w, who, Method::GET, uri, None).await,
                NO,
                "{who} GET {uri}"
            );
        }
        assert_eq!(
            status(&w, "admin", Method::GET, uri, None).await,
            OK,
            "admin GET {uri}"
        );
    }
    for who in ["olga", "eddie", "vera", "sam"] {
        let uploads = status(
            &w,
            who,
            Method::POST,
            "/api/projects/secret/uploads",
            Some(json!({})),
        )
        .await;
        assert_eq!(uploads, NO, "{who} upload to secret");
        let fork = status(
            &w,
            who,
            Method::POST,
            "/api/projects/secret/fork-project",
            Some(json!({"from": "main", "name": format!("steal-{who}")})),
        )
        .await;
        assert_eq!(fork, NO, "{who} fork secret");
    }
}

#[tokio::test]
async fn project_list_only_shows_what_you_can_see() {
    let w = world().await;
    let names = |v: Value| -> Vec<(String, String)> {
        v["projects"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| {
                (
                    p["name"].as_str().unwrap().to_owned(),
                    p["access"].as_str().unwrap().to_owned(),
                )
            })
            .collect()
    };
    let list = |name: &'static str| {
        let w = &w;
        async move { names(get(&w.e.app, "/api/projects", &who(w, name).0).await.json()) }
    };
    assert_eq!(
        list("admin").await,
        [
            ("secret".into(), "owner".into()),
            ("shared".into(), "owner".into())
        ]
    );
    assert_eq!(list("olga").await, [("shared".into(), "owner".into())]);
    assert_eq!(list("eddie").await, [("shared".into(), "editor".into())]);
    assert_eq!(list("vera").await, [("shared".into(), "viewer".into())]);
    assert!(list("sam").await.is_empty());
}

#[tokio::test]
async fn write_endpoints_match_the_role() {
    let w = world().await;
    // (user, upload session, fork-line, fork-project)
    let cases = [
        ("admin", OK, OK, OK),
        ("olga", OK, OK, OK),
        ("eddie", OK, OK, OK),
        ("vera", DENIED, DENIED, OK), // viewers may look and fork into a project of their own
        ("sam", NO, NO, NO),
    ];
    for (who, upload, fork_line, fork_project) in cases {
        assert_eq!(
            status(
                &w,
                who,
                Method::POST,
                "/api/projects/shared/uploads",
                Some(json!({}))
            )
            .await,
            upload,
            "{who} upload"
        );
        let line = status(
            &w,
            who,
            Method::POST,
            "/api/projects/shared/fork-line",
            Some(json!({"from": "main", "line": format!("line-{who}")})),
        )
        .await;
        assert_eq!(line, fork_line, "{who} fork-line");
        let proj = status(
            &w,
            who,
            Method::POST,
            "/api/projects/shared/fork-project",
            Some(json!({"from": "main", "name": format!("fork-{who}")})),
        )
        .await;
        assert_eq!(proj, fork_project, "{who} fork-project");
    }
}

#[tokio::test]
async fn sharing_endpoints_are_owner_only() {
    let w = world().await;
    for (who, expect) in [
        ("admin", OK),
        ("olga", OK),
        ("eddie", DENIED),
        ("vera", DENIED),
        ("sam", NO),
    ] {
        assert_eq!(
            status(&w, who, Method::GET, "/api/projects/shared/members", None).await,
            expect,
            "{who} list members"
        );
        let set = status(
            &w,
            who,
            Method::POST,
            "/api/projects/shared/members",
            Some(json!({"user": "vera", "access": "viewer"})),
        )
        .await;
        assert_eq!(set, expect, "{who} set member");
    }
    for who in ["eddie", "vera", "sam"] {
        let del = status(
            &w,
            who,
            Method::DELETE,
            "/api/projects/shared/members/vera",
            None,
        )
        .await;
        assert_ne!(del, OK, "{who} must not be able to unshare");
    }
    // Everyone logged in can read the list of names (to pick who to share with).
    assert_eq!(
        get(&w.e.app, "/api/people", &w.sam.0).await.json()["people"]
            .as_array()
            .unwrap()
            .len(),
        5
    );
}

#[tokio::test]
async fn a_snapshot_id_from_a_hidden_project_cannot_be_used_as_a_key() {
    let w = world().await;
    let id = &w.secret_snapshot;
    for who in ["olga", "eddie", "vera"] {
        for uri in [
            format!("/api/projects/shared/tree?ref={id}"),
            format!("/api/projects/shared/tree?ref={}", &id[..12]),
            format!("/api/projects/shared/file?ref={id}&path=plans.txt"),
            format!("/api/projects/shared/zip?ref={id}"),
        ] {
            assert_eq!(
                status(&w, who, Method::GET, &uri, None).await,
                NO,
                "{who} GET {uri}"
            );
        }
        let fork = status(
            &w,
            who,
            Method::POST,
            "/api/projects/shared/fork-project",
            Some(json!({"from": id, "name": format!("leak-{who}")})),
        )
        .await;
        assert_eq!(fork, NO, "{who} fork by foreign id");
        let line = status(
            &w,
            who,
            Method::POST,
            "/api/projects/shared/fork-line",
            Some(json!({"from": id, "line": format!("leak-{who}")})),
        )
        .await;
        if who != "vera" {
            assert_eq!(line, NO, "{who} fork-line by foreign id");
        }
    }
    // Nothing was created by those attempts.
    let admin_list = get(&w.e.app, "/api/projects", &w.admin.0).await.json();
    let names: Vec<&str> = admin_list["projects"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["name"].as_str().unwrap())
        .collect();
    assert!(!names.iter().any(|n| n.starts_with("leak-")), "{names:?}");
    // A snapshot that IS in the project still resolves by id.
    let own = get(&w.e.app, "/api/projects/shared/log", &w.vera.0)
        .await
        .json()["snapshots"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        status(
            &w,
            "vera",
            Method::GET,
            &format!("/api/projects/shared/tree?ref={own}"),
            None
        )
        .await,
        OK
    );
}

#[tokio::test]
async fn forking_makes_the_forker_the_owner_and_hides_unseen_origins() {
    let w = world().await;
    // Vera (viewer) forks "shared": she now owns her fork and can share it.
    assert_eq!(
        status(
            &w,
            "vera",
            Method::POST,
            "/api/projects/shared/fork-project",
            Some(json!({"from": "main", "name": "veras-remix"}))
        )
        .await,
        OK
    );
    assert_eq!(
        status(
            &w,
            "vera",
            Method::GET,
            "/api/projects/veras-remix/members",
            None
        )
        .await,
        OK
    );
    assert_eq!(
        status(&w, "olga", Method::GET, "/api/projects/veras-remix", None).await,
        NO,
        "owners of the origin don't automatically see forks"
    );
    assert_eq!(
        status(
            &w,
            "vera",
            Method::POST,
            "/api/projects/veras-remix/uploads",
            Some(json!({}))
        )
        .await,
        OK
    );

    // An admin forks the secret project and shares the fork with vera: she must not learn the origin's name.
    assert_eq!(
        status(
            &w,
            "admin",
            Method::POST,
            "/api/projects/secret/fork-project",
            Some(json!({"from": "main", "name": "public-edition"}))
        )
        .await,
        OK
    );
    assert_eq!(
        status(
            &w,
            "admin",
            Method::POST,
            "/api/projects/public-edition/members",
            Some(json!({"user": "vera", "access": "viewer"}))
        )
        .await,
        OK
    );
    let detail = get(&w.e.app, "/api/projects/public-edition", &w.vera.0)
        .await
        .json();
    assert!(detail["forked_from"]["project"].is_null(), "{detail}");
    let list = get(&w.e.app, "/api/projects", &w.vera.0).await.json();
    let fork = list["projects"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "public-edition")
        .unwrap();
    assert!(fork["forked_from"]["project"].is_null());
    assert!(!list.to_string().contains("secret"));
}

#[tokio::test]
async fn members_can_create_their_own_projects() {
    let w = world().await;
    let r = post(
        &w.e.app,
        "/api/projects",
        &w.sam.0,
        &w.sam.1,
        json!({"name": "sams-beats"}),
    )
    .await;
    assert_eq!(r.status, OK);
    assert_eq!(
        status(&w, "sam", Method::GET, "/api/projects/sams-beats", None).await,
        OK
    );
    assert_eq!(
        status(
            &w,
            "sam",
            Method::GET,
            "/api/projects/sams-beats/members",
            None
        )
        .await,
        OK,
        "creator is the owner"
    );
    for who in ["olga", "eddie", "vera"] {
        assert_eq!(
            status(&w, who, Method::GET, "/api/projects/sams-beats", None).await,
            NO,
            "{who}"
        );
    }
    assert_eq!(
        status(&w, "admin", Method::GET, "/api/projects/sams-beats", None).await,
        NO,
        "being an admin is not membership"
    );
}

/// Nothing is shared with the admin: they get the same not-found as anyone else, on every
/// route, and the project never shows in their list.
#[tokio::test]
async fn admins_see_only_projects_they_are_members_of() {
    let hash = auth::hash_password(PW).unwrap();
    let e = env_private(|r| {
        commit_samples(r, "boss-own", &sample_files());
        commit_samples(r, "olgas", &sample_files());
        r.create_user_with_role("olga", &hash, Role::Member)
            .unwrap();
        let (boss, olga) = (
            r.user_by_name(USER).unwrap().unwrap().id,
            r.user_by_name("olga").unwrap().unwrap().id,
        );
        r.set_member_by_id(r.project_id("boss-own").unwrap(), boss, Access::Owner)
            .unwrap();
        r.set_member_by_id(r.project_id("olgas").unwrap(), olga, Access::Owner)
            .unwrap();
    });
    let (tok, _) = e.admin().await;

    let list = get(&e.app, "/api/projects", &tok).await.json();
    let names: Vec<_> = list["projects"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["boss-own"]);
    assert_eq!(list["projects"][0]["owners"], json!([USER]));

    for uri in [
        "/api/projects/olgas",
        "/api/projects/olgas/tree",
        "/api/projects/olgas/log",
        "/api/projects/olgas/members",
        "/api/projects/olgas/access",
    ] {
        assert_eq!(get(&e.app, uri, &tok).await.status, NO, "{uri}");
    }
    assert_eq!(get(&e.app, "/api/projects/boss-own", &tok).await.status, OK);
}

/// Anyone who can see a project can see who owns it and who else is in; non-members can't.
#[tokio::test]
async fn the_access_summary_names_owners_and_members() {
    let w = world().await;
    for who in ["olga", "eddie", "vera"] {
        let (tok, _) = who_tok(&w, who);
        let r = get(&w.e.app, "/api/projects/shared/access", tok).await;
        assert_eq!(r.status, OK, "{who}");
        let j = r.json();
        assert!(
            j["owners"].as_array().unwrap().contains(&json!("olga")),
            "{who}"
        );
        let members = j["members"].as_array().unwrap();
        assert!(members
            .iter()
            .any(|m| m["user"] == "vera" && m["access"] == "viewer"));
        assert_eq!(
            j["you"],
            if who == "olga" {
                "owner"
            } else if who == "eddie" {
                "editor"
            } else {
                "viewer"
            }
        );
    }
    assert_eq!(
        status(&w, "sam", Method::GET, "/api/projects/shared/access", None).await,
        NO
    );
    let detail = get(&w.e.app, "/api/projects/shared", &w.vera.0)
        .await
        .json();
    assert!(detail["owners"]
        .as_array()
        .unwrap()
        .contains(&json!("olga")));
}

fn who_tok<'a>(w: &'a World, name: &str) -> (&'a str, &'a str) {
    let (t, c) = who(w, name);
    (t.as_str(), c.as_str())
}

/// A project can have several owners, but never none.
#[tokio::test]
async fn a_project_keeps_at_least_one_owner() {
    let w = world().await;
    // "secret" is owned by the admin alone.
    let (tok, csrf) = (&w.admin.0, &w.admin.1);
    // They can't demote or remove themselves while they are the only owner...
    let demote = post(
        &w.e.app,
        "/api/projects/secret/members",
        tok,
        csrf,
        json!({"user": USER, "access": "viewer"}),
    )
    .await;
    assert_eq!(demote.status, StatusCode::BAD_REQUEST);
    let remove = send(
        &w.e.app,
        Method::DELETE,
        &format!("/api/projects/secret/members/{USER}"),
        Req {
            cookie: Some(tok),
            csrf: Some(csrf),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(remove.status, StatusCode::BAD_REQUEST);
    // ...but once there is a second owner they can step down.
    let promote = post(
        &w.e.app,
        "/api/projects/secret/members",
        tok,
        csrf,
        json!({"user": "olga", "access": "owner"}),
    )
    .await;
    assert_eq!(promote.status, OK);
    let demote = post(
        &w.e.app,
        "/api/projects/secret/members",
        tok,
        csrf,
        json!({"user": USER, "access": "viewer"}),
    )
    .await;
    assert_eq!(demote.status, OK);
    let j = get(&w.e.app, "/api/projects/secret/access", &w.olga.0)
        .await
        .json();
    assert_eq!(j["owners"], json!(["olga"]));
}

/// This node, with the local sync routes mounted, and the people in `world`.
fn with_local_routes(w: &World, cfg: &std::path::Path) -> Router {
    router(
        AppState::new(
            &w.e.dd,
            ServeOptions {
                local_sync_config: Some(cfg.to_path_buf()),
                ..Default::default()
            },
        )
        .unwrap(),
    )
}

#[tokio::test]
async fn only_the_admin_at_a_browser_can_reach_the_hosts_own_folders() {
    let w = world().await;
    let cfg = tempfile::tempdir().unwrap();
    let app = with_local_routes(&w, cfg.path());
    for (who, session) in [("owner", &w.olga), ("editor", &w.eddie), ("member", &w.sam)] {
        let read = |uri| {
            send(
                &app,
                Method::GET,
                uri,
                Req {
                    cookie: Some(&session.0),
                    ..Default::default()
                },
            )
        };
        assert_eq!(
            read("/api/local/browse").await.status,
            StatusCode::FORBIDDEN,
            "{who}"
        );
        assert_eq!(
            read("/api/local/overview?peek=1").await.status,
            StatusCode::FORBIDDEN,
            "{who}"
        );
        let change = send(
            &app,
            Method::POST,
            "/api/local/follow",
            Req {
                cookie: Some(&session.0),
                csrf: Some(&session.1),
                json: Some(json!({"server": "http://x", "project": "shared", "dir": "/tmp/any"})),
                ..Default::default()
            },
        )
        .await;
        assert_eq!(change.status, StatusCode::FORBIDDEN, "{who}");
    }
    let admin = send(
        &app,
        Method::GET,
        "/api/local/overview?peek=1",
        Req {
            cookie: Some(&w.admin.0),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(admin.status, OK);
}

/// The host's admin opening the node from a phone, or through `tailscale serve` on the node's own
/// computer, is not at that computer: its folders and disk stay out of reach, and the page is told
/// it is remote so it offers no folder sync.
#[tokio::test]
async fn the_hosts_folders_are_closed_to_its_admin_from_another_computer() {
    let w = world().await;
    let cfg = tempfile::tempdir().unwrap();
    let app = with_local_routes(&w, cfg.path());
    let lan = std::net::SocketAddr::from(([192, 168, 1, 20], 50000));
    let ts = "alexs-mac-mini.tail8fc87f.ts.net";
    let remotes: [(&str, Req); 3] = [
        (
            "phone",
            Req {
                from: Some(lan),
                host: Some("192.168.1.2:9000"),
                ..Default::default()
            },
        ),
        (
            "tailscale serve",
            Req {
                host: Some(ts),
                ..Default::default()
            },
        ),
        (
            "proxy header",
            Req {
                extra: vec![("x-forwarded-for", "100.64.0.7".into())],
                ..Default::default()
            },
        ),
    ];
    for (who, base) in remotes {
        let Req {
            from, host, extra, ..
        } = base;
        let req = |cookie| Req {
            cookie,
            from,
            host,
            extra: extra.clone(),
            ..Default::default()
        };
        let r = send(
            &app,
            Method::GET,
            "/api/local/overview?peek=1",
            req(Some(&w.admin.0)),
        )
        .await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{who}");
        let r = send(
            &app,
            Method::GET,
            "/api/local/browse",
            req(Some(&w.admin.0)),
        )
        .await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{who}");
        let i = send(&app, Method::GET, "/api/instance", req(None)).await;
        assert_eq!(i.status, OK, "{who}");
        assert_eq!(
            without_node(i.json()),
            json!({"kind": "remote", "store": true, "local_folders": false}),
            "{who}"
        );
    }
    let here = send(
        &app,
        Method::GET,
        "/api/instance",
        Req {
            host: Some("127.0.0.1:9000"),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(
        without_node(here.json()),
        json!({"kind": "host", "store": true, "local_folders": true})
    );
    assert_eq!(here.header("cache-control"), "no-store");
}

/// A node with no client config on its computer has no folders to offer, even locally.
#[tokio::test]
async fn a_node_without_local_routes_offers_no_folders() {
    let w = world().await;
    let i = send(&w.e.app, Method::GET, "/api/instance", Req::default()).await;
    assert_eq!(
        without_node(i.json()),
        json!({"kind": "host", "store": true, "local_folders": false})
    );
}

/// The set-up screen lists the nodes this computer uses. On a node host that route was missing,
/// so "set up this computer" showed "Not Found"; it must answer for the admin and stay closed to
/// everyone else.
#[tokio::test]
async fn the_set_up_screens_node_list_exists_on_a_node_host_for_its_admin_only() {
    let w = world().await;
    let cfg = tempfile::tempdir().unwrap();
    let app = with_local_routes(&w, cfg.path());
    let get_nodes = |cookie: String| {
        let app = app.clone();
        async move {
            send(
                &app,
                Method::GET,
                "/api/local/nodes",
                Req {
                    cookie: Some(&cookie),
                    ..Default::default()
                },
            )
            .await
        }
    };
    let admin = get_nodes(w.admin.0.clone()).await;
    assert_eq!(admin.status, OK);
    assert!(admin.json()["nodes"].is_array());
    for session in [&w.olga, &w.eddie, &w.sam] {
        assert_eq!(
            get_nodes(session.0.clone()).await.status,
            StatusCode::FORBIDDEN
        );
    }
}

#[tokio::test]
async fn an_admins_device_token_cannot_reach_the_hosts_own_folders() {
    let w = world().await;
    let cfg = tempfile::tempdir().unwrap();
    let app = with_local_routes(&w, cfg.path());
    let issued = send(
        &app,
        Method::POST,
        "/api/token-login",
        Req {
            json: Some(json!({"name": USER, "password": PASSWORD})),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(issued.status, OK);
    let token = issued.json()["token"].as_str().unwrap().to_owned();
    let r = send(
        &app,
        Method::GET,
        "/api/local/browse",
        Req {
            extra: vec![("authorization", format!("Bearer {token}"))],
            ..Default::default()
        },
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn sharing_and_unsharing_take_effect_immediately() {
    let w = world().await;
    let uri = "/api/projects/shared/tree";
    assert_eq!(status(&w, "sam", Method::GET, uri, None).await, NO);

    assert_eq!(
        status(
            &w,
            "olga",
            Method::POST,
            "/api/projects/shared/members",
            Some(json!({"user": "sam", "access": "viewer"}))
        )
        .await,
        OK
    );
    assert_eq!(
        status(&w, "sam", Method::GET, uri, None).await,
        OK,
        "same session, new access"
    );
    assert_eq!(
        status(
            &w,
            "sam",
            Method::POST,
            "/api/projects/shared/uploads",
            Some(json!({}))
        )
        .await,
        DENIED
    );

    assert_eq!(
        status(
            &w,
            "olga",
            Method::POST,
            "/api/projects/shared/members",
            Some(json!({"user": "sam", "access": "editor"}))
        )
        .await,
        OK
    );
    assert_eq!(
        status(
            &w,
            "sam",
            Method::POST,
            "/api/projects/shared/uploads",
            Some(json!({}))
        )
        .await,
        OK
    );

    assert_eq!(
        status(
            &w,
            "olga",
            Method::DELETE,
            "/api/projects/shared/members/sam",
            None
        )
        .await,
        OK
    );
    assert_eq!(status(&w, "sam", Method::GET, uri, None).await, NO);
    assert_eq!(
        status(
            &w,
            "olga",
            Method::DELETE,
            "/api/projects/shared/members/sam",
            None
        )
        .await,
        NO,
        "already removed"
    );

    // Input validation.
    let bad = |user: &'static str, access: &'static str| {
        let w = &w;
        async move {
            status(
                w,
                "olga",
                Method::POST,
                "/api/projects/shared/members",
                Some(json!({"user": user, "access": access})),
            )
            .await
        }
    };
    assert_eq!(bad("ghost", "viewer").await, NO);
    assert_eq!(bad("sam", "superuser").await, StatusCode::BAD_REQUEST);
    assert_eq!(bad("sam", "none").await, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn losing_access_mid_upload_blocks_the_commit() {
    let w = world().await;
    let created = post(
        &w.e.app,
        "/api/projects/shared/uploads",
        &w.eddie.0,
        &w.eddie.1,
        json!({}),
    )
    .await;
    let id = created.json()["id"].as_str().unwrap().to_owned();
    let put = send(
        &w.e.app,
        Method::PUT,
        &format!("/api/uploads/{id}/file?path=idea.txt"),
        Req {
            cookie: Some(&w.eddie.0),
            csrf: Some(&w.eddie.1),
            raw: Some(b"hello".to_vec()),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(put.status, OK);

    assert_eq!(
        status(
            &w,
            "olga",
            Method::POST,
            "/api/projects/shared/members",
            Some(json!({"user": "eddie", "access": "viewer"}))
        )
        .await,
        OK
    );
    let commit = post(
        &w.e.app,
        &format!("/api/uploads/{id}/commit"),
        &w.eddie.0,
        &w.eddie.1,
        json!({"mode": "merge"}),
    )
    .await;
    assert_eq!(commit.status, DENIED);
    let summary = get(&w.e.app, &format!("/api/uploads/{id}"), &w.eddie.0).await;
    assert_eq!(
        summary.status, DENIED,
        "and the staged diff no longer reveals the project's files"
    );
    let log = get(&w.e.app, "/api/projects/shared/log", &w.admin.0)
        .await
        .json();
    assert_eq!(
        log["snapshots"].as_array().unwrap().len(),
        1,
        "nothing was committed"
    );
}

#[tokio::test]
async fn editors_upload_and_the_author_is_recorded() {
    let w = world().await;
    let created = post(
        &w.e.app,
        "/api/projects/shared/uploads",
        &w.eddie.0,
        &w.eddie.1,
        json!({}),
    )
    .await;
    let id = created.json()["id"].as_str().unwrap().to_owned();
    send(
        &w.e.app,
        Method::PUT,
        &format!("/api/uploads/{id}/file?path=idea.txt"),
        Req {
            cookie: Some(&w.eddie.0),
            csrf: Some(&w.eddie.1),
            raw: Some(b"hello".to_vec()),
            ..Default::default()
        },
    )
    .await;
    let commit = post(
        &w.e.app,
        &format!("/api/uploads/{id}/commit"),
        &w.eddie.0,
        &w.eddie.1,
        json!({"message": "my idea", "mode": "merge"}),
    )
    .await;
    assert_eq!(commit.status, OK);
    let log = get(&w.e.app, "/api/projects/shared/log", &w.vera.0)
        .await
        .json();
    assert_eq!(log["snapshots"][0]["author"], "eddie");
    // Another person's upload session is not yours.
    let other = get(&w.e.app, &format!("/api/uploads/{id}"), &w.olga.0).await;
    assert_eq!(other.status, NO);
}

#[tokio::test]
async fn removing_a_user_removes_their_access() {
    let w = world().await;
    let del = send(
        &w.e.app,
        Method::DELETE,
        "/api/users/vera",
        Req {
            cookie: Some(&w.admin.0),
            csrf: Some(&w.admin.1),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(del.status, OK);
    let members = get(&w.e.app, "/api/projects/shared/members", &w.olga.0)
        .await
        .json();
    assert!(!members.to_string().contains("vera"));
}

#[tokio::test]
async fn invited_people_can_be_given_access_before_they_join() {
    let w = world().await;
    let added = post(
        &w.e.app,
        "/api/users",
        &w.admin.0,
        &w.admin.1,
        json!({"name": "newbie"}),
    )
    .await;
    let token = added.json()["token"].as_str().unwrap().to_owned();
    assert_eq!(
        status(
            &w,
            "olga",
            Method::POST,
            "/api/projects/shared/members",
            Some(json!({"user": "newbie", "access": "viewer"}))
        )
        .await,
        OK
    );
    let members = get(&w.e.app, "/api/projects/shared/members", &w.olga.0)
        .await
        .json();
    let newbie = members["members"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["user"] == "newbie")
        .unwrap();
    assert_eq!(newbie["pending"], true);

    let accepted = send(
        &w.e.app,
        Method::POST,
        &format!("/api/invites/{token}"),
        Req {
            json: Some(json!({"password": "newbie-password"})),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(accepted.status, OK);
    let tok = session::cookie_token(&{
        let mut h = axum::http::HeaderMap::new();
        h.insert("cookie", accepted.header("set-cookie").parse().unwrap());
        h
    })
    .unwrap();
    assert_eq!(
        get(&w.e.app, "/api/projects/shared/tree", &tok)
            .await
            .status,
        OK
    );
    assert_eq!(
        get(&w.e.app, "/api/projects/secret/tree", &tok)
            .await
            .status,
        NO
    );
}

#[tokio::test]
async fn deleting_a_project_is_owner_only_and_must_be_confirmed() {
    let w = world().await;
    let del = |who: &'static str, confirm: &'static str| {
        let uri = format!("/api/projects/shared?confirm={confirm}");
        let w = &w;
        async move { status(w, who, Method::DELETE, &uri, None).await }
    };

    // Hidden or read/write-only roles can't, and nothing happens.
    assert_eq!(del("sam", "shared").await, NO);
    assert_eq!(del("vera", "shared").await, DENIED);
    assert_eq!(del("eddie", "shared").await, DENIED);
    // Even an owner has to say the name: no confirmation, a wrong one, or a near miss.
    for bad in ["", "wrong", "Shared", "shared%20", "secret"] {
        assert_eq!(del("olga", bad).await, StatusCode::BAD_REQUEST, "{bad:?}");
    }
    let r = send(
        &w.e.app,
        Method::DELETE,
        "/api/projects/shared",
        Req {
            cookie: Some(&w.olga.0),
            csrf: Some(&w.olga.1),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "no confirm at all");
    assert_eq!(
        status(&w, "vera", Method::GET, "/api/projects/shared", None).await,
        OK,
        "still there after all those refusals"
    );

    // CSRF is required like any other write.
    let r = send(
        &w.e.app,
        Method::DELETE,
        "/api/projects/shared?confirm=shared",
        Req {
            cookie: Some(&w.olga.0),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);

    // The owner can; it's gone for everyone, and other projects are untouched.
    let r = send(
        &w.e.app,
        Method::DELETE,
        "/api/projects/shared?confirm=shared",
        Req {
            cookie: Some(&w.olga.0),
            csrf: Some(&w.olga.1),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(r.status, OK, "{}", String::from_utf8_lossy(&r.body));
    assert_eq!(r.json()["deleted"], "shared");
    for who in ["admin", "olga", "eddie", "vera", "sam"] {
        assert_eq!(
            status(&w, who, Method::GET, "/api/projects/shared", None).await,
            NO,
            "{who}"
        );
    }
    assert_eq!(
        status(&w, "admin", Method::GET, "/api/projects/secret/log", None).await,
        OK
    );
    // Deleting again is a clean 404, and the name is free to reuse.
    assert_eq!(del("olga", "shared").await, NO);
    assert_eq!(
        status(
            &w,
            "olga",
            Method::POST,
            "/api/projects",
            Some(json!({"name": "shared"}))
        )
        .await,
        OK
    );
}

#[tokio::test]
async fn admins_can_delete_any_project_and_forks_survive_their_origin() {
    let w = world().await;
    // Olga forks "shared"; the fork is hers.
    let snap = get(&w.e.app, "/api/projects/shared/log", &w.olga.0)
        .await
        .json()["snapshots"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        status(
            &w,
            "olga",
            Method::POST,
            "/api/projects/shared/fork-project",
            Some(json!({"from": snap, "name": "olgas-copy"}))
        )
        .await,
        OK
    );
    // An admin (who isn't a member) deletes the origin.
    assert_eq!(
        status(
            &w,
            "admin",
            Method::DELETE,
            "/api/projects/shared?confirm=shared",
            None
        )
        .await,
        OK
    );
    // The fork still opens, lists its files and downloads them.
    for uri in [
        "/api/projects/olgas-copy/log",
        "/api/projects/olgas-copy/tree",
        "/api/projects/olgas-copy/file?path=notes.txt",
        "/api/projects/olgas-copy/zip",
    ] {
        assert_eq!(
            status(&w, "olga", Method::GET, uri, None).await,
            OK,
            "{uri}"
        );
    }
    let listed = get(&w.e.app, "/api/projects", &w.olga.0).await.json();
    let names: Vec<_> = listed["projects"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["name"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(names, vec!["olgas-copy".to_string()]);
}

#[tokio::test]
async fn archiving_hides_a_project_keeps_it_and_can_be_undone_or_made_permanent() {
    let w = world().await;
    let post = |who: &'static str, uri: &'static str| {
        let w = &w;
        async move { status(w, who, Method::POST, uri, None).await }
    };

    // Only an owner may archive; others see nothing change.
    assert_eq!(post("vera", "/api/projects/shared/archive").await, DENIED);
    assert_eq!(post("sam", "/api/projects/shared/archive").await, NO);
    assert_eq!(
        status(&w, "vera", Method::GET, "/api/projects/shared", None).await,
        OK
    );

    assert_eq!(post("olga", "/api/projects/shared/archive").await, OK);
    // Hidden and read-only for everyone, with a reason rather than a bare 404 for people with access.
    for who in ["olga", "vera", "admin"] {
        assert_eq!(
            status(&w, who, Method::GET, "/api/projects/shared/log", None).await,
            DENIED,
            "{who}"
        );
    }
    let list = status_json(&w, "olga", "/api/projects").await;
    assert!(list["projects"]
        .as_array()
        .unwrap()
        .iter()
        .all(|p| p["name"] != "shared"));
    let archived = status_json(&w, "olga", "/api/archived-projects").await;
    assert_eq!(archived["projects"][0]["name"], "shared");
    // Archived twice is refused; sam still cannot see it.
    assert_eq!(
        post("olga", "/api/projects/shared/archive").await,
        StatusCode::FORBIDDEN
    );
    assert_eq!(post("sam", "/api/projects/shared/restore").await, NO);

    // Undo: it is exactly as it was.
    assert_eq!(post("olga", "/api/projects/shared/restore").await, OK);
    assert_eq!(
        status(&w, "vera", Method::GET, "/api/projects/shared/log", None).await,
        OK
    );

    // Permanent delete works from the archive too, and then it is truly gone.
    assert_eq!(post("olga", "/api/projects/shared/archive").await, OK);
    assert_eq!(
        status(
            &w,
            "olga",
            Method::DELETE,
            "/api/projects/shared?confirm=shared",
            None
        )
        .await,
        OK
    );
    assert_eq!(post("olga", "/api/projects/shared/restore").await, NO);
    let archived = status_json(&w, "olga", "/api/archived-projects").await;
    assert!(archived["projects"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn purging_history_is_owner_only_confirmed_and_previewable() {
    let w = world().await;
    let uri = "/api/projects/shared/purge";
    let purge = |name: &'static str, body: Value| {
        let w = &w;
        async move {
            let (tok, csrf) = who(w, name);
            send(
                &w.e.app,
                Method::POST,
                uri,
                Req {
                    cookie: Some(tok),
                    csrf: Some(csrf),
                    json: Some(body),
                    ..Default::default()
                },
            )
            .await
        }
    };
    let latest = |who: &'static str| {
        let w = &w;
        async move {
            status_json(w, who, "/api/projects/shared/log").await["snapshots"][0]["id"].clone()
        }
    };
    let before = latest("olga").await;

    // Not an owner: refused, and nothing happens. A stranger can't even tell it exists.
    assert_eq!(
        purge("eddie", json!({"paths": ["notes.txt"], "dry_run": true}))
            .await
            .status,
        DENIED
    );
    assert_eq!(
        purge("vera", json!({"paths": ["notes.txt"], "dry_run": true}))
            .await
            .status,
        DENIED
    );
    assert_eq!(
        purge("sam", json!({"paths": ["notes.txt"], "dry_run": true}))
            .await
            .status,
        NO
    );
    // Bad requests.
    assert_eq!(
        purge("olga", json!({"paths": []})).await.status,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        purge("olga", json!({"paths": ["../x"], "dry_run": true}))
            .await
            .status,
        StatusCode::BAD_REQUEST
    );

    // A dry run reports and changes nothing; it says the file is live in main.
    let r = purge("olga", json!({"paths": ["notes.txt"], "dry_run": true})).await;
    assert_eq!(r.status, OK, "{}", String::from_utf8_lossy(&r.body));
    assert_eq!(r.json()["plan"]["files_matched"], 1);
    assert_eq!(r.json()["plan"]["live_in_lines"][0], "main");
    assert_eq!(latest("olga").await, before);

    // The real thing needs the project's name.
    for confirm in [json!(null), json!("wrong"), json!("Shared")] {
        let r = purge("olga", json!({"paths": ["notes.txt"], "confirm": confirm})).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{confirm}");
    }
    assert_eq!(latest("olga").await, before);
    // No match is a clean 404, not a no-op rewrite.
    let r = purge("olga", json!({"paths": ["nope.txt"], "confirm": "shared"})).await;
    assert_eq!(r.status, NO);

    let r = purge("olga", json!({"paths": ["notes.txt"], "confirm": "shared"})).await;
    assert_eq!(r.status, OK, "{}", String::from_utf8_lossy(&r.body));
    assert_eq!(r.json()["dry_run"], false);
    assert_ne!(latest("olga").await, before, "history was rewritten");
    let tree = status_json(&w, "vera", "/api/projects/shared/tree").await;
    assert!(tree["entries"]
        .as_array()
        .unwrap()
        .iter()
        .all(|e| e["path"] != "notes.txt"));
    // The old id still leads somewhere: a client that remembers it can be told where it went.
    let alias = status_json(
        &w,
        "vera",
        &format!("/api/projects/shared/alias?id={}", before.as_str().unwrap()),
    )
    .await;
    assert_eq!(alias["id"], latest("olga").await);
    // The other project is untouched.
    assert_eq!(
        status(&w, "admin", Method::GET, "/api/projects/secret/log", None).await,
        OK
    );
}

#[tokio::test]
async fn removing_a_path_needs_editor_access_and_keeps_old_versions() {
    let w = world().await;
    let remove = |name: &'static str, body: Value| {
        let w = &w;
        async move {
            let (tok, csrf) = who(w, name);
            send(
                &w.e.app,
                Method::POST,
                "/api/projects/shared/remove",
                Req {
                    cookie: Some(tok),
                    csrf: Some(csrf),
                    json: Some(body),
                    ..Default::default()
                },
            )
            .await
        }
    };
    let body = json!({"line": "main", "paths": ["dir"]});
    assert_eq!(remove("vera", body.clone()).await.status, DENIED);
    assert_eq!(remove("sam", body.clone()).await.status, NO);
    assert_eq!(
        remove("eddie", json!({"line": "main", "paths": ["nope"]}))
            .await
            .status,
        NO,
        "nothing matches"
    );
    let before = status_json(&w, "olga", "/api/projects/shared/log").await["snapshots"]
        .as_array()
        .unwrap()
        .len();
    let r = remove("eddie", body).await;
    assert_eq!(r.status, OK, "{}", String::from_utf8_lossy(&r.body));
    let snaps = status_json(&w, "olga", "/api/projects/shared/log").await["snapshots"].clone();
    assert_eq!(snaps.as_array().unwrap().len(), before + 1);
    let tree = status_json(&w, "vera", "/api/projects/shared/tree").await;
    assert!(tree["entries"]
        .as_array()
        .unwrap()
        .iter()
        .all(|e| !e["path"].as_str().unwrap().starts_with("dir/")));
    // The previous version still has it.
    let old = snaps[1]["id"].as_str().unwrap();
    let tree = status_json(&w, "vera", &format!("/api/projects/shared/tree?ref={old}")).await;
    assert!(tree["entries"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["path"].as_str().unwrap().starts_with("dir/")));
}

/// `/api/instance` without the node's key, after checking a node names one (it changes per node).
fn without_node(mut v: Value) -> Value {
    let key = v.as_object_mut().and_then(|o| o.remove("node"));
    let key = key.as_ref().and_then(Value::as_str).unwrap_or_default();
    assert!(
        key.len() == 64 && key.chars().all(|c| c.is_ascii_hexdigit()),
        "a node names its key: {key:?}"
    );
    v
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_hosts_admin_can_choose_which_projects_its_folders_list() {
    let e = env();
    let cfg = tempfile::tempdir().unwrap();
    let state = AppState::new(
        &e.dd,
        ServeOptions {
            local_sync_config: Some(cfg.path().to_path_buf()),
            ..Default::default()
        },
    )
    .unwrap();
    let app = router(state.clone());
    let (cookie, csrf) = login(&app).await;
    state.mark_confirmed(&csrf);
    let r = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        post(
            &app,
            "/api/local/scope",
            &cookie,
            &csrf,
            json!({"server": "http://x", "scope": "node"}),
        ),
    )
    .await
    .expect("the change is answered at once, not after looking at every folder");
    assert_eq!(
        r.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&r.body)
    );
    assert_eq!(
        crate::client::scope::load(cfg.path(), "http://x"),
        crate::client::scope::Scope::Node
    );
}
