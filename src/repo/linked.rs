//! Accounts another node vouches for, found by that node's key and the account's id there. Names
//! are only a suggestion: a different "alex" made here is never the home node's "alex".

use super::{validate_user_name, Repo, RepoError, Role, UserId};
use crate::db::to_sql_int;
use crate::identity::signin::HomeUser;
use crate::identity::PubKey;
use rusqlite::{params, OptionalExtension, Transaction};

type Result<T> = std::result::Result<T, RepoError>;

/// The `password_hash` of a vouched-for account: not a password hash, so no password matches it
/// (and `session_user`, which refuses only an empty one, still lets its sessions through).
pub const LINKED_MARKER: &str = "!linked";

/// Takes admin away from every account `home_node` vouches for, and signs those people out so the
/// session they hold stops being an admin's. Returns how many were admins.
pub(super) fn demote_admins_from(tx: &Transaction<'_>, home_node: &PubKey) -> Result<usize> {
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

/// Signs out everyone `home_node` vouched for.
pub(super) fn end_sessions_from(tx: &Transaction<'_>, home_node: &PubKey) -> Result<usize> {
    Ok(tx.execute(
        "DELETE FROM sessions WHERE user_id IN (SELECT id FROM users WHERE home_node = ?1)",
        params![home_node],
    )?)
}

/// The higher role per project wins; tokens, notes, favorites and project folders follow `into`.
fn merge_into(tx: &Transaction<'_>, from: UserId, into: UserId) -> Result<()> {
    tx.execute(
        "UPDATE project_members SET role = (SELECT f.role FROM project_members f
             WHERE f.project_id = project_members.project_id AND f.user_id = ?1)
         WHERE user_id = ?2 AND EXISTS (SELECT 1 FROM project_members f
             WHERE f.project_id = project_members.project_id AND f.user_id = ?1
               AND (CASE f.role WHEN 'owner' THEN 3 WHEN 'editor' THEN 2 ELSE 1 END)
                 > (CASE project_members.role WHEN 'owner' THEN 3 WHEN 'editor' THEN 2 ELSE 1 END))",
        params![from, into],
    )?;
    tx.execute(
        "INSERT OR IGNORE INTO project_members (project_id, user_id, role, via_peer)
         SELECT project_id, ?2, role, via_peer FROM project_members WHERE user_id = ?1",
        params![from, into],
    )?;
    tx.execute("DELETE FROM project_members WHERE user_id = ?1", [from])?;
    tx.execute(
        "UPDATE api_tokens SET user_id = ?2 WHERE user_id = ?1",
        params![from, into],
    )?;
    tx.execute(
        "UPDATE file_notes SET user_id = ?2 WHERE user_id = ?1",
        params![from, into],
    )?;
    tx.execute(
        "UPDATE OR IGNORE file_favorites SET user_id = ?2 WHERE user_id = ?1",
        params![from, into],
    )?;
    super::project_folders::merge_folders(tx, from, into)?;
    tx.execute("DELETE FROM sessions WHERE user_id = ?1", [from])?;
    tx.execute("DELETE FROM file_favorites WHERE user_id = ?1", [from])?;
    tx.execute("DELETE FROM user_prefs WHERE user_id = ?1", [from])?;
    tx.execute("DELETE FROM user_avatars WHERE user_id = ?1", [from])?;
    tx.execute("DELETE FROM invites WHERE user_id = ?1", [from])?;
    tx.execute("DELETE FROM device_codes WHERE user_id = ?1", [from])?;
    tx.execute(
        "DELETE FROM webauthn_credentials WHERE user_id = ?1",
        [from],
    )?;
    tx.execute("DELETE FROM users WHERE id = ?1", [from])?;
    Ok(())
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

    /// Made at first sign-in, as a member with no projects. Returns `(id, name)`: the home node's
    /// name when free, else `name@peer`, then a number.
    pub fn linked_user(
        &mut self,
        home_node: &PubKey,
        home_user: HomeUser,
        name: &str,
        peer_name: &str,
    ) -> Result<(UserId, String)> {
        let home_node = &self.node_name(home_node)?;
        let found: Option<(UserId, String)> = self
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
                let id = UserId::last_inserted(&self.conn);
                self.apply_claims_for(id)?;
                return Ok((id, candidate));
            }
        }
        Err(RepoError::AlreadyExists(format!("user {name:?}")))
    }

    /// Signs out the account here for `home_user` of `home_node` (its password changed there, or
    /// the account is gone). Returns how many sessions ended.
    pub fn end_linked_sessions(&mut self, home_node: &str, home_user: HomeUser) -> Result<usize> {
        Ok(self.conn.execute(
            "DELETE FROM sessions WHERE user_id IN
               (SELECT id FROM users WHERE home_node = ?1 AND home_user = ?2)",
            params![home_node, home_user],
        )?)
    }

    /// Makes `user` one that `home_node` vouches for as `home_user`, keeping its id. Passkeys,
    /// invites and sessions go; tokens stay (docs/decisions/2026-12-06-account-home-move.md). A
    /// vouched account already made here for the same person is merged in first.
    pub fn convert_to_linked(
        &mut self,
        user: UserId,
        home_node: &str,
        home_user: HomeUser,
    ) -> Result<()> {
        let home_node = self.node_name(home_node)?;
        let me = self
            .user_by_id(user)?
            .ok_or_else(|| RepoError::NotFound("user".into()))?;
        if self.home_of(user)?.is_some() {
            return Err(RepoError::Invalid(
                "this account is already signed in through another node".into(),
            ));
        }
        if me.role == Role::Admin {
            return Err(RepoError::Invalid(
                "a node admin's account cannot move: make someone else an admin and make this \
                 account a member first"
                    .into(),
            ));
        }
        let tx = self.conn.transaction()?;
        let dup: Option<UserId> = tx
            .query_row(
                "SELECT id FROM users WHERE home_node = ?1 AND home_user = ?2",
                params![home_node, home_user],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(d) = dup {
            merge_into(&tx, d, user)?;
        }
        tx.execute("DELETE FROM sessions WHERE user_id = ?1", [user])?;
        tx.execute("DELETE FROM invites WHERE user_id = ?1", [user])?;
        tx.execute("DELETE FROM device_codes WHERE user_id = ?1", [user])?;
        tx.execute(
            "DELETE FROM webauthn_credentials WHERE user_id = ?1",
            [user],
        )?;
        tx.execute(
            "UPDATE users SET home_node = ?1, home_user = ?2, password_hash = ?3 WHERE id = ?4",
            params![home_node, home_user, LINKED_MARKER, user],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// The paired node whose key is `pubkey`, if it may vouch for people signing in here.
    pub fn signin_peer(&self, pubkey: &str) -> Result<Option<super::Peer>> {
        Ok(self
            .peer_by_name_or_key(pubkey)?
            .filter(|p| p.signin_allowed))
    }

    /// The key of the node that vouches for this account; `None` for one made here.
    fn home_node(&self, user_id: UserId) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row(
                "SELECT home_node FROM users WHERE id = ?1",
                [user_id],
                |r| r.get(0),
            )
            .optional()?
            .flatten())
    }

    /// Whether this account may be a node admin here: one made here always may; one another node
    /// vouches for only while that node is paired as the same person's own.
    pub fn may_be_admin(&self, user_id: UserId) -> Result<bool> {
        let home = self.home_node(user_id)?;
        let Some(key) = home else { return Ok(true) };
        Ok(self
            .peer_by_key(&key)?
            .is_some_and(|p| p.kind == super::PeerKind::Same))
    }

    /// For an account another node vouches for: that node's name here (or its key, if unpaired).
    pub fn home_of(&self, user_id: UserId) -> Result<Option<String>> {
        let home = self.home_node(user_id)?;
        let Some(key) = home else { return Ok(None) };
        Ok(Some(self.peer_by_key(&key)?.map_or(key, |p| p.name)))
    }
}

