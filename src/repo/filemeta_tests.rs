use super::*;
use crate::repo::testkit::by;
use crate::repo::testkit::manifest;
use crate::repo::UserId;
use crate::repo::{DataDir, Role, MAIN_LINE};
use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;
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

fn user(r: &mut Repo, name: &str) -> UserId {
    r.create_user_with_role(name, "$argon2id$x", Role::Member)
        .unwrap()
}

fn label_of(r: &Repo, p: ProjectId, h: &Hash) -> Option<String> {
    r.file_meta_view(p, UserId::for_test(0))
        .unwrap()
        .labels
        .into_iter()
        .find(|l| l.hash == *h)
        .and_then(|l| l.color)
}

fn note_texts(r: &Repo, p: ProjectId) -> Vec<String> {
    r.file_meta_view(p, UserId::for_test(0))
        .unwrap()
        .notes
        .into_iter()
        .map(|(n, _)| n.text)
        .collect()
}

fn h(s: &str) -> Hash {
    Hash::of(s.as_bytes())
}

#[test]
fn labels_follow_content_and_stay_in_their_project() {
    let (_d, mut r, _) = node(100);
    let a = r.create_project("a").unwrap();
    let b = r.create_project("b").unwrap();
    let kick = h("kick");
    r.set_label(a, &kick, Some("green"), "alex").unwrap();
    assert_eq!(label_of(&r, a, &kick).as_deref(), Some("green"));
    assert_eq!(
        label_of(&r, b, &kick),
        None,
        "never leaks into another project"
    );

    r.set_label(a, &kick, Some("red"), "alex").unwrap();
    assert_eq!(label_of(&r, a, &kick).as_deref(), Some("red"));
    r.set_label(a, &kick, None, "alex").unwrap();
    assert_eq!(label_of(&r, a, &kick), None);
    // The clear is kept as a tombstone so it can travel.
    let exported = r.file_meta_export(a).unwrap();
    assert_eq!(exported.labels.len(), 1);
    assert_eq!(exported.labels[0].color, None);

    assert!(matches!(
        r.set_label(a, &kick, Some("chartreuse"), "alex"),
        Err(RepoError::Invalid(_))
    ));
}

#[test]
fn a_local_write_is_stamped_after_anything_seen_even_from_a_fast_clock() {
    let (_d, mut r, _) = node(100);
    let p = r.create_project("a").unwrap();
    let f = h("pad");
    // A peer with a clock far ahead set it first.
    r.file_meta_merge(
        p,
        &MetaSet {
            labels: vec![Label {
                hash: f,
                color: Some("blue".into()),
                at: 5_000,
                node: "zz-peer".into(),
                by: "sam".into(),
            }],
            notes: vec![],
        },
    )
    .unwrap();
    r.set_label(p, &f, Some("green"), "alex").unwrap();
    let l = &r.file_meta_export(p).unwrap().labels[0];
    assert_eq!(l.color.as_deref(), Some("green"));
    assert!(l.at > 5_000, "local change must win where it travels");
}

#[test]
fn notes_are_append_only_and_deletes_are_tombstones() {
    let (_d, mut r, clock) = node(100);
    let p = r.create_project("a").unwrap();
    let alex = user(&mut r, "alex");
    let f = h("vox");
    let n1 = r
        .add_note(p, &f, alex, "alex", "  too loud at 1:20  ")
        .unwrap();
    clock.store(101, Ordering::SeqCst);
    r.add_note(p, &f, alex, "alex", "fixed in v4").unwrap();
    assert_eq!(note_texts(&r, p), ["too loud at 1:20", "fixed in v4"]);
    assert!(r
        .file_meta_view(p, alex)
        .unwrap()
        .notes
        .iter()
        .all(|(_, mine)| *mine));
    assert!(r
        .file_meta_view(p, UserId::for_test(0))
        .unwrap()
        .notes
        .iter()
        .all(|(_, mine)| !*mine));

    assert_eq!(r.note_author(p, &n1.id).unwrap(), Some(Some(alex)));
    r.delete_note(p, &n1.id).unwrap();
    assert_eq!(note_texts(&r, p), ["fixed in v4"]);
    assert_eq!(r.note_author(p, &n1.id).unwrap(), None);
    assert!(matches!(
        r.delete_note(p, &n1.id),
        Err(RepoError::NotFound(_))
    ));
    let dead = r
        .file_meta_export(p)
        .unwrap()
        .notes
        .into_iter()
        .find(|n| n.id == n1.id)
        .unwrap();
    assert!(
        dead.deleted && dead.text.is_empty(),
        "text is dropped, id kept"
    );

    assert!(r.add_note(p, &f, alex, "alex", "   ").is_err());
    let long = "x".repeat(MAX_NOTE_CHARS + 1);
    assert!(r.add_note(p, &f, alex, "alex", &long).is_err());
}

