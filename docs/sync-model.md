# Sync model

Status: design agreed. Core built and tested (user keys, attestation, user signatures, remote-delete rule). Server, CLI and peer-protocol wiring not yet done. Extends `docs/sync.md`.

## Principle

Every movement of data between places is an explicit snapshot operation. Nothing moves on a
timer, on a file change, or as a side effect of a policy. The four operations are:

| Op | Direction | Effect |
|---|---|---|
| **pull** | node ← node | fetch snapshots into a mirror `<line>@<peer>`; never touches own lines |
| **push** | node → node | send snapshots to a peer with a push grant; receiver records a mirror |
| **merge** | local | resolve two heads into a 2-parent snapshot |
| **delete** | local, or remote | remove a line, project, or copy (see Delete) |

Forks (`local → local`) create new lines or projects and move no data.

## Policies are labels

Each project on each node has one policy. A policy changes what the UI offers, never what runs.

- `local`: never pushed or pulled from this node.
- `hold`: pull offered when the peer is ahead ("3 versions behind, pull?").
- `sync`: push and pull offered each time, one click each.
- `origin`: this node accepts pushes into the project.

The sync page lists **pending ops** per project, one row each, as a table with the project's folder here and its state on every
linked node. Each cell with a move is a button that runs exactly one op. On top of the table, **safe moves** offers the pushes and
bring-ins that lose nothing as one batch: `POST /api/local/batch/plan` lists them (a diverged folder, a bring-in that would delete
files or ask a question, and a cut-off transfer are left out, with why) and `POST /api/local/batch/run` runs exactly that plan,
refusing with 409 if any folder changed since it was made. Settings (this computer, reach, nodes, accounts) are on `#/sync/setup`.

## Delete

**Local delete** (remove a line, project, or local copy of a version) is allowed for any user
with local access to the project.

**Remote delete** (ask a peer to drop its mirror or copy) is allowed only for:

1. the **uploader** of the snapshot(s) being removed, and
2. the **owner** of the project.

Other members can delete locally, not remotely. A remote delete only removes that peer's mirror
or copy. It never removes a line the peer owns, and never removes history another node or line
still references. Chunks are reclaimed only by `gc`, as today.

### Warnings before destroying a local copy

If a local folder is synced (linked, or checked out for sync), any operation that deletes or
trims local files shows a **large warning first**. This covers deleting the local copy of a
project, and removing files from a synced folder (including `sync --down` removals and
`sync` with deletions).

The warning:

- names the project and folder, and the number of files and bytes that will be removed;
- lists, or links to, what is only held here: versions no other node holds;
- if nothing else holds a version, offers **push first** as the default action;
- requires typing the project name to confirm when any version would be lost.

Nothing is removed until the person confirms. Declining changes nothing.

## Keys (built)

- Each account has an ed25519 key. Secret stored only sealed under the password (argon2id + ChaCha20-Poly1305, public key as associated data). Password change re-seals the same key; admin reset revokes it and makes a new one.
- The node attests each user public key. Peers accept a user key only with that attestation (`import_user_key`).
- A snapshot made by a user can carry that user's detached signature (`sign_as_user`), beside the node's.
- Remote delete allowed for the snapshot's uploader (key that signed it) or the project owner key, only via a node that attested the requester's live key.
- Attestation binds the key, not the display name. Names stay unverified labels.

## Not yet wired

- Login unlocks the key into the session; password set paths call `ensure_user_key` / `rekey_user`.
- Snapshot creation from the web and CLI adds the user signature.
- Pull/push send and check user keys and attestations.
- Remote-delete endpoint and its UI/confirmation flow.
- `projects.owner_key` set at project creation.

## Open issues

1. **Shared-node accounts.** Resolved by the home node vouching (see "Signing in with another node" below), not by user keys: an account that only uses passkeys has no key, and an admin reset makes a new one, which would split the person in two. User keys remain for signatures and remote delete.

## Signing in with another node (built)

