# File dates come from version history, and the list's columns are chosen per account

## Context

The owner wanted the files view to show when a file was created and modified, and to choose which
details the list shows. The store keeps no file times: mtime is not part of a file's identity
(spec §4), and adding it to manifests would change the on-disk format.

## Decision

- **added** is the time of the version that brought the path in, the last time it was missing in
  the version before. Moving a file away and back starts it over.
- **changed** is the time of the newest version that gave the path different content, and
  **changed by** that version's author. Both follow first parents, so a merge counts only for what
  it brought in (the same rule as `log_touching`).
- A folder shows the earliest **added** and the latest **changed** of the files inside it.
- `GET /api/projects/{p}/dates?ref=` answers `{path: [added, changed, changed_by]}` for one version,
  apart from `tree`, so the file list never waits for the history walk. A version's history never
  changes, so the answer has an ETag per version and the server keeps the last few in memory.
- The optional columns (kind, items, size, added, changed, changed by, plays) are stored as
  `ui.fileColumns`, a comma list, per account like the layout and the sort (`repo/prefs.rs`). The
  owner first agreed to per browser, on the mistaken premise that layout and sort were per browser;
  they are per account, and the columns follow them.

## Consequences

- A file edited but not saved yet has no dates until it is saved.
- The first look at a long history reads every manifest along the line once.
