use super::*;
use crate::repo::testkit::{by, manifest};
use crate::repo::{DataDir, MAIN_LINE};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use tempfile::TempDir;

fn node(start: u64) -> (TempDir, Repo, Arc<AtomicU64>) {
    let dir = TempDir::new().unwrap();
    let dd = DataDir::init(&dir.path().join("store")).unwrap();
    let clock = Arc::new(AtomicU64::new(start));
    let c = clock.clone();
    let repo = Repo::open(&dd)
        .unwrap()
        .with_clock(move || c.load(Ordering::SeqCst));
    (dir, repo, clock)
}

fn new<'a>(snap: Hash, token: &'a str, expires_at: u64) -> NewShare<'a> {
    NewShare {
        token_hash: token,
        path: None,
        snapshot: snap,
        password_hash: "phc",
        expires_at,
        allow_download: false,
        created_by: "alex",
    }
}

fn project_with_a_version(r: &mut Repo) -> (ProjectId, Hash) {
    let p = r.create_project("song").unwrap();
    let m = manifest(r, &[("a.wav", b"sound")]);
    let snap = r.commit(p, MAIN_LINE, &m, by("alex", "one")).unwrap();
    (p, snap)
}

#[test]
fn links_are_off_until_the_project_turns_them_on() {
    let (_d, mut r, _) = node(1000);
    let (p, snap) = project_with_a_version(&mut r);
    assert!(r.create_share_link(p, &new(snap, "t1", 5000)).is_err());
    r.set_share_links(p, true).unwrap();
    r.create_share_link(p, &new(snap, "t1", 5000)).unwrap();
    assert!(r.share_link_by_token("t1").unwrap().is_some());
    r.set_share_links(p, false).unwrap();
    assert!(
        r.share_link_by_token("t1").unwrap().is_none(),
        "turning it off ends every link"
    );
}

#[test]
fn an_expiry_is_required_and_bounded() {
    let (_d, mut r, _) = node(1000);
    let (p, snap) = project_with_a_version(&mut r);
    r.set_share_links(p, true).unwrap();
    assert!(r.create_share_link(p, &new(snap, "a", 1000)).is_err());
    assert!(r.create_share_link(p, &new(snap, "b", 999)).is_err());
    let far = 1000 + (MAX_DAYS + 1) * 86_400;
    assert!(r.create_share_link(p, &new(snap, "c", far)).is_err());
    assert!(r
        .create_share_link(p, &new(snap, "d", 1000 + MAX_DAYS * 86_400))
        .is_ok());
}

#[test]
fn an_expired_or_revoked_link_is_gone() {
    let (_d, mut r, clock) = node(1000);
    let (p, snap) = project_with_a_version(&mut r);
    r.set_share_links(p, true).unwrap();
    r.create_share_link(p, &new(snap, "soon", 2000)).unwrap();
    let id = r.create_share_link(p, &new(snap, "later", 9000)).unwrap();
    assert_eq!(r.live_share_links(p).unwrap().len(), 2);
    clock.store(2000, Ordering::SeqCst);
    assert!(r.share_link_by_token("soon").unwrap().is_none());
    assert_eq!(r.live_share_links(p).unwrap().len(), 1);
    r.revoke_share_link(p, id).unwrap();
    assert!(r.share_link_by_token("later").unwrap().is_none());
    assert!(r.revoke_share_link(p, id).is_err(), "already revoked");
    assert_empty!(r.live_share_links(p).unwrap());
}

#[test]
fn a_link_cannot_be_revoked_through_another_project() {
    let (_d, mut r, _) = node(1000);
    let (p, snap) = project_with_a_version(&mut r);
    let other = r.create_project("other").unwrap();
    r.set_share_links(p, true).unwrap();
    let id = r.create_share_link(p, &new(snap, "t", 5000)).unwrap();
    assert!(r.revoke_share_link(other, id).is_err());
    assert!(r.share_link_by_token("t").unwrap().is_some());
}

#[test]
fn deleting_a_project_removes_its_links() {
    let (_d, mut r, _) = node(1000);
    let (p, snap) = project_with_a_version(&mut r);
    r.set_share_links(p, true).unwrap();
    r.create_share_link(p, &new(snap, "t", 5000)).unwrap();
    r.delete_project(crate::repo::Confirmed::for_test(p))
        .unwrap();
    assert!(r.share_link_by_token("t").unwrap().is_none());
}
