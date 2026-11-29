//! Three-way comparison for a folder that has diverged from its line (files-only mode).
//!
//! There are three sides: the **base** (the version the folder last matched), **theirs** (the
//! line's newer version on the node) and **mine** (the folder as it is now). Nothing here
//! reads or writes a disk or the network: it takes file lists and returns a plan, so every
//! rule can be tested directly.
//!
//! Rules, per path (`b` base, `t` theirs, `m` mine, each a file hash or absent):
//! * theirs did not change it (`t == b`): nothing to bring in. If mine changed it, it is left alone.
//! * both ended up the same (`m == t`): nothing to do.
//! * only theirs changed it (`m == b`): bring it in (add, replace or delete).
//! * both changed it differently: a conflict, which needs a choice before anything is planned.

use super::down::Entry;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

/// What bringing their version of a file into the folder does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    Add,
    Replace,
    Delete,
}

/// One file operation in a plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanItem {
    /// Where in the folder it happens.
    pub path: String,
    pub op: Op,
    /// Their file to write (`None` for a delete). Its own `path` can differ from `path` when
    /// both versions are kept side by side.
    pub source: Option<Entry>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConflictKind {
    /// Both sides edited it differently.
    BothModified,
    /// Both sides added a file of this name with different content.
    BothAdded,
    /// Mine edited it, theirs removed it.
    TheirsDeleted,
    /// Mine removed it, theirs edited it.
    MineDeleted,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Conflict {
    pub path: String,
    pub kind: ConflictKind,
    /// The hash of the file in the folder now (`None`: removed here).
    pub mine: Option<String>,
    /// Their file (`None`: removed there).
    pub theirs: Option<Entry>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeKind {
    Added,
    Modified,
    Deleted,
}

/// A file the folder changed compared with the base.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    pub path: String,
    pub kind: ChangeKind,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Plan {
    /// Safe to do without a choice: only theirs changed these.
    pub apply: Vec<PlanItem>,
    /// Changed on both sides.
    pub conflicts: Vec<Conflict>,
    /// Changed only here; the plan does not touch them.
    pub mine_only: Vec<Change>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Choice {
    Mine,
    Theirs,
    /// Keep my file where it is and add theirs beside it under another name.
    Both,
}

#[derive(Debug, PartialEq, Eq)]
pub enum PlanError {
    /// These conflicts have no choice yet.
    Unresolved(Vec<String>),
    /// A choice was given for a path that is not a conflict.
    NotAConflict(String),
}

impl fmt::Display for PlanError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PlanError::Unresolved(p) => {
                write!(f, "choose mine, theirs or both for: {}", p.join(", "))
            }
            PlanError::NotAConflict(p) => write!(f, "{p} is not a conflict"),
        }
    }
}

impl std::error::Error for PlanError {}

fn by_path(entries: &[Entry]) -> BTreeMap<&str, &Entry> {
    entries.iter().map(|e| (e.path.as_str(), e)).collect()
}

/// Files the folder changed compared with `base`: new, edited or missing.
pub fn changes_since(base: &[Entry], mine: &BTreeMap<String, String>) -> Vec<Change> {
    let b = by_path(base);
    let mut out = Vec::new();
    for (path, hash) in mine {
        match b.get(path.as_str()) {
            None => out.push(Change {
                path: path.clone(),
                kind: ChangeKind::Added,
            }),
            Some(e) if &e.hash != hash => out.push(Change {
                path: path.clone(),
                kind: ChangeKind::Modified,
            }),
            Some(_) => {}
        }
    }
    for path in b.keys() {
        if !mine.contains_key(*path) {
            out.push(Change {
                path: (*path).to_owned(),
                kind: ChangeKind::Deleted,
            });
        }
    }
    out.sort_by(|a, b| a.path.cmp(&b.path));
    out
}

