# Ideas

* Shared history between projects: with no project fork, only a pull or a purge re-home can make two projects share snapshots. See whether delete re-homing, `held_by_projects` and the storage "shared" column can go (`decisions/2026-12-06-no-project-forks.md`).
* Resumable uploads and skipping unchanged files client-side (needs a hash exchange before sending bytes).
* Upload progress that survives a page reload; per-file retry in the upload dialog.
* An option to *store with a mapped name* for Windows-invalid names instead of rejecting the folder (needs a format decision).
* Windows: a `stemma agent` that runs every link's watch loop plus status for a future tray, with a
  single-instance guard (named mutex) and a named pipe for "sync now" / "pause" (BUILD_PLAN I2).
* Client web cache: a setting for its size limit (fixed at 512 MiB). (Kept playback copies are in `docs/architecture.md`, "Offline listening".)
* Windows: the hash cache (`cache-*.json`) lives with the credentials in `%APPDATA%\stemma` (roaming);
  moving it to `%LOCALAPPDATA%` only matters for roaming profiles.
* Windows: the service runs only while the user is logged on (no stored password). A Task Scheduler
  "at startup" variant for a headless host is BUILD_PLAN I6.
* Windows, still open as of 2026-12-14: tray hand-checks ("Open logs", "Start at login", notification toggle,
  "Check for updates"); Part G labels checked by eye (needs an owner or editor
  account); `docs/windows.md` release checklist on a real box; tray extras (I3); ARM64 build and winget (I5);
  (Smart App Control note: in README and windows.md. Volume GUID path advice: in hosting.md, 2026-12-13.)
  (Windows CI: the `test (windows-latest)` job passed on Actions run 49159089813, 2026-12-13; later runs are held by GitHub billing.)
  (A load-dependent failure in `listings_and_previews_are_kept_…` was fixed 2026-12-13: a body is in place before its address entry, so the test now waits for the entries.)
* Per-DAW "collect all and save" helpers and path-rewrite adapters (docs/spec.md §9).
* Debounced file-watcher auto-snapshots.
* Video poster frames and proxies.

## Planned, not started (from the code scan, 2026-12-21)
* Types that rule out mix-ups: separate types for project ids, user ids and node keys, and enums for sessions and jobs.
  Plan: [type-safety-plan.md](type-safety-plan.md).
* Tidy-up: one way to run a button in the web UI, fixed waits in the UI check, and small Rust items.
  Plan: [tidy-up-plan.md](tidy-up-plan.md).

