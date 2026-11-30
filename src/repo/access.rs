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

/// The caller, as far as access checks are concerned.
#[derive(Clone, Copy, Debug)]
pub struct Who {
    pub user_id: i64,
    /// Their account role. Today only a membership row grants project access (being an account
    /// admin grants none), so [`Repo::access`] does not read it; it travels with the caller so a
    /// policy that does need it changes no signature.
    #[expect(
        dead_code,
        reason = "kept for a future access policy; the first one to read it removes this"
    )]
    pub role: Role,
}

impl Repo {
    /// What this person may do to the project. Only a membership row counts: being an
    /// account admin grants no access to anyone's projects.
    pub fn access(&self, project: ProjectId, who: Who) -> Result<Access> {
        let stored: Option<String> = self
            .conn
            .query_row(
                "SELECT role FROM project_members WHERE project_id = ?1 AND user_id = ?2",
                params![project, who.user_id],
                |r| r.get(0),
            )
            .optional()?;
        Ok(stored.map_or(Access::None, |s| Access::parse_stored(&s)))
    }

    /// Looks the project up and checks the caller may do `need` to it.
    /// No access at all is `NotFound`; some access but not enough is `Forbidden`.
    pub fn require(&self, project: &str, who: Who, need: Access) -> Result<ProjectId> {
        let id = self.require_incl_archived(project, who, need)?;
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
        who: Who,
        need: Access,
    ) -> Result<ProjectId> {
        let id = self
            .project_id(project)
            .map_err(|_| RepoError::NotFound(format!("project {project:?}")))?;
        let have = self.access(id, who)?;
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
    pub fn projects_for(&self, who: Who) -> Result<Vec<(ProjectInfo, Access)>> {
        let mut out = Vec::new();
        for p in self.projects()? {
            let access = self.access(p.id, who)?;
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

    /// Who a person is across nodes: `(home node key, account id on the home node)`. For an
    /// account made here that is this node's own key and its id; for one another node vouches for
    /// it is that node's key and the id there. Names are never used to match people.
    pub fn identity_of(&self, user_id: i64) -> Result<(String, i64)> {
        let home: Option<(Option<String>, Option<i64>)> = self
            .conn
            .query_row(
                "SELECT home_node, home_user FROM users WHERE id = ?1",
                [user_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        match home {
            None => Err(RepoError::NotFound(format!("user {user_id}"))),
            Some((Some(node), Some(user))) => Ok((node, user)),
            Some(_) => Ok((self.node.public_hex(), user_id)),
        }
    }

    /// The account here for a cross-node identity, if there is one.
    pub fn user_for_identity(&self, home_node: &str, home_user: i64) -> Result<Option<i64>> {
        if home_node == self.node.public_hex() {
            return Ok(self
                .conn
                .query_row(
                    "SELECT id FROM users WHERE id = ?1 AND home_node IS NULL",
                    [home_user],
                    |r| r.get(0),
                )
                .optional()?);
        }
        Ok(self
            .conn
            .query_row(
                "SELECT id FROM users WHERE home_node = ?1 AND home_user = ?2",
                params![home_node, home_user],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// What this node tells a paired node about who may use a project: `(home node, account id
    /// there, name, access)` for each member (see [`Repo::identity_of`]). For the same person's
    /// node that is everyone; for another person's, only the project's owners, because member
    /// lists are private.
    pub fn members_for_peer(
        &self,
        project: ProjectId,
        kind: super::PeerKind,
    ) -> Result<Vec<(String, i64, String, Access)>> {
        let mut st = self.conn.prepare(
            "SELECT m.user_id, u.name, m.role FROM project_members m JOIN users u ON u.id = m.user_id
             WHERE m.project_id = ?1 ORDER BY u.id",
        )?;
        let rows: Vec<(i64, String, String)> = st
            .query_map([project], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let mut out = Vec::new();
        for (user_id, name, role) in rows {
            let access = Access::parse_stored(&role);
            if access == Access::None || (kind == super::PeerKind::Other && access != Access::Owner)
            {
                continue;
            }
            let (home, user) = self.identity_of(user_id)?;
            out.push((home, user, name, access));
        }
        Ok(out)
    }

    /// Gives `user_id` access that came from `via_peer` (its public key). A grant made here is
    /// never changed by this: it returns `false` and leaves the row alone. The project's creator
    /// is never lowered. A grant from another peer is taken over.
    pub fn set_member_via(
        &mut self,
        project: ProjectId,
        user_id: i64,
        access: Access,
        via_peer: &str,
    ) -> Result<bool> {
        if access == Access::None {
            return Err(RepoError::Invalid(
                "use remove_member_via to take access away".into(),
            ));
        }
        let existing: Option<(String, Option<String>)> = self
            .conn
            .query_row(
                "SELECT role, via_peer FROM project_members WHERE project_id = ?1 AND user_id = ?2",
                params![project, user_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        if let Some((_, None)) = existing {
            return Ok(false);
        }
        if access != Access::Owner && self.ensure_not_creator(project, user_id).is_err() {
            return Ok(false);
        }
        if access != Access::Owner && self.ensure_not_last_owner(project, user_id).is_err() {
            return Ok(false);
        }
        self.conn.execute(
            "INSERT INTO project_members (project_id, user_id, role, via_peer) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(project_id, user_id) DO UPDATE SET role = excluded.role, via_peer = excluded.via_peer",
            params![project, user_id, access.as_str(), via_peer],
        )?;
        Ok(true)
    }

    /// `(user id, access)` of the grants that came from `via_peer`.
    pub fn members_via(&self, project: ProjectId, via_peer: &str) -> Result<Vec<(i64, Access)>> {
        let mut st = self.conn.prepare(
            "SELECT user_id, role FROM project_members WHERE project_id = ?1 AND via_peer = ?2
             ORDER BY user_id",
        )?;
        let rows = st.query_map(params![project, via_peer], |r| {
            Ok((r.get(0)?, Access::parse_stored(&r.get::<_, String>(1)?)))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Takes away a grant that came from `via_peer`. Grants made here are left alone, and so are
    /// the project's creator and its last owner (logged, row kept). Returns whether a row went.
    pub fn remove_member_via(
        &mut self,
        project: ProjectId,
        user_id: i64,
        via_peer: &str,
    ) -> Result<bool> {
        let carried: bool = self
            .conn
            .query_row(
                "SELECT 1 FROM project_members WHERE project_id = ?1 AND user_id = ?2 AND via_peer = ?3",
                params![project, user_id, via_peer],
                |_| Ok(()),
            )
            .optional()?
            .is_some();
        if !carried {
            return Ok(false);
        }
        if self.ensure_not_creator(project, user_id).is_err()
            || self.ensure_not_last_owner(project, user_id).is_err()
        {
            log_info!(
                "access",
                "kept user {user_id} on project {project}: the other node no longer lists them, but they are its creator or last owner"
            );
            return Ok(false);
        }
        self.conn.execute(
            "DELETE FROM project_members WHERE project_id = ?1 AND user_id = ?2 AND via_peer = ?3",
            params![project, user_id, via_peer],
        )?;
        Ok(true)
    }

    /// Remembers access for a person who has no account here yet. It becomes a membership the
    /// first time they sign in through their home node ([`Repo::apply_claims_for`]).
    pub fn add_claim(
        &mut self,
        project: ProjectId,
        home_node: &str,
        home_user: i64,
        name: &str,
        access: Access,
        via_peer: &str,
    ) -> Result<()> {
        if access == Access::None {
            return Err(RepoError::Invalid("a claim needs an access level".into()));
        }
        self.conn.execute(
            "INSERT INTO project_member_claims (project_id, home_node, home_user, name, access, via_peer)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(project_id, home_node, home_user)
             DO UPDATE SET name = excluded.name, access = excluded.access, via_peer = excluded.via_peer",
            params![project, home_node, home_user, name, access.as_str(), via_peer],
        )?;
        Ok(())
    }

    /// `(home node, home user)` of the claims on a project that came from `via_peer`.
    pub fn claims_via(&self, project: ProjectId, via_peer: &str) -> Result<Vec<(String, i64)>> {
        let mut st = self.conn.prepare(
            "SELECT home_node, home_user FROM project_member_claims
             WHERE project_id = ?1 AND via_peer = ?2 ORDER BY home_node, home_user",
        )?;
        let rows = st.query_map(params![project, via_peer], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn remove_claim(
        &mut self,
        project: ProjectId,
        home_node: &str,
        home_user: i64,
    ) -> Result<()> {
        self.conn.execute(
            "DELETE FROM project_member_claims WHERE project_id = ?1 AND home_node = ?2 AND home_user = ?3",
            params![project, home_node, home_user],
        )?;
        Ok(())
    }

    /// Turns the claims waiting for this person into memberships and forgets them. Called when
    /// their account here is made or found at sign-in.
    pub fn apply_claims_for(&mut self, user_id: i64) -> Result<usize> {
        let (node, user) = self.identity_of(user_id)?;
        let claims: Vec<(ProjectId, String, String)> = {
            let mut st = self.conn.prepare(
                "SELECT project_id, access, via_peer FROM project_member_claims
                 WHERE home_node = ?1 AND home_user = ?2",
            )?;
            let rows = st.query_map(params![node, user], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        let mut applied = 0;
        for (project, access, via) in claims {
            let access = Access::parse_stored(&access);
            if access != Access::None && self.set_member_via(project, user_id, access, &via)? {
                applied += 1;
            }
            self.remove_claim(project, &node, user)?;
        }
        Ok(applied)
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
