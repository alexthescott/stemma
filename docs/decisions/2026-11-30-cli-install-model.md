# What `stemma install` sets up

## Context

`stemma install`, `uninstall` and `open` are how a person who never opens a terminal twice gets Stemma
onto a computer and back to its page. The role and reach it asks about are in `docs/hosting.md`
("Role and reach, chosen once"); this records the rest of what it does.

## Decision

- `install` copies the running program into a folder of the person's own, then starts it at every
  sign-in: the page for this computer's folders and, on macOS and Windows, the status icon.
- The page is `serve` with no `--data-dir`, for clients and hosts alike. With no store it serves this
  computer's folders; once the user config remembers a store (`init --remember`, or first-run setup),
  the same service serves that store instead. Nothing has to be reinstalled when a store appears.
- The page always binds to loopback. A tailnet or public address is put in front by something else.
- Only a host keeps the computer awake (`caffeinate`); a laptop that only syncs folders sleeps when it
  likes.
- `install` never touches a store or a folder. Running it again is the upgrade, and keeps the saved
  role and reach unless new flags are given.

## Consequences

- An upgrade cannot change how a node is reached by accident.
- Which store a host serves is decided by the user config, not by the service definition.

## Affected files

- `src/cli/install_cmds.rs`: `kinds`, `Choice`, `settle`, `install`, `print_install`, `open`
- `src/cli/service_cmds.rs`: `service_args`
- `src/cli/mod.rs`: `serve_client_mode`