## Tray on Linux
`stemma tray` runs on macOS and Windows (`src/tray/shell.rs`). `src/tray/model.rs` (state, menu text, notifications) and `src/tray/mark.rs` (the icon's pixels) is platform
neutral and already tested everywhere; a Linux shell only needs its icon/menu/event
loop and a notification call (Linux tray support varies by desktop, so check AppIndicator first).
Windows toasts take the identity `app.stemma` once the installer's Start menu entry exists (`src/tray/shell.rs`); before it they show PowerShell's.

## Left over from sync (see docs/sync.md "Not done")
* Prune mirrors of lines the peer deleted; offer it in `peer status`.
* Pairing that works both ways at once.
* Per-user signing keys (design in `docs/sync-model.md`, "Keys (parked)"; the unwired code was removed); optional backfill signing for versions this node can prove it made.
* Serve and fetch very large manifests as streams instead of reading them whole.
* Optional auto-purge of archived projects after N days (archiving currently keeps them until someone deletes them permanently).
* File metadata (labels, notes, favorites; design notes in `src/repo/filemeta.rs`): filter the file list by label or favorites; editing a note (today: delete and re-add); per-file
  timestamped comments on audio are built on top of notes (`docs/sync.md`, "Labels and notes").
* Previews: prioritize waveform + metadata ahead of the slower audio proxy.
* Backups: a scheduled `stemma backup` (launchd `StartCalendarInterval`) and a backup of the `previews/` cache is deliberately not included.
* Graph view: collapse long straight runs, and show where a line was forked from.
* Interface preferences (highlight color, theme) are per node today (`user_prefs`). Carrying them to the
  user's other nodes would need per-user identity across nodes (Phase 2 signing keys) first.

## Left over from the file desktop (see docs/architecture.md "Desktop-style edits")
* Stage a rename or move for a *file you are viewing* without losing playback; the viewer reloads when its file changes.
* Select-and-drag across folders in the list view's column headers; a tree pane for jumping around very deep projects.
* Edit from an old version (would start a new line from it); merge-aware pending changes instead of "the line moved, discard".
* Undo/redo stack with redo; keyboard shortcuts for new folder (browsers reserve Cmd+Shift+N).
* Compare a text file's pending edit with the saved one (a diff).
* Upload into a folder of a lone `.zip` (today a zip always unpacks at the top level; individual files and folders go where you drop them).

## Left over from the security and performance review (November 2026)
Found by reading the code; the speed-ups below were not measured, so measure before and after.
* Editors can still save, upload and remove straight into `main` through the API; "work on a line of your own" is
  only what the web UI does (merging into `main` is already owner-only). Decide whether the server should enforce it.
* A per-user disk quota (the node's storage limit and the drive's free room are already checked before an upload).
* A body (idle) timeout on the HTTP client; ureq only has total timeouts, so a stalled peer can still hang a pull.
* Peer pull: one signed request per chunk, so a batched object endpoint would cut round trips and per-request auth work.
  A peer pulling thousands of chunks also pays `snapshot_in_project` for each.
* Purging a project's objects holds the repository lock while it deletes files; plan under the lock, delete outside it.
  A pool of read-only SQLite connections (WAL allows it) would stop long reads from blocking logins.
* Store chunk sizes in the manifest (a format change) so Range requests need no per-chunk `stat` at all. A short-lived
  in-memory cache covers most of the benefit today.
* Previews copy the source file to `tmp/` before ffmpeg reads it, and decode an image once per thumbnail size.
* Convert several selected files at once; cancel a running conversion.
* Web UI: about 35 unbundled modules each revalidate on load; content-hashed URLs with long `max-age` would remove that.
* Release profile: `lto = "fat"` and `codegen-units = 1` may give a few percent; not measured.

* Admin break-glass access to a private project, with an audit trail (admins currently get no implicit access).

* Storage: per-snapshot "added bytes" in the history list.
* Push: pushing a project the receiver has never seen (create it from the push, behind an explicit grant), and resuming a single huge chunk mid-object.
* Nodes: show the name the other node uses for this one in the push preview (today: "line@(your name there)"); a "paused" state per node.
* Plan screen: untick single files to leave them as they are (today a plan is applied whole).
* A "clear recovery folder" button once its contents are pushed or no longer wanted.
* Choose the line a folder follows when bringing a project in (it follows `main`).

## Performance (measured on 300 versions of 3,000 files)
* `gc` and `verify` spend their time decoding every version's manifest. Decoding each distinct manifest once, hashing files in parallel, and reading history with one recursive query were all tried and made no measurable difference. A cheaper manifest encoding would help, but that is a format change.
* `peer`'s `Result<_, String>` could become a typed error. Nothing branches on those strings yet, so it is cosmetic for now.

## Still open from the build plan
Carried over from `docs/archive/BUILD_PLAN.md`, which has the context for each.

### M10: Hardening & docs
* Windows/Linux CI green (repo is private; not verifiable from the build machine, check the Actions tab).
      The full suite passes locally on Windows 11 (2026-11-06).

### M16: Hosting kit
* Compose stack not yet run (no Docker on the dev machine): verify with `docker compose up` before relying on it

### F5: Version graph
* Checked by eye on the real library (SCOTTY_MUSIC on the Windows node, 2026-11-30): lanes, merges and the
      dashed lines for other copies draw correctly. Nothing left here.

### Part G: File labels, notes and favorites (owner-decided 2026-11-04, see docs/ideas.md)
* Still to check by eye in a browser (API and assets smoke-tested on a real server only)
      2026-11-30: not done; the account signed in on the Windows node is a viewer, so it can't add labels. Needs an owner or editor.
      2026-12-13, Windows node, signed in as the owner: labels, notes and favorites persist across a reload.

### I2: Agent that starts when you sign in
* `stemma agent`: one long-running per-user process that runs the existing watch loop for every link
      and writes status for the tray. Replaces running `watch` and `tray` as separate things on Windows;
      same code path as `stemma watch`, so the deletion guard, mid-sync abort and branch-never-overwrite apply.
* Single-instance guard with a named mutex; agent and CLI talk through `status --json` and a named pipe
      (local only, current-user ACL) for "sync now" and "pause". No network listener, no telemetry.

### I3: Tray app (Windows 11)
* Beyond the Mac: a distinct shape per state (not colour-only), light/dark taskbar awareness.
* Menu extras: last version time per folder, Pause 1 h / until tomorrow, Open folder in Explorer,
      Settings. Left click opens a small flyout (a webview of the existing local web UI page `/ui/tray`,
      later) and right click the menu.
* First-run window for sign-in: server address, user, password or API token, "Pick a folder to keep in
      sync" (calls `stemma login` and `stemma link --create`). Always shows the equivalent CLI command.
* Settings page is the web UI served by the agent on loopback, not a second UI stack (no framework, per
      CLAUDE.md 3).

### I4: Explorer integration (the Google Drive part)
* A **Stemma** entry in the Explorer navigation pane (a registered shell folder pointing at the
      folders root), a pinned *Quick access* entry, and a custom folder icon.
* Windows 11 right-click menu (needs a **sparse MSIX package** with an `IExplorerCommand` handler, the
      only way onto the modern menu, otherwise it is hidden under *Show more options*): *Save version
      now...*, *Version history*, *Fork from this version*, *Copy link*. Each calls the CLI/local API.
* Per-file status in Explorer (synced, pending, conflict) through the Cloud Files API status
      columns rather than legacy overlay icon handlers (those are capped at 15 system-wide and
      OneDrive uses them up).
* Register a sync root; the version's manifest becomes placeholders (name, size, icons, thumbnails
      from our previews) with no data. Opening a file hydrates it by fetching its chunks by hash through the
      `BlobStore` "missing, fetchable later" outcome (CLAUDE.md 9.2), verifying each chunk. Chunks make
      partial hydration and Range reads natural; `FETCH_DATA` callbacks read exactly the requested byte range.
