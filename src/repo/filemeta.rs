//! Per-file metadata: color labels, notes and favorites (docs/ideas.md, owner-decided 2026-11-04).
//!
//! Keyed by `(project, file content hash)`, so it follows the same file across versions and lines
//! of one project and never leaks into another. It is **not versioned**: nothing here touches a
//! manifest or a snapshot, so no object id ever changes because of it.
//!
//! Between nodes:
//! * a **label** is a last-write-wins register ordered by `(at, node)`; clearing one keeps a row
//!   with no color so the clear travels too;
//! * **notes** are an append-only set whose text never changes; deleting one keeps a tombstone,
//!   and a deleted note never comes back;
//! * **favorites** are per local user and never leave this node.

use super::{hash_col, ProjectId, Repo, RepoError};
use crate::db::to_sql_int;
use crate::model::Hash;
use rusqlite::{params, OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};

type Result<T> = std::result::Result<T, RepoError>;

/// The label palette. Fixed so every node and the UI agree on what a color means.
pub const LABEL_COLORS: &[&str] = &["red", "orange", "yellow", "green", "blue", "purple", "grey"];
pub const MAX_NOTE_CHARS: usize = 2000;
const MAX_NAME_CHARS: usize = 64;
const MAX_NODE_CHARS: usize = 128;

/// A label as stored and as sent to peers. `color: None` is a cleared label.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Label {
    #[serde(with = "hex_hash")]
    pub hash: Hash,
    pub color: Option<String>,
    pub at: i64,
    pub node: String,
    pub by: String,
}

/// A note as stored and as sent to peers. A deleted note has empty text.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Note {
    pub id: String,
    #[serde(with = "hex_hash")]
    pub hash: Hash,
    pub author: String,
    pub node: String,
    pub at: i64,
    pub text: String,
    pub deleted: bool,
}

/// Everything about a project's files that travels between nodes, tombstones included.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MetaSet {
    pub labels: Vec<Label>,
    pub notes: Vec<Note>,
}

/// What one user sees: live labels and notes, plus their own favorites.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MetaView {
    pub labels: Vec<Label>,
    /// Live notes, oldest first, with whether this user wrote them here.
    pub notes: Vec<(Note, bool)>,
    pub favorites: Vec<Hash>,
}

/// How many incoming changes a merge applied.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MetaMerge {
    pub labels: usize,
    pub notes_added: usize,
    pub notes_deleted: usize,
}

/// Hashes travel as lowercase hex, like everywhere else in the API.
mod hex_hash {
    use crate::model::Hash;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(h: &Hash, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&h.to_hex())
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Hash, D::Error> {
        String::deserialize(d)?
            .parse()
            .map_err(|_| serde::de::Error::custom("not a valid hash"))
    }
}

fn validate_color(color: Option<&str>) -> Result<()> {
    match color {
        Some(c) if !LABEL_COLORS.contains(&c) => Err(RepoError::Invalid(format!(
            "unknown label color {c:?} (use one of {})",
            LABEL_COLORS.join(", ")
        ))),
        _ => Ok(()),
    }
}

fn validate_note_text(text: &str) -> Result<()> {
    if text.trim().is_empty() {
        return Err(RepoError::Invalid("a note can't be empty".into()));
    }
    if text.chars().count() > MAX_NOTE_CHARS {
        return Err(RepoError::Invalid(format!(
            "a note can be at most {MAX_NOTE_CHARS} characters"
        )));
    }
    Ok(())
}

fn is_note_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Whether a record from a peer is well-formed enough to store. Bad ones are skipped, never fatal:
/// metadata is a convenience and must not stop a pull of history.
fn plausible_label(l: &Label) -> bool {
    validate_color(l.color.as_deref()).is_ok()
        && l.by.chars().count() <= MAX_NAME_CHARS
        && !l.node.is_empty()
        && l.node.len() <= MAX_NODE_CHARS
}

fn plausible_note(n: &Note) -> bool {
    is_note_id(&n.id)
        && n.author.chars().count() <= MAX_NAME_CHARS
        && !n.node.is_empty()
        && n.node.len() <= MAX_NODE_CHARS
        && (n.deleted || validate_note_text(&n.text).is_ok())
}

