//! The keys this node trusts for each peer, and the binding that moves a peer from its Ed25519
//! key as its name to its id. why: docs/crypto.md, "Node identity and binding"

use super::peers::Peer;
use super::{Repo, RepoError, Result};
use crate::db::to_sql_int;
use crate::identity::{key_alg, verify_binding, Alg, Binding, PubKey};
use rusqlite::{params, OptionalExtension, Transaction};

/// Every place a peer's name is kept, rewritten in one transaction when it binds. Labels and
/// notes keep the string they were written with: it only breaks ties, the same on every node.
const RENAMES: &[&str] = &[
    "UPDATE OR IGNORE peers SET pubkey = ?1 WHERE pubkey = ?2",
    "UPDATE lines SET remote_peer = ?1 WHERE remote_peer = ?2",
    "UPDATE OR IGNORE users SET home_node = ?1 WHERE home_node = ?2",
    "UPDATE project_members SET via_peer = ?1 WHERE via_peer = ?2",
    "UPDATE OR IGNORE project_member_claims SET home_node = ?1 WHERE home_node = ?2",
    "UPDATE project_member_claims SET via_peer = ?1 WHERE via_peer = ?2",
    "UPDATE OR IGNORE peer_removals SET peer_key = ?1 WHERE peer_key = ?2",
    "UPDATE user_keys SET node_pubkey = ?1 WHERE node_pubkey = ?2",
    "UPDATE node_keys SET node = ?1 WHERE node = ?2",
];

/// What became of a binding a peer sent.
#[derive(Debug, PartialEq, Eq)]
pub enum Bound {
    /// Its ML-DSA key is now pinned and every record of it renamed to its id.
    Now(Peer),
    /// Already bound with these keys; nothing changed.
    Already(Peer),
    /// The Ed25519 key belongs to no paired node.
    Stranger,
}

pub(super) fn pin_paired_key(tx: &Transaction, node: &PubKey, now: i64) -> Result<()> {
    tx.execute(
        "INSERT OR IGNORE INTO node_keys (node, pubkey, pinned_at, how) VALUES (?1, ?1, ?2, 'paired')",
        params![node, now],
    )?;
    Ok(())
}

pub(super) fn forget_keys(tx: &Transaction, node: &PubKey) -> Result<()> {
    tx.execute("DELETE FROM node_keys WHERE node = ?1", params![node])?;
    Ok(())
}

impl Repo {
    /// Pairs with `node` and takes its binding, as `stemma peer add` leaves two nodes.
    #[cfg(test)]
    pub fn add_bound_peer(
        &mut self,
        name: &str,
        node: &crate::identity::NodeKey,
        url: Option<&str>,
    ) -> Result<Peer> {
        self.add_peer(name, &node.public_key(), url)?;
        match self.accept_binding(&node.binding())? {
            Bound::Now(p) | Bound::Already(p) => Ok(p),
            Bound::Stranger => Err(RepoError::NotFound(name.to_owned())),
        }
    }

    /// The paired node that signs with `key` (an Ed25519 public key, as a request names it).
    pub fn peer_by_signing_key(&self, key: &str) -> Result<Option<Peer>> {
        let node: Option<String> = self
            .conn
            .query_row("SELECT node FROM node_keys WHERE pubkey = ?1", [key], |r| {
                r.get(0)
            })
            .optional()?;
        match node {
            Some(n) => self.peer_by_key(&n),
            None => Ok(None),
        }
    }

    /// A peer by its name here or by a key it signs with.
    pub fn peer_by_name_or_key(&self, s: &str) -> Result<Option<Peer>> {
        match self.peer_by_key(s)? {
            Some(p) => Ok(Some(p)),
            None => self.peer_by_signing_key(s),
        }
    }

    /// The Ed25519 key `p` signs with: how a node is named to other nodes.
    pub fn wire_key(&self, p: &Peer) -> Result<PubKey> {
        Ok(self
            .peer_key(&p.pubkey, Alg::Ed25519)?
            .map_or_else(|| p.pubkey.clone(), PubKey::stored))
    }

    /// Every paired node with the Ed25519 key it signs with.
    pub fn peers_with_wire_keys(&self) -> Result<Vec<(super::Peer, PubKey)>> {
        self.list_peers()?
            .into_iter()
            .map(|p| {
                let k = self.wire_key(&p)?;
                Ok((p, k))
            })
            .collect()
    }

    /// The peer's pinned key in `alg`, if any.
    pub fn peer_key(&self, node: &str, alg: Alg) -> Result<Option<String>> {
        let mut st = self
            .conn
            .prepare_cached("SELECT pubkey FROM node_keys WHERE node = ?1")?;
        let keys = st.query_map([node], |r| r.get::<_, String>(0))?;
        for k in keys {
            let k = k?;
            if key_alg(&k).ok() == Some(alg) {
                return Ok(Some(k));
            }
        }
        Ok(None)
    }