/// Compares the three sides. `mine` is the folder's current content (path -> hash).
pub fn plan(base: &[Entry], theirs: &[Entry], mine: &BTreeMap<String, String>) -> Plan {
    let b = by_path(base);
    let t = by_path(theirs);
    let mut paths: BTreeSet<&str> = b.keys().chain(t.keys()).copied().collect();
    paths.extend(mine.keys().map(String::as_str));

    let mut out = Plan::default();
    for path in paths {
        let bh = b.get(path).map(|e| e.hash.as_str());
        let th = t.get(path).map(|e| e.hash.as_str());
        let mh = mine.get(path).map(String::as_str);
        if th == bh {
            if mh != bh {
                out.mine_only.push(Change {
                    path: path.to_owned(),
                    kind: match (bh, mh) {
                        (None, _) => ChangeKind::Added,
                        (_, None) => ChangeKind::Deleted,
                        _ => ChangeKind::Modified,
                    },
                });
            }
            continue;
        }
        if mh == th {
            continue;
        }
        let theirs_entry = t.get(path).map(|e| (*e).clone());
        if mh == bh {
            let op = match (bh, th) {
                (None, _) => Op::Add,
                (_, None) => Op::Delete,
                _ => Op::Replace,
            };
            out.apply.push(PlanItem {
                path: path.to_owned(),
                op,
                source: theirs_entry,
            });
            continue;
        }
        let kind = match (bh, mh, th) {
            (None, _, _) => ConflictKind::BothAdded,
            (_, None, _) => ConflictKind::MineDeleted,
            (_, _, None) => ConflictKind::TheirsDeleted,
            _ => ConflictKind::BothModified,
        };
        out.conflicts.push(Conflict {
            path: path.to_owned(),
            kind,
            mine: mh.map(str::to_owned),
            theirs: theirs_entry,
        });
    }
    out
}

/// A name for their file kept beside mine: `kick.wav` -> `kick (sam).wav`, then `kick (sam 2).wav`
/// if that is taken. Only the file name changes, never the folder.
pub fn both_name(path: &str, label: &str, taken: &dyn Fn(&str) -> bool) -> String {
    let (dir, file) = match path.rfind('/') {
        Some(i) => (&path[..=i], &path[i + 1..]),
        None => ("", path),
    };
    // A leading dot is part of the name (".gitignore"), not an extension.
    let (stem, ext) = match file.rfind('.') {
        Some(i) if i > 0 => (&file[..i], &file[i..]),
        _ => (file, ""),
    };
    let label: String = label
        .chars()
        .map(|c| {
            if c.is_control() || "/\\:*?\"<>|".contains(c) {
                '-'
            } else {
                c
            }
        })
        .collect();
    let mut n = 1;
    loop {
        let tag = if n == 1 {
            label.clone()
        } else {
            format!("{label} {n}")
        };
        let candidate = format!("{dir}{stem} ({tag}){ext}");
        if !taken(&candidate) {
            return candidate;
        }
        n += 1;
    }
}

/// Turns a plan and a choice for every conflict into the full list of file operations.
/// `label` names the other side in kept-both file names. Every conflict needs a choice.
pub fn resolve(
    p: &Plan,
    choices: &BTreeMap<String, Choice>,
    label: &str,
    mine: &BTreeMap<String, String>,
    theirs: &[Entry],
) -> Result<Vec<PlanItem>, PlanError> {
    let conflicts: BTreeSet<&str> = p.conflicts.iter().map(|c| c.path.as_str()).collect();
    if let Some(extra) = choices.keys().find(|k| !conflicts.contains(k.as_str())) {
        return Err(PlanError::NotAConflict(extra.clone()));
    }
    let missing: Vec<String> = p
        .conflicts
        .iter()
        .filter(|c| !choices.contains_key(&c.path))
        .map(|c| c.path.clone())
        .collect();
    if !missing.is_empty() {
        return Err(PlanError::Unresolved(missing));
    }

    let mut taken: BTreeSet<String> = mine.keys().cloned().collect();
    taken.extend(theirs.iter().map(|e| e.path.clone()));
    let mut items = p.apply.clone();
    for c in &p.conflicts {
        match choices[&c.path] {
            Choice::Mine => {}
            Choice::Theirs => items.push(match &c.theirs {
                None => PlanItem {
                    path: c.path.clone(),
                    op: Op::Delete,
                    source: None,
                },
                Some(e) => PlanItem {
                    path: c.path.clone(),
                    op: if c.mine.is_some() {
                        Op::Replace
                    } else {
                        Op::Add
                    },
                    source: Some(e.clone()),
                },
            }),
            Choice::Both => {
                // If they removed it there is nothing of theirs to keep beside mine.
                if let Some(e) = &c.theirs {
                    let name = both_name(&c.path, label, &|n| taken.contains(n));
                    taken.insert(name.clone());
                    items.push(PlanItem {
                        path: name,
                        op: Op::Add,
                        source: Some(e.clone()),
                    });
                }
            }
        }
    }
    items.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(items)
}

