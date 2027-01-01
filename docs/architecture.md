# Architecture

```
            CLI (clap)                     Web UI (vanilla ES modules, embedded)
                |                                        |
                v                                        v
           +----------+      HTTP/JSON      +------------------------+
           |   repo   | <------------------ |  server (axum, auth)   |
           +----------+                     +------------------------+
             |      |                          |            |
   +---------+      +--------+                 v            v
   v                         v           preview workers   file/zip streaming
ingest (walk, NFC,        db (SQLite,         |  (ffmpeg, image)    |
 validate, ignore)        WAL, migrations)    +----------+----------+
   |                                                     v
   +-----------------> store (BlobStore trait, LooseFileStore, FastCDC) <--- model (hash, manifest, snapshot, canonical JSON)
```

## Layers

| Module | Responsibility |
|---|---|
| `model` | `Hash` (BLAKE3), `Manifest`, `Snapshot`, canonical JSON encoding. Pure, no I/O. Format spec: `encoding.md`. |
| `store` | `BlobStore` trait (`has/get/put/delete/list/stat`), `LooseFileStore` (atomic writes), streaming FastCDC chunker and reassembly. `get` can return `Missing` so a future lazy/remote backend slots in. |
| `db` | SQLite schema as an append-only migration list (`PRAGMA user_version`), WAL, `synchronous=NORMAL`. |
| `identity` | Node keys, request and sign-in signing. Pure: no clock, network or database. |
| `net` | The HTTP client, server addresses and client errors. |
| `repo` | Operations spanning store + db: projects, lines, commit, fork, resolve refs, checkout, verify, gc, users/sessions/preview index, the data-dir layout and `LOCK`. |
| `ingest` | Folder walk, NFC normalization, collision and Windows-name validation, ignore rules. Validates before reading any content. |
| `preview` | Worker pool, thumbnails, waveform, AAC proxy, ffmpeg discovery. |
| `server` | axum routes, sessions + CSRF, rate limiting, Range/zip streaming, embedded assets. |
| `peer` | Node-to-node pairing, pull and push. |
| `client` | Linked folders on a computer: sync, reconcile, status, sign-ins. |
| `service`, `tray` | The background services and the status icon; thin views over the rest. |
| `platform` | What differs between operating systems: paths, the clock, fsync of folders. |
| `cli` | clap commands; thin. |

### Types that rule out mix-ups

- `UserId` and `ProjectId` (`src/repo/ids.rs`) are read from the database, never made from a bare number: there is
  no `From<i64>`, and a test fails to compile if one is added. An account's number on its home node is a `HomeUser`,
  which is not a `UserId` here.
- `PubKey` (`src/identity/mod.rs`) is the 64 hex digits a node is known by: its Ed25519 key or, once bound, its id.
  Text from another node is checked where it becomes one.
- `Session.auth` is a browser with a CSRF token, or an API token with its id. A route for browsers only calls
  `require_browser`.
- Deleting or purging a project takes a `Confirmed` (`src/repo/confirmed.rs`), made only by comparing the name the
  person gave with the project's.

## Data model

* A chunk is raw bytes, `id = blake3(bytes)`. Files < 256 KiB are one chunk; an empty file has zero chunks.
* A manifest is a sorted list of `{path, size, executable, file_hash, chunks}`, plus an optional `dirs` list of folders that hold nothing (omitted when empty, so older manifests keep their ids); id is the hash of its canonical JSON.
* A snapshot is `{manifest_id, parents[], author, timestamp(seconds), message}`; id is the hash of its canonical JSON.
* SQLite holds only mutable pointers and indexes (projects, lines, snapshot index, users, sessions, preview status). Snapshot rows
  can be rebuilt from snapshot objects. Lost `previews/` is harmless.

Objects are immutable and idempotent to write, which is what makes forks free and what Phase 2 sync will rely on.

### Reserved columns and tables

Migrations are append-only, so what a parked feature added stays in every database. These are
written by nothing and read by nothing; a later feature may use them, with the meaning given, or
leave them:

| where | added for | state |
|---|---|---|
| `users.user_pubkey`, `users.key_sealed` | per-user signing keys (sync-model.md, parked) | always NULL |
| `user_keys` (and its `pq_pubkey`, `attest_sig_pq`) | the public keys an account was known by | always empty |

Nothing may give them another meaning: an older database may hold rows written by a development
build.

