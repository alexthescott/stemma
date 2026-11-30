//! Project cover plates: one optional dithered picture per project, shown on its card.

use super::{ProjectId, Repo, Result};
use crate::db::{from_sql_int, to_sql_int};
use rusqlite::{params, OptionalExtension};

impl Repo {
    /// Sets (or replaces) the cover. `plate` is already-dithered PNG bytes.
    pub fn set_cover(&mut self, project: ProjectId, plate: &[u8]) -> Result<u64> {
        let now = self.now();
        self.conn.execute(
            "INSERT INTO project_covers (project_id, plate, updated_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(project_id) DO UPDATE SET plate = ?2, updated_at = ?3",
            params![project, plate, to_sql_int(now)],
        )?;
        Ok(now)
    }

    /// Removes the cover; the card falls back to its built-in plate. Returns whether there was one.
    pub fn clear_cover(&mut self, project: ProjectId) -> Result<bool> {
        let n = self.conn.execute(
            "DELETE FROM project_covers WHERE project_id = ?1",
            [project],
        )?;
        Ok(n > 0)
    }

    /// `(plate bytes, updated_at)`.
    pub fn cover(&self, project: ProjectId) -> Result<Option<(Vec<u8>, u64)>> {
        Ok(self
            .conn
            .query_row(
                "SELECT plate, updated_at FROM project_covers WHERE project_id = ?1",
                [project],
                |r| Ok((r.get(0)?, from_sql_int(r.get(1)?))),
            )
            .optional()?)
    }

    /// When the cover was last set, for cache-busting the card image without loading it.
    pub fn cover_version(&self, project: ProjectId) -> Result<Option<u64>> {
        Ok(self
            .conn
            .query_row(
                "SELECT updated_at FROM project_covers WHERE project_id = ?1",
                [project],
                |r| r.get::<_, i64>(0),
            )
            .optional()?
            .map(from_sql_int))
    }
}