#[cfg(test)]
mod tests {
    use crate::identity::signin::HomeUser;
    use crate::identity::PubKey;
    use crate::repo::testkit::repo;
    use crate::repo::Role;

    static HOME: std::sync::LazyLock<PubKey> = std::sync::LazyLock::new(|| {
        PubKey::for_test("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")
    });

    #[test]
    fn a_vouched_for_person_gets_one_account_found_by_key_not_name() {
        let (_t, mut r) = repo();
        r.create_user_with_role("alex", "$argon2id$x", Role::Admin)
            .unwrap();
        let (id, name) = r
            .linked_user(&HOME, HomeUser::new(7), "alex", "macmini")
            .unwrap();
        assert_eq!(name, "alex@macmini", "the local alex is someone else");
        // The same person again, even under a new name at home, is the same account.
        assert_eq!(
            r.linked_user(&HOME, HomeUser::new(7), "alexander", "macmini")
                .unwrap(),
            (id, name)
        );
        // Another account of the same node with the same name is a different person.
        let (other, other_name) = r
            .linked_user(&HOME, HomeUser::new(8), "alex", "macmini")
            .unwrap();
        assert_ne!(other, id);
        assert_eq!(other_name, "alex@macmini-2");
        let u = r.user_by_id(id).unwrap().unwrap();
        assert_eq!(u.role, Role::Member);
        assert!(!u.pending, "a linked account is not an unanswered invite");
        let (_, hash) = r.user_for_login("alex@macmini").unwrap().unwrap();
        assert_eq!(hash, super::LINKED_MARKER);
    }

