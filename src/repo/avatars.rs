//! Profile pictures: one optional square PNG per user, shown next to their name.

use super::{Repo, Result};
use crate::db::{from_sql_int, to_sql_int};
use rusqlite::{params, OptionalExtension};

impl Repo {
    /// Sets (or replaces) a user's picture. `png` is already-processed PNG bytes.
    pub fn set_avatar(&mut self, user: i64, png: &[u8]) -> Result<u64> {
        let now = self.now();
        self.conn.execute(
            "INSERT INTO user_avatars (user_id, png, updated_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(user_id) DO UPDATE SET png = ?2, updated_at = ?3",
            params![user, png, to_sql_int(now)],
        )?;
        Ok(now)
    }

    /// Removes a user's picture. Returns whether there was one.
    pub fn clear_avatar(&mut self, user: i64) -> Result<bool> {
        let n = self
            .conn
            .execute("DELETE FROM user_avatars WHERE user_id = ?1", [user])?;
        Ok(n > 0)
    }

    /// `(png bytes, updated_at)`.
    pub fn avatar(&self, user: i64) -> Result<Option<(Vec<u8>, u64)>> {
        Ok(self
            .conn
            .query_row(
                "SELECT png, updated_at FROM user_avatars WHERE user_id = ?1",
                [user],
                |r| Ok((r.get(0)?, from_sql_int(r.get(1)?))),
            )
            .optional()?)
    }
}
