//! When each file of a version arrived and last changed, read from the history behind it. The
//! store keeps no file times (spec §4), so these are version times: docs/decisions/2026-12-20-file-dates.md.

use super::{Repo, RepoError};
use crate::model::{Hash, Manifest};
use std::collections::{BTreeMap, HashMap};

type Result<T> = std::result::Result<T, RepoError>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PathDates {
    /// The version that brought the path in, the last time it was missing before.
    pub added: u64,
    /// The newest version that gave the path different content.
    pub changed: u64,
    pub changed_by: String,
}

impl Repo {
    /// For every file in `head`, along its first-parent history (a merge counts for what it
    /// brought in, as in `log_touching`).
    pub fn path_dates(&self, head: &Hash) -> Result<BTreeMap<String, PathDates>> {
        let mut cur = self.snapshot(head)?;
        let mut cur_manifest = self.manifest_by_id(&cur.snapshot.manifest_id)?;
        // path -> (its content in `cur`, the version that last changed it, if found yet)
        let mut open: HashMap<String, (Hash, Option<(u64, String)>)> = cur_manifest
            .entries()
            .iter()
            .map(|e| (e.path.clone(), (e.file_hash, None)))
            .collect();
        let mut out = BTreeMap::new();
        while !open.is_empty() {
            let parent = match cur.snapshot.parents.first() {
                Some(p) => Some(self.snapshot(p)?),
                None => None,
            };
            let before = match &parent {
                Some(p) if p.snapshot.manifest_id == cur.snapshot.manifest_id => cur_manifest,
                Some(p) => self.manifest_by_id(&p.snapshot.manifest_id)?,
                None => Manifest::with_dirs(Vec::new(), Vec::new())?,
            };
            let at = cur.snapshot.timestamp;
            let author = &cur.snapshot.author;
            open.retain(|path, (hash, changed)| {
                let earlier = before
                    .entries()
                    .binary_search_by(|e| e.path.as_str().cmp(path))
                    .ok()
                    .map(|i| before.entries()[i].file_hash);
                if earlier != Some(*hash) && changed.is_none() {
                    *changed = Some((at, author.clone()));
                }
                match earlier {
                    Some(h) => {
                        *hash = h;
                        true
                    }
                    None => {
                        let (changed, changed_by) = changed.take().unwrap_or_default();
                        out.insert(
                            path.clone(),
                            PathDates {
                                added: at,
                                changed,
                                changed_by,
                            },
                        );
                        false
                    }
                }
            });
            match parent {
                Some(p) => {
                    cur = p;
                    cur_manifest = before;
                }
                None => break,
            }
        }
        Ok(out)
    }

    fn manifest_by_id(&self, id: &Hash) -> Result<Manifest> {
        Ok(Manifest::decode_stored(&self.blobs.get(id)?, id)?)
    }
}

#[cfg(test)]
mod tests {
    use crate::repo::testkit::{by, manifest};
    use crate::repo::{DataDir, Repo};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Arc;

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

        let dates = r.path_dates(&head).unwrap();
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
        let d = &r.path_dates(&head).unwrap()["a"];
        assert_eq!(d.added, log[2].snapshot.timestamp);
        assert_eq!(d.changed, log[1].snapshot.timestamp);
        assert_eq!(d.changed_by, "ben");
    }
}
