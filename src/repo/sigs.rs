//! Detached snapshot signatures: evidence, never permission. Nothing is trusted or refused because
//! of one.

use super::{Repo, RepoError, Result};
use crate::identity::verify_snapshot;
use crate::model::Hash;
use rusqlite::params;
use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, OnceLock};

/// Signatures already checked in this process, keyed by the hash of (snapshot, signer, sig).
/// Verifying is a pure function of those bytes, so a success can never go stale.
fn verified() -> &'static Mutex<HashSet<Hash>> {
    static SEEN: OnceLock<Mutex<HashSet<Hash>>> = OnceLock::new();
    SEEN.get_or_init(Mutex::default)
}

/// `verify_snapshot`, remembering successes; failures are always rechecked.
fn verifies(id: &Hash, signer: &str, sig: &str) -> bool {
    let key = Hash::of(format!("{id}\0{signer}\0{sig}").as_bytes());
    if verified().lock().is_ok_and(|s| s.contains(&key)) {
        return true;
    }
    let ok = verify_snapshot(signer, &id.to_hex(), sig).is_ok();
    if ok {
        if let Ok(mut seen) = verified().lock() {
            // A bound, not an eviction policy: 32 bytes each, so about 8 MB at most.
            if seen.len() >= 250_000 {
                seen.clear();
            }
            seen.insert(key);
        }
    }
    ok
}

/// Who stands behind a snapshot, best first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SigStatus {
    ThisNode,
    Peer(String),
    /// Signed by a key this node has never paired with (public key hex).
    UnknownKey(String),
    /// No signature at all (made before signing existed, or by something that doesn't sign).
    Unsigned,
}

pub(super) fn insert_sig(
    tx: &rusqlite::Transaction,
    snapshot: &str,
    signer: &str,
    sig: &str,
) -> Result<()> {
    tx.execute(
        "INSERT OR IGNORE INTO snapshot_sigs (snapshot_id, signer, sig) VALUES (?1, ?2, ?3)",
        params![snapshot, signer, sig],
    )?;
    Ok(())
}

/// This node's two signatures on a snapshot it made (`docs/crypto.md`, "Signatures").
pub(super) fn insert_node_sigs(
    tx: &rusqlite::Transaction,
    node: &crate::identity::NodeKey,
    snapshot: &str,
) -> Result<()> {
    for (signer, sig) in node.snapshot_signatures(snapshot) {
        insert_sig(tx, snapshot, &signer, &sig)?;
    }
    Ok(())
}