## Safety properties

* Writes are atomic: temp file in `tmp/`, `fsync`, `rename`. A pulled cable cannot leave a torn object at its final path.
* Only `init` creates a data dir; nothing creates a store silently.
* gc is conservative: every snapshot of every project keeps its objects; dry-run by default; exclusive lock; a one-hour grace period for
  objects not yet attached to a snapshot; aborts if the index and store disagree or any manifest is unreadable.
* File access is always object id or a manifest-path *lookup*; user strings are never joined onto filesystem paths
  (checkout additionally rejects `..`/absolute manifest paths).
* HTML/JS/XML are served as `text/plain`, SVG with a sandbox CSP, unknown types as attachments, everything with `nosniff`.
* Auth uses argon2id; 256-bit random session tokens stored hashed; `HttpOnly; SameSite=Lax` cookies (`Secure` behind HTTPS); CSRF token
  (derived from the session) required on every write; sign-in rate limiting and an Origin check.
  Made-up API tokens are limited per address too, but a good one never meets that limit: it is too long to
  guess, and others at its address must not lock it out.

## Accounts and access

`users.role` is `admin` or `member`. People are created by **invite**: a 256-bit single-use token (stored hashed, 7-day expiry) whose
acceptance sets the password; the same flow resets passwords and ends the person's other sessions. `project_members` maps
`(project, user)` to viewer / editor / owner; only a membership row grants access (admins manage accounts but are not implicit
owners; migration v19 handed ownerless projects to the admins), and a project always keeps at least one owner. Every project route goes through
`Repo::require(project, user, role, needed)`, which answers *not found* when you have no access (indistinguishable from a missing
project) and *forbidden* when you have some but not enough. Snapshot references are resolved with `resolve_in`, which also requires
the snapshot to be reachable from the project's own line heads, because ids resolve globally and would otherwise let a viewer of
project A read project B through a bare id. Access is re-checked when an upload commits.

## Passkeys (WebAuthn)

Passwords stay the baseline (bootstrap, invite acceptance, fallback); passkeys are additive. We use
the `webauthn-rs` crate with its `conditional-ui` (discoverable) API for **usernameless** sign-in:
tap Touch ID / Face ID / a phone, no name typed. A credential stores only its public key (the
serialized `Passkey`, which also holds the signature counter) in `webauthn_credentials`; a per-user
`users.webauthn_handle` (a UUID, minted on first registration) is what a discoverable assertion maps
back to. In-flight registration and sign-in ceremonies live in memory (`server::webauthn::Ceremonies`),
single-use and pruned after five minutes, so a restart only drops challenges in flight.

A passkey is bound to one **relying-party id** (a hostname) and the page must be a secure context.
The relying party is fixed at startup from `config.toml`: `passkey_rp_id` plus `passkey_origins`
(each HTTPS, host matching the id). When those are unset, a `http://localhost:<port>` dev fallback lets the
server's own machine work with no config. `rp_id` cannot change later without invalidating every
registered passkey, so it is a config commitment like the on-disk formats. Sign-in endpoints are
public but rate-limited per IP and origin-checked exactly like password sign-in; register/manage
endpoints require a session and CSRF. The `conditional-ui` feature is enabled; registration and sign-in
*state* serialisation is not (ceremony state is kept as live values, never persisted).

The sign-in page offers "use a passkey" only when someone has a passkey for the relying party this
browser would use (`/api/webauthn/available` answers `registered`). That tells an anonymous visitor
one bit, whether the node has any passkey for that address, and saves everyone else a button that
can only fail.

## Nodes, pairing and signatures
Each data directory has an Ed25519 node key (`node.key`) and an ML-DSA-87 one (`node.pq.key`),
both mode 0600. Nodes pair once with a
one-time code, then talk through signed, replay-protected requests (`src/identity/mod.rs`,
`src/server/peer/mod.rs`). A peer sees only projects it has been allowed. A pull
(`src/peer/pull.rs`) only adds: objects are hashed before they are stored, the database learns of
them afterwards, and the peer's lines become mirrors (`main@alice`) that only a pull of that peer
can move. Matching a mirror with your own line of the same name gives the line states shown in the
UI (`src/repo/remote.rs`).

