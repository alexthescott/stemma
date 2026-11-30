//! Core operations tying the object store and the SQLite index together:
//! projects, lines, snapshots and forks. No I/O policy lives here beyond that;
//! ingest (folder walking) and the CLI/server sit on top.

mod access;
mod archive;
mod avatars;
mod backup;
mod checkout;
mod covers;
mod datadir;
mod delete;
pub(crate) mod edit;
mod filemeta;
mod gc;
pub mod hosting;
mod lines;
pub mod linked;
pub(crate) mod merge;
mod peers;
pub mod prefs;
mod purge;
pub use purge::PurgePlan;
#[cfg(test)]
mod nodes_tests;
mod remote;
mod removals;
mod sigs;
pub(crate) mod storage;
mod tokens;
mod userkeys;
#[cfg(test)]
mod userkeys_tests;
mod users;
mod verify;
mod webauthn;

pub use access::{Access, Who};
pub use backup::{backup, BackupOptions};
pub use checkout::checkout;
pub use datadir::{
    remember_data_dir, resolve_data_dir, DataDir, DataDirError, StoreConfig, DATA_DIR_ENV,
};
pub use edit::{
    apply as apply_edits, describe as describe_edits, Op as EditOp, StoredFile,
    MAX_OPS as MAX_EDIT_OPS,
};
pub use filemeta::{MetaMerge, MetaSet, Note, LABEL_COLORS, MAX_NOTE_CHARS};
pub use gc::{gc_execute, gc_plan};
pub use lines::LineRemoval;
pub use merge::{fit_dirs, AutoKind, MergePreview, MergeState, Resolution};
pub use peers::{pairing_proof, pairing_secret, Peer, PeerKind, INVITE_TTL_SECS};
pub use remote::{LineSync, MirrorStatus};
pub use removals::{Removal, RemovalEvent, RemovalKind};
pub use sigs::SigStatus;
pub use tokens::validate_token_name;
pub use users::Role;
pub use verify::{quarantine, verify, QUARANTINE};

use crate::db::{self, DbError};
use crate::db::{from_sql_int, to_sql_int};
use crate::ingest::IgnoreRules;
use crate::model::{Hash, Manifest, ModelError, Snapshot};
use crate::store::{BlobStore, LooseFileStore, StoreError};
use rusqlite::{params, Connection, OptionalExtension};
use std::fmt;
use std::sync::Arc;

/// What a new version says about itself: who made it and why.
#[derive(Clone, Copy, Debug)]
pub struct CommitInfo<'a> {
    pub author: &'a str,
    pub message: &'a str,
}

pub type ProjectId = i64;
pub const MAIN_LINE: &str = "main";
const MIN_PREFIX: usize = 6;

#[derive(Debug)]
pub enum RepoError {
    NotFound(String),
    /// The caller can see the thing but isn't allowed to do this to it.
    Forbidden(String),
    AlreadyExists(String),
    Invalid(String),
    Ambiguous(String),
    Db(DbError),
    Store(StoreError),
    Model(ModelError),
}

impl fmt::Display for RepoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound(w) => write!(f, "not found: {w}"),
            Self::Forbidden(w) => write!(f, "not allowed: {w}"),
            Self::AlreadyExists(w) => write!(f, "already exists: {w}"),
            Self::Invalid(w) => write!(f, "invalid: {w}"),
            Self::Ambiguous(w) => write!(f, "ambiguous reference: {w}"),
            Self::Db(e) => e.fmt(f),
            Self::Store(e) => e.fmt(f),
            Self::Model(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for RepoError {}

impl From<RepoError> for crate::failure::Failure {
    fn from(e: RepoError) -> Self {
        Self::new(e.to_string())
    }
}

impl From<rusqlite::Error> for RepoError {
    fn from(e: rusqlite::Error) -> Self {
        Self::Db(e.into())
    }
}
impl From<DbError> for RepoError {
    fn from(e: DbError) -> Self {
        Self::Db(e)
    }
}
impl From<StoreError> for RepoError {
    fn from(e: StoreError) -> Self {
        Self::Store(e)
    }
}
impl From<ModelError> for RepoError {
    fn from(e: ModelError) -> Self {
        Self::Model(e)
    }
}

type Result<T> = std::result::Result<T, RepoError>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectInfo {
    pub id: ProjectId,
    pub name: String,
    /// `(source project, snapshot)` when this project was forked.
    pub forked_from: Option<(ProjectId, Hash)>,
}

pub(crate) fn validate_user_name(name: &str) -> Result<()> {
    if name.is_empty()
        || name.chars().count() > 64
        || name.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(RepoError::Invalid(
            "user name must be 1-64 characters with no whitespace".into(),
        ));
    }
    Ok(())
}

