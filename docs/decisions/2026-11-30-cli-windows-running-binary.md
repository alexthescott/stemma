# Replacing a running program on Windows

## Context

`stemma install` copies the program into place, and running it again is the upgrade. On Windows the
installed copy is usually running when that happens: the page and the tray start at log on, and a long
`stemma sync --down` may still be going. Windows will not overwrite or delete a running executable, but
it will rename one.

## Decision

- The new copy is written beside the destination and then renamed over it, so a running copy is never
  half replaced.
- On Windows, when the destination is in use, it is first renamed aside to the first free name of
  `stemma.old.exe`, `stemma.old-1.exe`, ... A second upgrade while an earlier set-aside copy still runs
  takes the next name.
- Each install tries to remove the set-aside copies. One that is still running stays and goes at a
  later install.

## Consequences

- An upgrade never fails because Stemma is running, and never needs the person to quit it first.
- Old `stemma.old*.exe` files can sit in the install folder until nothing runs them.

## Affected files

- `src/cli/install_cmds.rs`: `copy_program`, `copy_program_from`, `set_aside_names`, `sweep_set_aside`,
  test `install_replaces_a_running_copy`
