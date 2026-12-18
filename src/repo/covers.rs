use super::{ProjectId, Repo, Result};
use crate::db::{from_sql_int, to_sql_int};
use rusqlite::{params, OptionalExtension};

/// The seed of a project's generated picture: from its `uid`, which every node shares and a rename
/// doesn't change, mixed with how many times it was re-rolled here.
fn plate_seed(uid: &str, roll: i64) -> u32 {
    let base = u32::from_str_radix(uid.get(..8).unwrap_or("0"), 16).unwrap_or(0);
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let roll = roll as u32;
    base ^ roll.wrapping_mul(0x9E37_79B9)
}

impl Repo {
    pub fn plate(&self, project: ProjectId) -> Result<u32> {
        let (uid, roll): (String, i64) = self.conn.query_row(
            "SELECT uid, plate_roll FROM projects WHERE id = ?1",
            [project],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        Ok(plate_seed(&uid, roll))
    }

    /// A different generated picture; the new seed.
    pub fn reroll_plate(&mut self, project: ProjectId) -> Result<u32> {
        self.conn.execute(
            "UPDATE projects SET plate_roll = plate_roll + 1 WHERE id = ?1",
            [project],
        )?;
        self.plate(project)
    }

    /// `plate` is already-dithered PNG bytes.
    pub fn set_cover(&mut self, project: ProjectId, plate: &[u8]) -> Result<u64> {
        let now = self.now();
        self.conn.execute(
            "INSERT INTO project_covers (project_id, plate, updated_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(project_id) DO UPDATE SET plate = ?2, updated_at = ?3",
            params![project, plate, to_sql_int(now)],
        )?;
        Ok(now)
    }

    /// Returns whether there was one.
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

#[cfg(test)]
mod tests {
    use super::super::{DataDir, Repo};
    use tempfile::TempDir;

    fn node() -> (TempDir, Repo) {
        let dir = TempDir::new().unwrap();
        let dd = DataDir::init(&dir.path().join("store")).unwrap();
        let repo = Repo::open(&dd).unwrap();
        (dir, repo)
    }

    #[test]
    fn a_plate_stays_until_it_is_rerolled() {
        let (_d, mut r) = node();
        let p = r.create_project("song").unwrap();
        let q = r.create_project("other").unwrap();
        let first = r.plate(p).unwrap();
        assert_ne!(first, r.plate(q).unwrap());
        assert_eq!(
            r.plate(p).unwrap(),
            first,
            "the same every time it is asked"
        );
        let next = r.reroll_plate(p).unwrap();
        assert_ne!(next, first);
        assert_eq!(r.plate(p).unwrap(), next);
        assert_ne!(r.reroll_plate(p).unwrap(), next);
    }
}
