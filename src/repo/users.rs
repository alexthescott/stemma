use super::{validate_user_name, Repo, RepoError};
use crate::db::{from_sql_int, to_sql_int, QueryAll};
use rusqlite::{params, OptionalExtension};

type Result<T> = std::result::Result<T, RepoError>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    /// Manages users and peers. Sees only the projects they are a member of, like anyone else.
    Admin,
    Member,
}

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Role::Admin => "admin",
            Role::Member => "member",
        }
    }

    /// Unknown strings degrade to the least-privileged role.
    pub fn parse(s: &str) -> Self {
        if s == "admin" {
            Role::Admin
        } else {
            Role::Member
        }
    }

    pub fn try_parse(s: &str) -> Result<Self> {
        match s {
            "admin" => Ok(Role::Admin),
            "member" => Ok(Role::Member),
            other => Err(RepoError::Invalid(format!(
                "unknown role {other:?} (use admin or member)"
            ))),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UserInfo {
    pub id: i64,
    pub name: String,
    pub role: Role,
    /// Invited but has not chosen a password yet.
    pub pending: bool,
    pub created_at: u64,
}

impl Repo {
    pub fn create_user_with_role(
        &mut self,
        name: &str,
        password_hash: &str,
        role: Role,
    ) -> Result<i64> {
        validate_user_name(name)?;
        if password_hash.is_empty() {
            return Err(RepoError::Invalid("password hash must not be empty".into()));
        }
        self.insert_user(name, password_hash, role)
    }

    /// Creates an account that can't log in until an invite is accepted.
    pub fn add_pending_user(&mut self, name: &str, role: Role) -> Result<i64> {
        validate_user_name(name)?;
        self.insert_user(name, "", role)
    }

    fn insert_user(&mut self, name: &str, password_hash: &str, role: Role) -> Result<i64> {
        let now = to_sql_int(self.now());
        let n = self.conn.execute(
            "INSERT OR IGNORE INTO users (name, password_hash, created_at, role) VALUES (?1, ?2, ?3, ?4)",
            params![name, password_hash, now, role.as_str()],
        )?;
        if n == 0 {
            return Err(RepoError::AlreadyExists(format!("user {name:?}")));
        }
        Ok(self.conn.last_insert_rowid())
    }

    pub fn user_by_name(&self, name: &str) -> Result<Option<UserInfo>> {
        Ok(self
            .conn
            .query_row(
                "SELECT id, name, role, password_hash = '', created_at FROM users WHERE name = ?1",
                [name],
                row_to_user,
            )
            .optional()?)
    }

    pub fn user_by_id(&self, id: i64) -> Result<Option<UserInfo>> {
        Ok(self
            .conn
            .query_row(
                "SELECT id, name, role, password_hash = '', created_at FROM users WHERE id = ?1",
                [id],
                row_to_user,
            )
            .optional()?)
    }

    pub fn list_users(&self) -> Result<Vec<UserInfo>> {
        Ok(self.conn.query_all(
            "SELECT id, name, role, password_hash = '', created_at FROM users ORDER BY name",
            [],
            row_to_user,
        )?)
    }

    fn require_user(&self, name: &str) -> Result<UserInfo> {
        self.user_by_name(name)?
            .ok_or_else(|| RepoError::NotFound(format!("user {name:?}")))
    }

    fn admin_count_excluding(&self, id: i64) -> Result<i64> {
        Ok(self.conn.query_row(
            // Only accounts made here count: an admin another node vouches for goes with the
            // pairing.
            "SELECT COUNT(*) FROM users WHERE role = 'admin' AND home_node IS NULL AND id != ?1",
            [id],
            |r| r.get(0),
        )?)
    }

    /// Replaces any earlier invite for the user. Accepting it sets the password,
    /// so it doubles as a password-reset link for an existing account.
    pub fn create_invite(&mut self, name: &str, token_hash: &str, expires_at: u64) -> Result<()> {
        let user = self.require_user(name)?;
        let now = to_sql_int(self.now());
        let tx = self.conn.transaction()?;
        tx.execute("DELETE FROM invites WHERE user_id = ?1", [user.id])?;
        tx.execute(
            "INSERT INTO invites (token_hash, user_id, expires_at, created_at) VALUES (?1, ?2, ?3, ?4)",
            params![token_hash, user.id, to_sql_int(expires_at), now],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn invite_user(&self, token_hash: &str) -> Result<Option<String>> {
        let now = to_sql_int(self.now());
        Ok(self
            .conn
            .query_row(
                "SELECT u.name FROM invites i JOIN users u ON u.id = i.user_id
                 WHERE i.token_hash = ?1 AND i.expires_at > ?2",
                params![token_hash, now],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// Single use: sets the password, ends every session, API token and passkey of the user, and
    /// returns `(user id, name)`.
    pub fn consume_invite(
        &mut self,
        token_hash: &str,
        password_hash: &str,
    ) -> Result<(i64, String)> {
        let now = to_sql_int(self.now());
        let tx = self.conn.transaction()?;
        let found: Option<(i64, String)> = tx
            .query_row(
                "SELECT u.id, u.name FROM invites i JOIN users u ON u.id = i.user_id
                 WHERE i.token_hash = ?1 AND i.expires_at > ?2",
                params![token_hash, now],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let (id, name) = found.ok_or_else(|| {
            RepoError::NotFound("invite (it may have expired or been used)".into())
        })?;
        tx.execute(
            "UPDATE users SET password_hash = ?1 WHERE id = ?2",
            params![password_hash, id],
        )?;
        tx.execute("DELETE FROM invites WHERE user_id = ?1", [id])?;
        tx.execute("DELETE FROM sessions WHERE user_id = ?1", [id])?;
        // An invite is also the reset link after a compromise: whatever the old holder could sign
        // in with goes.
        tx.execute("DELETE FROM api_tokens WHERE user_id = ?1", [id])?;
        tx.execute("DELETE FROM webauthn_credentials WHERE user_id = ?1", [id])?;
        tx.commit()?;
        Ok((id, name))
    }

    /// Changes a password and ends the user's other sessions (all of them when
    /// `keep_session` is `None`).
    pub fn set_password(
        &mut self,
        name: &str,
        password_hash: &str,
        keep_session: Option<&str>,
    ) -> Result<()> {
        let user = self.require_user(name)?;
        let tx = self.conn.transaction()?;
        tx.execute(
            "UPDATE users SET password_hash = ?1 WHERE id = ?2",
            params![password_hash, user.id],
        )?;
        tx.execute(
            "DELETE FROM sessions WHERE user_id = ?1 AND token_hash != ?2",
            params![user.id, keep_session.unwrap_or("")],
        )?;
        // A new password also signs out every device (API token): the point after a lost laptop.
        tx.execute("DELETE FROM api_tokens WHERE user_id = ?1", [user.id])?;
        tx.commit()?;
        Ok(())
    }

    /// For a person locked out (lost passkey, forgotten password), run at the node itself: a new
    /// password, and nothing the old holder could sign in with survives (sessions, API tokens,
    /// passkeys, open invites).
    pub fn reset_sign_in(&mut self, name: &str, password_hash: &str) -> Result<()> {
        let user = self.require_user(name)?;
        let tx = self.conn.transaction()?;
        tx.execute(
            "UPDATE users SET password_hash = ?1 WHERE id = ?2",
            params![password_hash, user.id],
        )?;
        tx.execute("DELETE FROM sessions WHERE user_id = ?1", [user.id])?;
        tx.execute("DELETE FROM api_tokens WHERE user_id = ?1", [user.id])?;
        tx.execute(
            "DELETE FROM webauthn_credentials WHERE user_id = ?1",
            [user.id],
        )?;
        tx.execute("DELETE FROM invites WHERE user_id = ?1", [user.id])?;
        tx.commit()?;
        Ok(())
    }

    pub fn set_role(&mut self, name: &str, role: Role) -> Result<()> {
        let user = self.require_user(name)?;
        // Admin is a power over this computer: an account another node vouches for may hold it only
        // while that node is paired as the same person's own.
        if role == Role::Admin && !self.may_be_admin(user.id)? {
            return Err(RepoError::Invalid(
                "an account another node vouches for can only be an admin here when that node is \
                 paired as your own (\"this is my node too\"); otherwise make a separate account \
                 on this node for that"
                    .into(),
            ));
        }
        if user.role == Role::Admin
            && role != Role::Admin
            && self.admin_count_excluding(user.id)? == 0
        {
            return Err(RepoError::Invalid(
                "there must be at least one admin".into(),
            ));
        }
        self.conn.execute(
            "UPDATE users SET role = ?1 WHERE id = ?2",
            params![role.as_str(), user.id],
        )?;
        Ok(())
    }

    /// Everything else refers to the user by id, so it carries over and nobody is signed out.
    /// Snapshot authors and note signatures are history and keep the old name.
    pub fn rename_user(&mut self, old: &str, new: &str) -> Result<()> {
        validate_user_name(new)?;
        let user = self.require_user(old)?;
        if old == new {
            return Ok(());
        }
        if self.user_by_name(new)?.is_some() {
            return Err(RepoError::AlreadyExists(format!("user {new:?}")));
        }
        self.conn.execute(
            "UPDATE users SET name = ?1 WHERE id = ?2",
            params![new, user.id],
        )?;
        Ok(())
    }

    /// Names of the projects (archived ones too) where this user is an owner and nobody else is.
    fn projects_only_owned_by(&self, user: i64) -> Result<Vec<String>> {
        let mut stmt = self.conn.prepare(
            "SELECT p.name FROM projects p
             JOIN project_members m ON m.project_id = p.id AND m.user_id = ?1 AND m.role = 'owner'
             WHERE NOT EXISTS (SELECT 1 FROM project_members o
                               WHERE o.project_id = p.id AND o.role = 'owner' AND o.user_id != ?1)
             ORDER BY p.name",
        )?;
        let names = stmt
            .query_map([user], |r| r.get::<_, String>(0))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(names)
    }

    pub fn remove_user(&mut self, name: &str) -> Result<()> {
        let user = self.require_user(name)?;
        if user.role == Role::Admin && self.admin_count_excluding(user.id)? == 0 {
            return Err(RepoError::Invalid("can't remove the last admin".into()));
        }
        let orphaned = self.projects_only_owned_by(user.id)?;
        if !orphaned.is_empty() {
            return Err(RepoError::Invalid(format!(
                "{name} is the only owner of {}. Make someone else an owner first (or delete the project).",
                orphaned
                    .iter()
                    .map(|p| format!("{p:?}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            )));
        }
        let tx = self.conn.transaction()?;
        tx.execute("DELETE FROM sessions WHERE user_id = ?1", [user.id])?;
        tx.execute("DELETE FROM api_tokens WHERE user_id = ?1", [user.id])?;
        tx.execute("DELETE FROM invites WHERE user_id = ?1", [user.id])?;
        tx.execute(
            "DELETE FROM webauthn_credentials WHERE user_id = ?1",
            [user.id],
        )?;
        tx.execute("DELETE FROM project_members WHERE user_id = ?1", [user.id])?;
        tx.execute("DELETE FROM file_favorites WHERE user_id = ?1", [user.id])?;
        tx.execute("DELETE FROM user_prefs WHERE user_id = ?1", [user.id])?;
        super::project_folders::forget_user(&tx, user.id)?;
        // Their notes stay (shared with the project), signed with their name as before.
        tx.execute(
            "UPDATE file_notes SET user_id = NULL WHERE user_id = ?1",
            [user.id],
        )?;
        tx.execute("DELETE FROM users WHERE id = ?1", [user.id])?;
        tx.commit()?;
        Ok(())
    }
}

fn row_to_user(r: &rusqlite::Row<'_>) -> rusqlite::Result<UserInfo> {
    Ok(UserInfo {
        id: r.get(0)?,
        name: r.get(1)?,
        role: Role::parse(&r.get::<_, String>(2)?),
        pending: r.get(3)?,
        created_at: from_sql_int(r.get(4)?),
    })
}
