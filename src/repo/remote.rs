//! Mirrors of other nodes' work: projects matched by `uid`, lines named `main@bob` that only a
//! pull moves, and the queries a peer's pull needs answered. Nothing here touches local lines.

use super::{hash_col, Repo, RepoError, Result};
use crate::db::to_sql_int;
use crate::model::{Hash, Snapshot};
use rusqlite::{params, OptionalExtension};
use std::collections::HashSet;

/// How a peer's line compares with the local line of the same name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineSync {
    /// Same version on both sides.
    InSync,
    /// The peer is ahead and we have nothing it lacks: the local line can simply move forward.
    FastForward,
    /// We are ahead; the peer would get our work by pulling from us.
    Ahead,
    /// Both sides have versions the other lacks: a merge (or a fork) is the user's decision.
    Diverged,
    /// There is no local line of that name yet.
    New,
}

impl LineSync {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::InSync => "in_sync",
            Self::FastForward => "fast_forward",
            Self::Ahead => "ahead",
            Self::Diverged => "diverged",
            Self::New => "new",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MirrorStatus {
    /// The mirror line here, e.g. `main@bob`.
    pub mirror: String,
    /// The line's name on the peer, e.g. `main`.
    pub remote_line: String,
    pub peer_pubkey: String,
    /// The peer's name here, unless it has been unpaired.
    pub peer_name: Option<String>,
    /// The local line it is compared with, if there is one.
    pub local: Option<String>,
    pub state: LineSync,
}

/// `(id, name, uid, nodes it came from)` of a project that came from other nodes.
pub type Copy = (super::ProjectId, String, String, Vec<String>);

impl Repo {
    pub fn project_by_uid(&self, uid: &str) -> Result<Option<(super::ProjectId, String)>> {
        Ok(self
            .conn
            .query_row(
                "SELECT id, name FROM projects WHERE uid = ?1",
                params![uid],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?)
    }

    /// A new project that keeps another node's `uid`, so later pulls match it however either
    /// side renames it. Starts with an empty local `main`, like any project.
    pub fn create_project_with_uid(&mut self, name: &str, uid: &str) -> Result<super::ProjectId> {
        if uid.len() != 32 || !uid.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
            return Err(RepoError::Invalid("project uid".into()));
        }
        let id = self.create_project(name)?;
        self.conn.execute(
            "UPDATE projects SET uid = ?1 WHERE id = ?2",
            params![uid, id],
        )?;
        Ok(id)
    }

    /// Refuses to let local work move a line that mirrors another node.
    pub(super) fn ensure_local_line(&self, project: super::ProjectId, line: &str) -> Result<()> {
        let remote: Option<Option<String>> = self
            .conn
            .query_row(
                "SELECT remote_peer FROM lines WHERE project_id = ?1 AND name = ?2",
                params![project, line],
                |r| r.get(0),
            )
            .optional()?;
        if matches!(remote, Some(Some(_))) {
            return Err(RepoError::Invalid(format!(
                "line {line:?} mirrors another node and can't be changed here; fork it to a new \
                 line and work there"
            )));
        }
        Ok(())
    }

    pub fn is_remote_line(&self, project: super::ProjectId, line: &str) -> Result<bool> {
        Ok(self
            .conn
            .query_row(
                "SELECT remote_peer IS NOT NULL FROM lines WHERE project_id = ?1 AND name = ?2",
                params![project, line],
                |r| r.get::<_, bool>(0),
            )
            .optional()?
            .unwrap_or(false))
    }

    /// This node's own lines (what it advertises to peers); mirrors are never passed on.
    pub fn local_refs(&self, project: super::ProjectId) -> Result<Vec<(String, Option<Hash>)>> {
        let mut st = self.conn.prepare(
            "SELECT name, head_snapshot_id FROM lines
             WHERE project_id = ?1 AND remote_peer IS NULL ORDER BY name",
        )?;
        let rows = st.query_map([project], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (n, h) = row?;
            out.push((n, h.map(hash_col).transpose()?));
        }
        Ok(out)
    }

