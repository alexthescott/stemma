//! Deleting a project.
//!
//! Only index rows go: the project, its lines, memberships and the snapshots nothing else
//! needs. Objects (chunks, manifests) are never touched here; `stemma gc` reclaims whatever
//! no remaining snapshot reaches, behind its own dry-run default.
//!
//! Snapshots are content-addressed and owned by whichever project stored them first, so a
//! fork's history can run through snapshots owned by its origin. Those are re-homed to a
//! project that still reaches them instead of being deleted, so forks keep their full history.

use super::{ProjectId, Repo, Result};
use crate::model::Hash;
use rusqlite::params;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::time::{Duration, SystemTime};

/// What deleting a project would do.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct DeletePlan {
    pub project: String,
    /// Snapshot rows that disappear (nothing else reaches them).
    pub snapshots_removed: usize,
    /// Snapshot rows kept because another project's history runs through them.
    pub snapshots_kept: usize,
    /// Projects forked from this one; they keep working, but lose the "forked from" link.
    pub forks: Vec<String>,
    owned: Vec<String>,
    rehome: Vec<(String, ProjectId)>,
}

impl Repo {
    /// Works out what [`Repo::delete_project`] would do. Changes nothing.
    pub fn plan_delete_project(&self, project: ProjectId) -> Result<DeletePlan> {
        let name: String = self
            .conn
            .query_row("SELECT name FROM projects WHERE id = ?1", [project], |r| {
                r.get(0)
            })
            .map_err(|_| super::RepoError::NotFound(format!("project id {project}")))?;

        let owned: Vec<String> = {
            let mut stmt = self
                .conn
                .prepare("SELECT id FROM snapshots WHERE project_id = ?1 ORDER BY id")?;
            let rows = stmt.query_map([project], |r| r.get(0))?;
            rows.collect::<rusqlite::Result<_>>()?
        };

        // For each other project, everything its lines reach. A snapshot of ours that appears
        // there is still needed, and moves to that project.
        let others: Vec<ProjectId> = {
            let mut stmt = self
                .conn
                .prepare("SELECT id FROM projects WHERE id != ?1 ORDER BY id")?;
            let rows = stmt.query_map([project], |r| r.get(0))?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        let mut rehome: HashMap<String, ProjectId> = HashMap::new();
        let owned_set: BTreeSet<&String> = owned.iter().collect();
        if !owned.is_empty() {
            for q in others {
                for id in self.project_snapshot_ids(q)? {
                    let hex = id.to_hex();
                    if owned_set.contains(&hex) {
                        rehome.entry(hex).or_insert(q);
                    }
                }
            }
        }

        let forks: Vec<String> = {
            let mut stmt = self.conn.prepare(
                "SELECT name FROM projects WHERE forked_from_project = ?1 ORDER BY name",
            )?;
            let rows = stmt.query_map([project], |r| r.get(0))?;
            rows.collect::<rusqlite::Result<_>>()?
        };

        let mut rehome: Vec<(String, ProjectId)> = rehome.into_iter().collect();
        rehome.sort();
        Ok(DeletePlan {
            project: name,
            snapshots_removed: owned.len() - rehome.len(),
            snapshots_kept: rehome.len(),
            forks,
            owned,
            rehome,
        })
    }

    /// Deletes the project in one transaction.
    pub fn delete_project(&mut self, project: ProjectId) -> Result<DeletePlan> {
        let plan = self.plan_delete_project(project)?;
        let keep: BTreeSet<&str> = plan.rehome.iter().map(|(s, _)| s.as_str()).collect();
        let tx = self.conn.transaction()?;
        for (snap, new_owner) in &plan.rehome {
            tx.execute(
                "UPDATE snapshots SET project_id = ?1 WHERE id = ?2",
                params![new_owner, snap],
            )?;
        }
        // Lines first: they point at snapshots.
        tx.execute("DELETE FROM lines WHERE project_id = ?1", [project])?;
        tx.execute("DELETE FROM deleted_lines WHERE project_id = ?1", [project])?;
        for snap in plan.owned.iter().filter(|s| !keep.contains(s.as_str())) {
            tx.execute(
                "DELETE FROM snapshot_parents WHERE snapshot_id = ?1",
                [snap],
            )?;
            tx.execute("DELETE FROM snapshot_sigs WHERE snapshot_id = ?1", [snap])?;
            tx.execute("DELETE FROM snapshots WHERE id = ?1", [snap])?;
        }
        tx.execute(
            "UPDATE projects SET forked_from_project = NULL WHERE forked_from_project = ?1",
            [project],
        )?;
        tx.execute(
            "DELETE FROM project_members WHERE project_id = ?1",
            [project],
        )?;
        for table in [
            "file_labels",
            "file_notes",
            "file_favorites",
            "project_covers",
            "peer_projects",
            "peer_push_grants",
            "peer_activity",
            "project_member_claims",
            "peer_removals",
        ] {
            tx.execute(
                &format!("DELETE FROM {table} WHERE project_id = ?1"),
                [project],
            )?;
        }
        tx.execute("DELETE FROM projects WHERE id = ?1", [project])?;
        tx.commit()?;
        Ok(plan)
    }

    /// Permanent delete: removes the project from the index like [`Repo::delete_project`], then
    /// immediately removes the objects that only it reached.
    ///
    /// Only objects of the snapshots that were just removed are candidates, so this never lists
    /// or scans the whole store. A candidate is kept if any remaining snapshot (any project,
    /// archived ones included) reaches it, if it is in `protect` (e.g. staged browser uploads),
    /// or if it is younger than `grace` (an in-flight snapshot may be about to use it).
    /// If a remaining snapshot's manifest cannot be read, nothing is removed: the report says so.
    pub fn delete_project_and_reclaim(
        &mut self,
        project: ProjectId,
        protect: &HashSet<Hash>,
        grace: Duration,
    ) -> Result<(DeletePlan, Reclaimed)> {
        let plan = self.plan_delete_project(project)?;
        let keep: BTreeSet<&str> = plan.rehome.iter().map(|(s, _)| s.as_str()).collect();
        let mut candidates: BTreeSet<Hash> = BTreeSet::new();
        let mut unreadable = false;
        for snap in plan.owned.iter().filter(|s| !keep.contains(s.as_str())) {
            let Ok(id) = snap.parse::<Hash>() else {
                continue;
            };
            candidates.insert(id);
            match self.manifest_of(&id) {
                Ok(m) => {
                    if let Ok(info) = self.snapshot(&id) {
                        candidates.insert(info.snapshot.manifest_id);
                    }
                    for e in m.entries() {
                        candidates.extend(e.chunks.iter().copied());
                    }
                }
                // Cannot see what it owned: leave its files for `stemma gc`, which would refuse
                // the same way. The delete itself still goes ahead.
                Err(_) => unreadable = true,
            }
        }
        let plan = self.delete_project(project)?;

        let mut report = Reclaimed {
            incomplete: unreadable,
            ..Default::default()
        };
        candidates.retain(|c| !protect.contains(c));
        if candidates.is_empty() {
            return Ok((plan, report));
        }
        // Whatever the remaining history still reaches is not ours to remove.
        for sid in self.all_snapshot_ids()? {
            if candidates.is_empty() {
                break;
            }
            candidates.remove(&sid);
            let manifest_id = match self.snapshot(&sid) {
                Ok(i) => i.snapshot.manifest_id,
                Err(_) => {
                    report.skipped =
                        Some(format!("cannot read snapshot {sid}; run `stemma verify`"));
                    return Ok((plan, report));
                }
            };
            candidates.remove(&manifest_id);
            match self.manifest_of(&sid) {
                Ok(m) => {
                    for e in m.entries() {
                        for c in &e.chunks {
                            candidates.remove(c);
                        }
                    }
                }
                Err(_) => {
                    report.skipped = Some(format!(
                        "cannot read manifest of {sid}; run `stemma verify`"
                    ));
                    return Ok((plan, report));
                }
            }
        }
        let now = SystemTime::now();
        for id in candidates {
            let Ok(stat) = self.blobs().stat(&id) else {
                continue; // already gone
            };
            let age = now.duration_since(stat.modified).unwrap_or(Duration::ZERO);
            if age < grace {
                report.too_young += 1;
            } else if self.blobs().delete(&id)? {
                report.objects_removed += 1;
                report.bytes_freed += stat.size;
            }
        }
        Ok((plan, report))
    }
}

/// What a permanent delete freed on disk.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Reclaimed {
    pub objects_removed: usize,
    pub bytes_freed: u64,
    /// Objects of the project that were too recent to remove now (`stemma gc` gets them later).
    pub too_young: usize,
    /// Some of the project's own objects could not be read, so their files were left for `gc`.
    pub incomplete: bool,
    /// Set when nothing could safely be removed, with the reason.
    pub skipped: Option<String>,
}
