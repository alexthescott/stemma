//! Stash: set a folder's own changes aside, bring it to the node's latest, and put the changes
//! back later (files-only mode, where this computer keeps no versions of its own).
//!
//! Taking a stash copies the files changed since the base version into the recovery folder
//! (`.stemma-trash/stash-<time>/`) and writes a small record in the config directory (never in
//! the folder). Reapplying is the same three-way comparison as a reconcile with the roles
//! swapped: the folder now holds the node's version, and the stashed changes are what comes in.

use super::down::{safe_join, DownError, Entry, Source, TRASH_DIR};
use super::reconcile::{self, Change, ChangeKind, Plan};
use super::scan::LocalFiles;
use crate::client::creds;
use crate::client::error::{ClientError, ClientResult};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct StashRecord {
    /// The version the folder matched when its changes were set aside.
    pub base: String,
    pub taken_at: u64,
    /// Where the copies are, relative to the folder.
    pub dir: String,
    /// Files added or edited here.
    pub files: Vec<Entry>,
    /// Files removed here.
    pub removed: Vec<String>,
}

pub(super) fn record_name(id: &str) -> String {
    format!("stash-{id}.json")
}

pub fn load(cfg: &Path, id: &str) -> Option<StashRecord> {
    fs::read_to_string(cfg.join(record_name(id)))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
}

pub fn clear(cfg: &Path, id: &str) {
    let _ = fs::remove_file(cfg.join(record_name(id)));
}

fn save(cfg: &Path, id: &str, rec: &StashRecord) -> ClientResult<()> {
    let text = serde_json::to_string(rec).map_err(|e| ClientError::Local(e.to_string()))?;
    creds::write_private(cfg, &record_name(id), &text)
}

/// Copies the changes in `local` (compared with `base`) into the recovery folder and records
/// them. Refuses if a stash is already waiting, so one is never silently replaced. Copies are
/// real copies (not links) and are hash-checked, so editing the working file later cannot
/// change what was set aside.
pub fn take(
    root: &Path,
    cfg: &Path,
    id: &str,
    base_id: &str,
    base: &[Entry],
    files: &LocalFiles,
    stamp: &str,
) -> ClientResult<StashRecord> {
    if load(cfg, id).is_some() {
        return Err(ClientError::Refused(
            "there is already a stash waiting for this folder. Reapply it (or discard it) first."
                .into(),
        ));
    }
    let changes = reconcile::changes_since(base, &files.hashes);
    if changes.is_empty() {
        return Err(ClientError::Refused(
            "nothing has changed in this folder, so there is nothing to stash".into(),
        ));
    }
    let rel_dir = format!("{TRASH_DIR}/stash-{stamp}");
    let stash_root = root.join(&rel_dir);
    let mut rec = StashRecord {
        base: base_id.to_owned(),
        taken_at: super::now_secs(),
        dir: rel_dir,
        files: Vec::new(),
        removed: Vec::new(),
    };
    for Change { path, kind } in changes {
        if kind == ChangeKind::Deleted {
            rec.removed.push(path);
            continue;
        }
        let hash = files.hashes[&path].clone();
        let from = safe_join(root, &path).map_err(ClientError::from)?;
        let to = safe_join(&stash_root, &path).map_err(ClientError::from)?;
        if let Some(parent) = to.parent() {
            fs::create_dir_all(parent).map_err(|e| {
                ClientError::local(format!("cannot create {}", parent.display()), e)
            })?;
        }
        fs::copy(&from, &to)
            .map_err(|e| ClientError::local(format!("cannot copy {path} into the stash"), e))?;
        let copied = super::scan::hash_file(&to).map_err(|e| {
            ClientError::local(format!("cannot read the stashed copy of {path}"), e)
        })?;
        if copied != hash {
            let _ = fs::remove_file(&to);
            return Err(ClientError::Refused(format!(
                "{path} changed while it was being stashed. Nothing was set aside; try again."
            )));
        }
        let meta = files.meta.get(&path).copied().unwrap_or_default();
        rec.files.push(Entry {
            path,
            size: meta.size,
            hash,
            executable: meta.executable,
        });
    }
    save(cfg, id, &rec)?;
    Ok(rec)
}

