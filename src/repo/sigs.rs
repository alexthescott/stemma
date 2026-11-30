//! Detached snapshot signatures. A node signs the id of each snapshot it creates. Signatures
//! are evidence, never permission: nothing is trusted or refused because of one. They only
//! let a person see who vouched for a version and notice one nobody vouched for.

use super::{Repo, RepoError, Result};
use crate::identity::verify_snapshot;
use crate::model::Hash;
use rusqlite::params;
use std::collections::HashMap;

/// Who stands behind a snapshot, best first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SigStatus {
    /// Signed by this node's own key.
    ThisNode,
    /// Signed by a paired peer.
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

impl Repo {
    /// This node's public key (hex).
    #[cfg(test)]
    pub fn node_pubkey(&self) -> String {
        self.node.public_hex()
    }

    /// Every `(signer, signature)` stored for a snapshot.
    pub fn signatures_of(&self, id: &Hash) -> Result<Vec<(String, String)>> {
        let mut st = self.conn.prepare_cached(
            "SELECT signer, sig FROM snapshot_sigs WHERE snapshot_id = ?1 ORDER BY signer",
        )?;
        let rows = st.query_map(params![id.to_hex()], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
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
        let mine = self.node.public_hex();
        let peers: HashMap<String, String> = self
            .list_peers()?
            .into_iter()
            .map(|p| (p.pubkey, p.name))
            .collect();
        let mut out = HashMap::new();
        for id in ids {
            let mut best = SigStatus::Unsigned;
            for (signer, sig) in self.signatures_of(id)? {
                if verify_snapshot(&signer, &id.to_hex(), &sig).is_err() {
                    continue;
                }
                let found = if signer == mine {
                    SigStatus::ThisNode
                } else if let Some(name) = peers.get(&signer) {
                    SigStatus::Peer(name.clone())
                } else {
                    SigStatus::UnknownKey(signer)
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
                if verify_snapshot(&signer, &id.to_hex(), &sig).is_err() {
                    bad.push((*id, signer));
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
        let sigs = r.signatures_of(&a).unwrap();
        assert_eq!(sigs.len(), 1);
        assert_eq!(sigs[0].0, r.node_pubkey());
        assert_empty!(r.bad_signatures(&[a, b]).unwrap());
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

        // A signature that doesn't verify is refused outright and stores nothing.
        let bad = (id, friend.public_hex(), stranger.sign_snapshot(&hex));
        assert!(r.import_signatures(&[bad]).is_err());
        assert_eq!(r.signatures_of(&id).unwrap().len(), 1);

        // Signatures by a peer and by an unknown key are kept, labelled as such.
        let other = commit(&mut r, pid, b"two");
        r.import_signatures(&[(
            other,
            friend.public_hex(),
            friend.sign_snapshot(&other.to_hex()),
        )])
        .unwrap();
        // An id nobody has signed yet.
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
        // This node's own signature outranks a peer's on the same snapshot.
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
}
