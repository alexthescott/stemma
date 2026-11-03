# Ideas (post-Phase 1)

* Resumable uploads and skipping unchanged files client-side (needs a hash exchange before sending bytes).
* Upload progress that survives a page reload; per-file retry in the upload dialog.
* Preserve empty directories (an optional manifest field).
* An option to *store with a mapped name* for Windows-invalid names instead of rejecting the folder (needs a format decision).
* Windows long-path (`\\?\`) handling in ingest and checkout.
* Per-DAW "collect all and save" helpers and path-rewrite adapters (CLAUDE.md §9).
* Debounced file-watcher auto-snapshots.
* Richer DAG view in the UI (SVG graph with merge edges).
* `launchd` plist and `stemma install-service`.
* Signed snapshots (ed25519) and Phase 2 sync over Tailscale/iroh.
* Video poster frames and proxies.

## Tray on Windows and Linux
`stemma tray` is macOS only. `src/tray/model.rs` (dot, menu text, notifications) is platform
neutral and already tested everywhere; a Windows or Linux shell only needs its own icon/menu/event
loop and a notification call (Linux tray support varies by desktop, so check AppIndicator first).

## Left over from sync (see docs/sync.md "Not done")
* Prune mirrors of lines the peer deleted; offer it in `peer status`.
* Push (so a node behind NAT can be the active side), and pairing that works both ways at once.
* Per-user signing keys; optional backfill signing for versions this node can prove it made.
* Serve and fetch very large manifests as streams instead of reading them whole.
* A CLI `merge` for diverged lines (today: web UI only).
* Optional auto-purge of archived projects after N days (archiving currently keeps them until someone deletes them permanently).
* Per-file metadata that travels with the content: color labels, notes, and a favorite flag (Phase 3, with comments). Keyed by file
  content hash so a label follows the same audio across versions and forks; stored beside the manifest, never inside it, so it never
  changes an object's identity. Needs a decision on how it syncs between nodes (conflicts become forks, per CLAUDE.md §4.3).
* Pre-build previews (waveform + metadata first) in the background when a snapshot is created, with a low-priority backfill for the
  existing library and prefetch of the audio files in the folder being browsed.
