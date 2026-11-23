#![allow(dead_code)] // the pull and the project page use these in the next stages
//! What a pull saw another node remove. Nothing here deletes anything: the copy, the mirror line
//! and every old version stay on this node. A project admin sees the event until they dismiss it.

use super::{ProjectId, Repo, RepoError};
use rusqlite::{params, OptionalExtension};

type Result<T> = std::result::Result<T, RepoError>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RemovalKind {
    /// The other node deleted a line this node mirrors.
    LineDeleted,
    /// The other node rewrote a line's history (`purge`); the old versions stay here.
    HistoryRewritten,
    /// The other node no longer shares the project, or deleted it.
    Unshared,
}

impl RemovalKind {
    pub fn as_str(self) -> &'static str {
        match self {
            RemovalKind::LineDeleted => "line_deleted",
            RemovalKind::HistoryRewritten => "history_rewritten",
            RemovalKind::Unshared => "unshared",
        }
    }

    fn parse(s: &str) -> Self {
        match s {
            "line_deleted" => RemovalKind::LineDeleted,
            "history_rewritten" => RemovalKind::HistoryRewritten,
            _ => RemovalKind::Unshared,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Removal {
    pub id: i64,
    pub peer_key: String,
    pub project_id: ProjectId,
    pub kind: RemovalKind,
    pub line: Option<String>,
    pub old_head: Option<String>,
    pub new_head: Option<String>,
    pub seen_at: u64,
    pub dismissed_at: Option<u64>,
}

impl Repo {
    /// Notes that `peer_key` removed something. The same event is recorded once, however many
    /// pulls see it. Returns whether it was new.
    pub fn record_removal(
        &mut self,
        peer_key: &str,
        project: ProjectId,
        kind: RemovalKind,
        line: Option<&str>,
        old_head: Option<&str>,
        new_head: Option<&str>,
    ) -> Result<bool> {
        let now = self.now() as i64;
        let n = self.conn.execute(
            "INSERT OR IGNORE INTO peer_removals (peer_key, project_id, kind, line, old_head, new_head, seen_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![peer_key, project, kind.as_str(), line, old_head, new_head, now],
        )?;
        Ok(n == 1)
    }

    /// The removals seen for a project, newest first; dismissed ones only when asked for.
    pub fn removals(&self, project: ProjectId, include_dismissed: bool) -> Result<Vec<Removal>> {
        let mut st = self.conn.prepare(
            "SELECT id, peer_key, project_id, kind, line, old_head, new_head, seen_at, dismissed_at
             FROM peer_removals WHERE project_id = ?1 AND (?2 OR dismissed_at IS NULL)
             ORDER BY seen_at DESC, id DESC",
        )?;
        let rows = st.query_map(params![project, include_dismissed], |r| {
            Ok(Removal {
                id: r.get(0)?,
                peer_key: r.get(1)?,
                project_id: r.get(2)?,
                kind: RemovalKind::parse(&r.get::<_, String>(3)?),
                line: r.get(4)?,
                old_head: r.get(5)?,
                new_head: r.get(6)?,
                seen_at: r.get::<_, i64>(7)? as u64,
                dismissed_at: r.get::<_, Option<i64>>(8)?.map(|t| t as u64),
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The project a removal belongs to, so a caller can check access before dismissing it.
    pub fn removal_project(&self, id: i64) -> Result<Option<ProjectId>> {
        Ok(self
            .conn
            .query_row(
                "SELECT project_id FROM peer_removals WHERE id = ?1",
                [id],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// Hides a removal from the project page. The record stays.
    pub fn dismiss_removal(&mut self, id: i64) -> Result<()> {
        let now = self.now() as i64;
        let n = self.conn.execute(
            "UPDATE peer_removals SET dismissed_at = COALESCE(dismissed_at, ?2) WHERE id = ?1",
            params![id, now],
        )?;
        if n == 0 {
            return Err(RepoError::NotFound(format!("removal {id}")));
        }
        Ok(())
    }
}
