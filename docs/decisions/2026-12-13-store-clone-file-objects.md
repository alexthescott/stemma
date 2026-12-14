# Big files are stored as copy-on-write clones where the file system allows

## Context

A store on the same disk as the working folders doubled the space a project took: every byte was
copied into loose chunks under `objects/`. Copy-on-write file systems can clone a file for free:
the clone shares the original's disk blocks until either side changes, and a change to one never
reaches the other. The owner asked for this to work on macOS, Linux and Windows (2026-12-13), for
both `stemma snapshot --dir` and linked folders synced from the node's own computer.

## Decision

### Where a clone lives: in the store, not in the manifest

- Object identity (spec §4) does not change. Manifests, chunk ids, `file_hash`, snapshot ids,
  signatures and the peer protocol are byte for byte what they were, and a version stored with
  clones has the same id as the same folder stored as chunks (pinned by
  `repo::clone_tests::a_cloned_snapshot_is_the_same_version_as_a_copied_one`).
- A **file object** `files/ab/<file_hash>` is a clone of a whole file. Its name is
  `blake3(its bytes)`, like any object.
- An **extent pointer** `extents/ab/<chunk_id>` says the chunk is the range
  `[offset, offset+len)` of a file object. It is 64 bytes: `stemma-extent-1\n`, the file object's
  32-byte hash, then offset and length as little-endian u64 (`store/extent.rs`, pinned by a
  test). Every `BlobStore` read (`has`, `get`, `get_range`, `stat`, `list`) looks for a loose chunk
  first and then for a pointer, so callers, peers and previews see the same ids either way.
- The pointers live in the store, not in `meta.db`. Every place that opens a `LooseFileStore` sees
  them without rewiring, the store layer stays below the database layer (`tests/it/layers.rs`),
  they are written like objects (`tmp/`, fsync, rename) and `verify` can check each one against
  its chunk id. A pointer costs one small file per chunk of a cloned file.

### Storing a clone

