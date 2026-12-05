# Empty folders travel with a synced folder, and their removal follows

## Context

A project made in Ableton on one computer would not open on another after syncing: every file was
there, but Live reported the samples missing and the only way out was Save As into a new folder.
Live treats a folder as a Live Project only if it holds an `Ableton Project Info/` folder, which is
empty until Live writes into it. The manifest could already list empty folders (`dirs`, used by the
web file browser), but the sync client, `stemma snapshot` and the upload path dropped them, so the
marker never left the first computer.

## Decision

- No format change. `dirs` was already optional and absent when empty, so no existing id changes
  (`docs/encoding.md`, "Empty folders"). What changed is that every path that reads a folder now
  records it: `stemma snapshot`, the sync client's scan, and the upload `declare` (a new `dirs` list
  that replaces any earlier one for that session).
- A folder holding only ignored files counts as empty when scanning, so Finder's `.DS_Store` cannot
  hide `Ableton Project Info/`.
- Removals propagate, but only for empty folders: a folder the new version dropped is removed from a
  computer when the old version had it and it is still empty there. "Empty" there means only OS
  junk (`.DS_Store`, `Thumbs.db`, `desktop.ini`, `._*`, `Icon\r`), never the project's own ignore
  patterns, which can match real work. The owner chose this over "folders only ever accumulate"
  (2026-12-05): a deleted folder would otherwise come back from the other computer.
- Folders merge as a union and are never a conflict. A folder made here and never pushed is left
  alone by a pull; a hard pull removes it if empty, because it makes the folder identical.
- A change to the folder list alone is a version, and counts as a pending change in `inspect`.

## Consequences

- A node older than this change rejects a manifest that has `dirs` as non-canonical, so a peer pull
  from such a node of a version with an empty folder fails until the older node is upgraded.
- The upload scan now uses the project's ignore rules (it used the defaults), so both sides agree on
  which folders are empty.
- A version whose only change is a folder reads "0 new, 0 changed, 0 removed, empty folders: ..." in
  the sync output.

Affected: `src/client/scan.rs`, `src/client/sync.rs`, `src/client/down/folders.rs`,
`src/client/down/{pulling,mirror}.rs`, `src/client/flow/{inspecting,reconciling,linking}.rs`,
`src/server/upload/{declare,diffing}.rs`, `src/ingest/mod.rs`.
