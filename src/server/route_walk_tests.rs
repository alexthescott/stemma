//! Walks every address `routes.rs` and `peer/mod.rs` declare, read from their source, so a new
//! one added outside the auth layers fails here rather than going out unnoticed.

use super::access_tests::{status, world, World};
use super::tests::*;
use axum::http::{Method, StatusCode};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Section {
    /// Answers anyone (sign-in, health, invites).
    Public,
    /// Changes to this computer: admins only.
    Machine,
    /// Signed-in people.
    Private,
    /// Other nodes, by signed request.
    Peer,
}

#[derive(Debug)]
struct Route {
    path: String,
    method: Method,
    section: Section,
}

/// Every `.route("path", method(..).method(..))` in `src`, with the section the text it sits in
/// belongs to.
fn routes_in(src: &str, section_at: impl Fn(usize) -> Section) -> Vec<Route> {
    let mut out = Vec::new();
    let mut at = 0;
    while let Some(i) = src[at..].find(".route(") {
        let start = at + i + ".route(".len();
        // The call's own text: up to the parenthesis that closes it.
        let mut depth = 1;
        let mut end = start;
        for (j, ch) in src[start..].char_indices() {
            match ch {
                '(' => depth += 1,
                ')' => depth -= 1,
                _ => {}
            }
            if depth == 0 {
                end = start + j;
                break;
            }
        }
        let call = &src[start..end];
        let path = call
            .split('"')
            .nth(1)
            .expect("a route starts with its path");
        for (word, method) in [
            ("get(", Method::GET),
            ("post(", Method::POST),
            ("put(", Method::PUT),
            ("patch(", Method::PATCH),
            ("delete(", Method::DELETE),
        ] {
            let found = call.match_indices(word).any(|(k, _)| {
                // `get(` but not `budget(`: what precedes is not part of a name.
                k == 0 || !call.as_bytes()[k - 1].is_ascii_alphanumeric()
            });
            if found {
                out.push(Route {
                    path: path.to_owned(),
                    method,
                    section: section_at(start),
                });
            }
        }
        at = end;
    }
    out
}

fn all_routes() -> Vec<Route> {
    // A Windows checkout may have CRLF line endings; the spans below look for "\n}\n".
    let src = &include_str!("routes.rs").replace("\r\n", "\n");
    let span = |from: &str, to: &str| {
        let a = src.find(from).unwrap();
        (a, a + src[a..].find(to).unwrap())
    };
    let machine = span("fn machine_routes", "\n}\n");
    let public = span("fn public_routes", "\n}\n");
    let local = span("fn local_routes", "\n}\n");
    let mut out = routes_in(src, |i| {
        if (machine.0..machine.1).contains(&i) {
            Section::Machine
        } else if (public.0..public.1).contains(&i) {
            Section::Public
        } else {
            assert!(
                !(local.0..local.1).contains(&i),
                "local routes live elsewhere"
            );
            Section::Private
        }
    });
    let peer = &include_str!("peer/mod.rs").replace("\r\n", "\n");
    let pair = peer.find("\"/api/peer/pair\"").unwrap();
    out.extend(routes_in(peer, |i| {
        // Pairing is how a node first introduces itself: it has its own one-time code.
        if i + ".route(".len() > pair && i < pair + 20 {
            Section::Public
        } else {
            Section::Peer
        }
    }));
    out
}

fn fill(path: &str, project: &str) -> String {
    path.replace("{project}", project)
        .replace("{name}", "vera")
        .replace("{user}", "vera")
        .replace("{peer}", "bob")
        .replace("{uid}", "x")
        .replace("{hash}", &"00".repeat(32))
        .replace("{token}", "x")
        .replace("{part}", "x")
        .replace("{id}", "1")
}

#[test]
fn the_walk_finds_the_routes() {
    let r = all_routes();
    let count = |s: Section| r.iter().filter(|x| x.section == s).count();
    assert!(count(Section::Public) >= 12, "{r:#?}");
    assert!(count(Section::Machine) >= 20);
    assert!(count(Section::Private) >= 70);
    assert!(count(Section::Peer) >= 13);
    assert!(r
        .iter()
        .any(|x| x.path == "/api/projects/{project}/cover" && x.method == Method::DELETE));
    assert!(r
        .iter()
        .any(|x| x.path == "/api/uploads/{id}/parts/{part}" && x.method == Method::PATCH));
}

#[tokio::test]
async fn nothing_but_the_public_routes_answers_someone_not_signed_in() {
    let e = env_with(|_| {});
    for r in all_routes() {
        let uri = fill(&r.path, "album");
        let got = send(&e.app, r.method.clone(), &uri, Req::default())
            .await
            .status;
        match r.section {
            Section::Public => {}
            // After a few unsigned tries the peer layer stops listening (429): also a refusal.
            Section::Peer => assert!(
                [
                    StatusCode::UNAUTHORIZED,
                    StatusCode::FORBIDDEN,
                    StatusCode::TOO_MANY_REQUESTS
                ]
                .contains(&got),
                "{} {uri} answered an unsigned request with {got}",
                r.method
            ),
            _ => assert_eq!(
                got,
                StatusCode::UNAUTHORIZED,
                "{} {uri} answered someone not signed in",
                r.method
            ),
        }
    }
}

/// Every project address, asked by someone who may not see the project (`sam`, a member with no
/// access to `secret`), must not succeed, and must not show what is in it.
#[tokio::test]
async fn no_project_route_answers_someone_without_access() {
    let w: World = world().await;
    for r in all_routes() {
        if r.section != Section::Private || !r.path.starts_with("/api/projects/{project}") {
            continue;
        }
        let uri = fill(&r.path, "secret");
        let body = (r.method != Method::GET).then(|| serde_json::json!({}));
        let got = status(&w, "sam", r.method.clone(), &uri, body).await;
        assert!(
            !got.is_success(),
            "{} {uri} let someone without access through: {got}",
            r.method
        );
        if r.method == Method::GET {
            assert!(
                got == StatusCode::NOT_FOUND || got == StatusCode::BAD_REQUEST,
                "GET {uri}: {got}, but a hidden project must look like no project at all"
            );
        }
    }
    // And it is all still there for someone who may see it.
    let tree = get(&w.e.app, "/api/projects/secret/tree?ref=main", &w.admin.0).await;
    assert!(tree.json().to_string().contains("plans.txt"));
}

/// Changing this computer's settings is for admins: a member is refused every change, whatever
/// the body says.
#[tokio::test]
async fn a_member_cannot_change_this_computer() {
    let w: World = world().await;
    for r in all_routes() {
        if r.section != Section::Machine || r.method == Method::GET {
            continue;
        }
        let uri = fill(&r.path, "shared");
        let got = status(
            &w,
            "vera",
            r.method.clone(),
            &uri,
            Some(serde_json::json!({})),
        )
        .await;
        assert_eq!(got, StatusCode::FORBIDDEN, "{} {uri}", r.method);
    }
}