    /// How a node is named here: a pinned Ed25519 key becomes its node's name (its id once
    /// bound); anything else is returned as it came. For names that arrive from other nodes,
    /// which still name a node by its Ed25519 key.
    pub fn node_name(&self, name: &str) -> Result<String> {
        if self.node.is_me(name) {
            return Ok(self.node.public_hex());
        }
        let node: Option<String> = self
            .conn
            .query_row(
                "SELECT node FROM node_keys WHERE pubkey = ?1",
                [name],
                |r| r.get(0),
            )
            .optional()?;
        Ok(node.unwrap_or_else(|| name.to_owned()))
    }

    /// Takes a peer's binding: checks it is signed by both keys and that its Ed25519 key is one
    /// this node paired with, then pins the ML-DSA key and renames the peer to its id. A peer
    /// whose ML-DSA key is already pinned cannot swap it; it must pair again.
    pub fn accept_binding(&mut self, b: &Binding) -> Result<Bound> {
        verify_binding(b).map_err(|e| {
            RepoError::Invalid(format!("that node's key binding is not valid: {e}"))
        })?;
        let Some(peer) = self.peer_by_signing_key(&b.ed25519)? else {
            return Ok(Bound::Stranger);
        };
        if let Some(pinned) = self.peer_key(&peer.pubkey, Alg::MlDsa87)? {
            if pinned != b.mldsa87 || *peer.pubkey != *b.id {
                return Err(RepoError::Invalid(format!(
                    "{} sent a different ML-DSA key from the one pinned here; unpair and pair it again \
                     if its keys really changed",
                    peer.name
                )));
            }
            return Ok(Bound::Already(peer));
        }
        let now = to_sql_int(self.now());
        let old = peer.pubkey.clone();
        let tx = self.conn.transaction()?;
        for sql in RENAMES {
            tx.execute(sql, params![b.id, old])?;
        }
        tx.execute(
            "INSERT INTO node_keys (node, pubkey, pinned_at, how) VALUES (?1, ?2, ?3, 'binding')",
            params![b.id, b.mldsa87, now],
        )?;
        tx.commit()?;
        let peer = self
            .peer_by_key(&b.id)?
            .ok_or_else(|| RepoError::NotFound(format!("peer {:?} after binding", peer.name)))?;
        Ok(Bound::Now(peer))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::signin::HomeUser;
    use crate::identity::NodeKey;
    use crate::repo::testkit::repo;

    #[test]
    fn a_binding_pins_the_ml_dsa_key_and_renames_the_peer_everywhere() {
        let (_d, mut r) = repo();
        let friend = NodeKey::generate();
        let old = friend.public_key();
        r.add_peer("friend", &old, None).unwrap();
        let pid = r.create_project("album").unwrap();
        r.conn
            .execute_batch(&format!(
                "INSERT INTO lines (project_id, name, created_at, remote_peer, remote_name)
                   VALUES ({pid}, 'main@friend', 0, '{old}', 'main');
                 INSERT INTO users (name, password_hash, created_at, home_node, home_user)
                   VALUES ('sam', '', 0, '{old}', 7);
                 INSERT INTO peer_removals (peer_key, project_id, kind, seen_at)
                   VALUES ('{old}', {pid}, 'line', 0);"
            ))
            .unwrap();
        assert_eq!(r.peer_key(&old, Alg::MlDsa87).unwrap(), None);

        let b = friend.binding();
        let Bound::Now(p) = r.accept_binding(&b).unwrap() else {
            panic!("not bound")
        };
        let id = friend.id();
        assert_eq!(&*p.pubkey, id);
        assert_eq!(
            r.peer_key(&id, Alg::MlDsa87).unwrap(),
            Some(friend.pq_public())
        );
        assert_eq!(
            r.peer_key(&id, Alg::Ed25519).unwrap(),
            Some(old.to_string())
        );
        // Requests still name it by its Ed25519 key, and find it.
        assert_eq!(
            r.peer_by_signing_key(&old).unwrap().unwrap().pubkey,
            PubKey::for_test(&id)
        );
        assert_eq!(r.node_name(&old).unwrap(), id);
        let count = |sql: &str| -> i64 { r.conn.query_row(sql, [&id], |x| x.get(0)).unwrap() };
        assert_eq!(
            count("SELECT COUNT(*) FROM lines WHERE remote_peer = ?1"),
            1
        );
        assert_eq!(count("SELECT COUNT(*) FROM users WHERE home_node = ?1"), 1);
        assert_eq!(
            count("SELECT COUNT(*) FROM peer_removals WHERE peer_key = ?1"),
            1
        );
        assert_eq!(
            r.user_for_identity(&old, HomeUser::new(7)).unwrap(),
            r.user_for_identity(&id, HomeUser::new(7)).unwrap(),
            "the person is found by either name"
        );
        assert!(r
            .user_for_identity(&id, HomeUser::new(7))
            .unwrap()
            .is_some());

        assert!(matches!(r.accept_binding(&b).unwrap(), Bound::Already(_)));
    }

    #[test]
    fn a_binding_that_does_not_check_out_changes_nothing() {
        let (_d, mut r) = repo();
        let friend = NodeKey::generate();
        r.add_peer("friend", &friend.public_key(), None).unwrap();
        let good = friend.binding();
        let mutants = [
            Binding {
                id: "00".repeat(32),
                ..good.clone()
            },
            Binding {
                sig_pq: NodeKey::generate().binding().sig_pq,
                ..good.clone()
            },
            Binding {
                sig: "00".repeat(64),
                ..good.clone()
            },
            // Another node's ML-DSA key passed off as this one's.
            Binding {
                mldsa87: NodeKey::generate().pq_public(),
                ..good.clone()
            },
        ];
        for b in mutants {
            assert!(r.accept_binding(&b).is_err());
        }
        assert_eq!(
            r.peer_by_name("friend").unwrap().pubkey,
            friend.public_key()
        );
        assert_eq!(
            r.accept_binding(&NodeKey::generate().binding()).unwrap(),
            Bound::Stranger
        );
    }

    #[test]
    fn a_pinned_ml_dsa_key_cannot_be_swapped_by_a_second_binding() {
        let (_d, mut r) = repo();
        let friend = NodeKey::generate();
        r.add_peer("friend", &friend.public_key(), None).unwrap();
        r.accept_binding(&friend.binding()).unwrap();
        // Someone holding only the Ed25519 secret (say, once Ed25519 is broken) makes a key of
        // their own and binds it: the binding verifies, but the pinned key wins.
        let impostor = forged_binding(&friend);
        assert!(crate::identity::verify_binding(&impostor).is_ok());
        let err = r.accept_binding(&impostor).unwrap_err().to_string();
        assert!(err.contains("different ML-DSA key"), "{err}");
        assert_eq!(
            r.peer_key(&friend.id(), Alg::MlDsa87).unwrap(),
            Some(friend.pq_public())
        );
    }

    /// The Ed25519 half of `node`, paired with a fresh ML-DSA key: what an attacker who can forge
    /// Ed25519 could produce.
    fn forged_binding(node: &NodeKey) -> Binding {
        NodeKey::with_ed25519_of(node).binding()
    }

    #[test]
    fn pairing_again_with_a_bound_peer_keeps_its_record_name_and_grants() {
        let (_d, mut r) = repo();
        let friend = NodeKey::generate();
        r.add_bound_peer("friend", &friend, None).unwrap();
        r.create_project("album").unwrap();
        r.allow_peer("friend", "album").unwrap();
        let first = r.peer_by_name("friend").unwrap();

        // The other node pairs the other way round, naming itself differently: same record.
        let invite = r.create_peer_invite().unwrap();
        let secret = crate::repo::pairing_secret(&invite);
        let proof = crate::repo::pairing_proof(&secret, &friend.public_key());
        let (peer, _) = r
            .pair_with_proof(
                &proof,
                &friend.public_key(),
                "friendnode",
                Some("http://10.0.0.2:9000"),
            )
            .unwrap()
            .expect("the code matches");
        assert_eq!(peer.id, first.id);
        assert_eq!(peer.name, "friend");
        assert_eq!(peer.url.as_deref(), Some("http://10.0.0.2:9000"));
        assert_eq!(r.list_peers().unwrap().len(), 1);
        assert!(r.peer_by_name("friendnode").is_err());
        assert_eq!(r.peer_projects(first.id).unwrap().len(), 1);
        // The code was spent all the same.
        assert!(r
            .pair_with_proof(&proof, &friend.public_key(), "friendnode", None)
            .unwrap()
            .is_none());

        // Joining it from this side finds it too, and an address it did not bring is kept.
        let (peer, paired) = r.pair_peer("other", &friend.public_key(), None).unwrap();
        assert_eq!((peer.id, paired), (first.id, crate::repo::Paired::Already));
        assert_eq!(peer.url.as_deref(), Some("http://10.0.0.2:9000"));
        // A different node asking for a taken name is still refused.
        let stranger = NodeKey::generate();
        assert!(matches!(
            r.pair_peer("friend", &stranger.public_key(), None),
            Err(RepoError::AlreadyExists(_))
        ));
    }

    #[test]
    fn unpairing_forgets_the_pinned_keys() {
        let (_d, mut r) = repo();
        let friend = NodeKey::generate();
        r.add_peer("friend", &friend.public_key(), None).unwrap();
        r.accept_binding(&friend.binding()).unwrap();
        r.remove_peer("friend").unwrap();
        assert_eq!(r.peer_by_signing_key(&friend.public_key()).unwrap(), None);
        // Pairing again starts from the Ed25519 key, as at first.
        r.add_peer("friend", &friend.public_key(), None).unwrap();
        assert!(matches!(
            r.accept_binding(&friend.binding()).unwrap(),
            Bound::Now(_)
        ));
    }
}