fn get_label(tx: &Transaction, project: ProjectId, hash: &Hash) -> Result<Option<Label>> {
    Ok(tx
        .query_row(
            "SELECT color, updated_at, updated_node, updated_by FROM file_labels
             WHERE project_id = ?1 AND content_hash = ?2",
            params![project, hash.to_hex()],
            |r| {
                Ok(Label {
                    hash: *hash,
                    color: r.get(0)?,
                    at: r.get(1)?,
                    node: r.get(2)?,
                    by: r.get(3)?,
                })
            },
        )
        .optional()?)
}

fn put_label(tx: &Transaction, project: ProjectId, l: &Label) -> Result<()> {
    tx.execute(
        "INSERT OR REPLACE INTO file_labels
             (project_id, content_hash, color, updated_at, updated_node, updated_by)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![project, l.hash.to_hex(), l.color, l.at, l.node, l.by],
    )?;
    Ok(())
}

fn label_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Label> {
    Ok(Label {
        hash: hash_col(r.get(0)?)?,
        color: r.get(1)?,
        at: r.get(2)?,
        node: r.get(3)?,
        by: r.get(4)?,
    })
}

const NOTE_COLS: &str = "id, content_hash, author, node, created_at, text, deleted_at, user_id";

fn note_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<(Note, Option<i64>)> {
    Ok((
        Note {
            id: r.get(0)?,
            hash: hash_col(r.get(1)?)?,
            author: r.get(2)?,
            node: r.get(3)?,
            at: r.get(4)?,
            text: r.get(5)?,
            deleted: r.get::<_, Option<i64>>(6)?.is_some(),
        },
        r.get(7)?,
    ))
}

