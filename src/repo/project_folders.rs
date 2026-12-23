//! Each person's own folders on the project list. Nobody else sees them, they never sync, and
//! moving a project in or out changes nothing about the project (docs/spec.md, "Project folders").

use super::{ProjectId, Repo, RepoError, UserId};
use crate::db::{to_sql_int, QueryAll};
use rusqlite::{params, OptionalExtension, Transaction};
use std::collections::BTreeMap;

type Result<T> = std::result::Result<T, RepoError>;

pub const MAX_FOLDER_NAME_CHARS: usize = 64;
pub const MAX_FOLDERS: i64 = 200;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectFolder {
    pub id: i64,
    pub name: String,
}

fn folder_name(name: &str) -> Result<String> {
    let name = name.trim();
    if name.is_empty()
        || name.chars().count() > MAX_FOLDER_NAME_CHARS
        || name.chars().any(char::is_control)
    {
        return Err(RepoError::Invalid(format!(
            "a folder name is 1-{MAX_FOLDER_NAME_CHARS} characters with no control characters"
        )));
    }
    Ok(name.to_owned())
}

fn taken(e: rusqlite::Error, name: &str) -> RepoError {
    match e {
        rusqlite::Error::SqliteFailure(f, _)
            if f.code == rusqlite::ErrorCode::ConstraintViolation =>
        {
            RepoError::AlreadyExists(format!("folder {name:?}"))
        }
        e => e.into(),
    }
}

impl Repo {
    /// By name, case ignored.
    pub fn project_folders(&self, user_id: UserId) -> Result<Vec<ProjectFolder>> {
        Ok(self.conn.query_all(
            "SELECT id, name FROM project_folders WHERE user_id = ?1 ORDER BY name COLLATE NOCASE, id",
            [user_id],
            |r| {
                Ok(ProjectFolder {
                    id: r.get(0)?,
                    name: r.get(1)?,
                })
            },
        )?)
    }

