//! Purging erases files from a project's whole history: replacement snapshots, the project's lines
//! moved onto them, then old snapshots and unreached objects removed. Never touches another project
//! or a mirrored line, nor an object a remaining snapshot, `protect` or `grace` still needs.
//! [`Repo::plan_purge`] writes nothing; [`Repo::purge`] applies exactly that plan.
//! Why: docs/decisions/2026-11-30-repo-history-purge.md.

use super::{hash_col, insert_snapshot, Confirmed, ProjectId, Repo, RepoError, Result};
use crate::db::{to_sql_int, QueryAll};
use crate::ingest::normalize_relative;
use crate::model::{Hash, Manifest, ManifestEntry, Snapshot};
use crate::repo::CommitInfo;
use rusqlite::{params, OptionalExtension};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::time::Duration;

#[derive(Debug, Default)]
pub struct PurgePlan {
    pub project: String,
    /// The paths asked for, normalized. A path matches that file, or everything inside that folder.
    pub patterns: Vec<String>,
    /// Distinct file paths matched anywhere in the history being rewritten.
    pub files_matched: usize,
    /// Total size of the distinct matched file contents.
    pub bytes_matched: u64,
    /// Versions (snapshots) whose own file list contains a matched path.
    pub versions_containing: usize,
    /// Versions that get a new id: those above plus everything built on top of them.
    pub versions_rewritten: usize,
    /// Lines of this project that move to a rewritten version.
    pub lines_updated: usize,
    /// Old versions that disappear from this node.
    pub versions_removed: usize,
    /// Ignores the grace period, so a real run can free slightly less.
    pub bytes_freed: u64,
    pub objects_freed: usize,
    /// Other projects whose own history still contains a matched file. Those files stay on disk.
    pub held_by_projects: Vec<String>,
    /// Lines of this project whose latest version still contains a matched path. Purging erases
    /// it from those lines too, so this is the warning to read before confirming.
    pub live_in_lines: Vec<String>,
    /// Mirrored lines in this project (copies of a peer's work) that still contain a matched file.
    pub held_by_mirror_lines: Vec<String>,

    rewrites: Vec<Rewrite>,
    new_manifests: BTreeMap<Hash, Vec<u8>>,
    line_heads: Vec<(String, Hash)>,
    remap: Vec<(Hash, Hash)>,
    removable: Vec<Hash>,
    /// Old versions that stay (another project's lines reach them) move to that project, so a
    /// later purge or delete over there can remove them.
    rehome: Vec<(Hash, ProjectId)>,
    garbage: Vec<Hash>,
    matched_files: BTreeSet<Hash>,
}

#[derive(Debug)]
struct Rewrite {
    id: Hash,
    snapshot: Snapshot,
}