1. Only files of at least `MAX_CHUNK` (4 MiB) are tried. Smaller ones stay plain chunks.
2. The file is cloned into `tmp/`, its modified time set to now (it starts gc's grace period) and
   fsynced. Then the **clone** is chunked and hashed, so a file still being written cannot change
   under the reader. Reading the live file, as before, could.
3. The clone is made read-only (Unix) and renamed to `files/`. If that file object exists
   already, the new clone is dropped and the old one's age refreshed.
4. A pointer is queued for each chunk the store does not already hold. A chunk that is already
   loose, or already a pointer, stays as it is. Pointers are durable at the next `sync_barrier`,
   before any manifest names them.
5. A file system that cannot clone (or a folder on another volume) gives `None`, and the file is
   read into chunks exactly as before. Never a hard link or a symlink: an edit to the folder would
   then change history.

`clone_files = false` in `config.toml` turns this off: every file is a separate copy, as before.

### Platforms (`platform/clone.rs`)

| OS | can clone | how |
|---|---|---|
| macOS | APFS | `clonefile` (no-follow) |
| Linux | btrfs, XFS with reflink, bcachefs, ZFS 2.2+ | `ioctl(FICLONE)` |
| Windows | ReFS, Windows 11 Dev Drive | `FSCTL_DUPLICATE_EXTENTS_TO_FILE`, after the volume reports `FILE_SUPPORTS_BLOCK_REFCOUNTING`; the destination is sized first, sparse and integrity settings copied, and regions are whole clusters |

ext4, NTFS, HFS+, exFAT and FAT cannot clone. A store there behaves exactly as before.
`STEMMA_NO_CLONES` makes every clone report "not here" (tests of the chunk path).

**Plain NTFS** was researched (2026-12-13) and has no safe way to share blocks:

- NTFS has no block cloning in any Windows release. Microsoft added it only to ReFS and Dev Drive.
- Data Deduplication and Single Instance Store are Server-only.
- ProjFS and the Cloud Files API write a file's bytes to disk once it is read.
- A WinFsp copy-up overlay (Unity Version Control's dynamic workspaces) needs a driver installed
  and puts a user-mode process in every audio read.
- Plain hard links (pnpm, uv, git-annex `thin`) let an in-place edit change history.

The best candidate found is DVC's model: hard links protected by an ACL that denies writing,
with an explicit "unlock for editing" action. It changes how files in the person's folder
behave, so it is left as an open owner decision (`docs/ideas.md`), pending a test of which DAWs
write into existing audio files.

Dev Drive is the documented route on Windows (`docs/install.md`, "Sharing disk space"). Its limits:

- it needs administrator rights and 50 GB to create;
- it is not supported on removable drives;
- it cannot be C:.

### Linked folders on the node's own computer

The sync client sends bytes over HTTP, even to a node on the same computer, so the node never had
a path to clone from. Letting a client name a path for the node to read would let any signed-in
account read whatever files the node's OS user can. Instead the handoff goes the other way:

1. The client asks for a **drop slot** (`POST /api/uploads/{id}/drop {path, size}`). Only a
   request from this computer, straight to this server (`locality::is_local`: a loopback peer, a
   loopback `Host`, no proxy headers), gets one, and only for a file of at least 4 MiB. The server
   names the slot: `tmp/drop-<random>.clone`.
2. The client clones its file to that path. If the clone fails (another volume, a file system
   that cannot clone, a store this account cannot write to), it sends the bytes as before for
   the rest of the sync.
3. The client finishes the slot (`POST /api/uploads/{id}/drop/{slot} {file_hash, size}`). The
   server takes only the slot's own path, refuses anything but a regular file of the stated size
   (a symlink is never followed), and clones it again into the store, which gives an independent
   file even if the client put a hard link there. It hashes the clone and refuses with `409` if
   the hash differs from the client's: the file changed after the client hashed it, the same rule
   as for sent files. The slot is removed when used, when the upload ends, or at startup.

Writing into the slot needs write access to the node's own `tmp/`, which only the node's own OS
user has. That is already enough to read the store directly, so the slot gives no account more
than it had.

**The way down** works the same in reverse:

1. For a file of at least 4 MiB, the client asks
   `POST /api/projects/{p}/clone-out {ref, path}`. The same "this computer only" rule applies,
   and the same read access as a download.
2. The server clones its own file object to `tmp/out-<random>.clone` and replies with that path.
   If it keeps no clone of the file, it answers `404` and the client downloads as before.
3. The client clones that path into its own temporary file beside the destination, then says
   `DELETE /api/clone-out/{slot}`. The server also removes lent clones after 10 minutes and at
   startup.
4. The client checks the size and hash exactly as it checks a download. Anything wrong and the
   clone is removed and the file downloaded.

`stemma checkout` clones straight from `files/` when the destination is on the same drive, and
still hashes every restored file.

### Freeing, checking and copying

- **gc**: a pointer is an ordinary object to the gc plan. After deleting, `gc_execute` (and a
  purge or a permanent project delete) calls `release_unused(grace)`, which removes file objects
  that no pointer names and that are older than the grace period. A clone being stored has a
  fresh modified time, so a concurrent gc never takes it.
- **verify** rehashes every chunk through `get`, so a damaged clone shows as damaged chunks.
  `--repair` moves the pointer aside (`<id>.extent`) and the file object as well when its own
  bytes no longer match its name (`<hash>.file`), so the next snapshot or sync can store the file
  again. Nothing is deleted.
- **backup** copies a chunk held in a clone as an ordinary loose chunk. A backup is a real second
  copy on another drive and never shares blocks.
- **Storage reports and the limit** count logical bytes, so a cloned file counts in full. That
  errs toward refusing too early, never toward overfilling the drive. Measuring the bytes really
  shared is not portable. `stemma status --json` reports `shares_space` when any file object
  exists.

### Reclaiming space

A store made before this change, or with `clone_files = false`, keeps separate copies. The
command `stemma share-space --dir <folder>` turns those copies into clones of a folder that still
holds the same content:

- It looks only at big files (4 MiB and up) whose whole-file hash some stored version holds. A
  file changed since then is left alone. It never follows symlinks and never enters the data
  directory.
- **It is a dry run unless given `--yes`.** The dry run only reads, and reports how many loose
  copies and bytes it would free.
- With `--yes`, for each matching file:
  1. The file is cloned and the clone hashed, as for a snapshot.
  2. A pointer is written for each of its chunks that is held loose, and all pointers are made
     durable.
  3. Each pointer is read back, and the loose chunk is deleted only if the bytes hash to its id.
     A crash leaves both copies, never neither, and the next run finishes the job.
- It takes the store's exclusive lock (no server running), as `gc` does.
- The chunk ids do not change, so every version, peer and backup is untouched. A loose chunk
  that other files also used is served from the pointer from then on.

### Database

One append-only migration adds `store_features(name, since)`. A snapshot or handoff that stores
a clone records `file_objects` there. The version bump is what matters: a build from before this
change stops at `meta.db is schema version N…; upgrade stemma` instead of reporting cloned chunks
as missing. `meta.db.pre-v<N>` is kept as with every migration. Existing stores need no
conversion: they simply have no `files/` or `extents/` yet.

## Consequences

- On one disk, a clone shares blocks with the working file. A damaged block damages both, and
  there is no second physical copy on that disk (`stemma backup` or a second node is the second
  copy). `clone_files = false` gives a separate copy for anyone who wants one.
- Finder, Explorer and `du` count a clone at full size although free space does not drop.
- The live Mac Mini store is on a separate USB volume, so it never clones; this helps stores on
  the same volume as the work.
- Not built yet (`docs/ideas.md`):
  - NTFS protected hard links;
  - "online-only" archived projects through the Cloud Files API.
- The Windows path was compiled and reviewed, but not yet run on a real ReFS or Dev Drive volume
  (see `docs/known-bugs.md`).

## Affected files

- `src/platform/clone.rs`: `clone_file`, `Cloned`, `DISABLE_ENV`
- `src/store/extent.rs`, `src/store/loose.rs` (`ingest_clone`, `release_unused`, `locate`),
  `src/store/mod.rs` (`BlobStore::ingest_clone`, `BlobStore::release_unused`)
- `src/ingest/mod.rs`: `store_files`
- `src/server/upload/drop.rs` (also `clone_out`), `src/client/upload.rs` (`hand_over`),
  `src/client/down/transfer.rs` (`cloned_in`, `HttpSource::clone_into`), `src/net/http.rs`
  (`targets_this_computer`), `src/repo/checkout.rs`, `BlobStore::clone_out`
- `src/repo/gc.rs`, `purge.rs`, `delete.rs`, `verify.rs` (`quarantine`), `backup.rs`
  (`copy_extent`), `datadir.rs` (`clone_files`), `src/db/mod.rs` (migration)
- `src/client/status.rs` (`shares_space`), `src/cli/store_cmds.rs` (snapshot report,
  `share_space_command`), `src/repo/share.rs`, `LooseFileStore::share_space_with`
