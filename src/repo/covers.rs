//! A project's picture: its plate roll and its cover, one versioned record. How it moves between
//! nodes: docs/sync.md, "Project pictures".

use super::{ProjectId, Repo, RepoError, Result};
use crate::db::{from_sql_int, to_sql_int};
use rusqlite::{params, OptionalExtension, Transaction, TransactionBehavior};
use serde::{Deserialize, Serialize};

/// The most an uploaded photo may be, before it is dithered into a cover.
pub const MAX_COVER_BYTES: usize = 25 * 1024 * 1024;

/// The most a cover pulled from a peer may be: docs/sync.md, "Project pictures".
pub const MAX_PICTURE_COVER_BYTES: usize = 1024 * 1024;

/// The highest picture version; local changes stop counting here (docs/sync.md, "Project
/// pictures").
pub const MAX_PICTURE_VERSION: u64 = 1 << 40;

/// How far ahead of this node's clock a received change time may be.
const MAX_PICTURE_FUTURE_SECS: u64 = 86_400;

/// The largest width or height a pulled cover's PNG header may give.
const MAX_PICTURE_SIDE: u32 = 4096;

const PNG_SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";

/// Whether `png` starts with the PNG signature and an `IHDR` chunk of a sane size.
fn png_header_ok(png: &[u8]) -> bool {
    let Some(rest) = png.strip_prefix(PNG_SIGNATURE) else {
        return false;
    };
    let Some(ihdr) = rest.get(..16) else {
        return false;
    };
    let side = |b: &[u8]| u32::from_be_bytes([b[0], b[1], b[2], b[3]]);
    ihdr[..4] == 13u32.to_be_bytes()
        && &ihdr[4..8] == b"IHDR"
        && (1..=MAX_PICTURE_SIDE).contains(&side(&ihdr[8..12]))
        && (1..=MAX_PICTURE_SIDE).contains(&side(&ihdr[12..16]))
}

/// A project's whole picture as one node holds it. On the wire the cover is
/// `{ "hash": <blake3 hex>, "png": <base64> }`, and a cover whose bytes don't match its hash is
/// refused while reading.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Picture {
    pub version: u64,
    pub changed_at: u64,
    pub plate_roll: u64,
    #[serde(with = "cover_wire")]
    pub cover: Option<Vec<u8>>,
}

/// What [`Repo::picture_adopt`] did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PictureMerge {
    /// Both already show the same picture.
    #[default]
    Same,
    /// Ours is ahead; nothing changed.
    Kept,
    /// The peer's picture replaced ours.
    Replaced,
}

impl Picture {
    /// The order that decides which record wins: docs/sync.md, "Project pictures". `None` sorts
    /// below any cover.
    fn rank(&self) -> (u64, u64, u64, Option<&[u8]>) {
        (
            self.version,
            self.changed_at,
            self.plate_roll,
            self.cover.as_deref(),
        )
    }

    fn same_content(&self, other: &Self) -> bool {
        self.plate_roll == other.plate_roll && self.cover == other.cover
    }

    fn validate(&self) -> Result<()> {
        let max = u64::try_from(i64::MAX).unwrap_or(u64::MAX);
        if self.version == 0
            || self.version > MAX_PICTURE_VERSION
            || self.changed_at > max
            || self.plate_roll > max
        {
            return Err(RepoError::Invalid(
                "a picture record is out of range".into(),
            ));
        }
        if let Some(png) = &self.cover {
            if png.len() > MAX_PICTURE_COVER_BYTES {
                return Err(RepoError::Invalid("a cover is too large".into()));
            }
            if !png_header_ok(png) {
                return Err(RepoError::Invalid("a cover is not a PNG".into()));
            }
        }
        Ok(())
    }
}

mod cover_wire {
    use crate::model::Hash;
    use base64::Engine;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    #[derive(Serialize, Deserialize)]
    struct Wire {
        hash: String,
        png: String,
    }

    fn engine() -> base64::engine::GeneralPurpose {
        base64::engine::general_purpose::STANDARD
    }

    #[expect(
        clippy::ref_option,
        reason = "serde's `with` passes the field by reference"
    )]
    pub fn serialize<S: Serializer>(cover: &Option<Vec<u8>>, s: S) -> Result<S::Ok, S::Error> {
        cover
            .as_ref()
            .map(|png| Wire {
                hash: Hash::of(png).to_hex(),
                png: engine().encode(png),
            })
            .serialize(s)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Vec<u8>>, D::Error> {
        let Some(wire) = Option::<Wire>::deserialize(d)? else {
            return Ok(None);
        };
        let png = engine()
            .decode(wire.png)
            .map_err(|_| serde::de::Error::custom("a cover is not valid base64"))?;
        if Hash::of(&png).to_hex() != wire.hash {
            return Err(serde::de::Error::custom("a cover does not match its hash"));
        }
        Ok(Some(png))
    }
}

