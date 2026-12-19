//! Public share links: a password, a required expiry and one fixed version. Design:
//! docs/decisions/2026-12-19-share-links.md. Only the hash of the link's token is stored.

use super::{hash_col, ProjectId, Repo, RepoError};
use crate::db::{to_sql_int, QueryAll};
use crate::model::Hash;
use rusqlite::{params, OptionalExtension};

type Result<T> = std::result::Result<T, RepoError>;

/// The longest a link may live.
pub const MAX_DAYS: u64 = 365;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShareLink {
    pub id: i64,
    pub project: ProjectId,
    /// `None`: every file of the version.
    pub path: Option<String>,
    pub snapshot: Hash,
    pub password_hash: String,
    pub expires_at: u64,
    pub allow_download: bool,
    pub created_by: String,
    pub created_at: u64,
}

pub struct NewShare<'a> {
    pub token_hash: &'a str,
    pub path: Option<&'a str>,
    pub snapshot: Hash,
    pub password_hash: &'a str,
    pub expires_at: u64,
    pub allow_download: bool,
    pub created_by: &'a str,
}

const COLS: &str = "id, project_id, path, snapshot_id, password_hash, expires_at, allow_download,
                    created_by, created_at";

fn row(r: &rusqlite::Row) -> rusqlite::Result<ShareLink> {
    Ok(ShareLink {
        id: r.get(0)?,
        project: r.get(1)?,
        path: r.get(2)?,
        snapshot: hash_col(r.get(3)?)?,
        password_hash: r.get(4)?,
        expires_at: u64::try_from(r.get::<_, i64>(5)?).unwrap_or(0),
        allow_download: r.get::<_, i64>(6)? != 0,
        created_by: r.get(7)?,
        created_at: u64::try_from(r.get::<_, i64>(8)?).unwrap_or(0),
    })
}

impl Repo {
    /// Off by default for every project; turning it off ends every link at once.
    pub fn set_share_links(&mut self, project: ProjectId, on: bool) -> Result<()> {
        self.conn.execute(
            "UPDATE projects SET share_links = ?1 WHERE id = ?2",
            params![i64::from(on), project],
        )?;
        Ok(())
    }

    pub fn share_links_on(&self, project: ProjectId) -> Result<bool> {
        Ok(self
            .conn
            .query_row(
                "SELECT share_links FROM projects WHERE id = ?1",
                [project],
                |r| r.get::<_, i64>(0),
            )
            .optional()?
            .is_some_and(|v| v != 0))
    }

    pub fn create_share_link(&mut self, project: ProjectId, new: &NewShare) -> Result<i64> {
        if !self.share_links_on(project)? {
            return Err(RepoError::Forbidden(
                "share links are turned off for this project".into(),
            ));
        }
        let now = self.now();
        if new.expires_at <= now || new.expires_at > now + MAX_DAYS * 86_400 {
            return Err(RepoError::Invalid(format!(
                "a link must expire within {MAX_DAYS} days"
            )));
        }
        self.conn.execute(
            "INSERT INTO share_links (project_id, token_hash, path, snapshot_id, password_hash,
                                      expires_at, allow_download, created_by, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                project,
                new.token_hash,
                new.path,
                new.snapshot.to_hex(),
                new.password_hash,
                to_sql_int(new.expires_at),
                i64::from(new.allow_download),
                new.created_by,
                to_sql_int(now),
            ],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    /// Not revoked and not expired.
    pub fn live_share_links(&self, project: ProjectId) -> Result<Vec<ShareLink>> {
        let now = to_sql_int(self.now());
        Ok(self.conn.query_all(
            &format!(
                "SELECT {COLS} FROM share_links
                 WHERE project_id = ?1 AND revoked_at IS NULL AND expires_at > ?2 ORDER BY id"
            ),
            params![project, now],
            row,
        )?)
    }

    pub fn revoke_share_link(&mut self, project: ProjectId, id: i64) -> Result<()> {
        let now = to_sql_int(self.now());
        let n = self.conn.execute(
            "UPDATE share_links SET revoked_at = ?1
             WHERE id = ?2 AND project_id = ?3 AND revoked_at IS NULL",
            params![now, id, project],
        )?;
        if n == 0 {
            return Err(RepoError::NotFound("share link".into()));
        }
        Ok(())
    }

    /// The link a token opens, if it is still live: not revoked, not expired, its project's
    /// share links on and the project not archived. Anything else looks like no link at all.
    pub fn share_link_by_token(&self, token_hash: &str) -> Result<Option<ShareLink>> {
        let now = to_sql_int(self.now());
        let found = self
            .conn
            .query_row(
                &format!(
                    "SELECT {COLS} FROM share_links s
                     WHERE token_hash = ?1 AND revoked_at IS NULL AND expires_at > ?2
                       AND EXISTS (SELECT 1 FROM projects p WHERE p.id = s.project_id
                                   AND p.share_links = 1)"
                ),
                params![token_hash, now],
                row,
            )
            .optional()?;
        match found {
            Some(l) if !self.is_archived(l.project)? => Ok(Some(l)),
            _ => Ok(None),
        }
    }
}

#[cfg(test)]
#[path = "sharelinks_tests.rs"]
mod tests;
