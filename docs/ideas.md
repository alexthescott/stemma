# Ideas (post-Phase 1)

* Browser upload (drag-and-drop folder/zip -> snapshot), the Phase 1 stretch goal.
* Preserve empty directories (an optional manifest field).
* An option to *store with a mapped name* for Windows-invalid names instead of rejecting the folder (needs a format decision).
* Windows long-path (`\\?\`) handling in ingest and checkout.
* Retention for `previews/` (LRU by size) and a `stemma previews prune` command.
* Per-DAW "collect all and save" helpers and path-rewrite adapters (CLAUDE.md §9).
* Debounced file-watcher auto-snapshots.
* Richer DAG view in the UI (SVG graph with merge edges).
* `launchd` plist and `stemma install-service`.
* Signed snapshots (ed25519) and Phase 2 sync over Tailscale/iroh.
* Video poster frames and proxies.
* ffprobe-based metadata (duration, sample rate, tags) in the file viewer.
