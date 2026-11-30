//! API tokens: long-lived, per-device credentials for programs (the laptop client).
//!
//! Only the BLAKE3 hash of a token is stored. A token acts as its user (same role and project
//! access as a session) until it expires, is revoked, or its user is removed or changes their
//! password.

use super::{Repo, RepoError, Result, Role};
use crate::db::{from_sql_int, to_sql_int};
use rusqlite::{params, OptionalExtension};

/// Most tokens one account may hold; stops a script from filling the table.
pub const MAX_TOKENS_PER_USER: i64 = 50;
/// `last_used` is only rewritten when it is older than this, so busy clients don't write per request.
const TOUCH_AFTER_SECS: u64 = 60;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenInfo {
    pub id: i64,
    pub name: String,
    pub created_at: u64,
    pub last_used: Option<u64>,
    pub expires_at: u64,
}

/// Who a valid token belongs to.
#[derive(Debug, Clone)]
pub struct TokenOwner {
    pub token_id: i64,
    pub user_id: i64,
    pub user: String,
    pub role: Role,
}

pub fn validate_token_name(name: &str) -> Result<()> {
    if name.trim().is_empty() || name.chars().count() > 80 || name.chars().any(char::is_control) {
        return Err(RepoError::Invalid(
            "device name must be 1-80 characters with no control characters".into(),
        ));
    }
    Ok(())
}

impl Repo {
    /// Stores a new token's hash. Returns its id.
    pub fn create_api_token(
        &mut self,
        user_id: i64,
        token_hash: &str,
        name: &str,
        expires_at: u64,
    ) -> Result<i64> {
        validate_token_name(name)?;
        let now = self.now();
        self.purge_expired_api_tokens()?;
        let held: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM api_tokens WHERE user_id = ?1",
            [user_id],
            |r| r.get(0),
        )?;
        if held >= MAX_TOKENS_PER_USER {
            return Err(RepoError::Invalid(format!(
                "this account already has {MAX_TOKENS_PER_USER} devices signed in; revoke one first"
            )));
        }
        self.conn.execute(
            "INSERT INTO api_tokens (token_hash, user_id, name, created_at, expires_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                token_hash,
                user_id,
                name.trim(),
                to_sql_int(now),
                to_sql_int(expires_at)
            ],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    /// The owner of a live token (unexpired, user set up), and whether its last use is due an update.
    pub fn api_token_lookup(&self, token_hash: &str) -> Result<Option<(TokenOwner, bool)>> {
        let now = self.now();
        let row = self
            .conn
            .query_row(
                "SELECT t.id, u.id, u.name, u.role, t.last_used FROM api_tokens t
                 JOIN users u ON u.id = t.user_id
                 WHERE t.token_hash = ?1 AND t.expires_at > ?2 AND u.password_hash != ''",
                params![token_hash, to_sql_int(now)],
                |r| {
                    Ok((
                        TokenOwner {
                            token_id: r.get(0)?,
                            user_id: r.get(1)?,
                            user: r.get(2)?,
                            role: Role::parse(&r.get::<_, String>(3)?),
                        },
                        r.get::<_, Option<i64>>(4)?,
                    ))
                },
            )
            .optional()?;
        Ok(row.map(|(owner, last_used)| {
            let stale =
                last_used.is_none_or(|t| now.saturating_sub(from_sql_int(t)) >= TOUCH_AFTER_SECS);
            (owner, stale)
        }))
    }

    /// Records that a token was just used.
    pub fn touch_api_token(&mut self, token_id: i64) -> Result<()> {
        let now = self.now();
        self.conn.execute(
            "UPDATE api_tokens SET last_used = ?1 WHERE id = ?2",
            params![to_sql_int(now), token_id],
        )?;
        Ok(())
    }

    /// The token's owner, recording the use.
    #[cfg(test)]
    pub fn api_token_owner(&mut self, token_hash: &str) -> Result<Option<TokenOwner>> {
        let Some((owner, stale)) = self.api_token_lookup(token_hash)? else {
            return Ok(None);
        };
        if stale {
            self.touch_api_token(owner.token_id)?;
        }
        Ok(Some(owner))
    }

    /// A user's tokens, newest first. Never includes the secret (it is not stored).
    pub fn list_api_tokens(&self, user_id: i64) -> Result<Vec<TokenInfo>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, name, created_at, last_used, expires_at FROM api_tokens
             WHERE user_id = ?1 ORDER BY created_at DESC, id DESC",
        )?;
        let rows = stmt.query_map([user_id], |r| {
            Ok(TokenInfo {
                id: r.get(0)?,
                name: r.get(1)?,
                created_at: from_sql_int(r.get(2)?),
                last_used: r.get::<_, Option<i64>>(3)?.map(from_sql_int),
                expires_at: from_sql_int(r.get(4)?),
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Revokes one of `user_id`'s own tokens. False if there was no such token (or it isn't theirs).
    pub fn revoke_api_token(&mut self, user_id: i64, id: i64) -> Result<bool> {
        let n = self.conn.execute(
            "DELETE FROM api_tokens WHERE id = ?1 AND user_id = ?2",
            params![id, user_id],
        )?;
        Ok(n > 0)
    }

    pub fn purge_expired_api_tokens(&mut self) -> Result<()> {
        let now = to_sql_int(self.now());
        self.conn
            .execute("DELETE FROM api_tokens WHERE expires_at <= ?1", [now])?;
        Ok(())
    }
}