Every snapshot a node creates is signed with its key; the signature is stored beside the snapshot
and travels with it when pulled, so a version keeps its maker's signature through other nodes. A
signature is evidence, not permission: versions are shown as made by this node, by a paired peer,
by an unknown key, or unsigned, and nothing is refused or trusted because of it. A signature that
fails to verify stops a pull before anything is recorded.

A paired node can also vouch for its people signing in elsewhere, when the other node's admin
allows it (`src/identity/signin.rs`, `src/server/vouch.rs`). Two signed texts, each one line per
field and bound to both node keys:

    stemma-signin-request-v1 \n <home key> \n <visitor key> \n <back address> \n <nonce> \n <expires>
    stemma-signin-v1 \n <visitor key> \n <home key> \n <account id on home> \n <name> \n <nonce> \n <expires>

The first is signed by the node being visited, the second by the home node. The account on the
visited node is keyed by (home key, account id); its sessions last a day and end when the home
node is unpaired or loses the right. See "Signing in with another node" in `docs/sync-model.md`.

## Merging

History is a DAG. `Repo::merge_base` finds the best common ancestor of two snapshots (the most recent maximal common ancestor).
`three_way` compares base/ours/theirs manifests path by path: identical on both sides or changed on one side only is settled
automatically; changed differently on both sides is a conflict that needs an explicit resolution (ours / theirs / both, where both keeps
ours and adds theirs under `name (from <line>).ext`). Unrelated histories (no base) conflict on any path present on both sides with
different content. `apply_merge` fast-forwards when one head is an ancestor of the other (no new snapshot) and otherwise commits a
two-parent snapshot (`ours` first). History (`Repo::log`) is ordered topologically, newest first, so a merge is always listed above
what it merged even when timestamps tie.

## Desktop-style edits

The browser's file desktop (new folder, rename, move, copy, delete, new or edited text) keeps its changes client-side as a list of
operations (`web/ts/editmodel.ts`, which also previews the result) and sends them together to `POST /projects/{p}/edit` with the
version they were based on. `repo::edit::apply` plays them in order over that version's manifest (moves and copies re-key entries and
share chunks, so no file data is read or copied; written text is chunked into the store first), validates every path with the same
rules as ingest, and the result is committed as one snapshot by the normal `Repo::commit`. A line that moved since the client looked is
`409`, never overwritten. Taking the last file out of a folder leaves the folder in `dirs`.

## Uploads

