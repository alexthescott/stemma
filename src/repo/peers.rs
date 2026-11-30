//! Paired nodes (peers): who they are, what they may read, one-time pairing codes, and the
//! single-use record of signed requests. Everything here is local metadata; no objects move.

use super::{Repo, RepoError, Result};
use crate::db::{from_sql_int, to_sql_int};
use crate::identity::{random_hex, MAX_SKEW_SECS};
use rusqlite::{params, OptionalExtension};

/// A pairing code stays valid this long.
pub const INVITE_TTL_SECS: u64 = 15 * 60;
/// Most outstanding pairing codes; stops a script from filling the table.
const MAX_INVITES: i64 = 20;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Peer {
    pub id: i64,
    pub name: String,
    pub pubkey: String,
    pub url: Option<String>,
    pub created_at: u64,
    pub last_seen: Option<u64>,
    /// This node's admin lets the peer vouch for people signing in here.
    pub signin_allowed: bool,
    /// Whether both nodes are one person's, or two people's.
    pub kind: PeerKind,
    /// The node admin's switch for letting this pairing clone projects; `None` is the default
    /// for its kind (see [`Peer::cloning_allowed`]).
    pub cloning: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PeerKind {
    Same,
    Other,
}

impl PeerKind {
    pub fn as_str(self) -> &'static str {
        match self {
            PeerKind::Same => "same",
            PeerKind::Other => "other",
        }
    }

    pub fn parse(s: &str) -> Result<Self> {
        match s {
            "same" => Ok(PeerKind::Same),
            "other" => Ok(PeerKind::Other),
            _ => Err(RepoError::Invalid(format!(
                "unknown pairing kind {s:?} (use same or other)"
            ))),
        }
    }
}

impl Peer {
    /// Whether project admins may let this peer clone projects: the node admin's switch, or on
    /// for a same-account pairing and off for a different-account one.
    pub fn cloning_allowed(&self) -> bool {
        self.cloning.unwrap_or(self.kind == PeerKind::Same)
    }
}

fn code_hash(code: &str) -> String {
    blake3::hash(format!("stemma peer invite v1\n{code}").as_bytes())
        .to_hex()
        .to_string()
}

/// The shared secret both nodes derive from a pairing code. The code itself never crosses the
/// wire: the joiner proves it holds it with [`pairing_proof`], and the answerer proves the same
/// back with a MAC keyed by this secret, so a node in the middle can neither learn the code
/// from the request nor impersonate the answerer.
pub fn pairing_secret(code: &str) -> String {
    code_hash(code)
}

/// What the joiner sends instead of the code: a keyed hash over its own public key.
pub fn pairing_proof(secret: &str, joiner_pubkey: &str) -> String {
    let key = blake3::derive_key("stemma pairing proof v2", secret.as_bytes());
    blake3::keyed_hash(&key, joiner_pubkey.as_bytes())
        .to_hex()
        .to_string()
}

/// Longest peer name we store.
const MAX_PEER_NAME: usize = 64;

fn peer_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Peer> {
    Ok(Peer {
        id: r.get(0)?,
        name: r.get(1)?,
        pubkey: r.get(2)?,
        url: r.get(3)?,
        created_at: from_sql_int(r.get(4)?),
        last_seen: r.get::<_, Option<i64>>(5)?.map(from_sql_int),
        signin_allowed: r.get(6)?,
        kind: PeerKind::parse(&r.get::<_, String>(7)?).unwrap_or(PeerKind::Other),
        cloning: r.get(8)?,
    })
}

