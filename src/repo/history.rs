//! What each version changed, read once and kept: the questions "which versions touched this path"
//! and "when did this file arrive" are then answered without opening a file list again.

use super::{Repo, RepoError, SnapshotInfo};
use crate::locks::LockOrRecover;
use crate::model::{Hash, Manifest};
use crate::store::BlobStore;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex};

type Result<T> = std::result::Result<T, RepoError>;

/// Paths a version changed against its first parent, each list sorted.
#[derive(Default, Debug, PartialEq, Eq)]
pub struct Diff {
    added: Vec<String>,
    changed: Vec<String>,
    /// The same bytes with a different executable bit: a version of the file, but not a new date.
    mode: Vec<String>,
    removed: Vec<String>,
}

impl Diff {
    fn between(before: Option<&Manifest>, now: &Manifest) -> Self {
        let mut out = Self::default();
        let mut old = before.map_or(&[][..], Manifest::entries).iter().peekable();
        // Both lists are sorted by path.
        for e in now.entries() {
            while let Some(o) = old.next_if(|o| o.path < e.path) {
                out.removed.push(o.path.clone());
            }
            match old.next_if(|o| o.path == e.path) {
                None => out.added.push(e.path.clone()),
                Some(o) if o.file_hash != e.file_hash => out.changed.push(e.path.clone()),
                Some(o) if o.executable != e.executable => out.mode.push(e.path.clone()),
                Some(_) => {}
            }
        }
        out.removed.extend(old.map(|o| o.path.clone()));
        out
    }

    fn lists(&self) -> [&Vec<String>; 4] {
        [&self.added, &self.changed, &self.mode, &self.removed]
    }

    fn len(&self) -> usize {
        self.lists().iter().map(|l| l.len()).sum()
    }

    /// Whether `path`, or anything under it as a folder, is in here.
    fn touches(&self, path: &str) -> bool {
        let inside = format!("{path}/");
        self.lists().iter().any(|l| {
            l.binary_search_by(|p| p.as_str().cmp(path)).is_ok() || {
                let i = l.partition_point(|p| p.as_str() < inside.as_str());
                l.get(i).is_some_and(|p| p.starts_with(&inside))
            }
        })
    }
}

/// A version's file list and its first parent's.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Step {
    before: Option<Hash>,
    now: Hash,
}

/// A history to be asked about: rows only, no file list opened yet.
pub struct Steps {
    log: Vec<SnapshotInfo>,
    steps: Vec<Step>,
}

/// About this many paths are kept, over all versions (some tens of MB at most).
const PATHS_KEPT: usize = 400_000;
const READERS: usize = 4;

/// Diffs already read, shared by every request. A version never changes, so they never go stale.
#[derive(Default)]
pub struct Diffs(Mutex<(HashMap<Step, Arc<Diff>>, usize)>);

impl Diffs {
    fn of(&self, blobs: &dyn BlobStore, steps: &[Step]) -> Result<Vec<Arc<Diff>>> {
        let mut found: HashMap<Step, Arc<Diff>> = {
            let kept = self.0.lock_or_recover();
            steps
                .iter()
                .filter_map(|s| Some((*s, kept.0.get(s)?.clone())))
                .collect()
        };
        let mut seen = HashSet::new();
        let missing: Vec<Step> = steps
            .iter()
            .filter(|s| !found.contains_key(s) && seen.insert(**s))
            .copied()
            .collect();
        // Runs of neighbours: a version's file list is also the one its child is compared with.
        let runs: Vec<&[Step]> = missing
            .chunks(missing.len().div_ceil(READERS).max(1))
            .collect();
        for run in crate::parallel::try_map(&runs, READERS, |run| read_run(blobs, run)) {
            for (step, diff) in run.transpose()?.unwrap_or_default() {
                found.insert(step, Arc::new(diff));
            }
        }
        let mut kept = self.0.lock_or_recover();
        for s in &missing {
            let diff = &found[s];
            if kept.1 + diff.len() > PATHS_KEPT {
                *kept = Default::default();
            }
            if kept.0.insert(*s, diff.clone()).is_none() {
                kept.1 += diff.len();
            }
        }
        drop(kept);
        Ok(steps.iter().map(|s| found[s].clone()).collect())
    }
}