`POST /projects/{p}/uploads` opens a staging session (in memory, per user, expires after 12 h). Each file is `PUT` as a raw body
and chunked straight into the store through a bounded channel (no buffering); a zip is spooled to `tmp/` and unpacked entry by
entry. Staged files are unreferenced objects (gc's grace period protects them) until `commit`, which builds a manifest from the
staged files (replace) or overlays them on the line's head manifest (merge), re-validates every path, refuses a no-op, and
calls the normal `Repo::commit`. Path rules are shared with folder ingest (`ingest::path`).
`POST .../declare` also takes `dirs`, the folder's empty folders as a whole list that replaces any earlier one; a replace commit
uses it as the version's `dirs`, a merge keeps the line's own as well (`sync-model.md`, "Empty folders").

Large files use a resumable variant: `POST .../parts` declares `{path, size}` and returns a part id; `PATCH .../parts/{id}?offset=N`
appends the body at `N` (a mismatch answers `409 {offset}` so a retrying client learns where to resume; writes past the declared size are
rolled back); `POST .../finish` verifies the length and chunks the finished file into the store. Pieces live in `tmp/up-*.part`, owned by
reference-counted handles so they disappear with the session; leftovers from a crash are swept at startup.

A sync client on the node's own computer hands big files (4 MiB and up) over as copy-on-write clones instead of sending them:
`POST .../drop {path, size}` gives a slot the server names (`tmp/drop-*.clone`, only to a request from this computer straight to
this server), the client clones its file there, and `POST .../drop/{slot} {file_hash, size}` stores it (a clone again where the
store can, else chunks), refusing a symlink, a size mismatch or a different hash (`409`). Any failure and the client sends the
bytes instead. Downloads go the other way: `POST /projects/{p}/clone-out {ref, path}` lends a clone of the store's own copy at
`tmp/out-*.clone` (same "this computer only" rule), the client clones it beside the destination, checks it like a download and
says `DELETE /clone-out/{slot}`. See `decisions/2026-12-13-store-clone-file-objects.md`, "Linked folders on the node's own computer".

## Previews

Keyed by `(file content hash, kind)`: `thumb256`, `thumb1024`, `waveform`, `audio`. A request returns 200 (data), 202 (queued, poll), 424 (failed,
recorded, never retried automatically; `?retry=1` forces it) or 404 (unsupported here). Four worker threads, queue depth 256, output published atomically.
Waveform peaks are normalized so the loudest is 1.0. Browser-friendly audio (mp3/m4a/aac/ogg/opus) gets a waveform but no proxy.

## Offline listening

Only where the page is served by a node on another device (`instance().kind === 'remote'`): a node's own computer already holds the files, and a files-only client's synced folders may. There the person can press "keep offline" on a track, or on a project (every audio file of its current version, one at a time, with progress). Nothing is kept by itself, so `webcache.rs` keeps its "only what is named" rule.

- A third cache, `stemma-audio-v1`, written by the page (never by the service worker, which still never answers a Range request: that breaks iOS scrubbing). The page downloads with a plain GET and streams the body into the cache; a kept entry is named by project and content hash and carries the path, size and the time it was kept as headers (`x-stemma-path`, `x-stemma-size`, `x-stemma-at`).
- What is kept is what would play: the original for formats browsers play (mp3, m4a, aac, ogg, oga, opus), else the node's compressed `audio` preview. So a wav is never kept at full size.
- Playback: when the node can't be reached, the player sets `audio.src` to a blob URL made from the kept copy (blob URLs scrub on iOS Safari). While the node answers, it is asked as before.
- A kept copy is tied to its content hash. A newer version of the file is not fetched on its own: the old copy is shown as "an older version is kept", and its button offers "keep this version offline".
- When the node answers 403 or 404 for a kept file as it is played, the copy is deleted, the same rule the data cache follows. A 401 only means the session ran out: the copy stays.
- Signing out on purpose deletes kept tracks and files waiting from the share sheet. A session that runs out keeps both for the same person: the page remembers whose they are (`stemma:kept-for` in local storage) and deletes them when someone else signs in on the device.
- The device-cache screen lists them as "tracks kept offline", with sizes and per-project removal. The service worker's `activate` keeps `stemma-audio-v1` when it clears old caches.
- No size cap of its own: a refusal from the browser's storage quota stops the download with a message.

## Share into Stemma

The web app manifest declares a `share_target`: a POST of multipart files to `/share-in`. The service worker answers it (the server has no such route): the files go into IndexedDB (`stemma-share-in`) as blobs the browser keeps on disk, and the worker redirects to `#/share-in`. That page asks which project (or a new one) and hands the files to the ordinary upload dialog, so chunking, resuming and naming stay in `upload.ts`. Signed out, the address is remembered and the sign-in returns to it; the files wait in the browser meanwhile. Android Chrome supports the share target; whether iOS Safari lists a home-screen app in its share sheet is untested here (`docs/ideas.md`).

## The window

The tray's **Open Stemma** opens the web UI in a window of its own: `stemma window --stdin`, a
separate process with the system WebView (`wry`: WKWebView on macOS, WebView2 on Windows) on the
tray's `tao`. It is the same page as in the browser, not a second UI. **Open in browser** stays in
the menu. Code: `src/tray/native_window.rs`, `src/tray/native_panels.rs`.

- The tray sends the page's address on the window's standard input, never on its command line,
  because the local server's access token is in it and a command line is visible to anyone listing
  processes. Pressing **Open Stemma** again sends the address again: the window comes forward and
  keeps its place, and loads the address only if it changed (the local server restarted with a new
  token). When the tray quits, the input ends and the window closes, so **Quit Stemma** quits it too.
- The window stays on the page's own origin. A link elsewhere, or one that asks for a new window,
  opens in the person's browser; only web addresses are opened. Downloads go to the Downloads
  folder, numbered rather than overwriting.
- On macOS the window has the usual application, Edit and Window menus, because copy, paste and
  quit shortcuts come from the menu bar. wry's WKWebView leaves out `alert`, `confirm` and `prompt`
  (WebKit answers each as cancelled, silently), so the window adds them as native panels.
- Passkeys can't run in the window itself. In an unsigned WKWebView, `PublicKeyCredential` exists but every ceremony fails with
  `NotAllowedError`: Apple gives platform passkeys to an app's WebView only with the browser
  entitlement or an associated domain, and `localhost` cannot be one. An `ASWebAuthenticationSession`
  sheet does not help either: macOS hands it to the default browser (Firefox refused it at once), and
  an unbundled binary fails "Unable to validate calling app". So the window opens `/passkey.html`,
  on the window's own origin so the signed origin matches, in the person's default browser. That
  page runs the ceremony and goes to a one-time listener on `127.0.0.1` at a random path with the
  result. The window hands it to its page (`stemmaWindow.passkey`), which finishes the step with its
  own session as usual. The listener waits as long as the server keeps a ceremony (five minutes).
  Windows works the same way, but nobody has tried it there yet.
- `tests/it/window.rs` drives it headless: a debug build with `STEMMA_WINDOW_TEST` keeps the window
  unseen and out of the Dock, runs a probe script in the page, and prints the passkey page's address
  instead of opening it, so the test answers as the browser would. It needs a desktop session, so it
  is `#[ignore]`d and runs with `--slow`.

## Web UI look and preferences

1-bit: two inks per theme (light `#f3f3ef`/`#0d0d0d`, dark `#0c0c0b`/`#ecebe4`) and one highlight color. Tone comes from
16px Bayer dither tiles (`src/web/assets/dither/`, made by `tools/gen_dither.py`) used as CSS masks over the ink or highlight,
so one tile serves every theme. Structure is ASCII: windows titled `┤ like this ├`, `[ bracketed ]` buttons. VT323 (OFL,
bundled) for display type, the system monospace for everything else. Nothing is fetched from another origin.

The highlight and theme are per user, on this node only (`user_prefs`, never synced; see `repo/prefs.rs`). A highlight is a
preset or a custom `#rrggbb`. Each resolves to a fill, a text shade and an on-fill color per theme. Text shades are checked at
4.5:1, and computed for custom colors. A color nearly matching either background is refused. `GET/POST /api/me/prefs` read and
change them; the public `/theme.js`, loaded first in `<head>`, sets them on `<html>` before first paint (the CSP allows no
inline script or style, but CSSOM property writes are fine). Signed out, it applies the defaults.

## Tests

`cargo test` runs unit tests beside the code, `tests/it/cli.rs` (end-to-end CLI), and in-process HTTP tests of the whole server (`src/server/tests.rs`).
ffmpeg-dependent tests skip themselves when ffmpeg is absent. See `acceptance.md` for the mapping to the eight acceptance tests.

## Storage accounting and push (Part J)

* `repo::storage` measures the store read-only: it lists object sizes once, reads each distinct manifest once, and
  reports per project the bytes only it keeps alive (`unique`), the bytes it shares with another project (`shared`),
  and the bytes no project refers to (`unreferenced`, what `gc` would collect). A project's versions are those
  reachable from its lines, so a fork counts the history it started from. The server caches the report for two
  minutes and the "bytes in use" figure for one minute, adding what it has accepted since.
* The limit (`config.toml`: `storage_limit_bytes`) is enforced where new objects enter: web uploads (checked against
  the announced size before ingest), pushes (per object, and up front through `push/have`'s `room`), and fetches
  (estimated from the file lists before any chunk is downloaded).
* `peer::push` is the receiving checks (`check_object`, `accept_finish`) and the sending flow (`plan_push`,
  `push_with_plan`), written against small `Sink`/`Source` traits so tests run two nodes in memory and real HTTP uses
  `HttpSink`. Receiving a push records versions only in `accept_finish`, as `line@sender` mirrors.
* The Nodes page (`server/nodes.rs`) starts the same `stemma peer ...` commands as a child process (like "sync now") and
  the page polls a job id; only an admin at a browser may change links, grants or start a transfer.
* Schema v26 (people, nodes and projects): a pairing's `kind` and `cloning` switch, `project_member_claims`,
  `peer_removals`. New routes, all additive: `GET /api/peer/projects/{uid}/members` (a peer reads a project's admins),
  `POST /api/peer/same-account` (the home node checks a signed assertion), and for the page
  `POST /api/nodes/{peer}/{cloning,kind,same-account/*}`, `GET/POST /api/projects/{project}/nodes[/{peer}]`,
  `POST /api/projects/{project}/removals/{id}/dismiss` and `GET /api/arriving` (projects a fetch is bringing in).
* Schema v21: `peer_push_grants` (what a peer may push into this node) and `peer_activity` (when this node last fetched
  from, pushed to, or received a push from a peer, per project).