/// The stashed state as a file list: the base with the stashed changes laid over it.
pub fn incoming(rec: &StashRecord, base: &[Entry]) -> Vec<Entry> {
    let mut by: BTreeMap<String, Entry> =
        base.iter().map(|e| (e.path.clone(), e.clone())).collect();
    for p in &rec.removed {
        by.remove(p);
    }
    for f in &rec.files {
        by.insert(f.path.clone(), f.clone());
    }
    by.into_values().collect()
}

/// The reapply plan: base vs the stashed state vs the folder as it is now.
pub fn plan(rec: &StashRecord, base: &[Entry], local: &BTreeMap<String, String>) -> Plan {
    reconcile::plan(base, &incoming(rec, base), local)
}

/// Reads stashed files back from the recovery folder.
pub struct StashSource {
    pub root: PathBuf,
}

impl Source for StashSource {
    fn open(&self, _snapshot: &str, e: &Entry) -> Result<Box<dyn Read + Send>, String> {
        let p = safe_join(&self.root, &e.path).map_err(|x: DownError| x.to_string())?;
        File::open(&p)
            .map(|f| Box::new(f) as Box<dyn Read + Send>)
            .map_err(|x| format!("{}: {x}", p.display()))
    }
}

#[cfg(test)]
mod tests {
    use super::super::mergeapply::{apply_plan, Target};
    use super::super::reconcile::{resolve, Choice};
    use super::super::{down::ApplyOptions, scan};
    use super::*;
    use crate::ingest::IgnoreRules;