/// A snapshot together with its id, as read back from the index.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SnapshotInfo {
    pub id: Hash,
    pub snapshot: Snapshot,
}

pub struct Repo {
    conn: Connection,
    blobs: Arc<dyn BlobStore>,
    /// Signs the snapshots this node creates.
    node: crate::identity::NodeKey,
    clock: Box<dyn Fn() -> u64 + Send>,
}

use crate::platform::now_secs;

fn hash_col(s: String) -> rusqlite::Result<Hash> {
    s.parse().map_err(|_| {
        rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, "bad hash".into())
    })
}

fn validate_name(kind: &str, name: &str) -> Result<()> {
    if name.is_empty() || name.trim() != name {
        return Err(RepoError::Invalid(format!(
            "{kind} name must be non-empty with no leading/trailing spaces"
        )));
    }
    if name.chars().any(char::is_control) {
        return Err(RepoError::Invalid(format!(
            "{kind} name contains control characters"
        )));
    }
    // A project name is one URL/zip/folder path segment; line names may use '/' (e.g. "ideas/bridge").
    if kind == "project" && name.contains(['/', '\\']) {
        return Err(RepoError::Invalid(
            "project name cannot contain '/' or '\\'".to_owned(),
        ));
    }
    // Keeps `<snapshot|line>` references unambiguous.
    if name.len() >= MIN_PREFIX && name.chars().all(|c| matches!(c, '0'..='9' | 'a'..='f')) {
        return Err(RepoError::Invalid(format!(
            "{kind} name {name:?} looks like a snapshot id prefix; choose another"
        )));
    }
    Ok(())
}

impl Repo {
    pub fn open(dd: &DataDir) -> Result<Self> {
        Self::with_connection(dd, db::open(&dd.db_path())?)
    }

    /// A second handle on a store that is already open, which can only read.
    pub fn open_reader(dd: &DataDir) -> Result<Self> {
        Self::with_connection(dd, db::open_reader(&dd.db_path())?)
    }

    fn with_connection(dd: &DataDir, conn: Connection) -> Result<Self> {
        let blobs: Arc<dyn BlobStore> = Arc::new(
            LooseFileStore::new(dd.objects_dir(), dd.tmp_dir())
                .map_err(StoreError::from)?
                .with_verify_on_read(dd.config.verify_on_read),
        );
        let node = crate::identity::NodeKey::load_or_create(dd.root(), &dd.tmp_dir())
            .map_err(|e| RepoError::Invalid(e.to_string()))?;
        Ok(Self {
            conn,
            blobs,
            node,
            clock: Box::new(now_secs),
        })
    }

    /// Tests inject a fixed clock so snapshot ids are reproducible.
    #[cfg(test)]
    pub fn with_clock(mut self, clock: impl Fn() -> u64 + Send + 'static) -> Self {
        self.clock = Box::new(clock);
        self
    }

    pub fn blobs(&self) -> &dyn BlobStore {
        self.blobs.as_ref()
    }

