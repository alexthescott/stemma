use super::tests::*;
use crate::identity::signin::HomeUser;
use crate::identity::PubKey;
use crate::identity::{
    NodeKey, SignedHeaders, HDR_BODY, HDR_NODE, HDR_NONCE, HDR_SIG, HDR_TS, MAX_SKEW_SECS,
    PAIRING_AUDIENCE,
};
use crate::peer::pairing::pairing_mac;
use crate::repo::testkit::by;
use crate::repo::Repo;
use crate::repo::UserId;
use axum::http::{Method, StatusCode};
use serde_json::{json, Value};
use std::time::{SystemTime, UNIX_EPOCH};

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

fn with_headers(h: &SignedHeaders, json: Option<Value>) -> Req<'static> {
    let mut extra = vec![
        (HDR_NODE, h.node.clone()),
        (HDR_TS, h.ts.to_string()),
        (HDR_NONCE, h.nonce.clone()),
        (HDR_SIG, h.sig.clone()),
        (HDR_BODY, h.body.clone()),
    ];
    if let Some(sig) = &h.sig_pq {
        extra.push((crate::identity::HDR_SIG_PQ, sig.clone()));
    }
    Req {
        json,
        extra,
        ..Default::default()
    }
}

/// `key`'s request without its ML-DSA signature, as a node older than ML-DSA sends it (or as
/// someone who could forge only Ed25519 would).
async fn call_ed25519_only(env: &Env, key: &NodeKey, uri: &str) -> Reply {
    let h = key.sign_request("GET", uri, b"", now(), &to(env));
    let h = SignedHeaders { sig_pq: None, ..h };
    send(&env.app, Method::GET, uri, with_headers(&h, None)).await
}

#[tokio::test]
async fn binding_pins_the_peers_ml_dsa_key_and_from_then_on_it_is_required() {
    let w = world();
    let bob = NodeKey::generate();
    assert_eq!(pair(&w, &bob, "bob", &w.code).await.status, StatusCode::OK);

    let r = call(
        &w.env,
        &bob,
        "POST",
        "/api/peer/bind",
        Some(json!(bob.binding())),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.json());
    let theirs: crate::identity::Binding =
        serde_json::from_value(r.json()["binding"].clone()).unwrap();
    crate::identity::verify_binding(&theirs).unwrap();
    assert_eq!(
        theirs.ed25519,
        to(&w.env),
        "the answer is the node's own binding"
    );
    let peer = w
        .env
        .state
        .with_read(|r| r.peer_by_name("bob"))
        .await
        .unwrap();
    assert_eq!(&*peer.pubkey, bob.id(), "known here by its id now");

    assert_eq!(
        call(&w.env, &bob, "GET", "/api/peer/hello", None)
            .await
            .status,
        StatusCode::OK
    );
    assert_eq!(
        call_ed25519_only(&w.env, &bob, "/api/peer/hello")
            .await
            .status,
        StatusCode::UNAUTHORIZED,
        "a pinned peer's request needs its ML-DSA signature"
    );
    // Bob's Ed25519 key with some other ML-DSA key: the forgery Ed25519 alone would allow.
    let impostor = NodeKey::with_ed25519_of(&bob);
    assert_eq!(
        call(&w.env, &impostor, "GET", "/api/peer/hello", None)
            .await
            .status,
        StatusCode::UNAUTHORIZED
    );
    let r = call(
        &w.env,
        &impostor,
        "POST",
        "/api/peer/bind",
        Some(json!(impostor.binding())),
    )
    .await;
    assert_ne!(r.status, StatusCode::OK, "nor can it re-bind another key");
    // Addressed to the node's id rather than its Ed25519 key works too.
    let h = bob.sign_request(
        "GET",
        "/api/peer/hello",
        b"",
        now(),
        &w.env.state.node().id(),
    );
    let r = send(
        &w.env.app,
        Method::GET,
        "/api/peer/hello",
        with_headers(&h, None),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
}

#[tokio::test]
async fn a_paired_node_that_never_bound_may_only_bind() {
    let w = world();
    let carol = NodeKey::generate();
    assert_eq!(
        pair(&w, &carol, "carol", &w.code).await.status,
        StatusCode::OK
    );
    let r = call(&w.env, &carol, "GET", "/api/peer/hello", None).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "nothing on Ed25519 alone");
    assert!(r.json()["error"].as_str().unwrap().contains("post-quantum"));
    // A bad signature reads the same as from a stranger: nothing says carol is paired.
    let h = carol.sign_request("GET", "/api/peer/hello", b"", now(), &to(&w.env));
    let forged = SignedHeaders {
        sig: "00".repeat(64),
        ..h
    };
    let r = send(
        &w.env.app,
        Method::GET,
        "/api/peer/hello",
        with_headers(&forged, None),
    )
    .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);

    let r = call(
        &w.env,
        &carol,
        "POST",
        "/api/peer/bind",
        Some(json!(carol.binding())),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(
        call(&w.env, &carol, "GET", "/api/peer/hello", None)
            .await
            .status,
        StatusCode::OK
    );
}

#[tokio::test]
async fn a_signed_request_with_both_signatures_fits_ordinary_header_limits() {
    let bob = NodeKey::generate();
    let h = bob.sign_request("GET", "/api/peer/hello", b"", now(), "x");
    let total: usize = with_headers(&h, None)
        .extra
        .iter()
        .map(|(k, v)| k.len() + v.len())
        .sum();
    assert!(total < 12 * 1024, "{total} bytes of signature headers");
    let longest = with_headers(&h, None)
        .extra
        .iter()
        .map(|(k, v)| k.len() + v.len())
        .max();
    assert!(
        longest.unwrap() < 8 * 1024,
        "every line fits nginx's default 8 KB buffer"
    );
}

/// The public key of the node under test: who its signed requests are addressed to.
fn to(env: &Env) -> String {
    NodeKey::load_or_create(env.dd.root(), &env.dd.tmp_dir())
        .unwrap()
        .public_hex()
}