    #[test]
    fn a_vouched_for_account_is_an_admin_only_while_its_node_is_the_same_persons() {
        use crate::repo::PeerKind;
        let (_t, mut r) = repo();
        r.create_user_with_role("alex", "$argon2id$x", Role::Admin)
            .unwrap();
        r.add_peer("macmini", &HOME, None).unwrap();
        let (id, name) = r
            .linked_user(&HOME, HomeUser::new(7), "guest", "macmini")
            .unwrap();
        let err = r.set_role(&name, Role::Admin).unwrap_err().to_string();
        assert!(err.contains("paired as your own"), "{err}");
        assert_eq!(r.user_by_name(&name).unwrap().unwrap().role, Role::Member);
        r.set_peer_kind("macmini", PeerKind::Same).unwrap();
        r.set_role(&name, Role::Admin).unwrap();
        assert_eq!(r.user_by_name(&name).unwrap().unwrap().role, Role::Admin);
        r.create_session(id, "tok", r.now() + 100).unwrap();
        r.set_peer_kind("macmini", PeerKind::Other).unwrap();
        assert_eq!(r.user_by_name(&name).unwrap().unwrap().role, Role::Member);
        assert!(r.session_user("tok").unwrap().is_none());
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
        r.add_peer("macmini", &HOME, None).unwrap();
        r.set_peer_kind("macmini", PeerKind::Same).unwrap();
        let (_, name) = r
            .linked_user(&HOME, HomeUser::new(7), "guest", "macmini")
            .unwrap();
        r.set_role(&name, Role::Admin).unwrap();
        // The local admin cannot step down and leave only a vouched one: it goes with the pairing.
        let err = r.set_role("alex", Role::Member).unwrap_err().to_string();
        assert!(err.contains("at least one admin"), "{err}");
    }