    pub fn create_project(&mut self, name: &str) -> Result<ProjectId> {
        validate_name("project", name)?;
        let now = to_sql_int((self.clock)());
        let tx = self.conn.transaction()?;
        if tx
            .query_row("SELECT 1 FROM projects WHERE name = ?1", [name], |_| Ok(()))
            .optional()?
            .is_some()
        {
            return Err(RepoError::AlreadyExists(format!(
                "project {name:?} (if it is archived, restore it or delete it permanently first)"
            )));
        }
        tx.execute(
            "INSERT INTO projects (name, created_at, uid) VALUES (?1, ?2, ?3)",
            params![name, now, crate::identity::random_hex(16)],
        )?;
        let id = tx.last_insert_rowid();
        tx.execute(
            "INSERT INTO lines (project_id, name, head_snapshot_id, created_at) VALUES (?1, ?2, NULL, ?3)",
            params![id, MAIN_LINE, now],
        )?;
        tx.commit()?;
        Ok(id)
    }

    /// Creates a project and makes `owner` its owner.
    pub fn create_project_owned(&mut self, name: &str, owner: i64) -> Result<ProjectId> {
        let id = self.create_project(name)?;
        self.set_member_by_id(id, owner, Access::Owner)?;
        self.set_creator(id, owner)?;
        Ok(id)
    }

    /// Forks a project and makes `owner` both its owner and its pinned creator.
    pub fn fork_project_owned(
        &mut self,
        project: ProjectId,
        from: &str,
        new_name: &str,
        owner: i64,
    ) -> Result<ProjectId> {
        let id = self.fork_project(project, from, new_name)?;
        self.set_member_by_id(id, owner, Access::Owner)?;
        self.set_creator(id, owner)?;
        Ok(id)
    }

    pub fn project_id(&self, name: &str) -> Result<ProjectId> {
        self.conn
            .query_row("SELECT id FROM projects WHERE name = ?1", [name], |r| {
                r.get(0)
            })
            .optional()?
            .ok_or_else(|| RepoError::NotFound(format!("project {name:?}")))
    }

    pub fn line_head(&self, project: ProjectId, line: &str) -> Result<Option<Hash>> {
        let head: Option<Option<String>> = self
            .conn
            .query_row(
                "SELECT head_snapshot_id FROM lines WHERE project_id = ?1 AND name = ?2",
                params![project, line],
                |r| r.get(0),
            )
            .optional()?;
        match head {
            None => Err(RepoError::NotFound(format!("line {line:?}"))),
            Some(None) => Ok(None),
            Some(Some(h)) => Ok(Some(hash_col(h)?)),
        }
    }

    /// Stores the manifest and a new snapshot, then advances `line`'s head.
    /// The new snapshot's parent is the previous head (none for the first version).
    pub fn commit(
        &mut self,
        project: ProjectId,
        line: &str,
        manifest: &Manifest,
        info: CommitInfo,
    ) -> Result<Hash> {
        self.commit_inner(project, line, None, manifest, info)
    }

    /// A merge: the new snapshot has two parents, the line's head and `theirs`.
    pub fn commit_merge(
        &mut self,
        project: ProjectId,
        line: &str,
        theirs: Hash,
        manifest: &Manifest,
        info: CommitInfo,
    ) -> Result<Hash> {
        self.commit_inner(project, line, Some(theirs), manifest, info)
    }

    fn commit_inner(
        &mut self,
        project: ProjectId,
        line: &str,
        second_parent: Option<Hash>,
        manifest: &Manifest,
        info: CommitInfo,
    ) -> Result<Hash> {
        self.ensure_local_line(project, line)?;
        let head = self.line_head(project, line)?;
        let manifest_id = self.blobs.put(&manifest.encode())?.id;
        let snapshot = Snapshot {
            manifest_id,
            parents: head.into_iter().chain(second_parent).collect(),
            author: info.author.to_owned(),
            timestamp: (self.clock)(),
            message: info.message.to_owned(),
        };
        let id = self.blobs.put(&snapshot.encode())?.id;

        let tx = self.conn.transaction()?;
        // Re-check inside the transaction so a concurrent writer can't be overwritten.
        let current: Option<String> = tx.query_row(
            "SELECT head_snapshot_id FROM lines WHERE project_id = ?1 AND name = ?2",
            params![project, line],
            |r| r.get(0),
        )?;
        if current.as_deref() != head.map(crate::model::Hash::to_hex).as_deref() {
            return Err(RepoError::Invalid(format!(
                "line {line:?} changed while committing; retry"
            )));
        }
        insert_snapshot(&tx, project, &id, &snapshot)?;
        sigs::insert_sig(
            &tx,
            &id.to_hex(),
            &self.node.public_hex(),
            &self.node.sign_snapshot(&id.to_hex()),
        )?;
        tx.execute(
            "UPDATE lines SET head_snapshot_id = ?1 WHERE project_id = ?2 AND name = ?3",
            params![id.to_hex(), project, line],
        )?;
        tx.commit()?;
        Ok(id)
    }

