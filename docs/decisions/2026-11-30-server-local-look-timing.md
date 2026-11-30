# How often the local sync API looks at folders

## Context

The sync page shows where each linked folder stands against its node. Working that out (a "look")
asks the node where its lines are and hashes changed files; it never changes a file. A look that is
too old hides a file added a minute ago; looking on every visit is slow with many folders.

## Decision

- A look runs at startup and then every `CHECK_EVERY` (5 minutes) without anyone visiting the page.
  It is a read-only fetch, and file hashes are cached by size and time, so a quiet folder costs one
  request.
- A page visit reuses the last look for at most `PAGE_LOOK_REUSE` (1 minute), or until the client
  config (links, sign-ins) changes. Older than that, the visit looks again.
- `CHECK_EVERY` stays at least twice `PAGE_LOOK_REUSE`, so a busy page cannot turn the background
  look into a loop. A test pins this.

An earlier window of an hour let a file added after a look show as "in sync" for up to an hour.

## Consequences

- The project list is never more than a few minutes out of date.
- Changing the scope label of a server updates the last look in place instead of looking again.

## Affected files

- `src/server/local/mod.rs` (`CHECK_EVERY`, `PAGE_LOOK_REUSE`, `start_looking`, `set_scope`)
- `src/server/local/view.rs` (`refreshed`)
