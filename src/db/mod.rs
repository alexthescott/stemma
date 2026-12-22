//! Mutable state only: content lives in the object store, and the `snapshots` table is an
//! index that can be rebuilt from snapshot objects.

use rusqlite::Connection;
use std::path::{Path, PathBuf};

/// Reinterprets the bits, so every u64 round-trips through [`from_sql_int`] (a snapshot's
/// timestamp is part of its hash) and values below 2^63 keep their order in SQL.
pub(crate) fn to_sql_int(v: u64) -> i64 {
    v.cast_signed()
}

/// Saturates; no real count comes near i64::MAX.
pub(crate) fn count_to_sql(n: usize) -> i64 {
    i64::try_from(n).unwrap_or(i64::MAX)
}

pub(crate) fn from_sql_int(v: i64) -> u64 {
    v.cast_unsigned()
}

/// Every row of a query at once, read by `f` into any collection (`Vec`, set, map).
pub(crate) trait QueryAll {
    fn query_all<C, T, P, F>(&self, sql: &str, params: P, f: F) -> rusqlite::Result<C>
    where
        C: FromIterator<T>,
        P: rusqlite::Params,
        F: FnMut(&rusqlite::Row<'_>) -> rusqlite::Result<T>;

    /// [`query_all`](Self::query_all) through the connection's statement cache, for queries run
    /// often.
    fn query_all_cached<C, T, P, F>(&self, sql: &str, params: P, f: F) -> rusqlite::Result<C>
    where
        C: FromIterator<T>,
        P: rusqlite::Params,
        F: FnMut(&rusqlite::Row<'_>) -> rusqlite::Result<T>;
}

impl QueryAll for Connection {
    fn query_all<C, T, P, F>(&self, sql: &str, params: P, f: F) -> rusqlite::Result<C>
    where
        C: FromIterator<T>,
        P: rusqlite::Params,
        F: FnMut(&rusqlite::Row<'_>) -> rusqlite::Result<T>,
    {
        self.prepare(sql)?.query_map(params, f)?.collect()
    }

    fn query_all_cached<C, T, P, F>(&self, sql: &str, params: P, f: F) -> rusqlite::Result<C>
    where
        C: FromIterator<T>,
        P: rusqlite::Params,
        F: FnMut(&rusqlite::Row<'_>) -> rusqlite::Result<T>,
    {
        self.prepare_cached(sql)?.query_map(params, f)?.collect()
    }
}

/// Append-only. Each entry migrates from version `index` to `index + 1`,
/// tracked in `PRAGMA user_version`. Never edit an entry that has shipped.
pub(crate) const MIGRATIONS: &[&str] = &[
    r"
CREATE TABLE projects (
    id                    INTEGER PRIMARY KEY,
    name                  TEXT NOT NULL UNIQUE,
    created_at            INTEGER NOT NULL,
    forked_from_project   INTEGER REFERENCES projects(id),
    forked_from_snapshot  TEXT
);

CREATE TABLE snapshots (
    id          TEXT PRIMARY KEY,
    project_id  INTEGER NOT NULL REFERENCES projects(id),
    manifest_id TEXT NOT NULL,
    author      TEXT NOT NULL,
    timestamp   INTEGER NOT NULL,
    message     TEXT NOT NULL
);

CREATE TABLE snapshot_parents (
    snapshot_id TEXT NOT NULL REFERENCES snapshots(id),
    parent_id   TEXT NOT NULL,
    ord         INTEGER NOT NULL,
    PRIMARY KEY (snapshot_id, ord)
);
CREATE INDEX snapshot_parents_parent ON snapshot_parents(parent_id);

CREATE TABLE lines (
    project_id            INTEGER NOT NULL REFERENCES projects(id),
    name                  TEXT NOT NULL,
    head_snapshot_id      TEXT REFERENCES snapshots(id),
    created_at            INTEGER NOT NULL,
    forked_from_snapshot  TEXT,
    PRIMARY KEY (project_id, name)
);

CREATE TABLE users (
    id            INTEGER PRIMARY KEY,
    name          TEXT NOT NULL UNIQUE,
    password_hash TEXT NOT NULL,
    created_at    INTEGER NOT NULL
);

CREATE TABLE sessions (
    token_hash TEXT PRIMARY KEY,
    user_id    INTEGER NOT NULL REFERENCES users(id),
    expires_at INTEGER NOT NULL
);

CREATE TABLE previews (
    content_hash TEXT NOT NULL,
    kind         TEXT NOT NULL,
    status       TEXT NOT NULL,
    path         TEXT,
    created_at   INTEGER NOT NULL,
    PRIMARY KEY (content_hash, kind)
);
",
    // v2: per-project ignore patterns, newline separated; NULL means the defaults.
    "ALTER TABLE projects ADD COLUMN ignore_patterns TEXT;",
    // v3: user roles and one-time invite links. An empty password_hash means "invited, not yet set up".
    r"
ALTER TABLE users ADD COLUMN role TEXT NOT NULL DEFAULT 'member';
UPDATE users SET role = 'admin';
CREATE TABLE invites (
    token_hash TEXT PRIMARY KEY,
    user_id    INTEGER NOT NULL REFERENCES users(id),
    expires_at INTEGER NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE INDEX invites_user ON invites(user_id);
",
    // v4: who can see which project. Admins implicitly have owner access to everything.
    r"
CREATE TABLE project_members (
    project_id INTEGER NOT NULL REFERENCES projects(id),
    user_id    INTEGER NOT NULL REFERENCES users(id),
    role       TEXT NOT NULL,
    PRIMARY KEY (project_id, user_id)
);
CREATE INDEX project_members_user ON project_members(user_id);
",
    // v5: API tokens for programs (the laptop client). Only a hash is stored; a token acts as
    // its user, like a session, but is revocable per device and does not come from a cookie.
    r"
CREATE TABLE api_tokens (
    id         INTEGER PRIMARY KEY,
    token_hash TEXT NOT NULL UNIQUE,
    user_id    INTEGER NOT NULL REFERENCES users(id),
    name       TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    last_used  INTEGER,
    expires_at INTEGER NOT NULL
);
CREATE INDEX api_tokens_user ON api_tokens(user_id);
",
    // v6: node-to-node trust. `projects.uid` is the identity of a project across nodes (names are
    // local and may differ); existing projects get a random one. `peers` are paired nodes,
    // identified by ed25519 public key; `peer_projects` is what each peer may read;
    // `peer_invites` are one-time pairing codes (only a hash is kept); `peer_nonces` makes a
    // signed request single-use for as long as its timestamp would still be accepted.
    r"
ALTER TABLE projects ADD COLUMN uid TEXT;
UPDATE projects SET uid = lower(hex(randomblob(16)));
CREATE UNIQUE INDEX projects_uid ON projects(uid);
CREATE TABLE peers (
    id         INTEGER PRIMARY KEY,
    name       TEXT NOT NULL UNIQUE,
    pubkey     TEXT NOT NULL UNIQUE,
    url        TEXT,
    created_at INTEGER NOT NULL,
    last_seen  INTEGER
);
CREATE TABLE peer_projects (
    peer_id    INTEGER NOT NULL REFERENCES peers(id) ON DELETE CASCADE,
    project_id INTEGER NOT NULL REFERENCES projects(id),
    PRIMARY KEY (peer_id, project_id)
);
CREATE TABLE peer_invites (
    code_hash  TEXT PRIMARY KEY,
    expires_at INTEGER NOT NULL
);
CREATE TABLE peer_nonces (
    peer_id INTEGER NOT NULL REFERENCES peers(id) ON DELETE CASCADE,
    nonce   TEXT NOT NULL,
    ts      INTEGER NOT NULL,
    PRIMARY KEY (peer_id, nonce)
);
",
    // v7: lines that mirror another node's line (named `main@bob`). `remote_peer` is that node's
    // public key, kept even if the peer is later unpaired so the line still reads as remote.
    // Only a pull moves such a line; local work never does, and it is never advertised onward.
    "ALTER TABLE lines ADD COLUMN remote_peer TEXT;",
    // v8: the name of the mirrored line on the other node (`main` for `main@bob`), so matching
    // a mirror to the local line of the same name never depends on parsing names.
    r"
ALTER TABLE lines ADD COLUMN remote_name TEXT;
UPDATE lines SET remote_name = substr(name, 1, length(name) - length(
    (SELECT p.name FROM peers p WHERE p.pubkey = lines.remote_peer)) - 1)
 WHERE remote_peer IS NOT NULL
   AND EXISTS (SELECT 1 FROM peers p WHERE p.pubkey = lines.remote_peer);
",
    // v9: detached signatures. A node signs the id of each snapshot it creates; the signature
    // lives here, beside (never inside) the snapshot, so no snapshot id ever changes. A snapshot
    // may carry several signatures (its creator's, kept when it travels through other nodes).
    r"
CREATE TABLE snapshot_sigs (
    snapshot_id TEXT NOT NULL,
    signer      TEXT NOT NULL,
    sig         TEXT NOT NULL,
    PRIMARY KEY (snapshot_id, signer)
);
",
    // v10: archiving. An archived project keeps all its history and objects but is hidden and
    // read-only everywhere until restored (NULL = active; otherwise the unix time it was archived).
    "ALTER TABLE projects ADD COLUMN archived_at INTEGER;",
    // v11: purging paths from a project's history rewrites snapshots, which gives them new ids.
    // `snapshot_aliases` remembers old -> new so a computer that last synced an old id is still
    // recognised; `history_purges` is an audit log of what was erased and when.
    r"
CREATE TABLE snapshot_aliases (
    old_id TEXT PRIMARY KEY,
    new_id TEXT NOT NULL
);
CREATE TABLE history_purges (
    id                  INTEGER PRIMARY KEY,
    project_name        TEXT NOT NULL,
    at                  INTEGER NOT NULL,
    paths               TEXT NOT NULL,
    versions_rewritten  INTEGER NOT NULL,
    objects_removed     INTEGER NOT NULL,
    bytes_freed         INTEGER NOT NULL
);
",
    // v12: waveforms now keep many more peaks (detail for short sounds, room to zoom on long
    // ones). Previews are a regenerable cache, so forget the old coarse waveforms; each one is
    // rebuilt the next time its file is viewed.
    "DELETE FROM previews WHERE kind = 'waveform';",
    // v13: passkeys (WebAuthn). Each credential stores only its public key material (the serialized
    // webauthn-rs `Passkey`, which also holds the signature counter); `cred_id` is the credential's
    // id (hex of its bytes) for uniqueness and lookup. `users.webauthn_handle` is a per-user UUID
    // that discoverable (usernameless) login maps back to a user; it is set when a user registers
    // their first passkey, so existing users keep NULL until then.
    r"
CREATE TABLE webauthn_credentials (
    id         INTEGER PRIMARY KEY,
    user_id    INTEGER NOT NULL REFERENCES users(id),
    cred_id    TEXT NOT NULL UNIQUE,
    passkey    TEXT NOT NULL,
    name       TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    last_used  INTEGER
);
CREATE INDEX webauthn_credentials_user ON webauthn_credentials(user_id);
ALTER TABLE users ADD COLUMN webauthn_handle TEXT;
",
    // v14: per-file metadata, keyed by (project, file content hash) so it follows the same file
    // across versions and lines. It lives beside the history, never in a manifest.
    // `file_labels`: one shared color per file, last write wins between nodes by
    // (updated_at, updated_node); a NULL color is a cleared label, kept so the clear syncs too.
    // `file_notes`: an append-only list; a note's text never changes, and deleting one blanks it
    // and sets `deleted_at` (a tombstone that also syncs). `user_id` is the local author, NULL
    // for notes that came from another node. `file_favorites`: per user, this node only.
    r"
CREATE TABLE file_labels (
    project_id   INTEGER NOT NULL REFERENCES projects(id),
    content_hash TEXT NOT NULL,
    color        TEXT,
    updated_at   INTEGER NOT NULL,
    updated_node TEXT NOT NULL,
    updated_by   TEXT NOT NULL,
    PRIMARY KEY (project_id, content_hash)
);
CREATE TABLE file_notes (
    project_id   INTEGER NOT NULL REFERENCES projects(id),
    id           TEXT NOT NULL,
    content_hash TEXT NOT NULL,
    author       TEXT NOT NULL,
    user_id      INTEGER REFERENCES users(id),
    node         TEXT NOT NULL,
    created_at   INTEGER NOT NULL,
    text         TEXT NOT NULL,
    deleted_at   INTEGER,
    PRIMARY KEY (project_id, id)
);
CREATE INDEX file_notes_hash ON file_notes(project_id, content_hash);
CREATE TABLE file_favorites (
    project_id   INTEGER NOT NULL REFERENCES projects(id),
    user_id      INTEGER NOT NULL REFERENCES users(id),
    content_hash TEXT NOT NULL,
    created_at   INTEGER NOT NULL,
    PRIMARY KEY (project_id, user_id, content_hash)
);
",
    // v15: per-user interface preferences (highlight color, theme) as key/value rows, so a new
    // preference needs no migration. This node only; they never sync. Values are validated by
    // `repo::prefs` before they are written, and an invalid row reads back as the default.
    r"
CREATE TABLE user_prefs (
    user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    key     TEXT NOT NULL,
    value   TEXT NOT NULL,
    PRIMARY KEY (user_id, key)
);
",
    // v16: one-time codes that sign a new device in as an existing user (hash only, like
    // `peer_invites`). Already applied on the live Mac Mini store by an earlier build; kept so
    // current builds still open it.
    r"
CREATE TABLE device_codes (
    code_hash  TEXT PRIMARY KEY,
    user_id    INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    expires_at INTEGER NOT NULL
);
",
    // v17: an optional cover picture per project. Only the dithered 1-bit PNG plate is kept (a few
    // tens of KB), never the original photo. Presentation only: not part of any snapshot and not a
    // GC root because it references no objects. Synced by pull: docs/sync.md, "Project pictures".
    r"
CREATE TABLE project_covers (
    project_id INTEGER PRIMARY KEY REFERENCES projects(id),
    plate      BLOB NOT NULL,
    updated_at INTEGER NOT NULL
);
",
    // v18: indexes for lookups that were full scans: a project's snapshots (purge, delete, fork
    // bookkeeping), lines by the snapshot they were forked from, expiring sessions, and the
    // timestamp prune that runs on every signed peer request. Pure additions.
    r"
CREATE INDEX snapshots_project ON snapshots(project_id);
CREATE INDEX lines_forked_from ON lines(forked_from_snapshot);
CREATE INDEX sessions_expires ON sessions(expires_at);
CREATE INDEX sessions_user ON sessions(user_id);
CREATE INDEX peer_nonces_ts ON peer_nonces(ts);
",
    // v19: admins no longer see every project implicitly. So that nothing becomes unreachable,
    // every project that has no owner yet is handed to all current admins; they can drop
    // themselves from it afterwards.
    r"
INSERT OR IGNORE INTO project_members (project_id, user_id, role)
SELECT p.id, u.id, 'owner' FROM projects p, users u
 WHERE u.role = 'admin'
   AND NOT EXISTS (SELECT 1 FROM project_members m WHERE m.project_id = p.id AND m.role = 'owner');
",
    // v20: who created (or forked) a project. That person always stays an owner: they can't be
    // demoted or removed. NULL (every project from before this) means nobody is pinned.
    r"
ALTER TABLE projects ADD COLUMN created_by INTEGER;
",
    // v21: pushing. `peer_push_grants` is what a peer may push *into* this node (the mirror of
    // `peer_projects`, which is what it may read). `peer_activity` remembers when this node last
    // fetched from, pushed to or received a push from a peer, per project, for the Nodes page.
    r"
CREATE TABLE peer_push_grants (
    peer_id    INTEGER NOT NULL REFERENCES peers(id) ON DELETE CASCADE,
    project_id INTEGER NOT NULL REFERENCES projects(id),
    PRIMARY KEY (peer_id, project_id)
);
CREATE TABLE peer_activity (
    peer_id    INTEGER NOT NULL REFERENCES peers(id) ON DELETE CASCADE,
    project_id INTEGER NOT NULL REFERENCES projects(id),
    kind       TEXT NOT NULL,
    at         INTEGER NOT NULL,
    PRIMARY KEY (peer_id, project_id, kind)
);
",
    // v22: profile pictures. One square PNG per user (see preview::avatar), never the original
    // photo. Presentation only: not part of any snapshot, not synced, not a GC root.
    r"
CREATE TABLE user_avatars (
    user_id    INTEGER PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
    png        BLOB NOT NULL,
    updated_at INTEGER NOT NULL
);
",
    // v23: per-user signing keys. Each account gets an ed25519 key whose secret is stored only
    // sealed under the account's password (`key_sealed`). `user_keys` lists every public key
    // this node knows, with this node's attestation that it belongs to this node. A snapshot can
    // carry its maker's signature beside the node's (in `snapshot_sigs`). `projects.owner_key`
    // is the owner's public key, so a remote delete can be checked against it.
    r"
ALTER TABLE users ADD COLUMN user_pubkey TEXT;
ALTER TABLE users ADD COLUMN key_sealed TEXT;
CREATE TABLE user_keys (
    pubkey     TEXT PRIMARY KEY,
    node_pubkey TEXT NOT NULL,
    attest_sig TEXT NOT NULL,
    user_id    INTEGER REFERENCES users(id) ON DELETE SET NULL,
    revoked_at INTEGER
);
ALTER TABLE projects ADD COLUMN owner_key TEXT;
",
    // v24: deleting a line moves its row here instead of dropping it, so it can be restored for a
    // while. Nothing else reads this table except the deleted-lines listing: snapshots stay in
    // `snapshots`, so gc keeps their objects whether or not any line (live or deleted) names them.
    r"
CREATE TABLE deleted_lines (
    project_id           INTEGER NOT NULL REFERENCES projects(id),
    name                 TEXT NOT NULL,
    head_snapshot_id     TEXT,
    created_at           INTEGER NOT NULL,
    forked_from_snapshot TEXT,
    deleted_at           INTEGER NOT NULL,
    deleted_by           TEXT NOT NULL,
    PRIMARY KEY (project_id, name)
);
",
    // v25: accounts another node vouches for. A person signs in at their home node, which signs
    // an assertion for this node; the account here is found by the home node's public key and the
    // account's id there, never by name. `password_hash` of such an account is a marker no
    // password matches. `peers.signin_allowed` is this node's admin letting that peer vouch.
    r"
ALTER TABLE users ADD COLUMN home_node TEXT;
ALTER TABLE users ADD COLUMN home_user INTEGER;
CREATE UNIQUE INDEX users_home ON users(home_node, home_user) WHERE home_node IS NOT NULL;
ALTER TABLE peers ADD COLUMN signin_allowed INTEGER NOT NULL DEFAULT 0;
",
    // v26: same-account nodes and carried access. `peers.kind` is 'same' (both nodes are one
    // person's) or 'other'; `peers.cloning` is the node admin's switch for the pairing (NULL means
    // the default for its kind: on for same, off for other). `project_members.via_peer` marks a
    // grant that came from that peer (its public key), so a pull only ever changes its own rows;
    // NULL is a grant made here. `project_member_claims` holds access for a person with no account
    // here yet, applied the first time they sign in through their home node. `peer_removals` is
    // what a pull saw the other node remove; nothing here is ever deleted because of it.
    r"
ALTER TABLE peers ADD COLUMN kind TEXT NOT NULL DEFAULT 'other';
ALTER TABLE peers ADD COLUMN cloning INTEGER;
ALTER TABLE project_members ADD COLUMN via_peer TEXT;
CREATE TABLE project_member_claims (
    project_id INTEGER NOT NULL REFERENCES projects(id),
    home_node  TEXT NOT NULL,
    home_user  INTEGER NOT NULL,
    name       TEXT NOT NULL,
    access     TEXT NOT NULL,
    via_peer   TEXT NOT NULL,
    PRIMARY KEY (project_id, home_node, home_user)
);
CREATE TABLE peer_removals (
    id         INTEGER PRIMARY KEY,
    peer_key   TEXT NOT NULL,
    project_id INTEGER NOT NULL REFERENCES projects(id),
    kind       TEXT NOT NULL,
    line       TEXT,
    old_head   TEXT,
    new_head   TEXT,
    seen_at    INTEGER NOT NULL,
    dismissed_at INTEGER
);
CREATE UNIQUE INDEX peer_removals_once ON peer_removals(peer_key, project_id, kind, COALESCE(line, ''), COALESCE(old_head, ''));
",
    // v27: post-quantum node identity (docs/crypto.md, "Node identity and binding"). `node_keys`
    // is every public key this node trusts for a peer, under the peer's name in `peers.pubkey`:
    // the Ed25519 key it paired with, and its ML-DSA key once it sends a binding, when that name
    // becomes its id. `user_keys` gains the ML-DSA half of a user's key and the attesting node's
    // ML-DSA signature.
    r"
CREATE TABLE node_keys (
    node      TEXT NOT NULL,
    pubkey    TEXT NOT NULL UNIQUE,
    pinned_at INTEGER NOT NULL,
    how       TEXT NOT NULL,
    PRIMARY KEY (node, pubkey)
);
INSERT INTO node_keys (node, pubkey, pinned_at, how) SELECT pubkey, pubkey, created_at, 'paired' FROM peers;
ALTER TABLE user_keys ADD COLUMN pq_pubkey TEXT;
ALTER TABLE user_keys ADD COLUMN attest_sig_pq TEXT;
",
    // Projects are no longer forked, only lines (docs/decisions/2026-12-06-no-project-forks.md).
    r"
ALTER TABLE projects DROP COLUMN forked_from_project;
ALTER TABLE projects DROP COLUMN forked_from_snapshot;
",
    // The relying party each passkey was made for: 'localhost' or the configured passkey_rp_id.
    // NULL rows predate it and count as 'localhost', the only kind most admins made.
    r"
ALTER TABLE webauthn_credentials ADD COLUMN rp_id TEXT;
",
    // Store layout features in use (docs/decisions/2026-12-13-store-clone-file-objects.md).
    // The version bump itself is the guard: a build from before file objects and extent pointers
    // stops at `TooNew` instead of reporting their chunks as missing.
    r"
CREATE TABLE store_features (
    name  TEXT PRIMARY KEY,
    since INTEGER NOT NULL
);
",
    // Each person's own folders on the project list: flat, a project in at most one of a
    // person's folders. This node only; they never sync (docs/spec.md, "Project folders").
    r"
CREATE TABLE project_folders (
    id         INTEGER PRIMARY KEY,
    user_id    INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    name       TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    UNIQUE (user_id, name)
);
CREATE TABLE project_folder_items (
    user_id    INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    project_id INTEGER NOT NULL REFERENCES projects(id),
    folder_id  INTEGER NOT NULL REFERENCES project_folders(id) ON DELETE CASCADE,
    PRIMARY KEY (user_id, project_id)
);
CREATE INDEX project_folder_items_folder ON project_folder_items(folder_id);
",
    // How many times a project's generated picture was asked to change (docs/spec.md, "Project
    // pictures"). Synced with the cover as one record: docs/sync.md, "Project pictures".
    r"
ALTER TABLE projects ADD COLUMN plate_roll INTEGER NOT NULL DEFAULT 0;
",
    // The picture record's version and last change (docs/sync.md, "Project pictures"). A picture
    // customised here starts ahead of one that never was.
    r"
ALTER TABLE projects ADD COLUMN picture_version INTEGER NOT NULL DEFAULT 1;
ALTER TABLE projects ADD COLUMN picture_changed_at INTEGER NOT NULL DEFAULT 0;
UPDATE projects SET
  picture_version = 1 + plate_roll + (EXISTS (SELECT 1 FROM project_covers c WHERE c.project_id = projects.id)),
  picture_changed_at = COALESCE((SELECT updated_at FROM project_covers c WHERE c.project_id = projects.id), 0);
",
    // How many times each file was played on this node, per file content. Deliberately no user
    // column: it can't become a record of who listened. This node only; never synced.
    r"
CREATE TABLE file_listens (
    project_id   INTEGER NOT NULL REFERENCES projects(id),
    content_hash TEXT NOT NULL,
    count        INTEGER NOT NULL,
    updated_at   INTEGER NOT NULL,
    PRIMARY KEY (project_id, content_hash)
);
",
    // Public share links (docs/decisions/2026-12-19-share-links.md): one fixed version, a password
    // and a required expiry. Only the hash of the token is kept. `projects.share_links` is the
    // owner's switch, off by default. This node only; never synced.
    r"
CREATE TABLE share_links (
    id             INTEGER PRIMARY KEY,
    project_id     INTEGER NOT NULL REFERENCES projects(id),
    token_hash     TEXT NOT NULL UNIQUE,
    path           TEXT,
    snapshot_id    TEXT NOT NULL,
    password_hash  TEXT NOT NULL,
    expires_at     INTEGER NOT NULL,
    allow_download INTEGER NOT NULL,
    created_by     TEXT NOT NULL,
    created_at     INTEGER NOT NULL,
    revoked_at     INTEGER
);
CREATE INDEX share_links_project ON share_links(project_id);
ALTER TABLE projects ADD COLUMN share_links INTEGER NOT NULL DEFAULT 0;
",
    // Timestamped comments on a track are notes with a place: `at_ms` (NULL for an ordinary note)
    // and, for a reply, `parent_id` (the top-level comment; one level only, kept by `repo::filemeta`).
    // Same tombstones and the same pull as notes: docs/sync.md, "Labels and notes".
    r"
ALTER TABLE file_notes ADD COLUMN at_ms INTEGER;
ALTER TABLE file_notes ADD COLUMN parent_id TEXT;
",
];

#[derive(Debug)]
pub enum DbError {
    Sqlite(rusqlite::Error),
    TooNew {
        found: usize,
        supported: usize,
    },
    /// The copy kept before an upgrade could not be written, so nothing was upgraded.
    Copy(std::io::Error),
}

impl std::fmt::Display for DbError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Sqlite(e) => write!(f, "database error: {e}"),
            Self::Copy(e) => write!(
                f,
                "could not keep a copy of meta.db before upgrading it, so nothing was changed: {e}"
            ),
            Self::TooNew { found, supported } => write!(
                f,
                "meta.db is schema version {found} but this build supports up to {supported}; upgrade stemma"
            ),
        }
    }
}

impl std::error::Error for DbError {}

impl From<rusqlite::Error> for DbError {
    fn from(e: rusqlite::Error) -> Self {
        Self::Sqlite(e)
    }
}

/// Opens (creating if absent) and migrates the database.
pub fn open(path: &Path) -> Result<Connection, DbError> {
    let mut conn = Connection::open(path)?;
    owner_only(path);
    // WAL + NORMAL (owner-approved): a yanked drive loses at most the last few commits, never
    // corrupts. Object files are fsynced separately. `checkpoint_fullfsync`: on a Mac a plain
    // fsync may stay in the drive's cache, and a checkpoint reordered there can corrupt.
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA synchronous = NORMAL;
         PRAGMA foreign_keys = ON;
         PRAGMA busy_timeout = 5000;
         PRAGMA cache_size = -32768;
         PRAGMA temp_store = MEMORY;
         PRAGMA mmap_size = 134217728;
         PRAGMA checkpoint_fullfsync = 1;",
    )?;
    migrate(&mut conn)?;
    // A transaction that reads first and writes later would fail at once, without waiting, when
    // another process (the command line beside the server) wrote in between.
    conn.set_transaction_behavior(rusqlite::TransactionBehavior::Immediate);
    Ok(conn)
}

/// It holds password and token hashes. The folder is owner-only already; this also covers a
/// database copied in from elsewhere. SQLite gives `-wal`/`-shm` the database's mode when it makes
/// them; ones already there are set too. Best effort: some volumes ignore modes.
fn owner_only(db: &Path) {
    let paths = ["", "-wal", "-shm"].map(|suffix| {
        let mut name = db.as_os_str().to_owned();
        name.push(suffix);
        std::path::PathBuf::from(name)
    });
    for p in paths.iter().filter(|p| p.exists()) {
        #[cfg(unix)]
        let _ = crate::platform::set_mode(p, 0o600);
        #[cfg(not(unix))]
        let _ = crate::platform::restrict_to_owner(p);
    }
}

/// Read-only; the database must already be set up by [`open`].
pub fn open_reader(path: &Path) -> Result<Connection, DbError> {
    let conn = Connection::open(path)?;
    conn.execute_batch(
        "PRAGMA foreign_keys = ON;
         PRAGMA busy_timeout = 5000;
         PRAGMA cache_size = -8192;
         PRAGMA temp_store = MEMORY;
         PRAGMA mmap_size = 134217728;
         PRAGMA query_only = ON;",
    )?;
    Ok(conn)
}

/// How many pre-migration copies are kept beside `meta.db`.
const KEEP_PRE_MIGRATION: usize = 2;

/// Before a new build changes an existing database, a copy of it as it was:
/// `meta.db.pre-v<version>`, a whole database (`VACUUM INTO`). The oldest go past
/// [`KEEP_PRE_MIGRATION`]. A database with no file (in memory) is not copied.
fn keep_copy_before_migrating(conn: &Connection, version: usize) -> Result<(), DbError> {
    let Some(path) = conn.path().filter(|p| !p.is_empty()).map(PathBuf::from) else {
        return Ok(());
    };
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let copy = path.with_file_name(format!("{name}.pre-v{version}"));
    if !copy.exists() {
        // Under another name until it is whole: a copy cut short must not pass for one.
        let part = path.with_file_name(format!("{name}.part-v{version}"));
        match std::fs::remove_file(&part) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(DbError::Copy(e)),
            _ => {}
        }
        conn.execute("VACUUM INTO ?1", [part.to_string_lossy()])?;
        owner_only(&part);
        std::fs::OpenOptions::new()
            .write(true)
            .open(&part)
            .and_then(|f| f.sync_all())
            .and_then(|()| std::fs::rename(&part, &copy))
            .map_err(DbError::Copy)?;
    }
    let Some(dir) = path.parent() else {
        return Ok(());
    };
    let prefix = format!("{name}.pre-v");
    let mut copies: Vec<(usize, PathBuf)> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let v = e
                .file_name()
                .to_str()?
                .strip_prefix(&prefix)?
                .parse()
                .ok()?;
            Some((v, e.path()))
        })
        .collect();
    copies.sort();
    let surplus = copies.len().saturating_sub(KEEP_PRE_MIGRATION);
    for (_, old) in copies.into_iter().take(surplus) {
        // Only our own copies, named as above, ever go.
        let _ = std::fs::remove_file(old);
    }
    Ok(())
}

