//! Per-project access. Everyone, admins included, needs a membership row; a
//! project is private to its members. Admins manage accounts, not other people's
//! projects. "No access" is reported as not-found so the existence of a project
//! is not revealed to people who can't see it.

use super::{ProjectId, ProjectInfo, Repo, RepoError, Role};
use crate::model::Hash;
use rusqlite::{params, OptionalExtension};

type Result<T> = std::result::Result<T, RepoError>;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Access {
    None,
    /// Browse, download, preview, fork into a project of their own.
    Viewer,
    /// Also upload new versions and create lines.
    Editor,
    /// Also share the project with others.
    Owner,
}

impl Access {
    pub fn as_str(self) -> &'static str {
        match self {
            Access::None => "none",
            Access::Viewer => "viewer",
            Access::Editor => "editor",
            Access::Owner => "owner",
        }
    }

    /// Roles that can be granted; `none` is "remove the membership" instead.
    pub fn parse_grantable(s: &str) -> Result<Self> {
        match s {
            "viewer" => Ok(Access::Viewer),
            "editor" => Ok(Access::Editor),
            "owner" => Ok(Access::Owner),
            other => Err(RepoError::Invalid(format!(
                "unknown access level {other:?} (use viewer, editor or owner)"
            ))),
        }
    }

    fn parse_stored(s: &str) -> Self {
        Self::parse_grantable(s).unwrap_or(Access::None)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Member {
    pub user: String,
    pub access: Access,
    pub pending: bool,
    /// Created (or forked) the project: always an owner, so the UI offers no controls for them.
    pub creator: bool,
}

impl Repo {
    /// What this person may do to the project. Only a membership row counts: being an
    /// account admin grants no access to anyone's projects (`_role` is kept so callers
    /// don't change, and so a future policy can use it).
    pub fn access(&self, project: ProjectId, user_id: i64, _role: Role) -> Result<Access> {
        let stored: Option<String> = self
            .conn
            .query_row(
                "SELECT role FROM project_members WHERE project_id = ?1 AND user_id = ?2",
                params![project, user_id],
                |r| r.get(0),
            )
            .optional()?;
        Ok(stored.map_or(Access::None, |s| Access::parse_stored(&s)))
    }

    /// Looks the project up and checks the caller may do `need` to it.
    /// No access at all is `NotFound`; some access but not enough is `Forbidden`.
    pub fn require(
        &self,
        project: &str,
        user_id: i64,
        role: Role,
        need: Access,
    ) -> Result<ProjectId> {
        let id = self.require_incl_archived(project, user_id, role, need)?;
        if self.is_archived(id)? {
            return Err(RepoError::Forbidden(format!(
                "project {project:?} is archived; restore it first"
            )));
        }
        Ok(id)
    }

    /// Like [`Repo::require`] but also finds archived projects (to restore or delete them).
    pub fn require_incl_archived(
        &self,
        project: &str,
        user_id: i64,
        role: Role,
        need: Access,
    ) -> Result<ProjectId> {
        let id = self
            .project_id(project)
            .map_err(|_| RepoError::NotFound(format!("project {project:?}")))?;
        let have = self.access(id, user_id, role)?;
        if have == Access::None {
            return Err(RepoError::NotFound(format!("project {project:?}")));
        }
        if have < need {
            return Err(RepoError::Forbidden(format!(
                "you have {} access to {project:?}; {} is required",
                have.as_str(),
                need.as_str()
            )));
        }
        Ok(id)
    }

    /// Whether `snapshot` is in this project's own history: reachable from the head of
    /// any of its lines. Snapshot ids resolve globally, so without this check a bare id
    /// from a project you can't see would be readable through a project you can.
    pub fn snapshot_in_project(&self, project: ProjectId, snapshot: &Hash) -> Result<bool> {
        // Two cheap checks first; most requests are for a head or for a version this project made.
        // Only a version inherited through a fork needs the walk back through history.
        let hex = snapshot.to_hex();
        let direct: Option<i64> = self
            .conn
            .query_row(
                "SELECT 1 WHERE EXISTS (SELECT 1 FROM lines WHERE project_id = ?1 AND head_snapshot_id = ?2)
                    OR EXISTS (SELECT 1 FROM snapshots WHERE id = ?2 AND project_id = ?1)",
                params![project, hex],
                |r| r.get(0),
            )
            .optional()?;
        if direct.is_some() {
            return Ok(true);
        }
        Ok(self
            .conn
            .query_row(
                "WITH RECURSIVE reach(id) AS (
                     SELECT head_snapshot_id FROM lines WHERE project_id = ?1 AND head_snapshot_id IS NOT NULL
                     UNION
                     SELECT p.parent_id FROM snapshot_parents p JOIN reach ON p.snapshot_id = reach.id
                 ) SELECT 1 FROM reach WHERE id = ?2 LIMIT 1",
                params![project, snapshot.to_hex()],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }

    /// Like `resolve`, but the result must belong to this project's history.
    pub fn resolve_in(&self, project: ProjectId, reference: &str) -> Result<Hash> {
        let snap = self.resolve(project, reference)?;
        if !self.snapshot_in_project(project, &snap)? {
            return Err(RepoError::NotFound(format!(
                "no line or snapshot matches {reference:?}"
            )));
        }
        Ok(snap)
    }

    /// The projects this person can see, with their access level.
    pub fn projects_for(&self, user_id: i64, role: Role) -> Result<Vec<(ProjectInfo, Access)>> {
        let mut out = Vec::new();
        for p in self.projects()? {
            let access = self.access(p.id, user_id, role)?;
            if access != Access::None {
                out.push((p, access));
            }
        }
        Ok(out)
    }

    /// Who should own a project made from the command line: the named user, or, when none is
    /// named, the only admin. With several admins it must be named, so a project never ends up
    /// owned by someone by accident (or by nobody, which would hide it from everyone).
    pub fn cli_owner(&self, named: Option<&str>) -> Result<i64> {
        if let Some(name) = named {
            return Ok(self
                .user_by_name(name)?
                .ok_or_else(|| RepoError::NotFound(format!("user {name:?}")))?
                .id);
        }
        let admins: Vec<_> = self
            .list_users()?
            .into_iter()
            .filter(|u| u.role == Role::Admin)
            .collect();
        match admins.as_slice() {
            [only] => Ok(only.id),
            _ => Err(RepoError::Invalid(
                "there is more than one admin, so say who owns the project with --owner <user>"
                    .into(),
            )),
        }
    }

    /// Makes every admin an owner (used for projects that arrive from a paired node).
    pub fn grant_admins_owner(&mut self, project: ProjectId) -> Result<()> {
        self.conn.execute(
            "INSERT OR IGNORE INTO project_members (project_id, user_id, role)
             SELECT ?1, id, 'owner' FROM users WHERE role = 'admin'",
            [project],
        )?;
        Ok(())
    }

    /// Names of the project's owners.
    pub fn owners(&self, project: ProjectId) -> Result<Vec<String>> {
        let mut stmt = self.conn.prepare(
            "SELECT u.name FROM project_members m JOIN users u ON u.id = m.user_id
             WHERE m.project_id = ?1 AND m.role = 'owner' ORDER BY u.name",
        )?;
        let rows = stmt.query_map([project], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn members(&self, project: ProjectId) -> Result<Vec<Member>> {
        let mut stmt = self.conn.prepare(
            "SELECT u.name, m.role, u.password_hash = '', COALESCE(p.created_by = u.id, 0)
             FROM project_members m
             JOIN users u ON u.id = m.user_id
             JOIN projects p ON p.id = m.project_id WHERE m.project_id = ?1 ORDER BY u.name",
        )?;
        let rows = stmt.query_map([project], |r| {
            Ok(Member {
                user: r.get(0)?,
                access: Access::parse_stored(&r.get::<_, String>(1)?),
                pending: r.get(2)?,
                creator: r.get(3)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn set_creator(&mut self, project: ProjectId, user_id: i64) -> Result<()> {
        self.conn.execute(
            "UPDATE projects SET created_by = ?2 WHERE id = ?1",
            params![project, user_id],
        )?;
        Ok(())
    }

    /// The person who created (or forked) the project stays an owner for good.
    fn ensure_not_creator(&self, project: ProjectId, user_id: i64) -> Result<()> {
        let pinned: bool = self.conn.query_row(
            "SELECT created_by = ?2 FROM projects WHERE id = ?1",
            params![project, user_id],
            |r| Ok(r.get::<_, Option<bool>>(0)?.unwrap_or(false)),
        )?;
        if pinned {
            return Err(RepoError::Invalid(
                "the person who created a project always stays its owner".into(),
            ));
        }
        Ok(())
    }

    /// A project must keep at least one owner, or nobody could share or delete it.
    fn ensure_not_last_owner(&self, project: ProjectId, user_id: i64) -> Result<()> {
        let (is_owner, owners): (bool, i64) = self.conn.query_row(
            "SELECT COALESCE(SUM(user_id = ?2), 0) > 0, COUNT(*) FROM project_members
             WHERE project_id = ?1 AND role = 'owner'",
            params![project, user_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        if is_owner && owners <= 1 {
            return Err(RepoError::Invalid(
                "a project needs at least one owner; make someone else an owner first".into(),
            ));
        }
        Ok(())
    }

    pub fn set_member_by_id(
        &mut self,
        project: ProjectId,
        user_id: i64,
        access: Access,
    ) -> Result<()> {
        if access == Access::None {
            return Err(RepoError::Invalid(
                "use remove_member to take access away".into(),
            ));
        }
        if access != Access::Owner {
            self.ensure_not_creator(project, user_id)?;
            self.ensure_not_last_owner(project, user_id)?;
        }
        self.conn.execute(
            "INSERT INTO project_members (project_id, user_id, role) VALUES (?1, ?2, ?3)
             ON CONFLICT(project_id, user_id) DO UPDATE SET role = excluded.role",
            params![project, user_id, access.as_str()],
        )?;
        Ok(())
    }

    pub fn set_member(&mut self, project: ProjectId, user: &str, access: Access) -> Result<()> {
        let u = self
            .user_by_name(user)?
            .ok_or_else(|| RepoError::NotFound(format!("user {user:?}")))?;
        self.set_member_by_id(project, u.id, access)
    }

    pub fn remove_member(&mut self, project: ProjectId, user: &str) -> Result<()> {
        let u = self
            .user_by_name(user)?
            .ok_or_else(|| RepoError::NotFound(format!("user {user:?}")))?;
        self.ensure_not_creator(project, u.id)?;
        self.ensure_not_last_owner(project, u.id)?;
        let n = self.conn.execute(
            "DELETE FROM project_members WHERE project_id = ?1 AND user_id = ?2",
            params![project, u.id],
        )?;
        if n == 0 {
            return Err(RepoError::NotFound(format!(
                "{user} isn't a member of this project"
            )));
        }
        Ok(())
    }
}