#[test]
fn favorites_are_per_user() {
    let (_d, mut r, _) = node(100);
    let p = r.create_project("a").unwrap();
    let alex = user(&mut r, "alex");
    let sam = user(&mut r, "sam");
    let f = h("loop");
    r.set_favorite(p, alex, &f, true).unwrap();
    r.set_favorite(p, alex, &f, true).unwrap();
    assert_eq!(r.file_meta_view(p, alex).unwrap().favorites, [f]);
    assert_empty!(r.file_meta_view(p, sam).unwrap().favorites);
    r.set_favorite(p, alex, &f, false).unwrap();
    assert_empty!(r.file_meta_view(p, alex).unwrap().favorites);
    r.set_favorite(p, alex, &f, true).unwrap();
    assert_eq!(r.file_meta_export(p).unwrap(), MetaSet::default());
}

#[test]
fn listens_count_per_file_without_a_name_and_never_travel() {
    let (_d, mut r, _) = node(100);
    let p = r.create_project("a").unwrap();
    let alex = user(&mut r, "alex");
    let f = h("loop");
    r.add_listen(p, &f).unwrap();
    r.add_listen(p, &f).unwrap();
    assert_eq!(r.file_meta_view(p, alex).unwrap().listens, [(f, 2)]);
    assert_eq!(r.file_meta_export(p).unwrap(), MetaSet::default());
}

#[test]
fn two_nodes_converge_whatever_order_they_sync_in() {
    let (_da, mut a, ca) = node(100);
    let (_db, mut b, cb) = node(100);
    let pa = a.create_project("song").unwrap();
    let pb = b.create_project("song").unwrap();
    let ua = user(&mut a, "alex");
    let ub = user(&mut b, "sam");
    let kick = h("kick");
    let snare = h("snare");

    // Both label the kick at the same second: the node key breaks the tie, the same way on both.
    a.set_label(pa, &kick, Some("green"), "alex").unwrap();
    b.set_label(pb, &kick, Some("red"), "sam").unwrap();
    cb.store(110, Ordering::SeqCst);
    b.set_label(pb, &snare, Some("yellow"), "sam").unwrap();
    let na = a.add_note(pa, &kick, ua, "alex", "punchier?").unwrap();
    b.add_note(pb, &snare, ub, "sam", "ghost notes").unwrap();

    let from_a = a.file_meta_export(pa).unwrap();
    let from_b = b.file_meta_export(pb).unwrap();
    a.file_meta_merge(pa, &from_b).unwrap();
    b.file_meta_merge(pb, &from_a).unwrap();
    assert_eq!(
        a.file_meta_export(pa).unwrap(),
        b.file_meta_export(pb).unwrap()
    );
    assert_eq!(label_of(&a, pa, &kick), label_of(&b, pb, &kick));
    assert_eq!(label_of(&a, pa, &snare).as_deref(), Some("yellow"));
    assert_eq!(note_texts(&b, pb).len(), 2);
    assert_eq!(b.note_author(pb, &na.id).unwrap(), Some(None));

    let again = a
        .file_meta_merge(pa, &b.file_meta_export(pb).unwrap())
        .unwrap();
    assert_eq!(again, MetaMerge::default());

    // Sam deletes alex's note; alex's next sync drops it, and an old export can't revive it.
    let stale = a.file_meta_export(pa).unwrap();
    b.delete_note(pb, &na.id).unwrap();
    let m = a
        .file_meta_merge(pa, &b.file_meta_export(pb).unwrap())
        .unwrap();
    assert_eq!(m.notes_deleted, 1);
    b.file_meta_merge(pb, &stale).unwrap();
    assert_eq!(note_texts(&a, pa), ["ghost notes"]);
    assert_eq!(note_texts(&b, pb), ["ghost notes"]);

    // A later local change beats an older remote one, and a clear travels.
    ca.store(200, Ordering::SeqCst);
    a.set_label(pa, &kick, None, "alex").unwrap();
    b.file_meta_merge(pb, &a.file_meta_export(pa).unwrap())
        .unwrap();
    assert_eq!(label_of(&b, pb, &kick), None);
}

