//! Reconciling a linked folder with its line, end to end (files-only mode).
//!
//! `inspect` is read-only: it compares the folder, the version it last matched and the node's
//! newest version, and returns a plan. `apply`, `stash_update`, `reapply` and `take_theirs`
//! change the folder, each only through the engines in `mergeapply`, `stash` and `down`, and
//! only on an explicit call. Pushing is `sync::sync_once`, unchanged.
//!
//! A small cache of the base version's file list is kept in the config directory so a folder's
//! changes can still be listed while the node is unreachable.

mod cmdline;
mod inspecting;
mod linking;
mod reconciling;
mod report;
pub use cmdline::*;
pub use inspecting::*;
pub use linking::*;
pub use reconciling::*;

#[cfg(test)]
mod tests {
    use super::*;

    use super::super::down::{Entry, TRASH_DIR};
    use super::super::error::ClientError;

    use super::super::links::{link_id, Link};

    use super::super::reconcile::Choice;

    use super::super::status::FolderState;

    use std::fs;
    use std::path::Path;

    use crate::client::links;

    #[test]
    fn base_cache_round_trips_and_only_answers_for_its_own_version() {
        let cfg = tempfile::tempdir().unwrap();
        let e = vec![Entry {
            path: "a".into(),
            size: 1,
            hash: "h".into(),
            executable: false,
        }];
        save_base_cache(cfg.path(), "id", "v1", &e);
        assert_eq!(load_base_cache(cfg.path(), "id", "v1"), Some(e));
        assert_eq!(load_base_cache(cfg.path(), "id", "v2"), None);
        assert_eq!(load_base_cache(cfg.path(), "other", "v1"), None);
    }

    fn link_at(dir: &str) -> Link {
        Link {
            dir: dir.into(),
            server: "http://127.0.0.1:1".into(),
            project: "p".into(),
            line: "main".into(),
            last_synced: Some("v1".into()),
            last_synced_at: None,
        }
    }

    #[test]
    fn a_moved_folders_saved_state_follows_it_and_forgetting_removes_it() {
        let cfg = tempfile::tempdir().unwrap();
        let (old, new) = (link_id("/old/place"), link_id("/new/place"));
        fs::create_dir_all(cfg.path().join("transfers")).unwrap();
        for name in state_files(&old) {
            fs::write(cfg.path().join(name), "x").unwrap();
        }
        move_state(cfg.path(), &old, &new);
        for (o, n) in state_files(&old).iter().zip(state_files(&new)) {
            assert!(!cfg.path().join(o).exists(), "{o} should have moved");
            assert!(cfg.path().join(n).exists());
        }
        forget(cfg.path(), &link_at("/new/place"));
        assert!(state_files(&new)
            .iter()
            .all(|n| !cfg.path().join(n).exists()));
    }

    #[test]
    fn relinking_needs_a_folder_that_holds_files() {
        let cfg = tempfile::tempdir().unwrap();
        links::save(
            cfg.path(),
            &links::Links {
                links: vec![link_at("/gone")],
            },
        )
        .unwrap();
        let empty = tempfile::tempdir().unwrap();
        let e = relink(cfg.path(), "/gone", empty.path()).unwrap_err();
        assert!(
            matches!(e, ClientError::Refused(_)) && e.to_string().contains("empty"),
            "{e}"
        );
        // Only the recovery folder inside is still "empty".
        fs::create_dir_all(empty.path().join(TRASH_DIR)).unwrap();
        assert!(relink(cfg.path(), "/gone", empty.path()).is_err());
        let missing = relink(cfg.path(), "/gone", Path::new("/definitely/not/here")).unwrap_err();
        assert!(matches!(missing, ClientError::Local(_)), "{missing}");

        let moved = tempfile::tempdir().unwrap();
        fs::write(moved.path().join("song.als"), "x").unwrap();
        let l = relink(cfg.path(), "/gone", moved.path()).unwrap();
        assert_eq!(l.last_synced.as_deref(), Some("v1"));
        assert_eq!(links::load(cfg.path()).unwrap().links[0].dir, l.dir);
    }

    #[test]
    fn flip_swaps_mine_and_theirs_only() {
        assert_eq!(flip(Choice::Mine), Choice::Theirs);
        assert_eq!(flip(Choice::Theirs), Choice::Mine);
        assert_eq!(flip(Choice::Both), Choice::Both);
    }

    #[test]
    fn a_missing_folder_and_a_never_synced_link_need_no_network() {
        let cfg = tempfile::tempdir().unwrap();
        let mut link = Link {
            dir: "/definitely/not/here".into(),
            server: "http://127.0.0.1:1".into(),
            project: "p".into(),
            line: "main".into(),
            last_synced: Some("v1".into()),
            last_synced_at: None,
        };
        assert_eq!(
            inspect(&link, cfg.path()).unwrap().state,
            FolderState::FolderMissing
        );
        let here = tempfile::tempdir().unwrap();
        link.dir = here.path().to_string_lossy().into_owned();
        link.last_synced = None;
        assert_eq!(
            inspect(&link, cfg.path()).unwrap().state,
            FolderState::NeverSynced
        );
    }
}