impl Repo {
    /// Adds this node's ML-DSA signature to every snapshot it signed with Ed25519 alone (made
    /// before it had an ML-DSA key), while that Ed25519 signature can still be trusted. Adds
    /// rows only; returns how many. why: docs/crypto.md, "Signatures"
    pub fn sign_older_snapshots_with_pq(&mut self) -> Result<usize> {
        let (ed, pq) = (self.node.public_hex(), self.node.pq_public());
        let ids: Vec<(String, String)> = {
            let mut st = self.conn.prepare(
                "SELECT snapshot_id, sig FROM snapshot_sigs WHERE signer = ?1
                   AND snapshot_id NOT IN (SELECT snapshot_id FROM snapshot_sigs WHERE signer = ?2)",
            )?;
            let rows = st.query_map(params![ed, pq], |r| Ok((r.get(0)?, r.get(1)?)))?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        let mut added = 0;
        for batch in ids.chunks(500) {
            let tx = self.conn.transaction()?;
            for (id, sig) in batch {
                // Only what this node really vouched for: a damaged row gains nothing.
                if verify_snapshot(&ed, id, sig).is_err() {
                    continue;
                }
                insert_sig(&tx, id, &pq, &self.node.sign_snapshot_pq(id))?;
                added += 1;
            }
            tx.commit()?;
        }
        Ok(added)
    }

    #[cfg(test)]
    pub fn node_pubkey(&self) -> String {
        self.node.public_hex()
    }

    /// Both of this node's signing keys, sorted.
    #[cfg(test)]
    pub fn node_signers(&self) -> Vec<String> {
        let mut both = vec![self.node.public_hex(), self.node.pq_public()];
        both.sort();
        both
    }

    /// A signature row as a newer build might have stored it, without checking it.
    #[cfg(test)]
    pub fn store_signature_unchecked(&mut self, id: &Hash, signer: &str, sig: &str) -> Result<()> {
        let tx = self.conn.transaction()?;
        insert_sig(&tx, &id.to_hex(), signer, sig)?;
        tx.commit()?;
        Ok(())
    }

    /// Every `(signer, signature)` stored for a snapshot.
    pub fn signatures_of(&self, id: &Hash) -> Result<Vec<(String, String)>> {
        let mut st = self.conn.prepare_cached(
            "SELECT signer, sig FROM snapshot_sigs WHERE snapshot_id = ?1 ORDER BY signer",
        )?;
        let rows = st.query_map(params![id.to_hex()], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Every `(snapshot, signer, signature)` stored for `ids`, in one query.
    fn signatures_of_many(&self, ids: &[Hash]) -> Result<Vec<(Hash, String, String)>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        // Ids are hex, so the JSON array needs no escaping.
        let wanted = serde_json::to_string(&ids.iter().map(|h| h.to_hex()).collect::<Vec<_>>())
            .map_err(|_| RepoError::Invalid("bad id list".into()))?;
        let mut st = self.conn.prepare_cached(
            "SELECT snapshot_id, signer, sig FROM snapshot_sigs
             WHERE snapshot_id IN (SELECT value FROM json_each(?1)) ORDER BY snapshot_id, signer",
        )?;
        let rows = st.query_map(params![wanted], |r| {
            Ok((r.get::<_, String>(0)?, r.get(1)?, r.get(2)?))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (id, signer, sig) = row?;
            out.push((super::hash_col(id)?, signer, sig));
        }
        Ok(out)
    }

    /// Stores signatures received with snapshots. Each one is checked first: a signature that
    /// does not verify for its snapshot id and signer is an error, and nothing is stored.
    pub fn import_signatures(&mut self, items: &[(Hash, String, String)]) -> Result<()> {
        for (id, signer, sig) in items {
            verify_snapshot(signer, &id.to_hex(), sig).map_err(|_| {
                RepoError::Invalid(format!(
                    "a signature on snapshot {id} (key {}) does not verify",
                    crate::platform::short12(signer)
                ))
            })?;
        }
        let tx = self.conn.transaction()?;
        for (id, signer, sig) in items {
            insert_sig(&tx, &id.to_hex(), signer, sig)?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Who vouches for each snapshot. Signatures are re-verified here, so a damaged row can't
    /// make a snapshot look signed.
    pub fn signature_status(&self, ids: &[Hash]) -> Result<HashMap<Hash, SigStatus>> {
        let mine = [self.node.public_hex(), self.node.pq_public()];
        // Every key a peer signs with, Ed25519 and (once bound) ML-DSA, to its name.
        let peers: HashMap<String, String> = {
            let mut st = self.conn.prepare_cached(
                "SELECT k.pubkey, p.name FROM node_keys k JOIN peers p ON p.pubkey = k.node",
            )?;
            let rows = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        let mut stored: HashMap<Hash, Vec<(String, String)>> = HashMap::new();
        for (id, signer, sig) in self.signatures_of_many(ids)? {
            stored.entry(id).or_default().push((signer, sig));
        }
        let mut out = HashMap::new();
        for id in ids {
            let mut best = SigStatus::Unsigned;
            for (signer, sig) in stored.get(id).map_or(&[][..], Vec::as_slice) {
                if !verifies(id, signer, sig) {
                    continue;
                }
                let found = if mine.contains(signer) {
                    SigStatus::ThisNode
                } else if let Some(name) = peers.get(signer) {
                    SigStatus::Peer(name.clone())
                } else {
                    SigStatus::UnknownKey(signer.clone())
                };
                let rank = |s: &SigStatus| match s {
                    SigStatus::ThisNode => 3,
                    SigStatus::Peer(_) => 2,
                    SigStatus::UnknownKey(_) => 1,
                    SigStatus::Unsigned => 0,
                };
                if rank(&found) > rank(&best) {
                    best = found;
                }
            }
            out.insert(*id, best);
        }
        Ok(out)
    }

    /// Stored signatures that do not verify (damage or tampering), as `(snapshot, signer)`.
    pub fn bad_signatures(&self, ids: &[Hash]) -> Result<Vec<(Hash, String)>> {
        let mut bad = Vec::new();
        for id in ids {
            for (signer, sig) in self.signatures_of(id)? {
                match verify_snapshot(&signer, &id.to_hex(), &sig) {
                    // Stored by a newer build: this one cannot judge it, so it is not damage.
                    Ok(()) | Err(crate::identity::IdentityError::UnknownAlgorithm(_)) => {}
                    Err(_) => bad.push((*id, signer)),
                }
            }
        }
        Ok(bad)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::NodeKey;
    use crate::model::{Manifest, ManifestEntry};
    use crate::repo::CommitInfo;
    use crate::repo::{DataDir, MAIN_LINE};
    use crate::store::ingest_reader;

    fn repo() -> (tempfile::TempDir, Repo) {
        let dir = tempfile::tempdir().unwrap();
        let dd = DataDir::init(&dir.path().join("s")).unwrap();
        (dir, Repo::open(&dd).unwrap().with_clock(|| 1_700_000_000))
    }

    fn commit(r: &mut Repo, pid: i64, text: &[u8]) -> Hash {
        let rec = ingest_reader(r.blobs(), text).unwrap();
        let m = Manifest::new(vec![ManifestEntry {
            path: "a.txt".into(),
            size: rec.size,
            executable: false,
            file_hash: rec.file_hash,
            chunks: rec.chunks,
        }])
        .unwrap();
        r.commit(
            pid,
            MAIN_LINE,
            &m,
            CommitInfo {
                author: "alex",
                message: "m",
            },
        )
        .unwrap()
    }

    #[test]
    fn every_version_this_node_makes_is_signed_by_it() {
        let (_d, mut r) = repo();
        let pid = r.create_project("album").unwrap();
        let a = commit(&mut r, pid, b"one");
        let b = commit(&mut r, pid, b"two");
        let st = r.signature_status(&[a, b]).unwrap();
        assert_eq!(st[&a], SigStatus::ThisNode);
        assert_eq!(st[&b], SigStatus::ThisNode);
        // The same id asked for twice is still signed.
        let twice = r.signature_status(&[a, a]).unwrap();
        assert_eq!(twice[&a], SigStatus::ThisNode);
        let mut signers: Vec<String> = r
            .signatures_of(&a)
            .unwrap()
            .into_iter()
            .map(|s| s.0)
            .collect();
        signers.sort();
        let mut both = vec![r.node_pubkey(), r.node.pq_public()];
        both.sort();
        assert_eq!(signers, both, "Ed25519 and ML-DSA-87");
        assert_empty!(r.bad_signatures(&[a, b]).unwrap());
    }

    #[test]
    fn versions_signed_before_ml_dsa_gain_that_signature_once_and_only_if_genuine() {
        let (_d, mut r) = repo();
        let pid = r.create_project("album").unwrap();
        let old = commit(&mut r, pid, b"one");
        let damaged = commit(&mut r, pid, b"two");
        let pq = r.node.pq_public();
        // As a node from before ML-DSA left them: the Ed25519 signature alone.
        r.conn
            .execute("DELETE FROM snapshot_sigs WHERE signer = ?1", [&pq])
            .unwrap();
        r.conn
            .execute(
                "UPDATE snapshot_sigs SET sig = ?1 WHERE snapshot_id = ?2",
                params!["00".repeat(64), damaged.to_hex()],
            )
            .unwrap();
        assert_eq!(r.sign_older_snapshots_with_pq().unwrap(), 1);
        assert_eq!(r.sign_older_snapshots_with_pq().unwrap(), 0);
        let has_pq = |r: &Repo, id: &Hash| r.signatures_of(id).unwrap().iter().any(|s| s.0 == pq);
        assert!(has_pq(&r, &old));
        assert!(!has_pq(&r, &damaged));
        assert_empty!(r.bad_signatures(&[old]).unwrap());
    }

    #[test]
    fn signing_changes_no_snapshot_id() {
        // The id depends only on the snapshot's own fields, so a signature (stored beside it)
        // cannot move it. The golden tests in model/ pin the encoding itself.
        let (_d, mut r) = repo();
        let pid = r.create_project("album").unwrap();
        let id = commit(&mut r, pid, b"one");
        assert_eq!(r.snapshot(&id).unwrap().snapshot.id(), id);
    }

    #[test]
    fn signatures_from_others_are_checked_and_classified() {
        let (_d, mut r) = repo();
        let pid = r.create_project("album").unwrap();
        let id = commit(&mut r, pid, b"one");
        let friend = NodeKey::generate();
        let stranger = NodeKey::generate();
        r.add_peer("friend", &friend.public_hex(), None).unwrap();
        let hex = id.to_hex();

        let bad = (id, friend.public_hex(), stranger.sign_snapshot(&hex));
        assert!(r.import_signatures(&[bad]).is_err());
        assert_eq!(
            r.signatures_of(&id).unwrap().len(),
            2,
            "this node's own two"
        );

        let other = commit(&mut r, pid, b"two");
        r.import_signatures(&[(
            other,
            friend.public_hex(),
            friend.sign_snapshot(&other.to_hex()),
        )])
        .unwrap();
        let unsigned = Hash::of(b"never seen");
        let st = r.signature_status(&[unsigned]).unwrap();
        assert_eq!(st[&unsigned], SigStatus::Unsigned);
        r.import_signatures(&[(
            unsigned,
            stranger.public_hex(),
            stranger.sign_snapshot(&unsigned.to_hex()),
        )])
        .unwrap();
        assert_eq!(
            r.signature_status(&[unsigned]).unwrap()[&unsigned],
            SigStatus::UnknownKey(stranger.public_hex())
        );
        assert_eq!(
            r.signature_status(&[other]).unwrap()[&other],
            SigStatus::ThisNode
        );
    }

    #[test]
    fn a_peers_signature_alone_shows_the_peer_and_damage_is_noticed() {
        let (_d, mut r) = repo();
        let friend = NodeKey::generate();
        r.add_peer("friend", &friend.public_hex(), None).unwrap();
        let id = Hash::of(b"theirs");
        r.import_signatures(&[(id, friend.public_hex(), friend.sign_snapshot(&id.to_hex()))])
            .unwrap();
        assert_eq!(
            r.signature_status(&[id]).unwrap()[&id],
            SigStatus::Peer("friend".into())
        );
        // Tamper with the stored row: it no longer counts, and verify would say so.
        r.conn
            .execute("UPDATE snapshot_sigs SET sig = ?1", [&"00".repeat(64)])
            .unwrap();
        assert_eq!(r.signature_status(&[id]).unwrap()[&id], SigStatus::Unsigned);
        assert_eq!(r.bad_signatures(&[id]).unwrap().len(), 1);
    }

    #[test]
    fn a_bound_peers_signatures_by_either_key_name_the_peer() {
        let (_d, mut r) = repo();
        let friend = NodeKey::generate();
        r.add_peer("friend", &friend.public_hex(), None).unwrap();
        r.accept_binding(&friend.binding()).unwrap();
        let (ed, pq) = (Hash::of(b"ed"), Hash::of(b"pq"));
        r.import_signatures(&[
            (ed, friend.public_hex(), friend.sign_snapshot(&ed.to_hex())),
            (
                pq,
                friend.pq_public(),
                friend.sign_snapshot_pq(&pq.to_hex()),
            ),
        ])
        .unwrap();
        let st = r.signature_status(&[ed, pq]).unwrap();
        assert_eq!(st[&ed], SigStatus::Peer("friend".into()));
        assert_eq!(st[&pq], SigStatus::Peer("friend".into()));
    }

    #[test]
    fn a_signature_stored_by_a_newer_build_is_not_reported_as_damage() {
        let (_d, mut r) = repo();
        let id = Hash::of(b"later");
        r.store_signature_unchecked(&id, "future9:abcd", &"00".repeat(64))
            .unwrap();
        assert_empty!(r.bad_signatures(&[id]).unwrap());
        assert_eq!(r.signature_status(&[id]).unwrap()[&id], SigStatus::Unsigned);
    }
}
