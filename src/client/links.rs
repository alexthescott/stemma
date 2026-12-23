//! Links live in the config directory, never inside the folder, so they can't end up in a
//! version or break when the folder is moved.

use super::creds;
use super::error::{ClientError, ClientResult};
use serde::{Deserialize, Serialize};
use std::path::Path;

const FILE: &str = "links.toml";
const LOCK_FILE: &str = "links.lock";

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Link {
    /// Absolute path of the local folder.
    pub dir: String,
    /// Server base URL, as keyed in the credentials file.
    pub server: String,
    pub project: String,
    /// The line this folder syncs to (by default one per device, e.g. `alex@laptop`).
    pub line: String,
    /// The version this folder last matched on the server. A different head on the line later
    /// means someone else changed it, and the next sync branches instead of overwriting.
    #[serde(default)]
    pub last_synced: Option<String>,
    /// When `last_synced` was recorded (unix seconds); absent in older links.
    #[serde(default)]
    pub last_synced_at: Option<u64>,
}

impl Link {
    /// Records that the folder now matches `snapshot` on the server (`None`: nothing yet).
    pub fn mark_synced(&mut self, snapshot: impl Into<Option<String>>) {
        self.last_synced = snapshot.into();
        self.last_synced_at = Some(crate::platform::now_secs());
    }
}

#[derive(Serialize, Deserialize, Default, Debug, PartialEq, Eq)]
pub struct Links {
    #[serde(default)]
    pub links: Vec<Link>,
}

pub fn load(dir: &Path) -> ClientResult<Links> {
    let path = dir.join(FILE);
    match std::fs::read_to_string(&path) {
        Ok(t) => toml::from_str(&t)
            .map_err(|e| ClientError::Local(format!("{} is not valid: {e}", path.display()))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Links::default()),
        Err(e) => Err(ClientError::local(
            format!("cannot read {}", path.display()),
            e,
        )),
    }
}

pub fn save(dir: &Path, links: &Links) -> ClientResult<()> {
    let text = toml::to_string_pretty(links).map_err(|e| ClientError::Local(e.to_string()))?;
    creds::write_private(dir, FILE, &text)
}

/// Changes the links as they are on disk right now. The server, the tray and the command line
/// all edit this file, so the read and the write are one step that holds a lock between them.
pub fn update<T>(
    dir: &Path,
    change: impl FnOnce(&mut Links) -> ClientResult<T>,
) -> ClientResult<T> {
    creds::create_private_dir(dir)
        .map_err(|e| ClientError::local("cannot create the config directory", e))?;
    let lock_path = dir.join(LOCK_FILE);
    let lock = crate::platform::private_file(&lock_path, false)
        .map_err(|e| ClientError::local("cannot open the links lock", e))?;
    lock.lock()
        .map_err(|e| ClientError::local("cannot lock the links", e))?;
    let mut all = load(dir)?;
    let out = change(&mut all)?;
    save(dir, &all)?;
    Ok(out)
}

/// A transfer can run for hours while other links change, so only this link is written, onto
/// the file as it is now. A link removed meanwhile stays removed.
pub fn store_one(dir: &Path, link: &Link) -> ClientResult<()> {
    update(dir, |all| {
        if let Some(l) = all.links.iter_mut().find(|l| l.dir == link.dir) {
            *l = link.clone();
        }
        Ok(())
    })
}

/// A short stable id for a folder, used to name its cache and lock files.
pub fn link_id(dir: &str) -> String {
    blake3::hash(dir.as_bytes()).to_hex()[..16].to_owned()
}

/// True when one folder is the same as, or inside, the other.
/// Compared by whole path components, case-insensitively where the filesystem usually is.
pub fn overlaps(a: &Path, b: &Path) -> bool {
    crate::platform::path_within(a, b) || crate::platform::path_within(b, a)
}