fn read_run(blobs: &dyn BlobStore, run: &[Step]) -> Result<Vec<(Step, Diff)>> {
    let mut last: Option<(Hash, Arc<Manifest>)> = None;
    let mut out = Vec::with_capacity(run.len());
    for step in run {
        let read = |id: &Hash, last: &Option<(Hash, Arc<Manifest>)>| -> Result<Arc<Manifest>> {
            match last {
                Some((had, m)) if had == id => Ok(m.clone()),
                _ => Ok(Arc::new(Manifest::decode_stored(&blobs.get(id)?, id)?)),
            }
        };
        let now = read(&step.now, &last)?;
        let before = match &step.before {
            Some(b) if *b == step.now => Some(now.clone()),
            Some(b) => Some(read(b, &last)?),
            None => None,
        };
        out.push((*step, Diff::between(before.as_deref(), &now)));
        last = step.before.zip(before);
    }
    Ok(out)
}

impl Repo {
    /// The first half of [`Steps::touching`], the half that needs the database.
    pub fn steps_of(&self, log: Vec<SnapshotInfo>) -> Result<Steps> {
        let manifests: HashMap<Hash, Hash> =
            log.iter().map(|i| (i.id, i.snapshot.manifest_id)).collect();
        let steps = log
            .iter()
            .map(|i| {
                let before = match i.snapshot.parents.first() {
                    None => None,
                    Some(p) => Some(match manifests.get(p) {
                        Some(m) => *m,
                        // Forked from a version outside this line's history.
                        None => self.snapshot(p)?.snapshot.manifest_id,
                    }),
                };
                Ok(Step {
                    before,
                    now: i.snapshot.manifest_id,
                })
            })
            .collect::<Result<_>>()?;
        Ok(Steps { log, steps })
    }