fn migrate(conn: &mut Connection) -> Result<(), DbError> {
    // SQLite keeps the version as a 32-bit integer; rusqlite no longer converts to `usize`.
    let current: u32 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
    let current = current as usize;
    if current > MIGRATIONS.len() {
        return Err(DbError::TooNew {
            found: current,
            supported: MIGRATIONS.len(),
        });
    }
    if current > 0 && current < MIGRATIONS.len() {
        keep_copy_before_migrating(conn, current)?;
    }
    for (i, sql) in MIGRATIONS.iter().enumerate().skip(current) {
        let tx = conn.transaction()?;
        tx.execute_batch(sql)?;
        tx.pragma_update(None, "user_version", count_to_sql(i + 1))?;
        tx.commit()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_copy_is_kept_before_migrating_and_only_the_last_two_stay() {
        let dir = tempfile::TempDir::new().unwrap();
        let db = dir.path().join("meta.db");
        let conn = super::open(&db).unwrap();
        // Something that is not ours, with a similar name, is never touched.
        std::fs::write(dir.path().join("meta.db.pre-vX"), b"mine").unwrap();
        for v in [3, 4, 5] {
            super::keep_copy_before_migrating(&conn, v).unwrap();
        }
        let mut names: Vec<String> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .filter(|n| n.contains(".pre-v"))
            .collect();
        names.sort();
        assert_eq!(
            names,
            ["meta.db.pre-v4", "meta.db.pre-v5", "meta.db.pre-vX"]
        );
        // The copy is a whole database at the version it was.
        let copy = rusqlite::Connection::open(dir.path().join("meta.db.pre-v5")).unwrap();
        let v: u32 = copy
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap();
        assert_eq!(v as usize, super::MIGRATIONS.len());
    }

    #[test]
    fn a_copy_cut_short_is_made_again_not_taken_for_a_whole_one() {
        let dir = tempfile::TempDir::new().unwrap();
        let conn = super::open(&dir.path().join("meta.db")).unwrap();
        let part = dir.path().join("meta.db.part-v5");
        std::fs::write(&part, b"half").unwrap();
        super::keep_copy_before_migrating(&conn, 5).unwrap();
        assert!(!part.exists());
        let copy = rusqlite::Connection::open(dir.path().join("meta.db.pre-v5")).unwrap();
        copy.query_row("SELECT COUNT(*) FROM projects", [], |r| r.get::<_, i64>(0))
            .unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn the_database_is_readable_by_its_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::TempDir::new().unwrap();
        let db = dir.path().join("meta.db");
        std::fs::write(&db, b"").unwrap();
        crate::platform::set_mode(&db, 0o644).unwrap();
        let conn = super::open(&db).unwrap();
        conn.execute_batch("CREATE TABLE t (x); INSERT INTO t VALUES (1);")
            .unwrap();
        for p in [db.clone(), dir.path().join("meta.db-wal")] {
            let mode = std::fs::metadata(&p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "{}", p.display());
        }
    }

    use super::*;

    /// RUSTSEC-2026-0459 (uninitialized memory with a WAL of another page size). Fails offline
    /// if the bundled SQLite is ever rolled back.
    #[test]
    fn the_bundled_sqlite_has_the_wal_page_size_fix() {
        assert!(
            rusqlite::version_number() >= 3_054_000,
            "bundled SQLite is {}, need 3.54.0 or later",
            rusqlite::version()
        );
    }

    /// The start of each shipped migration's hash. A store that ran an entry never runs it again,
    /// so editing one leaves old and new stores with different schemas under the same version.
    /// When a migration ships, add its hash here; never change one that is here.
    const SHIPPED: &[&str] = &[
        "1f7e8341434d73ea",
        "e345c60931e6ad98",
        "0d83d8ab939a895f",
        "944f295b90257165",
        "7f54e969e0926e18",
        "ef03e3e5e08a6c43",
        "f5f02cb09d6b59d1",
        "a9d11774cd05383c",
        "73c4f27748490db6",
        "0478a93f244b1035",
        "f69ccf051669dd6a",
        "f416b18f5eeb6ab8",
        "db2d21333695981b",
        "04b38a13c70d45d4",
        "2b604ad188dd11e4",
        "d94c7815ceae35dc",
        "3a3274ff1b312af3",
        "06493f8b75c77a32",
        "6a94f4516e556092",
        "94973a75a9f74277",
        "55193b29d0e360e9",
        "d5b3bb486b375e25",
        "4103f5135b6d29d5",
        "c932e7d610c39f20",
        "d418e28acd05b5c7",
        "20a7a622563a15fe",
    ];

    #[test]
    fn shipped_migrations_are_never_edited() {
        assert!(
            MIGRATIONS.len() >= SHIPPED.len(),
            "a shipped migration was removed"
        );
        for (i, (sql, want)) in MIGRATIONS.iter().zip(SHIPPED).enumerate() {
            let got = &blake3::hash(sql.as_bytes()).to_hex()[..16];
            assert_eq!(
                got, *want,
                "migration {i} has shipped and must not be edited"
            );
        }
    }

    #[test]
    fn migrates_fresh_db_and_is_reopenable() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("meta.db");
        drop(open(&path).unwrap());
        let conn = open(&path).unwrap();
        let v: u32 = conn
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap();
        assert_eq!(v as usize, MIGRATIONS.len());
        let mode: String = conn
            .pragma_query_value(None, "journal_mode", |r| r.get(0))
            .unwrap();
        assert_eq!(mode, "wal");
    }

    #[test]
    fn a_store_from_before_file_objects_gains_store_features_and_keeps_a_copy() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("meta.db");
        // The migration that adds `store_features`.
        let before = 25;
        {
            let conn = rusqlite::Connection::open(&path).unwrap();
            for sql in &MIGRATIONS[..before] {
                conn.execute_batch(sql).unwrap();
            }
            conn.pragma_update(None, "user_version", count_to_sql(before))
                .unwrap();
            conn.execute(
                "INSERT INTO projects (name, created_at) VALUES ('kept', 1)",
                [],
            )
            .unwrap();
        }
        let conn = open(&path).unwrap();
        let features: i64 = conn
            .query_row("SELECT count(*) FROM store_features", [], |r| r.get(0))
            .unwrap();
        assert_eq!(features, 0, "nothing is recorded until a clone is stored");
        let kept: String = conn
            .query_row("SELECT name FROM projects", [], |r| r.get(0))
            .unwrap();
        assert_eq!(kept, "kept");
        assert!(dir.path().join(format!("meta.db.pre-v{before}")).exists());
    }

    #[test]
    fn refuses_newer_schema() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("meta.db");
        let conn = open(&path).unwrap();
        conn.pragma_update(None, "user_version", 99).unwrap();
        drop(conn);
        assert!(matches!(
            open(&path),
            Err(DbError::TooNew { found: 99, .. })
        ));
    }

    #[test]
    fn v12_forgets_old_waveforms_but_keeps_other_previews() {
        let dir = tempfile::tempdir().unwrap();
        let conn = Connection::open(dir.path().join("meta.db")).unwrap();
        for sql in &MIGRATIONS[..11] {
            conn.execute_batch(sql).unwrap();
        }
        conn.pragma_update(None, "user_version", 11).unwrap();
        for kind in ["waveform", "thumb256", "meta"] {
            conn.execute(
                "INSERT INTO previews (content_hash, kind, status, path, created_at) VALUES ('ab', ?1, 'ready', 'x', 1)",
                [kind],
            )
            .unwrap();
        }
        drop(conn);
        let conn = open(&dir.path().join("meta.db")).unwrap();
        let kinds: Vec<String> = conn
            .prepare("SELECT kind FROM previews ORDER BY kind")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(kinds, ["meta", "thumb256"]);
    }

    #[test]
    fn a_customised_picture_starts_ahead_of_a_default_one() {
        let dir = tempfile::tempdir().unwrap();
        let mut conn = Connection::open(dir.path().join("meta.db")).unwrap();
        let before = MIGRATIONS
            .iter()
            .position(|m| m.contains("ADD COLUMN picture_version"))
            .unwrap();
        for sql in &MIGRATIONS[..before] {
            conn.execute_batch(sql).unwrap();
        }
        conn.pragma_update(None, "user_version", count_to_sql(before))
            .unwrap();
        conn.execute_batch(
            "INSERT INTO projects (id, name, created_at, plate_roll) VALUES (1, 'custom', 1, 2);
             INSERT INTO projects (id, name, created_at) VALUES (2, 'plain', 1);
             INSERT INTO projects (id, name, created_at, plate_roll) VALUES (3, 'rolled', 1, 1);
             INSERT INTO project_covers (project_id, plate, updated_at) VALUES (1, x'89', 1700);",
        )
        .unwrap();
        migrate(&mut conn).unwrap();
        let rows: Vec<(i64, i64, i64)> = conn
            .prepare("SELECT id, picture_version, picture_changed_at FROM projects ORDER BY id")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(rows, [(1, 4, 1700), (2, 1, 0), (3, 2, 0)]);
    }

    #[test]
    fn v6_gives_existing_projects_distinct_uids() {
        let dir = tempfile::tempdir().unwrap();
        let mut conn = Connection::open(dir.path().join("meta.db")).unwrap();
        for sql in &MIGRATIONS[..5] {
            conn.execute_batch(sql).unwrap();
        }
        conn.pragma_update(None, "user_version", 5).unwrap();
        for n in ["a", "b", "c"] {
            conn.execute(
                "INSERT INTO projects (name, created_at) VALUES (?1, 1)",
                [n],
            )
            .unwrap();
        }
        migrate(&mut conn).unwrap();
        let uids: std::collections::HashSet<String> = conn
            .prepare("SELECT uid FROM projects")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(uids.len(), 3);
        assert!(uids.iter().all(|u| u.len() == 32));
    }
}
