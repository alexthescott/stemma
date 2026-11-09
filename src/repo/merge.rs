//! Merging lines. History is a DAG; two lines that diverged are reconciled by an
//! explicit, file-level three-way merge against their best common ancestor. Files
//! changed on only one side are taken automatically; files changed differently on
//! both sides are *conflicts* that a person must resolve. Nothing is ever silently
//! overwritten, and the result is a snapshot with two parents.

use super::{ProjectId, Repo, RepoError};
use crate::ingest::validate_paths;
use crate::model::{Hash, Manifest, ManifestEntry};
use rusqlite::params;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

type Result<T> = std::result::Result<T, RepoError>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MergeState {
    /// The other side is already part of this line's history.
    UpToDate,
    /// This line is an ancestor of the other: just move the head, no new snapshot.
    FastForward,
    /// Both sides have changes the other lacks.
    Diverged,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Resolution {
    /// Keep this line's version (or its absence).
    Ours,
    /// Take the other line's version (or its absence).
    Theirs,
    /// Keep ours at the original path and add theirs next to it under a new name.
    Both,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AutoKind {
    Added,
    Modified,
    Deleted,
}

/// Something the other line changed that this line didn't touch, taken automatically.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AutoChange {
    pub path: String,
    pub kind: AutoKind,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Conflict {
    pub path: String,
    pub ours: Option<ManifestEntry>,
    pub theirs: Option<ManifestEntry>,
}

#[derive(Clone, Debug)]
pub struct MergePreview {
    pub state: MergeState,
    pub ours: Option<Hash>,
    pub theirs: Hash,
    /// Best common ancestor; `None` for unrelated histories.
    pub base: Option<Hash>,
    pub auto: Vec<AutoChange>,
    pub conflicts: Vec<Conflict>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MergeOutcome {
    pub snapshot: Hash,
    pub fast_forward: bool,
}

fn same(a: &Option<&ManifestEntry>, b: &Option<&ManifestEntry>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(x), Some(y)) => x.file_hash == y.file_hash && x.executable == y.executable,
        _ => false,
    }
}

pub struct ThreeWay {
    /// Everything that is settled: unchanged files plus automatic picks.
    pub merged: Vec<ManifestEntry>,
    /// Empty folders after the merge: kept when both sides have them, or when one side added
    /// one and the other did not delete it.
    pub dirs: Vec<String>,
    pub auto: Vec<AutoChange>,
    pub conflicts: Vec<Conflict>,
}

/// File-level three-way merge. `base` is the common ancestor's manifest (`None` for
/// unrelated histories, where any path present on both sides with different content conflicts).
pub fn three_way(base: Option<&Manifest>, ours: &Manifest, theirs: &Manifest) -> ThreeWay {
    let index = |m: Option<&Manifest>| -> BTreeMap<String, ManifestEntry> {
        m.map(|m| {
            m.entries()
                .iter()
                .map(|e| (e.path.clone(), e.clone()))
                .collect()
        })
        .unwrap_or_default()
    };
    let (b, o, t) = (index(base), index(Some(ours)), index(Some(theirs)));
    let paths: BTreeSet<&String> = b.keys().chain(o.keys()).chain(t.keys()).collect();

    fn set(m: Option<&Manifest>) -> BTreeSet<&str> {
        m.map(|m| m.dirs().iter().map(String::as_str).collect())
            .unwrap_or_default()
    }
    let (bd, od, td) = (set(base), set(Some(ours)), set(Some(theirs)));
    let dirs = od
        .union(&td)
        .filter(|d| (od.contains(*d) && td.contains(*d)) || !bd.contains(*d))
        .map(|d| (*d).to_owned())
        .collect();

    let mut out = ThreeWay {
        merged: Vec::new(),
        dirs,
        auto: Vec::new(),
        conflicts: Vec::new(),
    };
    for path in paths {
        let (bb, oo, tt) = (b.get(path), o.get(path), t.get(path));
        let (bb, oo, tt) = (bb, oo, tt);
        if same(&oo, &tt) {
            out.merged.extend(oo.cloned());
        } else if same(&oo, &bb) {
            // Only they changed it.
            let kind = match (bb, tt) {
                (None, Some(_)) => Some(AutoKind::Added),
                (Some(_), None) => Some(AutoKind::Deleted),
                _ => Some(AutoKind::Modified),
            };
            out.merged.extend(tt.cloned());
            out.auto.push(AutoChange {
                path: path.clone(),
                kind: kind.unwrap(),
            });
        } else if same(&tt, &bb) {
            // Only we changed it.
            out.merged.extend(oo.cloned());
        } else {
            out.conflicts.push(Conflict {
                path: path.clone(),
                ours: oo.cloned(),
                theirs: tt.cloned(),
            });
        }
    }
    out
}

/// Drops empty folders that would clash with a file: one with the same path as a file, or inside one.
pub fn fit_dirs(dirs: Vec<String>, entries: &[ManifestEntry]) -> Vec<String> {
    let files: HashSet<&str> = entries.iter().map(|e| e.path.as_str()).collect();
    dirs.into_iter()
        .filter(|d| {
            !files.contains(d.as_str())
                && !d.match_indices('/').any(|(i, _)| files.contains(&d[..i]))
        })
        .collect()
}

/// `dir/name (from alt).wav`, `dir/name (from alt 2).wav` ... first one not already taken.
pub fn conflict_copy_name(path: &str, label: &str, taken: &HashSet<String>) -> String {
    let (dir, file) = match path.rsplit_once('/') {
        Some((d, f)) => (format!("{d}/"), f),
        None => (String::new(), path),
    };
    let (stem, ext) = match file.rfind('.') {
        Some(i) if i > 0 => (&file[..i], &file[i..]),
        _ => (file, ""),
    };
    let mut n = 1;
    loop {
        let tag = if n == 1 {
            format!("from {label}")
        } else {
            format!("from {label} {n}")
        };
        let candidate = format!("{dir}{stem} ({tag}){ext}");
        if !taken.contains(&candidate) {
            return candidate;
        }
        n += 1;
    }
}

impl Repo {
    /// Parent edges of everything reachable from `heads` (including the heads themselves as keys).
    pub(super) fn edges_from(&self, heads: &[Hash]) -> Result<HashMap<Hash, Vec<Hash>>> {
        let mut map: HashMap<Hash, Vec<Hash>> = HashMap::new();
        for h in heads {
            map.entry(*h).or_default();
        }
        let mut stmt = self.conn.prepare(
            "WITH RECURSIVE reach(id) AS (
                 SELECT ?1 UNION SELECT ?2
                 UNION SELECT p.parent_id FROM snapshot_parents p JOIN reach ON p.snapshot_id = reach.id
             )
             SELECT p.snapshot_id, p.parent_id FROM snapshot_parents p
             WHERE p.snapshot_id IN (SELECT id FROM reach) ORDER BY p.snapshot_id, p.ord",
        )?;
        let (a, b) = (heads[0], *heads.get(1).unwrap_or(&heads[0]));
        let rows = stmt.query_map(params![a.to_hex(), b.to_hex()], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?;
        for row in rows {
            let (child, parent) = row?;
            let (child, parent): (Hash, Hash) = (
                child
                    .parse()
                    .map_err(|_| RepoError::Invalid("bad id in index".into()))?,
                parent
                    .parse()
                    .map_err(|_| RepoError::Invalid("bad id in index".into()))?,
            );
            map.entry(child).or_default().push(parent);
            map.entry(parent).or_default();
        }
        Ok(map)
    }

    pub(super) fn ancestors_in(map: &HashMap<Hash, Vec<Hash>>, start: Hash) -> HashSet<Hash> {
        let mut seen = HashSet::new();
        let mut stack = vec![start];
        while let Some(n) = stack.pop() {
            if seen.insert(n) {
                if let Some(ps) = map.get(&n) {
                    stack.extend(ps.iter().copied());
                }
            }
        }
        seen
    }

    /// Whether `ancestor` is `descendant` or part of its history.
    pub fn is_ancestor(&self, ancestor: &Hash, descendant: &Hash) -> Result<bool> {
        let map = self.edges_from(&[*descendant])?;
        Ok(Self::ancestors_in(&map, *descendant).contains(ancestor))
    }

    /// The most recent maximal common ancestor of two snapshots, if any.
    pub fn merge_base(&self, a: &Hash, b: &Hash) -> Result<Option<Hash>> {
        let map = self.edges_from(&[*a, *b])?;
        let (aa, bb) = (Self::ancestors_in(&map, *a), Self::ancestors_in(&map, *b));
        let common: HashSet<Hash> = aa.intersection(&bb).copied().collect();
        if common.is_empty() {
            return Ok(None);
        }
        // A common ancestor is dominated if it is a (proper) ancestor of another common one.
        let mut dominated: HashSet<Hash> = HashSet::new();
        let mut stack: Vec<Hash> = common
            .iter()
            .flat_map(|c| map.get(c).into_iter().flatten().copied())
            .collect();
        while let Some(n) = stack.pop() {
            if dominated.insert(n) {
                if let Some(ps) = map.get(&n) {
                    stack.extend(ps.iter().copied());
                }
            }
        }
        let mut best: Option<(u64, Hash)> = None;
        for c in common.iter().filter(|c| !dominated.contains(c)) {
            let ts = self.snapshot(c)?.snapshot.timestamp;
            if best.is_none_or(|(bt, bh)| (ts, c) > (bt, &bh)) {
                best = Some((ts, *c));
            }
        }
        Ok(best.map(|(_, h)| h))
    }

    pub fn merge_preview(
        &self,
        project: ProjectId,
        into: &str,
        from: &str,
    ) -> Result<MergePreview> {
        let theirs = self.resolve_in(project, from)?;
        let ours = self.line_head(project, into)?;
        let Some(ours_head) = ours else {
            return Ok(MergePreview {
                state: MergeState::FastForward,
                ours: None,
                theirs,
                base: None,
                auto: Vec::new(),
                conflicts: Vec::new(),
            });
        };
        if ours_head == theirs || self.is_ancestor(&theirs, &ours_head)? {
            return Ok(MergePreview {
                state: MergeState::UpToDate,
                ours,
                theirs,
                base: Some(theirs),
                auto: Vec::new(),
                conflicts: Vec::new(),
            });
        }
        if self.is_ancestor(&ours_head, &theirs)? {
            return Ok(MergePreview {
                state: MergeState::FastForward,
                ours,
                theirs,
                base: Some(ours_head),
                auto: Vec::new(),
                conflicts: Vec::new(),
            });
        }
        let base = self.merge_base(&ours_head, &theirs)?;
        let base_manifest = base.map(|b| self.manifest_of(&b)).transpose()?;
        let result = three_way(
            base_manifest.as_ref(),
            &self.manifest_of(&ours_head)?,
            &self.manifest_of(&theirs)?,
        );
        Ok(MergePreview {
            state: MergeState::Diverged,
            ours,
            theirs,
            base,
            auto: result.auto,
            conflicts: result.conflicts,
        })
    }

    /// Moves `line` to `to` without creating a snapshot. Only allowed when the line's
    /// current head is part of `to`'s history (or the line is empty).
    pub fn fast_forward(&mut self, project: ProjectId, line: &str, to: &Hash) -> Result<()> {
        self.ensure_local_line(project, line)?;
        if let Some(head) = self.line_head(project, line)? {
            if !self.is_ancestor(&head, to)? {
                return Err(RepoError::Invalid(format!(
                    "line {line:?} has changes the target lacks; it can't be fast-forwarded"
                )));
            }
        }
        let n = self.conn.execute(
            "UPDATE lines SET head_snapshot_id = ?1 WHERE project_id = ?2 AND name = ?3",
            params![to.to_hex(), project, line],
        )?;
        if n == 0 {
            return Err(RepoError::NotFound(format!("line {line:?}")));
        }
        Ok(())
    }

    /// Merges `from` into line `into`. Fast-forwards when possible; otherwise every
    /// conflict must have a resolution, and a two-parent snapshot is created.
    pub fn apply_merge(
        &mut self,
        project: ProjectId,
        into: &str,
        from: &str,
        resolutions: &HashMap<String, Resolution>,
        author: &str,
        message: &str,
    ) -> Result<MergeOutcome> {
        let preview = self.merge_preview(project, into, from)?;
        match preview.state {
            MergeState::UpToDate => Err(RepoError::Invalid(format!(
                "{into:?} already contains everything in {from:?}"
            ))),
            MergeState::FastForward => {
                self.fast_forward(project, into, &preview.theirs)?;
                Ok(MergeOutcome {
                    snapshot: preview.theirs,
                    fast_forward: true,
                })
            }
            MergeState::Diverged => {
                let ours = preview.ours.expect("diverged implies a head");
                let unresolved: Vec<&str> = preview
                    .conflicts
                    .iter()
                    .filter(|c| !resolutions.contains_key(&c.path))
                    .map(|c| c.path.as_str())
                    .collect();
                if !unresolved.is_empty() {
                    return Err(RepoError::Invalid(format!(
                        "{} conflicting file(s) need a decision: {}",
                        unresolved.len(),
                        unresolved.join(", ")
                    )));
                }
                let base = preview.base.map(|b| self.manifest_of(&b)).transpose()?;
                let result = three_way(
                    base.as_ref(),
                    &self.manifest_of(&ours)?,
                    &self.manifest_of(&preview.theirs)?,
                );

                let mut entries = result.merged;
                let mut taken: HashSet<String> = entries.iter().map(|e| e.path.clone()).collect();
                taken.extend(result.conflicts.iter().map(|c| c.path.clone()));
                for c in &result.conflicts {
                    let pick = |e: &Option<ManifestEntry>| e.clone();
                    match resolutions[&c.path] {
                        Resolution::Ours => entries.extend(pick(&c.ours)),
                        Resolution::Theirs => entries.extend(pick(&c.theirs)),
                        Resolution::Both => {
                            entries.extend(pick(&c.ours));
                            if let Some(t) = &c.theirs {
                                let mut copy = t.clone();
                                copy.path = conflict_copy_name(&c.path, from, &taken);
                                taken.insert(copy.path.clone());
                                entries.push(copy);
                            }
                        }
                    }
                }
                let paths: Vec<String> = entries.iter().map(|e| e.path.clone()).collect();
                let problems = validate_paths(&paths);
                if !problems.is_empty() {
                    return Err(RepoError::Invalid(
                        problems
                            .iter()
                            .map(ToString::to_string)
                            .collect::<Vec<_>>()
                            .join("; "),
                    ));
                }
                // A folder that a merged file now sits in or on is no longer empty/needed.
                let dirs = fit_dirs(result.dirs, &entries);
                let manifest = Manifest::with_dirs(entries, dirs)?;
                let snapshot =
                    self.commit_merge(project, into, preview.theirs, &manifest, author, message)?;
                Ok(MergeOutcome {
                    snapshot,
                    fast_forward: false,
                })
            }
        }
    }
}