* States match Drive: *online only*, *available on this device*, *always keep on this device*
      (pinned). Dehydrate when space is needed or on request.
* An edited, hydrated file is just a pending change: it becomes the next `auto: ` version on the device
      line, as in tier 1. A placeholder is never uploaded as a deletion or an empty file; dehydrated
      files are skipped by the scanner by their reparse tag.
* Open question: a DAW scanning a project of 3 000 placeholders will hydrate everything. Default stays
      "always keep" for project folders; on-demand is for archives and old versions (a read-only mount
      of *any* version could come from the same code).
* Not a replacement for the web UI: browsing history, forks and merging stay in the browser.

### I5: Packaging and updates
* Build `x86_64-pc-windows-msvc` and `aarch64-pc-windows-msvc` (Windows 11 on ARM is common); static CRT.
* MSIX installer (complete uninstall, per-user, the sparse package for I4, toast identity), plus a
      `winget` manifest and a portable `stemma.exe` zip for CLI-only users. Adds `stemma` to PATH.
* Signing, owner-decided: build and install first, like the Mac. `stemma install` (a script plus
      `cargo build --release`) puts the binary in `%LOCALAPPDATA%\Programs\stemma`, adds it to PATH and runs
      `stemma service install`. A binary built on the machine doesn't have a download mark, so SmartScreen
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
* No auto-update phoning home (CLAUDE.md 2). "Check for updates" (tray, settings ▸ about) and the winget route are
      user-initiated.