A person with an account on node A signs in on node B without a second password. A vouches; no password or hash is ever copied.

- **Off by default.** B's admin turns it on per paired node ("sign in with this node" under the node on the sync page; `POST /api/nodes/{peer}/signin`). Turning it off, or unpairing A, signs out everyone A signed in, at once.
- **The flow.** B's sign-in page lists the nodes allowed. Choosing one, B signs a request (A's key, B's key, the page's own address, a nonce, ten minutes) and sets a cookie holding the nonce. The browser goes to A, where the person signs in as usual (password or A's own passkey) and confirms. A checks the request is from a node it is paired with and signs an assertion (B's key, A's key, the account's id and name on A, the nonce, the expiry). The browser carries it back; B checks A's signature, that A may vouch here, and that the nonce is the one in this browser's cookie, and spends it. Both messages travel in the URL fragment, which browsers never send to a server.
- **Who the person is on B.** An account found by A's key plus the account's id on A, never by name. The first time, it takes A's name, or `name@A` when B already has someone of that name. It is a member with no projects until B's admin shares some. No password opens it, and it cannot sign in any other way (a passkey added on B would outlive unpairing A).
- **How long.** A day at most; then the person signs in through A again. Sooner when their password changes on A (from the page, a reset link or `stemma user passwd`) or their account is removed there: A tells each paired node (`POST /api/peer/signout`, signed), which ends that person's sessions at once. A node only ever signs out people it vouched for. A node that is off misses the notice; its session still ends within the day. A only vouches for its own accounts, never for someone another node signed in there.
- **Never an admin.** An account another node vouches for stays a member however it is asked (`Repo::set_role` refuses); admin on this node is a separate account made here. See `docs/threat-model.md`.
- The message formats are in `src/identity/signin.rs`; the HTTP is `src/server/vouch.rs`.
2. **Watch mode.** Resolved: `stemma watch` only looks (read-only; the server's own fetch runs every five minutes) and never sends or changes anything.

## Files-only mode (built)

A computer that only syncs folders keeps **no store**. The node holds all history; the folder is the only copy of work
that has not been pushed. A folder follows a line and remembers the version it last matched (its *base*) in the client
config directory, with a small cache of that version's file list so changes can be listed offline.

The web UI on such a computer also keeps the node's listings and small previews (file trees, project and version lists,
thumbnails, waveforms, covers, avatars) in the system's cache folder: `~/Library/Caches/stemma` on macOS,
`%LOCALAPPDATA%\stemma\cache` on Windows, `$XDG_CACHE_HOME/stemma` or `~/.cache/stemma` elsewhere. Up to 512 MiB, least
recently used first, per account per node, cleared on sign-out. While a node answers it is still asked every time, so what it
refuses stays refused. With no node, what was kept is shown under the offline banner. Original files and playback copies are
never kept, and the folder is safe to delete at any time. `client::webcache` holds the list of what may be kept.

States, from the folder against the base and the base against the line's head: in sync, changed here, node is ahead,
diverged, plus node not reachable and folder not found. A background fetch (every five minutes, read-only) refreshes them; it never
moves data. Everything that does is a button or a command:

