//! Pairing and signed peer requests: wrong keys, replays, stale requests and strangers.

use super::peer::pairing_mac;
use super::tests::*;
use crate::peer::identity::{
    NodeKey, SignedHeaders, HDR_NODE, HDR_NONCE, HDR_SIG, HDR_TS, MAX_SKEW_SECS,
};
use crate::repo::Repo;
use axum::http::{Method, StatusCode};
use axum::Router;
use serde_json::{json, Value};
use std::time::{SystemTime, UNIX_EPOCH};

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

fn with_headers(h: &SignedHeaders, json: Option<Value>) -> Req<'static> {
    Req {
        json,
        extra: vec![
            (HDR_NODE, h.node.clone()),
            (HDR_TS, h.ts.to_string()),
            (HDR_NONCE, h.nonce.clone()),
            (HDR_SIG, h.sig.clone()),
        ],
        ..Default::default()
    }
}

/// Signs and sends one request as `key`.
async fn call(app: &Router, key: &NodeKey, method: &str, uri: &str, body: Option<Value>) -> Reply {
    let bytes = body.as_ref().map(|b| b.to_string()).unwrap_or_default();
    let h = key.sign_request(method, uri, bytes.as_bytes(), now());
    send(
        app,
        method.parse::<Method>().unwrap(),
        uri,
        with_headers(&h, body),
    )
    .await
}

struct World {
    env: Env,
    code: String,
}

fn world() -> World {
    let mut code = String::new();
    let env = env_with(|r| {
        r.create_project("album").unwrap();
        r.create_project("secret").unwrap();
        code = r.create_peer_invite().unwrap();
    });
    World { env, code }
}

async fn pair(w: &World, key: &NodeKey, name: &str, code: &str) -> Reply {
    call(
        &w.env.app,
        key,
        "POST",
        "/api/peer/pair",
        Some(json!({ "code": code, "name": name })),
    )
    .await
}

#[tokio::test]
async fn pairing_exchanges_keys_and_proves_the_code() {
    let w = world();
    let bob = NodeKey::generate();
    let r = pair(&w, &bob, "bob", &w.code).await;
    assert_eq!(
        r.status,
        StatusCode::OK,
        "{:?}",
        String::from_utf8_lossy(&r.body)
    );
    let j = r.json();
    let theirs = j["pubkey"].as_str().unwrap();
    // The answer carries a proof only a holder of the code could make.
    assert_eq!(j["mac"], pairing_mac(&w.code, theirs, &bob.public_hex()));
    assert_ne!(
        j["mac"],
        pairing_mac("some other code", theirs, &bob.public_hex())
    );
    // Bob is now a peer on the server side.
    let repo = Repo::open(&w.env.dd).unwrap();
    assert_eq!(
        repo.peer_by_key(&bob.public_hex()).unwrap().unwrap().name,
        "bob"
    );
}

#[tokio::test]
async fn a_pairing_code_cannot_be_reused_or_guessed() {
    let w = world();
    let bob = NodeKey::generate();
    assert_eq!(pair(&w, &bob, "bob", &w.code).await.status, StatusCode::OK);
    // Same code, another node.
    let eve = NodeKey::generate();
    assert_eq!(
        pair(&w, &eve, "eve", &w.code).await.status,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        pair(&w, &eve, "eve", "deadbeef").await.status,
        StatusCode::FORBIDDEN
    );
    let repo = Repo::open(&w.env.dd).unwrap();
    assert!(repo.peer_by_key(&eve.public_hex()).unwrap().is_none());
}

#[tokio::test]
async fn pairing_needs_proof_of_the_new_nodes_key() {
    let w = world();
    let bob = NodeKey::generate();
    let body = json!({ "code": w.code, "name": "bob" });
    // Signed by someone else's key but claiming Bob's.
    let mut h = NodeKey::generate().sign_request(
        "POST",
        "/api/peer/pair",
        body.to_string().as_bytes(),
        now(),
    );
    h.node = bob.public_hex();
    let r = send(
        &w.env.app,
        Method::POST,
        "/api/peer/pair",
        with_headers(&h, Some(body)),
    )
    .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    // And the code was not spent by that attempt.
    assert_eq!(pair(&w, &bob, "bob", &w.code).await.status, StatusCode::OK);
}

#[tokio::test]
async fn a_name_clash_does_not_burn_the_code() {
    let w = world();
    let bob = NodeKey::generate();
    assert_eq!(pair(&w, &bob, "bob", &w.code).await.status, StatusCode::OK);
    let code2 = Repo::open(&w.env.dd).unwrap().create_peer_invite().unwrap();
    let other = NodeKey::generate();
    assert_eq!(
        pair(&w, &other, "bob", &code2).await.status,
        StatusCode::CONFLICT
    );
    assert_eq!(
        pair(&w, &other, "bob2", &code2).await.status,
        StatusCode::OK
    );
}

