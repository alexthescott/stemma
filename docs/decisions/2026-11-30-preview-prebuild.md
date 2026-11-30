# Pre-building previews in the background

## Context

Previews are made on first view (`docs/spec.md` §6), so the first person to open a new upload waits
for its waveform or thumbnail. Building ahead removes that wait, but must never make a person who
opens a file queue behind a backlog of old history.

## Decision

- One low-priority thread looks at every snapshot it has not seen yet, newest first, so fresh uploads
  come before the backfill of old history.
- It finds audio and image files with no recorded preview and feeds them to the normal worker pool,
  keeping at most `MAX_INFLIGHT` (1) of its own jobs in the pool. If the queue is full it puts the job
  back and waits.
- It skips anything already recorded, failed ones included: nothing is retried automatically.
- A snapshot whose chunks are not all here yet (a partial copy) is looked at again on a later pass;
  missing data is not a failure.
- Clearing the cache bumps an epoch; the thread then forgets what it has seen and starts over.
  Turning the cache off stops it building ahead, and turning it back on bumps the epoch.

## Consequences

- Previews are usually ready before anyone opens the file, without slowing interactive requests.
- A preview that failed stays failed until the cache is cleared.

## Affected files

- `src/preview/prebuild.rs`: `MAX_INFLIGHT`, `discover`, `start`
- `src/preview/mod.rs`: `PreviewService::epoch`, `note_cleared`, `set_policy`