#[test]
fn malformed_records_from_a_peer_are_skipped() {
    let (_d, mut r, _) = node(100);
    let p = r.create_project("a").unwrap();
    let bad = MetaSet {
        labels: vec![Label {
            hash: h("x"),
            color: Some("<script>".into()),
            at: 1,
            node: "n".into(),
            by: "x".into(),
        }],
        notes: vec![
            Note {
                id: "not-an-id".into(),
                hash: h("x"),
                author: "x".into(),
                node: "n".into(),
                at: 1,
                text: "hi".into(),
                deleted: false,
                at_ms: None,
                parent: None,
            },
            Note {
                id: "0".repeat(32),
                hash: h("x"),
                author: "x".into(),
                node: "n".into(),
                at: 1,
                text: "y".repeat(MAX_NOTE_CHARS + 1),
                deleted: false,
                at_ms: None,
                parent: None,
            },
        ],
    };
    assert_eq!(r.file_meta_merge(p, &bad).unwrap(), MetaMerge::default());
    assert_eq!(r.file_meta_export(p).unwrap(), MetaSet::default());
}

#[test]
fn removing_a_user_or_a_project_keeps_the_database_consistent() {
    let (_d, mut r, _) = node(100);
    let p = r.create_project("a").unwrap();
    let sam = user(&mut r, "sam");
    let f = h("f");
    let n = r.add_note(p, &f, sam, "sam", "hello").unwrap();
    r.set_favorite(p, sam, &f, true).unwrap();
    r.set_label(p, &f, Some("blue"), "sam").unwrap();
    r.remove_user("sam").unwrap();
    assert_eq!(note_texts(&r, p), ["hello"], "shared notes stay");
    assert_eq!(r.note_author(p, &n.id).unwrap(), Some(None));
    r.delete_project(crate::repo::Confirmed::for_test(p))
        .unwrap();
    let q = r.create_project("a").unwrap();
    assert_eq!(r.file_meta_export(q).unwrap(), MetaSet::default());
}

#[test]
fn purging_a_file_erases_its_metadata_as_tombstones() {
    let (_d, mut r, _) = node(100);
    let p = r.create_project("a").unwrap();
    let alex = user(&mut r, "alex");
    let m = manifest(&r, &[("keep.txt", b"keep"), ("secret.wav", b"SECRET")]);
    let keep = m
        .entries()
        .iter()
        .find(|e| e.path == "keep.txt")
        .unwrap()
        .file_hash;
    let secret = m
        .entries()
        .iter()
        .find(|e| e.path == "secret.wav")
        .unwrap()
        .file_hash;
    r.commit(p, MAIN_LINE, &m, by("alex", "one")).unwrap();
    for f in [&keep, &secret] {
        r.set_label(p, f, Some("red"), "alex").unwrap();
        r.add_note(p, f, alex, "alex", "note").unwrap();
        r.set_favorite(p, alex, f, true).unwrap();
        r.add_listen(p, f).unwrap();
    }
    r.purge(
        crate::repo::Confirmed::for_test(p),
        &["secret.wav".into()],
        &HashSet::new(),
        Duration::ZERO,
    )
    .unwrap();
    let v = r.file_meta_view(p, alex).unwrap();
    assert_eq!(v.labels.iter().map(|l| l.hash).collect::<Vec<_>>(), [keep]);
    assert_eq!(
        v.notes.iter().map(|(n, _)| n.hash).collect::<Vec<_>>(),
        [keep]
    );
    assert_eq!(v.favorites, [keep]);
    assert_eq!(v.listens, [(keep, 1)]);
    let exported = r.file_meta_export(p).unwrap();
    let secret_note = exported.notes.iter().find(|n| n.hash == secret).unwrap();
    assert!(secret_note.deleted && secret_note.text.is_empty());
}

#[test]
fn notes_keep_emoji_and_count_them_as_one_character_each() {
    let (_d, mut r, _) = node(100);
    let p = r.create_project("a").unwrap();
    let alex = user(&mut r, "alex");
    let f = h("vox");
    let text = "love this take 🎸🔥 👩🏽‍🎤 ❤️";
    r.add_note(p, &f, alex, "alex", text).unwrap();
    assert_eq!(note_texts(&r, p), [text]);
    // MAX_NOTE_CHARS emoji is fine: the limit counts characters, not bytes.
    let full = "🎵".repeat(MAX_NOTE_CHARS);
    r.add_note(p, &f, alex, "alex", &full).unwrap();
}