/// Inside the transaction of the change it records.
fn bump_picture(tx: &Transaction, project: ProjectId, now: u64) -> Result<()> {
    tx.execute(
        "UPDATE projects SET picture_version = MIN(picture_version + 1, ?3),
         picture_changed_at = ?2 WHERE id = ?1",
        params![project, to_sql_int(now), to_sql_int(MAX_PICTURE_VERSION)],
    )?;
    Ok(())
}

fn read_picture(conn: &rusqlite::Connection, project: ProjectId) -> Result<Picture> {
    Ok(conn.query_row(
        "SELECT p.picture_version, p.picture_changed_at, p.plate_roll, c.plate
         FROM projects p LEFT JOIN project_covers c ON c.project_id = p.id WHERE p.id = ?1",
        [project],
        |r| {
            Ok(Picture {
                version: from_sql_int(r.get(0)?),
                changed_at: from_sql_int(r.get(1)?),
                plate_roll: from_sql_int(r.get(2)?),
                cover: r.get(3)?,
            })
        },
    )?)
}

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
        let now = self.now();
        let tx = self.conn.transaction()?;
        tx.execute(
            "UPDATE projects SET plate_roll = plate_roll + 1 WHERE id = ?1",
            [project],
        )?;
        bump_picture(&tx, project, now)?;
        tx.commit()?;
        self.plate(project)
    }

    /// `plate` is already-dithered PNG bytes.
    pub fn set_cover(&mut self, project: ProjectId, plate: &[u8]) -> Result<u64> {
        let now = self.now();
        let tx = self.conn.transaction()?;
        tx.execute(
            "INSERT INTO project_covers (project_id, plate, updated_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(project_id) DO UPDATE SET plate = ?2, updated_at = ?3",
            params![project, plate, to_sql_int(now)],
        )?;
        bump_picture(&tx, project, now)?;
        tx.commit()?;
        Ok(now)
    }

    /// Returns whether there was one.
    pub fn clear_cover(&mut self, project: ProjectId) -> Result<bool> {
        let now = self.now();
        let tx = self.conn.transaction()?;
        let n = tx.execute(
            "DELETE FROM project_covers WHERE project_id = ?1",
            [project],
        )?;
        if n > 0 {
            bump_picture(&tx, project, now)?;
        }
        tx.commit()?;
        Ok(n > 0)
    }

    /// The whole record, read at one moment.
    pub fn picture_export(&self, project: ProjectId) -> Result<Picture> {
        read_picture(&self.conn, project)
    }

    /// Every check a received record must pass before it is compared with ours.
    fn picture_acceptable(&self, theirs: &Picture) -> Result<()> {
        theirs.validate()?;
        if theirs.changed_at > self.now().saturating_add(MAX_PICTURE_FUTURE_SECS) {
            return Err(RepoError::Invalid(
                "a picture was changed in the future".into(),
            ));
        }
        Ok(())
    }

    /// Whether [`Repo::picture_adopt`] would show a different picture. Reads only.
    pub fn picture_would_change(&self, project: ProjectId, theirs: &Picture) -> Result<bool> {
        if self.picture_acceptable(theirs).is_err() {
            return Ok(false);
        }
        let ours = read_picture(&self.conn, project)?;
        Ok(theirs.rank() > ours.rank() && !theirs.same_content(&ours))
    }

    /// Keeps whichever record is ahead, ours or `theirs` (docs/sync.md, "Project pictures"). A
    /// record that fails its checks changes nothing.
    pub fn picture_adopt(&mut self, project: ProjectId, theirs: &Picture) -> Result<PictureMerge> {
        self.picture_acceptable(theirs)?;
        let now = self.now();
        // Immediate: a writer between our read and write would otherwise fail it with BUSY.
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let ours = read_picture(&tx, project)?;
        if theirs.rank() <= ours.rank() {
            return Ok(if theirs.same_content(&ours) {
                PictureMerge::Same
            } else {
                PictureMerge::Kept
            });
        }
        tx.execute(
            "UPDATE projects SET plate_roll = ?2, picture_version = ?3, picture_changed_at = ?4
             WHERE id = ?1",
            params![
                project,
                to_sql_int(theirs.plate_roll),
                to_sql_int(theirs.version),
                to_sql_int(theirs.changed_at)
            ],
        )?;
        let merge = if theirs.same_content(&ours) {
            PictureMerge::Same
        } else {
            match &theirs.cover {
                None => {
                    tx.execute(
                        "DELETE FROM project_covers WHERE project_id = ?1",
                        [project],
                    )?;
                }
                Some(png) if ours.cover.as_ref() != Some(png) => {
                    // A new `updated_at` so the cover's cached copy is not reused.
                    let old: Option<i64> = tx
                        .query_row(
                            "SELECT updated_at FROM project_covers WHERE project_id = ?1",
                            [project],
                            |r| r.get(0),
                        )
                        .optional()?;
                    let at = old.map_or(now, |o| now.max(from_sql_int(o) + 1));
                    tx.execute(
                        "INSERT INTO project_covers (project_id, plate, updated_at) VALUES (?1, ?2, ?3)
                         ON CONFLICT(project_id) DO UPDATE SET plate = ?2, updated_at = ?3",
                        params![project, png, to_sql_int(at)],
                    )?;
                }
                Some(_) => {}
            }
            PictureMerge::Replaced
        };
        tx.commit()?;
        Ok(merge)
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

/// PNG signature and a `width` x `height` header, then `tag`: enough for a picture's checks.
#[cfg(test)]
pub(crate) fn test_png_sized(width: u32, height: u32, tag: &[u8]) -> Vec<u8> {
    let mut out = PNG_SIGNATURE.to_vec();
    out.extend_from_slice(&13u32.to_be_bytes());
    out.extend_from_slice(b"IHDR");
    out.extend_from_slice(&width.to_be_bytes());
    out.extend_from_slice(&height.to_be_bytes());
    out.extend_from_slice(&[1, 0, 0, 0, 0, 0, 0, 0, 0]);
    out.extend_from_slice(tag);
    out
}

#[cfg(test)]
pub(crate) fn test_png(tag: &[u8]) -> Vec<u8> {
    test_png_sized(640, 480, tag)
}

#[cfg(test)]
mod tests {
    use super::super::{DataDir, ProjectId, Repo};
    use super::{
        test_png as png, test_png_sized, Picture, PictureMerge, MAX_PICTURE_COVER_BYTES,
        MAX_PICTURE_VERSION,
    };
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Arc;
    use tempfile::TempDir;

    /// A node whose clock the test sets.
    fn timed_node() -> (TempDir, Repo, Arc<AtomicU64>, ProjectId) {
        let clock = Arc::new(AtomicU64::new(1000));
        let dir = TempDir::new().unwrap();
        let dd = DataDir::init(&dir.path().join("store")).unwrap();
        let c = clock.clone();
        let mut repo = Repo::open(&dd)
            .unwrap()
            .with_clock(move || c.load(Ordering::SeqCst));
        let p = repo.create_project("song").unwrap();
        (dir, repo, clock, p)
    }

    #[test]
    fn every_change_to_a_picture_moves_its_version() {
        let (_d, mut r, clock, p) = timed_node();
        let v = |r: &Repo| r.picture_export(p).unwrap();
        assert_eq!((v(&r).version, v(&r).changed_at), (1, 0));
        clock.store(2000, Ordering::SeqCst);
        r.reroll_plate(p).unwrap();
        assert_eq!((v(&r).version, v(&r).changed_at), (2, 2000));
        clock.store(3000, Ordering::SeqCst);
        r.set_cover(p, &png(b"a")).unwrap();
        assert_eq!((v(&r).version, v(&r).changed_at), (3, 3000));
        clock.store(4000, Ordering::SeqCst);
        assert!(r.clear_cover(p).unwrap());
        assert_eq!((v(&r).version, v(&r).changed_at), (4, 4000));
        clock.store(5000, Ordering::SeqCst);
        assert!(!r.clear_cover(p).unwrap());
        assert_eq!(
            (v(&r).version, v(&r).changed_at),
            (4, 4000),
            "clearing a cover that isn't there is no change"
        );
    }

    #[test]
    fn a_picture_that_is_ahead_replaces_roll_and_cover_together() {
        let (_a, mut a, _ca, pa) = timed_node();
        let (_b, mut b, _cb, pb) = timed_node();
        a.reroll_plate(pa).unwrap();
        a.reroll_plate(pa).unwrap();
        a.set_cover(pa, &png(b"mac")).unwrap();
        let theirs = a.picture_export(pa).unwrap();
        assert_eq!(
            b.picture_adopt(pb, &theirs).unwrap(),
            PictureMerge::Replaced
        );
        let got = b.picture_export(pb).unwrap();
        assert_eq!(got, theirs);
        assert_eq!(got.plate_roll, 2);
        assert_eq!(b.cover(pb).unwrap().unwrap().0, png(b"mac"));

        assert_eq!(b.picture_adopt(pb, &theirs).unwrap(), PictureMerge::Same);
        let older = Picture {
            version: 1,
            changed_at: 0,
            plate_roll: 0,
            cover: None,
        };
        assert_eq!(b.picture_adopt(pb, &older).unwrap(), PictureMerge::Kept);
        assert_eq!(b.picture_export(pb).unwrap(), theirs);
    }

    #[test]
    fn equal_versions_go_to_the_later_change_then_to_content_on_both_sides() {
        let (_a, mut a, ca, pa) = timed_node();
        let (_b, mut b, cb, pb) = timed_node();
        ca.store(2000, Ordering::SeqCst);
        a.set_cover(pa, &png(b"a")).unwrap();
        cb.store(3000, Ordering::SeqCst);
        b.reroll_plate(pb).unwrap();
        let (ra, rb) = (a.picture_export(pa).unwrap(), b.picture_export(pb).unwrap());
        assert_eq!(ra.version, rb.version);
        assert_eq!(a.picture_adopt(pa, &rb).unwrap(), PictureMerge::Replaced);
        assert_eq!(b.picture_adopt(pb, &ra).unwrap(), PictureMerge::Kept);
        assert_eq!(a.picture_export(pa).unwrap(), rb, "the later change wins");
        assert_eq!(b.picture_export(pb).unwrap(), rb);

        // Same version and time: the larger (roll, cover) wins, a cover beating none.
        let base = |plate_roll, cover| Picture {
            version: 9,
            changed_at: 5000,
            plate_roll,
            cover,
        };
        for (x, y, winner) in [
            (base(1, None), base(1, Some(png(b"c"))), 1),
            (base(2, None), base(1, Some(png(b"c"))), 0),
            (base(1, Some(png(b"a"))), base(1, Some(png(b"b"))), 1),
        ] {
            let (_a, mut a, _, pa) = timed_node();
            let (_b, mut b, _, pb) = timed_node();
            a.picture_adopt(pa, &x).unwrap();
            b.picture_adopt(pb, &y).unwrap();
            a.picture_adopt(pa, &y).unwrap();
            b.picture_adopt(pb, &x).unwrap();
            let want = if winner == 0 { &x } else { &y };
            assert_eq!(&a.picture_export(pa).unwrap(), want);
            assert_eq!(&b.picture_export(pb).unwrap(), want);
        }
    }

    #[test]
    fn a_removed_cover_travels_and_an_older_copy_does_not_bring_it_back() {
        let (_a, mut a, _ca, pa) = timed_node();
        let (_b, mut b, _cb, pb) = timed_node();
        a.set_cover(pa, &png(b"old")).unwrap();
        let with_cover = a.picture_export(pa).unwrap();
        b.picture_adopt(pb, &with_cover).unwrap();
        assert!(b.cover(pb).unwrap().is_some());

        a.clear_cover(pa).unwrap();
        let cleared = a.picture_export(pa).unwrap();
        assert_eq!(
            b.picture_adopt(pb, &cleared).unwrap(),
            PictureMerge::Replaced
        );
        assert!(b.cover(pb).unwrap().is_none());
        assert_eq!(
            b.picture_adopt(pb, &with_cover).unwrap(),
            PictureMerge::Kept
        );
        assert!(b.cover(pb).unwrap().is_none());
    }

    #[test]
    fn a_bad_picture_changes_nothing() {
        let (_b, mut b, _cb, pb) = timed_node();
        b.set_cover(pb, &png(b"mine")).unwrap();
        let before = b.picture_export(pb).unwrap();
        let ahead = |cover| Picture {
            version: 50,
            changed_at: 9999,
            plate_roll: 7,
            cover: Some(cover),
        };
        let mut oversize = png(b"");
        oversize.resize(MAX_PICTURE_COVER_BYTES + 1, 0);
        let mut largest = png(b"");
        largest.resize(MAX_PICTURE_COVER_BYTES, 0);
        assert!(ahead(largest).validate().is_ok());
        for bad in [
            ahead(b"GIF89a".to_vec()),
            ahead(Vec::new()),
            ahead(oversize),
            ahead(b"\x89PNG\r\n\x1a\n".to_vec()),
            ahead(b"\x89PNG\r\n\x1a\nnot a header at all, just bytes".to_vec()),
            ahead(test_png_sized(5000, 480, b"")),
            ahead(test_png_sized(640, 0, b"")),
            Picture {
                version: MAX_PICTURE_VERSION + 1,
                ..ahead(png(b"x"))
            },
            Picture {
                version: u64::MAX,
                ..ahead(png(b"x"))
            },
            Picture {
                plate_roll: u64::MAX,
                ..ahead(png(b"x"))
            },
        ] {
            assert!(b.picture_adopt(pb, &bad).is_err());
            assert_eq!(b.picture_export(pb).unwrap(), before);
        }

        // A cover whose bytes don't match its hash is refused before it reaches the store.
        let mut wire = serde_json::to_value(ahead(png(b"x"))).unwrap();
        wire["cover"]["png"] = serde_json::Value::String(
            serde_json::to_value(ahead(png(b"y"))).unwrap()["cover"]["png"]
                .as_str()
                .unwrap()
                .to_owned(),
        );
        assert!(serde_json::from_value::<Picture>(wire).is_err());
        assert_eq!(b.picture_export(pb).unwrap(), before);
    }

    #[test]
    fn a_picture_changed_more_than_a_day_ahead_of_our_clock_is_refused() {
        let (_b, mut b, clock, pb) = timed_node();
        clock.store(1_000_000, Ordering::SeqCst);
        let before = b.picture_export(pb).unwrap();
        let at = |changed_at| Picture {
            version: 5,
            changed_at,
            plate_roll: 3,
            cover: None,
        };
        assert!(b.picture_adopt(pb, &at(1_000_000 + 86_401)).is_err());
        assert_eq!(b.picture_export(pb).unwrap(), before);
        assert_eq!(
            b.picture_adopt(pb, &at(1_000_000 + 86_400)).unwrap(),
            PictureMerge::Replaced
        );
    }

    #[test]
    fn a_node_at_the_version_ceiling_still_changes_its_picture() {
        let (_b, mut b, clock, pb) = timed_node();
        let top = Picture {
            version: MAX_PICTURE_VERSION,
            changed_at: 900,
            plate_roll: 1,
            cover: None,
        };
        b.picture_adopt(pb, &top).unwrap();
        clock.store(2000, Ordering::SeqCst);
        b.reroll_plate(pb).unwrap();
        b.set_cover(pb, &png(b"a")).unwrap();
        assert!(b.clear_cover(pb).unwrap());
        let got = b.picture_export(pb).unwrap();
        assert_eq!(
            (got.version, got.changed_at, got.plate_roll),
            (MAX_PICTURE_VERSION, 2000, 2)
        );
    }

    #[test]
    fn a_dithered_cover_as_set_cover_stores_it_passes_the_checks() {
        // Noise is the worst case for size.
        let mut seed = 7u32;
        let photo = image::RgbImage::from_fn(1200, 900, |_, _| {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            let [a, b, c, _] = seed.to_le_bytes();
            image::Rgb([a, b, c])
        });
        let mut bytes = Vec::new();
        photo
            .write_to(
                &mut std::io::Cursor::new(&mut bytes),
                image::ImageFormat::Png,
            )
            .unwrap();
        let plate = crate::preview::dither::plate_png(&bytes).unwrap();
        let p = Picture {
            version: 2,
            changed_at: 1,
            plate_roll: 0,
            cover: Some(plate),
        };
        assert!(p.validate().is_ok(), "{} bytes", p.cover.unwrap().len());
    }

    #[test]
    fn a_picture_survives_the_wire() {
        let p = Picture {
            version: 3,
            changed_at: 1_766_000_000,
            plate_roll: 2,
            cover: Some(png(b"z")),
        };
        let json = serde_json::to_value(&p).unwrap();
        assert_eq!(
            json["cover"]["hash"],
            crate::model::Hash::of(&png(b"z")).to_hex()
        );
        assert_eq!(serde_json::from_value::<Picture>(json).unwrap(), p);
        let none = Picture { cover: None, ..p };
        let json = serde_json::to_value(&none).unwrap();
        assert!(json["cover"].is_null());
        assert_eq!(serde_json::from_value::<Picture>(json).unwrap(), none);
    }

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
