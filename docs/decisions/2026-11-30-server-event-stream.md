# The event stream says only "look again"

## Context

Pages need to notice changes made elsewhere (another tab, a sync client, a peer pushing) without
polling every route. An event that described the change would have to be filtered per account and
would put names and paths into a long-lived channel.

## Decision

`GET /api/events` (and `/api/local/events` in client mode) is a server-sent event stream whose
events carry only a kind and, at most, the random id of the page that made the change
(`x-stemma-page`, so that page can skip the echo of its own work). No names, paths or account ids.

Kinds:

- `hello`: sent first, so a page knows the stream is live.
- `sync`: a change was made through this server (a snapshot, an upload, an edit, a peer pushing).
- `job`: a node action, or on `/api/local/events` a folder job, started or finished.
- `busy`: `/api/local/events` only; another process started or stopped syncing a folder.
- `node`: reserved for a peer becoming reachable or not.

A page that hears an event fetches what it shows again. A page that missed one (a dropped
connection) loses nothing, because it fetches on reconnect. A listener that falls behind gets one
`sync` in place of everything it missed. Changes are announced by a middleware after any successful
non-read request under `/api`; reads and refusals say nothing.

## Consequences

- Nothing in an event can leak between accounts, and there is nothing in one worth logging.
- Every event costs each listening page a refetch; events are coarse on purpose.

## Affected files

- `src/server/events.rs` (`Kind`, `Bus`, `stream`, `sse`, `announce_changes`)
- `src/server/local/mod.rs` (`get_events`)
