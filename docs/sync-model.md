# Sync model

Status: design agreed. Per-user keys (below) are parked: their code was removed unwired on 2026-12-05 and the `user_keys` table is left empty. Extends `docs/sync.md`.

## Principle

Every movement of data between places is an explicit snapshot operation. Nothing moves on a
timer, on a file change, or as a side effect of a policy. The four operations are:

| Op | Direction | Effect |
|---|---|---|
| **pull** | node ← node | fetch snapshots into a mirror `<line>@<peer>`; never touches own lines |
| **push** | node → node | send snapshots to a peer with a push grant; receiver records a mirror |
| **merge** | local | resolve two heads into a 2-parent snapshot |
| **delete** | local, or remote | remove a line, project, or copy (see Delete) |

Forks (`local → local`) create new lines and move no data.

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
- lists, or links to, the versions that only this computer holds;
- if nothing else holds a version, offers **push first** as the default action;
- requires typing the project name to confirm when any version would be lost.

Nothing is removed until the person confirms. Declining changes nothing.

## Keys (parked)

Designed, built, never wired, and removed on 2026-12-05 (the last version is in git history before that date); listed in `docs/ideas.md`. The design, should it come back:

- Each account has an Ed25519 key and an ML-DSA-87 key beside it, both secrets stored only sealed under the password (argon2id + ChaCha20-Poly1305). A password change re-seals the same key; an admin reset revokes it and makes a new one.
- The node attests each user public key; peers accept a user key only with that attestation.
- A snapshot made by a user can include that user's detached signature beside the node's.
- Remote delete is allowed for the snapshot's uploader or the project owner key, only via a node that attested the requester's live key.
- Attestation binds the key, not the display name.

## Open issues

1. **Shared-node accounts.** Resolved by the home node vouching (see "Signing in with another node" below), not by user keys: an account that only uses passkeys has no key, and an admin reset makes a new one, which would split the person in two.

## Signing in with another node (built)

A person with an account on node A signs in on node B without a second password. A vouches; no password or hash is ever copied.

