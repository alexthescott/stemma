# The sync page: ordered by urgency, settings on their own screen

## Context

The sync page (`#/sync`) has to show, on one screen, what is out of step between this computer's
folders, the node and the nodes linked to it, and what can be done about it. Earlier versions split this
into tabs by kind of object (folders, projects, nodes), which put the thing that needed a decision behind
whichever tab it happened to live on. The settings (what this computer is, reach, nodes, accounts) are set
once and read rarely, and sat in the way of the day-to-day view.

## Decision

- The day-to-day page (`synchub.ts`) is ordered by urgency, not by kind of object:
  - map: this computer, the node, and the nodes linked to it, with what waits on each link;
  - needs you: folders and lines waiting for a decision (diverged, line gone, node ahead, merged up);
  - safe moves: the pushes and bring-ins that lose nothing, reviewed as one plan, then run as planned
    (see `docs/sync-model.md`);
  - projects: one table, each project's folder here and where it stands on every linked node;
  - not following: shared with you, nothing downloaded until you bring it in;
  - setup: one line per setting, each linking to its section of the setup screen.
- Nothing syncs by itself: every move is a button, and a plan is shown before files change.
- The settings live on their own screen, `#/sync/setup` (`syncsetup.ts`): one plain section each (this
  computer, reach, nodes, accounts), with a rail that jumps between them and shows each one's current
  value. Nodes are loaded only when that section is opened.
- Old addresses keep working: the tab addresses (`#/sync/folders`, `#/sync/projects`) scroll to the
  table; the settings addresses (`#/sync/nodes`, `#/sync/reach`, ...) open the setup screen at that
  section. A computer with folders and no node signed in sees the same page, without the parts a node fills. The drill-down screens of a single folder (`#/folders/folder`, `plan`, `setup`) keep their own
  routes.

## Consequences

- Whatever needs a person is at the top, whatever kind of object it is.
- Bookmarks and links to the old tabs still land somewhere sensible.

## Affected files

- `src/web/ts/synchub.ts`: `syncHubView`, `waiting`, `safeMoves`, `setupSummary`
- `src/web/ts/syncsetup.ts`: `SECTIONS`, `isSetupAddress`
- `src/web/ts/app.ts`: route table
