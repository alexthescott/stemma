# Plan: project pictures sync between nodes

Owner-approved (Alex, 2026-12-19). Work on a feature branch off `main`, e.g. `feat/picture-sync`. Commit only; push when told.
Read CLAUDE.md first. Docs change before code (`docs/spec.md` 4.2 "Project pictures", `docs/sync.md`).

## Why

A project's picture is a generated Chladni plate, or a cover photo if one was set. Both are node-local today
(`docs/spec.md` 4.2: "`plate_roll` lives on this node only and never syncs"; covers likewise). So on a second node
MP3_Library shows a plate instead of the Mac Mini's cover, and SCOTTY_Music's plate differs because `projects.plate_roll`
differs. The owner wants them to match across nodes. This reverses that spec line on purpose.

## Design: one record, the node that is ahead replaces the other's whole record

The picture of a project is one record: `(picture_version, picture_changed_at, plate_roll, cover PNG or none)`.

- Every change adds 1 to `picture_version` and sets `picture_changed_at = now`, in the same transaction as the change:
  `reroll_plate`, `set_cover`, and `clear_cover` (only when a cover existed).
- A cleared cover is just a record with no cover and a higher version, so it cannot be resurrected from the other node.
- On a pull, if the peer's version is higher than ours, we replace roll and cover together in ONE SQLite transaction and
  adopt its version and changed_at. Lower: nothing. Equal and identical content: nothing.
- Equal version but different content (both changed since they last met): the later `picture_changed_at` wins; if that ties
  too, the larger `(plate_roll, cover bytes)` wins (no cover sorts lowest). Content-based so both nodes pick the same
  winner and converge. A pull report says a picture was replaced.
- Atomic: the endpoint returns the whole record from one read transaction; the receiver checks the PNG against its hash
  and size cap before opening the write transaction, so a failed or cut-off transfer leaves the old picture untouched.

### Migration (append-only, new entry at the end of `MIGRATIONS` in `src/db/mod.rs`, after the `plate_roll` one)

```sql
ALTER TABLE projects ADD COLUMN picture_version INTEGER NOT NULL DEFAULT 1;
ALTER TABLE projects ADD COLUMN picture_changed_at INTEGER NOT NULL DEFAULT 0;
UPDATE projects SET
  picture_version = 1 + plate_roll + (EXISTS (SELECT 1 FROM project_covers c WHERE c.project_id = projects.id)),
  picture_changed_at = COALESCE((SELECT updated_at FROM project_covers c WHERE c.project_id = projects.id), 0);
```