/// What a plan can take from the folder itself instead of the node, as far as the scan shows.
/// A move arrives as a delete and an add; the add is copied from the old name (see
/// `localcopy::InFolder`), so it costs no download and loses nothing. This is the prediction a
/// preview shows; the apply checks every copy again and downloads whatever no longer matches.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct FromFolder {
    /// Files to write whose bytes the folder already holds under another name: where it goes ->
    /// the name it is copied from.
    pub copied: BTreeMap<String, String>,
    /// Files to delete whose bytes live on in the folder under a name the plan writes. They were
    /// moved, not lost.
    pub moved_away: BTreeSet<String>,
    /// What has to come from the node.
    pub download_bytes: u64,
}

/// See [`FromFolder`]. `local` is the folder as scanned (path -> hash).
pub fn from_folder(items: &[PlanItem], local: &BTreeMap<String, String>) -> FromFolder {
    let mut by_hash: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for (path, hash) in local {
        by_hash.entry(hash).or_default().push(path);
    }
    let deleting: BTreeSet<&str> = items
        .iter()
        .filter(|i| i.op == Op::Delete)
        .map(|i| i.path.as_str())
        .collect();
    let mut out = FromFolder::default();
    let mut written: BTreeSet<&str> = BTreeSet::new();
    let mut paired: BTreeSet<&str> = BTreeSet::new();
    for it in items {
        let Some(src) = &it.source else { continue };
        let others: Vec<&str> = by_hash
            .get(src.hash.as_str())
            .into_iter()
            .flatten()
            .copied()
            .filter(|p| *p != it.path)
            .collect();
        // Prefer the name that goes away, once each, so a move reads as old -> new.
        let from = others
            .iter()
            .find(|p| deleting.contains(**p) && !paired.contains(**p))
            .or(others.first());
        match from {
            Some(from) => {
                paired.insert(from);
                written.insert(src.hash.as_str());
                out.copied.insert(it.path.clone(), (*from).to_owned());
            }
            None => out.download_bytes += src.size,
        }
    }
    for d in &deleting {
        if local.get(*d).is_some_and(|h| written.contains(h.as_str())) {
            out.moved_away.insert((*d).to_owned());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn e(path: &str, hash: &str) -> Entry {
        Entry {
            path: path.into(),
            size: 10,
            hash: hash.into(),
            executable: false,
        }
    }

    fn m(files: &[(&str, &str)]) -> BTreeMap<String, String> {
        files
            .iter()
            .map(|(p, h)| ((*p).into(), (*h).into()))
            .collect()
    }

    fn add(path: &str, hash: &str) -> PlanItem {
        PlanItem {
            path: path.into(),
            op: Op::Add,
            source: Some(e(path, hash)),
        }
    }

    fn del(path: &str) -> PlanItem {
        PlanItem {
            path: path.into(),
            op: Op::Delete,
            source: None,
        }
    }

    #[test]
    fn a_move_is_copied_from_its_old_name_and_its_delete_loses_nothing() {
        let base = [e("drums/kick.wav", "k"), e("pad.wav", "p")];
        let theirs = [
            e("samples/drums/kick.wav", "k"),
            e("pad.wav", "p"),
            e("new.wav", "n"),
        ];
        let local = m(&[("drums/kick.wav", "k"), ("pad.wav", "p")]);
        let p = plan(&base, &theirs, &local);
        let f = from_folder(&p.apply, &local);
        assert_eq!(f.copied, m(&[("samples/drums/kick.wav", "drums/kick.wav")]));
        assert_eq!(f.moved_away, BTreeSet::from(["drums/kick.wav".to_owned()]));
        assert_eq!(f.download_bytes, 10, "only new.wav comes from the node");
    }

    #[test]
    fn a_plain_delete_is_not_a_move_and_an_edited_move_is_downloaded() {
        let local = m(&[("gone.wav", "g"), ("take.wav", "t1")]);
        let items = [del("gone.wav"), del("take.wav"), add("mix/take.wav", "t2")];
        let f = from_folder(&items, &local);
        assert!(f.copied.is_empty() && f.moved_away.is_empty());
        assert_eq!(f.download_bytes, 10);
    }

    #[test]
    fn one_file_moved_to_two_places_pairs_once_and_copies_twice() {
        let local = m(&[("snare.wav", "s")]);
        let items = [
            add("a/snare.wav", "s"),
            add("b/snare.wav", "s"),
            del("snare.wav"),
        ];
        let f = from_folder(&items, &local);
        assert_eq!(
            f.copied,
            m(&[("a/snare.wav", "snare.wav"), ("b/snare.wav", "snare.wav")])
        );
        assert_eq!(f.moved_away.len(), 1);
        assert_eq!(f.download_bytes, 0);
    }

    #[test]
    fn a_copy_kept_at_its_old_name_too_is_copied_not_moved() {
        let local = m(&[("vox.wav", "v")]);
        let f = from_folder(&[add("bounces/vox.wav", "v")], &local);
        assert_eq!(f.copied, m(&[("bounces/vox.wav", "vox.wav")]));
        assert!(f.moved_away.is_empty());
    }

    #[test]
    fn nothing_changed_is_an_empty_plan() {
        let base = [e("a", "1"), e("b", "2")];
        let p = plan(&base, &base, &m(&[("a", "1"), ("b", "2")]));
        assert_eq!(p, Plan::default());
    }

    #[test]
    fn only_theirs_changed_is_applied() {
        let base = [e("keep", "1"), e("edit", "2"), e("gone", "3")];
        let theirs = [e("keep", "1"), e("edit", "22"), e("new", "9")];
        let mine = m(&[("keep", "1"), ("edit", "2"), ("gone", "3")]);
        let p = plan(&base, &theirs, &mine);
        let ops: Vec<(&str, Op)> = p.apply.iter().map(|i| (i.path.as_str(), i.op)).collect();
        assert_eq!(
            ops,
            vec![
                ("edit", Op::Replace),
                ("gone", Op::Delete),
                ("new", Op::Add)
            ]
        );
        assert!(p.conflicts.is_empty() && p.mine_only.is_empty());
        assert!(p
            .apply
            .iter()
            .find(|i| i.op == Op::Delete)
            .unwrap()
            .source
            .is_none());
    }

    #[test]
    fn only_mine_changed_is_left_alone_and_listed() {
        let base = [e("a", "1"), e("b", "2"), e("c", "3")];
        let mine = m(&[("a", "11"), ("c", "3"), ("n", "7")]);
        let p = plan(&base, &base, &mine);
        assert!(p.apply.is_empty() && p.conflicts.is_empty());
        let got: Vec<(&str, ChangeKind)> = p
            .mine_only
            .iter()
            .map(|c| (c.path.as_str(), c.kind))
            .collect();
        assert_eq!(
            got,
            vec![
                ("a", ChangeKind::Modified),
                ("b", ChangeKind::Deleted),
                ("n", ChangeKind::Added)
            ]
        );
    }

    #[test]
    fn both_made_the_same_change_needs_nothing() {
        let base = [e("a", "1"), e("b", "2")];
        let theirs = [e("a", "5")];
        let mine = m(&[("a", "5")]);
        assert_eq!(plan(&base, &theirs, &mine), Plan::default());
    }

    #[test]
    fn each_kind_of_conflict_is_named() {
        let base = [e("both", "1"), e("mine-del", "2"), e("their-del", "3")];
        let theirs = [e("both", "10"), e("mine-del", "20"), e("added", "30")];
        let mine = m(&[("both", "11"), ("their-del", "33"), ("added", "31")]);
        let p = plan(&base, &theirs, &mine);
        let kinds: Vec<(&str, ConflictKind)> = p
            .conflicts
            .iter()
            .map(|c| (c.path.as_str(), c.kind))
            .collect();
        assert_eq!(
            kinds,
            vec![
                ("added", ConflictKind::BothAdded),
                ("both", ConflictKind::BothModified),
                ("mine-del", ConflictKind::MineDeleted),
                ("their-del", ConflictKind::TheirsDeleted),
            ]
        );
        assert!(p.apply.is_empty());
    }

    #[test]
    fn mine_deleted_and_theirs_unchanged_is_mine_only() {
        let base = [e("a", "1")];
        let p = plan(&base, &base, &m(&[]));
        assert_eq!(
            p.mine_only,
            vec![Change {
                path: "a".into(),
                kind: ChangeKind::Deleted
            }]
        );
    }

    #[test]
    fn changes_since_lists_added_modified_and_deleted() {
        let base = [e("a", "1"), e("b", "2"), e("c", "3")];
        let c = changes_since(&base, &m(&[("a", "1"), ("b", "22"), ("n", "4")]));
        let got: Vec<(&str, ChangeKind)> = c.iter().map(|c| (c.path.as_str(), c.kind)).collect();
        assert_eq!(
            got,
            vec![
                ("b", ChangeKind::Modified),
                ("c", ChangeKind::Deleted),
                ("n", ChangeKind::Added)
            ]
        );
    }

    #[test]
    fn both_name_keeps_folder_and_extension() {
        let free = |_: &str| false;
        assert_eq!(
            both_name("stems/kick.wav", "sam", &free),
            "stems/kick (sam).wav"
        );
        assert_eq!(both_name("Makefile", "sam", &free), "Makefile (sam)");
        assert_eq!(both_name(".gitignore", "sam", &free), ".gitignore (sam)");
        assert_eq!(both_name("a/b.tar.gz", "sam", &free), "a/b.tar (sam).gz");
    }

    #[test]
    fn both_name_avoids_names_in_use_and_unsafe_labels() {
        let taken = |n: &str| n == "k (sam).wav" || n == "k (sam 2).wav";
        assert_eq!(both_name("k.wav", "sam", &taken), "k (sam 3).wav");
        assert_eq!(both_name("k.wav", "a/b:c", &|_| false), "k (a-b-c).wav");
    }

    #[test]
    fn resolve_requires_a_choice_for_every_conflict() {
        let base = [e("a", "1")];
        let theirs = [e("a", "2")];
        let mine = m(&[("a", "3")]);
        let p = plan(&base, &theirs, &mine);
        assert_eq!(
            resolve(&p, &BTreeMap::new(), "sam", &mine, &theirs),
            Err(PlanError::Unresolved(vec!["a".into()]))
        );
        let mut ch = BTreeMap::new();
        ch.insert("zzz".to_owned(), Choice::Mine);
        assert_eq!(
            resolve(&p, &ch, "sam", &mine, &theirs),
            Err(PlanError::NotAConflict("zzz".into()))
        );
    }

    #[test]
    fn resolve_mine_theirs_and_both() {
        let base = [
            e("a", "1"),
            e("b", "1"),
            e("c", "1"),
            e("d", "1"),
            e("auto", "1"),
        ];
        let theirs = [e("a", "2"), e("b", "2"), e("c", "2"), e("auto", "2")];
        let mine = m(&[
            ("a", "3"),
            ("b", "3"),
            ("c", "3"),
            ("d", "3"),
            ("auto", "1"),
        ]);
        let p = plan(&base, &theirs, &mine);
        assert_eq!(p.conflicts.len(), 4);
        let mut ch = BTreeMap::new();
        ch.insert("a".to_owned(), Choice::Mine);
        ch.insert("b".to_owned(), Choice::Theirs);
        ch.insert("c".to_owned(), Choice::Both);
        ch.insert("d".to_owned(), Choice::Both); // they removed d: nothing of theirs to keep
        let items = resolve(&p, &ch, "sam", &mine, &theirs).unwrap();
        let got: Vec<(&str, Op, Option<&str>)> = items
            .iter()
            .map(|i| {
                (
                    i.path.as_str(),
                    i.op,
                    i.source.as_ref().map(|s| s.hash.as_str()),
                )
            })
            .collect();
        assert_eq!(
            got,
            vec![
                ("auto", Op::Replace, Some("2")),
                ("b", Op::Replace, Some("2")),
                ("c (sam)", Op::Add, Some("2")),
            ]
        );
    }

    #[test]
    fn choosing_theirs_where_they_deleted_deletes_and_where_i_deleted_adds() {
        let base = [e("gone", "1"), e("mine-gone", "1")];
        let theirs = [e("mine-gone", "2")];
        let mine = m(&[("gone", "9")]);
        let p = plan(&base, &theirs, &mine);
        let mut ch = BTreeMap::new();
        ch.insert("gone".to_owned(), Choice::Theirs);
        ch.insert("mine-gone".to_owned(), Choice::Theirs);
        let items = resolve(&p, &ch, "sam", &mine, &theirs).unwrap();
        let got: Vec<(&str, Op)> = items.iter().map(|i| (i.path.as_str(), i.op)).collect();
        assert_eq!(got, vec![("gone", Op::Delete), ("mine-gone", Op::Add)]);
    }
}
