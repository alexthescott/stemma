//! Per-file labels, notes, favorites and play counts, keyed by `(project, content hash)` and not versioned: no
//! object id ever changes because of it. How it merges between nodes: docs/sync.md, "Labels and
//! notes".

use super::{hash_col, ProjectId, Repo, RepoError, UserId};
use crate::db::{to_sql_int, QueryAll};
use crate::model::Hash;
use rusqlite::{params, OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};

type Result<T> = std::result::Result<T, RepoError>;

/// The label palette. Fixed so every node and the UI agree on what a color means.
pub const LABEL_COLORS: &[&str] = &["red", "orange", "yellow", "green", "blue", "purple", "grey"];
pub const MAX_NOTE_CHARS: usize = 2000;
/// No track is longer than a day.
pub const MAX_COMMENT_AT_MS: i64 = 86_400_000;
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
    /// A comment on the waveform: where in the track, in milliseconds. `None` for an ordinary
    /// note. Only sent to a peer that asked for comments (docs/sync.md, "Labels and notes").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at_ms: Option<i64>,
    /// A reply names the top-level comment it answers; one level only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
}

impl Note {
    pub fn is_comment(&self) -> bool {
        self.at_ms.is_some() || self.parent.is_some()
    }
}

/// Travels between nodes, tombstones included.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MetaSet {
    pub labels: Vec<Label>,
    pub notes: Vec<Note>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MetaView {
    pub labels: Vec<Label>,
    /// Live notes, oldest first, with whether this user wrote them here.
    pub notes: Vec<(Note, bool)>,
    pub favorites: Vec<Hash>,
    /// Plays on this node, per file content. Nobody's name is attached.
    pub listens: Vec<(Hash, u64)>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MetaMerge {
    pub labels: usize,
    pub notes_added: usize,
    pub notes_deleted: usize,
}

/// Lowercase hex on the wire.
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

/// Bad peer records are skipped, never fatal: metadata must not stop a pull of history.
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
        && n.at_ms.is_none_or(|t| (0..=MAX_COMMENT_AT_MS).contains(&t))
        && n.parent.as_deref().is_none_or(is_note_id)
        && !(n.at_ms.is_some() && n.parent.is_some())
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

const NOTE_COLS: &str =
    "id, content_hash, author, node, created_at, text, deleted_at, user_id, at_ms, parent_id";

fn note_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<(Note, Option<UserId>)> {
    Ok((
        Note {
            id: r.get(0)?,
            hash: hash_col(r.get(1)?)?,
            author: r.get(2)?,
            node: r.get(3)?,
            at: r.get(4)?,
            text: r.get(5)?,
            deleted: r.get::<_, Option<i64>>(6)?.is_some(),
            at_ms: r.get(8)?,
            parent: r.get(9)?,
        },
        r.get(7)?,
    ))
}

impl Repo {
    /// `None` clears. Stamped later than anything this node has seen for the file, so it wins
    /// everywhere.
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

    #[cfg(test)]
    pub fn add_note(
        &mut self,
        project: ProjectId,
        hash: &Hash,
        user_id: UserId,
        author: &str,
        text: &str,
    ) -> Result<Note> {
        self.add_comment(project, hash, user_id, author, text, None, None)
    }

    /// A note, or a comment on the track: `at_ms` places a top-level comment, `parent` makes a
    /// reply to a live top-level comment on the same file (never to a reply). The caller checks
    /// `at_ms` against the track's length.
    #[allow(clippy::too_many_arguments)]
    pub fn add_comment(
        &mut self,
        project: ProjectId,
        hash: &Hash,
        user_id: UserId,
        author: &str,
        text: &str,
        at_ms: Option<i64>,
        parent: Option<&str>,
    ) -> Result<Note> {
        let text = text.trim();
        validate_note_text(text)?;
        if at_ms.is_some() && parent.is_some() {
            return Err(RepoError::Invalid(
                "a reply sits under its comment, with no time of its own".into(),
            ));
        }
        if at_ms.is_some_and(|t| !(0..=MAX_COMMENT_AT_MS).contains(&t)) {
            return Err(RepoError::Invalid("that moment is not in the track".into()));
        }
        if let Some(p) = parent {
            let top: Option<(String, Option<String>, Option<i64>)> = self
                .conn
                .query_row(
                    "SELECT content_hash, parent_id, at_ms FROM file_notes
                     WHERE project_id = ?1 AND id = ?2 AND deleted_at IS NULL",
                    params![project, p],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            match top {
                Some((h, None, Some(_))) if h == hash.to_hex() => {}
                Some((_, Some(_), _)) => {
                    return Err(RepoError::Invalid("a reply can't be replied to".into()))
                }
                _ => return Err(RepoError::NotFound("the comment to reply to".into())),
            }
        }
        let note = Note {
            id: crate::identity::random_hex(16),
            hash: *hash,
            author: author.to_owned(),
            node: self.node.public_hex(),
            at: to_sql_int(self.now()),
            text: text.to_owned(),
            deleted: false,
            at_ms,
            parent: parent.map(str::to_owned),
        };
        self.conn.execute(
            "INSERT INTO file_notes (project_id, id, content_hash, author, user_id, node, created_at, text, at_ms, parent_id)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![project, note.id, hash.to_hex(), author, user_id, note.node, note.at, text, at_ms, parent],
        )?;
        Ok(note)
    }

    /// The local author of a live note (`Some(None)` if it came from another node or its author was
    /// removed), or `None` if there is no such live note.
    pub fn note_author(&self, project: ProjectId, id: &str) -> Result<Option<Option<UserId>>> {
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
        let tx = self.conn.transaction()?;
        let n = tx.execute(
            "UPDATE file_notes SET text = '', deleted_at = ?1
             WHERE project_id = ?2 AND id = ?3 AND deleted_at IS NULL",
            params![now, project, id],
        )?;
        if n == 0 {
            return Err(RepoError::NotFound("note".into()));
        }
        // Replies go with their comment, so none is left answering nothing.
        tx.execute(
            "UPDATE file_notes SET text = '', deleted_at = ?1
             WHERE project_id = ?2 AND parent_id = ?3 AND deleted_at IS NULL",
            params![now, project, id],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn set_favorite(
        &mut self,
        project: ProjectId,
        user_id: UserId,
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

    /// One more play of this file's content. Not tied to a user.
    pub fn add_listen(&mut self, project: ProjectId, hash: &Hash) -> Result<()> {
        let now = to_sql_int(self.now());
        self.conn.execute(
            "INSERT INTO file_listens (project_id, content_hash, count, updated_at)
             VALUES (?1, ?2, 1, ?3)
             ON CONFLICT (project_id, content_hash)
             DO UPDATE SET count = count + 1, updated_at = excluded.updated_at",
            params![project, hash.to_hex(), now],
        )?;
        Ok(())
    }

    pub fn file_meta_view(&self, project: ProjectId, user_id: UserId) -> Result<MetaView> {
        let labels = self.conn.query_all(
            "SELECT content_hash, color, updated_at, updated_node, updated_by FROM file_labels
             WHERE project_id = ?1 AND color IS NOT NULL ORDER BY content_hash",
            [project],
            label_row,
        )?;
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {NOTE_COLS} FROM file_notes
             WHERE project_id = ?1 AND deleted_at IS NULL ORDER BY created_at, id"
        ))?;
        let notes = stmt
            .query_map([project], note_row)?
            .map(|r| r.map(|(n, uid)| (n, uid == Some(user_id))))
            .collect::<rusqlite::Result<_>>()?;
        let favorites = self.conn.query_all(
            "SELECT content_hash FROM file_favorites WHERE project_id = ?1 AND user_id = ?2
             ORDER BY content_hash",
            params![project, user_id],
            |r| hash_col(r.get(0)?),
        )?;
        let listens = self.conn.query_all(
            "SELECT content_hash, count FROM file_listens WHERE project_id = ?1
             ORDER BY content_hash",
            [project],
            |r| {
                Ok((
                    hash_col(r.get(0)?)?,
                    u64::try_from(r.get::<_, i64>(1)?).unwrap_or(0),
                ))
            },
        )?;
        Ok(MetaView {
            labels,
            notes,
            favorites,
            listens,
        })
    }

    /// Tombstones included, favorites not.
    #[cfg(test)]
    pub fn file_meta_export(&self, project: ProjectId) -> Result<MetaSet> {
        self.file_meta_export_for(project, true)
    }

    /// `comments: false` leaves out waveform comments and their replies, for a peer that has not
    /// said it understands them: it would show them as ordinary notes, replies without parents.
    pub fn file_meta_export_for(&self, project: ProjectId, comments: bool) -> Result<MetaSet> {
        let labels = self.conn.query_all(
            "SELECT content_hash, color, updated_at, updated_node, updated_by FROM file_labels
             WHERE project_id = ?1 ORDER BY content_hash",
            [project],
            label_row,
        )?;
        let notes: Vec<Note> = self.conn.query_all(
            &format!(
                "SELECT {NOTE_COLS} FROM file_notes WHERE project_id = ?1 ORDER BY created_at, id"
            ),
            [project],
            |r| note_row(r).map(|(n, _)| n),
        )?;
        let notes = notes
            .into_iter()
            .filter(|n| comments || !n.is_comment())
            .collect();
        Ok(MetaSet { labels, notes })
    }

    /// Labels: the later `(at, node)` wins. Notes: unknown ones are added, deletes applied, nothing
    /// is undeleted or edited. Malformed records are skipped; running it twice changes nothing.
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
        // Comments before the replies that need them, whatever order they came in.
        let mut notes: Vec<&Note> = incoming
            .notes
            .iter()
            .filter(|n| plausible_note(n))
            .collect();
        notes.sort_by_key(|n| n.parent.is_some());
        for n in notes {
            let mut deleted_by_parent = false;
            if let Some(p) = &n.parent {
                let top: Option<(String, Option<String>, bool, bool)> = tx
                    .query_row(
                        "SELECT content_hash, parent_id, deleted_at IS NOT NULL, at_ms IS NOT NULL FROM file_notes
                         WHERE project_id = ?1 AND id = ?2",
                        params![project, p],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                    )
                    .optional()?;
                match top {
                    Some((h, None, gone, true)) if h == n.hash.to_hex() => deleted_by_parent = gone,
                    // Its comment never arrived (or was never one): the reply waits for a later pull.
                    _ => continue,
                }
            }
            let known: Option<bool> = tx
                .query_row(
                    "SELECT deleted_at IS NOT NULL FROM file_notes WHERE project_id = ?1 AND id = ?2",
                    params![project, n.id],
                    |r| r.get(0),
                )
                .optional()?;
            match known {
                None => {
                    let gone = n.deleted || deleted_by_parent;
                    let (text, deleted_at) = if gone {
                        ("", Some(now))
                    } else {
                        (n.text.as_str(), None)
                    };
                    tx.execute(
                        "INSERT INTO file_notes (project_id, id, content_hash, author, user_id, node, created_at, text, deleted_at, at_ms, parent_id)
                         VALUES (?1, ?2, ?3, ?4, NULL, ?5, ?6, ?7, ?8, ?9, ?10)",
                        params![project, n.id, n.hash.to_hex(), n.author, n.node, n.at, text, deleted_at, n.at_ms, n.parent],
                    )?;
                    if !gone {
                        out.notes_added += 1;
                    }
                }
                Some(false) if n.deleted => {
                    tx.execute(
                        "UPDATE file_notes SET text = '', deleted_at = ?1
                         WHERE project_id = ?2 AND (id = ?3 OR parent_id = ?3) AND deleted_at IS NULL",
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

    /// After a history purge: clears labels and deletes notes as tombstones, so peers drop them
    /// too.
    pub(super) fn file_meta_forget(
        &self,
        tx: &rusqlite::Transaction<'_>,
        project: ProjectId,
        hashes: &[Hash],
    ) -> Result<()> {
        let now = to_sql_int(self.now());
        let node = self.node.public_hex();
        for h in hashes {
            if let Some(old) = get_label(tx, project, h)? {
                if old.color.is_some() {
                    put_label(
                        tx,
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
            tx.execute(
                "DELETE FROM file_listens WHERE project_id = ?1 AND content_hash = ?2",
                params![project, h.to_hex()],
            )?;
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "filemeta_tests.rs"]
mod tests;