* ffmpeg is only needed on the server; the client does not require it.

### I6: Tailscale on Windows (reaching a node, hosting for friends)
* Hosting: prefer `stemma serve --bind 127.0.0.1:8080` plus `tailscale serve --bg 8080`
      (tailscale.exe, HTTPS on `<pc>.<tailnet>.ts.net`, `--secure-cookies`, passkey RP id as in README).
      Second choice: bind to the machine's Tailscale IP only. Never `0.0.0.0` on Windows: it triggers the
      Defender Firewall prompt and may open the LAN. `stemma service install` prints which of these it set up.
      Never `tailscale funnel` (public internet); docs say so.
* Host without a signed-in user: a headless Windows PC should serve after reboot. For the host role
      only, install a Task Scheduler task "At startup" that runs as the user (password stored by Windows),
      or a real Windows Service when the data dir is on a fixed disk. Tailscale itself already starts
      before anyone signs in, as a service. The client agent stays a per-user at-logon task (I2).
* Client: `stemma login https://<pc>.<tailnet>.ts.net`; sharing a node to a friend's tailnet is done
      in Tailscale, not in Stemma. Agent retries with the existing backoff, so starting before Tailscale is
      connected or MagicDNS is up is harmless.
* Status honesty: when a folder is `offline`, the tray can tell *Tailscale is off or not connected*
      from *the server is down* by running `tailscale status --json` if `tailscale.exe` exists. Optional
      and local only; without it the tray says plainly "cannot reach <host>".
* Node-to-node peer sync over the tailnet uses the same URLs; no NAT traversal code of our own
      (docs/sync.md). Firewall: nothing to open on the tailnet interface when bound to loopback + serve.
* Docs: done 2026-12-08, `docs/hosting.md` sections 1b ("Reaching it from other devices"): Tailscale install, `tailscale serve`, power plan,
      "Private" network profile, sleep, drive letters. Not written: a volume GUID path for the drive.

## Reaching nodes from the internet (noted 2026-11-12, not built)

* Several nodes behind one public address. Cloudflare Tunnel can run replicas of one tunnel, but
  two nodes with their own stores behind one name would answer differently from request to request.
  The workable shape is a directory: a static page at the bare domain lists the nodes
  (`mini.sndbyte.link`, `pi.sndbyte.link`, ...), checks which are up, and sends people to one. Needs no
  server-side code.
* A slow backup node on a Raspberry Pi over the tailnet. Already possible with peer push and a
  `pull` grant; worth a hosting.md recipe (drive, power, `stemma serve` as a systemd unit, Tailscale).
* Copies on other nodes when one loses files. If a node's drive is pulled or files go missing,
  `stemma verify` reports them; a later `repair --from <peer>` could fetch the missing chunks by hash
  from a node that holds the same snapshots. Content addressing makes this safe; nothing is fetched
  that does not hash right.
* Very large manifests through Cloudflare. A peer push sends each object in one request; a
  manifest for hundreds of thousands of files could pass Cloudflare's 100 MB request limit. Send big
  objects in pieces too if that ever happens.
* Passkey labels per address. The passkeys list could say which address each passkey works at
  (`localhost` or the public name); that needs the relying party stored with each credential (a schema
  migration).
* History rail on phones. Under the files on a phone the rail now takes the full width with each
  version's message and date beside the graph (2026-11-24). Still open: it can push the files' neighbours
  far down on a long history; a collapsed "last 5" with "+N" could keep it short.
* Pinned lines on the history rail. The rail draws your line, diverged copies and the two most
  recently touched lines, so what folds changes from day to day. Letting a person pin lines would keep
  the drawing steady for those who want it.