    /// Resolves `<snapshot|line>`: an exact line name in `project` wins, otherwise a
    /// full snapshot id or a unique prefix of at least six hex characters.
    pub fn resolve(&self, project: ProjectId, reference: &str) -> Result<Hash> {
        let line_head: Option<Option<String>> = self
            .conn
            .query_row(
                "SELECT head_snapshot_id FROM lines WHERE project_id = ?1 AND name = ?2",
                params![project, reference],
                |r| r.get(0),
            )
            .optional()?;
        match line_head {
            Some(Some(h)) => return Ok(hash_col(h)?),
            Some(None) => {
                return Err(RepoError::NotFound(format!(
                    "line {reference:?} has no versions yet"
                )))
            }
            None => {}
        }
        let is_hex = reference
            .chars()
            .all(|c| matches!(c, '0'..='9' | 'a'..='f'));
        if !is_hex || reference.len() < MIN_PREFIX || reference.len() > 64 {
            return Err(RepoError::NotFound(format!(
                "no line or snapshot matches {reference:?}"
            )));
        }
        let mut stmt = self
            .conn
            .prepare("SELECT id FROM snapshots WHERE id >= ?1 AND id < ?2 LIMIT 2")?;
        let upper = format!("{reference}g"); // 'g' sorts after every hex digit
        let found: Vec<String> = stmt
            .query_map([reference, upper.as_str()], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        match found.len() {
            0 => Err(RepoError::NotFound(format!(
                "no line or snapshot matches {reference:?}"
            ))),
            1 => Ok(hash_col(found.into_iter().next().unwrap())?),
            _ => Err(RepoError::Ambiguous(reference.to_owned())),
        }
    }

    /// New line in the same project pointing at an existing snapshot. One DB row.
    pub fn fork_line(&mut self, project: ProjectId, from: &str, new_line: &str) -> Result<Hash> {
        validate_name("line", new_line)?;
        let snap = self.resolve_in(project, from)?;
        let now = to_sql_int((self.clock)());
        let tx = self.conn.transaction()?;
        let exists = tx
            .query_row(
                "SELECT 1 FROM lines WHERE project_id = ?1 AND name = ?2",
                params![project, new_line],
                |_| Ok(()),
            )
            .optional()?
            .is_some();
        if exists {
            return Err(RepoError::AlreadyExists(format!("line {new_line:?}")));
        }
        tx.execute(
            "INSERT INTO lines (project_id, name, head_snapshot_id, created_at, forked_from_snapshot)
             VALUES (?1, ?2, ?3, ?4, ?3)",
            params![project, new_line, snap.to_hex(), now],
        )?;
        tx.commit()?;
        Ok(snap)
    }

    /// A line with no versions yet (a sync client's first upload into a project whose `main`
    /// is still empty has nothing to start from).
    pub fn create_empty_line(&mut self, project: ProjectId, name: &str) -> Result<()> {
        validate_name("line", name)?;
        let now = to_sql_int((self.clock)());
        let tx = self.conn.transaction()?;
        let exists = tx
            .query_row(
                "SELECT 1 FROM lines WHERE project_id = ?1 AND name = ?2",
                params![project, name],
                |_| Ok(()),
            )
            .optional()?
            .is_some();
        if exists {
            return Err(RepoError::AlreadyExists(format!("line {name:?}")));
        }
        tx.execute(
            "INSERT INTO lines (project_id, name, head_snapshot_id, created_at, forked_from_snapshot)
             VALUES (?1, ?2, NULL, ?3, NULL)",
            params![project, name, now],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// New project whose `main` line starts at the chosen snapshot. Lineage is
    /// recorded; no objects are written, so no chunk is copied.
    pub fn fork_project(
        &mut self,
        project: ProjectId,
        from: &str,
        new_name: &str,
    ) -> Result<ProjectId> {
        validate_name("project", new_name)?;
        let snap = self.resolve_in(project, from)?;
        let now = to_sql_int((self.clock)());
        let tx = self.conn.transaction()?;
        let origin: ProjectId = tx.query_row(
            "SELECT project_id FROM snapshots WHERE id = ?1",
            [snap.to_hex()],
            |r| r.get(0),
        )?;
        if tx
            .query_row("SELECT 1 FROM projects WHERE name = ?1", [new_name], |_| {
                Ok(())
            })
            .optional()?
            .is_some()
        {
            return Err(RepoError::AlreadyExists(format!("project {new_name:?}")));
        }
        tx.execute(
            "INSERT INTO projects (name, created_at, forked_from_project, forked_from_snapshot, uid)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                new_name,
                now,
                origin,
                snap.to_hex(),
                crate::identity::random_hex(16)
            ],
        )?;
        let id = tx.last_insert_rowid();
        tx.execute(
            "INSERT INTO lines (project_id, name, head_snapshot_id, created_at, forked_from_snapshot)
             VALUES (?1, ?2, ?3, ?4, ?3)",
            params![id, MAIN_LINE, snap.to_hex(), now],
        )?;
        // Labels, notes and favorites come along once; after this the two are independent.
        filemeta::copy_for_fork(&tx, project, id)?;
        tx.commit()?;
        Ok(id)
    }

    pub fn snapshot(&self, id: &Hash) -> Result<SnapshotInfo> {
        // Prepared statements are cached: history walks call this once per version.
        let row = self
            .conn
            .prepare_cached(
                "SELECT manifest_id, author, timestamp, message FROM snapshots WHERE id = ?1",
            )?
            .query_row([id.to_hex()], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, String>(3)?,
                ))
            })
            .optional()?
            .ok_or_else(|| RepoError::NotFound(format!("snapshot {id}")))?;
        let mut stmt = self.conn.prepare_cached(
            "SELECT parent_id FROM snapshot_parents WHERE snapshot_id = ?1 ORDER BY ord",
        )?;
        let parents = stmt
            .query_map([id.to_hex()], |r| hash_col(r.get(0)?))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(SnapshotInfo {
            id: *id,
            snapshot: Snapshot {
                manifest_id: hash_col(row.0)?,
                parents,
                author: row.1,
                timestamp: from_sql_int(row.2),
                message: row.3,
            },
        })
    }

    /// History reachable from the line's head, newest first.
    pub fn log(&self, project: ProjectId, line: &str) -> Result<Vec<SnapshotInfo>> {
        let Some(head) = self.line_head(project, line)? else {
            return Ok(vec![]);
        };
        self.history_from(vec![head])
    }

    /// Every version reachable from any line of the project (its whole graph), newest first
    /// with children always before their parents. The web UI's graph view draws this.
    pub fn project_log(&self, project: ProjectId) -> Result<Vec<SnapshotInfo>> {
        let heads = self
            .lines(project)?
            .into_iter()
            .filter_map(|(_, h)| h)
            .collect();
        self.history_from(heads)
    }

    fn history_from(&self, heads: Vec<Hash>) -> Result<Vec<SnapshotInfo>> {
        let mut seen = std::collections::HashSet::new();
        let mut stack = heads;
        let mut out = Vec::new();
        while let Some(id) = stack.pop() {
            if !seen.insert(id) {
                continue;
            }
            let info = self.snapshot(&id)?;
            stack.extend(info.snapshot.parents.iter().copied());
            out.push(info);
        }
        Ok(topological_newest_first(out))
    }

    /// The versions of `log` (newest first, as [`Repo::log`] gives them) that changed `path`: a
    /// file, or everything under a folder. A version counts when the path differs from its first
    /// parent (the line it was made on), so a merge counts only for what it brought into this
    /// line; the first version counts if the path is in it. Each manifest is read once.
    pub fn log_touching(&self, log: Vec<SnapshotInfo>, path: &str) -> Result<Vec<SnapshotInfo>> {
        type State = Vec<(String, Hash, bool)>;
        let path = path.trim_matches('/');
        let inside = format!("{path}/");
        let mut states: std::collections::HashMap<Hash, State> = Default::default();
        let mut state_of = |manifest_id: &Hash| -> Result<State> {
            if let Some(s) = states.get(manifest_id) {
                return Ok(s.clone());
            }
            let m = Manifest::decode(&self.blobs.get(manifest_id)?)?;
            let s: State = m
                .entries()
                .iter()
                .filter(|e| e.path == path || e.path.starts_with(&inside))
                .map(|e| (e.path.clone(), e.file_hash, e.executable))
                .collect();
            states.insert(*manifest_id, s.clone());
            Ok(s)
        };
        let manifests: std::collections::HashMap<Hash, Hash> =
            log.iter().map(|i| (i.id, i.snapshot.manifest_id)).collect();
        let mut out = Vec::new();
        for info in log {
            let mine = state_of(&info.snapshot.manifest_id)?;
            let before = match info.snapshot.parents.first() {
                None => State::new(),
                Some(parent) => {
                    let mid = match manifests.get(parent) {
                        Some(m) => *m,
                        // Forked from a version outside this line's history.
                        None => self.snapshot(parent)?.snapshot.manifest_id,
                    };
                    state_of(&mid)?
                }
            };
            if mine != before {
                out.push(info);
            }
        }
        Ok(out)
    }

    pub fn manifest_of(&self, snapshot: &Hash) -> Result<Manifest> {
        let info = self.snapshot(snapshot)?;
        let bytes = self.blobs.get(&info.snapshot.manifest_id)?;
        Ok(Manifest::decode(&bytes)?)
    }

    pub fn projects(&self) -> Result<Vec<ProjectInfo>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, name, forked_from_project, forked_from_snapshot FROM projects WHERE archived_at IS NULL ORDER BY name",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<i64>>(2)?,
                r.get::<_, Option<String>>(3)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (id, name, from_project, from_snapshot) = row?;
            let forked_from = match (from_project, from_snapshot) {
                (Some(p), Some(s)) => Some((p, hash_col(s)?)),
                _ => None,
            };
            out.push(ProjectInfo {
                id,
                name,
                forked_from,
            });
        }
        Ok(out)
    }

    /// `(name, head)` for every line of the project; head is `None` while empty.
    pub fn lines(&self, project: ProjectId) -> Result<Vec<(String, Option<Hash>)>> {
        let mut stmt = self.conn.prepare(
            "SELECT name, head_snapshot_id FROM lines WHERE project_id = ?1 ORDER BY name",
        )?;
        let rows = stmt.query_map([project], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (name, head) = row?;
            out.push((name, head.map(hash_col).transpose()?));
        }
        Ok(out)
    }

    /// Every snapshot in the index, across all projects.
    pub fn all_snapshot_ids(&self) -> Result<Vec<Hash>> {
        let mut stmt = self.conn.prepare("SELECT id FROM snapshots ORDER BY id")?;
        let rows = stmt.query_map([], |r| hash_col(r.get(0)?))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Snapshots reachable from any line head of `project` (its whole history,
    /// including ancestors that came from a fork).
    pub fn project_snapshot_ids(&self, project: ProjectId) -> Result<Vec<Hash>> {
        let mut seen = std::collections::BTreeSet::new();
        let mut stack: Vec<Hash> = self
            .lines(project)?
            .into_iter()
            .filter_map(|(_, h)| h)
            .collect();
        while let Some(id) = stack.pop() {
            if seen.insert(id) {
                stack.extend(self.snapshot(&id)?.snapshot.parents);
            }
        }
        Ok(seen.into_iter().collect())
    }

    /// Creates a fully set-up **admin** (what `init` and the test fixtures need).
    /// Use `create_user_with_role` or `add_pending_user` for anyone else.
    pub fn create_user(&mut self, name: &str, password_hash: &str) -> Result<()> {
        self.create_user_with_role(name, password_hash, Role::Admin)
            .map(|_| ())
    }

    pub fn user_count(&self) -> Result<i64> {
        Ok(self
            .conn
            .query_row("SELECT COUNT(*) FROM users", [], |r| r.get(0))?)
    }

    pub fn now(&self) -> u64 {
        (self.clock)()
    }

    /// `(user id, password hash)` for a login name.
    pub fn user_for_login(&self, name: &str) -> Result<Option<(i64, String)>> {
        Ok(self
            .conn
            .query_row(
                "SELECT id, password_hash FROM users WHERE name = ?1",
                [name],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?)
    }

    pub fn create_session(
        &mut self,
        user_id: i64,
        token_hash: &str,
        expires_at: u64,
    ) -> Result<()> {
        self.conn.execute(
            "INSERT INTO sessions (token_hash, user_id, expires_at) VALUES (?1, ?2, ?3)",
            params![token_hash, user_id, to_sql_int(expires_at)],
        )?;
        Ok(())
    }

    /// `(user id, user name)` for a live (unexpired) session.
    pub fn session_user(&self, token_hash: &str) -> Result<Option<(i64, String, Role)>> {
        let now = to_sql_int(self.now());
        Ok(self
            .conn
            .query_row(
                "SELECT u.id, u.name, u.role FROM sessions s JOIN users u ON u.id = s.user_id
                 WHERE s.token_hash = ?1 AND s.expires_at > ?2 AND u.password_hash != ''",
                params![token_hash, now],
                |r| Ok((r.get(0)?, r.get(1)?, Role::parse(&r.get::<_, String>(2)?))),
            )
            .optional()?)
    }

    pub fn delete_session(&mut self, token_hash: &str) -> Result<()> {
        self.conn
            .execute("DELETE FROM sessions WHERE token_hash = ?1", [token_hash])?;
        Ok(())
    }

    pub fn purge_expired_sessions(&mut self) -> Result<()> {
        let now = to_sql_int(self.now());
        self.conn
            .execute("DELETE FROM sessions WHERE expires_at <= ?1", [now])?;
        Ok(())
    }

    /// `(status, relative path)` of a derived preview, if one was recorded.
    pub fn preview_get(
        &self,
        content: &Hash,
        kind: &str,
    ) -> Result<Option<(String, Option<String>)>> {
        Ok(self
            .conn
            .query_row(
                "SELECT status, path FROM previews WHERE content_hash = ?1 AND kind = ?2",
                params![content.to_hex(), kind],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?)
    }

    pub fn preview_set(
        &mut self,
        content: &Hash,
        kind: &str,
        status: &str,
        path: Option<&str>,
    ) -> Result<()> {
        let now = to_sql_int(self.now());
        self.conn.execute(
            "INSERT OR REPLACE INTO previews (content_hash, kind, status, path, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![content.to_hex(), kind, status, path, now],
        )?;
        Ok(())
    }

    pub fn preview_clear(&mut self, content: &Hash, kind: &str) -> Result<()> {
        self.conn.execute(
            "DELETE FROM previews WHERE content_hash = ?1 AND kind = ?2",
            params![content.to_hex(), kind],
        )?;
        Ok(())
    }

    /// Forgets the recorded previews (all kinds, or one), failed ones included, so they are built
    /// again when next wanted. Returns how many rows went.
    pub fn previews_clear(&mut self, kind: Option<&str>) -> Result<usize> {
        Ok(match kind {
            Some(k) => self
                .conn
                .execute("DELETE FROM previews WHERE kind = ?1", [k])?,
            None => self.conn.execute("DELETE FROM previews", [])?,
        })
    }

    /// Per-project ignore rules; the built-in defaults until customized.
    pub fn ignore_rules(&self, project: ProjectId) -> Result<IgnoreRules> {
        let stored: Option<Option<String>> = self
            .conn
            .query_row(
                "SELECT ignore_patterns FROM projects WHERE id = ?1",
                [project],
                |r| r.get(0),
            )
            .optional()?;
        match stored {
            None => Err(RepoError::NotFound(format!("project id {project}"))),
            Some(None) => Ok(IgnoreRules::default()),
            Some(Some(text)) => Ok(IgnoreRules::new(text.split('\n').map(str::to_owned))),
        }
    }

    pub fn set_ignore_rules(&mut self, project: ProjectId, rules: &IgnoreRules) -> Result<()> {
        let changed = self.conn.execute(
            "UPDATE projects SET ignore_patterns = ?1 WHERE id = ?2",
            params![rules.patterns().join("\n"), project],
        )?;
        if changed == 0 {
            return Err(RepoError::NotFound(format!("project id {project}")));
        }
        Ok(())
    }

    /// Ownership of the project row, for display.
    pub fn project_lineage(&self, project: ProjectId) -> Result<Option<(ProjectId, Hash)>> {
        let row: Option<(Option<ProjectId>, Option<String>)> = self
            .conn
            .query_row(
                "SELECT forked_from_project, forked_from_snapshot FROM projects WHERE id = ?1",
                [project],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        match row {
            None => Err(RepoError::NotFound(format!("project id {project}"))),
            Some((Some(p), Some(s))) => Ok(Some((p, hash_col(s)?))),
            Some(_) => Ok(None),
        }
    }
}

/// Orders history so a snapshot always comes before its parents (a merge is listed
/// above the work it merged, even within the same second), and among independent
/// branches the most recent comes first. Deterministic: ties fall back to the id.
fn topological_newest_first(snaps: Vec<SnapshotInfo>) -> Vec<SnapshotInfo> {
    use std::collections::{BinaryHeap, HashMap};
    let by_id: HashMap<Hash, SnapshotInfo> = snaps.into_iter().map(|s| (s.id, s)).collect();
    // How many not-yet-listed children each snapshot still has within this history.
    let mut pending: HashMap<Hash, usize> = by_id.keys().map(|k| (*k, 0)).collect();
    for s in by_id.values() {
        for p in &s.snapshot.parents {
            if let Some(n) = pending.get_mut(p) {
                *n += 1;
            }
        }
    }
    let key = |id: &Hash| (by_id[id].snapshot.timestamp, std::cmp::Reverse(*id));
    let mut ready: BinaryHeap<_> = pending
        .iter()
        .filter(|(_, n)| **n == 0)
        .map(|(id, _)| (key(id), *id))
        .collect();
    let mut out = Vec::with_capacity(by_id.len());
    while let Some((_, id)) = ready.pop() {
        for p in &by_id[&id].snapshot.parents {
            if let Some(n) = pending.get_mut(p) {
                *n -= 1;
                if *n == 0 {
                    ready.push((key(p), *p));
                }
            }
        }
        out.push(by_id[&id].clone());
    }
    out
}

fn insert_snapshot(
    tx: &rusqlite::Transaction,
    project: ProjectId,
    id: &Hash,
    s: &Snapshot,
) -> Result<()> {
    // OR IGNORE: snapshots are content-addressed, so re-inserting is a no-op.
    tx.execute(
        "INSERT OR IGNORE INTO snapshots (id, project_id, manifest_id, author, timestamp, message)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            id.to_hex(),
            project,
            s.manifest_id.to_hex(),
            s.author,
            to_sql_int(s.timestamp),
            s.message
        ],
    )?;
    for (ord, parent) in s.parents.iter().enumerate() {
        tx.execute(
            "INSERT OR IGNORE INTO snapshot_parents (snapshot_id, parent_id, ord) VALUES (?1, ?2, ?3)",
            params![id.to_hex(), parent.to_hex(), crate::db::count_to_sql(ord)],
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