- It is off by default. B's admin turns it on per paired node ("sign in with this node" under the node on the sync page; `POST /api/nodes/{peer}/signin`), or with `stemma peer signin <peer> on`, which a node with no browser at its own computer needs. Turning it off, or unpairing A, signs out everyone A signed in, at once.
- B's sign-in page lists the nodes allowed. When the person chooses one, B signs a request (A's key, B's key, the page's own address, a nonce, ten minutes) and sets a cookie holding the nonce. The browser goes to A, where the person signs in as usual (password or A's own passkey) and confirms. A checks the request is from a node it is paired with and signs an assertion (B's key, A's key, the account's id and name on A, the nonce, the expiry). The browser takes it back; B checks A's signature, that A may vouch here, and that the nonce is the one in this browser's cookie, and spends it. Both messages travel in the URL fragment, which browsers never send to a server.
- B finds the person's account by A's key plus the account's id on A, never by name. The first time, it takes A's name, or `name@A` when B already has someone of that name. It is a member with no projects until B's admin shares some. No password opens it, and it cannot sign in any other way (a passkey added on B would outlive unpairing A).
- A session lasts a day at most; then the person signs in through A again. Sooner when their password changes on A (from the page, a reset link or `stemma user passwd`) or their account is removed there: A tells each paired node (`POST /api/peer/signout`, signed), which ends that person's sessions at once. A node only ever signs out people it vouched for. A node that is off misses the notice; its session still ends within the day. A only vouches for its own accounts, never for someone another node signed in there.
- An account another node vouches for is never an admin. It stays a member however it is asked (`Repo::set_role` refuses); admin on this node is a separate account made here. See `docs/threat-model.md`.
- The message formats are in `src/identity/signin.rs`; the HTTP is `src/server/vouch.rs`.
2. **Watch mode.** Resolved: `stemma watch` only looks (read-only; the server's own look runs every five minutes) and never sends or changes anything.

## Moving an account's home (built)

A person with an account on A who sets up a node of their own (W) can make W the home of that account. The row on A is converted in place, so its id, memberships, project-admin roles and tokens stay; only who proves the person is who changes. No password or hash is copied either way.

- To start, A and W must be paired, and A's admin has turned on "sign in with this node" for W (the same right a vouched sign-in needs). The person is signed in on A in a browser, is not themselves vouched there, and is not a node admin (an admin is demoted first; a vouched account cannot be admin except on a `same` pairing).
- The move is the sign-in handshake with the roles reversed and `purpose = move-home` signed into both messages, so it passes as neither a sign-in nor a same-account pairing. A, after a fresh password or passkey check, signs a request for W. The person signs in on W and confirms; W signs an assertion naming their account there (never one W itself got through vouching). Back on A, in one transaction: `home_node` / `home_user` become W and its id, the password is replaced by the vouched marker, passkeys and sessions are removed. API tokens are kept. A vouched row for the same (W, id) that already exists is merged into this one first.
- Afterwards the account signs in on A only through W, for a day at a time, as a member. Tokens made before keep working until they expire or are revoked (`docs/decisions/2026-12-06-account-home-move.md`); none can be made, since there is no password.
- Moving the account doesn't move any data. Afterwards A offers the projects the person administers to W (the project-admin "allow clone" act, unless a node admin has switched cloning off for the pairing); W then brings them in with its normal pull.
- The messages are in `src/identity/signin.rs`; the HTTP is `src/server/account_move.rs`, on the handshake it shares with sign-in and pairing (`src/server/handshake.rs`); the conversion is `Repo::convert_to_linked`.

## People, nodes and projects (built, owner decisions 2026-11-23)

Status: built on branch `sync-model-nodes-build` (record: `docs/archive/build-plan-nodes.md`). What the build settled:

- Identity across nodes is the pair (home node key, account id on that node), never a name. `via_peer` marks access
  that came from a peer; `project_member_claims` holds access for a person with no account here yet and is applied at
  their first sign-in.
- The pairing kind is `same` or `other`; `same` is made only through the home node (the "this is my node too" flow, a
  signed assertion with `purpose = same-account`). Cloning is stored on/off/unset; unset means on for `same`, off for `other`.
- Removals are history. `line_deleted`, `history_rewritten` and `unshared` are recorded once per event and shown on
  the project page; nothing is deleted, and a removal can be dismissed or kept as a line.
- A node admin acts only on the node; the harm-reducing exceptions (unpair, sign-in off, cloning off, kind `other`)
  work from any device. Everything that turns something on needs the at-computer passkey.
- A vouched account can be node admin here only on a `same` pairing (stage 10). The local admin grants it at the
  computer, taken away at once by marking the pairing `other` or unpairing, and confirmed at the computer by signing in
  through its home node there (it has no passkey made here). Making your own node the home of your account is in "Moving an account's home".

The picture it serves: one person makes music on a Mac mini (node), a laptop (client) and a Windows PC (node), and friends
join either by syncing folders or by pairing a node of their own (a Raspberry Pi, say) that their own computers sync with.
Every move is a snapshot pull or push, history only grows, and a person decides between diverged heads.

### Two kinds of pairing

- Same account: one person runs both nodes. Their projects travel with their access, and one "sync" press
  pulls, moves lines that are strictly behind forward, and pushes, for every project they hold. Nothing runs on a timer
  and nothing is merged for them.
- Different account: today's pairing, where projects are chosen one at a time, and nothing about access travels.

The kind is chosen when pairing, by the node admin on each side. Same account also needs the person to sign in on the
new node through their home node, so the home node must be reachable from it (its public address or the tailnet). A home
node that can't be reached rules out same-account pairing; different account still works.

### Two kinds of admin

- A node admin runs the machine and its drive: accounts, pairing, storage, `gc`, backups, permanent deletes. The role is never carried
  to another node, never vouched for, and only usable on that node itself: elevated access needs being at the same
  drive. From any other device these actions are refused, except ones that only reduce harm and destroy nothing:
  signing a person out, revoking a token, turning off "sign in with this node", pausing a pairing. Today a node admin
  can act from anywhere they are signed in, so this tightens it.
- A project admin is the project's originator (who created it; `projects.owner_key`, see "Not yet wired") plus whoever
  the originator makes a project admin. Today's `owner` access. They share the project, set its members, and decide
  whether it may be cloned to another node and pushed into from one.

### Access travels only between same-account nodes

On a same-account node a person's project access matches what they have on the other, through the vouched account
(found by the home node's key and the account's id there, as now). Between different-account nodes nothing travels: the
receiving node's project admins share the copy.

When a project is cloned to another node, its project admins come with it: on the new node they are the source's project
admins at the moment of cloning (those with an account there, or who later sign in through their home node). After that
each node's list is its own. Project admin never stops a node admin removing the copy on their own drive: a friend can
always delete a clone from their own node. Removing it there never touches the source.

### Letting a project travel

Pairing stays a node-admin act. Which projects a paired node may read (clone) or push into becomes a project-admin act,
replacing today's node-admin-only `peer allow` and `peer allow-push`. A node admin can switch cloning off for a pairing,
which overrides project admins: on by default between same-account nodes, off by default between different-account ones.

### Removals arrive as history, never as deletion

A pull only adds (already true, `src/peer/pull.rs`). What is missing is seeing what the other node removed. A pull keeps
everything here and reports, on the project page and in `peer pull` / `peer status`:

- A line deleted there: the mirror stays at its last head, marked "deleted on <node>, <time>". Today it silently
  stays stale.
- A project deleted or no longer shared there: the copy stays, marked the same way.
- History rewritten there (`purge`): the old versions stay here; the mirror moves to the new head and the report
  lists the versions the other node no longer has. Today the mirror moves silently.

Nothing another node does deletes anything here. Removing a copy is a local act under the local delete rules above.
So a node that only pulls (a Pi as a backup) still has everything when another node's drive fails or someone deletes.

### What the sync page shows

In each project's detail on the sync page (not the project page, which stays about files and history), a "held on" row: every node with a copy of the project (it keeps its id across nodes), whether it is same or different
account, how far ahead or behind it is, when it was last pulled, and any removals reported. Each has the one button
that moves it.

### Settled (2026-11-23)

1. Same account needs the person to sign in through their home node, reachable by public address or tailnet.
2. Node-admin actions are refused from every other device, except harm-reducing, non-destructive ones.
3. A clone's project admins match its source at the moment of cloning; a node admin can still delete the clone locally.
4. A node admin can switch cloning off per pairing: on by default for same account, off for different account.

Before building: the schema (pairing kind, originator, per-pairing clone switch, removal records) and the peer protocol
changes are file-format commitments, so they get their own reviewed plan first.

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
diverged, plus node not reachable and folder not found. A background look (every five minutes, read-only) refreshes them; it never
moves data. Everything that does is a button or a command:

| Op | Effect |
|---|---|
| **push** | send the folder as the next version of the line; if the line moved, to a line of its own (`<line>-diverged-<id>`) |
| **bring in** | three-way merge in the folder (base, the node's head, the folder). Only the node changed it: applied. Only you: left alone. Both: you choose mine, theirs or both. A plan of every file operation is shown first. |
| **stash / reapply** | set changed files aside in `.stemma-trash/`, bring the folder to the node's head; put them back later with the same three-way rules |
| **take theirs** | make the folder match the head. Local changes are pushed to their own line first unless told not to |

A transfer that is cut off (a timeout, a dropped connection, an outage) keeps what already moved, and the folder says so with a
**resume** button (in the web UI; re-running the command does the same). Coming down, each finished file stays as a checked temporary
file in the folder, a partial one continues with a Range request, and none of them is a real file until everything has arrived. Going
up, the node keeps the upload session, so resuming sends only what it lacks, and a big file continues from its last piece. The session
is only reused while every file it was told about is still in the folder, so a file deleted since cannot come back. If the node
restarted, its session is gone and the push starts again. A first bring-in that is cut off keeps its link, so the folder stays listed.
Temporary files that no longer belong to what is being fetched are removed by the next transfer.

A moved or renamed file is not downloaded again. A move arrives as a delete at the old path and an add at the new one, and
before fetching the add, the transfer (bring in, take theirs, `sync --down`) looks in the folder for a file whose content hash
(from its own scan) is the one wanted, and copies it into the temporary file instead: a hard link when the old name is going
away in this run and the permissions match (Unix only, and never two new files sharing one set of bytes), otherwise a copy
(a copy-on-write clone on APFS or btrfs). The copy is checked against the hash exactly as a download is; a file that changed
since the scan is not used and the file is downloaded. Every copy is made before anything is deleted, and the old name is
then removed (or kept in `.stemma-trash/`) by the usual rules. Progress counts these bytes as already here, not as download
speed, and the result says how many files were "moved within the folder". The plan shown first says so too: a delete whose bytes
live on under a new name is listed as a move (old → new), not under "will be deleted", beside how much will actually be
downloaded (`reconcile::from_folder`). For the same reason a folder that is only behind, where every delete is such a move,
is still offered as a safe move. A download never writes into a temporary file that
shares its bytes with another file; it starts that file over.

Nothing the person made is lost: before a file the node has never seen is replaced or deleted, it is kept in
`.stemma-trash/<time>/` (a hard link where the filesystem allows). Each file is re-checked right before it changes, and an
interrupted apply is finished by planning again from the folder as it is. After a merge the folder counts as being at the
node's head, so what still differs is exactly what was kept of the folder's own work, ready to push as a normal fast-forward.
A node host's own folders follow the same rules, through the same screens.

#### A file that became a folder

`stems` was one bounced file and is now a folder of stems, or the other way round. A name cannot be both, so here the usual order (new
files in place first, removals after) is reversed for just those names: once everything is downloaded and checked, the synced files in the
way are removed (or kept in `.stemma-trash/` by the usual rules), then the new ones go in (`src/client/down/swaps.rs`). Before anything
changes, whatever else is in the way (a file no version has, an empty folder made here) stops the transfer by name; it is never removed
to make room.

#### A sync already running ("busy", not "wrong")

One sync of a folder runs at a time (the folder lock, `src/client/lock.rs`). A second one that finds it held is **busy**, not
an error: nothing failed and nothing was changed. The client calls it `ClientError::Busy` (not "needs attention", so the tray
and resume notes treat it as "later"), and the server's folder routes answer 409 with
`{ "error", "busy": true, "what", "by", "started" }`, read from what the holder wrote in the lock file (what it is doing, the program,
since when). It is logged once, as an INFO line from the lock, never with the request's body.

A plan preview never waits for the lock; applying, and the command line, still wait up to 10 s for one that is just finishing.
The plan page shows busy calmly ("a sync of this folder is already running (applying a plan, started 16:25:35)") with that
sync's progress from the activity feed (an apply writes its progress where other windows and the tray read it), and when the
folder is no longer busy it looks again: the fresh plan if there is still something to bring in, otherwise where the folder now
stands. The page doesn't offer a retry button, and the apply button is disabled from the click until the answer, so a page can't queue a
second apply.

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
has no proxy header (`X-Forwarded-*`, `Forwarded`, `X-Real-IP`, `Tailscale-*`). Anything else is `remote`, and on a node the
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

### Empty folders

A version lists its empty folders (`encoding.md`, "Empty folders"), and a synced folder syncs them
both ways, so a project that depends on one (Ableton's `Ableton Project Info/`) opens on the other
computer as a project. They are never a conflict and never ask the person to decide.

- The scan lists every folder with no syncable file or folder under it. The project's
  ignore rules decide what is syncable, so a folder holding only `.DS_Store` counts as empty.
- A push sends the whole list in the upload's `declare` (`dirs`, replacing any earlier
  list of that session). The node makes it the new version's list, so a folder deleted here is gone from
  the version. A change to the list alone is a change: it commits a version, and `status` counts it
  (`folders` in the inspection, added to `mine`). A web upload that adds files keeps the line's empty
  folders; a push replaces them.
- Coming down (bring in, `sync --down`, take theirs, linking a folder), Stemma makes the version's folders.
  A folder the new version no longer lists is removed when the old version had it **and** it is still
  empty here, then the empty folders above it that it alone kept alive. Empty means nothing but the
  files the operating system scatters (`.DS_Store`, `Thumbs.db`, `desktop.ini`, `._*`, `Icon\r`); a
  file the project's own ignore rules skip still makes a folder not empty, because those rules can match
  real work. Nothing non-empty is ever removed, and no folder is removed that the old version did not
  list: an empty folder made here and never pushed stays.
- Take theirs (a hard pull) also removes the empty folders here that the version lacks, since it makes
  the folder identical.
- Folders merge as a union of the three lists. The node's new ones arrive, the ones it
  dropped go (when empty), and this folder's own stay and go up with the next push. A conflict on a
  file never involves a folder.
- An older node that doesn't send `dirs` is read as having none, and one that ignores `dirs` in
  `declare` never keeps them; neither breaks the sync.

### Lines that move or go away

A folder follows one line. The node can change that line under it without touching any file here:

- Merged into: a line whose head is in another line's history reports `merged_into` (computed, nothing stored; `main`
  never reports it). The folder shows "merged into main" and offers *follow main*.
- Line gone: the line was deleted. The folder keeps every file and shows `line_gone`, with *follow another line* and
  *restore the line*.
- *Follow another line* changes only which line the link names and keeps the base. The base is in both lines' history, so
  the usual three-way plan applies and nothing changes on disk until it is accepted.

Deleting a line moves its row to `deleted_lines`; no snapshot or object is touched (gc keeps every indexed snapshot), so a
deleted line is restorable for 14 days. Expired rows are dropped lazily. *Delete permanently* drops the row now and still
doesn't delete a version or file. Owners may delete any line but `main`; an editor may delete the line named after them once it is
merged into another. Deleting a line that holds versions found on no other line asks for its name. A merge can be undone: the line returns to
its earlier version and the merged result is kept on an `undo-<line>-<id>` line.

### Live status: how the page and the tray read it

The page and the tray must show the same state. There are two separate readings, with different costs, and each has
one place it comes from:

| Reading | What it answers | Endpoint or command | Cost | Who reads it |
|---|---|---|---|---|
| **activity** | what is moving right now: uploads and downloads with bytes done, and folders another process is syncing | `GET /api/local/activity` | local only, cheap | the page, every 1 s while something moves, else every 4 s |
| **the look** | each folder against its node: in sync, changed here, node ahead, diverged | `GET /api/local/overview` (reuses the last look for 60 s), `POST /api/local/check` (forced) | asks the node once per folder | the page (on visit, on return after 60 s, refresh button); the tray (`stemma status --json --remote`) |

**Activity** is the live part: it holds each transfer's `progress` (`files_total`, `bytes_done`, `bytes_resumed`) and drives
the page's "syncing now" band and speed meters. It is read from the running server, so a transfer started in the page is seen by
every window on that server, and by the tray once the tray reads it.

**The look** is never sent continuously. It runs on a visit (when the last look is over 60 s old), on the refresh button, on
"Check now", and in the background (`stemma watch` hourly, the tray every 15 minutes plus a once-a-minute head check (step 6 below), and the server's own look every five minutes; hashes are cached by size and time, so a quiet folder costs one request). It is read-only: it never
moves a file.

Fetch sequence for the tray (implemented in `src/tray/shell.rs`; the Mac mini check is still open, see `docs/archive/BUILD_PLAN.md` Part L):

1. Start: read `local-url` from the config directory. It holds the server address and its access token. No token, no server:
   the tray falls back to `stemma status --json --remote` alone.
2. `GET /api/local/events` with the token, held open (server-sent events: `hello`, then `job` when one of the server's jobs
   starts or ends and `busy` when another process starts or stops syncing a folder, which the server checks every 2 s from
   the lock files while someone listens; a keep-alive every 15 s). Events don't include names. Each one, and the stream opening
   or ending, wakes the tray for step 3. Silent for 45 s or closed: the tray polls every 4 s and reconnects, waiting longer each
   time up to 30 s.
3. `GET /api/local/activity` with the token: every 1 s while it lists jobs; while idle only when an event says so (or every 4 s
   while there is no stream). Each job becomes a row with the same progress line the page shows (done / total, speed). A
   finished job triggers step 4 once.
4. On start, on "Check now", and after a job finishes: `POST /api/local/check`, then the tray reads the look from the response.
   Every 15 minutes the tray also looks on its own (hourly until 2026-11-24).
5. The tray's icon and menu come from the activity and the look together, through the existing `model` functions, so the icon
   shows syncing while a transfer runs, whatever the look said.
6. Head check: every minute the tray asks each folder's node for the head of the folder's line (`GET /api/projects/<name>`,
   one small request per folder; no folder is walked or hashed) and compares it with the head its last look saw. A head that
   moved starts a look at once, and so does a node that answers again after the last look found it offline (a tray that
   started before its server). The head check is how the tray learns about work another computer pushed: the node's events reach a
   tray only in files-only mode (step 2), and a node host's tray has no `local-url` at all. A failed head check changes
   nothing; the next look reports offline or errors as usual.
7. Config check: each time it wakes (every 4 s without an event stream, at least once a minute with one, for the head check) the tray reads the
   modified times of `links.toml`, `credentials.toml`, `scope.toml` and `device.toml`, the same stamp the server uses to
   tell whether its last look still holds (`client::config_stamp`). A change since the last look starts a look at once:
   bringing the node's version in doesn't move a head on the node, only this computer's record of the folder, so the head check
   alone would leave the tray saying "behind" until the next look. Local reads only.
8. A folder that falls behind (the node has a newer version and nothing changed here) is announced once per new version,
   while notifications are on. Diverged and error stay announced as before; a state already there when the tray starts is
   not announced as news.

Before this, the tray polled `stemma status --json --remote` on its own (and on Check now), and still does when there is no `local-url`. That process reads the folders itself and does not see
transfers running inside `stemma serve`, so a download started in the page is invisible to the tray until the look catches up.
The activity feed and event stream close that gap. Nothing here moves data: activity and look are reads, and transfers keep the rules above.

