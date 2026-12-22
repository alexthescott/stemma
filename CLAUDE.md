# CLAUDE.md: Stemma

> **Stemma**: a stemma is a family tree of manuscript versions. The name lives in one place (`Cargo.toml` + `const APP_NAME`).

## What this is

A self-hostable, cross-platform **collaborative file hub for creatives** (musicians first, visual artists second): one Rust binary, a content-addressed versioned store, and a web UI for browsing, previewing and versioning. The owner is a working musician; projects are DAW sessions plus gigabytes of audio. The live instance is a Mac Mini with the store on a USB drive.

The full design is in **`docs/spec.md`**. Read the relevant section before changing that area; §4, §5 and §8 are file-format and cross-platform commitments.

## Current scope

Built: the single-node store and web UI, multiple accounts with per-project access, passkeys and API tokens, signing in on one node with an account of another (the home node vouches), signed snapshots, explicit node-to-node pull and push, public share links (password and expiry, `docs/decisions/2026-12-19-share-links.md`), timestamped comments on audio and per-file play counts (`docs/sync.md`, "Labels and notes"), offline listening and share-sheet upload on remote devices (`docs/architecture.md`), files-only folder sync with reconciliation, the status tray, and the web UI in a window of its own (`docs/architecture.md`, "The window").

Still out of scope:

- Real-time co-editing, and any automatic merge. Diverged histories are two heads; the person decides.
- DAW plugins, project parsing or path rewriting.
- Comments on anything but audio, and public share links that lack a password or an expiry.
- Video transcoding. (Taking the sound out of a video as wav or mp3 is in scope: `docs/spec.md` §6a.)
- Cloud-specific code. Blob storage stays behind the `BlobStore` trait.
- Telemetry, analytics or network calls home. Ever. The only exception is "check for updates" (tray menu, settings ▸ about): a person presses it, it asks github.com's release list once, sends nothing about them and downloads nothing (`src/net/update.rs`). Nothing checks by itself.

## Rules that always apply

- Object writes are atomic (`tmp/`, fsync, rename) and idempotent. Never delete from the data directory except through the documented commands.
- Refuse to start on a missing or uninitialized `data_dir`; never create an empty store on the boot volume.
- Never join user-supplied strings onto filesystem paths. Never render user HTML or SVG inline in the app's origin.
- Stream files; never load a whole file into memory.
- Bind to `127.0.0.1` by default.

## Repository layout

```
src/main.rs        CLI entry
src/model/         hashes, manifests, snapshots, canonical encoding
src/platform.rs    OS paths, the clock, fsync of folders, atomic writes
src/store/         BlobStore, LooseFileStore, chunking
src/db/            SQLite schema and append-only migrations
src/ingest/        folder walking, normalization, ignore rules
src/identity/      node keys, request signing
src/net/           HTTP client, server addresses, client errors
src/repo/          operations over the store and database
src/peer/          node-to-node pairing, pull, push
src/client/        linked folders: sync, reconcile, status
src/preview/       thumbnails, waveforms, worker pool
src/server/        axum routes, auth, streaming; src/server/routes.rs lists every address
src/service/, src/service.rs, src/tray/   background service and status icon
src/cli/           the command line
src/web/           frontend: edit ts/, assets/*.js are generated
tests/it/          end-to-end tests, one target
tools/             regress.sh, comment_check.py, ui_check.mjs (runner) + ui/ (harness, one file per scenario), perf_baseline.py
packaging/         release packages: ffmpeg/ (LGPL build), macos/ (.app, .dmg), windows/ (installer), linux/ (.deb, AppImage), licenses/
docs/              spec.md, encoding.md, architecture.md, sync.md, sync-model.md, hosting.md, install.md, release.md, ideas.md, known-bugs.md, decisions/ (ADRs); README.md indexes them all
```

Layers run in that order, lowest first (`tests/it/layers.rs`).

## 12. How to work in this repo (instructions for Claude Code)
 
