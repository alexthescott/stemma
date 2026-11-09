# Ideas (post-Phase 1)

* Resumable uploads and skipping unchanged files client-side (needs a hash exchange before sending bytes).
* Upload progress that survives a page reload; per-file retry in the upload dialog.
* Record empty directories when ingesting a folder or syncing (the manifest has `dirs` now, and the web UI uses it; `stemma snapshot`, the sync client and `sync --down` still skip them).
* An option to *store with a mapped name* for Windows-invalid names instead of rejecting the folder (needs a format decision).
* Windows: a `stemma agent` that runs every link's watch loop plus status for a future tray, with a
  single-instance guard (named mutex) and a named pipe for "sync now" / "pause" (BUILD_PLAN I2).
* Client web cache: a setting for its size limit (fixed at 512 MiB), and keeping playback copies of tracks already played.
* Windows: the hash cache (`cache-*.json`) lives with the credentials in `%APPDATA%\stemma` (roaming);
  moving it to `%LOCALAPPDATA%` only matters for roaming profiles.
* Windows: the service runs only while the user is logged on (no stored password). A Task Scheduler
  "at startup" variant for a headless host is BUILD_PLAN I6.
* Per-DAW "collect all and save" helpers and path-rewrite adapters (CLAUDE.md §9).
* Debounced file-watcher auto-snapshots.
* Signed snapshots (ed25519) and Phase 2 sync over Tailscale/iroh.
* Video poster frames and proxies.

## Tray on Linux
`stemma tray` runs on macOS and Windows (`src/tray/shell.rs`). `src/tray/model.rs` (dot, menu text, notifications) is platform
neutral and already tested everywhere; a Linux shell only needs its icon/menu/event
loop and a notification call (Linux tray support varies by desktop, so check AppIndicator first).
Windows toasts use PowerShell's app identity for now; a real AppUserModelID comes with the installer (BUILD_PLAN I5).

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

## Left over from the security and performance review (November 2026)
Found by reading the code; the speed-ups below were not measured, so measure before and after.
* Bind each signed peer request to its recipient (their public key in the signing string). Needs the
  answerer's key at call time, so the pairing handshake (where the joiner does not know it yet) is the awkward part.
* Editors can still save, upload and remove straight into `main` through the API; "work on a line of your own" is
  only what the web UI does (merging into `main` is already owner-only). Decide whether the server should enforce it.
* A per-user disk quota and a free-space floor for uploads (today only zip expansion and file counts are capped).
* A body (idle) timeout on the HTTP client; ureq only has total timeouts, so a stalled peer can still hang a pull.
* Peer pull: one signed request per chunk, so a batched object endpoint would cut round trips and per-request auth work.
  A peer pulling thousands of chunks also pays `snapshot_in_project` for each.
* Purging a project's objects holds the repository lock while it deletes files; plan under the lock, delete outside it.
  A pool of read-only SQLite connections (WAL allows it) would stop long reads from blocking logins.
* Store chunk sizes in the manifest (a format change) so Range requests need no per-chunk `stat` at all. A short-lived
  in-memory cache covers most of the benefit today.
* `stemma snapshot` hashes every file each time. A cached (size, mtime) to hash map like the sync client's would skip unchanged ones.
* Previews copy the source file to `tmp/` before ffmpeg reads it, and decode an image once per thumbnail size.
* Web UI: about 35 unbundled modules each revalidate on load; content-hashed URLs with long `max-age` would remove that.
* Release profile: `lto = "fat"` and `codegen-units = 1` may give a few percent; not measured.
* Login lockout is per name and per address, so anyone can lock a known name out for five minutes. A growing delay
  (not a hard lock) would be kinder.

- Admin break-glass access to a private project, with an audit trail (admins currently get no implicit access).
- Removing a user who is the sole owner of a project leaves it with no owner; reassign or block.

- Storage: per-snapshot "added bytes" in the history list, and the used/limit figure in `stemma status --json` so the tray can warn near the limit.
- Push: pushing a project the receiver has never seen (create it from the push, behind an explicit grant), and resuming a single huge chunk mid-object.
- Nodes: show the name the other node uses for this one in the push preview (today: "line@(your name there)"); a "paused" state per node.
- Storage: refuse (not just warn) a local `stemma snapshot` that would pass the limit, behind a flag.
* Plan screen: untick single files to leave them as they are (today a plan is applied whole).
* A "clear recovery folder" button once its contents are pushed or no longer wanted.
* Choose the line a folder follows when bringing a project in (it follows `main`).
* Peer requests: sign the receiving node's key too. A signature today is good at any node that paired with the sender, so a dishonest peer could replay a request it received to a third node within the five-minute window. It changes the wire format, so both sides need a version step.
* Server: give reads their own SQLite connections. One mutex covers every query, so a long purge or project delete pauses sign-ins and listings until it finishes.
* Peer requests: a large body is gated on an unsigned "I am this node" header, because the signature covers the body. Streaming a signed hash ahead of the body would close that.
* Peer pushes: a pushed file list or line head may name chunks and versions held for other projects, because the receiver only checks that they exist. A peer that knows those ids and can also read the target project could fetch them. Forks share objects legitimately, so the check needs a rule for what a push may refer to.
