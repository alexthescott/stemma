# A project's picture syncs as one versioned record

## Context

A project's picture is a generated Chladni plate (seeded by the project's `uid` and
`projects.plate_roll`) or, when one was uploaded, a cover. Both used to stay on the node where they
were set, so a second node showed a different plate, or a plate where the first showed a cover. The
owner wants them to match across nodes (owner-approved, 2026-12-19).

## Decision

- The picture is one record: `(picture_version, picture_changed_at, plate_roll, cover or none)`.
  `reroll_plate`, `set_cover` and `clear_cover` (when a cover existed) add 1 to the version and
  stamp the time in the same transaction as the change.
- A pull replaces the whole record when the peer's version is higher, in one transaction. Equal
  versions with different content go to the later `picture_changed_at`, then to the larger
  `(plate_roll, cover bytes)` with no cover lowest, so both nodes pick the same winner.
- The migration starts each project at `1 + plate_roll + has_cover`, so a node where the picture
  was customised is ahead of one where it never was, and the first pull after the upgrade keeps
  the customised one.
- Pull only, like labels and notes (`docs/sync.md`, "Project pictures").

## Rejected

Merging field by field (the larger roll, and the cover by last writer wins). It can pair one node's
roll with the other's cover, a picture nobody chose, and a removed cover has no marker to stop an
older copy from coming back.

## Consequences

- Clock skew matters only in a tie; the version counter decides everything else.
- A picture set on a node that only receives pushes reaches the other node only when that node
  pulls.

## Affected files

- `src/db/mod.rs`: the `picture_version` / `picture_changed_at` migration
- `src/repo/covers.rs`: `Picture`, `PictureMerge`, `picture_export`, `picture_adopt`, the version bumps
