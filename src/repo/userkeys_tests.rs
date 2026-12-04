use super::*;
use crate::identity::userkey::attest;
use crate::identity::NodeKey;
use crate::model::ManifestEntry;
use crate::store::ingest_reader;
use tempfile::TempDir;

fn repo() -> (TempDir, Repo) {
    let dir = TempDir::new().unwrap();
    let dd = DataDir::init(&dir.path().join("store")).unwrap();
    let repo = Repo::open(&dd).unwrap().with_clock(|| 1_700_000_000);
    (dir, repo)
}

fn commit(r: &mut Repo, pid: ProjectId, text: &[u8]) -> Hash {
    let rec = ingest_reader(r.blobs(), text).unwrap();
    let m = Manifest::new(vec![ManifestEntry {
        path: "a.txt".into(),
        size: rec.size,
        executable: false,
        file_hash: rec.file_hash,
        chunks: rec.chunks,
    }])
    .unwrap();
    r.commit(
        pid,
        MAIN_LINE,
        &m,
        CommitInfo {
            author: "alex",
            message: "m",
        },
    )
    .unwrap()
}

#[test]
fn key_is_created_once_and_stored_only_sealed() {
    let (_d, mut r) = repo();
    r.create_user_with_role("sam", "$argon2id$x", Role::Member)
        .unwrap();
    assert_eq!(r.user_pubkey("sam").unwrap(), None);
    let pk = r.ensure_user_key("sam", "pw-one").unwrap();
    assert_eq!(
        r.ensure_user_key("sam", "other").unwrap(),
        pk,
        "second call keeps the key"
    );
    assert!(r.key_attested_by(&pk, &r.node_pubkey()).unwrap());
    let sealed: String = r
        .conn
        .query_row("SELECT key_sealed FROM users WHERE name = 'sam'", [], |x| {
            x.get(0)
        })
        .unwrap();
    assert!(
        sealed.starts_with("v2$"),
        "sealed form is stored, not the raw secret"
    );
    assert_eq!(r.unlock_user_key("sam", "pw-one").unwrap().public_hex(), pk);
    assert!(r.unlock_user_key("sam", "wrong").is_err());
}

#[test]
fn password_change_keeps_the_same_key() {
    let (_d, mut r) = repo();
    r.create_user_with_role("sam", "$argon2id$x", Role::Member)
        .unwrap();
    let pk = r.ensure_user_key("sam", "old-pw").unwrap();
    assert_eq!(r.rekey_user("sam", Some("old-pw"), "new-pw").unwrap(), pk);
    assert_eq!(r.unlock_user_key("sam", "new-pw").unwrap().public_hex(), pk);
    assert!(r.unlock_user_key("sam", "old-pw").is_err());
    assert!(r.rekey_user("sam", Some("nope"), "x").is_err());
}

#[test]
fn admin_reset_retires_the_old_key() {
    let (_d, mut r) = repo();
    r.create_user_with_role("sam", "$argon2id$x", Role::Member)
        .unwrap();
    let old = r.ensure_user_key("sam", "forgotten").unwrap();
    let new = r.rekey_user("sam", None, "fresh").unwrap();
    assert_ne!(old, new);
    let node = r.node_pubkey();
    assert!(
        !r.key_attested_by(&old, &node).unwrap(),
        "old key is revoked"
    );
    assert!(r.key_attested_by(&new, &node).unwrap());
    assert_eq!(r.user_pubkey("sam").unwrap(), Some(new));
}

#[test]
fn only_live_keys_of_this_node_can_sign() {
    let (_d, mut r) = repo();
    let pid = r.create_project("album").unwrap();
    let snap = commit(&mut r, pid, b"one");
    r.create_user_with_role("sam", "$argon2id$x", Role::Member)
        .unwrap();
    r.ensure_user_key("sam", "pw").unwrap();
    let sam = r.unlock_user_key("sam", "pw").unwrap();
    r.sign_as_user(&snap, &sam).unwrap();
    let sigs = r.signatures_of(&snap).unwrap();
    assert!(sigs.iter().any(|(signer, _)| *signer == sam.public_hex()));

    let stranger = crate::identity::userkey::UserKey::generate();
    assert!(r.sign_as_user(&snap, &stranger).is_err());
    r.rekey_user("sam", None, "pw2").unwrap();
    assert!(
        r.sign_as_user(&snap, &sam).is_err(),
        "retired key can't sign"
    );
}

