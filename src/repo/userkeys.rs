//! Per-user signing keys, sealed under the password: a password change re-seals the same key, an
//! admin reset retires it. Crypto: `identity::userkey`; rules: `docs/sync-model.md`.
// TODO: wire into the server, CLI and peers (status atop `docs/sync-model.md`), then drop this
// allowance, or delete the module. Built and tested; nothing calls it yet.
#![allow(dead_code)]

use super::{sigs, Repo, RepoError, Result};
use crate::db::to_sql_int;
use crate::identity::userkey::{
    attest, attest_pq, verify_attestation, verify_attestation_pq, UserKey,
};
use crate::model::Hash;
use rusqlite::{params, OptionalExtension};

/// `(attest_sig, revoked_at, pq_pubkey, attest_sig_pq)` of a `user_keys` row.
type AttestRow = (String, Option<i64>, Option<String>, Option<String>);

impl Repo {
    /// `None` if the account has no key yet.
    pub fn user_pubkey(&self, name: &str) -> Result<Option<String>> {
        let row: Option<Option<String>> = self
            .conn
            .query_row(
                "SELECT user_pubkey FROM users WHERE name = ?1",
                [name],
                |r| r.get(0),
            )
            .optional()?;
        match row {
            Some(k) => Ok(k),
            None => Err(RepoError::NotFound(format!("user {name:?}"))),
        }
    }

    /// Creates `name`'s key if it has none, sealed under `password`. Returns the public key.
    pub fn ensure_user_key(&mut self, name: &str, password: &str) -> Result<String> {
        if let Some(pk) = self.user_pubkey(name)? {
            return Ok(pk);
        }
        let id = self.user_id(name)?;
        self.make_user_key(id, password, None)
    }

    /// With `old_password` the same key is re-sealed, so what it signed stays attributable; without
    /// it (an admin reset) the old key is revoked and a new one made. Returns the public key now in
    /// use.
    pub fn rekey_user(
        &mut self,
        name: &str,
        old_password: Option<&str>,
        new_password: &str,
    ) -> Result<String> {
        let id = self.user_id(name)?;
        let Some(current) = self.user_pubkey(name)? else {
            return self.make_user_key(id, new_password, None);
        };
        if let Some(old) = old_password {
            let key = self.open_stored(name, old)?;
            let sealed = key
                .seal(new_password)
                .map_err(|e| RepoError::Invalid(e.to_string()))?;
            self.conn.execute(
                "UPDATE users SET key_sealed = ?1 WHERE id = ?2",
                params![sealed, id],
            )?;
            return Ok(current);
        }
        self.make_user_key(id, new_password, Some(&current))
    }

    pub fn unlock_user_key(&self, name: &str, password: &str) -> Result<UserKey> {
        self.open_stored(name, password)
    }

    /// Whether `pubkey` is a live key that `node` attested to (not revoked, attestation verifies).
    /// For this node's own keys both attestations must hold, Ed25519 and ML-DSA.
    pub fn key_attested_by(&self, pubkey: &str, node: &str) -> Result<bool> {
        let row: Option<AttestRow> = self
            .conn
            .query_row(
                "SELECT attest_sig, revoked_at, pq_pubkey, attest_sig_pq FROM user_keys
                 WHERE pubkey = ?1 AND node_pubkey = ?2",
                params![pubkey, node],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        let Some((sig, None, user_pq, sig_pq)) = row else {
            return Ok(false);
        };
        if verify_attestation(node, pubkey, &sig).is_err() {
            return Ok(false);
        }
        if node != self.node.public_hex() {
            return Ok(true);
        }
        let (Some(user_pq), Some(sig_pq)) = (user_pq, sig_pq) else {
            return Ok(false);
        };
        Ok(verify_attestation_pq(node, &self.node.pq_public(), pubkey, &user_pq, &sig_pq).is_ok())
    }

    /// Adds `key`'s signature to a snapshot made on this node. The key must be a live key of
    /// this node; the snapshot must exist here.
    pub fn sign_as_user(&mut self, snapshot: &Hash, key: &UserKey) -> Result<()> {
        let pk = key.public_hex();
        if !self.key_attested_by(&pk, &self.node.public_hex())? {
            return Err(RepoError::Invalid(
                "that signing key is not a live key of this node".into(),
            ));
        }
        let exists: bool = self.conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM snapshots WHERE id = ?1)",
            [snapshot.to_hex()],
            |r| r.get(0),
        )?;
        if !exists {
            return Err(RepoError::NotFound(format!("snapshot {snapshot}")));
        }
        let tx = self.conn.transaction()?;
        for (signer, sig) in key.snapshot_signatures(&snapshot.to_hex()) {
            sigs::insert_sig(&tx, &snapshot.to_hex(), &signer, &sig)?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Records the owner's public key of a project (used for remote delete rights).
    pub fn set_project_owner_key(&mut self, project: &str, owner_pubkey: &str) -> Result<()> {
        let id = self.project_id(project)?;
        self.conn.execute(
            "UPDATE projects SET owner_key = ?1 WHERE id = ?2",
            params![owner_pubkey, id],
        )?;
        Ok(())
    }

    /// Only the snapshot's uploader (a key that signed it) or the project's owner, and only through
    /// a node `via` that attested the requester's live key.
    pub fn may_delete_remotely(&self, requester: &str, via: &str, snapshot: &Hash) -> Result<bool> {
        if !self.key_attested_by(requester, via)? {
            return Ok(false);
        }
        let owner: Option<String> = self
            .conn
            .query_row(
                "SELECT p.owner_key FROM snapshots s JOIN projects p ON p.id = s.project_id
                 WHERE s.id = ?1",
                [snapshot.to_hex()],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        if owner.as_deref() == Some(requester) {
            return Ok(true);
        }
        let uploaded: bool = self.conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM snapshot_sigs WHERE snapshot_id = ?1 AND signer = ?2)",
            params![snapshot.to_hex(), requester],
            |r| r.get(0),
        )?;
        Ok(uploaded)
    }

