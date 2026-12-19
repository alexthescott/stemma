# Plan 3 of 5: timestamped comments on the waveform

Branch `feat/timed-comments`. Needs the owner's sign-off on the schema (step 1) before any code.

## Owner decisions so far
- A comment belongs to the file version it was written on (its content hash). It stays in history and is hidden from the current version once the file changes.
- One level of replies.
- Comments move between nodes only on an explicit pull or push.

## How
1. Schema (to sign off): extend `file_notes` instead of adding a table. Migration v16 adds `at_ms INTEGER` (NULL for an ordinary note) and `parent_id TEXT` (NULL for a top-level comment; it must name a top-level comment, so there is one level only). Being append-only with tombstones already works, and notes already travel on pull and push (`docs/sync.md`, "Labels and notes"), so comments get that for free.
2. An older peer that doesn't know the new columns: send comments only to peers whose handshake says they support them, so a reply never arrives without its parent.
3. Server: `filemeta/notes` accepts the optional `at_ms` and `parent_id`, checks `at_ms` is within the track's length and the parent exists on the same file.
4. UI: SoundCloud-style marks on the waveform (`wavepaint.ts`) with the author's avatar. Tap a mark to read it and reply; long-press a point on the waveform to comment there. One mark per bar when they crowd, with a count.
5. A list under the player, sorted by time, where tapping a comment seeks to it.
6. Older versions in history show their own comments; the current version shows only its own.

## Tests
- Rust: a reply to a reply is refused; `at_ms` past the end is refused; comments survive a pull or push round trip; a tombstone wins.
- Rust: a peer without the capability gets no comments.
- UI: post a comment at 0:30, reload, and the mark is at 0:30; tap it and it seeks.

## Estimate
1 to 2 days.