    /// The history behind `head` along first parents, newest first, for [`Steps::dates`].
    pub fn first_parent_steps(&self, head: &Hash) -> Result<Steps> {
        let mut log = vec![self.snapshot(head)?];
        while let Some(p) = log.last().and_then(|i| i.snapshot.parents.first()).copied() {
            log.push(self.snapshot(&p)?);
        }
        self.steps_of(log)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PathDates {
    /// The version that brought the path in, the last time it was missing before.
    pub added: u64,
    /// The newest version that gave the path different content.
    pub changed: u64,
    pub changed_by: String,
}

impl Steps {
    pub fn into_log(self) -> Vec<SnapshotInfo> {
        self.log
    }

    /// The versions that changed `path` (a file, or everything under a folder). A version counts
    /// when the path differs from its first parent, so a merge counts only for what it brought in.
    pub fn touching(
        self,
        diffs: &Diffs,
        blobs: &dyn BlobStore,
        path: &str,
    ) -> Result<Vec<SnapshotInfo>> {
        let path = path.trim_matches('/');
        let found = diffs.of(blobs, &self.steps)?;
        Ok(self
            .log
            .into_iter()
            .zip(found)
            .filter(|(_, d)| d.touches(path))
            .map(|(i, _)| i)
            .collect())
    }

    /// For every file of the newest version, when it arrived and last changed: `self` must be a
    /// [`Repo::first_parent_steps`].
    pub fn dates(
        &self,
        diffs: &Diffs,
        blobs: &dyn BlobStore,
    ) -> Result<BTreeMap<String, PathDates>> {
        let found = diffs.of(blobs, &self.steps)?;
        // Newest first, so the first thing said about a path is its last change.
        let mut changed: HashMap<&str, (u64, &str)> = HashMap::new();
        let mut settled: HashSet<&str> = HashSet::new();
        let mut out = BTreeMap::new();
        for (info, diff) in self.log.iter().zip(&found) {
            let here = (info.snapshot.timestamp, info.snapshot.author.as_str());
            for p in &diff.removed {
                // Gone since, unless something newer brought it back (then it is settled already).
                settled.insert(p);
            }
            for p in diff
                .changed
                .iter()
                .filter(|p| !settled.contains(p.as_str()))
            {
                changed.entry(p).or_insert(here);
            }
            for p in &diff.added {
                if settled.insert(p) {
                    let (at, by) = changed.get(p.as_str()).copied().unwrap_or(here);
                    out.insert(
                        p.clone(),
                        PathDates {
                            added: here.0,
                            changed: at,
                            changed_by: by.to_owned(),
                        },
                    );
                }
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use crate::repo::testkit::{by, manifest};
    use crate::repo::{DataDir, Repo};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Arc;

    fn dates(
        r: &Repo,
        head: &crate::model::Hash,
    ) -> Result<std::collections::BTreeMap<String, super::PathDates>, crate::repo::RepoError> {
        r.first_parent_steps(head)?
            .dates(&super::Diffs::default(), r.blobs())
    }

    /// A store whose clock moves on 100 s at each version.
    fn ticking() -> (tempfile::TempDir, Repo) {
        let dir = tempfile::TempDir::new().unwrap();
        let dd = DataDir::init(&dir.path().join("store")).unwrap();
        let t = Arc::new(AtomicU64::new(1000));
        let repo = Repo::open(&dd)
            .unwrap()
            .with_clock(move || t.fetch_add(100, Ordering::SeqCst));
        (dir, repo)
    }

    #[test]
    fn a_file_is_added_once_and_changed_by_whoever_last_gave_it_new_content() {
        let (_d, mut r) = ticking();
        let p = r.create_project("p").unwrap();
        let v1 = manifest(&r, &[("mix.wav", b"take 1"), ("notes.txt", b"hi")]);
        r.commit(p, "main", &v1, by("ana", "first")).unwrap();
        let v2 = manifest(&r, &[("mix.wav", b"take 2"), ("notes.txt", b"hi")]);
        r.commit(p, "main", &v2, by("ben", "new take")).unwrap();
        // Moving it away and back starts it over; an untouched file keeps its dates.
        let v3 = manifest(&r, &[("notes.txt", b"hi"), ("lyrics.txt", b"la")]);
        r.commit(p, "main", &v3, by("ana", "lyrics")).unwrap();
        let v4 = manifest(
            &r,
            &[
                ("notes.txt", b"hi"),
                ("lyrics.txt", b"la"),
                ("mix.wav", b"take 2"),
            ],
        );
        let head = r.commit(p, "main", &v4, by("cy", "mix back")).unwrap();

        let dates = dates(&r, &head).unwrap();
        let get = |p: &str| {
            let d = &dates[p];
            (d.added, d.changed, d.changed_by.as_str())
        };
        let log = r.log(p, "main").unwrap(); // newest first
        let (t1, t3, t4) = (
            log[3].snapshot.timestamp,
            log[1].snapshot.timestamp,
            log[0].snapshot.timestamp,
        );
        assert_eq!(get("notes.txt"), (t1, t1, "ana"));
        assert_eq!(get("lyrics.txt"), (t3, t3, "ana"));
        assert_eq!(get("mix.wav"), (t4, t4, "cy"));
        assert_eq!(dates.len(), 3);
    }

    #[test]
    fn a_file_changed_in_a_middle_version_is_dated_there_not_at_the_head() {
        let (_d, mut r) = ticking();
        let p = r.create_project("p").unwrap();
        r.commit(p, "main", &manifest(&r, &[("a", b"1")]), by("ana", "1"))
            .unwrap();
        r.commit(p, "main", &manifest(&r, &[("a", b"2")]), by("ben", "2"))
            .unwrap();
        let head = r
            .commit(
                p,
                "main",
                &manifest(&r, &[("a", b"2"), ("b", b"x")]),
                by("cy", "3"),
            )
            .unwrap();
        let log = r.log(p, "main").unwrap();
        let d = &dates(&r, &head).unwrap()["a"];
        assert_eq!(d.added, log[2].snapshot.timestamp);
        assert_eq!(d.changed, log[1].snapshot.timestamp);
        assert_eq!(d.changed_by, "ben");
    }
}
