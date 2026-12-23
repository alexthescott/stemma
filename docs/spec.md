# Stemma design spec

The original design. Section numbers are the ones the code and other docs cite (`docs/spec.md §8`).

Sections 4, 5 and 8 are file-format and cross-platform commitments: treat changes to them as hard to reverse, and ask the owner first. Much of what this calls Phase 2 and 3 has since been built; `CLAUDE.md` says what is in scope today.

## 1. What we're building
 
A self-hostable, cross-platform **collaborative file hub for creatives** (musicians first, visual artists second). One binary runs on macOS, Linux and Windows, stores files in a **content-addressed, versioned store**, and serves a **web UI** for browsing, previewing and versioning.
 
The headline features:
 
1. **Great media presentation in the browser.** Audio gets a waveform player. Images get thumbnails, a gallery and a proper viewer. Everything else gets a plain file list and a download button.
2. **Version history as a DAG** (like git, but for big binaries and non-programmers).
3. **Forking is a first-class, nearly free operation.** Take any version of a project, fork it, and continue in a new direction. No data is copied.
4. **Self-hostable, and eventually peer-to-peer.** Anyone can run their own node. Nodes reconcile history and files with each other. (Sync is Phase 2. Design for it now, don't build it yet.)
### Owner context (who we're building for)
 
- The owner is a working musician. Typical projects are DAW sessions (Ableton, Logic, Reaper, etc.): a folder with a project file plus gigabytes of audio samples, stems, bounces, plus artwork.
- First deployment target: a **Mac Mini** with a **~1 TB USB drive** as the data store.
- Later: a cheap cloud node (small VM, with chunk storage possibly in S3-compatible object storage such as Backblaze B2 or Cloudflare R2), plus friends running their own nodes.
- Collaboration in v1 is small and trusted (a handful of people), not public-internet scale.

## 2. Non-goals (for now)
 
- No real-time co-editing. Files are versioned snapshots, not live documents.
- No DAW plugin or DAW-project parsing or path rewriting (note it as a known problem, see §9, but do not solve it yet).
- No multi-node sync, user permissions, comments, or public share links in Phase 1. (Share links came later: password and expiry required, `docs/decisions/2026-12-19-share-links.md`.)
- No video transcoding (video files are stored and downloadable, with a generic icon). Taking the sound out of a video is allowed: see §6a.
- No cloud-specific code. Keep the blob store behind a trait so S3-compatible backends can be added later.
- No telemetry, analytics, or network calls home. Ever.

## 3. Technology decisions (made, but flag if you disagree and say why)
 
| Concern | Choice |
|---|---|
| Language | **Rust** (stable). Single static-ish binary, strong cross-compilation story, and the best libraries for hashing, chunking and P2P (BLAKE3, iroh) |
| Async runtime / web | `tokio` + `axum` |
| Metadata DB | **SQLite** via `rusqlite` (bundled feature), WAL mode |
| Hashing | **BLAKE3** (`blake3` crate) |
| Chunking | Content-defined chunking via `fastcdc` crate |
| CLI | `clap` (derive) |
| Auth | `argon2` password hashing, cookie sessions (secure random tokens stored hashed in SQLite) |
| Images | `image` crate for thumbnails (JPEG/PNG/WebP/GIF). Other formats (HEIC, RAW, TIFF edge cases) are best-effort via ffmpeg, else generic icon |
| Audio/video probing, waveforms | Shell out to **`ffmpeg` / `ffprobe`**. Detect at startup. If missing, degrade gracefully (no previews, show a banner in the UI), never crash |
| Frontend | Plain HTML + CSS + **TypeScript** (ES modules, no framework, no bundler, no runtime dependencies), embedded into the binary with `rust-embed`. `tsc` is the only dev dependency: it compiles `src/web/ts/*.ts` to `src/web/assets/*.js`, and the output is committed so `cargo build` never needs Node. Types must stay erasable (`erasableSyntaxOnly`) |
| Logging | `tracing` + `tracing-subscriber` |
| Tests | built-in `cargo test`, plus `tempfile` for filesystem tests |
 
Add new dependencies deliberately. Prefer the standard library when it's reasonable, and justify each new crate in the commit message.

## 4. Core concepts and data model
 
Everything in the store is identified by a **BLAKE3 hash (32 bytes, hex-encoded)**.
 
### 4.1 Objects (content-addressed, immutable)
 
- A chunk is the raw bytes of a slice of a file. `id = blake3(bytes)`.
  - Chunking parameters (initial, make them config constants): min 256 KiB, avg 1 MiB, max 4 MiB.
  - Small files (< min chunk) are a single chunk.
- A manifest is the complete file listing of one version, as a sorted list of entries:
  `{ path, size, executable: bool, file_hash, chunks: [chunk_id, ...] }`
  where `file_hash = blake3(entire file contents)`. Entries are sorted by normalized path. `id = blake3(canonical_encoding(manifest))`.
- A snapshot (a "version") is `{ format_version, manifest_id, parents: [snapshot_id, ...], author, timestamp, message }`. `id = blake3(canonical_encoding(snapshot))`.
  - `parents` is a list: 0 for the first version, 1 normally, 2+ reserved for future merges.
  - Include a `format_version` field and leave room for `signature` and `author_pubkey` later (Phase 2 adds ed25519 signing). Phase 1 `author` is a plain display name.
**Canonical encoding is critical**: identical logical content must always produce identical bytes and therefore identical hashes. Pick one scheme (sorted-key JSON with no whitespace, or deterministic CBOR), document it in `docs/encoding.md`, and add **golden tests** with hard-coded expected hashes so accidental changes break CI.
 
File mtime, permissions beyond the executable bit, and ownership are **not** part of object identity.
 
### 4.2 Mutable metadata (SQLite)
 
- `projects(id, name, created_at, ...)`
- `snapshots(id, project_id, manifest_id, author, timestamp, message)` and `snapshot_parents(snapshot_id, parent_id, ord)`
- `lines(project_id, name, head_snapshot_id, created_at, forked_from_snapshot NULL)`. A **line** is a named head (like a git branch). Every project starts with a line called `main`.
- `users(id, name, password_hash, created_at)`, `sessions(token_hash, user_id, expires_at)`
- `previews(content_hash, kind, status, path, created_at)`. Derived-data cache (see §6).
- `project_folders(id, user_id, name, created_at)` and `project_folder_items(user_id, project_id, folder_id)`: see "Project folders" below.

#### Project folders

Each person can sort the project list into folders of their own. They are flat (no folder inside a folder), and a project sits in at most one of a person's folders, or loose at the top. Nobody else sees them: another member of the same project sees it wherever they put it. They live on this node only and never sync to another node, and a folder never changes a project, its members or its files; deleting a folder puts its projects back at the top. Folder names are 1-64 characters, unique per person; at most 200 folders each. Another person's folder answers as not found. When two accounts become one, their folders join (same names merge, and the surviving account's own placement wins); removing a person or deleting a project removes their rows.

#### Project pictures

A project with no cover photo shows a generated 1-bit picture: a square Chladni plate (`src/web/ts/chladni.ts`). Its seed comes from the project's `uid`, so it is the same on every node and does not depend on the name, mixed with `projects.plate_roll`, a count of how many times an editor or owner asked for a different picture ("new picture" in a card's ⋯ menu; `POST /api/projects/{project}/plate`). The roll and the cover are one record per project with a version (`projects.picture_version`, `picture_changed_at`): every re-roll, cover upload or cover removal adds 1 and stamps the time, and a pull from a node that is ahead replaces the whole record, roll and cover together (`docs/sync.md`, "Project pictures"). A store upgraded to that record starts at `1 + plate_roll + (1 if it has a cover)`, so a picture that was customised starts ahead of one that never was. The same seed always draws the same plate; there are 16,800 distinct plates (58 mode pairs, 8 mixes, sand lines in 3 widths or filled, 3 crops, turned or not, tinted or not), with crops and fills that would look plain left out. An uploaded cover still replaces the plate. Tracks without art in the player keep the four built-in plates.

### 4.3 Forking semantics (the shtick, get this right)
 
- Forking a line (same project) creates a new line pointing at any chosen snapshot. It costs one DB row.
- There is no project fork: a fork is always a new line (`decisions/2026-12-06-no-project-forks.md`).
- Taking a new snapshot on a line advances that line's head and sets the new snapshot's parent to the previous head.
- Never silently overwrite or merge. If two histories diverge, they are two heads. (The rule matters most in Phase 2 sync: **conflicts become forks**, the user decides what to do. Do not build auto-merge.)

## 5. Storage layout
 
The data directory is configurable (`--data-dir`, or `STEMMA_DATA_DIR`, or `config.toml`). On the owner's Mac Mini it points at a USB drive, for example `/Volumes/<DriveName>/stemma`.
 
```
<data_dir>/
  config.toml        # created on init
  meta.db            # SQLite
  objects/ab/cdef... # loose chunk and manifest files, sharded by hash prefix
  files/ab/cdef...   # file objects: copy-on-write clones of whole files (only where the drive can clone)
  extents/ab/cdef... # extent pointers: a chunk held as a range of a file object
  previews/          # derived cache, safe to delete, always regenerable
  tmp/               # staging for atomic writes
  quarantine/        # damaged objects moved aside by `verify --repair` (only if any)
  LOCK               # prevents two servers on one store
```
 
Rules:
 
- Writes are atomic: write to `tmp/`, flush and `fsync`, then `rename` into place. The USB drive may be yanked at any time. A torn write must never leave a corrupt object at its final path.
- Writes are idempotent: if an object already exists, skip it. Dedup and cheap forks depend on this rule.
- Refuse to start if `data_dir` is missing or looks uninitialized, unless `init` was explicitly run. When the USB drive is unplugged, the server must NOT silently create a fresh empty store on the boot volume. Print a clear error.
- The blob store sits behind a trait (`BlobStore`: `has`, `get`, `put`, `delete`, `list`). Phase 1 implements `LooseFileStore`. A future `PackStore` (bundling chunks into 16–64 MB packfiles, to keep request counts low on object storage) and `S3Store` must slot in without touching callers.
- Optional "verify on read" flag that rehashes chunks as they're served.
- Where the file system can clone (APFS, btrfs, XFS with reflink, ReFS/Dev Drive), a file of at least 4 MiB is stored as a copy-on-write clone under `files/` (named by its `file_hash`), and each of its chunks the store did not already hold gets a 64-byte extent pointer under `extents/` (`stemma-extent-1\n`, the file object's hash, offset and length as little-endian u64). The store answers for those chunk ids exactly as for loose ones. Object identity (§4) is unchanged: the same folder gives the same version whether it was cloned or chunked. Never a hard link or a symlink. `clone_files = false` in `config.toml` turns it off. A file object goes only when no pointer names it and it is older than gc's grace period. See `decisions/2026-12-13-store-clone-file-objects.md`.

## 6. Previews (derived data)
 
Previews are keyed by **content hash**, never by path, so they are shared across versions, forks, and (later) nodes. They live under `previews/` and are always regenerable.
 
- Images get thumbnails at 256 px and 1024 px (WebP or JPEG), generated lazily or in a background worker on first view/ingest.
- Audio gets waveform peaks as a compact JSON array (via `ffmpeg` decoding to mono PCM, then downsampling to at most 16,384 peaks, one per sample for short files, the maximum of each group for longer ones; see `docs/decisions/2026-11-30-preview-waveform-peaks.md`), plus a browser-friendly streaming proxy (for example MP3/AAC or Opus) for lossless or exotic formats (WAV/AIFF/FLAC are heavy). Always serve HTTP **Range** requests so scrubbing works.
- Everything else gets a generic icon by extension.
- On a device that opens a node from elsewhere, a person may keep a track (or a project's audio) for offline listening in the browser: the playable copy only, never kept by itself. See `docs/architecture.md`, "Offline listening".
- Generation runs in a bounded background worker pool. The UI shows a placeholder and updates when ready. A failed preview is recorded (`status = failed`) and never retried in a hot loop.

## 6a. Converting sound

A person can convert one sound or video file to **wav** or **mp3** from the file's right-click menu. Unlike a preview, the result is a new file a person keeps, not derived data:

- Anyone who can read the project can convert; the result waits on the node for 12 hours, for that person only, like an unsaved upload. They download it, or (editors only) add it to the project as a pending change next to the original, saved with the next version. The original is never changed.
- Quality is the most the format allows, never less than the source: a wav keeps the source's sample rate, channels and bit depth (24-bit for lossy sound); an mp3 is 320 kbps, with the sample rate and channels brought down only where mp3 can't hold them. See `docs/decisions/2026-12-18-audio-conversion-quality.md`.
- Only the first sound stream is converted, with its tags. Video is never re-encoded.
- One conversion runs at a time on a node; a person may have two waiting.

## 7. Phase 1 scope (build this first, nothing else)
 
A **single-node** system. Done when all of the following work:
 
**CLI** (binary name `stemma`):
- `stemma init --data-dir <path>`: create store, set the admin password interactively.
- `stemma serve [--bind 127.0.0.1:8080]`: start the web server. Default bind is **localhost only**. Binding to a non-loopback address requires an explicit flag and prints a warning.
- `stemma project create <name>`
- `stemma snapshot <project> --dir <folder> [--line main] -m "message"`: ingest a folder as a new version (chunk, hash, dedup, write manifest and snapshot, advance line head). A file whose size and modified time match the last snapshot of that folder is not read again; `--rehash` reads everything (`decisions/2026-12-01-ingest-snapshot-stat-cache.md`).
- `stemma log <project> [--line main]`
- `stemma fork <project> --from <snapshot|line> --line <newname>`
- `stemma checkout <project> <snapshot|line> --to <empty dir>`: materialize a version as real files (DAWs need real files on disk).
- `stemma verify [--project X] [--repair]`: rehash chunks, report corruption and missing objects. `--repair` moves objects whose bytes no longer match their hash into `quarantine/` (never deleted), since a store never rewrites an object it already holds; uploading the same content again, or copying it from a backup, then stores a good copy.
- `stemma share-space --dir <folder> [--yes]`: **dry run by default**. Turns the store's separate copies of a folder's big files that still match stored content into clones (§5, "File objects"), deleting a loose chunk only after a pointer serving its exact bytes is durable.
- `stemma gc [--dry-run]`: **dry-run by default**. Remove chunks unreachable from any snapshot. Never delete anything reachable from any line head, any snapshot, or any fork. Err heavily on the side of keeping data.
**Web UI** (sign-in required):
- Sign-in page. Single admin user in Phase 1 (schema already supports many).
- Project list.
- Project page: file tree for the selected version, a version history list (and a simple DAG/line view if time allows), the line picker.
- "Save version" box (message) when files change *(see stretch goal)* and a **"Fork from this version"** action on any snapshot.
- File viewer: image viewer (with thumbnails in folder view), audio player with waveform + Range streaming, text/markdown preview, download button for anything. "Download version as zip."
- Preview-pending / preview-failed states handled gracefully.
**Stretch (only after the above is solid)**: drag-and-drop folder/zip upload in the browser that creates a snapshot.
 
### Acceptance tests (write these as automated tests)
 
1. Chunk → reassemble round-trips byte-for-byte, including empty files and files exactly at chunk-size boundaries.
2. Same input folder ingested twice gives identical manifest and snapshot IDs (modulo timestamp, so make the timestamp injectable in tests).
3. Changing a small region of a large file stores only a handful of new chunks (assert on chunk-count delta).
4. Forking a project adds **zero** new chunk files on disk.
5. `verify` detects a deliberately corrupted chunk and a deliberately deleted chunk.
6. `gc --dry-run` never reports a reachable chunk as garbage. Add a property-style test with random fork/snapshot graphs.
7. Encoding golden tests (see §4.1).
8. Path normalization and collision tests (see §8).

## 8. Cross-platform rules (decide once, enforce everywhere)
 
- Store paths **relative, forward-slash separated, Unicode NFC-normalized**. (macOS often produces NFD filenames; without this the same file hashes differently across OSes.)
- Detect **case-insensitive collisions** (for example `Kick.wav` vs `kick.wav` in the same directory) at ingest and fail with a clear message listing the conflicting paths. A repo created on Linux must stay checkout-able on macOS and Windows.
- Reject or flag names that are invalid on Windows (reserved names like `CON`, `NUL`; trailing dots or spaces; characters `<>:"|?*`) at ingest, with a clear explanation. Don't silently rename.
- Never follow symlinks during ingest. Skip and warn (record the skip), don't crash.
- Default ignore list (configurable per project): `.DS_Store`, `Thumbs.db`, `desktop.ini`, `._*`, `*.tmp`, and Ableton's `Backup/` autosave folder. The `.stemma` data directory must always be excluded if it sits inside the ingested folder. So are the folders the system keeps at the top of a drive (`$RECYCLE.BIN`, `System Volume Information`, `.Trashes`, `.Spotlight-V100` and the like, `ingest::is_system_folder`), so a whole USB stick can be a project.
- Handle files larger than 4 GB, non-UTF-8 names (store as bytes plus lossy display name, or reject with a clear error. Pick one and document it), and long paths on Windows.
- Streaming everywhere: never load a whole file into memory.
- Copy-on-write clones (§5, "File objects") are used only where the file system offers them, and are never required: everywhere else (ext4, NTFS, HFS+) the store keeps chunks as before. macOS `clonefile`, Linux `FICLONE`, Windows ReFS block cloning (`src/platform/clone.rs`).
- CI must build and run tests on macOS, Linux and Windows (GitHub Actions matrix), even if Phase 1 development happens on the Mac Mini.

## 9. Known hard problems (don't solve yet, but don't design them out)
 
1. **DAW projects reference sample files by absolute path** (Ableton, Logic and Reaper each differ). Collaborators will open forked projects on different machines. Long-term fix: per-DAW "collect all and save" conventions, and/or path-rewriting adapters. Keep the manifest model flexible enough to attach per-file metadata later.
2. **Partial clones / lazy fetch**: nobody wants the full 1 TB on a laptop. The manifest-then-chunks design supports fetching only what's needed. Don't assume all chunks are local in the read path. Go through `BlobStore` and allow a "missing, fetchable later" outcome.
3. **When to snapshot**: musicians want an explicit "save version" with a note. Optional auto-snapshot (debounced file-watcher) is a later feature. Don't commit on every file save.
4. **Garbage collection with forks**: reachability must consider every line head and every retained snapshot across all projects.

## 10. Security baseline
 
- Bind to `127.0.0.1` by default. Remote exposure is the owner's choice (Tailscale or a reverse proxy/tunnel). Document that, and don't implement TLS in-app in Phase 1.
- Passwords: argon2id. Session tokens: 256-bit random, stored hashed. Cookies: `HttpOnly`, `SameSite=Lax`, `Secure` when served over HTTPS.
- CSRF protection on all state-changing endpoints.
- Path traversal: all file access goes through object IDs and manifest paths. Never join user-supplied strings onto filesystem paths.
- Serve user files with `Content-Disposition` and correct `Content-Type`. Never render user-supplied HTML or SVG inline in the app's origin (serve SVG as an image only, or sandboxed).
- Rate-limit sign-in attempts.
- A node's routes for its own computer (`/api/local/*`: linked folders, the disk browser) answer only a browser on that computer: a loopback connection with a loopback `Host`, no proxy or tunnel headers, and a loopback `Origin` when one is sent. Through Tailscale, Cloudflare or a reverse proxy they are refused, even for the admin.
- Three exposures, one set of rules, no code per proxy: local/LAN (nothing configured), a tailnet, and a public URL (`public_urls` in `config.toml`, HTTPS only; Cloudflare Tunnel or Caddy in front). With `public_urls` set, the node answers only those names, loopback, private/tailnet IPs and `.local`; the public names only over HTTPS. `client_ip_header` names the header the proxy on the same machine writes the visitor's address into, believed only from loopback.
- Changes to the node's computer (storage and previews, trusted nodes, accounts, linked folders) need an admin at a browser on that computer who confirmed with a passkey made for `localhost` within the last 10 minutes. Header checks can be defeated by a proxy on the same machine that disguises its requests; a `localhost` passkey can't be fooled, since the signed client data holds the browser's real origin. Reading those settings works from anywhere; the CLI, which needs the data folder, doesn't need a passkey.
- Every connection has a deadline for its request headers. No upload path sends a request body over 64 MB (Cloudflare refuses 100 MB).
- `tools/exposure_check.py` (`/exposure-check`) attacks throwaway nodes in each exposure; it runs in `regress.sh --full` and in CI on every OS.

## 11. Repository layout (suggested)
 
```
Cargo.toml
CLAUDE.md
README.md
docs/
  encoding.md        # canonical encoding spec
  architecture.md
src/
  main.rs            # CLI entry
  cli/
  store/             # BlobStore trait, LooseFileStore, chunking, manifests
  model/             # Snapshot, Manifest, Line, encoding
  db/                # SQLite schema + migrations
  ingest/            # folder walking, normalization, ignore rules
  preview/           # image + audio derivation, worker pool
  server/            # axum routes, auth, range streaming
  web/               # static frontend assets (embedded)
tests/               # integration + property tests
.github/workflows/ci.yml
```

## 14. Roadmap (context only, do not build now)
 
- Phase 2, two-node sync: exchange snapshot graphs, fetch missing chunks by hash (resumable, verified), divergent heads surface as forks. Per-user ed25519 identity with signed snapshots. Connectivity via Tailscale first, later `iroh` for NAT traversal.
- Phase 3, collaboration: multiple users and permissions, partial clone / lazy fetch, packfiles, optional S3-compatible chunk backend for a cloud node, video proxies.

## 15. Decisions from the open questions

1. Rust, not Go.
2. A fork is a new line in the project. There is no project fork (`decisions/2026-12-06-no-project-forks.md`).
3. No license for now.
4. A non-UTF-8 file name is refused at ingest with a message to rename it (`src/ingest/path.rs`).