#[test]
fn remote_delete_is_for_uploader_or_owner_only() {
    let (_d, mut r) = repo();
    let pid = r.create_project("album").unwrap();
    let snap = commit(&mut r, pid, b"one");
    r.create_user_with_role("owen", "$argon2id$x", Role::Member)
        .unwrap();
    r.create_user_with_role("sam", "$argon2id$x", Role::Member)
        .unwrap();
    r.ensure_user_key("owen", "pw").unwrap();
    r.ensure_user_key("sam", "pw").unwrap();
    let owen = r.unlock_user_key("owen", "pw").unwrap().public_hex();
    let sam_key = r.unlock_user_key("sam", "pw").unwrap();
    let sam = sam_key.public_hex();
    r.set_project_owner_key("album", &owen).unwrap();
    r.sign_as_user(&snap, &sam_key).unwrap();
    let node = r.node_pubkey();

    assert!(
        r.may_delete_remotely(&sam, &node, &snap).unwrap(),
        "uploader"
    );
    assert!(r.may_delete_remotely(&owen, &node, &snap).unwrap(), "owner");
    let other = crate::identity::userkey::UserKey::generate().public_hex();
    assert!(
        !r.may_delete_remotely(&other, &node, &snap).unwrap(),
        "stranger"
    );
    let elsewhere = NodeKey::generate().public_hex();
    assert!(!r.may_delete_remotely(&sam, &elsewhere, &snap).unwrap());
    r.rekey_user("sam", None, "pw2").unwrap();
    assert!(!r.may_delete_remotely(&sam, &node, &snap).unwrap());
}

#[test]
fn a_friends_user_key_is_accepted_only_with_their_attestation() {
    let (_d, mut r) = repo();
    let pid = r.create_project("album").unwrap();
    let friend = NodeKey::generate();
    let carla = crate::identity::userkey::UserKey::generate();
    let carla_pub = carla.public_hex();
    let good = attest(&friend, &carla_pub);
    assert!(r
        .import_user_key(&carla_pub, &friend.public_hex(), &"00".repeat(64))
        .is_err());
    r.import_user_key(&carla_pub, &friend.public_hex(), &good)
        .unwrap();

    // Carla's snapshot arrives from the friend's node with her signature.
    let snap = commit(&mut r, pid, b"from carla");
    r.import_signatures(&[(snap, carla_pub.clone(), carla.sign_snapshot(&snap.to_hex()))])
        .unwrap();
    let via = friend.public_hex();
    assert!(r.may_delete_remotely(&carla_pub, &via, &snap).unwrap());
    assert!(!r
        .may_delete_remotely(&carla_pub, &r.node_pubkey(), &snap)
        .unwrap());
}

#[test]
fn this_nodes_attestation_holds_only_with_its_ml_dsa_half() {
    let (_d, mut r) = repo();
    r.create_user_with_role("sam", "$argon2id$x", Role::Member)
        .unwrap();
    let pk = r.ensure_user_key("sam", "pw").unwrap();
    let node = r.node_pubkey();
    assert!(r.key_attested_by(&pk, &node).unwrap());
    // The Ed25519 attestation alone, as someone who could forge only that would leave it.
    r.conn
        .execute(
            "UPDATE user_keys SET attest_sig_pq = ?1 WHERE pubkey = ?2",
            params!["00".repeat(4627), pk],
        )
        .unwrap();
    assert!(!r.key_attested_by(&pk, &node).unwrap());
    r.conn
        .execute(
            "UPDATE user_keys SET attest_sig_pq = NULL WHERE pubkey = ?1",
            [&pk],
        )
        .unwrap();
    assert!(!r.key_attested_by(&pk, &node).unwrap());
}