impl PurgePlan {
    pub fn is_empty(&self) -> bool {
        self.files_matched == 0
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Purged {
    pub objects_removed: usize,
    pub bytes_freed: u64,
    /// Objects kept for now because they were modified within the grace period.
    pub too_young: usize,
    /// Contents of purged files that no remaining version holds: their previews should go too.
    pub unreferenced_files: Vec<Hash>,
}

fn normalize_patterns(raw: &[String]) -> Result<Vec<String>> {
    let mut out = BTreeSet::new();
    for r in raw {
        let trimmed = r.trim().trim_matches('/');
        if trimmed.is_empty() {
            return Err(RepoError::Invalid(
                "give a file or folder path inside the project (to remove everything, delete the project)".into(),
            ));
        }
        out.insert(
            normalize_relative(trimmed)
                .map_err(|e| RepoError::Invalid(format!("bad path {r:?}: {e}")))?,
        );
    }
    if out.is_empty() {
        return Err(RepoError::Invalid("no paths given".into()));
    }
    Ok(out.into_iter().collect())
}

/// The manifest's empty folders that a removal or purge of `patterns` leaves alone.
fn surviving_dirs(manifest: &Manifest, patterns: &[String]) -> Vec<String> {
    manifest
        .dirs()
        .iter()
        .filter(|d| !is_match(d, patterns))
        .cloned()
        .collect()
}

fn is_match(path: &str, patterns: &[String]) -> bool {
    patterns.iter().any(|p| {
        path == p
            || path
                .strip_prefix(p.as_str())
                .is_some_and(|rest| rest.starts_with('/'))
    })
}

impl Repo {
    /// The id a snapshot was rewritten to by a later purge (itself if it never was).
    pub fn resolve_alias(&self, id: Hash) -> Result<Hash> {
        let mut cur = id;
        for _ in 0..64 {
            let next: Option<String> = self
                .conn
                .query_row(
                    "SELECT new_id FROM snapshot_aliases WHERE old_id = ?1",
                    [cur.to_hex()],
                    |r| r.get(0),
                )
                .optional()?;
            match next {
                Some(n) => cur = hash_col(n)?,
                None => break,
            }
        }
        Ok(cur)
    }

    fn ancestors_first(&self, heads: &[Hash]) -> Result<Vec<Hash>> {
        let mut order = Vec::new();
        let mut done: HashSet<Hash> = HashSet::new();
        let mut stack: Vec<(Hash, bool)> = heads.iter().map(|h| (*h, false)).collect();
        while let Some((id, expanded)) = stack.pop() {
            if expanded {
                order.push(id);
                continue;
            }
            if !done.insert(id) {
                continue;
            }
            stack.push((id, true));
            for p in self.snapshot(&id)?.snapshot.parents {
                if !done.contains(&p) {
                    stack.push((p, false));
                }
            }
        }
        Ok(order)
    }

    fn reachable_from(&self, heads: &[Hash]) -> Result<HashSet<Hash>> {
        let mut seen = HashSet::new();
        let mut stack: Vec<Hash> = heads.to_vec();
        while let Some(id) = stack.pop() {
            if seen.insert(id) {
                stack.extend(self.snapshot(&id)?.snapshot.parents);
            }
        }
        Ok(seen)
    }

    /// The ordinary kind of removal: a new version on `line` without the given files or folders.
    /// Older versions keep them. Errors if nothing in the latest version matches.
    pub fn remove_paths(
        &mut self,
        project: ProjectId,
        line: &str,
        raw_patterns: &[String],
        info: CommitInfo,
    ) -> Result<Hash> {
        let patterns = normalize_patterns(raw_patterns)?;
        let head = self
            .line_head(project, line)?
            .ok_or_else(|| RepoError::NotFound(format!("line {line:?} has no versions yet")))?;
        let manifest = self.manifest_of(&head)?;
        let (kept, gone): (Vec<&ManifestEntry>, Vec<&ManifestEntry>) = manifest
            .entries()
            .iter()
            .partition(|e| !is_match(&e.path, &patterns));
        let dirs_gone = manifest.dirs().iter().any(|d| is_match(d, &patterns));
        if gone.is_empty() && !dirs_gone {
            return Err(RepoError::NotFound(
                "nothing in the latest version matches those paths".into(),
            ));
        }
        let new = Manifest::with_dirs(
            kept.into_iter().cloned().collect(),
            surviving_dirs(&manifest, &patterns),
        )?;
        self.commit_onto(project, line, Some(head), &new, info)
    }

    /// Changes nothing. `protect`: objects that must not be freed (e.g. chunks of uploads in
    /// progress).
    pub fn plan_purge(
        &self,
        project: ProjectId,
        raw_patterns: &[String],
        protect: &HashSet<Hash>,
    ) -> Result<PurgePlan> {
        let patterns = normalize_patterns(raw_patterns)?;
        let mut plan = PurgePlan {
            project: self.purge_project_name(project)?,
            patterns: patterns.clone(),
            ..Default::default()
        };
        let heads = self.purge_heads(project)?;
        let mut rewrite = self.rewrite_history(&heads.local, &patterns, &mut plan)?;
        plan.live_in_lines = self.lines_holding(&heads.local, &patterns)?;
        if plan.files_matched == 0 {
            return Ok(plan);
        }
        settle_rewrites(&rewrite.map, &heads.local, &mut plan);
        self.retire_replaced_versions(project, &mut rewrite, &heads.mirror, &mut plan)?;
        let HistoryRewrite { mut candidates, .. } = rewrite;
        let holders = self.sweep_remaining_history(&plan, &patterns, &mut candidates)?;
        candidates.retain(|c| !protect.contains(c));
        self.price_garbage(candidates, &mut plan);
        self.report_holders(project, &holders, &heads.mirror, &mut plan)?;
        Ok(plan)
    }

    pub(super) fn purge_project_name(&self, project: ProjectId) -> Result<String> {
        self.conn
            .query_row("SELECT name FROM projects WHERE id = ?1", [project], |r| {
                r.get(0)
            })
            .map_err(|_| RepoError::NotFound(format!("project #{project}")))
    }

    /// Local lines are rewritten; mirrored lines (a peer's work) are left exactly as they are.
    fn purge_heads(&self, project: ProjectId) -> Result<PurgeHeads> {
        let mut heads = PurgeHeads::default();
        let mut st = self.conn.prepare(
            "SELECT name, head_snapshot_id, remote_peer FROM lines WHERE project_id = ?1 ORDER BY name",
        )?;
        let rows = st.query_map([project], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, Option<String>>(1)?,
                r.get::<_, Option<String>>(2)?,
            ))
        })?;
        for row in rows {
            let (line, head, peer) = row?;
            let Some(head) = head else { continue };
            let head = hash_col(head)?;
            if peer.is_some() {
                heads.mirror.push((line, head));
            } else {
                heads.local.push((line, head));
            }
        }
        Ok(heads)
    }

    /// Walks everything the local lines reach, oldest first, and works out each version's
    /// replacement: its manifest without the matched paths, on top of its rewritten parents.
    fn rewrite_history(
        &self,
        local_heads: &[(String, Hash)],
        patterns: &[String],
        plan: &mut PurgePlan,
    ) -> Result<HistoryRewrite> {
        let heads: Vec<Hash> = local_heads.iter().map(|(_, h)| *h).collect();
        let mut out = HistoryRewrite::default();
        let mut matched_paths: BTreeSet<String> = BTreeSet::new();
        let mut matched_sizes: HashMap<Hash, u64> = HashMap::new();
        for old in &self.ancestors_first(&heads)? {
            let info = self.snapshot(old)?;
            let manifest = self.manifest_of(old)?;
            let (kept, gone): (Vec<&ManifestEntry>, Vec<&ManifestEntry>) = manifest
                .entries()
                .iter()
                .partition(|e| !is_match(&e.path, patterns));
            // An empty folder with a matching name counts too: it is part of what is erased.
            let touched = !gone.is_empty() || manifest.dirs().iter().any(|d| is_match(d, patterns));
            if touched {
                plan.versions_containing += 1;
            }
            for e in &gone {
                matched_paths.insert(e.path.clone());
                matched_sizes.insert(e.file_hash, e.size);
                out.candidates.extend(e.chunks.iter().copied());
                plan.matched_files.insert(e.file_hash);
            }
            let new_manifest_id = if !touched {
                info.snapshot.manifest_id
            } else {
                let m = Manifest::with_dirs(
                    kept.into_iter().cloned().collect(),
                    surviving_dirs(&manifest, patterns),
                )?;
                let bytes = m.encode();
                let id = Hash::of(&bytes);
                plan.new_manifests.insert(id, bytes);
                out.candidates.insert(info.snapshot.manifest_id);
                id
            };
            let mut parents: Vec<Hash> = Vec::new();
            for p in &info.snapshot.parents {
                let np = out.map.get(p).copied().unwrap_or(*p);
                if !parents.contains(&np) {
                    parents.push(np);
                }
            }
            if !touched && parents == info.snapshot.parents {
                out.map.insert(*old, *old);
                continue;
            }
            let snapshot = Snapshot {
                manifest_id: new_manifest_id,
                parents,
                author: info.snapshot.author.clone(),
                timestamp: info.snapshot.timestamp,
                message: info.snapshot.message.clone(),
            };
            let id = Hash::of(&snapshot.encode());
            out.map.insert(*old, id);
            plan.rewrites.push(Rewrite { id, snapshot });
        }
        plan.files_matched = matched_paths.len();
        plan.bytes_matched = matched_sizes.values().sum();
        Ok(out)
    }

    fn lines_holding(&self, heads: &[(String, Hash)], patterns: &[String]) -> Result<Vec<String>> {
        let mut out = Vec::new();
        for (line, head) in heads {
            if self
                .manifest_of(head)?
                .entries()
                .iter()
                .any(|e| is_match(&e.path, patterns))
            {
                out.push(line.clone());
            }
        }
        Ok(out)
    }

    /// Old snapshots owned by this project that changed: always aliased to their replacement;
    /// removed unless something outside this project's own lines still reaches them, in which
    /// case they move to a project that reaches them.
    fn retire_replaced_versions(
        &self,
        project: ProjectId,
        rewrite: &mut HistoryRewrite,
        mirror_heads: &[(String, Hash)],
        plan: &mut PurgePlan,
    ) -> Result<()> {
        let owned: HashSet<String> = self.conn.query_all(
            "SELECT id FROM snapshots WHERE project_id = ?1",
            [project],
            |r| r.get::<_, String>(0),
        )?;
        let mut keep_heads: Vec<Hash> = mirror_heads.iter().map(|(_, h)| *h).collect();
        {
            let mut st = self.conn.prepare(
                "SELECT head_snapshot_id FROM lines WHERE project_id != ?1 AND head_snapshot_id IS NOT NULL",
            )?;
            let rows = st.query_map([project], |r| r.get::<_, String>(0))?;
            for row in rows {
                keep_heads.push(hash_col(row?)?);
            }
        }
        let kept_alive = self.reachable_from(&keep_heads)?;
        for (old, new) in &rewrite.map {
            if old == new || !owned.contains(&old.to_hex()) {
                continue;
            }
            plan.remap.push((*old, *new));
            if !kept_alive.contains(old) {
                plan.removable.push(*old);
                rewrite.candidates.insert(*old);
            }
        }
        plan.remap.sort();
        plan.removable.sort();
        let staying: HashSet<Hash> = plan
            .remap
            .iter()
            .map(|(old, _)| *old)
            .filter(|o| kept_alive.contains(o))
            .collect();
        plan.rehome = self.rehome_targets(project, staying)?;
        plan.versions_removed = plan.removable.len();
        Ok(())
    }

    /// Retained and still ours: hand each to a project that reaches it, if one does (when only
    /// this project's mirrored lines keep it alive, it stays here).
    fn rehome_targets(
        &self,
        project: ProjectId,
        mut staying: HashSet<Hash>,
    ) -> Result<Vec<(Hash, ProjectId)>> {
        let mut rehome = Vec::new();
        if staying.is_empty() {
            return Ok(rehome);
        }
        for (q, _) in self.other_projects(project)? {
            if staying.is_empty() {
                break;
            }
            for id in self.project_snapshot_ids(q)? {
                if staying.remove(&id) {
                    rehome.push((id, q));
                }
            }
        }
        rehome.sort();
        Ok(rehome)
    }

    fn other_projects(&self, project: ProjectId) -> Result<Vec<(ProjectId, String)>> {
        Ok(self.conn.query_all(
            "SELECT id, name FROM projects WHERE id != ?1 ORDER BY id",
            [project],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?)
    }

    /// One pass over the history that remains (every snapshot not being removed, plus the
    /// rewrites): drops from `candidates` everything it still reaches, and returns the snapshots
    /// that still hold a matched file.
    fn sweep_remaining_history(
        &self,
        plan: &PurgePlan,
        patterns: &[String],
        candidates: &mut BTreeSet<Hash>,
    ) -> Result<HashSet<Hash>> {
        let removable: HashSet<Hash> = plan.removable.iter().copied().collect();
        let mut holders: HashSet<Hash> = HashSet::new();
        for sid in self.all_snapshot_ids()? {
            if removable.contains(&sid) {
                continue;
            }
            candidates.remove(&sid);
            let info = self.snapshot(&sid).map_err(|e| unreadable(&sid, e))?;
            candidates.remove(&info.snapshot.manifest_id);
            let m = self.manifest_of(&sid).map_err(|e| unreadable(&sid, e))?;
            let mut holds = false;
            for e in m.entries() {
                for c in &e.chunks {
                    candidates.remove(c);
                }
                if plan.matched_files.contains(&e.file_hash) && is_match(&e.path, patterns) {
                    holds = true;
                }
            }
            if holds {
                holders.insert(sid);
            }
        }
        for r in &plan.rewrites {
            candidates.remove(&r.id);
            candidates.remove(&r.snapshot.manifest_id);
            // A rewrite whose files were untouched keeps its old manifest, which is not in
            // new_manifests but still holds chunks a purged file may share.
            let mid = r.snapshot.manifest_id;
            let m = match plan.new_manifests.get(&mid) {
                Some(bytes) => Manifest::decode_stored(bytes, &mid)?,
                None => {
                    let bytes = self
                        .blobs
                        .get(&mid)
                        .map_err(|e| unreadable(&r.id, e.into()))?;
                    Manifest::decode_stored(&bytes, &mid)?
                }
            };
            for e in m.entries() {
                for c in &e.chunks {
                    candidates.remove(c);
                }
            }
        }
        Ok(holders)
    }

    /// Records the candidates that exist on disk as the plan's garbage, with their size.
    fn price_garbage(&self, candidates: BTreeSet<Hash>, plan: &mut PurgePlan) {
        for id in candidates {
            if let Ok(stat) = self.blobs().stat(&id) {
                plan.bytes_freed += stat.size;
                plan.objects_freed += 1;
                plan.garbage.push(id);
            }
        }
    }

    /// Who still has a matched file in their own history: other projects, and this project's
    /// mirrored lines.
    fn report_holders(
        &self,
        project: ProjectId,
        holders: &HashSet<Hash>,
        mirror_heads: &[(String, Hash)],
        plan: &mut PurgePlan,
    ) -> Result<()> {
        let mut others = self.other_projects(project)?;
        others.sort_by(|a, b| a.1.cmp(&b.1));
        for (pid, pname) in others {
            let ids = self.project_snapshot_ids(pid)?;
            if ids.iter().any(|s| holders.contains(s)) {
                plan.held_by_projects.push(pname);
            }
        }
        for (line, head) in mirror_heads {
            if self
                .reachable_from(&[*head])?
                .iter()
                .any(|s| holders.contains(s))
            {
                plan.held_by_mirror_lines.push(line.clone());
            }
        }
        Ok(())
    }

    /// Applies [`Repo::plan_purge`]: writes the replacement versions, moves the project's lines
    /// onto them, removes the old versions and frees what nothing else needs.
    pub fn purge(
        &mut self,
        confirmed: Confirmed,
        raw_patterns: &[String],
        protect: &HashSet<Hash>,
        grace: Duration,
    ) -> Result<(PurgePlan, Purged)> {
        let project = confirmed.project();
        let plan = self.plan_purge(project, raw_patterns, protect)?;
        if plan.is_empty() {
            return Err(RepoError::NotFound(
                "nothing in this project's history matches those paths".into(),
            ));
        }
        let record = self.write_rewritten_history(project, &plan)?;
        // From here on an interruption leaves only objects nothing names, which gc takes.
        let mut done = self.free_garbage(&plan.garbage, grace)?;
        // A purged file's content that no version holds any more: its previews should go too.
        let held = self.matched_files_held_by(self.all_snapshot_ids()?, &plan.matched_files)?;
        done.unreferenced_files = not_in(&plan.matched_files, &held);
        self.conn.execute(
            "UPDATE history_purges SET objects_removed = ?1, bytes_freed = ?2 WHERE id = ?3",
            params![
                crate::db::count_to_sql(done.objects_removed),
                to_sql_int(done.bytes_freed),
                record
            ],
        )?;
        Ok((plan, done))
    }

    /// Stores the replacement versions, then in one transaction moves the lines onto them,
    /// aliases and rehomes the old ones, removes those nothing needs, erases the labels and notes
    /// of what is gone and records the purge. A second run would find nothing to purge, so none of
    /// it may be left for later. Returns the record's id.
    pub(super) fn write_rewritten_history(
        &mut self,
        project: ProjectId,
        plan: &PurgePlan,
    ) -> Result<i64> {
        // Objects first (all new and content-addressed, so harmless if the next step fails).
        for bytes in plan.new_manifests.values() {
            self.blobs.put(bytes)?;
        }
        for r in &plan.rewrites {
            self.blobs.put(&r.snapshot.encode())?;
        }
        let now = to_sql_int(self.now());
        // Unchecked only so the reads below can go through `self`; `&mut self` rules out a second.
        let tx = rusqlite::Transaction::new_unchecked(
            &self.conn,
            rusqlite::TransactionBehavior::Immediate,
        )?;
        for r in &plan.rewrites {
            insert_snapshot(&tx, project, &r.id, &r.snapshot)?;
            super::sigs::insert_node_sigs(&tx, &self.node, &r.id.to_hex())?;
        }
        for (line, head) in &plan.line_heads {
            tx.execute(
                "UPDATE lines SET head_snapshot_id = ?1 WHERE project_id = ?2 AND name = ?3",
                params![head.to_hex(), project, line],
            )?;
        }
        for (old, new) in &plan.remap {
            tx.execute(
                "UPDATE lines SET forked_from_snapshot = ?1 WHERE project_id = ?2 AND forked_from_snapshot = ?3",
                params![new.to_hex(), project, old.to_hex()],
            )?;
            tx.execute(
                "INSERT OR REPLACE INTO snapshot_aliases (old_id, new_id) VALUES (?1, ?2)",
                params![old.to_hex(), new.to_hex()],
            )?;
        }
        for (old, to) in &plan.rehome {
            tx.execute(
                "UPDATE snapshots SET project_id = ?1 WHERE id = ?2",
                params![to, old.to_hex()],
            )?;
        }
        for old in &plan.removable {
            let o = old.to_hex();
            tx.execute("DELETE FROM snapshot_parents WHERE snapshot_id = ?1", [&o])?;
            tx.execute("DELETE FROM snapshot_sigs WHERE snapshot_id = ?1", [&o])?;
            tx.execute("DELETE FROM snapshots WHERE id = ?1", [&o])?;
        }
        // Links must not reach the old objects gc has yet to take.
        // why: docs/decisions/2026-12-19-share-links.md, "Consequences"
        for (old, new) in &plan.remap {
            tx.execute(
                "UPDATE share_links SET snapshot_id = ?1 WHERE project_id = ?2 AND snapshot_id = ?3",
                params![new.to_hex(), project, old.to_hex()],
            )?;
        }
        tx.execute(
            "UPDATE share_links SET revoked_at = ?1
             WHERE project_id = ?2 AND revoked_at IS NULL
               AND snapshot_id NOT IN (SELECT id FROM snapshots WHERE project_id = ?2)",
            params![now, project],
        )?;
        // Files this project no longer holds anywhere in its history lose their labels and notes
        // (as tombstones, so peers drop them as well).
        let in_project =
            self.matched_files_held_by(self.project_snapshot_ids(project)?, &plan.matched_files)?;
        self.file_meta_forget(&tx, project, &not_in(&plan.matched_files, &in_project))?;
        tx.execute(
            "INSERT INTO history_purges (project_name, at, paths, versions_rewritten, objects_removed, bytes_freed)
             VALUES (?1, ?2, ?3, ?4, 0, 0)",
            params![
                plan.project,
                now,
                plan.patterns.join("\n"),
                crate::db::count_to_sql(plan.versions_rewritten),
            ],
        )?;
        let record = tx.last_insert_rowid();
        tx.commit()?;
        Ok(record)
    }

    /// Deletes the planned garbage, except objects written within `grace`.
    fn free_garbage(&self, garbage: &[Hash], grace: Duration) -> Result<Purged> {
        let gone = super::gc::remove_objects(self, garbage.iter().copied(), grace)?;
        Ok(Purged {
            objects_removed: gone.objects,
            bytes_freed: gone.bytes,
            too_young: gone.too_young,
            ..Default::default()
        })
    }

    fn matched_files_held_by(
        &self,
        ids: Vec<Hash>,
        files: &BTreeSet<Hash>,
    ) -> Result<HashSet<Hash>> {
        let mut held = HashSet::new();
        for sid in ids {
            for e in self.manifest_of(&sid)?.entries() {
                if files.contains(&e.file_hash) {
                    held.insert(e.file_hash);
                }
            }
        }
        Ok(held)
    }
}

