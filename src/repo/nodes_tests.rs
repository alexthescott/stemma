//! Schema v26: pairing kind, the cloning switch, access that arrives from another node, and the
//! record of what other nodes removed.

use super::*;
use crate::db::MIGRATIONS;
use tempfile::TempDir;

const KEY_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const KEY_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

fn repo() -> (TempDir, Repo) {
    let dir = TempDir::new().unwrap();
    let dd = DataDir::init(&dir.path().join("store")).unwrap();
    let repo = Repo::open(&dd).unwrap().with_clock(|| 1_700_000_000);
    (dir, repo)
}

#[test]
fn v26_applies_to_a_v25_database_and_keeps_what_was_there() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("meta.db");
    let conn = rusqlite::Connection::open(&path).unwrap();
    for sql in &MIGRATIONS[..25] {
        conn.execute_batch(sql).unwrap();
    }
    conn.pragma_update(None, "user_version", 25).unwrap();
    conn.execute(
        "INSERT INTO peers (name, pubkey, created_at) VALUES ('old', ?1, 1)",
        [KEY_A],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO users (name, password_hash, created_at, role) VALUES ('u', 'x', 1, 'admin')",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO projects (name, created_at, uid) VALUES ('p', 1, 'uid')",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO project_members (project_id, user_id, role) VALUES (1, 1, 'owner')",
        [],
    )
    .unwrap();
    drop(conn);
    let conn = crate::db::open(&path).unwrap();
    let (kind, cloning): (String, Option<i64>) = conn
        .query_row("SELECT kind, cloning FROM peers", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .unwrap();
    assert_eq!((kind.as_str(), cloning), ("other", None));
    let via: Option<String> = conn
        .query_row("SELECT via_peer FROM project_members", [], |r| r.get(0))
        .unwrap();
    assert_eq!(via, None, "existing grants were made here");
    for table in ["project_member_claims", "peer_removals"] {
        conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| {
            r.get::<_, i64>(0)
        })
        .unwrap();
    }
}

#[test]
fn cloning_defaults_follow_the_kind_and_an_explicit_switch_wins() {
    let (_t, mut r) = repo();
    r.add_peer("bob", KEY_A, None).unwrap();
    assert!(!r.cloning_allowed("bob").unwrap(), "off between two people");
    r.set_peer_kind("bob", PeerKind::Same).unwrap();
    assert!(
        r.cloning_allowed("bob").unwrap(),
        "on for one person's nodes"
    );
    r.set_peer_cloning("bob", Some(false)).unwrap();
    assert!(!r.cloning_allowed("bob").unwrap());
    r.set_peer_kind("bob", PeerKind::Other).unwrap();
    r.set_peer_cloning("bob", Some(true)).unwrap();
    assert!(r.cloning_allowed("bob").unwrap());
    r.set_peer_cloning("bob", None).unwrap();
    assert!(
        !r.cloning_allowed("bob").unwrap(),
        "unset is the default again"
    );
    assert!(r.set_peer_cloning("nobody", None).is_err());
    assert!(r.set_peer_kind("nobody", PeerKind::Same).is_err());
    assert!(PeerKind::parse("sideways").is_err());
}

#[test]
fn a_person_is_their_home_node_and_account_id_never_a_name() {
    let (_t, mut r) = repo();
    let local = r
        .create_user_with_role("alex", "$argon2id$x", Role::Admin)
        .unwrap();
    let own = r.identity_of(local).unwrap();
    assert_eq!(own.1, local);
    assert_eq!(r.user_for_identity(&own.0, own.1).unwrap(), Some(local));
    let (vouched, _) = r.linked_user(KEY_A, 7, "alex", "macmini").unwrap();
    assert_eq!(r.identity_of(vouched).unwrap(), (KEY_A.to_owned(), 7));
    assert_eq!(r.user_for_identity(KEY_A, 7).unwrap(), Some(vouched));
    assert_eq!(r.user_for_identity(KEY_A, 8).unwrap(), None);
    assert_eq!(r.user_for_identity(KEY_B, 7).unwrap(), None);
    // A vouched account's id here is not mistaken for a local one.
    assert_eq!(r.user_for_identity(&own.0, vouched).unwrap(), None);
}

