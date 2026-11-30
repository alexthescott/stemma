//! Passkey (WebAuthn) credential storage. This layer is deliberately agnostic of the
//! `webauthn-rs` types: a credential is stored as its opaque id (hex of the credential-id bytes)
//! plus the serialized `Passkey` JSON blob, exactly as sessions store only a token hash. The
//! server layer owns the ceremony and the webauthn-rs types.

use super::{Repo, RepoError};
use crate::db::{from_sql_int, to_sql_int};
use rusqlite::{params, OptionalExtension};

type Result<T> = std::result::Result<T, RepoError>;

/// One passkey as shown to its owner. Never carries key material.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CredentialInfo {
    pub id: i64,
    pub name: String,
    pub created_at: u64,
    pub last_used: Option<u64>,
}

/// A stored credential as the server needs it to run a ceremony: the opaque id and the serialized
/// `Passkey`. The server deserializes `passkey_json` back into a `Passkey`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredCred {
    pub cred_id: String,
    pub passkey_json: String,
}

impl Repo {
    /// The user's stable discoverable-login handle, creating one on first use. Discoverable
    /// (usernameless) login maps the handle the authenticator returns back to this user.
    pub fn ensure_webauthn_handle(&mut self, user_id: i64) -> Result<String> {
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
    ) -> Result<Option<(i64, String, super::Role)>> {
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
        user_id: i64,
        cred_id: &str,
        passkey_json: &str,
        name: &str,
    ) -> Result<i64> {
        let now = to_sql_int(self.now());
        let n = self.conn.execute(
            "INSERT OR IGNORE INTO webauthn_credentials (user_id, cred_id, passkey, name, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![user_id, cred_id, passkey_json, name, now],
        )?;
        if n == 0 {
            return Err(RepoError::AlreadyExists("this passkey".into()));
        }
        Ok(self.conn.last_insert_rowid())
    }

    /// The caller's passkeys, for the account UI. No key material.
    pub fn credentials_for_user(&self, user_id: i64) -> Result<Vec<CredentialInfo>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, name, created_at, last_used FROM webauthn_credentials
             WHERE user_id = ?1 ORDER BY created_at",
        )?;
        let rows = stmt.query_map([user_id], |r| {
            Ok(CredentialInfo {
                id: r.get(0)?,
                name: r.get(1)?,
                created_at: from_sql_int(r.get(2)?),
                last_used: r.get::<_, Option<i64>>(3)?.map(from_sql_int),
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Every stored credential of a user, as the server needs them to run a ceremony.
    pub fn stored_passkeys_for_user(&self, user_id: i64) -> Result<Vec<StoredCred>> {
        let mut stmt = self
            .conn
            .prepare("SELECT cred_id, passkey FROM webauthn_credentials WHERE user_id = ?1")?;
        let rows = stmt.query_map([user_id], |r| {
            Ok(StoredCred {
                cred_id: r.get(0)?,
                passkey_json: r.get(1)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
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
    pub fn delete_credential(&mut self, user_id: i64, id: i64) -> Result<bool> {
        let n = self.conn.execute(
            "DELETE FROM webauthn_credentials WHERE id = ?1 AND user_id = ?2",
            params![id, user_id],
        )?;
        Ok(n > 0)
    }
}
