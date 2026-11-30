//! Accounts another node vouches for (signing in "with another node"). The home node checks the
//! person's password or passkey and signs an assertion for this node; here the account is found by
//! that node's public key and the account's id on it. Names are only a starting suggestion: a
//! different "alex" made here is never the same person as the home node's "alex".

use super::{validate_user_name, Repo, RepoError, Role};
use crate::db::to_sql_int;
use rusqlite::{params, OptionalExtension, Transaction};

type Result<T> = std::result::Result<T, RepoError>;

/// The `password_hash` of a vouched-for account: not a password hash, so no password matches it
/// (and `session_user`, which refuses only an empty one, still lets its sessions through).
pub const LINKED_MARKER: &str = "!linked";

/// Takes admin away from every account `home_node` vouches for, and signs those people out so the
/// session they hold stops being an admin's. Returns how many were admins.
pub(super) fn demote_admins_from(tx: &Transaction<'_>, home_node: &str) -> Result<usize> {
    tx.execute(
        "DELETE FROM sessions WHERE user_id IN
           (SELECT id FROM users WHERE home_node = ?1 AND role = 'admin')",
        params![home_node],
    )?;
    Ok(tx.execute(
        "UPDATE users SET role = 'member' WHERE home_node = ?1 AND role = 'admin'",
        params![home_node],
    )?)
}

/// Signs out everyone `home_node` vouched for. Used when the node is unpaired or loses the right.
pub(super) fn end_sessions_from(tx: &Transaction<'_>, home_node: &str) -> Result<usize> {
    Ok(tx.execute(
        "DELETE FROM sessions WHERE user_id IN (SELECT id FROM users WHERE home_node = ?1)",
        params![home_node],
    )?)
}

impl Repo {
    /// Lets (or stops) `peer` vouching for people signing in here. Stopping signs out everyone it
    /// vouched for.
    pub fn set_peer_signin(&mut self, peer: &str, allowed: bool) -> Result<()> {
        let key = self.peer_by_name(peer)?.pubkey;
        let tx = self.conn.transaction()?;
        tx.execute(
            "UPDATE peers SET signin_allowed = ?1 WHERE pubkey = ?2",
            params![allowed, key],
        )?;
        if !allowed {
            end_sessions_from(&tx, &key)?;
        }
        tx.commit()?;
        Ok(())
    }