async fn paired(w: &World) -> NodeKey {
    let bob = NodeKey::generate();
    assert_eq!(pair(w, &bob, "bob", &w.code).await.status, StatusCode::OK);
    bob
}

#[tokio::test]
async fn a_paired_node_sees_only_what_it_was_granted() {
    let w = world();
    let bob = paired(&w).await;
    let r = call(&w.env.app, &bob, "GET", "/api/peer/hello", None).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.json()["you"], "bob");
    assert_eq!(
        r.json()["projects"],
        json!([]),
        "nothing is shared by default"
    );

    Repo::open(&w.env.dd)
        .unwrap()
        .allow_peer("bob", "album")
        .unwrap();
    let r = call(&w.env.app, &bob, "GET", "/api/peer/hello", None).await;
    let names: Vec<_> = r.json()["projects"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["name"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(names, ["album"]);

    Repo::open(&w.env.dd)
        .unwrap()
        .deny_peer("bob", "album")
        .unwrap();
    let r = call(&w.env.app, &bob, "GET", "/api/peer/hello", None).await;
    assert_eq!(r.json()["projects"], json!([]));
}

#[tokio::test]
async fn strangers_and_unsigned_requests_are_refused() {
    let w = world();
    let _bob = paired(&w).await;
    // No signature at all, even with a valid browser session.
    let (tok, _csrf) = login(&w.env.app).await;
    let r = get(&w.env.app, "/api/peer/hello", &tok).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    // A valid signature from a node we never paired with.
    let stranger = NodeKey::generate();
    let r = call(&w.env.app, &stranger, "GET", "/api/peer/hello", None).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    // Garbage in the headers.
    let r = send(
        &w.env.app,
        Method::GET,
        "/api/peer/hello",
        Req {
            extra: vec![
                (HDR_NODE, "zz".into()),
                (HDR_TS, "1".into()),
                (HDR_NONCE, "n".repeat(32)),
                (HDR_SIG, "00".into()),
            ],
            ..Default::default()
        },
    )
    .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn a_replayed_request_is_refused() {
    let w = world();
    let bob = paired(&w).await;
    let h = bob.sign_request("GET", "/api/peer/hello", b"", now());
    let first = send(
        &w.env.app,
        Method::GET,
        "/api/peer/hello",
        with_headers(&h, None),
    )
    .await;
    assert_eq!(first.status, StatusCode::OK);
    let again = send(
        &w.env.app,
        Method::GET,
        "/api/peer/hello",
        with_headers(&h, None),
    )
    .await;
    assert_eq!(again.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn stale_and_future_requests_are_refused() {
    let w = world();
    let bob = paired(&w).await;
    for ts in [now() - MAX_SKEW_SECS - 10, now() + MAX_SKEW_SECS + 10] {
        let h = bob.sign_request("GET", "/api/peer/hello", b"", ts);
        let r = send(
            &w.env.app,
            Method::GET,
            "/api/peer/hello",
            with_headers(&h, None),
        )
        .await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED);
        assert!(String::from_utf8_lossy(&r.body).contains("clock"));
    }
}

#[tokio::test]
async fn a_signature_does_not_carry_to_another_path_or_key() {
    let w = world();
    let bob = paired(&w).await;
    // Signed for one query, sent with another.
    let h = bob.sign_request("GET", "/api/peer/hello?x=1", b"", now());
    let r = send(
        &w.env.app,
        Method::GET,
        "/api/peer/hello?x=2",
        with_headers(&h, None),
    )
    .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    // Bob's valid signature with the key swapped for another paired node's.
    let code2 = Repo::open(&w.env.dd).unwrap().create_peer_invite().unwrap();
    let carol = NodeKey::generate();
    assert_eq!(
        pair(&w, &carol, "carol", &code2).await.status,
        StatusCode::OK
    );
    let mut h = bob.sign_request("GET", "/api/peer/hello", b"", now());
    h.node = carol.public_hex();
    let r = send(
        &w.env.app,
        Method::GET,
        "/api/peer/hello",
        with_headers(&h, None),
    )
    .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn an_unpaired_node_loses_access_at_once() {
    let w = world();
    let bob = paired(&w).await;
    assert_eq!(
        call(&w.env.app, &bob, "GET", "/api/peer/hello", None)
            .await
            .status,
        StatusCode::OK
    );
    Repo::open(&w.env.dd).unwrap().remove_peer("bob").unwrap();
    assert_eq!(
        call(&w.env.app, &bob, "GET", "/api/peer/hello", None)
            .await
            .status,
        StatusCode::FORBIDDEN
    );
}

#[tokio::test]
async fn repeated_bad_peer_requests_are_rate_limited() {
    let w = world();
    let stranger = NodeKey::generate();
    let mut last = StatusCode::OK;
    for _ in 0..30 {
        last = call(&w.env.app, &stranger, "GET", "/api/peer/hello", None)
            .await
            .status;
        if last == StatusCode::TOO_MANY_REQUESTS {
            break;
        }
    }
    assert_eq!(last, StatusCode::TOO_MANY_REQUESTS);
}
