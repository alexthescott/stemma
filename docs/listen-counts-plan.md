# Plan 4 of 5: listen counts

Branch `feat/listen-counts`. Small schema decision.

## What the owner gets
- A play count beside each audio file and in its info panel. No names, no record of who listened, and nothing leaves the node.

## How
1. Schema (to sign off): migration adds `file_listens (project_id, content_hash, count, updated_at)`. One row per file version, with no user column, so it can't become a record of who listened.
2. When does a play count? I'd say after 30 seconds of playback, or half of a shorter track, once per page session per file. The player posts once to `POST /api/projects/{p}/filemeta/listen`.
3. Viewers and above can count; the owner's own plays count too (simplest; owner's call).
4. Counts never sync between nodes. Each node counts its own listeners (the same rule as favorites).
5. Offline plays (plan 1) are counted after reconnecting, or not at all. I'd say not at all, to keep it simple.

## Tests
- Rust: a count increments; a non-member is refused; nothing is sent on pull or push.
- UI: play past the threshold and the count goes up by one, not on each seek.

## Estimate
About half a day.
