//! What a pull saw another node remove. Nothing here deletes anything: the copy, the mirror line
//! and every old version stay on this node.

use super::{ProjectId, Repo, RepoError};
use crate::db::{from_sql_int, to_sql_int, QueryAll};
use crate::identity::PubKey;
use rusqlite::{params, OptionalExtension};

type Result<T> = std::result::Result<T, RepoError>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RemovalKind {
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RemovalEvent<'a> {
    LineDeleted {
        line: &'a str,
        old_head: &'a str,
    },
    HistoryRewritten {
        line: &'a str,
        old_head: &'a str,
        new_head: &'a str,
    },
    Unshared,
}

impl<'a> RemovalEvent<'a> {
    fn kind(self) -> RemovalKind {
        match self {
            RemovalEvent::LineDeleted { .. } => RemovalKind::LineDeleted,
            RemovalEvent::HistoryRewritten { .. } => RemovalKind::HistoryRewritten,
            RemovalEvent::Unshared => RemovalKind::Unshared,
        }
    }

    /// `(line, old_head, new_head)` as they are stored.
    fn columns(self) -> (Option<&'a str>, Option<&'a str>, Option<&'a str>) {
        match self {
            RemovalEvent::LineDeleted { line, old_head } => (Some(line), Some(old_head), None),
            RemovalEvent::HistoryRewritten {
                line,
                old_head,
                new_head,
            } => (Some(line), Some(old_head), Some(new_head)),
            RemovalEvent::Unshared => (None, None, None),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Removal {
    pub id: i64,
    pub peer_key: PubKey,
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
        peer_key: &PubKey,
        project: ProjectId,
        event: RemovalEvent,
    ) -> Result<bool> {
        let now = to_sql_int(self.now());
        let kind = event.kind();
        let (line, old_head, new_head) = event.columns();
        let n = self.conn.execute(
            "INSERT OR IGNORE INTO peer_removals (peer_key, project_id, kind, line, old_head, new_head, seen_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![peer_key, project, kind.as_str(), line, old_head, new_head, now],
        )?;
        Ok(n == 1)
    }

    /// Newest first, leaving out dismissed ones.
    pub fn removals(&self, project: ProjectId) -> Result<Vec<Removal>> {
        self.query_removals(project, false)
    }

    /// Newest first, dismissed ones too.
    #[cfg(test)]
    pub fn removals_with_dismissed(&self, project: ProjectId) -> Result<Vec<Removal>> {
        self.query_removals(project, true)
    }

    fn query_removals(&self, project: ProjectId, include_dismissed: bool) -> Result<Vec<Removal>> {
        Ok(self.conn.query_all(
            "SELECT id, peer_key, project_id, kind, line, old_head, new_head, seen_at, dismissed_at
             FROM peer_removals WHERE project_id = ?1 AND (?2 OR dismissed_at IS NULL)
             ORDER BY seen_at DESC, id DESC",
            params![project, include_dismissed],
            |r| {
                Ok(Removal {
                    id: r.get(0)?,
                    peer_key: r.get(1)?,
                    project_id: r.get(2)?,
                    kind: RemovalKind::parse(&r.get::<_, String>(3)?),
                    line: r.get(4)?,
                    old_head: r.get(5)?,
                    new_head: r.get(6)?,
                    seen_at: from_sql_int(r.get(7)?),
                    dismissed_at: r.get::<_, Option<i64>>(8)?.map(from_sql_int),
                })
            },
        )?)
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
        let now = to_sql_int(self.now());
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