* Naming a private network the address check can't recognise. Plain http to a public address is
  refused with no override (`--insecure` was removed 2026-11-24). Headscale or ZeroTier names on a real
  domain, a home LAN reached by global IPv6, or a site-to-site VPN with public addressing look public
  to it; a `private_hosts` list in the config would let a person say otherwise. Add it when someone
  hits it.


## Follow-ups from the desktop-resilience branch (reconnect, events, tray settings)

Before merging / opening the PR:
- [x] Screenshots (`/screenshots`): the offline banner with countdown, settings ▸ about. README rule 8.
      2026-11-30: `offline-banner.png` and `settings-about.png`, taken by the nodegone and settings scenarios.
- [ ] `/regress --full` and `/exposure-check` (`src/server/` changed: new `/api/events`, `/api/update-check`).
- [ ] Build the tray on Windows (`cargo build` there): the tray changes were only compiled on macOS. Since 2026-11-24
      also "Start at login" (`schtasks /Change /ENABLE|/DISABLE`, read from `/Query /XML`) and "Open logs" (`explorer.exe`),
      and on Linux `systemctl --user enable|disable`: unit-tested on the Mac, never compiled for those targets (no cross C toolchain here).
      2026-11-30, Windows 11: the release build (tray included) compiles; the tray, service and schtasks tests pass; the
      ignored `scheduler_round_trip` now also turns start-at-login off and on through real Task Scheduler and passes.
      Still open: Linux, and pressing "Open logs" and "Start at login" in the menu itself.
- [ ] Try the tray by hand: stop `serve`, expect one "not answering" notice after 10 s and one "answering again"; toggle notifications; press "Check for updates".
      2026-11-30, Windows 11: the not-answering / answering-again pair was seen in the toast history. Still open: toggling
      notifications, "Check for updates".
- [x] Press "check for updates" in settings ▸ about once against the real release list.
      2026-11-30, Windows node: answers "no published releases to compare with (the repository has none, or is private)".
      Check again once a release is published.
- [ ] Merge with the other agent's branch; re-run `npm run build` for the generated `src/web/assets/*.js`.

Test gaps:
- [ ] UI check: the node coming back (the harness cannot restart a node yet), so recovery after the banner is untested end to end.
- [ ] UI check: the "retry now" press that succeeds.
- [ ] Why the first `nodegone` run failed once on a banner timing race (fixed by waiting for the banner to be visible; cause not traced).

Left out on purpose:
- [ ] Announce changes made straight on the store (CLI, `stemma watch`) on `/api/events`; today only changes through the server are.
- [ ] Web: `document.title` badge for folders that need attention; skeletons and a persisted last-seen cache for instant cold start.
- [ ] UI performance budget (time to interactive, long-page memory) beside `tools/perf_budget.json`.
- [ ] Linux tray (it errors today).
- [ ] Signing and notarization of releases, a nightly prerelease channel (owner: not ready to talk about signing).

- Node retirement. (The account home move is built.) A `stemma node retire` that unpairs every peer, reports where the data went and hands over project admin; clients that follow a project to another node. See `docs/people-and-nodes.md`.
- Moving an account's home back (W's account to A again), and a vouched account minting new client tokens.
- A tab left over from before a restart. The sync screens' access token changes each time `stemma serve` starts, so after an update or reinstall an already open tab stops working. The page could say so and point at the menu bar icon's "Open Stemma".

## Sharing disk space (after clone-backed file objects, `decisions/2026-12-13-store-clone-file-objects.md`)