    /// Which of this person's folders each placed project sits in.
    pub fn project_folder_placements(&self, user_id: UserId) -> Result<BTreeMap<ProjectId, i64>> {
        Ok(self.conn.query_all(
            "SELECT project_id, folder_id FROM project_folder_items WHERE user_id = ?1",
            [user_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?)
    }

    pub fn create_project_folder(&mut self, user_id: UserId, name: &str) -> Result<ProjectFolder> {
        let name = folder_name(name)?;
        let held: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM project_folders WHERE user_id = ?1",
            [user_id],
            |r| r.get(0),
        )?;
        if held >= MAX_FOLDERS {
            return Err(RepoError::Invalid(format!(
                "at most {MAX_FOLDERS} folders each"
            )));
        }
        let now = to_sql_int(self.now());
        self.conn
            .execute(
                "INSERT INTO project_folders (user_id, name, created_at) VALUES (?1, ?2, ?3)",
                params![user_id, name, now],
            )
            .map_err(|e| taken(e, &name))?;
        Ok(ProjectFolder {
            id: self.conn.last_insert_rowid(),
            name,
        })
    }

    pub fn rename_project_folder(
        &mut self,
        user_id: UserId,
        folder: i64,
        name: &str,
    ) -> Result<ProjectFolder> {
        let name = folder_name(name)?;
        let changed = self
            .conn
            .execute(
                "UPDATE project_folders SET name = ?3 WHERE id = ?2 AND user_id = ?1",
                params![user_id, folder, name],
            )
            .map_err(|e| taken(e, &name))?;
        if changed == 0 {
            return Err(no_folder());
        }
        Ok(ProjectFolder { id: folder, name })
    }

    /// The projects in it go back to the top of the list; nothing else changes.
    pub fn delete_project_folder(&mut self, user_id: UserId, folder: i64) -> Result<()> {
        let tx = self.conn.transaction()?;
        tx.execute(
            "DELETE FROM project_folder_items WHERE folder_id = ?2 AND user_id = ?1",
            params![user_id, folder],
        )?;
        let gone = tx.execute(
            "DELETE FROM project_folders WHERE id = ?2 AND user_id = ?1",
            params![user_id, folder],
        )?;
        if gone == 0 {
            return Err(no_folder());
        }
        tx.commit()?;
        Ok(())
    }

    /// `None` takes the project out of whichever folder it was in. The caller checks the person
    /// can see the project.
    pub fn place_project(
        &mut self,
        user_id: UserId,
        project: ProjectId,
        folder: Option<i64>,
    ) -> Result<()> {
        let Some(folder) = folder else {
            self.conn.execute(
                "DELETE FROM project_folder_items WHERE user_id = ?1 AND project_id = ?2",
                params![user_id, project],
            )?;
            return Ok(());
        };
        let theirs = self
            .conn
            .query_row(
                "SELECT 1 FROM project_folders WHERE id = ?2 AND user_id = ?1",
                params![user_id, folder],
                |_| Ok(()),
            )
            .optional()?;
        if theirs.is_none() {
            return Err(no_folder());
        }
        self.conn.execute(
            "INSERT INTO project_folder_items (user_id, project_id, folder_id) VALUES (?1, ?2, ?3)
             ON CONFLICT (user_id, project_id) DO UPDATE SET folder_id = excluded.folder_id",
            params![user_id, project, folder],
        )?;
        Ok(())
    }
}

/// Another person's folder answers the same as one that doesn't exist.
fn no_folder() -> RepoError {
    RepoError::NotFound("folder".into())
}

/// When two accounts become one, `from`'s folders join `into`'s: same-named folders merge, and
/// where both placed a project, `into`'s placement wins.
pub(super) fn merge_folders(tx: &Transaction<'_>, from: UserId, into: UserId) -> Result<()> {
    tx.execute(
        "UPDATE project_folder_items SET folder_id = (
             SELECT i.id FROM project_folders f JOIN project_folders i ON i.name = f.name
             WHERE f.id = project_folder_items.folder_id AND i.user_id = ?2)
         WHERE user_id = ?1 AND folder_id IN (
             SELECT f.id FROM project_folders f JOIN project_folders i ON i.name = f.name
             WHERE f.user_id = ?1 AND i.user_id = ?2)",
        params![from, into],
    )?;
    tx.execute(
        "UPDATE OR IGNORE project_folders SET user_id = ?2 WHERE user_id = ?1",
        params![from, into],
    )?;
    tx.execute(
        "UPDATE OR IGNORE project_folder_items SET user_id = ?2 WHERE user_id = ?1",
        params![from, into],
    )?;
    forget_user(tx, from)
}

