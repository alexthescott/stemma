//! Mirrors of other nodes' work: projects matched by `uid`, lines named `main@bob` that only a
//! pull moves, and the queries a peer's pull needs answered. Nothing here touches local lines.

use super::{hash_col, Repo, RepoError, Result};
use crate::model::{Hash, Snapshot};
use rusqlite::{params, OptionalExtension};
use std::collections::HashSet;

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
        peer_pubkey: &str,
        head: &Hash,
    ) -> Result<()> {
        let now = (self.clock)() as i64;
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
                    "INSERT INTO lines (project_id, name, head_snapshot_id, created_at, remote_peer)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![project, name, head.to_hex(), now, peer_pubkey],
                )?;
            }
            Some(Some(p)) if p == peer_pubkey => {
                tx.execute(
                    "UPDATE lines SET head_snapshot_id = ?1 WHERE project_id = ?2 AND name = ?3",
                    params![head.to_hex(), project, name],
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