fn insert_peer(
    tx: &rusqlite::Transaction<'_>,
    name: &str,
    pubkey: &str,
    url: Option<&str>,
    now: i64,
) -> Result<Peer> {
    super::validate_name("peer", name)?;
    // The name comes from the other node and is handed to `stemma peer ...` as an argument.
    if name.starts_with('-') {
        return Err(RepoError::Invalid(
            "peer name cannot start with '-'".to_owned(),
        ));
    }
    if name.len() > MAX_PEER_NAME {
        return Err(RepoError::Invalid(format!(
            "peer name is longer than {MAX_PEER_NAME} bytes"
        )));
    }
    let taken: Option<String> = tx
        .query_row(
            "SELECT name FROM peers WHERE name = ?1 OR pubkey = ?2",
            params![name, pubkey],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(t) = taken {
        return Err(RepoError::AlreadyExists(format!("peer {t:?}")));
    }
    tx.execute(
        "INSERT INTO peers (name, pubkey, url, created_at) VALUES (?1, ?2, ?3, ?4)",
        params![name, pubkey, url, now],
    )?;
    Ok(Peer {
        id: tx.last_insert_rowid(),
        name: name.to_owned(),
        pubkey: pubkey.to_owned(),
        url: url.map(str::to_owned),
        created_at: from_sql_int(now),
        last_seen: None,
        signin_allowed: false,
        kind: PeerKind::Other,
        cloning: None,
    })
}

const PEER_COLS: &str =
    "id, name, pubkey, url, created_at, last_seen, signin_allowed, kind, cloning";

impl Repo {
    /// The project's cross-node identity.
    pub fn project_uid(&self, project: &str) -> Result<String> {
        self.conn
            .query_row(
                "SELECT uid FROM projects WHERE name = ?1",
                params![project],
                |r| r.get(0),
            )
            .optional()?
            .ok_or_else(|| RepoError::NotFound(format!("project {project:?}")))
    }

    /// Makes a one-time pairing code, valid for [`INVITE_TTL_SECS`]. Only its hash is stored.
    pub fn create_peer_invite(&mut self) -> Result<String> {
        let now = to_sql_int(self.now());
        self.conn.execute(
            "DELETE FROM peer_invites WHERE expires_at <= ?1",
            params![now],
        )?;
        let open: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM peer_invites", [], |r| r.get(0))?;
        if open >= MAX_INVITES {
            return Err(RepoError::Invalid(
                "too many pairing codes are outstanding; wait for them to expire".into(),
            ));
        }
        let code = random_hex(10);
        self.conn.execute(
            "INSERT INTO peer_invites (code_hash, expires_at) VALUES (?1, ?2)",
            params![code_hash(&code), now + to_sql_int(INVITE_TTL_SECS)],
        )?;
        Ok(code)
    }

    pub fn add_peer(&mut self, name: &str, pubkey: &str, url: Option<&str>) -> Result<Peer> {
        let now = to_sql_int(self.now());
        let tx = self.conn.transaction()?;
        let peer = insert_peer(&tx, name, pubkey, url, now)?;
        tx.commit()?;
        Ok(peer)
    }

    /// Answers a pairing request: finds the open invite whose secret matches `proof`, spends it
    /// and records the peer, all in one transaction. A name that is already taken rolls the
    /// whole thing back, so it doesn't burn the code. `Ok(None)` means no invite matched; this
    /// says nothing about names or keys, so it can't be used to probe them. Returns the secret
    /// so the caller can prove it holds the code too.
    pub fn pair_with_proof(
        &mut self,
        proof: &str,
        joiner_pubkey: &str,
        name: &str,
        url: Option<&str>,
    ) -> Result<Option<(Peer, String)>> {
        let now = to_sql_int(self.now());
        let tx = self.conn.transaction()?;
        let secrets: Vec<String> = {
            let mut st = tx.prepare("SELECT code_hash FROM peer_invites WHERE expires_at > ?1")?;
            let rows = st.query_map(params![now], |r| r.get(0))?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        let Some(secret) = secrets.into_iter().find(|sec| {
            // Hash equality in blake3 is constant time.
            let want = pairing_proof(sec, joiner_pubkey);
            match (
                blake3::Hash::from_hex(want.as_bytes()),
                blake3::Hash::from_hex(proof.as_bytes()),
            ) {
                (Ok(a), Ok(b)) => a == b,
                _ => false,
            }
        }) else {
            return Ok(None);
        };
        tx.execute(
            "DELETE FROM peer_invites WHERE code_hash = ?1",
            params![secret],
        )?;
        let peer = insert_peer(&tx, name, joiner_pubkey, url, now)?;
        tx.commit()?;
        Ok(Some((peer, secret)))
    }

    pub fn peer_by_key(&self, pubkey: &str) -> Result<Option<Peer>> {
        Ok(self
            .conn
            .query_row(
                &format!("SELECT {PEER_COLS} FROM peers WHERE pubkey = ?1"),
                params![pubkey],
                peer_row,
            )
            .optional()?)
    }

    pub fn peer_by_name(&self, name: &str) -> Result<Peer> {
        self.conn
            .query_row(
                &format!("SELECT {PEER_COLS} FROM peers WHERE name = ?1"),
                params![name],
                peer_row,
            )
            .optional()?
            .ok_or_else(|| RepoError::NotFound(format!("peer {name:?}")))
    }

    pub fn list_peers(&self) -> Result<Vec<Peer>> {
        let mut st = self
            .conn
            .prepare(&format!("SELECT {PEER_COLS} FROM peers ORDER BY name"))?;
        let rows = st.query_map([], peer_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Unpairs a peer. Its grants and nonces go with it; nothing it already pulled is touched.
    pub fn remove_peer(&mut self, name: &str) -> Result<()> {
        let key = self.peer_by_name(name)?.pubkey;
        let tx = self.conn.transaction()?;
        tx.execute("DELETE FROM peers WHERE name = ?1", params![name])?;
        // People it vouched for are signed out: the trust their sessions rest on is gone. Their
        // accounts stay, with their project access, in case the node is paired again.
        super::linked::end_sessions_from(&tx, &key)?;
        // Nobody it vouched for stays an admin here.
        super::linked::demote_admins_from(&tx, &key)?;
        tx.commit()?;
        Ok(())
    }

    /// Lets `peer` read `project`.
    pub fn allow_peer(&mut self, peer: &str, project: &str) -> Result<()> {
        let p = self.peer_by_name(peer)?;
        let pid = self.project_id(project)?;
        self.conn.execute(
            "INSERT OR IGNORE INTO peer_projects (peer_id, project_id) VALUES (?1, ?2)",
            params![p.id, pid],
        )?;
        Ok(())
    }

    pub fn deny_peer(&mut self, peer: &str, project: &str) -> Result<()> {
        let p = self.peer_by_name(peer)?;
        let pid = self.project_id(project)?;
        self.conn.execute(
            "DELETE FROM peer_projects WHERE peer_id = ?1 AND project_id = ?2",
            params![p.id, pid],
        )?;
        Ok(())
    }

    /// `(name, uid)` of each project the peer may read, by name.
    pub fn peer_projects(&self, peer_id: i64) -> Result<Vec<(String, String)>> {
        let mut st = self.conn.prepare(
            "SELECT p.name, p.uid FROM peer_projects g JOIN projects p ON p.id = g.project_id
             WHERE g.peer_id = ?1 ORDER BY p.name",
        )?;
        let rows = st.query_map(params![peer_id], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The project with this `uid`, if (and only if) the peer has been allowed to read it.
    pub fn peer_project(&self, peer_id: i64, uid: &str) -> Result<Option<super::ProjectId>> {
        Ok(self
            .conn
            .query_row(
                "SELECT p.id FROM peer_projects g JOIN projects p ON p.id = g.project_id
                 WHERE g.peer_id = ?1 AND p.uid = ?2",
                params![peer_id, uid],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// Marks the pairing as the same person's two nodes, or as two people's.
    pub fn set_peer_kind(&mut self, peer: &str, kind: PeerKind) -> Result<()> {
        let key = self.peer_by_name(peer)?.pubkey;
        let tx = self.conn.transaction()?;
        tx.execute(
            "UPDATE peers SET kind = ?1 WHERE name = ?2",
            params![kind.as_str(), peer],
        )?;
        // Only a pairing that is the same person's own lets an account it vouches for be an admin.
        if kind != PeerKind::Same {
            super::linked::demote_admins_from(&tx, &key)?;
        }
        tx.commit()?;
        Ok(())
    }

    /// The node admin's cloning switch for a pairing: `Some(true)` on, `Some(false)` off, `None`
    /// back to the default for its kind. Turning it off revokes nothing already given.
    pub fn set_peer_cloning(&mut self, peer: &str, cloning: Option<bool>) -> Result<()> {
        let n = self.conn.execute(
            "UPDATE peers SET cloning = ?1 WHERE name = ?2",
            params![cloning, peer],
        )?;
        if n == 0 {
            return Err(RepoError::NotFound(format!("peer {peer:?}")));
        }
        Ok(())
    }

    /// Whether project admins may let `peer` clone projects (see [`Peer::cloning_allowed`]).
    pub fn cloning_allowed(&self, peer: &str) -> Result<bool> {
        Ok(self.peer_by_name(peer)?.cloning_allowed())
    }

    /// Sets (or clears) the address used to reach a peer. The address must be a valid node URL.
    pub fn set_peer_url(&mut self, peer: &str, url: Option<&str>) -> Result<()> {
        if let Some(u) = url {
            if u.len() > 200 || crate::net::host::parse_server_url(u).is_err() {
                return Err(RepoError::Invalid(
                    "that is not a valid node address (use http://host:port or https://host)"
                        .into(),
                ));
            }
        }
        let n = self.conn.execute(
            "UPDATE peers SET url = ?1 WHERE name = ?2",
            params![url, peer],
        )?;
        if n == 0 {
            return Err(RepoError::NotFound(format!("peer {peer:?}")));
        }
        Ok(())
    }

    /// Lets `peer` push versions into `project` (they land as `line@peer` copies; nothing of ours
    /// moves). Separate from [`allow_peer`](Self::allow_peer), which is about reading.
    pub fn allow_push(&mut self, peer: &str, project: &str) -> Result<()> {
        let p = self.peer_by_name(peer)?;
        let pid = self.project_id(project)?;
        self.conn.execute(
            "INSERT OR IGNORE INTO peer_push_grants (peer_id, project_id) VALUES (?1, ?2)",
            params![p.id, pid],
        )?;
        Ok(())
    }

    pub fn deny_push(&mut self, peer: &str, project: &str) -> Result<()> {
        let p = self.peer_by_name(peer)?;
        let pid = self.project_id(project)?;
        self.conn.execute(
            "DELETE FROM peer_push_grants WHERE peer_id = ?1 AND project_id = ?2",
            params![p.id, pid],
        )?;
        Ok(())
    }

    /// `(name, uid)` of each project the peer may push into.
    pub fn peer_push_projects(&self, peer_id: i64) -> Result<Vec<(String, String)>> {
        let mut st = self.conn.prepare(
            "SELECT p.name, p.uid FROM peer_push_grants g JOIN projects p ON p.id = g.project_id
             WHERE g.peer_id = ?1 ORDER BY p.name",
        )?;
        let rows = st.query_map(params![peer_id], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The project with this `uid`, if (and only if) the peer may push into it.
    pub fn peer_push_project(&self, peer_id: i64, uid: &str) -> Result<Option<super::ProjectId>> {
        Ok(self
            .conn
            .query_row(
                "SELECT p.id FROM peer_push_grants g JOIN projects p ON p.id = g.project_id
                 WHERE g.peer_id = ?1 AND p.uid = ?2",
                params![peer_id, uid],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// Remembers that this node just did `kind` (`fetch`, `push` or `received`) with a peer for a
    /// project.
    pub fn note_peer_activity(
        &mut self,
        peer_id: i64,
        project: super::ProjectId,
        kind: &str,
    ) -> Result<()> {
        let now = to_sql_int(self.now());
        self.conn.execute(
            "INSERT INTO peer_activity (peer_id, project_id, kind, at) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (peer_id, project_id, kind) DO UPDATE SET at = excluded.at",
            params![peer_id, project, kind, now],
        )?;
        Ok(())
    }

    /// `(project name, kind, when)` for everything this node has done with a peer.
    pub fn peer_activity(&self, peer_id: i64) -> Result<Vec<(String, String, u64)>> {
        let mut st = self.conn.prepare(
            "SELECT p.name, a.kind, a.at FROM peer_activity a JOIN projects p ON p.id = a.project_id
             WHERE a.peer_id = ?1 ORDER BY p.name, a.kind",
        )?;
        let rows = st.query_map(params![peer_id], |r| {
            Ok((r.get(0)?, r.get(1)?, from_sql_int(r.get(2)?)))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Records a signed request as seen. False when this peer already used this nonce (a
    /// replay). Old records are dropped once their timestamp could no longer be accepted anyway.
    pub fn claim_peer_nonce(&mut self, peer_id: i64, nonce: &str, ts: u64) -> Result<bool> {
        let now = self.now();
        // One commit rather than three: this runs for every object a peer fetches.
        let tx = self.conn.transaction()?;
        tx.execute(
            "DELETE FROM peer_nonces WHERE ts < ?1",
            params![to_sql_int(now.saturating_sub(2 * MAX_SKEW_SECS))],
        )?;
        let n = tx.execute(
            "INSERT OR IGNORE INTO peer_nonces (peer_id, nonce, ts) VALUES (?1, ?2, ?3)",
            params![peer_id, nonce, to_sql_int(ts)],
        )?;
        tx.execute(
            "UPDATE peers SET last_seen = ?1 WHERE id = ?2",
            params![to_sql_int(now), peer_id],
        )?;
        tx.commit()?;
        Ok(n == 1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repo::DataDir;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Arc;

    fn repo() -> (tempfile::TempDir, Repo, Arc<AtomicU64>) {
        let dir = tempfile::tempdir().unwrap();
        let dd = DataDir::init(&dir.path().join("store")).unwrap();
        let t = Arc::new(AtomicU64::new(1_700_000_000));
        let t2 = t.clone();
        let r = Repo::open(&dd)
            .unwrap()
            .with_clock(move || t2.load(Ordering::SeqCst));
        (dir, r, t)
    }

    #[test]
    fn a_pairing_code_works_once_and_expires() {
        let (_d, mut r, t) = repo();
        let pair = |r: &mut Repo, code: &str, name: &str| {
            let key = format!("key-of-{name}");
            let proof = pairing_proof(&pairing_secret(code), &key);
            r.pair_with_proof(&proof, &key, name, None)
                .unwrap()
                .is_some()
        };
        let a = r.create_peer_invite().unwrap();
        assert!(!pair(&mut r, "wrong", "w"));
        assert!(pair(&mut r, &a, "first"));
        assert!(!pair(&mut r, &a, "second"), "single use");
        let b = r.create_peer_invite().unwrap();
        t.fetch_add(INVITE_TTL_SECS, Ordering::SeqCst);
        assert!(!pair(&mut r, &b, "late"), "expired");
    }

    #[test]
    fn push_grants_are_separate_from_read_grants_and_go_with_the_project() {
        let (_d, mut r, _t) = repo();
        let p = r.add_peer("bob", &"aa".repeat(32), None).unwrap();
        let pid = r.create_project("album").unwrap();
        let uid = r.project_uid("album").unwrap();
        assert_eq!(
            r.peer_push_project(p.id, &uid).unwrap(),
            None,
            "nothing by default"
        );
        r.allow_push("bob", "album").unwrap();
        r.allow_push("bob", "album").unwrap(); // idempotent
        assert_eq!(r.peer_push_project(p.id, &uid).unwrap(), Some(pid));
        assert_eq!(
            r.peer_project(p.id, &uid).unwrap(),
            None,
            "pushing does not grant reading"
        );
        r.allow_peer("bob", "album").unwrap();
        r.deny_peer("bob", "album").unwrap();
        assert_eq!(
            r.peer_push_project(p.id, &uid).unwrap(),
            Some(pid),
            "denying reads keeps pushes"
        );
        assert_eq!(
            r.peer_push_projects(p.id).unwrap(),
            [("album".to_owned(), uid.clone())]
        );
        r.deny_push("bob", "album").unwrap();
        assert_eq!(r.peer_push_project(p.id, &uid).unwrap(), None);
        assert!(r.allow_push("nobody", "album").is_err());
        assert!(r.allow_push("bob", "no-such-project").is_err());
    }

    #[test]
    fn activity_is_remembered_per_peer_and_project_and_forgotten_with_them() {
        let (_d, mut r, t) = repo();
        let p = r.add_peer("bob", &"aa".repeat(32), None).unwrap();
        let pid = r.create_project("album").unwrap();
        r.note_peer_activity(p.id, pid, "fetch").unwrap();
        t.fetch_add(60, Ordering::SeqCst);
        r.note_peer_activity(p.id, pid, "push").unwrap();
        t.fetch_add(60, Ordering::SeqCst);
        r.note_peer_activity(p.id, pid, "fetch").unwrap(); // updates, no duplicate row
        let a = r.peer_activity(p.id).unwrap();
        assert_eq!(
            a,
            [
                ("album".to_owned(), "fetch".to_owned(), 1_700_000_120),
                ("album".to_owned(), "push".to_owned(), 1_700_000_060),
            ]
        );
        // Deleting the project (which also removes its grants) does not trip over these rows.
        r.allow_push("bob", "album").unwrap();
        r.allow_peer("bob", "album").unwrap();
        let guard = std::collections::HashSet::new();
        r.delete_project_and_reclaim(pid, &guard, std::time::Duration::from_secs(0))
            .unwrap();
        assert_eq!(r.peer_activity(p.id).unwrap(), []);
        assert_eq!(r.peer_push_projects(p.id).unwrap(), []);
        assert_eq!(r.peer_projects(p.id).unwrap(), []);
    }

    #[test]
    fn invites_are_capped_and_stored_hashed() {
        let (_d, mut r, _t) = repo();
        let code = r.create_peer_invite().unwrap();
        let stored: String = r
            .conn
            .query_row("SELECT code_hash FROM peer_invites", [], |x| x.get(0))
            .unwrap();
        assert!(!stored.contains(&code));
        for _ in 1..MAX_INVITES {
            r.create_peer_invite().unwrap();
        }
        assert!(r.create_peer_invite().is_err());
    }

    #[test]
    fn peers_are_unique_by_name_and_key() {
        let (_d, mut r, _t) = repo();
        let p = r
            .add_peer("bob", &"aa".repeat(32), Some("http://b:1"))
            .unwrap();
        assert!(r.add_peer("bob", &"bb".repeat(32), None).is_err());
        assert!(r.add_peer("carol", &"aa".repeat(32), None).is_err());
        assert!(r.add_peer("--data-dir=/x", &"dd".repeat(32), None).is_err());
        assert_eq!(r.peer_by_key(&"aa".repeat(32)).unwrap(), Some(p));
        assert_eq!(r.peer_by_key(&"cc".repeat(32)).unwrap(), None);
        assert_eq!(r.list_peers().unwrap().len(), 1);
    }

    #[test]
    fn grants_follow_projects_and_go_with_the_peer() {
        let (_d, mut r, _t) = repo();
        r.create_project("album").unwrap();
        r.create_project("demos").unwrap();
        let p = r.add_peer("bob", &"aa".repeat(32), None).unwrap();
        assert!(
            r.peer_projects(p.id).unwrap().is_empty(),
            "nothing by default"
        );
        r.allow_peer("bob", "album").unwrap();
        r.allow_peer("bob", "album").unwrap();
        let g = r.peer_projects(p.id).unwrap();
        assert_eq!(g.len(), 1);
        assert_eq!(g[0].1, r.project_uid("album").unwrap());
        r.deny_peer("bob", "album").unwrap();
        assert_empty!(r.peer_projects(p.id).unwrap());
        assert!(r.allow_peer("nobody", "album").is_err());
        assert!(r.allow_peer("bob", "missing").is_err());
        r.allow_peer("bob", "demos").unwrap();
        r.remove_peer("bob").unwrap();
        assert_empty!(r.list_peers().unwrap());
        assert!(r.remove_peer("bob").is_err());
        // The project is untouched.
        assert!(r.project_uid("demos").is_ok());
    }

    #[test]
    fn a_nonce_works_once_per_peer() {
        let (_d, mut r, t) = repo();
        let a = r.add_peer("a", &"aa".repeat(32), None).unwrap();
        let b = r.add_peer("b", &"bb".repeat(32), None).unwrap();
        let now = t.load(Ordering::SeqCst);
        assert!(r.claim_peer_nonce(a.id, "n1", now).unwrap());
        assert!(!r.claim_peer_nonce(a.id, "n1", now).unwrap(), "replay");
        assert!(r.claim_peer_nonce(b.id, "n1", now).unwrap(), "other peer");
        // Old records are forgotten, but by then the timestamp is refused anyway.
        t.fetch_add(2 * MAX_SKEW_SECS + 1, Ordering::SeqCst);
        assert!(r
            .claim_peer_nonce(a.id, "n2", now + 2 * MAX_SKEW_SECS + 1)
            .unwrap());
        let left: i64 = r
            .conn
            .query_row("SELECT COUNT(*) FROM peer_nonces", [], |x| x.get(0))
            .unwrap();
        assert_eq!(left, 1);
    }

    #[test]
    fn new_projects_get_distinct_uids() {
        let (_d, mut r, _t) = repo();
        r.create_project("album").unwrap();
        r.create_project("demos").unwrap();
        let a = r.project_uid("album").unwrap();
        let b = r.project_uid("demos").unwrap();
        assert_eq!(a.len(), 32);
        assert_ne!(a, b);
    }

    #[test]
    fn pairing_by_proof_spends_the_code_only_on_success() {
        let (_d, mut r, _t) = repo();
        let code = r.create_peer_invite().unwrap();
        let secret = pairing_secret(&code);
        let key = "ab".repeat(32);
        // A proof from the wrong code matches nothing.
        let bad = pairing_proof(&pairing_secret("nope"), &key);
        assert!(r
            .pair_with_proof(&bad, &key, "bob", None)
            .unwrap()
            .is_none());
        // A proof made for another key doesn't work for this one.
        let other = pairing_proof(&secret, &"cd".repeat(32));
        assert!(r
            .pair_with_proof(&other, &key, "bob", None)
            .unwrap()
            .is_none());
        // A bad name fails without burning the code.
        let good = pairing_proof(&secret, &key);
        assert!(r.pair_with_proof(&good, &key, " bad ", None).is_err());
        assert!(r
            .pair_with_proof(&good, &key, &"x".repeat(65), None)
            .is_err());
        let (peer, got) = r
            .pair_with_proof(&good, &key, "bob", None)
            .unwrap()
            .unwrap();
        assert_eq!((peer.name.as_str(), got), ("bob", secret));
        assert!(r
            .pair_with_proof(&good, &key, "again", None)
            .unwrap()
            .is_none());
    }
}