impl Links {
    /// Refuses a folder that is already linked or that nests with a linked one (two links covering
    /// the same files would fight each other). The link at `except`, if any, is not counted.
    fn check_free(&self, new: &Path, except: Option<usize>) -> ClientResult<()> {
        let others = self
            .links
            .iter()
            .enumerate()
            .filter(|(i, _)| Some(*i) != except)
            .map(|(_, l)| l);
        for l in others {
            let old = Path::new(&l.dir);
            if crate::platform::same_path(old, new) {
                return Err(ClientError::Refused(format!(
                    "{} is already linked to {:?} on {}; unlink it first",
                    new.display(),
                    l.project,
                    l.server
                )));
            }
            if overlaps(old, new) {
                return Err(ClientError::Refused(format!(
                    "{} overlaps {}, which is already linked to {:?}; linked folders may not contain each other",
                    new.display(),
                    l.dir,
                    l.project
                )));
            }
        }
        Ok(())
    }

    /// The same check `add` makes, for a caller that must know before it changes anything else.
    pub fn ensure_free(&self, new: &Path) -> ClientResult<()> {
        self.check_free(new, None)
    }

    pub fn add(&mut self, link: Link) -> ClientResult<()> {
        self.check_free(Path::new(&link.dir), None)?;
        self.links.push(link);
        Ok(())
    }

    /// For a moved folder: project, line and the version it last matched are kept.
    pub fn relink(&mut self, old_dir: &str, new_dir: &str) -> ClientResult<()> {
        let at = self
            .links
            .iter()
            .position(|l| l.dir == old_dir)
            .ok_or_else(|| ClientError::Invalid(format!("{old_dir} is not a linked folder")))?;
        self.check_free(Path::new(new_dir), Some(at))?;
        self.links[at].dir = new_dir.to_owned();
        Ok(())
    }

    /// Links matching a folder path or a project name.
    pub fn select(&self, what: &str) -> Vec<usize> {
        let typed = crate::platform::typed_path(Path::new(what));
        let as_path = crate::platform::canonicalize(&typed).ok();
        self.links
            .iter()
            .enumerate()
            .filter(|(_, l)| {
                l.project == what
                    || l.dir == what
                    || as_path
                        .as_deref()
                        .is_some_and(|p| crate::platform::same_path(p, Path::new(&l.dir)))
            })
            .map(|(i, _)| i)
            .collect()
    }

    /// [`select`](Self::select), refusing a name that matches nothing.
    pub fn matching(&self, what: &str) -> Result<Vec<usize>, String> {
        let hits = self.select(what);
        if hits.is_empty() {
            return Err(format!(
                "no linked folder or project matches {what:?}; see: stemma links"
            ));
        }
        Ok(hits)
    }

