//! Archiving: the gentle kind of delete.
//!
//! An archived project keeps its whole history, every line and every object. It is only hidden
//! (from lists, peers, sync and uploads) and read-only until restored. Nothing is removed, so the
//! node's history is untouched. The permanent kind of delete is in `delete.rs`.

use super::{ProjectId, ProjectInfo, Repo, RepoError, Result, Role};
use crate::db::to_sql_int;
use crate::repo::access::Access;
use rusqlite::{params, OptionalExtension};

/// An archived project, as shown in the "Archived" list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchivedProject {
    pub project: ProjectInfo,
    pub access: Access,
    /// Unix seconds when it was archived.
    pub archived_at: i64,
}

impl Repo {
    pub fn is_archived(&self, project: ProjectId) -> Result<bool> {
        let at: Option<Option<i64>> = self
            .conn
            .query_row(
                "SELECT archived_at FROM projects WHERE id = ?1",
                [project],
                |r| r.get(0),
            )
            .optional()?;
        match at {
            None => Err(RepoError::NotFound(format!("project #{project}"))),
            Some(at) => Ok(at.is_some()),
        }
    }

    /// Hides the project and makes it read-only. Keeps everything. Archiving twice is an error
    /// so the original date is never silently replaced.
    pub fn archive_project(&mut self, project: ProjectId) -> Result<()> {
        let now = to_sql_int(self.now());
        let n = self.conn.execute(
            "UPDATE projects SET archived_at = ?2 WHERE id = ?1 AND archived_at IS NULL",
            params![project, now],
        )?;
        if n == 0 {
            return Err(RepoError::Invalid("project is already archived".into()));
        }
        Ok(())
    }

    pub fn restore_project(&mut self, project: ProjectId) -> Result<()> {
        let n = self.conn.execute(
            "UPDATE projects SET archived_at = NULL WHERE id = ?1 AND archived_at IS NOT NULL",
            [project],
        )?;
        if n == 0 {
            return Err(RepoError::Invalid("project is not archived".into()));
        }
        Ok(())
    }

    /// Archived projects this person can see, newest archive first.
    pub fn archived_projects_for(&self, user_id: i64, role: Role) -> Result<Vec<ArchivedProject>> {
        self.archived_projects_impl(Some((user_id, role)))
    }

    /// Every archived project, for the local operator (the CLI), who is not a web user.
    pub fn archived_projects_all(&self) -> Result<Vec<ArchivedProject>> {
        self.archived_projects_impl(None)
    }

    fn archived_projects_impl(&self, who: Option<(i64, Role)>) -> Result<Vec<ArchivedProject>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, name, forked_from_project, forked_from_snapshot, archived_at
               FROM projects WHERE archived_at IS NOT NULL ORDER BY archived_at DESC, name",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<i64>>(2)?,
                r.get::<_, Option<String>>(3)?,
                r.get::<_, i64>(4)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (id, name, from_project, from_snapshot, archived_at) = row?;
            let access = match who {
                Some((user_id, role)) => self.access(id, user_id, role)?,
                None => Access::Owner,
            };
            if access == Access::None {
                continue;
            }
            let forked_from = match (from_project, from_snapshot) {
                (Some(p), Some(s)) => Some((p, super::hash_col(s)?)),
                _ => None,
            };
            out.push(ArchivedProject {
                project: ProjectInfo {
                    id,
                    name,
                    forked_from,
                },
                access,
                archived_at,
            });
        }
        Ok(out)
    }
}