fn unreadable(id: &Hash, e: RepoError) -> RepoError {
    RepoError::Invalid(format!(
        "refusing to purge: cannot read snapshot {id} ({e}); run `stemma verify`"
    ))
}

/// A project's line heads, split by whether a purge may move them.
#[derive(Default)]
struct PurgeHeads {
    /// This node's own lines: rewritten.
    local: Vec<(String, Hash)>,
    /// Mirrored lines (a peer's work): never touched.
    mirror: Vec<(String, Hash)>,
}

#[derive(Default)]
struct HistoryRewrite {
    /// Each old version to its replacement (itself when nothing changed).
    map: HashMap<Hash, Hash>,
    /// Objects that may no longer be needed: matched chunks, replaced manifests and, later,
    /// removed versions. Narrowed down by what remaining history still reaches.
    candidates: BTreeSet<Hash>,
}

/// Drops rewrites that came out identical, and points each local line at its head's
/// replacement.
fn settle_rewrites(
    map: &HashMap<Hash, Hash>,
    local_heads: &[(String, Hash)],
    plan: &mut PurgePlan,
) {
    // New ids that exist already (an earlier identical rewrite) are not new.
    let mut seen_new = HashSet::new();
    plan.rewrites.retain(|r| seen_new.insert(r.id));
    plan.versions_rewritten = plan.rewrites.len();
    for (line, head) in local_heads {
        let new = map.get(head).copied().unwrap_or(*head);
        if new != *head {
            plan.line_heads.push((line.clone(), new));
        }
    }
    plan.lines_updated = plan.line_heads.len();
}

fn not_in(all: &BTreeSet<Hash>, held: &HashSet<Hash>) -> Vec<Hash> {
    all.iter().filter(|f| !held.contains(f)).copied().collect()
}
