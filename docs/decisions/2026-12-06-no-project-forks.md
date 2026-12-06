# Forking is lines only; there are no project forks

## Context

`docs/spec.md` §4.3 had two forks: a line (a new named head in the same project) and a project (a
new project starting at a snapshot, recording `forked_from_project`). The owner decided that a fork
is always a new line, and that the product has no project fork. No project had been forked.

## Decision

- Removed `stemma fork-project`, `POST /api/projects/{project}/fork-project`, `Repo::fork_project`
  and the "fork project" screens. The fork dialog on the project page makes a line, and only
  someone who can edit the project sees it (a viewer cannot make a line).
- A new migration drops `projects.forked_from_project` and `projects.forked_from_snapshot`. The
  `forked_from` field left the project list and detail JSON, and `DeletePlan.forks` and the
  `forks` field of the delete preview went with it.
- Two projects can still share a snapshot's history (a pull, a purge that re-homes versions), so
  delete re-homing, `held_by_projects` and the storage "shared" column stay. Tests that need two
  projects with shared history use a `#[cfg(test)]` fixture, `Repo::fork_project`.

## Consequences

Someone who wants a variation with its own members and its own name creates a project and snapshots
into it; nothing links the two. Whether the sharing code is still reachable in production is a
question for `docs/ideas.md` ("Shared history between projects").

Settled in the same pass (spec §15): no license is chosen; a file name that is not valid UTF-8 is
refused at ingest with a message to rename it (`src/ingest/path.rs`), not stored as bytes.