impl Repo {
    /// Sets (or with `None`, clears) the shared label of a file. The write is stamped later than
    /// anything this node has seen for that file, so it wins on every node it reaches.
    pub fn set_label(
        &mut self,
        project: ProjectId,
        hash: &Hash,
        color: Option<&str>,
        by: &str,
    ) -> Result<()> {
        validate_color(color)?;
        let now = to_sql_int(self.now());
        let node = self.node.public_hex();
        let tx = self.conn.transaction()?;
        let old = get_label(&tx, project, hash)?;
        if old.as_ref().and_then(|l| l.color.as_deref()) == color {
            return Ok(());
        }
        let at = old.map_or(now, |l| now.max(l.at + 1));
        put_label(
            &tx,
            project,
            &Label {
                hash: *hash,
                color: color.map(str::to_owned),
                at,
                node,
                by: by.to_owned(),
            },
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Adds a note to a file and returns it.
    pub fn add_note(
        &mut self,
        project: ProjectId,
        hash: &Hash,
        user_id: i64,
        author: &str,
        text: &str,
    ) -> Result<Note> {
        let text = text.trim();
        validate_note_text(text)?;
        let note = Note {
            id: crate::identity::random_hex(16),
            hash: *hash,
            author: author.to_owned(),
            node: self.node.public_hex(),
            at: to_sql_int(self.now()),
            text: text.to_owned(),
            deleted: false,
        };
        self.conn.execute(
            "INSERT INTO file_notes (project_id, id, content_hash, author, user_id, node, created_at, text)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![project, note.id, hash.to_hex(), author, user_id, note.node, note.at, text],
        )?;
        Ok(note)
    }

    /// The local author of a live note (`Some(None)` if it came from another node or its author
    /// was removed), or `None` if there is no such live note. For permission checks.
    pub fn note_author(&self, project: ProjectId, id: &str) -> Result<Option<Option<i64>>> {
        Ok(self
            .conn
            .query_row(
                "SELECT user_id FROM file_notes
                 WHERE project_id = ?1 AND id = ?2 AND deleted_at IS NULL",
                params![project, id],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// Deletes a note for good: its text is dropped and a tombstone remains so the delete
    /// reaches other nodes and the note can't come back from one of them.
    pub fn delete_note(&mut self, project: ProjectId, id: &str) -> Result<()> {
        let now = to_sql_int(self.now());
        let n = self.conn.execute(
            "UPDATE file_notes SET text = '', deleted_at = ?1
             WHERE project_id = ?2 AND id = ?3 AND deleted_at IS NULL",
            params![now, project, id],
        )?;
        if n == 0 {
            return Err(RepoError::NotFound("note".into()));
        }
        Ok(())
    }

    /// Marks or unmarks a file as one of this user's favorites in the project.
    pub fn set_favorite(
        &mut self,
        project: ProjectId,
        user_id: i64,
        hash: &Hash,
        on: bool,
    ) -> Result<()> {
        if on {
            let now = to_sql_int(self.now());
            self.conn.execute(
                "INSERT OR IGNORE INTO file_favorites (project_id, user_id, content_hash, created_at)
                 VALUES (?1, ?2, ?3, ?4)",
                params![project, user_id, hash.to_hex(), now],
            )?;
        } else {
            self.conn.execute(
                "DELETE FROM file_favorites WHERE project_id = ?1 AND user_id = ?2 AND content_hash = ?3",
                params![project, user_id, hash.to_hex()],
            )?;
        }
        Ok(())
    }

    /// What `user_id` sees for the project's files.
    pub fn file_meta_view(&self, project: ProjectId, user_id: i64) -> Result<MetaView> {
        let mut stmt = self.conn.prepare(
            "SELECT content_hash, color, updated_at, updated_node, updated_by FROM file_labels
             WHERE project_id = ?1 AND color IS NOT NULL ORDER BY content_hash",
        )?;
        let labels = stmt
            .query_map([project], label_row)?
            .collect::<rusqlite::Result<_>>()?;
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {NOTE_COLS} FROM file_notes
             WHERE project_id = ?1 AND deleted_at IS NULL ORDER BY created_at, id"
        ))?;
        let notes = stmt
            .query_map([project], note_row)?
            .map(|r| r.map(|(n, uid)| (n, uid == Some(user_id))))
            .collect::<rusqlite::Result<_>>()?;
        let mut stmt = self.conn.prepare(
            "SELECT content_hash FROM file_favorites WHERE project_id = ?1 AND user_id = ?2
             ORDER BY content_hash",
        )?;
        let favorites = stmt
            .query_map(params![project, user_id], |r| hash_col(r.get(0)?))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(MetaView {
            labels,
            notes,
            favorites,
        })
    }

    /// Everything a peer needs to converge with us, tombstones included (no favorites).
    pub fn file_meta_export(&self, project: ProjectId) -> Result<MetaSet> {
        let mut stmt = self.conn.prepare(
            "SELECT content_hash, color, updated_at, updated_node, updated_by FROM file_labels
             WHERE project_id = ?1 ORDER BY content_hash",
        )?;
        let labels = stmt
            .query_map([project], label_row)?
            .collect::<rusqlite::Result<_>>()?;
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {NOTE_COLS} FROM file_notes WHERE project_id = ?1 ORDER BY created_at, id"
        ))?;
        let notes = stmt
            .query_map([project], |r| note_row(r).map(|(n, _)| n))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(MetaSet { labels, notes })
    }

    /// Folds a peer's metadata into ours. Labels: the later `(at, node)` wins. Notes: unknown
    /// ones are added, deletes are applied, and nothing is ever undeleted or edited. Malformed
    /// records are skipped. Running it twice changes nothing the second time.
    pub fn file_meta_merge(&mut self, project: ProjectId, incoming: &MetaSet) -> Result<MetaMerge> {
        let now = to_sql_int(self.now());
        let mut out = MetaMerge::default();
        let tx = self.conn.transaction()?;
        for l in incoming.labels.iter().filter(|l| plausible_label(l)) {
            let newer = match get_label(&tx, project, &l.hash)? {
                None => true,
                Some(old) => (l.at, l.node.as_str()) > (old.at, old.node.as_str()),
            };
            if newer {
                put_label(&tx, project, l)?;
                out.labels += 1;
            }
        }
        for n in incoming.notes.iter().filter(|n| plausible_note(n)) {
            let known: Option<bool> = tx
                .query_row(
                    "SELECT deleted_at IS NOT NULL FROM file_notes WHERE project_id = ?1 AND id = ?2",
                    params![project, n.id],
                    |r| r.get(0),
                )
                .optional()?;
            match known {
                None => {
                    let (text, deleted_at) = if n.deleted {
                        ("", Some(now))
                    } else {
                        (n.text.as_str(), None)
                    };
                    tx.execute(
                        "INSERT INTO file_notes (project_id, id, content_hash, author, user_id, node, created_at, text, deleted_at)
                         VALUES (?1, ?2, ?3, ?4, NULL, ?5, ?6, ?7, ?8)",
                        params![project, n.id, n.hash.to_hex(), n.author, n.node, n.at, text, deleted_at],
                    )?;
                    if !n.deleted {
                        out.notes_added += 1;
                    }
                }
                Some(false) if n.deleted => {
                    tx.execute(
                        "UPDATE file_notes SET text = '', deleted_at = ?1 WHERE project_id = ?2 AND id = ?3",
                        params![now, project, n.id],
                    )?;
                    out.notes_deleted += 1;
                }
                Some(_) => {}
            }
        }
        tx.commit()?;
        Ok(out)
    }

    /// Erases what is known about some files of a project (after a history purge): labels are
    /// cleared and notes deleted, as tombstones, so the erasure also reaches other nodes.
    pub(crate) fn file_meta_forget(&mut self, project: ProjectId, hashes: &[Hash]) -> Result<()> {
        let now = to_sql_int(self.now());
        let node = self.node.public_hex();
        let tx = self.conn.transaction()?;
        for h in hashes {
            if let Some(old) = get_label(&tx, project, h)? {
                if old.color.is_some() {
                    put_label(
                        &tx,
                        project,
                        &Label {
                            hash: *h,
                            color: None,
                            at: now.max(old.at + 1),
                            node: node.clone(),
                            by: String::new(),
                        },
                    )?;
                }
            }
            tx.execute(
                "UPDATE file_notes SET text = '', deleted_at = ?1
                 WHERE project_id = ?2 AND content_hash = ?3 AND deleted_at IS NULL",
                params![now, project, h.to_hex()],
            )?;
            tx.execute(
                "DELETE FROM file_favorites WHERE project_id = ?1 AND content_hash = ?2",
                params![project, h.to_hex()],
            )?;
        }
        tx.commit()?;
        Ok(())
    }
}

/// A forked project starts with a copy of its origin's live metadata and is independent after
/// that. Notes get new ids so the two projects' notes never collide.
pub(super) fn copy_for_fork(tx: &Transaction, from: ProjectId, to: ProjectId) -> Result<()> {
    tx.execute(
        "INSERT INTO file_labels (project_id, content_hash, color, updated_at, updated_node, updated_by)
         SELECT ?2, content_hash, color, updated_at, updated_node, updated_by
           FROM file_labels WHERE project_id = ?1 AND color IS NOT NULL",
        params![from, to],
    )?;
    let notes: Vec<(String, String, Option<i64>, String, i64, String)> = {
        let mut stmt = tx.prepare(
            "SELECT content_hash, author, user_id, node, created_at, text FROM file_notes
             WHERE project_id = ?1 AND deleted_at IS NULL",
        )?;
        let rows = stmt.query_map([from], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
            ))
        })?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    for (hash, author, user_id, node, at, text) in notes {
        tx.execute(
            "INSERT INTO file_notes (project_id, id, content_hash, author, user_id, node, created_at, text)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![to, crate::identity::random_hex(16), hash, author, user_id, node, at, text],
        )?;
    }
    tx.execute(
        "INSERT INTO file_favorites (project_id, user_id, content_hash, created_at)
         SELECT ?2, user_id, content_hash, created_at FROM file_favorites WHERE project_id = ?1",
        params![from, to],
    )?;
    Ok(())
}

#[cfg(test)]
#[path = "filemeta_tests.rs"]
mod tests;