    pub fn has_snapshot(&self, id: &Hash) -> Result<bool> {
        Ok(self
            .conn
            .query_row(
                "SELECT 1 FROM snapshots WHERE id = ?1",
                params![id.to_hex()],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }

    /// Every version that belongs to this project: made here, or in the history of one of its
    /// lines (which covers what it inherited through a fork), with their file lists sorted.
    pub fn project_history(&self, project: super::ProjectId) -> Result<(HashSet<Hash>, Vec<Hash>)> {
        let mut st = self.conn.prepare(
            "WITH RECURSIVE reach(id) AS (
                 SELECT head_snapshot_id FROM lines
                     WHERE project_id = ?1 AND head_snapshot_id IS NOT NULL
                 UNION
                 SELECT id FROM snapshots WHERE project_id = ?1
                 UNION
                 SELECT p.parent_id FROM snapshot_parents p JOIN reach ON p.snapshot_id = reach.id
             )
             SELECT s.id, s.manifest_id FROM reach JOIN snapshots s ON s.id = reach.id",
        )?;
        let rows = st.query_map(params![project], |r| {
            Ok((super::hash_col(r.get(0)?)?, super::hash_col(r.get(1)?)?))
        })?;
        let mut snapshots = HashSet::new();
        let mut manifests = Vec::new();
        for row in rows {
            let (id, manifest) = row?;
            snapshots.insert(id);
            manifests.push(manifest);
        }
        manifests.sort();
        manifests.dedup();
        Ok((snapshots, manifests))
    }

    /// Snapshots reachable from this node's own line heads that are not already in the history
    /// of any snapshot in `have` (ids this node doesn't know are ignored).
    pub fn snapshots_since(&self, project: super::ProjectId, have: &[Hash]) -> Result<Vec<Hash>> {
        let mut known: HashSet<Hash> = HashSet::new();
        let mut stack: Vec<Hash> = have
            .iter()
            .filter(|h| self.has_snapshot(h).unwrap_or(false))
            .copied()
            .collect();
        while let Some(id) = stack.pop() {
            if known.insert(id) {
                stack.extend(self.snapshot(&id)?.snapshot.parents);
            }
        }
        let mut seen: HashSet<Hash> = HashSet::new();
        let mut out = Vec::new();
        let mut stack: Vec<Hash> = self
            .local_refs(project)?
            .into_iter()
            .filter_map(|(_, h)| h)
            .collect();
        while let Some(id) = stack.pop() {
            if known.contains(&id) || !seen.insert(id) {
                continue;
            }
            stack.extend(self.snapshot(&id)?.snapshot.parents);
            out.push(id);
        }
        out.sort();
        Ok(out)
    }

    /// Records snapshots whose objects are all already stored and verified.
    pub fn import_snapshots(
        &mut self,
        project: super::ProjectId,
        items: &[(Hash, Snapshot)],
    ) -> Result<()> {
        let tx = self.conn.transaction()?;
        for (id, s) in items {
            super::insert_snapshot(&tx, project, id, s)?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Creates or moves the mirror `name` (already including `@peer`) to `head`. A local line
    /// or another node's mirror with that name is never touched.
    pub fn set_mirror_line(
        &mut self,
        project: super::ProjectId,
        name: &str,
        remote_line: &str,
        peer_pubkey: &str,
        head: &Hash,
    ) -> Result<()> {
        let now = to_sql_int((self.clock)());
        let tx = self.conn.transaction()?;
        let existing: Option<Option<String>> = tx
            .query_row(
                "SELECT remote_peer FROM lines WHERE project_id = ?1 AND name = ?2",
                params![project, name],
                |r| r.get(0),
            )
            .optional()?;
        match existing {
            None => {
                tx.execute(
                    "INSERT INTO lines (project_id, name, head_snapshot_id, created_at, remote_peer, remote_name)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    params![project, name, head.to_hex(), now, peer_pubkey, remote_line],
                )?;
            }
            Some(Some(p)) if p == peer_pubkey => {
                tx.execute(
                    "UPDATE lines SET head_snapshot_id = ?1, remote_name = ?4
                     WHERE project_id = ?2 AND name = ?3",
                    params![head.to_hex(), project, name, remote_line],
                )?;
            }
            Some(_) => {
                return Err(RepoError::AlreadyExists(format!(
                    "line {name:?} is not a mirror of this peer; rename it, then pull again"
                )))
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// How each mirror in a project compares with the local line of the same name.
    pub fn mirror_status(&self, project: super::ProjectId) -> Result<Vec<MirrorStatus>> {
        let mut st = self.conn.prepare(
            "SELECT l.name, l.remote_name, l.remote_peer, l.head_snapshot_id,
                    (SELECT p.name FROM peers p WHERE p.pubkey = l.remote_peer)
             FROM lines l
             WHERE l.project_id = ?1 AND l.remote_peer IS NOT NULL AND l.head_snapshot_id IS NOT NULL
             ORDER BY l.name",
        )?;
        let rows = st
            .query_map([project], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, Option<String>>(4)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut out = Vec::new();
        for (mirror, remote_name, peer_pubkey, head, peer_name) in rows {
            let theirs = hash_col(head)?;
            let Some(remote_line) = remote_name else {
                continue; // unnamed (the peer was already gone when v8 ran): nothing to compare
            };
            let local_head = match self.is_remote_line(project, &remote_line) {
                Ok(false) => self.line_head(project, &remote_line).ok(),
                _ => None,
            };
            let (local, state) = match local_head {
                None => (None, LineSync::New),
                Some(None) => (Some(remote_line.clone()), LineSync::FastForward),
                Some(Some(mine)) if mine == theirs => (Some(remote_line.clone()), LineSync::InSync),
                Some(Some(mine)) => {
                    let state = if self.is_ancestor(&theirs, &mine)? {
                        LineSync::Ahead
                    } else if self.is_ancestor(&mine, &theirs)? {
                        LineSync::FastForward
                    } else {
                        LineSync::Diverged
                    };
                    (Some(remote_line.clone()), state)
                }
            };
            out.push(MirrorStatus {
                mirror,
                remote_line,
                peer_pubkey,
                peer_name,
                local,
                state,
            });
        }
        Ok(out)
    }

    /// The peer's line names (as the peer calls them) and the versions their mirrors point at.
    pub fn mirror_line_heads(
        &self,
        project: super::ProjectId,
        peer_pubkey: &str,
    ) -> Result<Vec<(String, Hash)>> {
        let mut st = self.conn.prepare(
            "SELECT remote_name, head_snapshot_id FROM lines
             WHERE project_id = ?1 AND remote_peer = ?2
               AND remote_name IS NOT NULL AND head_snapshot_id IS NOT NULL",
        )?;
        let rows = st.query_map(params![project, peer_pubkey], |r| {
            Ok((r.get::<_, String>(0)?, hash_col(r.get(1)?)?))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The projects here with a mirror line made from this peer: `(id, name, uid)`.
    pub fn projects_mirrored_from(
        &self,
        peer_pubkey: &str,
    ) -> Result<Vec<(super::ProjectId, String, String)>> {
        let mut st = self.conn.prepare(
            "SELECT DISTINCT p.id, p.name, p.uid FROM projects p JOIN lines l ON l.project_id = p.id
             WHERE l.remote_peer = ?1 ORDER BY p.name",
        )?;
        let rows = st.query_map(params![peer_pubkey], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Every project here that came from another node: `(id, name, uid, nodes it came from)`.
    /// A node that is no longer paired shows by its key.
    pub fn copies(&self) -> Result<Vec<Copy>> {
        let mut st = self.conn.prepare(
            "SELECT DISTINCT p.id, p.name, p.uid, COALESCE(n.name, l.remote_peer)
             FROM projects p JOIN lines l ON l.project_id = p.id
             LEFT JOIN peers n ON n.pubkey = l.remote_peer
             WHERE l.remote_peer IS NOT NULL ORDER BY p.name, 4",
        )?;
        let rows = st.query_map([], |r| {
            Ok((
                r.get::<_, super::ProjectId>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
            ))
        })?;
        let mut out: Vec<Copy> = Vec::new();
        for row in rows {
            let (id, name, uid, from) = row?;
            match out.last_mut() {
                Some(last) if last.0 == id => last.3.push(from),
                _ => out.push((id, name, uid, vec![from])),
            }
        }
        Ok(out)
    }

    /// Heads of the mirrors made from one peer.
    pub fn mirror_heads(&self, project: super::ProjectId, peer_pubkey: &str) -> Result<Vec<Hash>> {
        let mut st = self.conn.prepare(
            "SELECT head_snapshot_id FROM lines
             WHERE project_id = ?1 AND remote_peer = ?2 AND head_snapshot_id IS NOT NULL",
        )?;
        let rows = st.query_map(params![project, peer_pubkey], |r| hash_col(r.get(0)?))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
}
