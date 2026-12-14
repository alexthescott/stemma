# Stemma: Phase 1 build plan

## Context
Greenfield repo (only `CLAUDE.md` exists, no git, no `cargo` installed; `ffmpeg`/`ffprobe` present at /opt/homebrew/bin). Goal: build Phase 1 (single-node, versioned, content-addressed file hub with web UI) bottom-up per CLAUDE.md §12. On approval this file is copied to `docs/BUILD_PLAN.md` in the repo and checkboxes are ticked as each step lands (`[x]`).

**Decisions locked (owner answers):**
- Canonical encoding: **sorted-key JSON**, no whitespace, integers only, UTF-8, documented in `docs/encoding.md`, golden-tested.
- Non-UTF-8 filenames: **reject at ingest** with a clear error.
- Kubernetes: **not worth it.** Single binary + one SQLite file + one USB drive on one Mac Mini; k8s adds ops cost and zero benefit, and conflicts with the "self-hostable single binary" goal. Cloud node later = one small VM running the same binary.
- Toolchain: assuming rustup install in M0 (needs your OK at execution time; say so if you'd rather install it yourself).

**Conventions for every milestone:** `cargo fmt`, `cargo clippy -- -D warnings`, `cargo test` before each commit; small commits ending with the Co-Authored-By line; new crates justified in commit message; out-of-scope ideas go to `docs/ideas.md`. Milestone 3 onward re-confirms with the owner before any schema/format surprises.

## Crate layout
`src/{main.rs, cli/, store/, model/, db/, ingest/, preview/, server/, web/}`, `tests/`, `docs/{encoding,architecture,ideas,BUILD_PLAN}.md`, `.github/workflows/ci.yml`. `const APP_NAME` in one place + `Cargo.toml`.

## SQLite schema (per §4.2)
`projects`, `snapshots`, `snapshot_parents(ord)`, `lines`, `users`, `sessions(token_hash)`, `previews`, plus a `schema_version` table for migrations. Objects (chunks/manifests/snapshots) live on disk only; `snapshots` table is an index.

---

## Milestones (check off as built)

### M0: Toolchain & scaffold
- [x] Install stable Rust via rustup (with approval); verify `cargo --version`
- [x] `git init`, `.gitignore`, `Cargo.toml` (name `stemma`, edition 2021), `APP_NAME` const
- [x] Directory skeleton + empty modules compile
- [x] `README.md` stub, `docs/ideas.md`, copy this plan to `docs/BUILD_PLAN.md`
- [x] GitHub Actions CI: fmt + clippy + test on macOS/Linux/Windows

### M1: Hashing & canonical encoding (§4.1)
- [x] `model::hash`: `Hash([u8;32])`, hex encode/parse, BLAKE3 helpers (streaming)
- [x] `model::{Manifest, ManifestEntry, Snapshot}` types incl. `format_version`, reserved `signature`/`author_pubkey` (absent in v1 encoding)
- [x] Canonical sorted-key JSON encoder + decoder
- [x] `docs/encoding.md` spec
- [x] **Test 7:** golden tests with hard-coded hashes (manifest, snapshot, empty manifest, unicode paths)
- [x] Determinism tests (field/entry order independent)

### M2: Chunking & blob store (§4.1, §5)
- [x] `BlobStore` trait: `has/get/put/delete/list`, with a "missing, fetchable later" outcome
- [x] `LooseFileStore`: `objects/ab/cdef…`, tmp-write → fsync → rename, idempotent put
- [x] Optional verify-on-read
- [x] Streaming FastCDC chunker (min 256 KiB / avg 1 MiB / max 4 MiB as config consts), computes file_hash while streaming
- [x] Reassembly writer (streaming)
- [x] **Test 1:** round-trip incl. empty file, exact-boundary sizes, >4 GB-safe (u64 sizes; large case via sparse/ignored test)
- [x] **Test 3:** small edit in large file → few new chunks
- [x] Crash-safety test: torn tmp file never visible at final path

### M3: Data dir, SQLite & core ops (§4.2, §4.3, §5)
- [x] Data-dir layout, `config.toml`, `LOCK` file, refuse-to-start if uninitialized/missing
- [x] Config resolution: `--data-dir` > `STEMMA_DATA_DIR` > `config.toml`
- [x] Schema + migrations (WAL mode)
- [x] Repo API: create project (+`main` line), commit snapshot (advances head, sets parent), resolve `<snapshot|line>` refs
- [x] Fork line, fork project (lineage recorded, zero copy)
- [x] **Test 4:** fork project adds zero chunk files
- [x] **Test 2:** same folder twice → identical manifest/snapshot IDs (injectable clock)

### M4: Ingest (§8)
- [x] Folder walker (no symlink following, skip + record warnings)
- [x] Path normalization: relative, `/`, NFC; reject non-UTF-8
- [x] Case-insensitive collision detection with clear message
- [x] Windows-invalid name checks (reserved, trailing dot/space, `<>:"|?*`)
- [x] Default ignore list (`.DS_Store`, `Thumbs.db`, `desktop.ini`, `._*`, `*.tmp`, Ableton `Backup/`), per-project config, always exclude data dir
- [x] Executable bit capture; streaming ingest of large files
- [x] **Test 8:** normalization & collision tests (NFC/NFD, case clash, reserved names, symlinks)

### M5: CLI (§7)
- [x] `clap` skeleton; `init` (interactive admin password via argon2id)
- [x] `project create`, `snapshot`, `log`
- [x] `fork`, `fork-project`
- [x] `checkout` (empty target dir only, restores exec bit, streaming)
- [x] `verify [--project]`; **Test 5:** detects corrupted + deleted chunk
- [x] `gc [--dry-run default]` with explicit `--delete`-style confirm flag; reachability from all snapshots/heads/forks across projects; **Test 6:** property-style random fork/snapshot graphs
- [x] End-to-end CLI integration test (init → snapshot → fork → checkout → byte-compare)

**Checkpoint:** core is solid; review with owner before touching the server.

### M6: Server foundation & auth (§10)
- [x] `axum` app, embedded assets via `rust-embed`, `serve --bind` (loopback default; non-loopback needs explicit flag + warning)
- [x] Sign-in and sign-out, argon2id verify, 256-bit session tokens stored hashed, cookie `HttpOnly; SameSite=Lax` (+`Secure` when HTTPS)
- [x] CSRF protection on state-changing routes
- [x] Sign-in rate limiting
- [x] Auth middleware; tests for unauthenticated access, CSRF, rate limit

### M7: Read-only web UI & file serving (§7)
- [x] JSON API: projects, lines, snapshots, tree for a snapshot
- [x] File streaming endpoint through manifest paths + `BlobStore` (never joins user paths), correct `Content-Type`/`Content-Disposition`, **HTTP Range** support, SVG served as image/sandboxed only
- [x] Zip-version download (streamed)
- [x] Frontend (vanilla ES modules, dark-mode friendly): sign-in, project list with fork-origin badge, project page (file tree, history, line picker), text/markdown viewer (sanitized), download button
- [x] Range-request tests

### M8: Write actions in UI
- [x] "Fork from this version" (project fork default; line fork secondary; confirm default w/ owner, §15 Q3)
- [x] Simple line/history view
- [x] Create project from UI

### M9: Previews (§6)
- [x] `ffmpeg`/`ffprobe` detection at startup + UI banner when missing
- [x] `previews` table + content-hash-keyed cache under `previews/`
- [x] Bounded background worker pool; failed → `status=failed`, no hot-loop retry
- [x] Image thumbnails 256/1024 (`image` crate; ffmpeg fallback else icon)
- [x] Audio: ~2000-peak waveform JSON via ffmpeg mono PCM; streaming proxy (Opus/AAC) for WAV/AIFF/FLAC
- [x] UI: thumbnail grid, image viewer, waveform audio player, pending/failed states, generic icon by extension

### M10: Hardening & docs
- [x] `docs/architecture.md`, README (Tailscale/reverse-proxy note, Mac Mini ops from §13)
- [ ] Windows/Linux CI green (repo is private; not verifiable from the build machine, check the Actions tab).
      The full suite passes locally on Windows 11 (2026-11-06).
- [x] >4 GB handling reviewed and tested (5 GiB streaming test; zip64 verified with a 10.4 GB zip). Windows long paths documented as untested (README, ideas.md)
- [x] Full acceptance-test checklist (tests 1–8) confirmed passing
- [x] Manual run-through on a real library (SCOTTY_MUSIC, 1,125 files / 10.4 GB): snapshot, dedup, forks, verify, checkout diff, Range, thumbnails, 30-min waveform, streamed zip

### M11: Stretch (only after M10)
- [x] Browser drag-and-drop folder/zip upload → snapshot (staging session, summary/diff, merge or replace, zip unpack with zip-slip protection; 15-check headless-browser test + 1 GiB streaming test)

---

# Phase 1.5 and 2: accounts, sharing and sync

Decisions taken (change them before M16 if you disagree): permissions are **viewer / editor per project** plus a global admin
(no separate audit log; every snapshot already records its author). Snapshot **signatures are detached** (a signature over the
snapshot id, stored beside it), so adding signing never changes an existing id. Sync is **pull-based**: a node only ever *adds*
objects and `name@peer` lines locally; it never moves your own lines. Divergence is surfaced, never auto-merged.

## Part A: accounts (your friend uploads to your node)

### M12: User management and invites
- [x] Migration v3: `users.role` (admin/member), `users.disabled`, `invites` table (hashed one-time token, 7-day expiry)
- [x] Repo: create pending user, invites (create/consume/regenerate), list/remove users, set password (revokes sessions), last-admin protection
- [x] CLI: `stemma user add|invite|list|passwd|remove|role`
- [x] API + UI: accept-invite page (choose own password, signed in automatically), admin Users page, change-password dialog
- [x] Tests: invite expiry and single use, pending users can't sign in, removed user's sessions die, non-admins get 403

### M13: Per-project access (viewer / editor)
- [x] Migration v4: `project_members(project_id, user_id, role)`, project owner
- [x] Enforce on every project/file/zip/preview/upload/fork route; lists and detail hide projects you can't see (404, not 403)
- [x] Forking a project makes the forker its owner; creating a project makes you owner; admins see everything
- [x] CLI `stemma project share|unshare|members`; UI Share dialog (owner/admin)
- [x] Role x endpoint test matrix

### M14: Per-user lines and merging lines
- [x] Editors upload to a line named after them by default (created from the head of `main` on first upload)
- [x] Common-ancestor computation and file-level three-way diff between two lines
- [x] Merge snapshot with two parents (per file: take theirs / keep ours / keep both under a new name); API + "Merge into main" UI
- [x] Fast-forward when one head is an ancestor of the other
- [x] Tests incl. diamond histories and `verify`/`gc` treating 2-parent snapshots correctly

### M15: Resumable uploads
- [x] Offset-based part upload (HEAD for the committed offset, append at offset), staged under `tmp/`, ingested on completion
- [x] Client retry with backoff and resume; stale partials cleaned up
- [x] Tests: interrupted upload resumes, wrong offset rejected, partials expire

## Part C: hosting and remote access

### M16: Hosting kit
- [x] `Dockerfile` (multi-stage, non-root, ffmpeg, data in a volume), `docker-compose.yml` + `Caddyfile` (Caddy terminates TLS; app stays plain HTTP)
- [x] `GET /healthz`; non-interactive `init` for containers (`STEMMA_ADMIN_PASSWORD_FILE`)
- [x] `docs/hosting.md`: Mac Mini, Tailscale, VPS + Caddy, backups, upgrades
- [x] Tests: healthz is public and leaks nothing; env-driven init
- [x] `--trust-proxy` so sign-in rate limits are per client behind Caddy (header never trusted by default)
- [ ] Compose stack not yet run (no Docker on the dev machine): verify with `docker compose up` before relying on it

### M17: API tokens
- [x] Migration v5 `api_tokens` (hashed, per-device name, last used, optional expiry)
- [x] `Authorization: Bearer` in `require_auth`; CSRF only for cookie auth; rate-limited failures
- [x] `POST/GET/DELETE /api/tokens`, account UI, `stemma login` / `stemma logout`
- [x] Tests: valid/wrong/revoked/expired, cookie-vs-bearer, CSRF only on cookies, tokens never listed in full
- [x] Client refuses cleartext `http://` to public hosts (private LAN, loopback, Tailscale allowed) unless `--insecure`
- [x] A new password or removing the user ends every token; at most 50 per account; default lifetime one year

## Part D: thin client (laptop folder sync)

### M18: Sync handshake (server)
- [x] `POST /api/uploads/{id}/declare` (session-scoped, so adoption is tied to an upload the caller owns and an access check): the client sends `path/size/file_hash` in batches of up to 5000; files this project already has at the head of the upload's line or of `main` (matched by content, so renames are free) are adopted into the upload, and only the files whose bytes are needed come back. Adoption is scoped to the project (a hash can't pull in a file from a project you can't see), requires size to match and every chunk to be present on disk, and applies the same ignore/Windows-name rules as an upload
- [x] Commit with `base` (the line head the client diffed against; `""` = empty line): a moved line is refused with 409 and the new head, or with `on_mismatch: "branch"` saved on a new line `<line>-diverged-<base8>` that starts from `base`, never over the newer work. Create-upload now also returns `head`
- [x] Tests: first sync, no-op re-sync (zero bytes), one changed file, rename, device line from `main`, cross-project isolation, bad names, size mismatch, missing chunk, permissions/CSRF/lost access, stale base, branching, base validation

### M19: Sync client (`stemma link` / `stemma sync`)
- [x] `src/client/`: HTTP client (`ureq` + rustls), scanner (default ignore rules, symlinks never followed, Windows-invalid names reported and skipped, case collisions refused), hash cache keyed by size + mtime with a "racily clean" guard, link state in the user's config dir (never in the folder)
- [x] `stemma link <project> --dir <folder> [--create]`, `links`, `unlink`, `sync [target] [--force]`; subfolder or whole-folder links; overlapping links refused
- [x] Sync = declare -> upload only what the server lacks (whole files, or resumable 8 MB pieces for files over 32 MB) -> summary check -> commit `replace` on the device's own line, `base` = last synced version
- [x] Safety: nothing local is ever changed; a file changing mid-sync aborts the round; a folder that loses most of its files is refused without `--force`; a line that moved on the server is branched, never overwritten (the link then follows its own line)
- [x] Server additions: upload replies carry `file_hash`; `create_empty` for a first line in an empty project
- [x] Tests: unit (scan, cache, links, names/URL rules) and end-to-end against the real server binary (first sync, no-op, edit/rename/delete, 40 MB piece upload, deletion guard, branching, free start from a populated `main`, viewer refused, revoked token); verified on a real 4.2 GB / 914-file folder: 30 s first sync, 0.06 s re-sync, byte-identical checkout
- Known gap: empty folders are not recorded (docs/ideas.md), so a checkout lacks, for example, Logic's empty `Media` folders

### M20: Watch mode
- [x] `stemma watch [target] [--quiet 30] [--interval 5]`: opt-in (nothing runs unless started). A stat-only scan every few seconds, no extra crate and identical on every OS, instead of OS file events; the hash cache makes a re-sync of an unchanged folder ~0.06 s, so polling is cheap. A change syncs only after the folder has been quiet for `--quiet` seconds (debounce + still-changing guard); an edit made during a sync is caught by the next scan; a sync at least every 15 min regardless; per-link exponential backoff (cap 10 min) so an unplugged drive or offline server never hot-loops. Uses the same sync round as `stemma sync`, so the deletion guard, mid-sync abort and branch-never-overwrite rules all apply (there is deliberately no `--force` in watch)
- [x] Versions are marked with an `auto: ` message prefix; the history UI folds runs of two or more into "N automatic versions" (a line head is never folded; the run containing the viewed version opens)
- [x] `stemma watch --print-launchd` prints a launchd agent (RunAtLoad, KeepAlive, log file in `~/Library/Logs`)
- [x] Tests: tracker state machine (quiet period, restarts, recheck, edit during sync, backoff and reset), fingerprint, plist escaping, and a real `stemma watch` process against the real server (syncs after quiet, versions marked auto, idle makes nothing)

### M21: Safe download
- [x] `stemma sync --down [target]` (opt-in; `--force` is rejected with it). Brings a folder up to the head of its own line, for example on a second computer sharing the line (`link --line <name>`). Applies only onto a **clean** folder: every file must match the version last synced (a never-synced link needs an empty folder). Any edit, new file or missing file leaves everything untouched and says what and why
- [x] Divergence (unsynced local work and the server moved on) changes nothing: `stemma sync` then saves the local work on `<line>-diverged-<id>` and the incoming work stays on the original line, to be merged in the UI. No new server code
- [x] Order of operations: verify the folder, fetch every changed file into a temp file beside its destination (blake3 + size checked, 3 attempts, `*.stemma-part.tmp` so scans ignore it), write the journal, then commit file by file. Replacements re-hash the destination first and then rename; new files use a hard link (refuses to replace anything) with a check-and-rename fallback; deletions are only of files re-verified as the synced version, never recursive, and only empty parent folders are pruned. Server-supplied names are validated (`..`, absolute, `\`, `:` rejected)
- [x] Crash safety by idempotence: the journal (config dir, never in the folder) records base -> target; every file is always old or new, so the same command finishes the job. A file that is neither (edited meanwhile) stops the run and is never overwritten. A journal made stale by a later up-sync is discarded
- [x] Tests: apply engine with a fake source (fast-forward, each kind of local change refused, unseen thing in the way, corrupt download, crash after every possible step then resume, edit and replacement during the apply, empty-folder first download, exec bit, path safety, temp files invisible to scans); end-to-end with two folders sharing a line against the real server (first download, up-to-date, edit/add/delete/nested, no phantom changes on the next up-sync, dirty refused untouched, divergence branches)
- Known gaps: a download restarts a file from the beginning after a dropped connection (no Range resume); the check-then-rename on replacement has a tiny unavoidable window; `--down` follows the folder's own line only (pulling `main` into a device folder is not supported); empty folders are not recreated (same gap as M19)

## Part B: sync between nodes (renumbered; the thin client may target a paired node)

### M22: Node identity and pairing
- [x] Migration v6: stable `projects.uid` (existing projects backfilled; new and forked projects get their own), `peers`, `peer_projects`, plus `peer_invites` (hashed one-time codes) and `peer_nonces` (single-use signed requests)
- [x] ed25519 node key in the data dir (`node.key`, mode 0600, written via tmp + fsync + rename, never silently replaced); `stemma node show`. New dependency: `ed25519-dalek` 2 (pure Rust, the standard implementation; key seeds come from `getrandom`)
- [x] Pairing: `peer invite` (15 minute, single-use code; only its hash is stored) and `peer add <url> --code` exchange public keys. The joining node proves its key by signing the request; the answering node proves it holds the code with a keyed hash over both keys, so a man in the middle can't swap in its own key. Both print fingerprints to compare
- [x] Signed, replay-protected peer requests (method + path/query + timestamp + nonce + body hash; 5 minute clock window; each nonce once); `peer allow|deny|remove|list`; nothing is shared until allowed; failures are rate limited per address
- [x] `BlobStore: Send + Sync` and held as `Arc<dyn BlobStore>` by `Repo`, the server and previews
- [x] Tests: wrong key, tampered path/query, replayed, stale and future, unpaired and unpaired-later, code reuse/guessing/expiry, name clash keeps the code, rate limit (unit + server + two real nodes over HTTP in `tests/peer_pairing.rs`)
- Endpoints so far: `POST /api/peer/pair`, `GET /api/peer/hello`. M23 adds the ones that move data behind the same check.

### M23: Pull sync protocol
Decisions (owner, 2026-11-02): a first pull creates a normal local project that **keeps the peer's `uid`**; the peer's lines are stored as ordinary lines named `<line>@<peer>` in that project, marked by `lines.remote_peer` (migration v7) so a device line like `alex@laptop` is never mistaken for one.
- [x] Peer API (signed, per-project grant, ungranted looks like nonexistent): `GET refs`, `POST since` (snapshots reachable from the peer's own heads minus what we already hold), `GET objects/{hash}?in={snapshot}` (the object must be that snapshot, its manifest, or a chunk of its manifest; Range supported)
- [x] Puller (`peer pull <peer> [project]`): fetches snapshots (following unknown parents), manifests, then chunks we lack, in parallel and with retries; **every object is hashed before it is stored**; the database learns about snapshots and mirror lines only after all their objects are stored, so an interrupted or failed pull changes no rows and a rerun skips what is already stored
- [x] Mirror lines can't be committed to, merged into or fast-forwarded by local code, are never advertised to other peers, and only a pull of the same peer can move them; a taken project name becomes `name@peer`
- [x] Tests: initial clone, incremental pull (only new chunks), local work untouched, corrupt object rejected with nothing recorded, interrupted pull resumes without refetching, mirror guards, other-project objects refused, revoked grant, Range; and the same flows between two real nodes over HTTP (`tests/peer_pairing.rs`)
- Not yet: lines deleted on the peer stay as mirrors here; objects are served from memory (chunks are at most 4 MiB; a very large manifest is read whole)

### M24: Reconciliation
- [x] Per-line state vs the local line of the same name: in sync / fast-forward available / ahead / diverged / new (no local line). Migration v8 stores each mirror's remote line name, so matching never parses names
- [x] CLI: `stemma peer status [peer]` (offline) and `stemma peer sync <peer> [--ff]`. Named under `peer` because `stemma sync` is already the folder sync. `--ff` moves only lines that are strictly behind; diverged lines are reported and never touched; missing lines are offered with the exact `stemma fork` command. There is no CLI merge: diverged lines are merged in the web UI (M14)
- [x] Web UI: project data carries each line's `remote` info (peer, state); `@peer` banner on a copied line with the matching action: "Move forward…" / "Merge…" (the existing merge dialog, preselected), or "Make a line from this"; "Sync now" runs `stemma peer pull` in a separate process (so the web server is never stalled) and polls `GET /api/projects/{p}/peer-sync`; uploads while viewing a copied line go to a line of your own
- [x] Tests: all five states and the transitions between them, both sides edit (diverge), one side edits (fast-forward), same file added on both sides (no chunk fetched, same manifest, no conflict, merges trivially), merging into a copied line refused, UI data, sync-now endpoint rules, and two real serving nodes end to end (`tests/peer_pairing.rs`)
- Not verified: the browser UI was only syntax-checked and exercised through its API; it still needs a look in a browser. Ordinary editors can merge only into their own line (existing rule), so for them the banner points to an owner

### M25: Signed snapshots
- [x] Detached node signatures over snapshot ids (`snapshot_sigs`, migration v9). Every snapshot a node creates (commit and merge) is signed with its node key in the same transaction. The signed text is `stemma-snapshot-v1\n<id>`, distinct from the request prefix
- [x] Verified on pull: a signature that doesn't verify stops the pull before anything is recorded; signatures travel with snapshots (a third party's signature is kept); missing signatures are accepted and counted
- [x] Shown, never trusted: `stemma log` ("signed by this node / by peer X / by a key you have not paired with / no"), `peer pull` notes unsigned and unknown-signer counts, the web history badges (unknown signer always; unsigned on copied lines), `stemma verify` reports stored signatures that no longer verify. A signature never grants or denies anything
- [x] `docs/encoding.md` and `docs/architecture.md` updated; ids and golden tests unchanged
- Not done: versions made before this milestone are unsigned (there is no backfill, since signing them now would vouch for things this node can't prove it made); signing is per node, not per user

### M26: Hardening and docs
- [x] `docs/sync.md` (protocol, trust model, failure modes); README sections on pairing and pulling; architecture and encoding notes
- [x] End-to-end over real HTTP with a realistic folder (multi-chunk audio, nested and non-ASCII names, empty file, executable bit): byte-for-byte checkout, signatures, a 64-byte edit costs at most a few chunks
- [x] gc safety with synced objects: pulled data survives `gc --delete --grace-secs 0`, even after unpairing; the leftovers of a failed pull are collected and nothing else is; the next pull completes
- Not verified by me: Windows and Linux CI for any of M22-M26 (check the Actions tab), and the browser UI (checked through its API and for JS syntax only)

---

## Part E: status and tray (owner-approved scope change; macOS tray only)

Goal: a small, unobtrusive app that shows what is backed up, out of date, or needs syncing, for both the hosting node and a lighter syncing client. Tray logic stays out of sync code: everything reads one status model.

### E1: Status model + `stemma status [--json]`
- [x] `last_synced_at` recorded on every successful sync or download (additive, `serde(default)`)
- [x] Host state from the data dir: not configured, drive missing, stopped, serving (LOCK probe), unknown
- [x] Per folder: folder missing, never synced, synced (with when); no network needed
- [x] Text and `--json` output; read-only, never creates anything
- [x] E2 (below) adds the network checks
- Tests: model build and rendering (pure, injected clock), serving/stopped/missing against a real temp store

### E2: Remote and local state
- [x] `stemma status --remote`: per link, pending local changes (scan vs last synced file list) and server-ahead (line head vs last synced); one project request plus one file-list request per folder. Read-only: the hash cache is read, never written
- [x] Per-folder state: synced, pending, behind, diverged, offline, error (with `changes` and `detail` in the JSON)
- Tests: pure classifier and change counter; offline vs not-signed-in; real-server pending -> synced -> behind -> diverged

### E3: macOS tray (`stemma tray`)
- [x] Same binary; `tray-icon` (re-exports `muda`, so no direct dep) + `tao` for the event loop, macOS-only dependencies; overall dot (green / amber / red / grey, drawn in code, no asset files) and a menu of folders with state, "Sync now" (runs `stemma sync` then `sync --down`), "Open web UI", "Refresh", "Quit"
- [x] Runs `stemma status --json --remote` every minute; no sync logic in the tray
- [x] `stemma tray --print-launchd` (starts at sign-in), same pattern as `watch`
- [x] Dot/menu/tooltip/plist are pure functions in `src/tray/model.rs`, tested on every platform. Smoke-tested only: the process starts and stays up; the icon itself still needs a look in the menu bar

### E4: Notifications and polish
- [x] Notify on conflict or error only (new diverged/error folder, drive newly missing), once per change, via `osascript` with text passed as an argument; quiet by default
- [x] Windows tray added in I3 (shared shell); Linux tray deferred (see docs/ideas.md), where `stemma tray` says so and exits

---

## Part F: Mac Mini operations (owner-approved follow-up)

### F1: Run at sign-in (`stemma service`)
- [x] `stemma service install|uninstall|status` for `serve`, `watch` and `tray`: a per-user launchd agent in `~/Library/LaunchAgents`, logs in `~/Library/Logs`
- [x] serve runs under `caffeinate -s`, with Homebrew on `PATH` (ffmpeg), `KeepAlive` and a 30 s throttle so a late-mounted drive is retried; install refuses an unmounted or uninitialized store
- [x] Plist text is a pure function with tests; `--print` and `--no-load` for inspection

### F2: Backup (`stemma backup --to`)
- [x] Incremental, hash-checked copy; safe while serving (`VACUUM INTO` first, objects after, database placed last)
- [x] Only writes into an empty folder or an earlier backup (marker file); never creates a missing mount point
- [x] `--mirror` (drop what the store dropped), `--deep` (rehash the backup), `--verify` (run `verify` on it); a damaged source object stops the backup and leaves the previous one intact
- [x] The backup is a store: `stemma verify --data-dir <backup>`, restore = point `--data-dir` at it

### F3: Pre-built previews
- [x] Background thread backfills the library newest-first and picks up new snapshots; uses at most one worker; recorded (even failed) previews are never redone; `serve --no-prebuild` turns it off

### F4: `stemma merge`
- [x] CLI front end to the web UI's merge: dry run unless `--yes`; `--ours/--theirs/--both <path>` and `--take`

### F5: Version graph
- [x] `GET .../log?all=1`, lane layout (`graphlayout.js`, tested with node), SVG view, List/Graph toggle
- [ ] Still to check by eye on the real library (the graph was screenshot-tested on mock data only)

---

## Part G: File labels, notes and favorites (owner-decided 2026-11-04, see docs/ideas.md)

- [x] Schema v14: `file_labels`, `file_notes`, `file_favorites`, keyed by (project, file content hash); never in a manifest
- [x] Repo: last-write-wins labels, append-only notes with deletion markers, per-user favorites; a forked project copies them; purge erases them for purged files; deleting a project or user cleans up
- [x] Web API under `/api/projects/{p}/filemeta` (viewers: favorites and notes; editors: labels; author or owner deletes a note; archived projects read-only)
- [x] Peer sync: `GET /api/peer/projects/{uid}/filemeta`, merged at the end of a pull; a failure there never stops the history pull
- [x] UI: marks in the file list, favorite/label/notes panel under the viewer
- [ ] Still to check by eye in a browser (API and assets smoke-tested on a real server only)

## Part H: File desktop (owner-decided 2026-11-04)

- [x] Manifest `dirs` (empty folders), omitted when empty so every existing id is unchanged; golden test; documented in `encoding.md`
- [x] `dirs` carried through checkout, zip, merge (three-way), purge/remove and uploads (merge mode keeps them, replace drops them)
- [x] `repo::edit`: mkdir/move/copy/delete/write applied to a manifest (never overwrites, no folder into itself, NFC + Windows/case rules)
- [x] `POST /api/projects/{p}/edit`: one version per batch, stale base is `409`, editors may start their own line, text up to 8 MiB
- [x] UI: icon/list desktop, selection (click, range, toggle, rubber band, keys), right-click menu, drag to move/copy, inline rename,
      pending-changes bar, get info, move-to dialog, in-browser text editor
- [x] Driven end to end in a real browser (headless Edge): menus, rename, drag, text edit, save, conflict, read-only, dark and phone widths

## Part I: Windows 11 application (design, not built)

Goal: on Windows 11 Stemma feels like Google Drive for desktop: an installer, a tray icon, folders that
sync by themselves, and optionally files that appear in Explorer without taking disk space. The CLI stays
the engine. Every GUI piece is a thin view over it, exactly as the macOS tray is a view over
`stemma status --json` (CLAUDE.md 13a). No sync logic in the GUI.

### Principles
- One binary, three roles. `stemma.exe` is the CLI, the background agent and the tray. Anything the app
  can do, the CLI can do and script. Nothing is GUI-only.
- Versions, not live documents. Drive overwrites; Stemma saves versions. Background sync keeps making
  `auto: ` versions on the device's own line, a divergence becomes a branch, and nothing is merged or
  overwritten silently (CLAUDE.md 4.3). The tray says "saved a version", never "synced over".
- Real files by default. DAWs need real files on disk, so a project folder is "always on this device".
  On-demand is an opt-in per link, for archives and old projects (see I4).
- Per-user, no admin. Installs under `%LOCALAPPDATA%`, runs as the user, never as a service account,
  so it sees the user's drives and credentials.

### I1: CLI parity on Windows (do first, no GUI), done 2026-11-06, built and tested on Windows 11 x64 (MSVC)
- [x] Config and state in `%APPDATA%\stemma` (credentials, links, hash cache, journal); `src/platform.rs` holds the
      OS edges (config/log dirs, user name, path simplify/compare, in-use retry, owner-only ACLs, BOM strip).
      The hash cache stays beside the credentials (not `%LOCALAPPDATA%`; see ideas.md); the "racily clean" guard
      is unchanged and its tests pass on NTFS. `config.toml`'s `data_dir` is found there too (was `HOME` only).
- [x] Tokens in **Windows Credential Manager** (`stemma:<server>`, DPAPI) for the real config folder;
      `credentials.toml` keeps user/device/expiry with an empty token. A `STEMMA_CLIENT_DIR` (and every test) uses
      the file; `STEMMA_CREDS=file` forces it. The folder, `credentials.toml` and `node.key` get an owner-only,
      non-inherited ACL (the `chmod 600/700` counterpart).
- [x] Paths: Rust's std already adds `\\?\` to long paths, so no code was needed; a 460-character path round-trips
      through snapshot and checkout with `LongPathsEnabled = 0`. `canonicalize` results drop the `\\?\` prefix
      where safe, and linked folders match case-insensitively (`C:\Music` = `c:\music`).
- [x] Atomic replace: std `rename` already replaces (MoveFileEx REPLACE_EXISTING); `install_new` keeps
      `hard_link`. Sharing violations (a DAW holding a file) retry about 5 s, then stop with a message naming the
      file; nothing is half-written, the verified download is kept and the rerun finishes.
- [x] Ctrl+C plus console close / log off / shutdown end `serve` gracefully. No ANSI colour is emitted, so no
      VT mode is needed.
- [x] Windows twins of the Unix-only tests: junctions and symlinks skipped, reserved names and trailing dots
      made through `\\?\` rejected, unpaired-surrogate names rejected, ACLs, Credential Manager, exec-bit carry-over.
      All end-to-end suites (`tests/*.rs`, real server binary, two folders) pass on Windows.
- [x] Bugs only Windows showed: flushing a read-only handle (backup), truncating an append-only handle (upload
      rollback), a BOM from PowerShell pipes becoming part of the password, the exec bit flipping to false on
      re-snapshot.

### I2: Agent that starts when you sign in
- [ ] `stemma agent`: one long-running per-user process that runs the existing watch loop for every link
      and writes status for the tray. Replaces running `watch` and `tray` as separate things on Windows;
      same code path as `stemma watch`, so the deletion guard, mid-sync abort and branch-never-overwrite apply.
- [x] `stemma service install|uninstall|status` for `serve` and `watch`: a per-user **Task Scheduler "At log on"
      task** `\Stemma\<kind>` (no admin, no stored password), hidden via `conhost --headless`. It runs
      `stemma service run`, a supervisor, because Task Scheduler's restart-on-failure does not cover a program that
      exits with an error: it restarts the agent 30 s after it stops, logs to `%LOCALAPPDATA%\stemma\logs`, holds the
      agent in a kill-on-close job and exits with the task's conhost (so `/End` and uninstall stop everything).
      Tested: kill → back in 30 s; store missing → refuses, retries, comes back when the store returns. For
      `tray` (2026-11-07): exit 0 (Quit) stops the supervisor, like launchd's `SuccessfulExit`; exit 75 ("Restart
      Stemma") starts it again at once; anything else waits the 30 s.
- [x] The server keeps the PC awake while the supervisor runs (`SetThreadExecutionState`; `--no-caffeinate` opts out).
- [ ] Single-instance guard with a named mutex; agent and CLI talk through `status --json` and a named pipe
      (local only, current-user ACL) for "sync now" and "pause". No network listener, no telemetry.

### I3: Tray app (Windows 11)
- [x] Mac parity (2026-11-07): `src/tray/mac.rs` became `src/tray/shell.rs`, shared by macOS and Windows
      (`tray-icon` + `tao`); only open-URL, notify and restart differ. Same dot, menu (folders, Sync now, Open
      web UI, Refresh, Restart Stemma, Quit), one-minute poll and notification rules. Child commands run with
      no console window. First run says new icons hide behind ^ and points at *Taskbar settings*.
      `stemma service install tray` registers `\Stemma\tray`. Smoke-tested: the icon process starts and stays up.
- [ ] Beyond the Mac: a distinct shape per state (not colour-only), light/dark taskbar awareness.
- [ ] Menu extras: last version time per folder, Pause 1 h / until tomorrow, Open folder in Explorer,
      Settings. Left click opens a small flyout (a webview of the existing local web UI page `/ui/tray`,
      later) and right click the menu.
- [x] Notifications via **Windows toast** (WinRT `ToastNotificationManager`), for now under PowerShell's
      AppUserModelID (script sent as `-EncodedCommand`, text in an environment variable, XML-escaped); the
      installer will set Stemma's own. Same rule as macOS: conflict or error only, once per change.
- [ ] First-run window for sign-in: server address, user, password or API token, "Pick a folder to keep in
      sync" (calls `stemma login` and `stemma link --create`). Always shows the equivalent CLI command.
- [ ] Settings page is the web UI served by the agent on loopback, not a second UI stack (no framework, per
      CLAUDE.md 3).

### I4: Explorer integration (the Google Drive part)
Tier 1, ships first: ordinary synced folders.
- [ ] A **Stemma** entry in the Explorer navigation pane (a registered shell folder pointing at the
      folders root), a pinned *Quick access* entry, and a custom folder icon.
- [ ] Windows 11 right-click menu (needs a **sparse MSIX package** with an `IExplorerCommand` handler, the
      only way onto the modern menu, otherwise it is hidden under *Show more options*): *Save version
      now...*, *Version history*, *Fork from this version*, *Copy link*. Each calls the CLI/local API.
- [ ] Per-file status in Explorer (synced, pending, conflict) through the Cloud Files API status
      columns rather than legacy overlay icon handlers (those are capped at 15 system-wide and
      OneDrive uses them up).

Tier 2, later and opt-in per link: **Files On-Demand** with the **Cloud Files API (cfapi, the same
mechanism as OneDrive)**.
- [ ] Register a sync root; the version's manifest becomes placeholders (name, size, icons, thumbnails
      from our previews) with no data. Opening a file hydrates it by fetching its chunks by hash through the
      `BlobStore` "missing, fetchable later" outcome (CLAUDE.md 9.2), verifying each chunk. Chunks make
      partial hydration and Range reads natural; `FETCH_DATA` callbacks read exactly the requested byte range.
- [ ] States match Drive: *online only*, *available on this device*, *always keep on this device*
      (pinned). Dehydrate when space is needed or on request.
- [ ] An edited, hydrated file is just a pending change: it becomes the next `auto: ` version on the device
      line, as in tier 1. A placeholder is never uploaded as a deletion or an empty file; dehydrated
      files are skipped by the scanner by their reparse tag.
- [ ] Open question: a DAW scanning a project of 3 000 placeholders will hydrate everything. Default stays
      "always keep" for project folders; on-demand is for archives and old versions (a read-only mount
      of *any* version could come from the same code).
- [ ] Not a replacement for the web UI: browsing history, forks and merging stay in the browser.

### I5: Packaging and updates
- [ ] Build `x86_64-pc-windows-msvc` and `aarch64-pc-windows-msvc` (Windows 11 on ARM is common); static CRT.
- [ ] **MSIX** installer (clean uninstall, per-user, the sparse package for I4, toast identity), plus a
      `winget` manifest and a portable `stemma.exe` zip for CLI-only users. Adds `stemma` to PATH.
- [ ] **Signing, owner-decided: build and install first, like the Mac.** `stemma install` (a script plus
      `cargo build --release`) puts the binary in `%LOCALAPPDATA%\Programs\stemma`, adds it to PATH and runs
      `stemma service install`. A binary built on the machine carries no download mark, so SmartScreen
      never sees it and no certificate is needed. **Caveat found 2026-11-06:** with *Smart App Control* on,
      Windows checks every unsigned executable's reputation regardless of the download mark, and blocked
      some local builds (debug `stemma.exe`, test binaries) while allowing others. Self-built installs on
      such machines need SAC off or a signed binary; this moves signing earlier for anyone with SAC on. The sparse package for the modern context menu does
      need a signature: on your own machines use a self-signed certificate imported once into
      *Trusted People* (`stemma install` does it, with a prompt). Real signing is only for handing a
      download to friends who do not build; options then, in order of preference: SignPath Foundation (free
      for open-source, needs the license decision), Azure Artifact Signing (about $10/month, identity
      validation, regional eligibility to check), or an OV certificate (hundreds of dollars a year, the key must
      live on a hardware token or cloud HSM). EV no longer skips SmartScreen warnings, so it is not worth it.
      Verify prices and eligibility when we get there.
- [ ] No auto-update phoning home (CLAUDE.md 2). `stemma update --check` and the winget route are
      user-initiated.
- [ ] ffmpeg is only needed on the server; the client does not require it.

### Build order
I1 (CLI works and is tested on Windows) -> I2 (agent, sign-in task) -> I3 (tray and toasts) -> I4 tier 1
(Explorer entry, context menu, status) -> I5 (installer) -> I4 tier 2 (Files On-Demand), which is the
biggest piece and should only start once everyone trusts tier 1.

### I6: Tailscale on Windows (reaching a node, hosting for friends)
Tailscale stays outside the binary: Stemma never calls the Tailscale API or any coordination server.
The client already accepts plain `http://` to `100.64.0.0/10` and `*.ts.net` (WireGuard encrypts it).
- [ ] **Hosting:** prefer `stemma serve --bind 127.0.0.1:8080` plus `tailscale serve --bg 8080`
      (tailscale.exe, HTTPS on `<pc>.<tailnet>.ts.net`, `--secure-cookies`, passkey RP id as in README).
      Second choice: bind to the machine's Tailscale IP only. Never `0.0.0.0` on Windows: it triggers the
      Defender Firewall prompt and may open the LAN. `stemma service install` prints which of these it set up.
      Never `tailscale funnel` (public internet); docs say so.
- [ ] **Host without a logged-in user:** a headless Windows PC should serve after reboot. For the host role
      only, install a Task Scheduler task "At startup" that runs as the user (password stored by Windows),
      or a real Windows Service when the data dir is on a fixed disk. Tailscale itself already starts
      before anyone signs in, as a service. The client agent stays a per-user at-logon task (I2).
- [ ] **Client:** `stemma login https://<pc>.<tailnet>.ts.net`; sharing a node to a friend's tailnet is done
      in Tailscale, not in Stemma. Agent retries with the existing backoff, so starting before Tailscale is
      connected or MagicDNS is up is harmless.
- [ ] **Status honesty:** when a folder is `offline`, the tray can tell *Tailscale is off or not connected*
      from *the server is down* by running `tailscale status --json` if `tailscale.exe` exists. Optional
      and local only; without it the tray says plainly "cannot reach <host>".
- [ ] Node-to-node peer sync over the tailnet uses the same URLs; no NAT traversal code of our own
      (docs/sync.md). Firewall: nothing to open on the tailnet interface when bound to loopback + serve.
- [ ] Docs: `docs/hosting.md` gets a Windows section (Tailscale install, `tailscale serve`, power plan,
      "Private" network profile, sleep, drive letters changing for USB drives, use a volume GUID path).

### Decisions (owner, 2026-11-04)
1. Files On-Demand: **yes**, to match the Mac's behavior (I4 tier 2 is in scope).
2. Signing: build-and-install like the Mac; sign only for distribution (I5).
3. A Windows machine is **both host and client** (I2, I6).
4. Shell: **tray plus the browser UI** for settings; no native settings window.

---

## Part J: Nodes, storage and push (owner-decided 2026-11-07)

Goal: from the localhost web UI, see what is stored and how big it is, link nodes and choose the direction,
fetch what is new, push branches, and manage projects and forks. **Every transfer is an explicit button press
that moves snapshots.** Nothing seeds versions around in the background; `watch` stays as it is (it only makes
`auto: ` versions on a device's own line) and node-to-node sync has no background mode.

Decisions (owner):
- Push uploads to a mirror line. The sender uploads snapshots, manifests and chunks; the receiver records them as
  `line@sender`, never touching its own lines. The receiver merges on its side with the existing merge dialog. Works
  when the pusher is behind NAT. Needs a per-project **push grant** on the receiver.
- Capacity is a configured limit, default 500 GB on this install, shown next to the drive's real free space.
  (Assumed decimal GB; say so if 500 GiB was meant.)
- Node management is admin only. Members see their own projects' sizes and sync state.
- No new crates. Existing rules hold: hash every object before storing it, conflicts become forks, no auto-merge.

### J1: Storage numbers and the limit
- [x] Per-project size on disk: **unique** bytes (only this project keeps them alive) and **shared** bytes (a fork or another project also uses them), so a plain sum never double-counts deduped chunks; plus **unreferenced** bytes (what `gc` would collect). Versions are those reachable from a project's lines, so a fork counts its origin's history.
- [x] Drive figures (total, free) for the filesystem holding the data dir in `src/platform.rs` (`df -Pk` on Unix, `GetDiskFreeSpaceExW` on Windows; no new crate); the store's own bytes from one listing of `objects/`; the server caches the report (2 min) and the in-use figure (1 min) so a page load never walks a 1 TB drive.
- [x] `GET /api/storage` (admin: whole store, drive, limit; member: only the projects they can see) and `stemma storage [--limit SIZE|none] [--json]`. Not done: the same fields in `stemma status --json` (the tray could warn near the limit), and per-snapshot added bytes.
- [x] `storage_limit_bytes` in `config.toml`; `stemma init` writes 500 GB (decimal); an older store has none until set. Editable with `stemma storage --limit` or the admin form (`POST /api/storage/limit`, browser only); a running server re-reads it within a minute. Enforced for web uploads (announced size, before ingest), pushes (per object, and up front via `push/have`'s `room`), fetches (estimated from file lists, before any chunk is downloaded). A free-space floor of 1 GiB applies even with no limit. Existing data is never deleted by the limit. Deliberately not refused: a local `stemma snapshot` (your own act; it warns), and small in-browser text edits (<= 8 MiB).
- [x] UI: Storage page with used/limit and drive bars, over-limit and 90% warnings, project table (size, only here, shared, lines, origin, nodes, last transfer).
- Tests: unique/shared accounting with forks, unreferenced bytes, missing objects counted, limit arithmetic and messages, size parsing/printing, `df` parsing, limit refusal writes nothing (web upload, push, fetch), config round-trip, member scoping.

### J2: Nodes page
- [x] Admin-only view listing linked nodes: fingerprint, address, last seen, live reachability, what each may do here and what we may do there.
- [x] Link a node: "create an invite code" and "link to a node" (address, code, optional name, optional **your address** so the other side can reach you, an explicit checkbox for plain http to a public address) over the same pairing code as the CLI (`peer::pairing::join`, shared). New: `peer add --my-url`, `POST /api/nodes/{peer}/address` to change a node's address.
- [x] Directions as per-project toggles: "↓ node fetches" (existing `allow`) and "↑ node pushes" (new push grant, set on the receiver); the other side's view comes from `hello`, which now lists the projects we may push into.
- Tests: grants per direction, 403 for non-admins, browser-only changes, address validation, pairing with and without an address (CLI over real HTTP), node page driven in a real browser (`tools/ui_check.mjs`).

### J3: Fetch ("what's new")
- [x] Big **FETCH** button: per linked node, asks for refs and the missing versions (reads and checks them, stores nothing) and shows new versions per project, which lines are new/updated, and about how many bytes; `stemma peer check [--json]` is the same from the CLI.
- [x] A second press (*download*) pulls with the existing puller (as a child process, polled); only adds `line@node` copies. Refuses up front, with numbers, when the download would pass the limit (UI and puller).
- Tests: preview matches the pull that follows and stores nothing, a refused pull downloads no chunk, a fetch under the limit works, driven in a real browser.

### J4: Push
- [x] `docs/sync.md` updated first; signed peer endpoints `push/have`, `push/objects/{hash}`, `push/finish`; bounded bodies (large ones only for paired nodes).
- [x] Receiver hashes every object and checks its kind (manifests get the same path rules as a pull) before storing; versions, signatures and `line@sender` mirrors are recorded only in `finish`, after everything is stored and every signature verifies. Never moves the receiver's own lines, never advertised onward, refused without a push grant (ungranted looks nonexistent), refused past the storage limit (up front and `507` per object).
- [x] `stemma peer push <node> <project> [--line L ...] [--dry-run] [--json]`, `peer allow-push|deny-push`.
- Known limit: the receiver must already have the project (matched by `uid`); pushing a brand-new project is not supported (fetch it first). A large chunk is not resumed mid-object.
- Tests (in memory and over real HTTP): arrives as a mirror and the host's `main` does not move, pushing again sends nothing, preview sends nothing, corrupt object rejected with nothing recorded, interrupted push resumes, forged signature / missing piece / bad line name record nothing, no room refuses before sending, ungranted 404, grants revoked, only own lines pushable, stranger can't send large bodies.

### J5: Branches, merging and project management in the UI
- [x] **Push...** on a project's page (admins), for the line being viewed, with a preview and a confirm. The receiving owner sees the incoming `feature@alex` banner and the existing merge dialog (unchanged).
- [x] Project management table on the Storage page: size, only here, shared, lines, fork origin, which nodes may fetch (↓) or push (↑), last fetch/push, plus open / fork / archive / delete in one place.
- Not covered by an automated browser test: merging a pushed line (the merge path is the existing, already tested one).

### J6: Look and docs
- [x] Storage and Nodes in the dither style, light and dark, phone width; checked in a headless browser against two throwaway nodes with mock data (`node tools/ui_check.mjs [--shots dir]`, 24 checks; no horizontal scroll at 390 px).
- [x] README screenshots (storage, nodes; the push dialog is described, not pictured, since its dithered backdrop makes a large PNG); `docs/sync.md`, `docs/architecture.md`, `docs/hosting.md`, README.

Build order was J1, J2, J3, J4, J5, J6.

## Part K: Sync page in the tray (owner-decided 2026-11-07; superseded by Part L)

The tray's own page was removed. Its goals (mode, live state, actions, differences and branches) are the web UI's sync screens, built in Part L.

Goal: clicking the tray opens a live page on this machine (`127.0.0.1`, random port, served by the
tray process) that shows and drives sync for this device, Google Drive style. Each device declares
its mode once, in the page:

* Folder mode: the device syncs linked folders to one server with its own token (`link`,
  `sync`, `watch`). It stores no history and has no node identity.
* Node mode: the device runs its own store and `node.key`, pairs with peers, and pulls or
  pushes whole projects (`peer add/allow/pull/push`). It can also run folder links to its own store.

A device may hold both: node mode with folder links to itself.

K1. **Mode and local page.** DONE (uncommitted). Mode in `device.toml` in the client config dir (`src/client/device.rs`,
default folder). The tray serves the page on `127.0.0.1` on a random port (`src/tray/page.rs`, `page.html`, std
only). Host check, CSP, and a per-run token on every change. Menu: "Open sync page" (kept "Open web UI").
Refreshes every 3 s from the tray's own status poll. Not yet: a port file (one tray per user), SSE (polling used),
peer views (K2).
K2. **Live status.** DONE (uncommitted). `stemma peer status --json [peer]` (new). In node mode the page shows
copies from peers with each line's state, cached 5 s per request. Folder states were already live (K1). Not yet:
SSE (polling used); peer rows are read only; no per-line actions (K3). Needs `data_dir` in the tray's user
config to read the node's store (otherwise the page shows the error).
K3. **Actions.** "Sync now" and "Pull" / "Push" per folder or per project, run as separate processes.
Push and pull show a preview first, as J4 does. Every state-changing endpoint carries the CSRF check.
K4. **Drag to link.** Drop a folder on the page to link it to a project. A project pulled from a peer
but not linked here shows "Link to folder…".
K5. **Differences and branches.** Per project: local, server or peer, shown side by side. Diverged
lines show timestamps and authors. Each file has a preview (waveform and audio, image thumbnail, text
diff). Pick a side per file or keep both, then snapshot and push or keep it local. Reuses the merge
engine (M14, F4); new work is the UI and per-file choices.
K6. **Docs and tests.** Test the mode and state logic and the endpoints like the existing status tests.
Headless-browser check (`tools/ui_check.mjs`) and screenshots per the README rule.

Timestamped comments on audio are dropped for now (owner, 2026-11-07). Snapshot notes stay (Part G).

## Verification
- Per milestone: `cargo fmt --check && cargo clippy -- -D warnings && cargo test`.
- After M5: scripted CLI e2e (init → snapshot → fork → checkout → `diff -r`).
- After M7/M9: `stemma serve`, browse with the browser tooling, test Range with `curl -r`, view waveform on a real WAV.
- Final: all 8 acceptance tests green on CI matrix.

## Open items to confirm during build
Project name, license, fork-project vs fork-line default in UI (§15 Q2–Q4).

## Part L: Files-only reconcile and the local web UI (owner-decided 2026-11-08)

Designs: the "Stemma Local Sync" design canvas. A computer with no store follows folders on a node; a diverged folder is
reconciled in the web UI. See `docs/sync-model.md` (Files-only mode) for the model.

- [x] `client::reconcile`: three-way comparison (base, theirs, mine) into a plan: add / replace / delete, conflicts (both
      modified, both added, mine or theirs deleted), mine-only; keep-both naming; `resolve` needs a choice for every conflict
- [x] `client::mergeapply`: applies a plan. Fetch and verify everything first; re-check each file just before it changes; copies of
      files the node has never seen go to `.stemma-trash/<time>/` first (hard link, so the destination is replaced in one step);
      an interrupted apply is finished by planning again
- [x] `client::stash`: set changes aside and put them back (the same three-way rules with the roles swapped)
- [x] `client::flow`: inspect (read-only; offline via a cached base file list), apply, stash, reapply, take theirs (pushes first by
      default), follow a project; JSON views shared by the CLI and the web API. `stemma reconcile` is the command line
- [x] `client::scope`, `client::overview`: whole node or chosen projects; folders' states plus projects not followed
- [x] Local API `/api/local/*` (`server::local`), mounted in a node's logged-in area and in client mode
- [x] Client mode: `stemma serve` with no data directory configured serves the main app (folders only) and the local API on loopback only,
      behind a token cookie (host check, custom header on changes, same-origin check); a configured-but-missing store is still an error
- [x] Web: `folders.js`, the `#/folders` section of the main app: set up (connect, scope, mode, bring projects in), overview,
      reconcile (files that differ, versions side by side, four ways forward), plan, stash banner. One app, one top bar and theme;
      with no store the app boots without sign-in and shows a short nav (folders, set up). `/local.html` only redirects
- [x] Folders inside projects: a project's page shows the folder(s) following it beside the node's version (`GET /api/local/project`);
      the project list shows what follows what (`GET /api/local/overview?peek=1`, which never waits for a look)
- [x] The last look is out of date when links.toml, credentials.toml, scope.toml or device.toml change, so a folder linked from the
      command line shows up at once
- [x] Push guard counts files whose content is really gone, not paths: reorganizing a folder (every file moved) is not a mass
      removal; a real one is still refused, and the page offers "push anyway" (`force` on `/api/local/push`)
- [x] `stemma watch` is read-only: hourly look, prints state changes, never sends or changes anything (auto-push removed;
      `--quiet` is accepted and ignored so installed services still start). The tray polls hourly, "Check now", "Open sync"
      replaces "Sync now" and its own page
- [x] Tests: unit (reconcile, mergeapply incl. a crash at every step, stash, flow, scope, overview, gate), end-to-end against a
      real server (`tests/files_only.rs`, `tests/local_api.rs`, watch in `tests/client_sync.rs`) and the headless-browser run
      (`tools/ui_check.mjs`: connect, follow, diverge, preview both sides, choose, plan, apply, push, phone width)
- [x] A followed folder that was moved or deleted: `relink` points the link at the new place (the folder must hold files; the saved
      state for the folder moves with it) and `unfollow` removes the sync and its saved state. Neither touches a file or the node
- [x] Choosing a folder: each project not followed comes with a suggested folder (an existing one named for it, else new in
      `~/Music`); the in-page folder list says that "use" picks the open folder. (A native OS dialog was tried and dropped:
      the owner did not want the server running AppleScript.)
- [x] Fix: the client-mode server now writes `local-url` for the tray to open (it never did)
- [x] Client web cache: `client::webcache` keeps listings and small previews in the system's cache folder (per account per node, 512 MiB, least
      recently used first, cleared on sign-out); `server::node_proxy` revalidates with the node and answers from disk, and serves what was kept when no
      node answers. An allowlist decides what is kept. Replaces `projects-cache.json`
- [x] Service worker (`sw.ts`) for browsers and home-screen apps on a node: the same allowlist in Cache Storage, plus the app itself; never touches Range
      requests or original files; refused by client mode (404) so nothing is kept twice; cleared on sign-out
- [x] Transfers that are cut off keep what moved and can be resumed: fetched files and partials stay as temporary files (Range to carry on, hash over the
      whole file), `client::resume` notes the operation and how far it got per folder, the node's upload session is kept and re-declaring a received file
      does not ask for it again, a big file carries on with its part when the content matches, `POST /api/local/resume` runs it as a job with a button
> **TODO (Mac mini): live tray, matched to the web UI.** Run these on the Mac mini, with the drive attached and the
> live services, not in the dev environment.
>
> - [x] **Tray reads activity.** The tray reads `local-url` (server address and token) and polls `GET /api/local/activity` (1 s while busy,
>       4 s idle) and shows uploads and downloads with the page's progress line. Flow: `docs/sync-model.md`, "Live status".
> - [x] **Tray "Check now" also refreshes the server's look.** `POST /api/local/check` with the token, then the tray runs its own look
>       (`stemma status --remote`; same folders, same node), so the tray and the page agree at once. The token removes the auth problem that blocked this before. Background
>       look stays hourly (owner-approved design, §13a2); only the on-demand path changes.
> - [ ] **Verify on the Mac mini** (needs a `stemma serve` that writes `local-url`, that is, the sync-only server; a node server with a store has
>       no token, so the tray falls back to the hourly look there): copy a file into a followed folder, check the tray and page within a minute; start a download in
>       the page and check the tray shows it (dot amber, row with progress); then check the page and tray match. Check the logs
>       (`/check-logs`) for errors.
> - [x] **Decide:** the tray's poll interval for the look. Owner (2026-11-24): every 15 minutes; §13a2 and `docs/sync-model.md` say so. `stemma watch` stays hourly.

- Not done: unticking single files in the plan (a plan is applied whole; choose "mine" for a conflict instead); clearing the
  recovery folder from the UI (it is never deleted automatically); per-folder line choice in set up (folders follow `main`);
  the README screenshots for these screens (the screenshots rule applies before the PR)

### Pages merged, preview cache visible
- [x] Storage moved into settings (`#/settings/storage`); sync, folders and nodes share one page (`#/sync`, `#/sync/folders`, `#/sync/nodes`). `#/storage`, `#/nodes` and `#/folders` still land there; a folder's own screens (`#/folders/folder`, `plan`, `setup`) keep their routes. A computer with no store still shows only the folders screens.
- [x] Preview cache window on the storage tab: files and bytes per kind, clear one kind or all (derived files only; failed records are forgotten too, and the pre-builder starts over). `GET /api/storage/previews`, `POST /api/storage/previews/clear` (admin).