| Op | Effect |
|---|---|
| **push** | send the folder as the next version of the line; if the line moved, to a line of its own (`<line>-diverged-<id>`) |
| **bring in** | three-way merge in the folder (base, the node's head, the folder). Only the node changed it: applied. Only you: left alone. Both: you choose mine, theirs or both. A plan of every file operation is shown first. |
| **stash / reapply** | set changed files aside in `.stemma-trash/`, bring the folder to the node's head; put them back later with the same three-way rules |
| **take theirs** | make the folder match the head. Local changes are pushed to their own line first unless told not to |

A transfer that is cut off (a timeout, a dropped connection, an outage) keeps what already moved, and the folder says so with a
**resume** button (in the web UI; re-running the command does the same). Coming down, each finished file stays as a checked temporary
file in the folder, a partial one carries on with a Range request, and none of them is a real file until everything has arrived. Going
up, the node keeps the upload session, so resuming sends only what it lacks, and a big file carries on from its last piece. The session
is only reused while every file it was told about is still in the folder, so a file deleted since cannot come back. If the node
restarted, its session is gone and the push starts again. A first bring-in that is cut off keeps its link, so the folder stays listed.
Temporary files that no longer belong to what is being fetched are removed by the next transfer.

Nothing the person made is lost: before a file the node has never seen is replaced or deleted, it is kept in
`.stemma-trash/<time>/` (a hard link where the filesystem allows). Each file is re-checked right before it changes, and an
interrupted apply is finished by planning again from the folder as it is. After a merge the folder counts as being at the
node's head, so what still differs is exactly what was kept of the folder's own work, ready to push as a normal fast-forward.
A node host's own folders follow the same rules, through the same screens.

#### One node, several addresses

A node can be reached at several addresses (a tailnet name, a public name, a LAN address), and sign-ins are kept per
address. So that two of them are never two nodes, `/api/token-login` and `GET /api/node` name the node's key and the
addresses other computers can use (never its own loopback). The client keeps both with the sign-in (`credentials.toml`,
`node` and `addresses`) and:

- signing in to a node already known at another address keeps one sign-in, at the new address: the old token is revoked,
  the old address is kept as another way to the node, and links that named it follow (`src/client/nodes.rs`);
- when the signed-in address does not answer, the node's other addresses are tried, each asked `GET /api/instance` which
  node it is, and the token goes only to one that names the same key; the choice is reused for a minute;
- a sign-in made before nodes said who they are learns the key the next time the node is reached;
- the node order (`node-order.toml`) only offers addresses that are signed in.

#### Which page am I? (`GET /api/instance`)

The page asks once at start and gets `{ kind, store, local_folders }`, plus `node` (the node's public key) when the
server is a node:

| kind | served by | browser | folder sync |
|---|---|---|---|
| `host` | a node | on the node's own computer | the host's folders, for its admin |
| `client` | `stemma serve` with no data directory, in front of a node | on this computer | this computer's folders, for anyone |
| `remote` | a node | another device (a phone, the `tailscale serve` address) | none: no folders screens, panels or "on this computer" lines |

A request counts as local only when it connects from loopback, its `Host` names loopback (`127.0.0.1`, `localhost`, `[::1]`), and it
carries no proxy header (`X-Forwarded-*`, `Forwarded`, `X-Real-IP`, `Tailscale-*`). Anything else is `remote`, and on a node the
`/api/local/*` routes refuse it with 403 even for the admin (`src/server/locality.rs`).

#### Playing from the synced folder (`client` only)

On a `client` page, audio plays from this computer's folder when it holds the node's exact file, and from the node otherwise.
The page first asks `GET /api/local/play/check?project&path&hash&size&snapshot` and gives it 5 seconds. The server looks in
the folders linked to that project: first at the same path, then anywhere a sync last saw the same content (a moved or
renamed file). It accepts a file only if its content hash is the one asked for (`src/client/localcopy.rs`), so whatever
state the folder is in, the bytes played are the node's. On a match the player streams `GET /api/local/play` (audio
only, with byte ranges). Otherwise it streams the node's `/file` as before. A toast says why ("not found" / "a different
version" / "didn't answer in 5s") when you're looking at the newest version of a line or the version the folder last
synced to. When you've opened an older version on purpose, a miss is expected and nothing is said. Read-only: nothing
here writes to a folder or to the sync's hash cache. Hashes it works out itself are kept in memory only.

The file list marks each saved file `●` on this computer or `○` only on the node, and each folder `●`, `◐` (partly) or `○`
(`GET /api/local/present?project`). A file the sync hasn't hashed yet is hashed then, up to 1.5 s per request. Any left
over are `unsure` and get no mark, rather than a wrong one.

### Lines that move or go away

A folder follows one line. The node can change that line under it without touching any file here:

- **merged into.** A line whose head is in another line's history reports `merged_into` (computed, nothing stored; `main`
  never reports it). The folder shows "merged into main" and offers *follow main*.