    #[test]
    fn unpairing_or_withdrawing_the_right_signs_out_who_it_vouched_for() {
        let (_t, mut r) = repo();
        r.add_peer("macmini", &HOME, None).unwrap();
        assert!(
            r.signin_peer(&HOME).unwrap().is_none(),
            "off until an admin turns it on"
        );
        r.set_peer_signin("macmini", true).unwrap();
        assert!(r.signin_peer(&HOME).unwrap().is_some());
        let (id, _) = r
            .linked_user(&HOME, HomeUser::new(7), "alex", "macmini")
            .unwrap();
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

    #[test]
    fn converting_an_account_keeps_its_id_access_and_tokens_and_drops_the_rest() {
        use crate::repo::{Access, Who};
        let (_t, mut r) = repo();
        r.create_user_with_role("root", "$argon2id$x", Role::Admin)
            .unwrap();
        let henry = r
            .create_user_with_role("henry", "$argon2id$x", Role::Member)
            .unwrap();
        let p = r.create_project("songs").unwrap();
        r.set_member(p, "henry", Access::Owner).unwrap();
        r.create_session(henry, "tok", r.now() + 100).unwrap();
        r.create_api_token(henry, "hash", "laptop", r.now() + 100)
            .unwrap();
        r.convert_to_linked(henry, &HOME, HomeUser::new(3)).unwrap();
        let u = r.user_by_id(henry).unwrap().unwrap();
        assert_eq!(u.name, "henry");
        assert_eq!(r.home_of(henry).unwrap().as_deref(), Some(&**HOME));
        let (id, hash) = r.user_for_login("henry").unwrap().unwrap();
        assert_eq!((id, hash.as_str()), (henry, super::LINKED_MARKER));
        assert!(r.session_user("tok").unwrap().is_none(), "sessions end");
        assert_eq!(r.list_api_tokens(henry).unwrap().len(), 1, "tokens stay");
        assert_eq!(
            r.access(
                p,
                Who {
                    user_id: henry,
                    role: Role::Member
                }
            )
            .unwrap(),
            Access::Owner
        );
        assert_eq!(
            r.linked_user(&HOME, HomeUser::new(3), "henry", "win")
                .unwrap()
                .0,
            henry
        );
    }

    #[test]
    fn converting_refuses_admins_and_already_vouched_accounts() {
        let (_t, mut r) = repo();
        let root = r
            .create_user_with_role("root", "$argon2id$x", Role::Admin)
            .unwrap();
        let err = r
            .convert_to_linked(root, &HOME, HomeUser::new(3))
            .unwrap_err()
            .to_string();
        assert!(err.contains("admin"), "{err}");
        let (guest, _) = r
            .linked_user(&HOME, HomeUser::new(7), "guest", "macmini")
            .unwrap();
        let err = r
            .convert_to_linked(guest, &HOME, HomeUser::new(9))
            .unwrap_err()
            .to_string();
        assert!(err.contains("another node"), "{err}");
    }

    #[test]
    fn converting_merges_a_vouched_account_made_earlier_for_the_same_person() {
        use crate::repo::{Access, Who};
        let (_t, mut r) = repo();
        r.create_user_with_role("root", "$argon2id$x", Role::Admin)
            .unwrap();
        let henry = r
            .create_user_with_role("henry", "$argon2id$x", Role::Member)
            .unwrap();
        let (old, old_name) = r
            .linked_user(&HOME, HomeUser::new(3), "henry", "win")
            .unwrap();
        let (a, b) = (
            r.create_project("a").unwrap(),
            r.create_project("b").unwrap(),
        );
        r.set_member(a, "henry", Access::Viewer).unwrap();
        r.set_member(a, &old_name, Access::Editor).unwrap();
        r.set_member(b, &old_name, Access::Viewer).unwrap();
        r.convert_to_linked(henry, &HOME, HomeUser::new(3)).unwrap();
        assert!(r.user_by_id(old).unwrap().is_none());
        assert_eq!(
            r.access(
                a,
                Who {
                    user_id: henry,
                    role: Role::Member
                }
            )
            .unwrap(),
            Access::Editor
        );
        assert_eq!(
            r.access(
                b,
                Who {
                    user_id: henry,
                    role: Role::Member
                }
            )
            .unwrap(),
            Access::Viewer
        );
    }
}