    /// The links `target` names, or every link when it is `None`; refuses when there are none.
    pub fn pick(&self, target: Option<&str>) -> Result<Vec<usize>, String> {
        let picked = match target {
            Some(t) => self.matching(t)?,
            None => (0..self.links.len()).collect(),
        };
        if picked.is_empty() {
            return Err("no folders are linked; use: stemma link <project> --dir <folder>".into());
        }
        Ok(picked)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn link(dir: &str, project: &str) -> Link {
        Link {
            dir: dir.into(),
            server: "http://stemma.local:8090".into(),
            project: project.into(),
            line: "alex@laptop".into(),
            last_synced: None,
            last_synced_at: None,
        }
    }

    #[test]
    fn a_long_transfer_saves_only_its_own_link() {
        let cfg = tempfile::tempdir().unwrap();
        let mut start = Links::default();
        start.add(link("/a/one", "p1")).unwrap();
        start.add(link("/b/two", "p2")).unwrap();
        start.add(link("/c/gone", "p3")).unwrap();
        save(cfg.path(), &start).unwrap();

        // Two transfers begin from the same picture of the file.
        let mut first = load(cfg.path()).unwrap().links[0].clone();
        let mut second = load(cfg.path()).unwrap().links[1].clone();
        let mut third = load(cfg.path()).unwrap().links[2].clone();
        // Meanwhile a folder is unlinked.
        update(cfg.path(), |all| {
            all.links.retain(|l| l.dir != "/c/gone");
            Ok(())
        })
        .unwrap();

        first.last_synced = Some("one-done".into());
        store_one(cfg.path(), &first).unwrap();
        second.last_synced = Some("two-done".into());
        store_one(cfg.path(), &second).unwrap();
        third.last_synced = Some("too-late".into());
        store_one(cfg.path(), &third).unwrap();

        let now = load(cfg.path()).unwrap();
        assert_eq!(now.links.len(), 2, "an unlinked folder must not come back");
        assert_eq!(now.links[0].last_synced.as_deref(), Some("one-done"));
        assert_eq!(now.links[1].last_synced.as_deref(), Some("two-done"));
    }

    #[test]
    fn updates_from_many_threads_all_land() {
        let cfg = tempfile::tempdir().unwrap();
        std::thread::scope(|s| {
            for i in 0..16 {
                let dir = cfg.path();
                s.spawn(move || {
                    update(dir, |all| all.add(link(&format!("/m/{i}"), "p"))).unwrap();
                });
            }
        });
        assert_eq!(load(cfg.path()).unwrap().links.len(), 16);
    }

    #[test]
    fn relinking_moves_the_folder_and_keeps_everything_else() {
        let mut l = Links::default();
        let mut a = link("/music/SCOTTY", "scotty");
        a.last_synced = Some("v1".into());
        l.add(a).unwrap();
        l.add(link("/music/OTHER", "other")).unwrap();
        l.relink("/music/SCOTTY", "/new/place/SCOTTY").unwrap();
        assert_eq!(l.links[0].dir, "/new/place/SCOTTY");
        assert_eq!(l.links[0].project, "scotty");
        assert_eq!(l.links[0].last_synced.as_deref(), Some("v1"));
        // Moving a folder somewhere inside its own old place is fine: it only has to be free of others.
        l.relink("/new/place/SCOTTY", "/new/place/SCOTTY/inner")
            .unwrap();
    }

    #[test]
    fn relinking_refuses_another_links_folder_and_unknown_folders() {
        let mut l = Links::default();
        l.add(link("/music/SCOTTY", "scotty")).unwrap();
        l.add(link("/music/OTHER", "other")).unwrap();
        let e = l.relink("/music/SCOTTY", "/music/OTHER").unwrap_err();
        assert!(
            matches!(e, ClientError::Refused(_)) && e.to_string().contains("already linked"),
            "{e}"
        );
        let e = l.relink("/music/SCOTTY", "/music/OTHER/sub").unwrap_err();
        assert!(e.to_string().contains("overlaps"), "{e}");
        let e = l.relink("/nowhere", "/x").unwrap_err();
        assert!(matches!(e, ClientError::Invalid(_)), "{e}");
        assert_eq!(
            l.links[0].dir, "/music/SCOTTY",
            "a refused relink changes nothing"
        );
    }

    #[test]
    fn overlapping_folders_cannot_both_be_linked() {
        let mut l = Links::default();
        l.add(link("/music/SCOTTY", "scotty")).unwrap();
        let refused = |e: ClientError, text: &str| {
            assert!(matches!(e, ClientError::Refused(_)), "{e:?}");
            assert!(e.to_string().contains(text), "{e}");
        };
        refused(
            l.add(link("/music/SCOTTY", "again")).unwrap_err(),
            "already linked",
        );
        refused(
            l.add(link("/music/SCOTTY/MYMusic", "sub")).unwrap_err(),
            "overlaps",
        );
        refused(l.add(link("/music", "parent")).unwrap_err(), "overlaps");
        // A sibling whose name merely starts the same is fine (path components, not prefixes).
        l.add(link("/music/SCOTTY2", "sibling")).unwrap();
        assert_eq!(l.links.len(), 2);
    }

    #[test]
    fn selecting_by_project_or_folder() {
        let mut l = Links::default();
        l.add(link("/a/one", "p1")).unwrap();
        l.add(link("/b/two", "p2")).unwrap();
        assert_eq!(l.select("p2"), vec![1]);
        assert_eq!(l.select("/a/one"), vec![0]);
        assert_empty!(l.select("nothing"));
    }

    #[test]
    fn round_trips_and_ids_are_stable() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(load(dir.path()).unwrap(), Links::default());
        let mut l = Links::default();
        let mut one = link("/a/one", "p1");
        one.last_synced = Some("ab".repeat(32));
        l.add(one).unwrap();
        save(dir.path(), &l).unwrap();
        assert_eq!(load(dir.path()).unwrap(), l);
        assert_eq!(link_id("/a/one"), link_id("/a/one"));
        assert_ne!(link_id("/a/one"), link_id("/a/two"));
        assert_eq!(link_id("/a/one").len(), 16);
    }
}
