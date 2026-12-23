//! Passkey storage, agnostic of `webauthn-rs`: an opaque credential id plus the serialized
//! `Passkey` JSON. The server owns the ceremony and the webauthn-rs types.

use super::{Repo, RepoError, UserId};
use crate::db::{from_sql_int, to_sql_int, QueryAll};
use rusqlite::{params, OptionalExtension};

type Result<T> = std::result::Result<T, RepoError>;

/// Never carries key material.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CredentialInfo {
    pub id: i64,
    pub name: String,
    pub created_at: u64,
    pub last_used: Option<u64>,
}

/// The server deserializes `passkey_json` back into a `Passkey`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredCred {
    pub cred_id: String,
    pub passkey_json: String,
}

impl Repo {
    /// The user's stable discoverable-login handle, creating one on first use. Discoverable
    /// (usernameless) login maps the handle the authenticator returns back to this user.
    pub fn ensure_webauthn_handle(&mut self, user_id: UserId) -> Result<String> {
        let tx = self.conn.transaction()?;
        let existing: Option<Option<String>> = tx
            .query_row(
                "SELECT webauthn_handle FROM users WHERE id = ?1",
                [user_id],
                |r| r.get(0),
            )
            .optional()?;
        let existing = existing.ok_or_else(|| RepoError::NotFound(format!("user id {user_id}")))?;
        let handle = match existing {
            Some(h) if !h.is_empty() => h,
            _ => {
                let h: String =
                    tx.query_row("SELECT lower(hex(randomblob(16)))", [], |r| r.get(0))?;
                tx.execute(
                    "UPDATE users SET webauthn_handle = ?1 WHERE id = ?2",
                    params![h, user_id],
                )?;
                h
            }
        };
        tx.commit()?;
        Ok(handle)
    }

    /// `(user id, name, role)` for a discoverable-login handle. Only active accounts (those that
    /// have set a password) resolve, so an invited-but-unfinished account can't be logged into.
    pub fn user_by_webauthn_handle(
        &self,
        handle: &str,
    ) -> Result<Option<(UserId, String, super::Role)>> {
        Ok(self
            .conn
            .query_row(
                "SELECT id, name, role FROM users WHERE webauthn_handle = ?1 AND password_hash != ''",
                [handle],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        super::Role::parse(&r.get::<_, String>(2)?),
                    ))
                },
            )
            .optional()?)
    }

    /// Stores a freshly registered credential. The same authenticator can't be registered twice
    /// (its credential id is unique).
    pub fn add_credential(
        &mut self,
        user_id: UserId,
        cred_id: &str,
        passkey_json: &str,
        name: &str,
        rp_id: &str,
    ) -> Result<i64> {
        let now = to_sql_int(self.now());
        let n = self.conn.execute(
            "INSERT OR IGNORE INTO webauthn_credentials
               (user_id, cred_id, passkey, name, created_at, rp_id)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![user_id, cred_id, passkey_json, name, now, rp_id],
        )?;
        if n == 0 {
            return Err(RepoError::AlreadyExists("this passkey".into()));
        }
        Ok(self.conn.last_insert_rowid())
    }

    /// Whether the user has a passkey made for `rp_id`. Rows from before rp_id was recorded
    /// count as `localhost`.
    pub fn has_passkey_for(&self, user_id: UserId, rp_id: &str) -> Result<bool> {
        Ok(self.conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM webauthn_credentials
               WHERE user_id = ?1 AND COALESCE(rp_id, 'localhost') = ?2)",
            params![user_id, rp_id],
            |r| r.get(0),
        )?)
    }

    /// Whether anyone has a passkey made for `rp_id`, so the sign-in page offers one only when it
    /// could work. Rows from before rp_id was recorded count as `localhost`.
    pub fn any_passkey_for(&self, rp_id: &str) -> Result<bool> {
        Ok(self.conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM webauthn_credentials
               WHERE COALESCE(rp_id, 'localhost') = ?1)",
            params![rp_id],
            |r| r.get(0),
        )?)
    }

    /// No key material.
    pub fn credentials_for_user(&self, user_id: UserId) -> Result<Vec<CredentialInfo>> {
        Ok(self.conn.query_all(
            "SELECT id, name, created_at, last_used FROM webauthn_credentials
             WHERE user_id = ?1 ORDER BY created_at",
            [user_id],
            |r| {
                Ok(CredentialInfo {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    created_at: from_sql_int(r.get(2)?),
                    last_used: r.get::<_, Option<i64>>(3)?.map(from_sql_int),
                })
            },
        )?)
    }

    pub fn stored_passkeys_for_user(&self, user_id: UserId) -> Result<Vec<StoredCred>> {
        Ok(self.conn.query_all(
            "SELECT cred_id, passkey FROM webauthn_credentials WHERE user_id = ?1",
            [user_id],
            |r| {
                Ok(StoredCred {
                    cred_id: r.get(0)?,
                    passkey_json: r.get(1)?,
                })
            },
        )?)
    }

    /// `(row id, passkey JSON)` per credential, for the server to read each one's algorithm.
    /// The JSON holds the public key: it never goes into an answer or a log.
    pub fn passkeys_by_id(&self, user_id: UserId) -> Result<Vec<(i64, String)>> {
        Ok(self.conn.query_all(
            "SELECT id, passkey FROM webauthn_credentials WHERE user_id = ?1",
            [user_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?)
    }

    /// Persists a credential's updated state (the signature counter) after a login.
    pub fn update_credential(&mut self, cred_id: &str, passkey_json: &str) -> Result<()> {
        let now = to_sql_int(self.now());
        self.conn.execute(
            "UPDATE webauthn_credentials SET passkey = ?1, last_used = ?2 WHERE cred_id = ?3",
            params![passkey_json, now, cred_id],
        )?;
        Ok(())
    }

    /// Only records that a credential was just used (counter unchanged, the common case).
    pub fn touch_credential(&mut self, cred_id: &str) -> Result<()> {
        let now = to_sql_int(self.now());
        self.conn.execute(
            "UPDATE webauthn_credentials SET last_used = ?1 WHERE cred_id = ?2",
            params![now, cred_id],
        )?;
        Ok(())
    }

    /// Removes one of the caller's passkeys. `Ok(false)` if it wasn't theirs or doesn't exist.
    pub fn delete_credential(&mut self, user_id: UserId, id: i64) -> Result<bool> {
        let n = self.conn.execute(
            "DELETE FROM webauthn_credentials WHERE id = ?1 AND user_id = ?2",
            params![id, user_id],
        )?;
        Ok(n > 0)
    }
}