#[test]
fn a_comment_has_a_moment_and_a_reply_sits_one_level_under_it() {
    let (_d, mut r, _) = node(100);
    let p = r.create_project("a").unwrap();
    let alex = user(&mut r, "alex");
    let f = h("take");
    let c = r
        .add_comment(p, &f, alex, "alex", "too loud here", Some(30_000), None)
        .unwrap();
    assert_eq!((c.at_ms, c.parent.clone()), (Some(30_000), None));
    let reply = r
        .add_comment(p, &f, alex, "alex", "agreed", None, Some(&c.id))
        .unwrap();
    assert_eq!(reply.parent.as_deref(), Some(c.id.as_str()));
    // A reply to a reply, a reply with a time, a reply on another file's comment: all refused.
    assert!(r
        .add_comment(p, &f, alex, "alex", "x", None, Some(&reply.id))
        .is_err());
    assert!(r
        .add_comment(p, &f, alex, "alex", "x", Some(5), Some(&c.id))
        .is_err());
    assert!(r
        .add_comment(p, &h("other"), alex, "alex", "x", None, Some(&c.id))
        .is_err());
    assert!(r
        .add_comment(p, &f, alex, "alex", "x", None, Some(&"0".repeat(32)))
        .is_err());
    // A moment before the start or past any track.
    assert!(r
        .add_comment(p, &f, alex, "alex", "x", Some(-1), None)
        .is_err());
    assert!(r
        .add_comment(p, &f, alex, "alex", "x", Some(MAX_COMMENT_AT_MS + 1), None)
        .is_err());
}

#[test]
fn deleting_a_comment_takes_its_replies_and_the_tombstones_win_everywhere() {
    let (_da, mut a, _) = node(100);
    let (_db, mut b, _) = node(100);
    let pa = a.create_project("song").unwrap();
    let pb = b.create_project("song").unwrap();
    let ua = user(&mut a, "alex");
    let f = h("take");
    let c = a
        .add_comment(pa, &f, ua, "alex", "here", Some(1000), None)
        .unwrap();
    a.add_comment(pa, &f, ua, "alex", "a reply", None, Some(&c.id))
        .unwrap();

    // Replies are merged even if they arrive before their comment in the list.
    let mut set = a.file_meta_export(pa).unwrap();
    set.notes.reverse();
    let m = b.file_meta_merge(pb, &set).unwrap();
    assert_eq!(m.notes_added, 2);
    assert_eq!(b.file_meta_export(pb).unwrap().notes.len(), 2);

    a.delete_note(pa, &c.id).unwrap();
    assert_empty!(a.file_meta_view(pa, ua).unwrap().notes);
    let gone = a.file_meta_export(pa).unwrap();
    assert!(gone.notes.iter().all(|n| n.deleted));
    b.file_meta_merge(pb, &gone).unwrap();
    assert_empty!(b.file_meta_view(pb, UserId::for_test(0)).unwrap().notes);
    // The old export, with both alive, can't bring them back.
    b.file_meta_merge(pb, &set).unwrap();
    assert_empty!(b.file_meta_view(pb, UserId::for_test(0)).unwrap().notes);
}

#[test]
fn a_reply_whose_comment_never_arrived_waits_and_a_peer_that_did_not_ask_gets_no_comments() {
    let (_da, mut a, _) = node(100);
    let (_db, mut b, _) = node(100);
    let pa = a.create_project("song").unwrap();
    let pb = b.create_project("song").unwrap();
    let ua = user(&mut a, "alex");
    let f = h("take");
    let c = a
        .add_comment(pa, &f, ua, "alex", "here", Some(1000), None)
        .unwrap();
    let r = a
        .add_comment(pa, &f, ua, "alex", "a reply", None, Some(&c.id))
        .unwrap();
    a.add_note(pa, &f, ua, "alex", "an ordinary note").unwrap();

    let only_reply = MetaSet {
        labels: vec![],
        notes: vec![r],
    };
    assert_eq!(
        b.file_meta_merge(pb, &only_reply).unwrap(),
        MetaMerge::default()
    );
    assert_empty!(b.file_meta_export(pb).unwrap().notes);

    let plain = a.file_meta_export_for(pa, false).unwrap();
    assert_eq!(plain.notes.len(), 1);
    assert!(!plain.notes[0].is_comment());
    assert_eq!(a.file_meta_export_for(pa, true).unwrap().notes.len(), 3);
    // On the wire an ordinary note carries neither field, so an older node reads it unchanged.
    let json = serde_json::to_string(&plain).unwrap();
    assert!(!json.contains("at_ms") && !json.contains("parent"));
}