#[test]
fn carried_access_never_touches_grants_made_here_the_creator_or_the_last_owner() {
    let (_t, mut r) = repo();
    let admin = r
        .create_user_with_role("alex", "$argon2id$x", Role::Admin)
        .unwrap();
    let (guest, _) = r.linked_user(KEY_A, 7, "guest", "macmini").unwrap();
    let (other, _) = r.linked_user(KEY_A, 8, "other", "macmini").unwrap();
    let pid = r.create_project("album").unwrap();
    r.set_creator(pid, admin).unwrap();
    r.set_member_by_id(pid, admin, Access::Owner).unwrap();

    // A grant made here wins over what a peer says.
    r.set_member_by_id(pid, other, Access::Viewer).unwrap();
    assert!(!r.set_member_via(pid, other, Access::Editor, KEY_A).unwrap());
    assert_eq!(
        r.access(
            pid,
            Who {
                user_id: other,
                role: Role::Member
            }
        )
        .unwrap(),
        Access::Viewer
    );
    assert!(!r.remove_member_via(pid, other, KEY_A).unwrap());
    assert_eq!(
        r.access(
            pid,
            Who {
                user_id: other,
                role: Role::Member
            }
        )
        .unwrap(),
        Access::Viewer
    );

    // Carried access is added, changed and removed.
    assert!(r.set_member_via(pid, guest, Access::Editor, KEY_A).unwrap());
    assert_eq!(
        r.members_via(pid, KEY_A).unwrap(),
        [(guest, Access::Editor)]
    );
    assert!(r.set_member_via(pid, guest, Access::Viewer, KEY_A).unwrap());
    assert_eq!(
        r.access(
            pid,
            Who {
                user_id: guest,
                role: Role::Member
            }
        )
        .unwrap(),
        Access::Viewer
    );
    assert!(r.remove_member_via(pid, guest, KEY_A).unwrap());
    assert_eq!(
        r.access(
            pid,
            Who {
                user_id: guest,
                role: Role::Member
            }
        )
        .unwrap(),
        Access::None
    );

    // The creator is never lowered or removed, even if the grant is marked as carried.
    r.conn
        .execute(
            "UPDATE project_members SET via_peer = ?1 WHERE user_id = ?2",
            params![KEY_A, admin],
        )
        .unwrap();
    assert!(!r.set_member_via(pid, admin, Access::Viewer, KEY_A).unwrap());
    assert!(!r.remove_member_via(pid, admin, KEY_A).unwrap());
    assert_eq!(
        r.access(
            pid,
            Who {
                user_id: admin,
                role: Role::Admin
            }
        )
        .unwrap(),
        Access::Owner
    );

    // The last owner stays too.
    r.conn
        .execute("UPDATE projects SET created_by = NULL WHERE id = ?1", [pid])
        .unwrap();
    assert!(!r.remove_member_via(pid, admin, KEY_A).unwrap());
    assert_eq!(
        r.access(
            pid,
            Who {
                user_id: admin,
                role: Role::Admin
            }
        )
        .unwrap(),
        Access::Owner
    );
}

#[test]
fn access_waiting_for_a_person_arrives_the_first_time_they_sign_in() {
    let (_t, mut r) = repo();
    r.create_user_with_role("alex", "$argon2id$x", Role::Admin)
        .unwrap();
    let pid = r.create_project("album").unwrap();
    r.add_claim(pid, KEY_A, 7, "guest", Access::Editor, KEY_B)
        .unwrap();
    r.add_claim(pid, KEY_A, 7, "guest", Access::Viewer, KEY_B)
        .unwrap(); // replaces
    r.add_claim(pid, KEY_A, 9, "someone else", Access::Owner, KEY_B)
        .unwrap();
    assert_eq!(r.claims_via(pid, KEY_B).unwrap().len(), 2);
    let (id, _) = r.linked_user(KEY_A, 7, "guest", "macmini").unwrap();
    assert_eq!(
        r.access(
            pid,
            Who {
                user_id: id,
                role: Role::Member
            }
        )
        .unwrap(),
        Access::Viewer
    );
    assert_eq!(r.members_via(pid, KEY_B).unwrap(), [(id, Access::Viewer)]);
    assert_eq!(
        r.claims_via(pid, KEY_B).unwrap(),
        [(KEY_A.to_owned(), 9)],
        "only theirs was used"
    );
    // Signing in again changes nothing.
    r.linked_user(KEY_A, 7, "guest", "macmini").unwrap();
    assert_eq!(r.members_via(pid, KEY_B).unwrap().len(), 1);
}

#[test]
fn removals_are_recorded_once_and_dismissing_hides_but_keeps_them() {
    let (_t, mut r) = repo();
    let pid = r.create_project("album").unwrap();
    let rec = |r: &mut Repo| {
        r.record_removal(
            KEY_A,
            pid,
            RemovalEvent::LineDeleted {
                line: "demo",
                old_head: "h1",
            },
        )
        .unwrap()
    };
    assert!(rec(&mut r));
    assert!(!rec(&mut r), "the same event once");
    assert!(r
        .record_removal(KEY_A, pid, RemovalEvent::Unshared)
        .unwrap());
    assert!(!r
        .record_removal(KEY_A, pid, RemovalEvent::Unshared)
        .unwrap());
    let all = r.removals(pid, false).unwrap();
    assert_eq!(all.len(), 2);
    let id = all
        .iter()
        .find(|x| x.kind == RemovalKind::LineDeleted)
        .unwrap()
        .id;
    r.dismiss_removal(id).unwrap();
    assert_eq!(r.removals(pid, false).unwrap().len(), 1);
    assert_eq!(r.removals(pid, true).unwrap().len(), 2);
    assert!(!rec(&mut r), "a dismissed event is not raised again");
    assert!(r.dismiss_removal(9999).is_err());
}