    /// The account here for `home_user` of node `home_node`, made the first time they sign in.
    /// It is a member with no projects: an admin here shares projects with it like anyone else.
    /// Returns `(id, name)`; the name is the home node's when free, else `name@peer`, then a
    /// number.
    pub fn linked_user(
        &mut self,
        home_node: &str,
        home_user: i64,
        name: &str,
        peer_name: &str,
    ) -> Result<(i64, String)> {
        let found: Option<(i64, String)> = self
            .conn
            .query_row(
                "SELECT id, name FROM users WHERE home_node = ?1 AND home_user = ?2",
                params![home_node, home_user],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        if let Some(f) = found {
            self.apply_claims_for(f.0)?;
            return Ok(f);
        }
        validate_user_name(name)?;
        let now = to_sql_int(self.now());
        let first = format!("{name}@{peer_name}");
        let candidates = std::iter::once(name.to_owned())
            .chain(std::iter::once(first.clone()))
            .chain((2..100).map(|n| format!("{first}-{n}")));
        for candidate in candidates {
            if validate_user_name(&candidate).is_err() {
                continue;
            }
            let n = self.conn.execute(
                "INSERT OR IGNORE INTO users (name, password_hash, created_at, role, home_node, home_user)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![candidate, LINKED_MARKER, now, Role::Member.as_str(), home_node, home_user],
            )?;
            if n == 1 {
                let id = self.conn.last_insert_rowid();
                self.apply_claims_for(id)?;
                return Ok((id, candidate));
            }
        }
        Err(RepoError::AlreadyExists(format!("user {name:?}")))
    }

    /// Signs out the account here for `home_user` of `home_node` (its password changed there, or
    /// the account is gone). Returns how many sessions ended.
    pub fn end_linked_sessions(&mut self, home_node: &str, home_user: i64) -> Result<usize> {
        Ok(self.conn.execute(
            "DELETE FROM sessions WHERE user_id IN
               (SELECT id FROM users WHERE home_node = ?1 AND home_user = ?2)",
            params![home_node, home_user],
        )?)
    }

    /// The paired node whose key is `pubkey`, if it may vouch for people signing in here.
    pub fn signin_peer(&self, pubkey: &str) -> Result<Option<super::Peer>> {
        Ok(self.peer_by_key(pubkey)?.filter(|p| p.signin_allowed))
    }

    /// Whether this account may be a node admin here: one made here always may; one another node
    /// vouches for only while that node is paired as the same person's own.
    pub fn may_be_admin(&self, user_id: i64) -> Result<bool> {
        let home: Option<String> = self
            .conn
            .query_row(
                "SELECT home_node FROM users WHERE id = ?1",
                [user_id],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        let Some(key) = home else { return Ok(true) };
        Ok(self
            .peer_by_key(&key)?
            .is_some_and(|p| p.kind == super::PeerKind::Same))
    }

    /// For an account another node vouches for: that node's name here (or its key, if unpaired).
    pub fn home_of(&self, user_id: i64) -> Result<Option<String>> {
        let home: Option<String> = self
            .conn
            .query_row(
                "SELECT home_node FROM users WHERE id = ?1",
                [user_id],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        let Some(key) = home else { return Ok(None) };
        Ok(Some(self.peer_by_key(&key)?.map_or(key, |p| p.name)))
    }
}

#[cfg(test)]
mod tests {
    use crate::repo::tests::repo;
    use crate::repo::Role;

    const HOME: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    #[test]
    fn a_vouched_for_person_gets_one_account_found_by_key_not_name() {
        let (_t, mut r) = repo();
        r.create_user_with_role("alex", "$argon2id$x", Role::Admin)
            .unwrap();
        let (id, name) = r.linked_user(HOME, 7, "alex", "macmini").unwrap();
        assert_eq!(name, "alex@macmini", "the local alex is someone else");
        // The same person again, even under a new name at home, is the same account.
        assert_eq!(
            r.linked_user(HOME, 7, "alexander", "macmini").unwrap(),
            (id, name)
        );
        // Another account of the same node with the same name is a different person.
        let (other, other_name) = r.linked_user(HOME, 8, "alex", "macmini").unwrap();
        assert_ne!(other, id);
        assert_eq!(other_name, "alex@macmini-2");
        let u = r.user_by_id(id).unwrap().unwrap();
        assert_eq!(u.role, Role::Member);
        assert!(!u.pending, "a linked account is not an unanswered invite");
        // No password opens it.
        let (_, hash) = r.user_for_login("alex@macmini").unwrap().unwrap();
        assert_eq!(hash, super::LINKED_MARKER);
    }

    #[test]
    fn a_vouched_for_account_is_an_admin_only_while_its_node_is_the_same_persons() {
        use crate::repo::PeerKind;
        let (_t, mut r) = repo();
        r.create_user_with_role("alex", "$argon2id$x", Role::Admin)
            .unwrap();
        r.add_peer("macmini", HOME, None).unwrap();
        let (id, name) = r.linked_user(HOME, 7, "guest", "macmini").unwrap();
        // Another person's node: refused, however it is asked.
        let err = r.set_role(&name, Role::Admin).unwrap_err().to_string();
        assert!(err.contains("paired as your own"), "{err}");
        assert_eq!(r.user_by_name(&name).unwrap().unwrap().role, Role::Member);
        // A node that is the same person's own: allowed.
        r.set_peer_kind("macmini", PeerKind::Same).unwrap();
        r.set_role(&name, Role::Admin).unwrap();
        assert_eq!(r.user_by_name(&name).unwrap().unwrap().role, Role::Admin);
        // Saying it is someone else's node takes it away, and signs them out of the admin session.
        r.create_session(id, "tok", r.now() + 100).unwrap();
        r.set_peer_kind("macmini", PeerKind::Other).unwrap();
        assert_eq!(r.user_by_name(&name).unwrap().unwrap().role, Role::Member);
        assert!(r.session_user("tok").unwrap().is_none());
        // So does unpairing; and a local account is unaffected throughout.
        r.set_peer_kind("macmini", PeerKind::Same).unwrap();
        r.set_role(&name, Role::Admin).unwrap();
        r.remove_peer("macmini").unwrap();
        assert_eq!(r.user_by_name(&name).unwrap().unwrap().role, Role::Member);
        r.add_pending_user("buddy", Role::Member).unwrap();
        r.set_role("buddy", Role::Admin).unwrap();
    }

    #[test]
    fn an_admin_another_node_vouches_for_never_counts_as_the_last_admin() {
        use crate::repo::PeerKind;
        let (_t, mut r) = repo();
        r.create_user_with_role("alex", "$argon2id$x", Role::Admin)
            .unwrap();
        r.add_peer("macmini", HOME, None).unwrap();
        r.set_peer_kind("macmini", PeerKind::Same).unwrap();
        let (_, name) = r.linked_user(HOME, 7, "guest", "macmini").unwrap();
        r.set_role(&name, Role::Admin).unwrap();
        // The local admin cannot step down and leave only a vouched one: it goes with the pairing.
        let err = r.set_role("alex", Role::Member).unwrap_err().to_string();
        assert!(err.contains("at least one admin"), "{err}");
    }

    #[test]
    fn unpairing_or_withdrawing_the_right_signs_out_who_it_vouched_for() {
        let (_t, mut r) = repo();
        r.add_peer("macmini", HOME, None).unwrap();
        assert!(
            r.signin_peer(HOME).unwrap().is_none(),
            "off until an admin turns it on"
        );
        r.set_peer_signin("macmini", true).unwrap();
        assert!(r.signin_peer(HOME).unwrap().is_some());
        let (id, _) = r.linked_user(HOME, 7, "alex", "macmini").unwrap();
        r.create_session(id, "s1", u64::MAX / 2).unwrap();
        assert!(r.session_user("s1").unwrap().is_some());
        r.set_peer_signin("macmini", false).unwrap();
        assert!(r.session_user("s1").unwrap().is_none());

        r.set_peer_signin("macmini", true).unwrap();
        r.create_session(id, "s2", u64::MAX / 2).unwrap();
        r.remove_peer("macmini").unwrap();
        assert!(r.session_user("s2").unwrap().is_none());
        assert!(
            r.user_by_id(id).unwrap().is_some(),
            "the account and its access stay"
        );
    }
}
