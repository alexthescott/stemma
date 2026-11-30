# Purge rewrites one project's history and nothing else

## Context

Sometimes a file must leave a project's past, not just its latest version: a recording that should never have been uploaded, or a file taking space that is needed. Snapshots are immutable and content-addressed, so a past version can't be edited in place.

## Decision

Purge is the one deliberately history-rewriting operation. It writes replacement snapshots whose manifests lack the matched paths (a path matches that file or everything inside that folder, empty folders included), each built on its rewritten parents; points the project's own lines at the replacements; records each old id as an alias of its replacement; and then removes the old snapshots and every object nothing else still reaches.

It never:

* touches another project. A fork keeps its own copy of the old history, so the files stay on disk while anything still reaches them, and the plan names who still holds them. Old snapshots that another project's lines reach move to that project instead of being removed.
* touches a mirrored line (a read-only copy of a peer's work).
* removes an object that any remaining snapshot, a staged upload (`protect`) or a recent write (`grace`) still needs.

`plan_purge` works out everything, including the new snapshot ids, without writing. `purge` applies exactly that plan. New objects are written first (content-addressed, so harmless if the next step fails); moving lines, aliasing, re-homing and removing rows happen in one transaction. Labels and notes on files the project no longer holds anywhere are erased as tombstones so the erasure reaches peers.

The ordinary kind of removal, `remove_paths`, only adds a new version without the paths; older versions keep them.

## Consequences

Peers that already pulled the old history keep it (see `docs/sync-model.md`, history rewritten there). Contents no version holds any more are reported so their previews can be dropped.

## Affected files

- `src/repo/purge.rs`: `plan_purge`, `purge`, `rewrite_history`, `retire_replaced_versions`, `rehome_targets`, `sweep_remaining_history`, `write_rewritten_history`, `free_garbage`, `remove_paths`, `resolve_alias`
