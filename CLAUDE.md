# CLAUDE.md — Stemma (working title)
 
> Working title: **Stemma** (a stemma is a family tree of manuscript versions). Rename freely; keep the name in one place (`Cargo.toml` + a `const APP_NAME`).
 
## 1. What we're building
 
A self-hostable, cross-platform **collaborative file hub for creatives** (musicians first, visual artists second). One binary runs on macOS, Linux and Windows, stores files in a **content-addressed, versioned store**, and serves a **web UI** for browsing, previewing and versioning.
 
The headline features:
 
1. **Great media presentation in the browser.** Audio gets a waveform player. Images get thumbnails, a gallery and a proper viewer. Everything else gets a clean file list and download.
2. **Version history as a DAG** (like git, but for big binaries and non-programmers).
3. **Forking is a first-class, nearly free operation.** Take any version of a project, fork it, and carry on in a new direction. No data is copied.
4. **Self-hostable, and eventually peer-to-peer.** Anyone can run their own node. Nodes reconcile history and files with each other. (Sync is Phase 2. Design for it now, don't build it yet.)
### Owner context (who we're building for)
 
- The owner is a working musician. Typical projects are DAW sessions (Ableton, Logic, Reaper, etc.): a folder with a project file plus gigabytes of audio samples, stems, bounces, plus artwork.
- First deployment target: a **Mac Mini** with a **~1 TB USB drive** as the data store.
- Later: a cheap cloud node (small VM, with chunk storage possibly in S3-compatible object storage such as Backblaze B2 or Cloudflare R2), plus friends running their own nodes.
- Collaboration in v1 is small and trusted (a handful of people), not public-internet scale.
## 2. Non-goals (for now)
 
- No real-time co-editing. Files are versioned snapshots, not live documents.
- No DAW plugin or DAW-project parsing or path rewriting (note it as a known problem, see §9, but do not solve it yet).
- No multi-node sync, user permissions, comments, or public share links in Phase 1.
- No video transcoding in Phase 1 (video files are stored and downloadable, with a generic icon).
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
 
- **Chunk**: raw bytes of a slice of a file. `id = blake3(bytes)`.
  - Chunking parameters (initial, make them config constants): min 256 KiB, avg 1 MiB, max 4 MiB.
  - Small files (< min chunk) are a single chunk.
- **Manifest**: the complete file listing of one version. A sorted list of entries:
  `{ path, size, executable: bool, file_hash, chunks: [chunk_id, ...] }`
  where `file_hash = blake3(entire file contents)`. Entries are sorted by normalized path. `id = blake3(canonical_encoding(manifest))`.
- **Snapshot** (a "version"): `{ format_version, manifest_id, parents: [snapshot_id, ...], author, timestamp, message }`. `id = blake3(canonical_encoding(snapshot))`.
  - `parents` is a list: 0 for the first version, 1 normally, 2+ reserved for future merges.
  - Include a `format_version` field and leave room for `signature` and `author_pubkey` later (Phase 2 adds ed25519 signing). Phase 1 `author` is a plain display name.
**Canonical encoding is critical**: identical logical content must always produce identical bytes and therefore identical hashes. Pick one scheme (sorted-key JSON with no whitespace, or deterministic CBOR), document it in `docs/encoding.md`, and add **golden tests** with hard-coded expected hashes so accidental changes break CI.
 
File mtime, permissions beyond the executable bit, and ownership are **not** part of object identity.
 
### 4.2 Mutable metadata (SQLite)
 
- `projects(id, name, created_at, forked_from_project NULL, forked_from_snapshot NULL)`
- `snapshots(id, project_id, manifest_id, author, timestamp, message)` and `snapshot_parents(snapshot_id, parent_id, ord)`
- `lines(project_id, name, head_snapshot_id, created_at, forked_from_snapshot NULL)`. A **line** is a named head (like a git branch). Every project starts with a line called `main`.
- `users(id, name, password_hash, created_at)`, `sessions(token_hash, user_id, expires_at)`
- `previews(content_hash, kind, status, path, created_at)`. Derived-data cache (see §6).
### 4.3 Forking semantics (the shtick, get this right)
 
- **Fork a line** (same project): create a new line pointing at any chosen snapshot. Costs one DB row.
- **Fork a project**: create a new project whose first line `main` points at the chosen snapshot, recording `forked_from_project` and `forked_from_snapshot` so lineage is visible in the UI. All objects are shared. No chunk is copied.
- Taking a new snapshot on a line advances that line's head and sets the new snapshot's parent to the previous head.
- Never silently overwrite or merge. If two histories diverge, they are simply two heads. (This matters most in Phase 2 sync: **conflicts become forks**, the user decides what to do. Do not build auto-merge.)
## 5. Storage layout
 
The data directory is configurable (`--data-dir`, or `STEMMA_DATA_DIR`, or `config.toml`). On the owner's Mac Mini it will point at a USB drive, e.g. `/Volumes/<DriveName>/stemma`.
 
```
<data_dir>/
  config.toml        # created on init
  meta.db            # SQLite
  objects/ab/cdef... # loose chunk and manifest files, sharded by hash prefix
  previews/          # derived cache, safe to delete, always regenerable
  tmp/               # staging for atomic writes
  LOCK               # prevents two servers on one store
```
 
Rules:
 
- **Atomic writes**: write to `tmp/`, flush and `fsync`, then `rename` into place. The USB drive may be yanked at any time. A torn write must never leave a corrupt object at its final path.
- **Idempotent writes**: if an object already exists, skip it. This is how dedup and cheap forks work.
- **Refuse to start if `data_dir` is missing or looks uninitialized** unless `init` was explicitly run. When the USB drive is unplugged, the server must NOT silently create a fresh empty store on the boot volume. Print a clear error.
- **Blob store behind a trait** (`BlobStore`: `has`, `get`, `put`, `delete`, `list`). Phase 1 implements `LooseFileStore`. A future `PackStore` (bundling chunks into 16–64 MB packfiles, to keep request counts low on object storage) and `S3Store` must slot in without touching callers.
- Optional "verify on read" flag that rehashes chunks as they're served.
## 6. Previews (derived data)
 
Previews are keyed by **content hash**, never by path, so they are shared across versions, forks, and (later) nodes. They live under `previews/` and are always regenerable.
 
- **Images**: thumbnails at 256 px and 1024 px (WebP or JPEG), generated lazily or in a background worker on first view/ingest.
- **Audio**: waveform peaks as a compact JSON array (via `ffmpeg` decoding to mono PCM, then downsampling to ~2000 peaks), plus a browser-friendly streaming proxy (e.g., MP3/AAC or Opus) for lossless or exotic formats (WAV/AIFF/FLAC are heavy). Always serve HTTP **Range** requests so scrubbing works.
- **Everything else**: generic icon by extension.
- Generation runs in a bounded background worker pool. The UI shows a placeholder and updates when ready. A failed preview is recorded (`status = failed`) and never retried in a hot loop.
## 7. Phase 1 scope (build this first, nothing else)
 
A **single-node** system. Done when all of the following work:
 
**CLI** (binary name `stemma`):
- `stemma init --data-dir <path>`: create store, set the admin password interactively.
- `stemma serve [--bind 127.0.0.1:8080]`: start the web server. Default bind is **localhost only**. Binding to a non-loopback address requires an explicit flag and prints a warning.
- `stemma project create <name>`
- `stemma snapshot <project> --dir <folder> [--line main] -m "message"`: ingest a folder as a new version (chunk, hash, dedup, write manifest and snapshot, advance line head).
- `stemma log <project> [--line main]`
- `stemma fork <project> --from <snapshot|line> --line <newname>` and `stemma fork-project <project> --from <snapshot|line> --name <newproject>`
- `stemma checkout <project> <snapshot|line> --to <empty dir>`: materialize a version as real files (DAWs need real files on disk).
- `stemma verify [--project X]`: rehash chunks, report corruption and missing objects.
- `stemma gc [--dry-run]`: **dry-run by default**. Remove chunks unreachable from any snapshot. Never delete anything reachable from any line head, any snapshot, or any fork. Err heavily on the side of keeping data.
**Web UI** (login required):
- Login page. Single admin user in Phase 1 (schema already supports many).
- Project list, with a visible indicator for forked projects and their origin.
- Project page: file tree for the selected version, a version history list (and a simple DAG/line view if time allows), the line picker.
- "Save version" box (message) when files change *(see stretch goal)* and a **"Fork from this version"** action on any snapshot.
- File viewer: image viewer (with thumbnails in folder view), audio player with waveform + Range streaming, text/markdown preview, download button for anything. "Download version as zip."
- Preview-pending / preview-failed states handled gracefully.
**Stretch (only after the above is solid)**: drag-and-drop folder/zip upload in the browser that creates a snapshot.
 
### Acceptance tests (write these as automated tests)
 
1. Chunk → reassemble round-trips byte-for-byte, including empty files and files exactly at chunk-size boundaries.
2. Same input folder ingested twice yields identical manifest and snapshot IDs (modulo timestamp, so make the timestamp injectable in tests).
3. Changing a small region of a large file stores only a handful of new chunks (assert on chunk-count delta).
4. Forking a project adds **zero** new chunk files on disk.
5. `verify` detects a deliberately corrupted chunk and a deliberately deleted chunk.
6. `gc --dry-run` never reports a reachable chunk as garbage. Add a property-style test with random fork/snapshot graphs.
7. Encoding golden tests (see §4.1).
8. Path normalization and collision tests (see §8).
## 8. Cross-platform rules (decide once, enforce everywhere)
 
- Store paths **relative, forward-slash separated, Unicode NFC-normalized**. (macOS often produces NFD filenames; without this the same file hashes differently across OSes.)
- Detect **case-insensitive collisions** (e.g., `Kick.wav` vs `kick.wav` in the same directory) at ingest and fail with a clear message listing the conflicting paths. A repo created on Linux must stay checkout-able on macOS and Windows.
- Reject or flag names that are invalid on Windows (reserved names like `CON`, `NUL`; trailing dots or spaces; characters `<>:"|?*`) at ingest, with a clear explanation. Don't silently rename.
- **Never follow symlinks** during ingest. Skip and warn (record the skip), don't crash.
- Default ignore list (configurable per project): `.DS_Store`, `Thumbs.db`, `desktop.ini`, `._*`, `*.tmp`, and Ableton's `Backup/` autosave folder. The `.stemma` data directory must always be excluded if it sits inside the ingested folder.
- Handle files larger than 4 GB, non-UTF-8 names (store as bytes plus lossy display name, or reject with a clear error. Pick one and document it), and long paths on Windows.
- Streaming everywhere: never load a whole file into memory.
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
- Rate-limit login attempts.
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
 
## 12. How to work in this repo (instructions for Claude Code)
 
1. **Read this whole file first.** Then, before writing code, post a short plan: crate layout, the canonical-encoding choice, the SQLite schema, and the order you'll build things. Wait for the owner's go-ahead on anything that contradicts this file.
2. **Build bottom-up and test as you go**: encoding and hashing, then chunking and the blob store, then manifests and snapshots, then SQLite and CLI, then the server, then previews, then UI. The core (store + model) must be solid before any UI.
3. Small, focused commits with clear messages. Run `cargo fmt`, `cargo clippy -- -D warnings`, and `cargo test` before every commit.
4. Do not add features outside Phase 1 scope. If you notice a Phase 2/3 idea, add a line to `docs/ideas.md` and move on.
5. When something here is ambiguous or a decision would be hard to reverse (on-disk format, hash encoding, schema), **ask the owner** instead of guessing. Everything in §4 and §5 is effectively a file-format commitment once real data exists.
6. Never delete or overwrite anything in the data directory except through the documented commands. Any code path that removes objects must have a test and, where destructive, a `--dry-run` default.
7. Keep the web UI fast and calm: plain, legible, dark-mode friendly, large touch-friendly targets. Media should be the star. No heavy frameworks.
8. **Screenshots before every PR.** Before opening (or updating) a pull request that changes the web UI (or any user-visible behavior), update `README.md` with fresh screenshots (stored under `docs/screenshots/`) so the README always matches the current look. Rules:
   - Capture them **without taking over the user's screen**: use a headless browser (e.g. headless Chrome/Chromium/Playwright `--screenshot`) or the built-in browser pane against a throwaway server, never full-screen desktop capture or computer-use that moves the mouse, steals focus, or covers windows.
   - Run the server against a **temporary data dir seeded with mock data** (never the owner's real library or USB store), on a spare localhost port, and shut it down afterwards.
   - Cover at least: project list, project page (file tree + history), and the file viewer (audio/image). Add shots for new screens. Capture the dark and light themes if the change touches styling.
   - Commit updated screenshots with the README change, in the same PR. Individual commits and pushes to a branch don't need them. If screenshots genuinely can't be captured (e.g. no headless browser available), say so and ask before opening the PR rather than skipping silently.
   - Keep images small (downscale/optimize; PNG or WebP) so the repo doesn't bloat.
## 13. Running on the Mac Mini (operational notes)
 
- Format the USB drive **APFS** (or Mac OS Extended). Avoid exFAT/FAT for the store: poor crash behavior and no reliable fsync/rename atomicity guarantees. Initialize with `stemma init --data-dir /Volumes/<DriveName>/stemma`.
- Prevent sleep while serving: `caffeinate -s stemma serve` (or set Energy settings to never sleep the computer).
- Install ffmpeg: `brew install ffmpeg`.
- To start at login later, use a `launchd` plist. Not needed in Phase 1.
- A single USB drive is a single point of failure. Until Phase 2 gives us a second node, keep a periodic second copy of `<data_dir>` on another drive or offsite (rsync, or Backblaze B2 at roughly $7/TB/month). `stemma verify` should be run before backing up.
## 13a. Status tray (owner-approved, Phase 1.5)

A small menu-bar app (macOS first; Windows and Linux deferred) that shows backup and sync state, like Google Drive's tray icon, for both the hosting node and a syncing client. It is a thin view over `stemma status --json`; no sync logic lives in the tray, and it never changes a folder (it opens the web UI's sync screens). Built in `docs/BUILD_PLAN.md` Part E. Local IPC only, no telemetry.

## 13a2. Files-only sync and the local web UI (owner-approved)

A computer that only syncs folders keeps no store; the node is the source of truth. A diverged folder is reconciled in the web UI (the `#/folders` section of the main app, served by any server, or by `stemma serve` with no data directory configured; a project's page shows its local folder beside the node's version), with `stemma reconcile` as the same thing on the command line. Pushing, bringing changes in, stashing and taking theirs are always explicit; the only background work is a read-only hourly look. Anything that would replace a file the node has never seen keeps a copy in `.stemma-trash/` first. See `docs/sync-model.md` (Files-only mode) and `docs/BUILD_PLAN.md` Part L.

## 13b. Working notes for Claude (learned from past sessions)

**The live instance on this Mac** is run by launchd, not by hand: `app.stemma.serve` (127.0.0.1:9000, store `/Volumes/Stemma/stemma`), `app.stemma.watch`, `app.stemma.tray`. Logs: `~/Library/Logs/stemma-{serve,watch,tray}.log`. The installed binary is `~/.local/bin/stemma`. Never run a second `stemma serve` against the live store.

**Regression rule**: every bug fix lands with a test that fails without it (Rust test for logic/server, a `check()` in `tools/ui_check.mjs` for UI). Run `/regress` (quick) before every commit and `/regress --full` when `src/web/` or `src/server/` changed.

**Skills (in `.claude/skills/`)**: `/regress` (tools/regress.sh battery), `/redeploy` (build release, install, kickstart services), `/check-logs` (scan the service logs), `/screenshots` (UI check + README images). Use them instead of improvising the commands.

**Environment gotchas**
- `cargo` is not on the default PATH: prefix with `export PATH=/opt/homebrew/opt/rustup/bin:$PATH`.
- Install the binary with copy-to-`.new` then `mv`, never `cp` over the running file.
- Scratch/test data goes in the session scratchpad, never the live store. Test servers use spare ports (18480+), never 9000.
- Schema changes are append-only migrations in `src/db/mod.rs`; migrations run on startup, so "migrate and re-serve" is just `/redeploy`.

**Git conventions (as practiced)**: "commit" means commit only; push only when the user says push. Work happens on feature branches; when asked to "make sure it's all in main", verify every origin branch is merged before deleting WIP branches. Run `cargo fmt`, `cargo clippy -- -D warnings`, `cargo test` before commits.

**Frontend**: edit `src/web/ts/*.ts`, never the generated `src/web/assets/*.js`; run `npm run build` and commit both (`npm ci --ignore-scripts` once to get `tsc`). Server JSON shapes live in `src/web/ts/model.d.ts`; give each `get<T>()` / `post<T>()` a type from there. The UI must work on iOS Safari (no double-tap zoom on buttons, lock-screen media controls, safe-area insets) and stay lowercase/1-bit per the design memory.

## 14. Roadmap (context only, do not build now)
 
- **Phase 2: two-node sync.** Exchange snapshot graphs, fetch missing chunks by hash (resumable, verified), divergent heads surface as forks. Per-user ed25519 identity with signed snapshots. Connectivity via Tailscale first, later `iroh` for NAT traversal.
- **Phase 3: collaboration.** Multiple users and permissions, per-file timestamped comments, public share links, partial clone / lazy fetch, packfiles, optional S3-compatible chunk backend for a cloud node, video proxies.
## 15. Open questions to confirm with the owner before locking in
 
1. Rust is the default here. Is there any reason to prefer Go?
2. Final project name (Stemma is a placeholder).
3. Is "fork a project" (new project with lineage) the right default in the UI, with "fork a line" as the secondary advanced action, or the reverse?
4. License (default suggestion: MIT or Apache-2.0 / AGPL-3.0 if the owner wants hosted forks to stay open).
5. What should the default behavior be for non-UTF-8 filenames (reject vs store-as-bytes)?
