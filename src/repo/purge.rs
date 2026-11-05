//! Purging: erasing chosen files or folders from a project's whole history.
//!
//! This is the one deliberately history-rewriting operation. Snapshots are immutable and
//! content-addressed, so "removing a file from the past" means writing replacement snapshots
//! whose manifests lack it, pointing the project's own lines at them, and then removing the old
//! snapshots and every object nothing else still reaches.
//!
//! What it will never do:
//! * touch another project. A fork keeps its own copy of the old history (so the files stay on
//!   disk while anything still reaches them, and the plan says who still holds them);
//! * touch a mirrored line (a read-only copy of a peer's work);
//! * remove an object that any remaining snapshot, a staged upload (`protect`) or a recent write
//!   (`grace`) still needs.
//!
//! [`Repo::plan_purge`] works out everything, including the new snapshot ids, without writing.
//! [`Repo::purge`] applies exactly that plan.

use super::{hash_col, insert_snapshot, ProjectId, Repo, RepoError, Result};
use crate::ingest::normalize_relative;
use crate::model::{Hash, Manifest, ManifestEntry, Snapshot};
use rusqlite::params;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::time::{Duration, SystemTime};

/// What a purge would do (or did).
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
    /// Bytes on disk that would be freed (objects nothing remaining reaches; ignores the grace
    /// period, so a real run can free slightly less).
    pub bytes_freed: u64,
    pub objects_freed: usize,
    /// Other projects whose own history still contains a matched file. Those files stay on disk.
    pub held_by_projects: Vec<String>,
    /// Lines of this project whose latest version still contains a matched path. Purging erases
    /// it from those lines too, so this is the warning to read before confirming.
    pub live_in_lines: Vec<String>,
    /// Mirrored lines in this project (copies of a peer's work) that still contain a matched file.
    pub held_by_mirror_lines: Vec<String>,

    // ---- what `purge` applies ----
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
    /// True when nothing in the history matches, so there is nothing to do.
    pub fn is_empty(&self) -> bool {
        self.files_matched == 0
    }
}

