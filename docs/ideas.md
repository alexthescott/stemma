# Ideas (post-Phase 1)

* Resumable uploads and skipping unchanged files client-side (needs a hash exchange before sending bytes).
* Upload progress that survives a page reload; per-file retry in the upload dialog.
* Record empty directories when ingesting a folder or syncing (the manifest has `dirs` now, and the web UI uses it; `stemma snapshot`, the sync client and `sync --down` still skip them).
* An option to *store with a mapped name* for Windows-invalid names instead of rejecting the folder (needs a format decision).
* Windows: a `stemma agent` that runs every link's watch loop plus status for a future tray, with a
  single-instance guard (named mutex) and a named pipe for "sync now" / "pause" (BUILD_PLAN I2).
* Windows: the hash cache (`cache-*.json`) lives with the credentials in `%APPDATA%\stemma` (roaming);
  moving it to `%LOCALAPPDATA%` only matters for roaming profiles.
* Windows: the service runs only while the user is logged on (no stored password). A Task Scheduler
  "at startup" variant for a headless host is BUILD_PLAN I6.
* Per-DAW "collect all and save" helpers and path-rewrite adapters (CLAUDE.md §9).
* Debounced file-watcher auto-snapshots.
* Signed snapshots (ed25519) and Phase 2 sync over Tailscale/iroh.
* Video poster frames and proxies.

## Tray on Windows and Linux
`stemma tray` is macOS only. `src/tray/model.rs` (dot, menu text, notifications) is platform
neutral and already tested everywhere; a Windows or Linux shell only needs its own icon/menu/event
loop and a notification call (Linux tray support varies by desktop, so check AppIndicator first).
The Windows 11 plan is in BUILD_PLAN Part I.

## Left over from sync (see docs/sync.md "Not done")
* Prune mirrors of lines the peer deleted; offer it in `peer status`.
* Push (so a node behind NAT can be the active side), and pairing that works both ways at once.
* Per-user signing keys; optional backfill signing for versions this node can prove it made.
* Serve and fetch very large manifests as streams instead of reading them whole.
* Optional auto-purge of archived projects after N days (archiving currently keeps them until someone deletes them permanently).
* Per-file metadata (labels, notes, favorites) is built (BUILD_PLAN Part G, design notes in `src/repo/filemeta.rs`).
  Still open: filter the file list by label or favorites; editing a note (today: delete and re-add); per-file
  timestamped comments on audio (Phase 3) can grow out of notes.
* Pre-built previews are done (`preview/prebuild.rs`). Still open: prioritize waveform + metadata ahead of the slower audio proxy.
* Backups: a scheduled `stemma backup` (launchd `StartCalendarInterval`) and a backup of the `previews/` cache is deliberately not included.
* Graph view: collapse long straight runs, and show forked-from history of a forked project.
* Interface preferences (highlight color, theme) are per node today (`user_prefs`). Carrying them to the
  user's other nodes would need per-user identity across nodes (Phase 2 signing keys) first.
* Web UI: the remaining sentence-case strings set at runtime (progress and status text, dialog prose) could
  move to the lowercase voice the buttons and titles now use.

## Left over from the file desktop (see docs/architecture.md "Desktop-style edits")
* Stage a rename or move for a *file you are viewing* without losing playback; the viewer reloads when its file changes.
* Select-and-drag across folders in the list view's column headers; a tree pane for jumping around very deep projects.
* Edit from an old version (would start a new line from it); merge-aware pending changes instead of "the line moved, discard".
* Undo/redo stack with redo; keyboard shortcuts for new folder (browsers reserve Cmd+Shift+N).
* Compare a text file's pending edit with the saved one (a diff).
* Upload into a folder of a lone `.zip` (today a zip always unpacks at the top level; individual files and folders go where you drop them).
* Folder download as .zip from the context menu (the zip endpoint is whole-version only).
