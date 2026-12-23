# Docs: where each rule lives

These docs are the source of truth for *why* the code is the way it is. Source comments hold only
what must sit beside a line (a hazard, a contract), and point here for the rest:

```rust
// why: docs/sync-model.md, "Files-only mode"
//! Rules: docs/spec.md §8.
```

A pointer names a file and, where it helps, a heading of it (`"<Heading>"`, matched from its
start) or a spec section (`§N`). `tools/comment_check.py` (the `comments` stage of
`tools/regress.sh`) fails when a pointer's file or heading no longer exists, so renaming a heading
means updating its pointers. When a rule changes, change the doc first; the comment follows.

## Design

| doc | owns |
|---|---|
| [spec.md](spec.md) | the original design; §4, §5 and §8 are file-format and cross-platform commitments |
| [encoding.md](encoding.md) | canonical JSON for manifests and snapshots (what gets hashed) |
| [architecture.md](architecture.md) | how the layers fit, storage and database choices |
| [sync.md](sync.md) | node-to-node pull and push, mirrors, labels and notes |
| [sync-model.md](sync-model.md) | accounts across nodes, signing, files-only folder sync, the local web UI |
| [people-and-nodes.md](people-and-nodes.md) | how people, nodes and accounts relate and move between each other |
| [hosting.md](hosting.md) | the ways to run a node, reach, starting when you sign in, public addresses |
| [install.md](install.md) | the release packages, what opening Stemma does, uninstalling |
| [windows.md](windows.md) | the Windows installer: what is in stemma.exe, building it here, the hand-off check |
| [release.md](release.md) | making a release: the checks, building, trying the packages, the upgrade test |
| [crypto.md](crypto.md) | every cryptographic algorithm in use, and its post-quantum status |
| [threat-model.md](threat-model.md) | who can reach what, and what Stemma does not protect |
| [acceptance.md](acceptance.md) | the spec's acceptance tests and the tests that cover them |

## Decisions

[decisions/](decisions/) holds one record per decision that came out of the code rather than a
design doc: context, decision, consequences, affected files. Add one when a *why* runs past two
lines (`/comment-audit` does this); name it `YYYY-MM-DD-<area>-<topic>.md`.

| record | decision |
|---|---|
| [cli-install-model](decisions/2026-11-30-cli-install-model.md) | what `stemma install` sets up |
| [cli-windows-running-binary](decisions/2026-11-30-cli-windows-running-binary.md) | replacing a running program on Windows |
| [share-links](decisions/2026-12-19-share-links.md) | public links with a password, an expiry and one fixed version |
| [file-dates](decisions/2026-12-20-file-dates.md) | added / changed dates from history; list columns per account |
| [no-project-forks](decisions/2026-12-06-no-project-forks.md) | forking is a new line; there is no project fork |
| [account-home-move](decisions/2026-12-06-account-home-move.md) | converting an account in place when its person's own node becomes its home |
| [tray-icon-mark](decisions/2026-12-07-tray-icon-mark.md) | the tray icon: the stemma mark, a corner glyph per state, template images on macOS |
| [client-case-only-renames](decisions/2026-11-30-client-case-only-renames.md) | case-only renames on drives that ignore case |
| [client-down-sync-safety](decisions/2026-11-30-client-down-sync-safety.md) | the rules for bringing a folder down |
| [crypto-post-quantum](decisions/2026-12-04-crypto-post-quantum.md) | moving to lattice (post-quantum) cryptography: TLS, then hybrid ML-DSA signatures |
| [sync-empty-folders](decisions/2026-12-05-sync-empty-folders.md) | empty folders travel with a synced folder, and their removal follows |
| [ingest-snapshot-stat-cache](decisions/2026-12-01-ingest-snapshot-stat-cache.md) | `snapshot` skips files with unchanged size and modified time |
| [store-clone-file-objects](decisions/2026-12-13-store-clone-file-objects.md) | big files stored as copy-on-write clones that share disk space with their folder; the handoff from a sync client on the same computer; NTFS |
| [peer-project-scoped-references](decisions/2026-11-30-peer-project-scoped-references.md) | a pull or push refers only to what the project holds |
| [peer-picture-record](decisions/2026-12-19-peer-picture-record.md) | a project's picture syncs as one versioned record; the node that is ahead wins |
| [model-stored-manifest-decode](decisions/2026-12-01-model-stored-manifest-decode.md) | stored manifests skip the re-encode when their hash matches |
| [preview-prebuild](decisions/2026-11-30-preview-prebuild.md) | pre-building previews in the background |
| [preview-waveform-peaks](decisions/2026-11-30-preview-waveform-peaks.md) | how many peaks a waveform keeps |
| [audio-conversion-quality](decisions/2026-12-18-audio-conversion-quality.md) | what a wav or mp3 conversion keeps from the source |
| [repo-history-purge](decisions/2026-11-30-repo-history-purge.md) | purge rewrites one project's history and nothing else |
| [repo-live-backup](decisions/2026-11-30-repo-live-backup.md) | backups run while the server is serving |
| [repo-project-deletion](decisions/2026-11-30-repo-project-deletion.md) | deleting a project removes index rows, re-homes shared snapshots |
| [repo-ui-prefs](decisions/2026-11-30-repo-ui-prefs.md) | per-user preferences and highlight colors |
| [server-event-stream](decisions/2026-11-30-server-event-stream.md) | the event stream says only "look again" |
| [server-first-run-setup](decisions/2026-11-30-server-first-run-setup.md) | first-run setup hands over to the real server |
| [server-local-look-timing](decisions/2026-11-30-server-local-look-timing.md) | how often the local sync API looks at folders |
| [server-node-proxy](decisions/2026-11-30-server-node-proxy.md) | client mode forwards the API and keeps some answers offline |
| [service-per-user-agents](decisions/2026-11-30-service-per-user-agents.md) | background services are per-user agents |
| [service-windows-supervisor](decisions/2026-11-30-service-windows-supervisor.md) | the Windows task runs a supervisor |
| [web-audio-player](decisions/2026-11-30-web-audio-player.md) | one audio element for the whole app |
| [web-project-page](decisions/2026-11-30-web-project-page.md) | the project page's header and history |
| [web-sync-page](decisions/2026-11-30-web-sync-page.md) | the sync page, ordered by urgency |

## Working notes

[ideas.md](ideas.md) (later ideas, out of scope), [type-safety-plan.md](type-safety-plan.md)
(planned, not started), [tidy-up-plan.md](tidy-up-plan.md) (mostly done), [known-bugs.md](known-bugs.md) (open problems),
[archive/](archive/) (finished build plans, kept as
the record).