- NTFS: protected hard links (owner decision). DVC's model: a hard link from the store into the folder, with an ACL that denies writing data, appending and changing the ACL (plus an `OWNER RIGHTS` entry so the owner cannot quietly undo it), and an "unlock for editing" action that swaps the link for a private copy. No administrator needed. Before building: test which Windows DAWs (Ableton, Reaper, FL Studio, Cubase, Pro Tools) open existing audio for writing (destructive edits, BWF/iXML or marker chunks), because those would hit "access denied". It changes how files in the person's folder behave, so it needs the owner's approval.
- NTFS: "online-only" archived projects. Through the Cloud Files API (OneDrive's Files On-Demand), a finished project's folder becomes placeholders backed by the local store, filled in when opened. This saves space only for projects nobody opens, because reading a file brings its bytes back. It reverses the files-only model and needs owner approval.
- NTFS: a copy-up virtual folder (WinFsp, as in Unity Version Control's dynamic workspaces). Only if protected hard links fail DAW testing: it needs a driver installed once, and puts a user-mode process in every audio read.

## Native window

Built: docs/architecture.md, "The window". Left for later:

- One passkey for every address: a passkey belongs to one relying-party id, so today the localhost one, the public domain's and a tailnet name's are three different passkeys. Possible: the window runs its passkey step on the public address instead (the server would accept that relying party from this computer), and WebAuthn related origins (`/.well-known/webauthn` on the public domain) let the tailnet name use it too; browser support for related origins is uneven (Firefox).
- Opening the app (`stemma launch`, the Dock or Start menu shortcut) still opens the browser; it could open the window instead.

## Seen in [untitled] (untitled.stream, noted 2026-12-18; owner decisions 2026-12-19)

A hosted app for sharing unfinished music. These are the features it has and Stemma doesn't, from its App Store listings and press coverage (the site refuses automated fetches). Its zoomable waveform and "drop a folder to make a project" are already in Stemma.

The principle behind the decisions: Stemma is where music is played and versioned. Files are changed outside it, in the DAW or editor.

Wanted:
* Share sheet upload (`docs/architecture.md`, "Share into Stemma") is built and tested with a POST to the service worker. Still to try on a real iPhone: install to the home screen and look for Stemma in the share sheet. If iOS never lists it, remove `share_target` from `site.webmanifest` or keep it for Android.

Decided against:
* Speed, pitch and loop controls, EQ, tuner, trim, and recording in the browser.
* AI stem splitting.
* A notification when someone plays a track. Notifications for edits already exist.
* Paid projects, referral credits, and importing from Google Drive or Dropbox.
* Native iOS, Android and Mac apps. The home-screen web app and the native window cover these.

* Names that differ only by case: `Admin` can be created next to `admin`, and `Night Drive` next to `night drive`. Collaborators can mistake one for the other; decide whether names compare case-insensitively (found by a messy-user walk, 2026-12-19).
* One file this computer cannot read (no permission, or a DAW holding it locked on Windows) stops the whole folder sync, by design: leaving it out would record it as deleted. A file that is new since the last synced version could be skipped with a warning instead, so the rest still gets backed up (found by a messy-user walk, 2026-12-20).
* `stemma status` (without `--remote`) still says "synced just now" after the last sync failed (node unreachable, a file unreadable). It could keep the last failure beside the last success (found by a messy-user walk, 2026-12-20).
* `stemma log <project>` on a node that holds the project only as copies (`main@mini`) says "(no versions yet)", because its own `main` is empty. It could name the copied lines that do have versions (found by a messy-user walk, 2026-12-20).
* Files list columns for audio duration and image dimensions. Both need a probe of every file (ffprobe, image headers), so they would come from the preview cache rather than the tree (2026-12-20).
* A renamed account's old name is free for a new account at once. Comments and labels keep the name they were written under (history), so the old ones then read as the new person's, avatar included. The old name could stay reserved, or comments could show the author's current name by account id (found by a messy-user walk, 2026-12-20).
* A comment is accepted on any well-formed file hash, including one that is in no version of the project, and a timed comment on a file that is not audio. Neither leaks anything, but the server could check the hash against the project and the kind of file (found by a messy-user walk, 2026-12-20).
* An editor demoted to viewer (or taken off the project) can keep sending files into an upload they had already opened; only the save is refused. Each file sent could check access too, so the bytes stop at once (found by a messy-user walk, 2026-12-20).