async fn call(env: &Env, key: &NodeKey, method: &str, uri: &str, body: Option<Value>) -> Reply {
    let bytes = body
        .as_ref()
        .map(std::string::ToString::to_string)
        .unwrap_or_default();
    let audience = if uri == "/api/peer/pair" {
        PAIRING_AUDIENCE.to_owned()
    } else {
        to(env)
    };
    let h = key.sign_request(method, uri, bytes.as_bytes(), now(), &audience);
    send(
        &env.app,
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
    call(&w.env,
        key,
        "POST",
        "/api/peer/pair",
        Some(json!({
            "proof": crate::repo::pairing_proof(&crate::repo::pairing_secret(code), &key.public_key()),
            "name": name
        })),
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
    let theirs = &PubKey::parse(j["pubkey"].as_str().unwrap()).unwrap();
    // The answer carries a proof only a holder of the code could make.
    assert_eq!(
        j["mac"],
        pairing_mac(
            &crate::repo::pairing_secret(&w.code),
            theirs,
            &bob.public_key()
        )
    );
    assert_ne!(
        j["mac"],
        pairing_mac(
            &crate::repo::pairing_secret("some other code"),
            theirs,
            &bob.public_key()
        )
    );
    let repo = Repo::open(&w.env.dd).unwrap();
    assert_eq!(
        repo.peer_by_key(&bob.public_key()).unwrap().unwrap().name,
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
    assert!(repo.peer_by_key(&eve.public_key()).unwrap().is_none());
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
        PAIRING_AUDIENCE,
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

#[tokio::test]
async fn a_node_cannot_pair_with_itself_and_the_code_stays_usable() {
    // `stemma peer add` pointed at this node's own address once listed the node as its own peer.
    let w = world();
    let me = NodeKey::load_or_create(w.env.dd.root(), &w.env.dd.tmp_dir()).unwrap();
    let r = pair(&w, &me, "self", &w.code).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert!(
        String::from_utf8_lossy(&r.body).contains("own"),
        "{:?}",
        String::from_utf8_lossy(&r.body)
    );
    let repo = Repo::open(&w.env.dd).unwrap();
    assert_eq!(repo.list_peers().unwrap().len(), 0);
    let bob = NodeKey::generate();
    assert_eq!(pair(&w, &bob, "bob", &w.code).await.status, StatusCode::OK);
}

/// Paired and bound, as `stemma peer add` leaves two nodes.
async fn paired(w: &World) -> NodeKey {
    let bob = NodeKey::generate();
    assert_eq!(pair(w, &bob, "bob", &w.code).await.status, StatusCode::OK);
    let r = call(
        &w.env,
        &bob,
        "POST",
        "/api/peer/bind",
        Some(json!(bob.binding())),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    bob
}

#[tokio::test]
async fn a_paired_node_sees_only_what_it_was_granted() {
    let w = world();
    let bob = paired(&w).await;
    let r = call(&w.env, &bob, "GET", "/api/peer/hello", None).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.json()["you"], "bob");
    assert_eq!(
        r.json()["projects"],
        json!([]),
        "nothing is shared by default"
    );

    {
        let mut repo = Repo::open(&w.env.dd).unwrap();
        repo.allow_peer("bob", "album").unwrap();
        // Between two people's nodes cloning starts off, which hides what was granted.
        let r = call(&w.env, &bob, "GET", "/api/peer/hello", None).await;
        assert_eq!(r.json()["projects"], json!([]));
        assert_eq!(
            call(
                &w.env,
                &bob,
                "GET",
                &format!(
                    "/api/peer/projects/{}/refs",
                    repo.project_uid("album").unwrap()
                ),
                None
            )
            .await
            .status,
            StatusCode::NOT_FOUND
        );
        repo.set_peer_cloning("bob", Some(true)).unwrap();
    }
    let r = call(&w.env, &bob, "GET", "/api/peer/hello", None).await;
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
    let r = call(&w.env, &bob, "GET", "/api/peer/hello", None).await;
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
    let stranger = NodeKey::generate();
    let r = call(&w.env, &stranger, "GET", "/api/peer/hello", None).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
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
                (HDR_BODY, "00".into()),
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
    let h = bob.sign_request("GET", "/api/peer/hello", b"", now(), &to(&w.env));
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
        let h = bob.sign_request("GET", "/api/peer/hello", b"", ts, &to(&w.env));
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
    let h = bob.sign_request("GET", "/api/peer/hello?x=1", b"", now(), &to(&w.env));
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
    let mut h = bob.sign_request("GET", "/api/peer/hello", b"", now(), &to(&w.env));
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
        call(&w.env, &bob, "GET", "/api/peer/hello", None)
            .await
            .status,
        StatusCode::OK
    );
    Repo::open(&w.env.dd).unwrap().remove_peer("bob").unwrap();
    assert_eq!(
        call(&w.env, &bob, "GET", "/api/peer/hello", None)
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
        last = call(&w.env, &stranger, "GET", "/api/peer/hello", None)
            .await
            .status;
        if last == StatusCode::TOO_MANY_REQUESTS {
            break;
        }
    }
    assert_eq!(last, StatusCode::TOO_MANY_REQUESTS);
}

#[tokio::test]
async fn bad_requests_from_an_address_do_not_lock_out_the_paired_node_there() {
    let w = world();
    let bob = paired(&w).await;
    let me = to(&w.env);
    let uri = "/api/peer/hello";
    let bare = || send(&w.env.app, Method::GET, uri, Req::default());
    // Bob's name on a signature Bob never made.
    let mut forged = NodeKey::generate().sign_request("GET", uri, b"", now(), &me);
    forged.node = bob.public_hex();
    for _ in 0..12 {
        bare().await;
        send(&w.env.app, Method::GET, uri, with_headers(&forged, None)).await;
    }
    assert_eq!(bare().await.status, StatusCode::TOO_MANY_REQUESTS);
    let r = send(&w.env.app, Method::GET, uri, with_headers(&forged, None)).await;
    assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS);

    let good = bob.sign_request("GET", uri, b"", now(), &me);
    let r = send(&w.env.app, Method::GET, uri, with_headers(&good, None)).await;
    assert_eq!(r.status, StatusCode::OK, "bob signs correctly");
    // The same request again is a replay, and bob getting through forgives nobody.
    let r = send(&w.env.app, Method::GET, uri, with_headers(&good, None)).await;
    assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(bare().await.status, StatusCode::TOO_MANY_REQUESTS);
}

struct Shared {
    env: Env,
    bob: NodeKey,
    album_uid: String,
    album_head: String,
    album_manifest: String,
    album_chunk: String,
    secret_head: String,
    secret_chunk: String,
}

/// Two projects with content; Bob is paired and allowed `album` only.
async fn shared() -> Shared {
    let mut code = String::new();
    let env = env_with(|r| {
        let files = [("a.bin", pseudo_random(1_500_000, 3))];
        commit_samples(r, "album", &files);
        commit_samples(r, "secret", &[("s.bin", pseudo_random(900_000, 4))]);
        code = r.create_peer_invite().unwrap();
    });
    let w = World { env, code };
    let bob = paired(&w).await;
    let mut repo = Repo::open(&w.env.dd).unwrap();
    repo.set_peer_cloning("bob", Some(true)).unwrap();
    repo.allow_peer("bob", "album").unwrap();
    let info = |name: &str| {
        let pid = repo.project_id(name).unwrap();
        let head = repo.line_head(pid, "main").unwrap().unwrap();
        let m = repo.manifest_of(&head).unwrap();
        let chunk = m.entries()[0].chunks[0].to_hex();
        (
            repo.project_uid(name).unwrap(),
            head.to_hex(),
            repo.snapshot(&head).unwrap().snapshot.manifest_id.to_hex(),
            chunk,
        )
    };
    let (album_uid, album_head, album_manifest, album_chunk) = info("album");
    let (_, secret_head, _, secret_chunk) = info("secret");
    Shared {
        env: w.env,
        bob,
        album_uid,
        album_head,
        album_manifest,
        album_chunk,
        secret_head,
        secret_chunk,
    }
}

#[tokio::test]
async fn refs_and_since_describe_only_shared_projects() {
    let s = shared().await;
    let r = call(
        &s.env,
        &s.bob,
        "GET",
        &format!("/api/peer/projects/{}/refs", s.album_uid),
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.json()["lines"][0]["name"], "main");
    assert_eq!(r.json()["lines"][0]["head"], s.album_head);

    let uri = format!("/api/peer/projects/{}/since", s.album_uid);
    let r = call(&s.env, &s.bob, "POST", &uri, Some(json!({ "have": [] }))).await;
    assert_eq!(r.json()["snapshots"], json!([s.album_head]));
    let r = call(
        &s.env,
        &s.bob,
        "POST",
        &uri,
        Some(json!({ "have": [s.album_head] })),
    )
    .await;
    assert_eq!(r.json()["snapshots"], json!([]), "nothing new");

    let secret_uid = Repo::open(&s.env.dd)
        .unwrap()
        .project_uid("secret")
        .unwrap();
    for uri in [
        format!("/api/peer/projects/{secret_uid}/refs"),
        format!("/api/peer/projects/{}/refs", "0".repeat(32)),
    ] {
        let r = call(&s.env, &s.bob, "GET", &uri, None).await;
        assert_eq!(r.status, StatusCode::NOT_FOUND, "{uri}");
    }
}

#[tokio::test]
async fn objects_are_served_only_for_shared_snapshots() {
    let s = shared().await;
    let obj = |hash: &str, snap: &str| {
        format!(
            "/api/peer/projects/{}/objects/{hash}?in={snap}",
            s.album_uid
        )
    };
    for id in [&s.album_head, &s.album_manifest, &s.album_chunk] {
        let r = call(&s.env, &s.bob, "GET", &obj(id, &s.album_head), None).await;
        assert_eq!(r.status, StatusCode::OK, "{id}");
        assert_eq!(crate::model::Hash::of(&r.body).to_hex(), *id);
    }
    // A chunk of the other project, named through the shared one: not part of that manifest.
    let r = call(
        &s.env,
        &s.bob,
        "GET",
        &obj(&s.secret_chunk, &s.album_head),
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    // Naming the unshared project's snapshot as the reason doesn't help either.
    let r = call(
        &s.env,
        &s.bob,
        "GET",
        &obj(&s.secret_chunk, &s.secret_head),
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    let r = call(
        &s.env,
        &s.bob,
        "GET",
        &obj(&s.secret_head, &s.secret_head),
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    let r = call(&s.env, &s.bob, "GET", &obj("nothex", &s.album_head), None).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn objects_support_range_requests() {
    let s = shared().await;
    let uri = format!(
        "/api/peer/projects/{}/objects/{}?in={}",
        s.album_uid, s.album_chunk, s.album_head
    );
    let full = call(&s.env, &s.bob, "GET", &uri, None).await.body;
    let h = s.bob.sign_request("GET", &uri, b"", now(), &to(&s.env));
    let mut req = with_headers(&h, None);
    req.extra.push(("range", "bytes=10-19".to_owned()));
    let r = send(&s.env.app, Method::GET, &uri, req).await;
    assert_eq!(r.status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(r.body, full[10..20]);
    assert_eq!(
        r.header("content-range"),
        format!("bytes 10-19/{}", full.len())
    );
}

#[tokio::test]
async fn revoking_a_grant_stops_object_access_at_once() {
    let s = shared().await;
    let uri = format!(
        "/api/peer/projects/{}/objects/{}?in={}",
        s.album_uid, s.album_chunk, s.album_head
    );
    assert_eq!(
        call(&s.env, &s.bob, "GET", &uri, None).await.status,
        StatusCode::OK
    );
    Repo::open(&s.env.dd)
        .unwrap()
        .deny_peer("bob", "album")
        .unwrap();
    assert_eq!(
        call(&s.env, &s.bob, "GET", &uri, None).await.status,
        StatusCode::NOT_FOUND
    );
}

fn mirror_env() -> Env {
    use crate::model::{Manifest, ManifestEntry};
    use crate::store::ingest_reader;
    env_with(|r| {
        r.create_project("album").unwrap();
        let pid = r.project_id("album").unwrap();
        fn head(
            r: &mut Repo,
            pid: crate::repo::ProjectId,
            bytes: &[u8],
            msg: &str,
        ) -> crate::model::Hash {
            let rec = ingest_reader(r.blobs(), bytes).unwrap();
            let m = Manifest::new(vec![ManifestEntry {
                path: "a.txt".into(),
                size: rec.size,
                executable: false,
                file_hash: rec.file_hash,
                chunks: rec.chunks,
            }])
            .unwrap();
            r.commit(pid, "main", &m, by("alex", msg)).unwrap()
        }
        let v1 = head(r, pid, b"one", "v1");
        r.fork_line(pid, "main", "old").unwrap();
        let v2 = head(r, pid, b"two", "v2");
        r.add_peer(
            "alice",
            &PubKey::for_test(&"ab".repeat(32)),
            Some("http://127.0.0.1:1"),
        )
        .unwrap();
        let key = PubKey::for_test(&"ab".repeat(32));
        // alice's main is behind ours, her `old` is ahead of our `old`, `feat` is new to us.
        r.set_mirror_line(pid, "main@alice", "main", &key, &v1)
            .unwrap();
        r.set_mirror_line(pid, "old@alice", "old", &key, &v2)
            .unwrap();
        r.set_mirror_line(pid, "feat@alice", "feat", &key, &v2)
            .unwrap();
    })
}

#[tokio::test]
async fn the_project_page_data_says_how_each_copied_line_compares() {
    let e = mirror_env();
    let (tok, _csrf) = e.admin().await;
    let r = get(&e.app, "/api/projects/album", &tok).await;
    assert_eq!(r.status, StatusCode::OK);
    let lines = r.json()["lines"].clone();
    let find = |n: &str| {
        lines
            .as_array()
            .unwrap()
            .iter()
            .find(|l| l["name"] == n)
            .unwrap()
            .clone()
    };
    assert_eq!(
        find("main")["remote"],
        Value::Null,
        "own lines carry no remote info"
    );
    let m = find("main@alice")["remote"].clone();
    assert_eq!(
        (m["state"].as_str(), m["peer"].as_str(), m["local"].as_str()),
        (Some("ahead"), Some("alice"), Some("main"))
    );
    assert_eq!(find("old@alice")["remote"]["state"], "fast_forward");
    assert_eq!(find("feat@alice")["remote"]["state"], "new");
    assert_eq!(find("feat@alice")["remote"]["local"], Value::Null);
}

#[tokio::test]
async fn a_copied_line_can_be_fast_forwarded_with_the_ordinary_merge() {
    let e = mirror_env();
    let (tok, csrf) = e.admin().await;
    let r = post(
        &e.app,
        "/api/projects/album/merge",
        &tok,
        &csrf,
        json!({ "from": "old@alice", "into": "old" }),
    )
    .await;
    assert_eq!(
        r.status,
        StatusCode::OK,
        "{:?}",
        String::from_utf8_lossy(&r.body)
    );
    assert_eq!(r.json()["fast_forward"], true);
    let d = get(&e.app, "/api/projects/album", &tok).await.json();
    let st = d["lines"]
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["name"] == "old@alice")
        .unwrap()["remote"]["state"]
        .clone();
    assert_eq!(st, "in_sync");
    let r = post(
        &e.app,
        "/api/projects/album/merge",
        &tok,
        &csrf,
        json!({ "from": "main", "into": "feat@alice" }),
    )
    .await;
    assert_ne!(r.status, StatusCode::OK);
}

#[tokio::test]
async fn sync_now_needs_a_peer_to_sync_with_and_editor_rights() {
    let e = mirror_env();
    let (tok, csrf) = e.admin().await;
    let s = get(&e.app, "/api/projects/album/peer-sync", &tok).await;
    assert_eq!(s.json()["available"], true);
    assert_eq!(s.json()["running"], false);
    post(
        &e.app,
        "/api/projects",
        &tok,
        &csrf,
        json!({ "name": "plain" }),
    )
    .await;
    let r = post(
        &e.app,
        "/api/projects/plain/peer-sync",
        &tok,
        &csrf,
        json!({}),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    let s = get(&e.app, "/api/projects/plain/peer-sync", &tok).await;
    assert_eq!(s.json()["available"], false);
    let r = send(
        &e.app,
        Method::POST,
        "/api/projects/album/peer-sync",
        Req::default(),
    )
    .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn signatures_are_served_only_for_shared_snapshots() {
    let s = shared().await;
    let uri = |uid: &str| format!("/api/peer/projects/{uid}/signatures");
    let body = json!({ "snapshots": [s.album_head, s.secret_head] });
    let r = call(
        &s.env,
        &s.bob,
        "POST",
        &uri(&s.album_uid),
        Some(body.clone()),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    let sigs = r.json()["signatures"].as_array().unwrap().clone();
    assert_eq!(sigs.len(), 1);
    assert_eq!(sigs[0]["snapshot"], s.album_head);
    let key = Repo::open(&s.env.dd).unwrap().node_pubkey();
    assert_eq!(sigs[0]["signer"], *key);
    assert!(crate::identity::verify_snapshot(
        &key,
        &s.album_head,
        sigs[0]["sig"].as_str().unwrap()
    )
    .is_ok());
    let secret_uid = Repo::open(&s.env.dd)
        .unwrap()
        .project_uid("secret")
        .unwrap();
    let r = call(&s.env, &s.bob, "POST", &uri(&secret_uid), Some(body)).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    let many: Vec<String> = (0..1001).map(|_| s.album_head.clone()).collect();
    let r = call(
        &s.env,
        &s.bob,
        "POST",
        &uri(&s.album_uid),
        Some(json!({ "snapshots": many })),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn the_log_says_who_vouches_for_each_version() {
    let e = mirror_env();
    let (tok, _csrf) = e.admin().await;
    let r = get(&e.app, "/api/projects/album/log?line=main", &tok).await;
    for snap in r.json()["snapshots"].as_array().unwrap() {
        assert_eq!(snap["signature"]["state"], "this_node");
    }
    // Versions that arrived from elsewhere: one signed by a key nobody has paired with, one
    // signed by nobody. Both are labelled; neither is hidden or refused.
    let stranger = NodeKey::generate();
    {
        let mut repo = Repo::open(&e.dd).unwrap();
        let pid = repo.project_id("album").unwrap();
        let head = repo.line_head(pid, "main").unwrap().unwrap();
        let manifest_id = repo.snapshot(&head).unwrap().snapshot.manifest_id;
        let mk = |msg: &str| crate::model::Snapshot {
            manifest_id,
            parents: vec![],
            author: "elsewhere".into(),
            timestamp: 5,
            message: msg.into(),
        };
        let (signed, unsigned) = (mk("signed by a stranger"), mk("unsigned"));
        let (sid, uid) = (signed.id(), unsigned.id());
        repo.import_snapshots(pid, &[(sid, signed), (uid, unsigned)])
            .unwrap();
        repo.import_signatures(&[(
            sid,
            stranger.public_hex(),
            stranger.sign_snapshot(&sid.to_hex()),
        )])
        .unwrap();
        let key = PubKey::for_test(&"ab".repeat(32));
        repo.set_mirror_line(pid, "s@alice", "s", &key, &sid)
            .unwrap();
        repo.set_mirror_line(pid, "u@alice", "u", &key, &uid)
            .unwrap();
    }
    let r = get(&e.app, "/api/projects/album/log?line=s@alice", &tok).await;
    let sig = r.json()["snapshots"][0]["signature"].clone();
    assert_eq!(sig["state"], "unknown_key");
    assert_eq!(
        sig["fingerprint"],
        crate::identity::fingerprint(&stranger.public_key())
    );
    let r = get(&e.app, "/api/projects/album/log?line=u@alice", &tok).await;
    assert_eq!(r.json()["snapshots"][0]["signature"]["state"], "unsigned");
}

#[tokio::test]
async fn labels_and_notes_are_served_only_for_shared_projects_and_never_favorites() {
    let s = shared().await;
    let file = {
        let mut repo = Repo::open(&s.env.dd).unwrap();
        let mut file = None;
        for name in ["album", "secret"] {
            let pid = repo.project_id(name).unwrap();
            let head = repo.line_head(pid, "main").unwrap().unwrap();
            let f = repo.manifest_of(&head).unwrap().entries()[0].file_hash;
            repo.set_label(pid, &f, Some("green"), "alex").unwrap();
            repo.add_note(
                pid,
                &f,
                UserId::for_test(1),
                "alex",
                &format!("about {name}"),
            )
            .unwrap();
            repo.set_favorite(pid, UserId::for_test(1), &f, true)
                .unwrap();
            if name == "album" {
                file = Some(f);
            }
        }
        file.unwrap()
    };
    let r = call(
        &s.env,
        &s.bob,
        "GET",
        &format!("/api/peer/projects/{}/filemeta", s.album_uid),
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    let body = r.json();
    assert_eq!(body["labels"][0]["hash"], file.to_hex());
    assert_eq!(body["labels"][0]["color"], "green");
    assert_eq!(body["notes"].as_array().unwrap().len(), 1);
    assert_eq!(body["notes"][0]["text"], "about album");
    assert!(body.get("favorites").is_none());
    assert!(!String::from_utf8_lossy(&r.body).contains("about secret"));

    let secret_uid = Repo::open(&s.env.dd)
        .unwrap()
        .project_uid("secret")
        .unwrap();
    let r = call(
        &s.env,
        &s.bob,
        "GET",
        &format!("/api/peer/projects/{secret_uid}/filemeta"),
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn waveform_comments_go_only_to_a_peer_that_asks_for_them() {
    let s = shared().await;
    {
        let mut repo = Repo::open(&s.env.dd).unwrap();
        let pid = repo.project_id("album").unwrap();
        let head = repo.line_head(pid, "main").unwrap().unwrap();
        let f = repo.manifest_of(&head).unwrap().entries()[0].file_hash;
        repo.add_note(pid, &f, UserId::for_test(1), "alex", "an ordinary note")
            .unwrap();
        let c = repo
            .add_comment(
                pid,
                &f,
                UserId::for_test(1),
                "alex",
                "at half a minute",
                Some(30_000),
                None,
            )
            .unwrap();
        repo.add_comment(
            pid,
            &f,
            UserId::for_test(1),
            "alex",
            "a reply",
            None,
            Some(&c.id),
        )
        .unwrap();
    }
    let path = format!("/api/peer/projects/{}/filemeta", s.album_uid);
    let plain = call(&s.env, &s.bob, "GET", &path, None).await.json();
    assert_eq!(plain["notes"].as_array().unwrap().len(), 1);
    assert_eq!(plain["notes"][0]["text"], "an ordinary note");
    let asked = call(&s.env, &s.bob, "GET", &format!("{path}?comments=1"), None)
        .await
        .json();
    let notes = asked["notes"].as_array().unwrap();
    assert_eq!(notes.len(), 3);
    assert!(notes.iter().any(|n| n["at_ms"] == 30_000));
    assert!(notes.iter().any(|n| n["parent"].is_string()));
}

#[tokio::test]
async fn a_picture_is_served_whole_only_for_shared_projects() {
    let s = shared().await;
    let png = b"\x89PNG\r\n\x1a\nalbum cover".to_vec();
    let secret_uid = {
        let mut repo = Repo::open(&s.env.dd).unwrap();
        let album = repo.project_id("album").unwrap();
        repo.reroll_plate(album).unwrap();
        repo.set_cover(album, &png).unwrap();
        let secret = repo.project_id("secret").unwrap();
        repo.set_cover(secret, b"\x89PNG\r\n\x1a\nsecret").unwrap();
        repo.project_uid("secret").unwrap()
    };
    let r = call(
        &s.env,
        &s.bob,
        "GET",
        &format!("/api/peer/projects/{}/picture", s.album_uid),
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    let got: crate::repo::Picture = serde_json::from_slice(&r.body).unwrap();
    assert_eq!(got.plate_roll, 1);
    assert_eq!(got.version, 3);
    assert_eq!(got.cover.as_deref(), Some(png.as_slice()));
    assert_eq!(
        r.json()["cover"]["hash"],
        crate::model::Hash::of(&png).to_hex()
    );

    let r = call(
        &s.env,
        &s.bob,
        "GET",
        &format!("/api/peer/projects/{secret_uid}/picture"),
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    assert!(!String::from_utf8_lossy(&r.body).contains("cover"));
}

async fn pushing_world() -> (World, NodeKey, String) {
    let w = world();
    let bob = paired(&w).await;
    let uid = Repo::open(&w.env.dd).unwrap().project_uid("album").unwrap();
    (w, bob, uid)
}

async fn put_obj(w: &World, key: &NodeKey, uid: &str, id: &str, kind: &str, data: &[u8]) -> Reply {
    let uri = format!("/api/peer/projects/{uid}/push/objects/{id}?kind={kind}");
    let h = key.sign_request("PUT", &uri, data, now(), &to(&w.env));
    send(
        &w.env.app,
        Method::PUT,
        &uri,
        Req {
            raw: Some(data.to_vec()),
            ..with_headers(&h, None)
        },
    )
    .await
}

#[tokio::test]
async fn push_endpoints_look_nonexistent_until_a_push_grant_is_given() {
    let (w, bob, uid) = pushing_world().await;
    Repo::open(&w.env.dd)
        .unwrap()
        .allow_peer("bob", "album")
        .unwrap();
    let have = format!("/api/peer/projects/{uid}/push/have");
    let r = call(
        &w.env,
        &bob,
        "POST",
        &have,
        Some(json!({"snapshots": [], "chunks": []})),
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    let id = crate::model::Hash::of(b"x").to_hex();
    assert_eq!(
        put_obj(&w, &bob, &uid, &id, "chunk", b"x").await.status,
        StatusCode::NOT_FOUND
    );
    let fin = format!("/api/peer/projects/{uid}/push/finish");
    let r = call(
        &w.env,
        &bob,
        "POST",
        &fin,
        Some(json!({"snapshots": [], "lines": []})),
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);

    Repo::open(&w.env.dd)
        .unwrap()
        .allow_push("bob", "album")
        .unwrap();
    let r = call(
        &w.env,
        &bob,
        "POST",
        &have,
        Some(json!({"snapshots": [], "chunks": [id]})),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.json()["chunks"], json!([id]), "the chunk is missing here");
    let r = call(&w.env, &bob, "GET", "/api/peer/hello", None).await;
    assert_eq!(r.json()["push"][0]["name"], "album");
}

#[tokio::test]
async fn pushed_objects_are_checked_against_their_id_and_kind() {
    let (w, bob, uid) = pushing_world().await;
    Repo::open(&w.env.dd)
        .unwrap()
        .allow_push("bob", "album")
        .unwrap();
    let id = crate::model::Hash::of(b"hello").to_hex();
    let r = put_obj(&w, &bob, &uid, &id, "chunk", b"hellO").await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert_eq!(
        put_obj(&w, &bob, &uid, &id, "snapshot", b"hello")
            .await
            .status,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        put_obj(&w, &bob, &uid, &id, "wat", b"hello").await.status,
        StatusCode::BAD_REQUEST
    );
    let r = put_obj(&w, &bob, &uid, &id, "chunk", b"hello").await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.json()["stored"], true);
    let r = put_obj(&w, &bob, &uid, &id, "chunk", b"hello").await;
    assert_eq!(r.json()["stored"], false, "already held");
    let repo = Repo::open(&w.env.dd).unwrap();
    assert_eq!(repo.blobs().get(&id.parse().unwrap()).unwrap(), b"hello");
}

#[tokio::test]
async fn pushes_past_the_storage_limit_are_refused_with_507() {
    let (w, bob, uid) = pushing_world().await;
    Repo::open(&w.env.dd)
        .unwrap()
        .allow_push("bob", "album")
        .unwrap();
    let (tok, csrf) = w.env.admin().await;
    let r = post(
        &w.env.app,
        "/api/storage/limit",
        &tok,
        &csrf,
        json!({"limit_bytes": 10}),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    let data = vec![7u8; 4096];
    let id = crate::model::Hash::of(&data).to_hex();
    let r = put_obj(&w, &bob, &uid, &id, "chunk", &data).await;
    assert_eq!(
        r.status,
        StatusCode::INSUFFICIENT_STORAGE,
        "{:?}",
        String::from_utf8_lossy(&r.body)
    );
    assert!(r.json()["error"].as_str().unwrap().contains("limit"));
    let repo = Repo::open(&w.env.dd).unwrap();
    assert!(
        !repo.blobs().has(&id.parse().unwrap()).unwrap(),
        "nothing was stored"
    );
    let have = format!("/api/peer/projects/{uid}/push/have");
    let r = call(
        &w.env,
        &bob,
        "POST",
        &have,
        Some(json!({"snapshots": [], "chunks": []})),
    )
    .await;
    assert_eq!(
        r.json()["room"],
        10,
        "the empty store has the whole 10-byte limit left"
    );
}

#[tokio::test]
async fn only_paired_nodes_may_send_large_bodies() {
    let (w, _bob, uid) = pushing_world().await;
    let stranger = NodeKey::generate();
    let id = crate::model::Hash::of(b"x").to_hex();
    let r = put_obj(&w, &stranger, &uid, &id, "manifest", b"x").await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    let fin = format!("/api/peer/projects/{uid}/push/finish");
    let r = call(
        &w.env,
        &stranger,
        "POST",
        &fin,
        Some(json!({"snapshots": [], "lines": []})),
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn a_request_signed_for_another_node_is_refused() {
    let w = world();
    let bob = paired(&w).await;
    let other_node = NodeKey::generate().public_key();
    let h = bob.sign_request("GET", "/api/peer/hello", b"", now(), &other_node);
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
async fn a_body_other_than_the_signed_one_is_refused() {
    let w = world();
    let bob = paired(&w).await;
    let uri = "/api/peer/projects/none/since";
    let signed = json!({ "have": [] });
    let h = bob.sign_request(
        "POST",
        uri,
        signed.to_string().as_bytes(),
        now(),
        &to(&w.env),
    );
    let r = send(
        &w.env.app,
        Method::POST,
        uri,
        with_headers(&h, Some(json!({ "have": ["changed"] }))),
    )
    .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
}

/// A push whose body never finishes arriving, signed by `signer` while claiming to be `claimed`.
async fn answer_to_endless_body(w: &World, signer: &NodeKey, claimed: &str) -> StatusCode {
    use tower::ServiceExt;
    let id = "ab".repeat(32);
    let uri = format!("/api/peer/projects/none/push/objects/{id}?kind=manifest");
    let h = signer.sign_request("PUT", &uri, b"anything", now(), &to(&w.env));
    let endless = tokio_stream::pending::<Result<axum::body::Bytes, std::io::Error>>();
    let req = axum::http::Request::builder()
        .method(Method::PUT)
        .uri(&uri)
        .header("host", "localhost")
        .header(HDR_NODE, claimed)
        .header(HDR_TS, h.ts.to_string())
        .header(HDR_NONCE, &h.nonce)
        .header(HDR_BODY, &h.body)
        .header(HDR_SIG, &h.sig)
        .body(axum::body::Body::from_stream(endless))
        .unwrap();
    let answered = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        w.env.app.clone().oneshot(req),
    )
    .await
    .expect("the server waited for the body of a request it should have refused");
    answered.unwrap().status()
}

#[tokio::test]
async fn nobody_can_make_this_node_read_a_body_before_proving_who_they_are() {
    let w = world();
    let bob = paired(&w).await;
    // Someone who knows Bob's public key, but cannot sign as him.
    let forger = NodeKey::generate();
    assert_eq!(
        answer_to_endless_body(&w, &forger, &bob.public_key()).await,
        StatusCode::UNAUTHORIZED
    );
    let stranger = NodeKey::generate();
    assert_eq!(
        answer_to_endless_body(&w, &stranger, &stranger.public_key()).await,
        StatusCode::FORBIDDEN
    );
}

/// Loopback never replaces a real address.
#[tokio::test]
async fn a_paired_node_tells_us_where_it_can_be_reached() {
    let w = world();
    let bob = paired(&w).await;
    let url_of_bob = || {
        Repo::open(&w.env.dd)
            .unwrap()
            .peer_by_name("bob")
            .unwrap()
            .url
    };
    assert_eq!(url_of_bob(), None, "joined without an address");

    async fn say(w: &World, bob: &NodeKey, addresses: Value) -> Reply {
        call(
            &w.env,
            bob,
            "POST",
            "/api/peer/addresses",
            Some(json!({ "addresses": addresses })),
        )
        .await
    }
    let r = say(
        &w,
        &bob,
        json!(["http://localhost:8080", "https://scotty.tail1234.ts.net"]),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.json());
    assert_eq!(
        url_of_bob().as_deref(),
        Some("https://scotty.tail1234.ts.net")
    );

    say(&w, &bob, json!(["http://127.0.0.1:9000"])).await;
    assert_eq!(
        url_of_bob().as_deref(),
        Some("https://scotty.tail1234.ts.net")
    );

    let eve = NodeKey::generate();
    let r = call(
        &w.env,
        &eve,
        "POST",
        "/api/peer/addresses",
        Some(json!({ "addresses": ["https://evil.example.com"] })),
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert_eq!(
        url_of_bob().as_deref(),
        Some("https://scotty.tail1234.ts.net")
    );
}

#[tokio::test]
async fn a_paired_node_signs_out_only_the_people_it_vouched_for() {
    let w = world();
    let bob = paired(&w).await;
    let other = NodeKey::generate();
    let (mine, theirs) = {
        let mut r = Repo::open(&w.env.dd).unwrap();
        let (mine, _) = r
            .linked_user(&bob.public_key(), HomeUser::new(7), "alex", "bob")
            .unwrap();
        // Another node's account with the same id there is someone else.
        let (theirs, _) = r
            .linked_user(&other.public_key(), HomeUser::new(7), "alex", "carol")
            .unwrap();
        r.create_session(mine, "s-mine", u64::MAX / 2).unwrap();
        r.create_session(theirs, "s-theirs", u64::MAX / 2).unwrap();
        (mine, theirs)
    };
    let r = call(
        &w.env,
        &bob,
        "POST",
        "/api/peer/signout",
        Some(json!({ "user": 7 })),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.json());
    assert_eq!(r.json()["ended"], 1);
    let repo = Repo::open(&w.env.dd).unwrap();
    assert!(
        repo.session_user("s-mine").unwrap().is_none(),
        "bob's alex must sign in again"
    );
    let still = repo.session_user("s-theirs").unwrap();
    assert_eq!(
        still.map(|s| s.0),
        Some(theirs),
        "carol's alex is untouched"
    );
    assert!(
        repo.user_by_id(mine).unwrap().is_some(),
        "the account stays"
    );

    let r = call(
        &w.env,
        &other,
        "POST",
        "/api/peer/signout",
        Some(json!({ "user": 7 })),
    )
    .await;
    assert!(r.status.is_client_error());
    assert!(repo.session_user("s-theirs").unwrap().is_some());
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one scenario over a costly paired-node setup"
)]
async fn only_a_project_admin_chooses_which_nodes_may_clone_and_push() {
    let w = super::access_tests::world().await;
    {
        let mut r = Repo::open(&w.e.dd).unwrap();
        r.add_peer("bob", &PubKey::for_test(&"ab".repeat(32)), None)
            .unwrap();
        r.add_peer("carol", &PubKey::for_test(&"cd".repeat(32)), None)
            .unwrap();
        // One person's own node: cloning is on by default.
        r.set_peer_kind("carol", crate::repo::PeerKind::Same)
            .unwrap();
    }
    let uri = "/api/projects/shared/nodes/carol";
    for who in [&w.eddie, &w.vera] {
        let r = post(&w.e.app, uri, &who.0, &who.1, json!({"read": true})).await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{:?}", r.json());
    }
    let r = post(
        &w.e.app,
        uri,
        &w.olga.0,
        &w.olga.1,
        json!({"read": true, "push": true}),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.json());
    let r = post(&w.e.app, uri, &w.olga.0, &w.olga.1, json!({})).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);

    let node = |j: &Value, n: &str| {
        j["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|x| x["name"] == n)
            .cloned()
    };
    let owner_view = get(&w.e.app, "/api/projects/shared/nodes", &w.olga.0)
        .await
        .json();
    assert_eq!(owner_view["you"], "owner");
    let carol = node(&owner_view, "carol").unwrap();
    assert_eq!(
        (
            carol["may_read"].clone(),
            carol["may_push"].clone(),
            carol["kind"].clone()
        ),
        (json!(true), json!(true), json!("same"))
    );
    assert!(node(&owner_view, "bob").is_some());
    let viewer_view = get(&w.e.app, "/api/projects/shared/nodes", &w.vera.0)
        .await
        .json();
    assert!(node(&viewer_view, "carol").is_some());
    assert!(
        node(&viewer_view, "bob").is_none(),
        "an unrelated pairing is not shown"
    );
    assert_eq!(
        get(&w.e.app, "/api/projects/shared/nodes", &w.sam.0)
            .await
            .status,
        StatusCode::NOT_FOUND
    );

    // Between two people's nodes cloning is off, so reading is refused with a plain message;
    // pushing is separate, and taking things away always works.
    let r = post(
        &w.e.app,
        "/api/projects/shared/nodes/bob",
        &w.olga.0,
        &w.olga.1,
        json!({"read": true}),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert!(
        r.json()["error"]
            .as_str()
            .unwrap()
            .contains("cloning is off"),
        "{:?}",
        r.json()
    );
    let r = post(
        &w.e.app,
        "/api/projects/shared/nodes/bob",
        &w.olga.0,
        &w.olga.1,
        json!({"push": true}),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    let r = post(
        &w.e.app,
        "/api/projects/shared/nodes/bob",
        &w.olga.0,
        &w.olga.1,
        json!({"read": false, "push": false}),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    let r = post(
        &w.e.app,
        "/api/projects/shared/nodes/nobody",
        &w.olga.0,
        &w.olga.1,
        json!({"push": true}),
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn turning_cloning_off_keeps_the_grants_but_hides_the_project_from_that_node() {
    let w = world();
    let bob = paired(&w).await;
    let uid = {
        let mut r = Repo::open(&w.env.dd).unwrap();
        r.set_peer_cloning("bob", Some(true)).unwrap();
        r.allow_peer("bob", "album").unwrap();
        r.project_uid("album").unwrap()
    };
    let listed = |r: &Reply| r.json()["projects"].as_array().unwrap().len();
    let r = call(&w.env, &bob, "GET", "/api/peer/hello", None).await;
    assert_eq!(listed(&r), 1);
    assert_eq!(
        call(
            &w.env,
            &bob,
            "GET",
            &format!("/api/peer/projects/{uid}/refs"),
            None
        )
        .await
        .status,
        StatusCode::OK
    );

    Repo::open(&w.env.dd)
        .unwrap()
        .set_peer_cloning("bob", Some(false))
        .unwrap();
    let r = call(&w.env, &bob, "GET", "/api/peer/hello", None).await;
    assert_eq!(listed(&r), 0, "no longer listed");
    assert_eq!(
        call(
            &w.env,
            &bob,
            "GET",
            &format!("/api/peer/projects/{uid}/refs"),
            None
        )
        .await
        .status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        Repo::open(&w.env.dd)
            .unwrap()
            .peer_projects(
                Repo::open(&w.env.dd)
                    .unwrap()
                    .peer_by_name("bob")
                    .unwrap()
                    .id
            )
            .unwrap()
            .len(),
        1
    );
    Repo::open(&w.env.dd)
        .unwrap()
        .set_peer_cloning("bob", None)
        .unwrap();
    assert_eq!(
        listed(&call(&w.env, &bob, "GET", "/api/peer/hello", None).await),
        0,
        "a new pairing between two people is off"
    );
    Repo::open(&w.env.dd)
        .unwrap()
        .set_peer_kind("bob", crate::repo::PeerKind::Same)
        .unwrap();
    assert_eq!(
        listed(&call(&w.env, &bob, "GET", "/api/peer/hello", None).await),
        1,
        "and on between one person's nodes"
    );
}

#[tokio::test]
async fn a_peer_is_told_who_may_use_a_project_as_much_as_its_pairing_allows() {
    let w = super::access_tests::world().await;
    let uid = Repo::open(&w.e.dd).unwrap().project_uid("shared").unwrap();
    let bob = NodeKey::generate();
    let carol = NodeKey::generate();
    {
        let mut r = Repo::open(&w.e.dd).unwrap();
        r.add_bound_peer("bob", &bob, None).unwrap();
        r.add_bound_peer("carol", &carol, None).unwrap();
        r.set_peer_kind("carol", crate::repo::PeerKind::Same)
            .unwrap();
        for p in ["bob", "carol"] {
            r.set_peer_cloning(p, Some(true)).unwrap();
        }
        r.allow_peer("carol", "shared").unwrap();
    }
    let uri = format!("/api/peer/projects/{uid}/members");
    assert_eq!(
        call(&w.e, &bob, "GET", &uri, None).await.status,
        StatusCode::NOT_FOUND
    );
    Repo::open(&w.e.dd)
        .unwrap()
        .allow_peer("bob", "shared")
        .unwrap();

    let names = |r: &Reply| {
        let mut n: Vec<_> = r.json()["members"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| {
                (
                    m["name"].as_str().unwrap().to_owned(),
                    m["access"].as_str().unwrap().to_owned(),
                )
            })
            .collect();
        n.sort();
        n
    };
    let r = call(&w.e, &bob, "GET", &uri, None).await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.json());
    assert_eq!(
        names(&r),
        [
            ("alex".to_owned(), "owner".to_owned()),
            ("olga".to_owned(), "owner".to_owned())
        ]
    );
    let r = call(&w.e, &carol, "GET", &uri, None).await;
    assert_eq!(
        names(&r),
        [
            ("alex".to_owned(), "owner".to_owned()),
            ("eddie".to_owned(), "editor".to_owned()),
            ("olga".to_owned(), "owner".to_owned()),
            ("vera".to_owned(), "viewer".to_owned()),
        ]
    );
    // Each is named by its home node and the account id there, the same pair on every node.
    let first = &r.json()["members"][0];
    assert_eq!(first["home"].as_str().unwrap().len(), 64);
    assert!(first["user"].as_i64().is_some());
    Repo::open(&w.e.dd)
        .unwrap()
        .set_peer_cloning("carol", Some(false))
        .unwrap();
    assert_eq!(
        call(&w.e, &carol, "GET", &uri, None).await.status,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one scenario over a costly paired-node setup"
)]
async fn a_home_node_believes_only_its_own_fresh_agreement_for_the_node_showing_it() {
    use crate::identity::signin;
    let w = world();
    let bob = paired(&w).await;
    let home = NodeKey::load_or_create(w.env.dd.root(), &w.env.dd.tmp_dir()).unwrap();
    let kind = || {
        Repo::open(&w.env.dd)
            .unwrap()
            .peer_by_name("bob")
            .unwrap()
            .kind
    };
    let ask = |a: &signin::Assertion| {
        let text = signin::encode(a);
        let (w, bob) = (&w, &bob);
        async move {
            call(
                &w.env,
                bob,
                "POST",
                "/api/peer/same-account",
                Some(json!({ "assertion": text })),
            )
            .await
        }
    };
    let req = |purpose: Option<&str>, at: u64| {
        signin::request_for(&bob, &home.public_key(), "http://b.test", "n", at, purpose)
    };

    // Forged: signed by some other node's key while claiming to be the home node.
    let stranger = NodeKey::generate();
    let mut forged = signin::vouch(
        &stranger,
        &req(Some(signin::SAME_ACCOUNT), now()),
        HomeUser::new(1),
        "alex",
    )
    .unwrap();
    forged.home = home.public_hex();
    assert_eq!(ask(&forged).await.status, StatusCode::FORBIDDEN);
    // Stale: it was signed long ago.
    let stale = signin::vouch(
        &home,
        &req(Some(signin::SAME_ACCOUNT), now() - 10_000),
        HomeUser::new(1),
        "alex",
    )
    .unwrap();
    assert_eq!(ask(&stale).await.status, StatusCode::FORBIDDEN);
    // For another node: a third key's agreement, presented by bob.
    let carol = NodeKey::generate();
    let other = signin::vouch(
        &home,
        &signin::request_for(
            &carol,
            &home.public_key(),
            "http://c.test",
            "n",
            now(),
            Some(signin::SAME_ACCOUNT),
        ),
        HomeUser::new(1),
        "alex",
    )
    .unwrap();
    assert_eq!(ask(&other).await.status, StatusCode::FORBIDDEN);
    // A plain sign-in answer is not an agreement to pair.
    let plain = signin::vouch(&home, &req(None, now()), HomeUser::new(1), "alex").unwrap();
    assert_eq!(ask(&plain).await.status, StatusCode::FORBIDDEN);
    let r = call(
        &w.env,
        &bob,
        "POST",
        "/api/peer/same-account",
        Some(json!({ "assertion": "zz" })),
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    let r = call(
        &w.env,
        &bob,
        "POST",
        "/api/peer/same-account",
        Some(json!({})),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert_eq!(kind(), crate::repo::PeerKind::Other, "none of that counted");

    let good = signin::vouch(
        &home,
        &req(Some(signin::SAME_ACCOUNT), now()),
        HomeUser::new(1),
        "alex",
    )
    .unwrap();
    let r = ask(&good).await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.json());
    assert_eq!(kind(), crate::repo::PeerKind::Same);

    let r = call(
        &w.env,
        &bob,
        "POST",
        "/api/peer/same-account",
        Some(json!({ "kind": "other" })),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(kind(), crate::repo::PeerKind::Other);
    let nobody = NodeKey::generate();
    let r = call(
        &w.env,
        &nobody,
        "POST",
        "/api/peer/same-account",
        Some(json!({ "kind": "other" })),
    )
    .await;
    assert_ne!(r.status, StatusCode::OK);
}

#[tokio::test]
async fn a_pushed_chunk_and_file_list_may_be_larger_than_axums_default_body() {
    let (w, bob, uid) = pushing_world().await;
    Repo::open(&w.env.dd)
        .unwrap()
        .allow_push("bob", "album")
        .unwrap();
    // The largest chunk the store makes: a long silence never meets a cut point.
    let data = vec![0u8; 4 * 1024 * 1024];
    let id = crate::model::Hash::of(&data).to_hex();
    let r = put_obj(&w, &bob, &uid, &id, "chunk", &data).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body.len());

    // What closes a push of a long history: about 3 MB of version ids.
    let ids: Vec<String> = (0..45_000u32)
        .map(|i| crate::model::Hash::of(&i.to_le_bytes()).to_hex())
        .collect();
    let r = call(
        &w.env,
        &bob,
        "POST",
        &format!("/api/peer/projects/{uid}/push/finish"),
        Some(json!({"snapshots": ids, "lines": []})),
    )
    .await;
    assert_ne!(r.status, StatusCode::PAYLOAD_TOO_LARGE);
    assert!(r.json()["error"].as_str().is_some(), "read, then refused");
}
