# Stemma — Phase 1 Build Plan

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

### M0 — Toolchain & scaffold
- [x] Install stable Rust via rustup (with approval); verify `cargo --version`
- [x] `git init`, `.gitignore`, `Cargo.toml` (name `stemma`, edition 2021), `APP_NAME` const
- [x] Directory skeleton + empty modules compile
- [x] `README.md` stub, `docs/ideas.md`, copy this plan to `docs/BUILD_PLAN.md`
- [x] GitHub Actions CI: fmt + clippy + test on macOS/Linux/Windows

### M1 — Hashing & canonical encoding (§4.1)
- [x] `model::hash` — `Hash([u8;32])`, hex encode/parse, BLAKE3 helpers (streaming)
- [x] `model::{Manifest, ManifestEntry, Snapshot}` types incl. `format_version`, reserved `signature`/`author_pubkey` (absent in v1 encoding)
- [x] Canonical sorted-key JSON encoder + decoder
- [x] `docs/encoding.md` spec
- [x] **Test 7:** golden tests with hard-coded hashes (manifest, snapshot, empty manifest, unicode paths)
- [x] Determinism tests (field/entry order independent)

### M2 — Chunking & blob store (§4.1, §5)
- [x] `BlobStore` trait: `has/get/put/delete/list`, with a "missing, fetchable later" outcome
- [x] `LooseFileStore`: `objects/ab/cdef…`, tmp-write → fsync → rename, idempotent put
- [x] Optional verify-on-read
- [x] Streaming FastCDC chunker (min 256 KiB / avg 1 MiB / max 4 MiB as config consts), computes file_hash while streaming
- [x] Reassembly writer (streaming)
- [x] **Test 1:** round-trip incl. empty file, exact-boundary sizes, >4 GB-safe (u64 sizes; large case via sparse/ignored test)
- [x] **Test 3:** small edit in large file → few new chunks
- [x] Crash-safety test: torn tmp file never visible at final path

### M3 — Data dir, SQLite & core ops (§4.2, §4.3, §5)
- [x] Data-dir layout, `config.toml`, `LOCK` file, refuse-to-start if uninitialized/missing
- [x] Config resolution: `--data-dir` > `STEMMA_DATA_DIR` > `config.toml`
- [x] Schema + migrations (WAL mode)
- [x] Repo API: create project (+`main` line), commit snapshot (advances head, sets parent), resolve `<snapshot|line>` refs
- [x] Fork line, fork project (lineage recorded, zero copy)
- [x] **Test 4:** fork project adds zero chunk files
- [x] **Test 2:** same folder twice → identical manifest/snapshot IDs (injectable clock)

### M4 — Ingest (§8)
- [x] Folder walker (no symlink following, skip + record warnings)
- [x] Path normalization: relative, `/`, NFC; reject non-UTF-8
- [x] Case-insensitive collision detection with clear message
- [x] Windows-invalid name checks (reserved, trailing dot/space, `<>:"|?*`)
- [x] Default ignore list (`.DS_Store`, `Thumbs.db`, `desktop.ini`, `._*`, `*.tmp`, Ableton `Backup/`), per-project config, always exclude data dir
- [x] Executable bit capture; streaming ingest of large files
- [x] **Test 8:** normalization & collision tests (NFC/NFD, case clash, reserved names, symlinks)

### M5 — CLI (§7)
- [x] `clap` skeleton; `init` (interactive admin password via argon2id)
- [x] `project create`, `snapshot`, `log`
- [x] `fork`, `fork-project`
- [x] `checkout` (empty target dir only, restores exec bit, streaming)
- [x] `verify [--project]` — **Test 5:** detects corrupted + deleted chunk
- [x] `gc [--dry-run default]` with explicit `--delete`-style confirm flag; reachability from all snapshots/heads/forks across projects — **Test 6:** property-style random fork/snapshot graphs
- [x] End-to-end CLI integration test (init → snapshot → fork → checkout → byte-compare)

**Checkpoint:** core is solid; review with owner before touching the server.

### M6 — Server foundation & auth (§10)
- [x] `axum` app, embedded assets via `rust-embed`, `serve --bind` (loopback default; non-loopback needs explicit flag + warning)
- [x] Login/logout, argon2id verify, 256-bit session tokens stored hashed, cookie `HttpOnly; SameSite=Lax` (+`Secure` when HTTPS)
- [x] CSRF protection on state-changing routes
- [x] Login rate limiting
- [x] Auth middleware; tests for unauthenticated access, CSRF, rate limit

### M7 — Read-only web UI & file serving (§7)
- [x] JSON API: projects, lines, snapshots, tree for a snapshot
- [x] File streaming endpoint through manifest paths + `BlobStore` (never joins user paths), correct `Content-Type`/`Content-Disposition`, **HTTP Range** support, SVG served as image/sandboxed only
- [x] Zip-version download (streamed)
- [x] Frontend (vanilla ES modules, dark-mode friendly): login, project list with fork-origin badge, project page (file tree, history, line picker), text/markdown viewer (sanitized), download button
- [x] Range-request tests

### M8 — Write actions in UI
- [x] "Fork from this version" (project fork default; line fork secondary — confirm default w/ owner, §15 Q3)
- [x] Simple line/history view
- [x] Create project from UI

### M9 — Previews (§6)
- [x] `ffmpeg`/`ffprobe` detection at startup + UI banner when missing
- [x] `previews` table + content-hash-keyed cache under `previews/`
- [x] Bounded background worker pool; failed → `status=failed`, no hot-loop retry
- [x] Image thumbnails 256/1024 (`image` crate; ffmpeg fallback else icon)
- [x] Audio: ~2000-peak waveform JSON via ffmpeg mono PCM; streaming proxy (Opus/AAC) for WAV/AIFF/FLAC
- [x] UI: thumbnail grid, image viewer, waveform audio player, pending/failed states, generic icon by extension

### M10 — Hardening & docs
- [x] `docs/architecture.md`, README (Tailscale/reverse-proxy note, Mac Mini ops from §13)
- [ ] Windows/Linux CI green (repo is private; not verifiable from the build machine, check the Actions tab)
- [x] >4 GB handling reviewed and tested (5 GiB streaming test; zip64 verified with a 10.4 GB zip). Windows long paths documented as untested (README, ideas.md)
- [x] Full acceptance-test checklist (tests 1–8) confirmed passing
- [x] Manual run-through on a real library (SCOTTY_MUSIC, 1,125 files / 10.4 GB): snapshot, dedup, forks, verify, checkout diff, Range, thumbnails, 30-min waveform, streamed zip

### M11 — Stretch (only after M10)
- [x] Browser drag-and-drop folder/zip upload → snapshot (staging session, summary/diff, merge or replace, zip unpack with zip-slip protection; 15-check headless-browser test + 1 GiB streaming test)

---

## Verification
- Per milestone: `cargo fmt --check && cargo clippy -- -D warnings && cargo test`.
- After M5: scripted CLI e2e (init → snapshot → fork → checkout → `diff -r`).
- After M7/M9: `stemma serve`, browse with the browser tooling, test Range with `curl -r`, view waveform on a real WAV.
- Final: all 8 acceptance tests green on CI matrix.

## Open items to confirm during build
Project name, license, fork-project vs fork-line default in UI (§15 Q2–Q4).