1. **Read this whole file first**, and `docs/spec.md` for the part you are changing. Before anything large or hard to reverse, post a short plan and wait for the owner's go-ahead on anything that contradicts this file or the spec.
2. **Build bottom-up and test as you go**: encoding and hashing, then chunking and the blob store, then manifests and snapshots, then SQLite and CLI, then the server, then previews, then UI. The core (store + model) must be solid before any UI.
3. Small, focused commits with clear messages. Run `cargo fmt`, `cargo clippy -- -D warnings`, and `cargo test` before every commit.
4. Do not add features outside the current scope below. If you notice a later idea, add a line to `docs/ideas.md` and move on.
5. When something here is ambiguous or a decision would be hard to reverse (on-disk format, hash encoding, schema), **ask the owner** instead of guessing. Everything in `docs/spec.md` §4 and §5 is effectively a file-format commitment once real data exists.
6. Never delete or overwrite anything in the data directory except through the documented commands. Any code path that removes objects must have a test and, where destructive, a `--dry-run` default.
7. Keep the web UI fast and calm: plain, legible, dark-mode friendly, large touch-friendly targets. Media should be the star. No heavy frameworks.
8. **Screenshots before every PR.** Before opening (or updating) a pull request that changes the web UI (or any user-visible behavior), update `README.md` with fresh screenshots (stored under `docs/screenshots/`) so the README always matches the current look. Rules:
   - Capture them **without taking over the user's screen**: use a headless browser (for example headless Chrome/Chromium/Playwright `--screenshot`) or the built-in browser pane against a throwaway server, never full-screen desktop capture or computer-use that moves the mouse, steals focus, or covers windows.
   - Run the server against a **temporary data dir seeded with mock data** (never the owner's real library or USB store), on a spare localhost port, and shut it down afterwards.
   - Cover at least: project list, project page (file tree + history), and the file viewer (audio/image). Add shots for new screens. Screenshots are dark theme only; no light copies.
   - Commit updated screenshots with the README change, in the same PR. Individual commits and pushes to a branch don't need them. If screenshots genuinely can't be captured (for example no headless browser available), say so and ask before opening the PR rather than skipping silently.
   - Keep images small (downscale/optimize; PNG or WebP) so the repo doesn't bloat.

## 13. Running on the Mac Mini (operational notes)
 
- Format the USB drive **APFS** (or Mac OS Extended). Avoid exFAT/FAT for the store: poor crash behavior and no reliable fsync/rename atomicity guarantees. Initialize with `stemma init --data-dir /Volumes/<DriveName>/stemma`.
- Prevent sleep while serving: `caffeinate -s stemma serve` (or set Energy settings to never sleep the computer).
- Install ffmpeg: `brew install ffmpeg`.
- To start when the owner signs in, use launchd (see §13b for the live instance's services and the `/redeploy` skill).
- A single USB drive is a single point of failure. Unless a second node pulls from this one (`stemma peer pull` / `peer push`), keep a periodic second copy of `<data_dir>` on another drive or offsite (rsync, or Backblaze B2 at roughly $7/TB/month). `stemma verify` should be run before backing up.

## 13a. Status tray (owner-approved)

A small menu-bar app (macOS and Windows; Linux deferred) that shows backup and sync state, like Google Drive's tray icon, for both the hosting node and a syncing client. It is a thin view over `stemma status --json`; no sync logic lives in the tray, and it never changes a folder (it opens the web UI's sync screens). Built in `docs/archive/BUILD_PLAN.md` Part E. Local IPC only, no telemetry. **Quit Stemma** quits the application, not only the icon: it stops the installed server and watcher (`service::QUIT_STOPS`), which stay installed and start again the next time the owner signs in.

## 13a2. Files-only sync and the local web UI (owner-approved)

A computer that only syncs folders doesn't keep a store; the node is the source of truth. A diverged folder is reconciled in the web UI (the `#/folders` section of the main app, opened on the node's own computer, or served by `stemma serve` with no data directory configured; never from another device, see "Which page am I?" in `docs/sync-model.md`; a project's page shows its local folder beside the node's version), with `stemma reconcile` as the same thing on the command line. Pushing, bringing changes in, stashing and taking theirs are always explicit; the only background work is read-only: a look at each folder (hourly by `stemma watch`, every 15 minutes by the tray, every 5 minutes by the server on the folder's computer) and the tray's check of each line's head every 60 seconds. Anything that would replace a file the node has never seen keeps a copy in `.stemma-trash/` first. See `docs/sync-model.md` (Files-only mode) and `docs/archive/BUILD_PLAN.md` Part L.

## 13b. Working notes for Claude (learned from past sessions)

**The live instance on this Mac** is run by launchd, not by hand: `app.stemma.serve` (127.0.0.1:9000, store `/Volumes/Stemma/stemma`), `app.stemma.watch`, `app.stemma.tray`. Logs: `~/Library/Logs/stemma-{serve,watch,tray}.log`. The installed binary is `~/.local/bin/stemma`. Never run a second `stemma serve` against the live store.

**Docs are the source of truth for why**: `docs/README.md` indexes where each rule lives (design docs and `docs/decisions/` ADRs). Comments keep only hazards and contracts and point at a doc for the rest (`// why: docs/sync-model.md, "Files-only mode"`); when a rule changes, change the doc first. `/comment-audit` enforces this, and the `comments` regress stage fails on a pointer to a missing doc or heading.

**Logging**: service output goes through `log_info!` / `log_warn!` / `log_error!` / `log_debug!` / `log_warn_once!` (`src/logging.rs`): one line per event, local time with offset, `[component]`. Log what was refused or failed, background work starting and finishing, and slow requests; never tokens, cookies, passwords or bodies (`server::tests::the_log_names_refusals_by_route_and_never_holds_secrets`). `STEMMA_LOG=debug` for more. CLI output meant for a person stays plain `println!`/`eprintln!`.

**Layering**: `tests/it/layers.rs` fails if production code imports from a higher module layer. If a new module needs a place, add it to the `LAYERS` table there; don't add exceptions to get past it.

**Measuring**: `python3 tools/perf_baseline.py OUT.json [--builds]` times the store commands, API, page load and (with `--builds`) compile and test runs on throwaway data. Measure before optimising; machine drift can move a number by 40% between sessions, so compare two binaries in the same session (`--stemma PATH`).

**Security and performance checks (programmatic)**: `tests/it/hygiene.rs` pins, per file, every `unsafe`, `Command::new`, `format!`-built SQL, `unwrap`/`expect` in request-handling modules, and URL literal; adding one fails the test until you review it and update the table (and say why in the commit). `cargo audit` (stage "advisories" of `/regress --full`; config and the reasoned exceptions in `.cargo/audit.toml`) scans `Cargo.lock`; install once with `cargo install cargo-audit --locked`. `tools/perf_check.py` measures a throwaway store and fails past the ceilings in `tools/perf_budget.json` (about 5x the measured numbers: it catches a quadratic loop or a lost cache, not 10%). Tighten a budget when a deliberate speed-up lands; raise one only with the measurement that justifies it.

**Regression rule**: every bug fix comes with a test that fails without it (Rust test for logic/server, a `check()` in `tools/ui_check.mjs` for UI). Run `/regress` (quick) before every commit and `/regress --full` when `src/web/` or `src/server/` changed.

**Skills (in `.claude/skills/`)**: `/regress` (tools/regress.sh battery), `/redeploy` (build release, install, kickstart services), `/check-logs` (scan the service logs), `/screenshots` (UI check + README images), `/comment-audit` (prune comments in a diff; rationale goes to `docs/decisions/` ADRs). Use them instead of improvising the commands.

**Environment gotchas**
- `cargo` is not on the default PATH: prefix with `export PATH=/opt/homebrew/opt/rustup/bin:$PATH`.
- Install the binary with copy-to-`.new` then `mv`, never `cp` over the running file.
- Scratch/test data goes in the session scratchpad, never the live store. Test servers use spare ports (18480+), never 9000.
- Schema changes are append-only migrations in `src/db/mod.rs`; migrations run on startup, so "migrate and re-serve" is just `/redeploy`.

**Git conventions (as practiced)**: "commit" means commit only; push only when the user says push. Work happens on feature branches; when asked to "make sure it's all in main", verify every origin branch is merged before deleting WIP branches. Run `cargo fmt`, `cargo clippy -- -D warnings`, `cargo test` before commits.

**Frontend**: edit `src/web/ts/*.ts`, never the generated `src/web/assets/*.js`; run `npm run build` and commit both (`npm ci --ignore-scripts` once to get `tsc`). Server JSON shapes live in `src/web/ts/model.d.ts`; give each `get<T>()` / `post<T>()` a type from there. The UI must work on iOS Safari (no double-tap zoom on buttons, lock-screen media controls, safe-area insets) and stay lowercase/1-bit per the design memory.

## graphify

This project has a knowledge graph at graphify-out/ with god nodes, community structure, and cross-file relationships.

Rules:
- When graphify-out/graph.json exists, use the graph before your first grep, search or source-file read for a codebase question, and put this rule in every subagent prompt that explores code. For a precise structural lookup, run a terse `file:line` command — `graphify def NAME`, `graphify callers NAME` / `graphify callees NAME` (add `--depth 3` for callers of callers), `graphify chain FROM TO`, `graphify importers FILE`, `graphify tests NAME`, or `graphify outline FILE`; `callers` already cross-checks with rg, so do not grep again to confirm. Use `graphify query "<question>"` for a broad question about how a feature spans files. Read raw files only for the lines these commands point to. Use `graphify path "<A>" "<B>"` for relationships and `graphify explain "<concept>"` for focused concepts. When the answer is under a Markdown heading, `graphify section "<heading>"` prints that section's text, so the .md need not be opened. These return a scoped subgraph, usually much smaller than GRAPH_REPORT.md or raw grep output.
- If graphify-out/wiki/index.md exists, use it for broad navigation instead of raw source browsing.
- Read graphify-out/GRAPH_REPORT.md only for broad architecture review or when query/path/explain do not surface enough context.
- After modifying code, run `graphify update .` to keep the graph current (AST-only, no API cost).
- graphify-out/ is gitignored and local to each checkout (each worktree needs its own build). Build code-only, never with an LLM backend: `GRAPHIFY_BACKEND=none GRAPHIFY_QUERY_LOG_DISABLE=1 graphify update .` (about 11 s). `graphify outline` can pick the wrong file among the many `mod.rs`; check the path it prints.
