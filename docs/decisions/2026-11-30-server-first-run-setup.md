# First-run setup hands over to the real server in the same process

## Context

A computer with no store runs `stemma serve` in client mode (sync screens only). A person who wants
this computer to become a node should be able to do that from the page instead of the command line.

## Decision

Client mode mounts two first-run routes (`src/server/client_setup.rs`): list the places a store
could go, and create one. Creating the store does what `stemma init --remember` does. When it is
done the client-mode server stops, and the command line starts the real server in the same process
on the same address (`cli::serve_client_mode`), so the page only has to wait for it and sign in.

The CLAUDE.md rules hold: a store is only created in a place the person chose, never on a drive that
cannot be trusted with one (exFAT, FAT), and the computer's own disk needs an explicit second yes.
The routes refuse when a data directory is already configured.

## Consequences

- No second process or port; the address the person opened keeps working.
- `Setup::created` is checked after the server stops to decide whether to hand over.

## Affected files

- `src/server/client_setup.rs` (`Setup`, `create_store`)
- `src/server/client_mode.rs` (`serve`)
