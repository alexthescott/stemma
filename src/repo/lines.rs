//! Line standing (merged? ahead by how much?) and deleting lines. A deleted line's row moves to
//! `deleted_lines`; no snapshot or object is touched (docs/sync-model.md).

use super::{Access, Repo, RepoError, Result, MAIN_LINE};
use crate::db::to_sql_int;
use crate::model::Hash;
use rusqlite::{params, OptionalExtension};
use std::collections::{HashMap, HashSet};

pub const LINE_RETENTION_SECS: u64 = 14 * 24 * 60 * 60;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LineStanding {
    pub name: String,
    pub head: Option<Hash>,
    /// Another line whose history includes this line's head. `main` is preferred.
    pub merged_into: Option<String>,
    /// Versions on this line that no other line has.
    pub only_here: usize,
    /// A line mirrored from another node; managed by sync, not deletable here.
    pub mirror: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeletedLine {
    pub name: String,
    pub head: Option<Hash>,
    pub deleted_at: u64,
    pub deleted_by: String,
    pub seconds_left: u64,
    /// Versions only this line held, among the live lines.
    pub only_here: usize,
    pub merged_into: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineRemoval {
    /// Deleting a live line; it stays restorable for `LINE_RETENTION_SECS`.
    Delete,
    /// Restoring, or permanently removing, a line that is already deleted.
    RestoreOrPurge,
}

impl Repo {
    fn ancestors_of(&self, head: &Hash) -> Result<HashSet<Hash>> {
        let map = self.edges_from(&[*head])?;
        Ok(Self::ancestors_in(&map, *head))
    }

    /// How many versions are in `old`'s history but not in `new`'s (what a rewrite left behind).
    pub fn versions_only_in(&self, old: &Hash, new: &Hash) -> Result<usize> {
        let keep = self.ancestors_of(new)?;
        Ok(self
            .ancestors_of(old)?
            .iter()
            .filter(|h| !keep.contains(h))
            .count())
    }

    /// Each head's full history, from one walk of the graph shared by all of them.
    fn ancestry(&self, heads: &[Hash]) -> Result<HashMap<Hash, HashSet<Hash>>> {
        let map = self.edges_from(heads)?;
        Ok(heads
            .iter()
            .map(|h| (*h, Self::ancestors_in(&map, *h)))
            .collect())
    }

    pub fn line_standings(&self, project: super::ProjectId) -> Result<Vec<LineStanding>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT name, head_snapshot_id, remote_peer IS NOT NULL FROM lines
             WHERE project_id = ?1 ORDER BY name",
        )?;
        let rows: Vec<(String, Option<String>, bool)> = stmt
            .query_map([project], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let mut parsed = Vec::with_capacity(rows.len());
        for (name, head, mirror) in rows {
            parsed.push((name, head.map(super::hash_col).transpose()?, mirror));
        }
        let heads: Vec<Hash> = parsed.iter().filter_map(|(_, h, _)| *h).collect();
        let ancestry = self.ancestry(&heads)?;
        let lines: Vec<(String, Option<Hash>, bool, HashSet<Hash>)> = parsed
            .into_iter()
            .map(|(name, head, mirror)| {
                let anc = head
                    .and_then(|h| ancestry.get(&h).cloned())
                    .unwrap_or_default();
                (name, head, mirror, anc)
            })
            .collect();
        let mut out = Vec::new();
        for (i, (name, head, mirror, anc)) in lines.iter().enumerate() {
            let others = || lines.iter().enumerate().filter(|(j, _)| *j != i);
            // `main` is never deletable, so "merged into" would only be noise on it.
            let merged_into = match head {
                Some(h) if name != MAIN_LINE => {
                    let mut hits: Vec<&str> = others()
                        .filter(|(_, (_, _, m, a))| !m && a.contains(h))
                        .map(|(_, (n, ..))| n.as_str())
                        .collect();
                    hits.sort_by_key(|n| (*n != MAIN_LINE, n.to_string()));
                    hits.first().map(std::string::ToString::to_string)
                }
                _ => None,
            };
            let theirs: HashSet<&Hash> = others().flat_map(|(_, (_, _, _, a))| a.iter()).collect();
            out.push(LineStanding {
                name: name.clone(),
                head: *head,
                merged_into,
                only_here: anc.iter().filter(|s| !theirs.contains(s)).count(),
                mirror: *mirror,
            });
        }
        Ok(out)
    }

    /// Owners: any line but `main`. Editors: the line named after them, once merged elsewhere
    /// (restoring or purging an already-deleted line of theirs needs no merge).
    pub fn require_line_removal(
        &self,
        project: super::ProjectId,
        who: super::Who,
        user_name: &str,
        line: &str,
        what: LineRemoval,
    ) -> Result<()> {
        if line == MAIN_LINE {
            return Err(RepoError::Invalid("main cannot be deleted".into()));
        }
        let access = self.access(project, who)?;
        if access < Access::Editor {
            return Err(RepoError::Forbidden(
                "you cannot change this project's lines".into(),
            ));
        }
        if access >= Access::Owner {
            return Ok(());
        }
        if line != user_name {
            return Err(RepoError::Forbidden(format!(
                "you can remove your own line ({user_name:?}); ask an owner to remove {line:?}"
            )));
        }
        if what == LineRemoval::RestoreOrPurge {
            return Ok(());
        }
        let merged = self
            .line_standings(project)?
            .into_iter()
            .find(|l| l.name == line)
            .is_some_and(|l| l.merged_into.is_some());
        if merged {
            Ok(())
        } else {
            Err(RepoError::Forbidden(format!(
                "{line:?} is not merged into another line yet; merge it first or ask an owner"
            )))
        }
    }

    /// Keeps it restorable. Never touches snapshots or objects.
    pub fn delete_line(&mut self, project: super::ProjectId, name: &str, by: &str) -> Result<()> {
        if name == MAIN_LINE {
            return Err(RepoError::Invalid("main cannot be deleted".into()));
        }
        let now = to_sql_int((self.clock)());
        let tx = self.conn.transaction()?;
        let row: Option<(Option<String>, i64, Option<String>, bool)> = tx
            .query_row(
                "SELECT head_snapshot_id, created_at, forked_from_snapshot, remote_peer IS NOT NULL
                 FROM lines WHERE project_id = ?1 AND name = ?2",
                params![project, name],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        let Some((head, created, forked, mirror)) = row else {
            return Err(RepoError::NotFound(format!("line {name:?}")));
        };
        if mirror {
            return Err(RepoError::Invalid(format!(
                "{name:?} mirrors another node's line; remove the mirror from the sync page"
            )));
        }
        tx.execute(
            "INSERT OR REPLACE INTO deleted_lines
               (project_id, name, head_snapshot_id, created_at, forked_from_snapshot, deleted_at, deleted_by)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![project, name, head, created, forked, now, by],
        )?;
        tx.execute(
            "DELETE FROM lines WHERE project_id = ?1 AND name = ?2",
            params![project, name],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Moves `line` back to `to`, an earlier version of its own history. The version it leaves goes
    /// on a new line, `undo-<line>-<short id>`, whose name is returned.
    pub fn rewind_line(
        &mut self,
        project: super::ProjectId,
        line: &str,
        to: &Hash,
    ) -> Result<String> {
        let head = self
            .line_head(project, line)?
            .ok_or_else(|| RepoError::Invalid(format!("{line:?} has no versions yet")))?;
        if self.is_remote_line(project, line)? {
            return Err(RepoError::Invalid(format!(
                "{line:?} mirrors another node's line"
            )));
        }
        if &head == to || !self.is_ancestor(to, &head)? {
            return Err(RepoError::Invalid(format!(
                "{} is not an earlier version of {line:?}",
                to.to_hex()
            )));
        }
        let saved = format!("undo-{line}-{}", &head.to_hex()[..8]);
        let now = to_sql_int((self.clock)());
        let tx = self.conn.transaction()?;
        let taken = tx
            .query_row(
                "SELECT 1 FROM lines WHERE project_id = ?1 AND name = ?2",
                params![project, saved],
                |_| Ok(()),
            )
            .optional()?
            .is_some();
        if !taken {
            tx.execute(
                "INSERT INTO lines (project_id, name, head_snapshot_id, created_at, forked_from_snapshot)
                 VALUES (?1, ?2, ?3, ?4, ?3)",
                params![project, saved, head.to_hex(), now],
            )?;
        }
        let moved = tx.execute(
            "UPDATE lines SET head_snapshot_id = ?1 WHERE project_id = ?2 AND name = ?3 AND head_snapshot_id = ?4",
            params![to.to_hex(), project, line, head.to_hex()],
        )?;
        if moved != 1 {
            return Err(RepoError::Invalid(format!(
                "{line:?} changed meanwhile; try again"
            )));
        }
        tx.commit()?;
        Ok(saved)
    }

    /// Drops deleted lines older than the retention period. Returns how many.
    pub fn purge_expired_lines(&mut self) -> Result<usize> {
        let cutoff = to_sql_int((self.clock)().saturating_sub(LINE_RETENTION_SECS));
        Ok(self
            .conn
            .execute("DELETE FROM deleted_lines WHERE deleted_at <= ?1", [cutoff])?)
    }

    /// Still restorable, newest first.
    pub fn deleted_lines(&self, project: super::ProjectId) -> Result<Vec<DeletedLine>> {
        let now = (self.clock)();
        let mut stmt = self.conn.prepare(
            "SELECT name, head_snapshot_id, deleted_at, deleted_by FROM deleted_lines
             WHERE project_id = ?1 ORDER BY deleted_at DESC, name",
        )?;
        let rows: Vec<(String, Option<String>, i64, String)> = stmt
            .query_map([project], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
            })?
            .collect::<rusqlite::Result<_>>()?;
        let mut restorable = Vec::with_capacity(rows.len());
        for (name, head, at, by) in rows {
            let at = u64::try_from(at).unwrap_or(0);
            let seconds_left = (at + LINE_RETENTION_SECS).saturating_sub(now);
            if seconds_left > 0 {
                let head = head.map(super::hash_col).transpose()?;
                restorable.push((name, head, at, by, seconds_left));
            }
        }
        if restorable.is_empty() {
            return Ok(Vec::new());
        }
        let live = self.line_standings(project)?;
        let heads: Vec<Hash> = live
            .iter()
            .filter_map(|l| l.head)
            .chain(restorable.iter().filter_map(|r| r.1))
            .collect();
        let ancestry = self.ancestry(&heads)?;
        let theirs: HashSet<Hash> = live
            .iter()
            .filter_map(|l| l.head.and_then(|h| ancestry.get(&h)))
            .flatten()
            .copied()
            .collect();
        let mut out = Vec::new();
        for (name, head, at, by, seconds_left) in restorable {
            let (only_here, merged_into) = match &head {
                Some(h) => {
                    let only = ancestry[h].iter().filter(|s| !theirs.contains(s)).count();
                    let mut into: Vec<&str> = live
                        .iter()
                        .filter(|l| {
                            !l.mirror
                                && l.head
                                    .and_then(|lh| ancestry.get(&lh))
                                    .is_some_and(|a| a.contains(h))
                        })
                        .map(|l| l.name.as_str())
                        .collect();
                    into.sort_by_key(|n| (*n != MAIN_LINE, n.to_string()));
                    (only, into.first().map(std::string::ToString::to_string))
                }
                None => (0, None),
            };
            out.push(DeletedLine {
                name,
                head,
                deleted_at: at,
                deleted_by: by,
                seconds_left,
                only_here,
                merged_into,
            });
        }
        Ok(out)
    }

    /// Brings a deleted line back, under `as_name` if given. Fails if the name is taken.
    pub fn restore_line(
        &mut self,
        project: super::ProjectId,
        name: &str,
        as_name: Option<&str>,
    ) -> Result<String> {
        let target = as_name.unwrap_or(name);
        super::validate_name("line", target)?;
        let now = (self.clock)();
        let tx = self.conn.transaction()?;
        let row: Option<(Option<String>, i64, Option<String>, i64)> = tx
            .query_row(
                "SELECT head_snapshot_id, created_at, forked_from_snapshot, deleted_at
                 FROM deleted_lines WHERE project_id = ?1 AND name = ?2",
                params![project, name],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        let Some((head, created, forked, deleted_at)) = row else {
            return Err(RepoError::NotFound(format!("deleted line {name:?}")));
        };
        if u64::try_from(deleted_at).unwrap_or(0) + LINE_RETENTION_SECS <= now {
            return Err(RepoError::NotFound(format!(
                "deleted line {name:?} (kept for 14 days, now expired)"
            )));
        }
        let taken = tx
            .query_row(
                "SELECT 1 FROM lines WHERE project_id = ?1 AND name = ?2",
                params![project, target],
                |_| Ok(()),
            )
            .optional()?
            .is_some();
        if taken {
            return Err(RepoError::AlreadyExists(format!(
                "line {target:?}; restore under another name"
            )));
        }
        tx.execute(
            "INSERT INTO lines (project_id, name, head_snapshot_id, created_at, forked_from_snapshot)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![project, target, head, created, forked],
        )?;
        tx.execute(
            "DELETE FROM deleted_lines WHERE project_id = ?1 AND name = ?2",
            params![project, name],
        )?;
        tx.commit()?;
        Ok(target.to_owned())
    }

    /// No snapshot or object is touched.
    pub fn purge_deleted_line(&mut self, project: super::ProjectId, name: &str) -> Result<()> {
        let n = self.conn.execute(
            "DELETE FROM deleted_lines WHERE project_id = ?1 AND name = ?2",
            params![project, name],
        )?;
        if n == 0 {
            return Err(RepoError::NotFound(format!("deleted line {name:?}")));
        }
        Ok(())
    }
}