Starting at `1 + plate_roll + has_cover` means a node whose picture was customised starts ahead of one that never was, so
the first sync after the upgrade does the right thing without a tie: the Mac's cover for MP3_Library and its higher roll for
SCOTTY_Music should win over this Windows node's defaults. Verify that on real data before telling the owner it works
(read both nodes' values; never touch the live store except through the app/CLI).

### Repo layer, `src/repo/covers.rs`

- `pub struct Picture { pub version: u64, pub changed_at: u64, pub plate_roll: u64, pub cover: Option<Vec<u8>> }`
  (serde-friendly; cover goes over the wire as base64 plus a `cover_hash`, see below).
- `picture_export(project) -> Picture`, read in one transaction.
- `picture_adopt(&mut self, project, &Picture) -> Result<PictureMerge>` with `enum PictureMerge { Same, Kept, Replaced }`,
  all inside one `self.conn.transaction()` (pattern: `file_meta_merge` in `src/repo/filemeta.rs`). Validates: PNG signature
  present, cover size under the cap (use the same limit the cover upload enforces; read `src/server/api/projects.rs` ~l.304),
  `plate_roll` sane (non-negative, below i64 range).
- Bump version and changed_at inside `reroll_plate`, `set_cover`, `clear_cover` (`plate_roll` is read by `plate_seed`,
  which stays as is).
- Update the "this node only / not synced" comments in `src/db/mod.rs` (v17 covers, plate_roll migration) and `covers.rs`;
  comments point at docs, so cite `docs/sync.md` "Project pictures".

### Peer endpoint, `src/server/peer/mod.rs`

`GET /api/peer/projects/{uid}/picture`, next to `filemeta` and `members` (same `granted(&state, &peer, uid)` check, so only a
peer that may read the project gets it). Body:

```json
{ "version": 3, "changed_at": 1766000000, "plate_roll": 2,
  "cover": null | { "hash": "<blake3 hex>", "png": "<base64>" } }
```

Add the route in `routes()` and wherever routes are listed/pinned (`src/server/routes.rs` lists every address; there are
route-walk/exposure tests that enumerate routes, so update them, and the hygiene table if a new literal appears).

### Pull, `src/peer/pull.rs`

- `Source` trait: `fn picture(&self, _uid: &str) -> Result<Option<Picture>, String> { Ok(None) }` (None = node too old,
  same as `members`). `HttpSource` implements it (GET, 404 -> `Ok(None)`, verify `cover.hash` against the decoded bytes,
  cap the response size).
- In `pull_project_reporting`, next to the `file_meta` merge (~l.397): call `src.picture(uid)` early (read before anything is
  created, like `meta`), apply with `repo.picture_adopt` after the project exists; failure to read or apply NEVER stops a
  pull of history (record `picture_skipped: Option<String>` on `ProjectPull`, like `meta_skipped`). Add
  `picture: PictureMerge` to `ProjectPull` and mention a replaced picture in whatever prints/describes the pull
  (CLI output and the web pull result; grep for `meta_skipped` users).
- Applies for every peer kind that can already read the project (it is presentation only). Add the test `Fake` source
  implementation (`src/peer/pull.rs` tests, ~l.1160) for the new method.

### Push: NOT in this change

Push today carries history only; labels and notes are not pushed either (`src/peer/push.rs`). Keep pictures consistent
with that: pull-only. The other direction is reached by pulling from the other node. Say so in `docs/sync.md`. Do not
invent a push path without asking.

## Tests (each fails without the change)

Repo (`src/repo/covers.rs` tests, two `node()`s):
- reroll, set cover and clear cover each bump the version; clearing when there is no cover does not.
- adopt higher version replaces roll AND cover together; lower or equal-identical changes nothing.
- tie (equal version, different content): later `changed_at` wins; equal `changed_at` falls to content order; the same
  winner results whichever side adopts.
- a cleared cover on the ahead node removes the cover on the other and is not brought back by a later adopt of the older record.
- a bad PNG, an oversize cover, or a hash mismatch changes nothing (version and cover untouched).
- migration: a store with `plate_roll = 2` and a cover starts at version 4; with neither, version 1 (use the existing
  migration test pattern in `src/db/`).
Peer/pull (`src/peer/pull.rs` tests, `tests/it/peer_pairing.rs` for end to end):
- a pull brings the cover and the roll across, and the generated seed matches on both nodes.
- a pull from a node that 404s on `/picture` still succeeds and says nothing.
- a picture that cannot be read does not stop the history pull (`picture_skipped` set).
Server (`src/server/peer_tests.rs`, like the `filemeta` tests ~l.987-1008): a peer that may read the project gets the record;
one that may not gets the same refusal as `filemeta`.
UI (`tools/ui/plates.mjs`): only if a UI string changes; otherwise none needed.

## Docs

- `docs/spec.md` 4.2 "Project pictures": replace "`plate_roll` lives on this node only and never syncs" and the matching
  cover sentence with the record/ahead-wins rule and the migration start value.
- `docs/sync.md`: add "Project pictures" next to "Labels and notes": what is synced (pull only), the version rule, the tie
  rule, atomicity, old nodes skipped.
- `docs/decisions/`: a short ADR (date it) for "pictures sync as one versioned record, ahead wins" with the rejected
  alternative (field-by-field merge: roll max + cover last-writer-wins, which can mix one node's roll with the other's cover).
- `docs/README.md` index line for the ADR; `CLAUDE.md` needs nothing.

## Order and checks

1. Docs first, then migration + repo functions + repo tests.
2. Endpoint + route lists + server test; then `Source`/`HttpSource`/pull + tests.
3. `cargo fmt`, `cargo clippy -- -D warnings`, `cargo test`; `/regress`, and `/regress --full` (this touches `src/server/`).
   `tests/it/hygiene.rs` and `tests/it/layers.rs` may need table updates; review, don't bypass. Run `/comment-audit` on the diff.
4. Screenshots are not needed unless UI text changes.
5. `/redeploy` on the Mac. The Windows node must be redeployed too (it already has the pull of main; it needs this branch's
   binary) before pictures move; an old node is skipped silently, by design.
6. Verify on the live pair after both run the new binary: pull MP3_Library and SCOTTY_Music on the Windows node and confirm the
   cover and plate match the Mac. Report what you saw; do not edit either live store by hand.

## Open points to flag to the owner if hit

- If the migration's start values do not make the Mac "ahead" for those two projects on real data, say so with the numbers
  before changing the rule.
- Clock skew only matters in a tie; the version counter decides otherwise.
- Push direction is intentionally absent.