/// What a purge actually freed.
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
                .ok();
            match next {
                Some(n) => cur = hash_col(n)?,
                None => break,
            }
        }
        Ok(cur)
    }

    /// Ancestors-first order of everything reachable from `heads`.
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
        author: &str,
        message: &str,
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
        self.commit(project, line, &new, author, message)
    }

    /// Works out a purge without changing anything. `protect` are objects that must not be freed
    /// (for example chunks of uploads still being assembled).
    pub fn plan_purge(
        &self,
        project: ProjectId,
        raw_patterns: &[String],
        protect: &HashSet<Hash>,
    ) -> Result<PurgePlan> {
        let patterns = normalize_patterns(raw_patterns)?;
        let name: String = self
            .conn
            .query_row("SELECT name FROM projects WHERE id = ?1", [project], |r| {
                r.get(0)
            })
            .map_err(|_| RepoError::NotFound(format!("project #{project}")))?;

        // Local lines are rewritten; mirrored lines (a peer's work) are left exactly as they are.
        let mut local_heads: Vec<(String, Hash)> = Vec::new();
        let mut mirror_heads: Vec<(String, Hash)> = Vec::new();
        {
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
                    mirror_heads.push((line, head));
                } else {
                    local_heads.push((line, head));
                }
            }
        }
        let heads: Vec<Hash> = local_heads.iter().map(|(_, h)| *h).collect();
        let order = self.ancestors_first(&heads)?;

        let mut plan = PurgePlan {
            project: name,
            patterns: patterns.clone(),
            ..Default::default()
        };
        let mut matched_paths: BTreeSet<String> = BTreeSet::new();
        let mut matched_chunks: BTreeSet<Hash> = BTreeSet::new();
        let mut matched_sizes: HashMap<Hash, u64> = HashMap::new();
        let mut map: HashMap<Hash, Hash> = HashMap::new();
        let mut candidates: BTreeSet<Hash> = BTreeSet::new();

        for old in &order {
            let info = self.snapshot(old)?;
            let manifest = self.manifest_of(old)?;
            let (kept, gone): (Vec<&ManifestEntry>, Vec<&ManifestEntry>) = manifest
                .entries()
                .iter()
                .partition(|e| !is_match(&e.path, &patterns));
            // An empty folder with a matching name counts too: it is part of what is erased.
            let touched =
                !gone.is_empty() || manifest.dirs().iter().any(|d| is_match(d, &patterns));
            if touched {
                plan.versions_containing += 1;
            }
            for e in &gone {
                matched_paths.insert(e.path.clone());
                matched_sizes.insert(e.file_hash, e.size);
                matched_chunks.extend(e.chunks.iter().copied());
                plan.matched_files.insert(e.file_hash);
            }
            let new_manifest_id = if !touched {
                info.snapshot.manifest_id
            } else {
                let m = Manifest::with_dirs(
                    kept.into_iter().cloned().collect(),
                    surviving_dirs(&manifest, &patterns),
                )?;
                let bytes = m.encode();
                let id = Hash::of(&bytes);
                plan.new_manifests.insert(id, bytes);
                candidates.insert(info.snapshot.manifest_id);
                id
            };
            let mut parents: Vec<Hash> = Vec::new();
            for p in &info.snapshot.parents {
                let np = map.get(p).copied().unwrap_or(*p);
                if !parents.contains(&np) {
                    parents.push(np);
                }
            }
            if !touched && parents == info.snapshot.parents {
                map.insert(*old, *old);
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
            map.insert(*old, id);
            plan.rewrites.push(Rewrite { id, snapshot });
        }

        for (line, head) in &local_heads {
            if self
                .manifest_of(head)?
                .entries()
                .iter()
                .any(|e| is_match(&e.path, &patterns))
            {
                plan.live_in_lines.push(line.clone());
            }
        }
        plan.files_matched = matched_paths.len();
        plan.bytes_matched = matched_sizes.values().sum();
        if plan.files_matched == 0 {
            return Ok(plan);
        }
        candidates.extend(matched_chunks.iter().copied());

        // New ids that exist already (an earlier identical rewrite) are not new.
        let mut seen_new = HashSet::new();
        plan.rewrites.retain(|r| seen_new.insert(r.id));
        plan.versions_rewritten = plan.rewrites.len();
        for (line, head) in &local_heads {
            let new = map.get(head).copied().unwrap_or(*head);
            if new != *head {
                plan.line_heads.push((line.clone(), new));
            }
        }
        plan.lines_updated = plan.line_heads.len();

        // Old snapshots owned by this project that changed: always aliased to their replacement;
        // removed unless something outside this project's own lines still reaches them.
        let owned: HashSet<String> = {
            let mut st = self
                .conn
                .prepare("SELECT id FROM snapshots WHERE project_id = ?1")?;
            let rows = st.query_map([project], |r| r.get::<_, String>(0))?;
            rows.collect::<rusqlite::Result<_>>()?
        };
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
        for (old, new) in &map {
            if old == new || !owned.contains(&old.to_hex()) {
                continue;
            }
            plan.remap.push((*old, *new));
            if !kept_alive.contains(old) {
                plan.removable.push(*old);
                candidates.insert(*old);
            }
        }
        plan.remap.sort();
        plan.removable.sort();
        // Retained and still ours: hand each to a project that reaches it, if one does (when only
        // this project's mirrored lines keep it alive, it stays here).
        let mut staying: HashSet<Hash> = plan
            .remap
            .iter()
            .map(|(old, _)| *old)
            .filter(|o| kept_alive.contains(o))
            .collect();
        if !staying.is_empty() {
            let others: Vec<i64> = {
                let mut st = self
                    .conn
                    .prepare("SELECT id FROM projects WHERE id != ?1 ORDER BY id")?;
                let rows = st.query_map([project], |r| r.get(0))?;
                rows.collect::<rusqlite::Result<_>>()?
            };
            for q in others {
                if staying.is_empty() {
                    break;
                }
                for id in self.project_snapshot_ids(q)? {
                    if staying.remove(&id) {
                        plan.rehome.push((id, q));
                    }
                }
            }
            plan.rehome.sort();
        }
        plan.versions_removed = plan.removable.len();

        // What does the history that remains still hold? One pass over every other snapshot.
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
                if plan.matched_files.contains(&e.file_hash) && is_match(&e.path, &patterns) {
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
            if let Some(bytes) = plan.new_manifests.get(&r.snapshot.manifest_id) {
                if let Ok(m) = Manifest::decode(bytes) {
                    for e in m.entries() {
                        for c in &e.chunks {
                            candidates.remove(c);
                        }
                    }
                }
            }
        }
        candidates.retain(|c| !protect.contains(c));

        for id in candidates {
            if let Ok(stat) = self.blobs().stat(&id) {
                plan.bytes_freed += stat.size;
                plan.objects_freed += 1;
                plan.garbage.push(id);
            }
        }

        // Who still has a matched file in their own history?
        let others: Vec<(i64, String)> = {
            let mut st = self
                .conn
                .prepare("SELECT id, name FROM projects WHERE id != ?1 ORDER BY name")?;
            let rows = st.query_map([project], |r| Ok((r.get(0)?, r.get(1)?)))?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        for (pid, pname) in others {
            let ids = self.project_snapshot_ids(pid)?;
            if ids.iter().any(|s| holders.contains(s)) {
                plan.held_by_projects.push(pname);
            }
        }
        for (line, head) in &mirror_heads {
            if self
                .reachable_from(&[*head])?
                .iter()
                .any(|s| holders.contains(s))
            {
                plan.held_by_mirror_lines.push(line.clone());
            }
        }
        Ok(plan)
    }

    /// Applies [`Repo::plan_purge`]: writes the replacement versions, moves the project's lines
    /// onto them, removes the old versions and frees what nothing else needs.
    pub fn purge(
        &mut self,
        project: ProjectId,
        raw_patterns: &[String],
        protect: &HashSet<Hash>,
        grace: Duration,
    ) -> Result<(PurgePlan, Purged)> {
        let plan = self.plan_purge(project, raw_patterns, protect)?;
        if plan.is_empty() {
            return Err(RepoError::NotFound(
                "nothing in this project's history matches those paths".into(),
            ));
        }
        // Objects first (all new and content-addressed, so harmless if the next step fails).
        for bytes in plan.new_manifests.values() {
            self.blobs.put(bytes)?;
        }
        for r in &plan.rewrites {
            self.blobs.put(&r.snapshot.encode())?;
        }
        let now = self.now() as i64;
        let me = self.node.public_hex();
        let tx = self.conn.transaction()?;
        for r in &plan.rewrites {
            insert_snapshot(&tx, project, &r.id, &r.snapshot)?;
            super::sigs::insert_sig(
                &tx,
                &r.id.to_hex(),
                &me,
                &self.node.sign_snapshot(&r.id.to_hex()),
            )?;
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
        tx.commit()?;

        let mut done = Purged::default();
        let t = SystemTime::now();
        for id in &plan.garbage {
            let Ok(stat) = self.blobs().stat(id) else {
                continue;
            };
            let age = t.duration_since(stat.modified).unwrap_or(Duration::ZERO);
            if age < grace {
                done.too_young += 1;
            } else if self.blobs().delete(id)? {
                done.objects_removed += 1;
                done.bytes_freed += stat.size;
            }
        }
        // A purged file's content that no version holds any more: its previews should go too.
        let held: HashSet<Hash> = {
            let mut held = HashSet::new();
            for sid in self.all_snapshot_ids()? {
                for e in self.manifest_of(&sid)?.entries() {
                    if plan.matched_files.contains(&e.file_hash) {
                        held.insert(e.file_hash);
                    }
                }
            }
            held
        };
        done.unreferenced_files = plan
            .matched_files
            .iter()
            .filter(|f| !held.contains(f))
            .copied()
            .collect();
        // Labels and notes on files this project no longer holds anywhere in its history are
        // erased too (as tombstones, so peers drop them as well).
        let mut in_project = HashSet::new();
        for sid in self.project_snapshot_ids(project)? {
            for e in self.manifest_of(&sid)?.entries() {
                if plan.matched_files.contains(&e.file_hash) {
                    in_project.insert(e.file_hash);
                }
            }
        }
        let gone: Vec<Hash> = plan
            .matched_files
            .iter()
            .filter(|f| !in_project.contains(f))
            .copied()
            .collect();
        self.file_meta_forget(project, &gone)?;
        self.conn.execute(
            "INSERT INTO history_purges (project_name, at, paths, versions_rewritten, objects_removed, bytes_freed)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                plan.project,
                now,
                plan.patterns.join("\n"),
                plan.versions_rewritten as i64,
                done.objects_removed as i64,
                done.bytes_freed as i64
            ],
        )?;
        Ok((plan, done))
    }
}

fn unreadable(id: &Hash, e: RepoError) -> RepoError {
    RepoError::Invalid(format!(
        "refusing to purge: cannot read snapshot {id} ({e}); run `stemma verify`"
    ))
}
