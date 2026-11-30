# A pull or push may only refer to what this project already holds

## Context

Objects are content-addressed and shared between projects: one chunk, file list or version on
disk can belong to several projects. A peer only knows ids, and an id is enough to name an
object. If a pull or push could refer to an object just because it exists somewhere on the
receiving node, a peer could name a version or chunk of a project it was never granted, point
a mirrored line at it (or list it as a parent), and then read it back through the project it
was granted.

## Decision

When a peer's data is checked, "already here" means "already in this project", never "on this
node".

- Pull: `history_here` returns this project's history only. A version held only by another
  project counts as missing, so the peer must send it, and a line head the peer neither sent
  nor that is in this project is refused (`check_heads`, `record_mirror_lines`).
- Push: the receiver's [`Holdings`] are the file lists and chunks of this project's versions,
  plus the objects this sender uploaded in this push (whose bytes matched their ids). `have`
  reports a chunk held only by another project as missing, and `finish` refuses a version,
  file list or chunk outside the holdings.

## Consequences

- A chunk held only by another project is sent over the wire once more. It is still stored only
  once, because the store is content-addressed.
- `have` answers reveal nothing about other projects: a sender asking about a chunk of another
  project is asked to send it, not told it is there.

## Affected files

- `src/peer/pull.rs`: `history_here`, `check_heads`, `record_mirror_lines`
- `src/peer/push.rs`: `Holdings`, `chunks_missing`, `load_uploaded`, `record_finish`
- `src/server/` peer push routes (`have`, `objects`, `finish`), which build the holdings