- **line gone.** The line was deleted. The folder keeps every file and shows `line_gone`, with *follow another line* and
  *restore the line*.
- **follow another line.** Changes only which line the link names and keeps the base. The base is in both lines' history, so
  the usual three-way plan applies and nothing changes on disk until it is accepted.

Deleting a line moves its row to `deleted_lines`; no snapshot or object is touched (gc keeps every indexed snapshot), so a
deleted line is restorable for 14 days. Expired rows are dropped lazily. *Delete permanently* drops the row now and still
deletes no version or file. Owners may delete any line but `main`; an editor may delete the line named after them once it is
merged into another. A line holding versions no other line has asks for its name. A merge can be undone: the line returns to
its earlier version and the merged result is kept on an `undo-<line>-<id>` line.

### Live status: how the page and the tray read it

The page and the tray must show the same state. There are two separate readings, with different costs, and each has
one place it comes from:

| Reading | What it answers | Endpoint or command | Cost | Who reads it |
|---|---|---|---|---|
| **activity** | what is moving right now: uploads and downloads with bytes done, and folders another process is syncing | `GET /api/local/activity` | local only, cheap | the page, every 1 s while something moves, else every 4 s |
| **the look** | each folder against its node: in sync, changed here, node ahead, diverged | `GET /api/local/overview` (reuses the last look for 60 s), `POST /api/local/check` (forced) | asks the node once per folder | the page (on visit, on return after 60 s, refresh button); the tray (`stemma status --json --remote`) |

**Activity** is the live part: it carries each transfer's `progress` (`files_total`, `bytes_done`, `bytes_resumed`) and drives
the page's "syncing now" band and speed meters. It is read from the running server, so a transfer started in the page is seen by
every window on that server, and by the tray once the tray reads it.

**The look** is never sent continuously. It runs on a visit (when the last look is over 60 s old), on the refresh button, on
"Check now", and in the background (`stemma watch` hourly, the tray every 15 minutes, and the server's own fetch every five minutes; hashes are cached by size and time, so a quiet folder costs one request). It is read-only: it never
moves a file.

Fetch sequence for the tray (implemented in `src/tray/shell.rs`; the Mac mini check is still open, see `docs/archive/BUILD_PLAN.md` Part L):

1. Start: read `local-url` from the config directory. It holds the server address and its access token. No token, no server:
   the tray falls back to `stemma status --json --remote` alone.
2. `GET /api/local/events` with the token, held open (server-sent events: `hello`, then `job` when one of the server's jobs
   starts or ends and `busy` when another process starts or stops syncing a folder, which the server checks every 2 s from
   the lock files while someone listens; a keep-alive every 15 s). Events carry no names. Each one, and the stream opening
   or ending, wakes the tray for step 3. Silent for 45 s or closed: the tray polls every 4 s and reconnects, waiting longer each
   time up to 30 s.
3. `GET /api/local/activity` with the token: every 1 s while it lists jobs; while idle only when an event says so (or every 4 s
   while there is no stream). Each job becomes a row with the same progress line the page shows (done / total, speed). A
   finished job triggers step 4 once.
4. On start, on "Check now", and after a job finishes: `POST /api/local/check`, then the tray reads the look from the response.
   Every 15 minutes the tray also looks on its own (hourly until 2026-11-24).
5. The tray's dot and menu come from the activity and the look together, through the existing `model` functions, so the dot is
   amber while a transfer runs, whatever the look said.

Before this, the tray polled `stemma status --json --remote` on its own (and on Check now), and still does when there is no `local-url`. That process reads the folders itself and does not see
transfers running inside `stemma serve`, so a download started in the page is invisible to the tray until the look catches up.
That is the gap this section closes. Nothing here moves data: activity and look are reads, and transfers keep the rules above.

