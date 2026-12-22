//! Reachability is deliberately generous: every indexed snapshot (not just line heads) keeps its
//! objects alive. Anything doubtful aborts the plan rather than risk deleting data.

use super::{Repo, RepoError};
use crate::model::Hash;
use std::collections::HashSet;
use std::time::{Duration, SystemTime};

#[derive(Debug, Default)]
pub struct GcPlan {
    pub reachable: usize,
    /// Unreachable objects old enough to delete, with their sizes.
    pub garbage: Vec<(Hash, u64)>,
    /// Unreachable but newer than the grace period (may belong to an in-flight snapshot).
    pub too_young: usize,
    /// The plan's grace period, which also protects clones still being stored.
    pub grace: Duration,
}

impl GcPlan {
    pub fn garbage_bytes(&self) -> u64 {
        self.garbage.iter().map(|(_, s)| s).sum()
    }
}

/// Deletes nothing.
pub fn gc_plan(repo: &Repo, grace: Duration) -> Result<GcPlan, RepoError> {
    let blobs = repo.blobs();
    let snapshots = repo.all_snapshot_ids()?;
    let objects = blobs.list()?;

    if snapshots.is_empty() && !objects.is_empty() {
        return Err(RepoError::Invalid(format!(
            "refusing to plan gc: the index has no snapshots but the store holds {} objects \
             (wrong or empty meta.db?)",
            objects.len()
        )));
    }

    let mut reachable: HashSet<Hash> = HashSet::new();
    for sid in snapshots {
        if !blobs.has(&sid)? {
            return Err(RepoError::Invalid(format!(
                "refusing to plan gc: snapshot {sid} is indexed but its object is missing; run `stemma verify`"
            )));
        }
        reachable.insert(sid);
        let info = repo.snapshot(&sid)?;
        reachable.insert(info.snapshot.manifest_id);
        // Any unreadable manifest means we can't know what it protects: abort.
        let manifest = repo.manifest_of(&sid).map_err(|e| {
            RepoError::Invalid(format!(
                "refusing to plan gc: cannot read manifest of snapshot {sid}: {e}"
            ))
        })?;
        for entry in manifest.entries() {
            reachable.extend(entry.chunks.iter().copied());
        }
    }

    let now = SystemTime::now();
    let mut plan = GcPlan {
        reachable: reachable.len(),
        grace,
        ..Default::default()
    };
    for id in objects {
        if reachable.contains(&id) {
            continue;
        }
        let stat = blobs.stat(&id)?;
        let age = now.duration_since(stat.modified).unwrap_or(Duration::ZERO);
        if age >= grace {
            plan.garbage.push((id, stat.size));
        } else {
            plan.too_young += 1;
        }
    }
    Ok(plan)
}

/// Deletes exactly the objects in `plan`, then the clones nothing points into any more (also ones
/// a project deletion or purge left behind). Returns how many objects were removed.
pub fn gc_execute(repo: &Repo, plan: &GcPlan) -> Result<usize, RepoError> {
    let garbage = plan.garbage.iter().map(|(id, _)| *id);
    Ok(remove_objects(repo, garbage, plan.grace)?.objects)
}

#[derive(Debug, Default)]
pub(super) struct Removed {
    pub objects: usize,
    pub bytes: u64,
    /// Left alone: written, or stored again, within the grace period.
    pub too_young: usize,
}

/// Deletes `ids`, then the clones nothing points into any more (docs/spec.md §5, "File objects").
/// Ages are read here, not when the caller planned: a save since then may have taken an object up
/// again, which refreshes its age.
pub(super) fn remove_objects(
    repo: &Repo,
    ids: impl IntoIterator<Item = Hash>,
    grace: Duration,
) -> Result<Removed, RepoError> {
    let blobs = repo.blobs();
    let now = SystemTime::now();
    let mut done = Removed::default();
    for id in ids {
        let Ok(stat) = blobs.stat(&id) else {
            continue; // already gone
        };
        if now.duration_since(stat.modified).unwrap_or(Duration::ZERO) < grace {
            done.too_young += 1;
        } else if blobs.delete(&id)? {
            done.objects += 1;
            done.bytes += stat.size;
        }
    }
    blobs.release_unused(grace)?;
    Ok(done)
}