pub(super) fn forget_user(tx: &Transaction<'_>, user: UserId) -> Result<()> {
    tx.execute(
        "DELETE FROM project_folder_items WHERE user_id = ?1",
        [user],
    )?;
    tx.execute("DELETE FROM project_folders WHERE user_id = ?1", [user])?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repo::{DataDir, Role};
    use tempfile::TempDir;

    fn node() -> (TempDir, Repo) {
        let dir = TempDir::new().unwrap();
        let dd = DataDir::init(&dir.path().join("store")).unwrap();
        let repo = Repo::open(&dd).unwrap().with_clock(|| 100);
        (dir, repo)
    }

    fn user(r: &mut Repo, name: &str) -> UserId {
        r.create_user_with_role(name, "$argon2id$x", Role::Member)
            .unwrap()
    }

    fn names(r: &Repo, u: UserId) -> Vec<String> {
        r.project_folders(u)
            .unwrap()
            .into_iter()
            .map(|f| f.name)
            .collect()
    }

    #[test]
    fn folders_belong_to_one_person() {
        let (_d, mut r) = node();
        let p = r.create_project("song").unwrap();
        let alex = user(&mut r, "alex");
        let sam = user(&mut r, "sam");
        let demos = r.create_project_folder(alex, "  demos ").unwrap();
        assert_eq!(demos.name, "demos");
        r.place_project(alex, p, Some(demos.id)).unwrap();

        assert_eq!(names(&r, alex), ["demos"]);
        assert_empty!(names(&r, sam));
        assert_empty!(r.project_folder_placements(sam).unwrap());
        // Sam can neither use nor change Alex's folder, and is told only that it isn't there.
        assert!(matches!(
            r.place_project(sam, p, Some(demos.id)),
            Err(RepoError::NotFound(_))
        ));
        assert!(r.rename_project_folder(sam, demos.id, "x").is_err());
        assert!(r.delete_project_folder(sam, demos.id).is_err());
        assert_eq!(r.project_folder_placements(alex).unwrap()[&p], demos.id);

        // The same name is fine for someone else.
        r.create_project_folder(sam, "demos").unwrap();
        assert!(matches!(
            r.create_project_folder(alex, "demos"),
            Err(RepoError::AlreadyExists(_))
        ));
    }

    #[test]
    fn a_project_sits_in_one_folder_and_deleting_the_folder_frees_it() {
        let (_d, mut r) = node();
        let p = r.create_project("song").unwrap();
        let alex = user(&mut r, "alex");
        let a = r.create_project_folder(alex, "a").unwrap();
        let b = r.create_project_folder(alex, "b").unwrap();
        r.place_project(alex, p, Some(a.id)).unwrap();
        r.place_project(alex, p, Some(b.id)).unwrap();
        assert_eq!(r.project_folder_placements(alex).unwrap()[&p], b.id);
        r.delete_project_folder(alex, b.id).unwrap();
        assert_empty!(r.project_folder_placements(alex).unwrap());
        assert_eq!(names(&r, alex), ["a"]);
        assert_eq!(r.project_id("song").unwrap(), p);

        r.place_project(alex, p, Some(a.id)).unwrap();
        r.place_project(alex, p, None).unwrap();
        assert_empty!(r.project_folder_placements(alex).unwrap());
    }

    #[test]
    fn names_are_checked() {
        let (_d, mut r) = node();
        let alex = user(&mut r, "alex");
        for bad in ["", "   ", "a\nb", &"x".repeat(MAX_FOLDER_NAME_CHARS + 1)] {
            assert!(r.create_project_folder(alex, bad).is_err(), "{bad:?}");
        }
        let f = r.create_project_folder(alex, "old").unwrap();
        r.create_project_folder(alex, "taken").unwrap();
        assert!(r.rename_project_folder(alex, f.id, "taken").is_err());
        r.rename_project_folder(alex, f.id, "new").unwrap();
        assert_eq!(names(&r, alex), ["new", "taken"]);
    }

    #[test]
    fn removing_a_person_or_a_project_leaves_no_rows() {
        let (_d, mut r) = node();
        let p = r.create_project("song").unwrap();
        let alex = user(&mut r, "alex");
        let sam = user(&mut r, "sam");
        let f = r.create_project_folder(sam, "f").unwrap();
        r.place_project(sam, p, Some(f.id)).unwrap();
        let g = r.create_project_folder(alex, "g").unwrap();
        r.place_project(alex, p, Some(g.id)).unwrap();

        r.remove_user("sam").unwrap();
        assert_empty!(r.project_folders(sam).unwrap());

        r.archive_project(p).unwrap();
        r.delete_project(crate::repo::Confirmed::for_test(p))
            .unwrap();
        assert_empty!(r.project_folder_placements(alex).unwrap());
        assert_eq!(names(&r, alex), ["g"]);
    }

    #[test]
    fn merged_accounts_keep_both_peoples_folders() {
        let (_d, mut r) = node();
        let p = r.create_project("p").unwrap();
        let q = r.create_project("q").unwrap();
        let from = user(&mut r, "from");
        let into = user(&mut r, "into");
        let f_mixes = r.create_project_folder(from, "mixes").unwrap();
        let f_only = r.create_project_folder(from, "only mine").unwrap();
        let i_mixes = r.create_project_folder(into, "mixes").unwrap();
        r.place_project(from, p, Some(f_mixes.id)).unwrap();
        r.place_project(from, q, Some(f_only.id)).unwrap();
        r.place_project(into, q, Some(i_mixes.id)).unwrap();

        let tx = r.conn.transaction().unwrap();
        merge_folders(&tx, from, into).unwrap();
        tx.commit().unwrap();

        assert_eq!(names(&r, into), ["mixes", "only mine"]);
        assert_empty!(names(&r, from));
        let placed = r.project_folder_placements(into).unwrap();
        assert_eq!(placed[&p], i_mixes.id);
        assert_eq!(placed[&q], i_mixes.id, "into's own placement wins");
    }
}
