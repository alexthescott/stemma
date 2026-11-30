# Deleting a project removes index rows only, and re-homes shared snapshots

## Context

Snapshots are content-addressed and filed under whichever project stored them first. A fork's history can therefore run through snapshots filed under the project it was forked from. Deleting that origin must not cut the fork's history short, and deleting rows must not silently remove objects.

## Decision

* `delete_project` removes only index rows: the project, its lines, memberships, and the snapshots nothing else reaches. Objects (chunks, manifests) are left; `stemma gc` reclaims whatever no remaining snapshot reaches, behind its own dry-run default.
* A snapshot of the deleted project that another project's lines still reach is not deleted: it is re-homed to a project that still reaches it, so forks keep their full history.
* `plan_delete_project` works out the same result and changes nothing.
* The permanent kind, `delete_project_and_reclaim`, then removes the objects only the deleted project reached. It looks only at the objects of the snapshots it just removed (no scan of the whole store). A candidate is kept if any remaining snapshot reaches it (archived projects included), if it is in `protect` (staged uploads), or if it is younger than `grace` (an in-flight snapshot may be about to use it). If any remaining manifest can't be read, nothing is removed and the report says why.

## Consequences

Deleting the origin of a fork leaves the fork whole, with the same ids. Disk space comes back either through `stemma gc` or through the permanent delete; both refuse when they can't see the whole picture.

## Affected files

- `src/repo/delete.rs`: `plan_delete_project`, `delete_project`, `delete_project_and_reclaim`, `DeletePlan`, `Reclaimed`