    fn hash(b: &[u8]) -> String {
        blake3::hash(b).to_hex().to_string()
    }
    fn entry(path: &str, data: &[u8]) -> Entry {
        Entry {
            path: path.into(),
            size: data.len() as u64,
            hash: hash(data),
            executable: false,
        }
    }
    fn write(root: &Path, rel: &str, data: &[u8]) {
        let p = root.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, data).unwrap();
    }
    fn local_of(root: &Path) -> LocalFiles {
        let sc = scan::scan(root, &IgnoreRules::default()).unwrap();
        let hashes = sc
            .files
            .iter()
            .map(|f| (f.rel.clone(), scan::hash_file(&f.abs).unwrap()))
            .collect();
        let meta = sc
            .files
            .iter()
            .map(|f| {
                let m = scan::FileMeta {
                    size: f.size,
                    executable: false,
                };
                (f.rel.clone(), m)
            })
            .collect();
        LocalFiles { hashes, meta }
    }
    fn tree(root: &Path) -> BTreeMap<String, Vec<u8>> {
        local_of(root)
            .hashes
            .keys()
            .map(|k| (k.clone(), fs::read(root.join(k)).unwrap()))
            .collect()
    }

    #[test]
    fn take_copies_changes_and_records_removals() {
        let d = tempfile::tempdir().unwrap();
        let cfg = tempfile::tempdir().unwrap();
        let r = d.path();
        write(r, "keep.txt", b"keep");
        write(r, "edit.txt", b"mine");
        write(r, "new/n.txt", b"new");
        let base = vec![
            entry("keep.txt", b"keep"),
            entry("edit.txt", b"orig"),
            entry("gone.txt", b"g"),
        ];
        let files = local_of(r);
        let rec = take(r, cfg.path(), "id1", "base1", &base, &files, "t1").unwrap();
        let mut got: Vec<&str> = rec.files.iter().map(|e| e.path.as_str()).collect();
        got.sort();
        assert_eq!(got, vec!["edit.txt", "new/n.txt"]);
        assert_eq!(rec.removed, vec!["gone.txt".to_owned()]);
        assert_eq!(
            fs::read(r.join(&rec.dir).join("edit.txt")).unwrap(),
            b"mine"
        );
        assert_eq!(load(cfg.path(), "id1"), Some(rec));
        // The stash is not part of a scan of the folder.
        assert!(local_of(r).hashes.keys().all(|k| !k.starts_with(TRASH_DIR)));
    }

    #[test]
    fn a_second_stash_is_refused_and_nothing_to_stash_is_refused() {
        let d = tempfile::tempdir().unwrap();
        let cfg = tempfile::tempdir().unwrap();
        let r = d.path();
        write(r, "a.txt", b"mine");
        let base = vec![entry("a.txt", b"orig")];
        let files = local_of(r);
        take(r, cfg.path(), "id", "b", &base, &files, "t1").unwrap();
        let again = take(r, cfg.path(), "id", "b", &base, &files, "t2");
        assert!(matches!(again, Err(ClientError::Refused(_))));

        let clean = tempfile::tempdir().unwrap();
        write(clean.path(), "a.txt", b"orig");
        let unchanged = local_of(clean.path());
        let none = take(
            clean.path(),
            cfg.path(),
            "other",
            "b",
            &base,
            &unchanged,
            "t",
        );
        assert!(matches!(none, Err(ClientError::Refused(_))));
    }

    #[test]
    fn reapply_brings_my_changes_back_onto_the_node_version() {
        // base: keep, edit, both, gone. Mine: edit, both and gone changed/removed, plus mine.txt.
        // Node's version (now in the folder): both changed too, plus a new file.
        let d = tempfile::tempdir().unwrap();
        let cfg = tempfile::tempdir().unwrap();
        let r = d.path();
        let base = vec![
            entry("keep.txt", b"keep"),
            entry("edit.txt", b"orig"),
            entry("both.txt", b"orig"),
            entry("gone.txt", b"orig"),
        ];
        write(r, "keep.txt", b"keep");
        write(r, "edit.txt", b"mine-edit");
        write(r, "both.txt", b"mine-both");
        write(r, "mine.txt", b"mine-new");
        let files = local_of(r);
        let rec = take(r, cfg.path(), "id", "b", &base, &files, "t1").unwrap();

        // Simulate the update to the node's version.
        fs::remove_file(r.join("edit.txt")).unwrap();
        fs::remove_file(r.join("mine.txt")).unwrap();
        write(r, "edit.txt", b"orig");
        write(r, "both.txt", b"theirs-both");
        write(r, "gone.txt", b"orig");
        write(r, "theirs.txt", b"theirs-new");

        let now = local_of(r).hashes;
        let p = plan(&rec, &base, &now);
        // Only `both.txt` changed on both sides. `gone.txt` is removed by me, untouched there.
        assert_eq!(p.conflicts.len(), 1);
        assert_eq!(p.conflicts[0].path, "both.txt");

        // Engine "theirs" is my stashed file here. Keep both.
        let mut ch = BTreeMap::new();
        ch.insert("both.txt".to_owned(), Choice::Both);
        let items = resolve(&p, &ch, "mine", &now, &incoming(&rec, &base)).unwrap();
        let src = StashSource {
            root: r.join(&rec.dir),
        };
        let trash = r.join(TRASH_DIR).join("t2");
        apply_plan(
            &Target {
                root: r,
                local: &now,
                base: &base,
                snapshot: "stash",
                src: &src,
                trash: &trash,
                opts: &ApplyOptions::default(),
            },
            &items,
        )
        .unwrap();
        clear(cfg.path(), "id");

        let t = tree(r);
        assert_eq!(t["edit.txt"], b"mine-edit");
        assert_eq!(t["mine.txt"], b"mine-new");
        assert_eq!(t["both.txt"], b"theirs-both");
        assert_eq!(t["both (mine).txt"], b"mine-both");
        assert_eq!(t["theirs.txt"], b"theirs-new");
        assert!(!t.contains_key("gone.txt"));
        assert!(load(cfg.path(), "id").is_none());
    }
}
