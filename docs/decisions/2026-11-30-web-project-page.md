# The project page: a calm header of chips, history narrow until asked for

## Context

A project page has to show the files of one version, the line it is on, how it stands against other
copies, who can see it, and its history, without the files (the media) being crowded out.

## Decision

- The header is one row: the project's name, a few facts to glance at (sync, line, access, size), and
  upload. Each fact is a chip that opens a drawer with the rest of it, one drawer at a time. The sync chip
  stays hidden until there is something to say.
- Rarely used actions sit behind one "more" (⋯) button; items that do not apply to the viewer are left
  out, and the button disappears if none are left.
- A line that is fully merged into another is done with: its chip is marked for attention, and deleting
  it is one click in the line drawer, not in a menu. Merged lines this person may delete are grouped in
  the line picker so a project that collects them can be tidied at a glance.
- History is narrow until asked for: a graph of the project to glance at (the rail), or the full history
  beside it. The full history has two views, the list of one line's versions and the graph of every
  line; which one is shown is remembered per account. Inside a folder or with a file open, both show only
  the versions that changed it, unless asked for every version.

## Consequences

- The files take most of the page; everything else is a glance and a click away.
- A project with many merged lines can be tidied without hunting through menus.

## Affected files

- `src/web/ts/project.ts`: `header`, `moreMenu`, `historyColumn`, `historyWindow`
- `src/web/ts/lines.ts`: `canDeleteLine`, `openTidyDialog`
