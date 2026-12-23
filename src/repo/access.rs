//! Per-project access: only a membership row grants it, admins included. No access is reported as
//! not-found so a project's existence is not revealed.

use super::{ProjectId, ProjectInfo, Repo, RepoError, Role, UserId};
use crate::db::QueryAll;
use crate::identity::signin::HomeUser;
use crate::identity::PubKey;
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
    /// Always an owner, so the UI offers no controls for them.
    pub creator: bool,
}

/// Access for a person known only by their account on their home node.
#[derive(Clone, Copy)]
pub struct Claim<'a> {
    pub home_node: &'a str,
    pub home_user: HomeUser,
    /// Only a suggestion for their name here.
    pub name: &'a str,
    pub access: Access,
}

#[derive(Clone, Copy, Debug)]
pub struct Who {
    pub user_id: UserId,
    #[expect(
        dead_code,
        reason = "kept for a future access policy; the first one to read it removes this"
    )]
    pub role: Role,
}

impl Repo {
    /// Only a membership row counts: being an account admin grants no access to anyone's projects.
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

    /// Whether `snapshot` is reachable from any of this project's line heads. Ids resolve globally,
    /// so without this a project you can't see would be readable through one you can.
    pub fn snapshot_in_project(&self, project: ProjectId, snapshot: &Hash) -> Result<bool> {
        // Cheap checks first; only a version inherited through a fork needs the history walk.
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

    /// The named user, or else the only admin. With several admins one must be named, so a project
    /// is never owned by accident (or by nobody, which would hide it).
    pub fn cli_owner(&self, named: Option<&str>) -> Result<UserId> {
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

    pub fn grant_admins_owner(&mut self, project: ProjectId) -> Result<()> {
        self.conn.execute(
            "INSERT OR IGNORE INTO project_members (project_id, user_id, role)
             SELECT ?1, id, 'owner' FROM users WHERE role = 'admin'",
            [project],
        )?;
        Ok(())
    }

    pub fn owners(&self, project: ProjectId) -> Result<Vec<String>> {
        Ok(self.conn.query_all(
            "SELECT u.name FROM project_members m JOIN users u ON u.id = m.user_id
             WHERE m.project_id = ?1 AND m.role = 'owner' ORDER BY u.name",
            [project],
            |r| r.get(0),
        )?)
    }

    pub fn members(&self, project: ProjectId) -> Result<Vec<Member>> {
        Ok(self.conn.query_all(
            "SELECT u.name, m.role, u.password_hash = '', COALESCE(p.created_by = u.id, 0)
             FROM project_members m
             JOIN users u ON u.id = m.user_id
             JOIN projects p ON p.id = m.project_id WHERE m.project_id = ?1 ORDER BY u.name",
            [project],
            |r| {
                Ok(Member {
                    user: r.get(0)?,
                    access: Access::parse_stored(&r.get::<_, String>(1)?),
                    pending: r.get(2)?,
                    creator: r.get(3)?,
                })
            },
        )?)
    }

    #[cfg(test)]
    pub fn set_creator(&mut self, project: ProjectId, user_id: UserId) -> Result<()> {
        self.conn.execute(
            "UPDATE projects SET created_by = ?2 WHERE id = ?1",
            params![project, user_id],
        )?;
        Ok(())
    }

    /// The person who created (or forked) the project stays an owner for good.
    fn ensure_not_creator(&self, project: ProjectId, user_id: UserId) -> Result<()> {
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
    fn ensure_not_last_owner(&self, project: ProjectId, user_id: UserId) -> Result<()> {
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
        user_id: UserId,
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

    /// `(home node key, account id there)`: this node's own for a local account, the vouching
    /// node's for a visitor. Names are never used to match people.
    pub fn identity_of(&self, user_id: UserId) -> Result<(String, HomeUser)> {
        let home: Option<(Option<String>, Option<HomeUser>)> = self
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
            Some(_) => Ok((self.node.public_hex(), user_id.at_home())),
        }
    }

    pub fn user_for_identity(
        &self,
        home_node: &str,
        home_user: HomeUser,
    ) -> Result<Option<UserId>> {
        if self.node.is_me(home_node) {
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
                params![self.node_name(home_node)?, home_user],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// `(home node, account id there, name, access)` per member: all of them for the same person's
    /// node, only the owners for anyone else's (member lists are private).
    pub fn members_for_peer(
        &self,
        project: ProjectId,
        kind: super::PeerKind,
    ) -> Result<Vec<(String, HomeUser, String, Access)>> {
        let rows: Vec<(UserId, String, String)> = self.conn.query_all(
            "SELECT m.user_id, u.name, m.role FROM project_members m JOIN users u ON u.id = m.user_id
             WHERE m.project_id = ?1 ORDER BY u.id",
            [project],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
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

    /// Access from `via_peer` (its public key). Never changes a grant made here (returns `false`)
    /// and never lowers the creator; a grant from another peer is taken over.
    pub fn set_member_via(
        &mut self,
        project: ProjectId,
        user_id: UserId,
        access: Access,
        via_peer: &PubKey,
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

    pub fn members_via(
        &self,
        project: ProjectId,
        via_peer: &PubKey,
    ) -> Result<Vec<(UserId, Access)>> {
        Ok(self.conn.query_all(
            "SELECT user_id, role FROM project_members WHERE project_id = ?1 AND via_peer = ?2
             ORDER BY user_id",
            params![project, via_peer],
            |r| Ok((r.get(0)?, Access::parse_stored(&r.get::<_, String>(1)?))),
        )?)
    }

    /// Takes away a grant that came from `via_peer`. Grants made here are left alone, and so are
    /// the project's creator and its last owner (logged, row kept). Returns whether a row went.
    pub fn remove_member_via(
        &mut self,
        project: ProjectId,
        user_id: UserId,
        via_peer: &PubKey,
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
        claim: &Claim<'_>,
        via_peer: &PubKey,
    ) -> Result<()> {
        let Claim {
            home_node,
            home_user,
            name,
            access,
        } = *claim;
        if access == Access::None {
            return Err(RepoError::Invalid("a claim needs an access level".into()));
        }
        let home_node = &self.node_name(home_node)?;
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
    pub fn claims_via(
        &self,
        project: ProjectId,
        via_peer: &PubKey,
    ) -> Result<Vec<(String, HomeUser)>> {
        Ok(self.conn.query_all(
            "SELECT home_node, home_user FROM project_member_claims
             WHERE project_id = ?1 AND via_peer = ?2 ORDER BY home_node, home_user",
            params![project, via_peer],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?)
    }

    pub fn remove_claim(
        &mut self,
        project: ProjectId,
        home_node: &str,
        home_user: HomeUser,
    ) -> Result<()> {
        let home_node = &self.node_name(home_node)?;
        self.conn.execute(
            "DELETE FROM project_member_claims WHERE project_id = ?1 AND home_node = ?2 AND home_user = ?3",
            params![project, home_node, home_user],
        )?;
        Ok(())
    }

    /// Turns this person's waiting claims into memberships and forgets them.
    pub fn apply_claims_for(&mut self, user_id: UserId) -> Result<usize> {
        let (node, user) = self.identity_of(user_id)?;
        let claims: Vec<(ProjectId, String, PubKey)> = self.conn.query_all(
            "SELECT project_id, access, via_peer FROM project_member_claims
             WHERE home_node = ?1 AND home_user = ?2",
            params![node, user],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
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