    fn user_id(&self, name: &str) -> Result<i64> {
        self.conn
            .query_row("SELECT id FROM users WHERE name = ?1", [name], |r| r.get(0))
            .optional()?
            .ok_or_else(|| RepoError::NotFound(format!("user {name:?}")))
    }

    /// Stores a fresh key sealed under `password`. A key it replaces is revoked, not deleted,
    /// so signatures it made still show whose they were.
    fn make_user_key(
        &mut self,
        user_id: i64,
        password: &str,
        replaces: Option<&str>,
    ) -> Result<String> {
        let key = UserKey::generate();
        let public = key.public_hex();
        let sealed = key
            .seal(password)
            .map_err(|e| RepoError::Invalid(e.to_string()))?;
        let attestation = attest(&self.node, &public);
        let user_pq = key.pq_public();
        let attestation_pq = attest_pq(&self.node, &public, &user_pq);
        let node = self.node.public_hex();
        let now = to_sql_int(self.now());
        let tx = self.conn.transaction()?;
        if let Some(old) = replaces {
            tx.execute(
                "UPDATE user_keys SET revoked_at = ?1 WHERE pubkey = ?2",
                params![now, old],
            )?;
        }
        tx.execute(
            "INSERT INTO user_keys
               (pubkey, node_pubkey, attest_sig, user_id, revoked_at, pq_pubkey, attest_sig_pq)
             VALUES (?1, ?2, ?3, ?4, NULL, ?5, ?6)",
            params![public, node, attestation, user_id, user_pq, attestation_pq],
        )?;
        tx.execute(
            "UPDATE users SET user_pubkey = ?1, key_sealed = ?2 WHERE id = ?3",
            params![public, sealed, user_id],
        )?;
        tx.commit()?;
        Ok(public)
    }

    fn open_stored(&self, name: &str, password: &str) -> Result<UserKey> {
        let row: Option<(Option<String>, Option<String>)> = self
            .conn
            .query_row(
                "SELECT user_pubkey, key_sealed FROM users WHERE name = ?1",
                [name],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let (Some(pk), Some(sealed)) =
            row.ok_or_else(|| RepoError::NotFound(format!("user {name:?}")))?
        else {
            return Err(RepoError::Invalid(format!(
                "{name:?} has no signing key yet"
            )));
        };
        UserKey::open(password, &sealed, &pk).map_err(|e| RepoError::Invalid(e.to_string()))
    }
}

impl Repo {
    /// Records a key of another node's user, with that node's attestation. Refused unless the
    /// attestation verifies, so a key can't be added on a node's word alone.
    pub fn import_user_key(&mut self, pubkey: &str, node: &str, attest_sig: &str) -> Result<()> {
        verify_attestation(node, pubkey, attest_sig)
            .map_err(|_| RepoError::Invalid("a user key's attestation does not verify".into()))?;
        self.conn.execute(
            "INSERT OR IGNORE INTO user_keys (pubkey, node_pubkey, attest_sig, user_id, revoked_at)
             VALUES (?1, ?2, ?3, NULL, NULL)",
            params![pubkey, node, attest_sig],
        )?;
        Ok(())
    }
}
