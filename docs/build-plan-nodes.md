# Build plan: same-account nodes, project admins, removals that show

Status: built (stages 1 to 8; stage 9 and the live check are finishing). This file stays as the record.

For a fresh session to carry out in one go, stopping only where it says **STOP**. The design is
`docs/sync-model.md`, section "People, nodes and projects", and the owner's decisions there are settled. Read that
section, this whole file and `CLAUDE.md` before touching code.

Branch: `sync-model-people-nodes` (it already holds the design commit). Work on it; do not push or open a PR until the
last stage says so.

**Starting:** `git switch sync-model-people-nodes`, check the tree is clean, run `/regress` once for a baseline and note
anything already failing. Then start at stage 1 and go straight through, committing per stage, until STOP A.

## Ground rules for this build

- **Machine.** This session runs on the owner's Windows PC. Its live node is the `\Stemma\serve` task on
  `127.0.0.1:8080` with the store at `C:\stemma`. Never run a second server against `C:\stemma`, never use port 8080,
  and never `/redeploy` without being told. Test servers use scratch data in the session scratchpad on ports 18480 and up.
- **The Mac mini** (`node.sndbyte.link`, peer name `MacMini`) is the owner's home node. Only the owner redeploys it, at
  the **STOP** points below.
- **Before each commit:** run `/regress`, or `/regress --full` when `src/server/` or `src/web/` changed. Every behaviour
  change lands with a test that fails without it. Commits are small, one per stage at least, and end with the
  Co-Authored-By line.
- **Programmatic checks:** `tests/it/hygiene.rs` pins `format!` SQL, `unwrap`/`expect` in request handling and URL
  literals per file. If a stage adds one, update the table and say why in the commit. Respect `tests/it/layers.rs`.
- **Frontend:** edit `src/web/ts/*.ts`, run `npm run build`, and commit the generated `src/web/assets/*.js` too. Add
  every new JSON shape to `src/web/ts/model.d.ts`. Keep it lowercase and 1-bit like the rest.
- **Logging:** refusals and background work go through `log_info!` / `log_warn!` (`src/logging.rs`). Never log tokens,
  cookies or assertion texts.
- **Peers may run older builds.** Every new field in the peer protocol is additive. An old node that ignores it must
  still pull and push as today, with a test proving it.
- If something here turns out to be wrong against the code, fix the smallest thing that honours the decision, note it
  in the commit and add a line to "Deviations" at the end of this file. If a decision itself can't be honoured, STOP
  and ask.

## Choices this plan makes (the owner reads these first)

These are the details the design left open. The owner approved all six on 2026-11-23, choices 3 and 4 by name. Follow
them as written.

1. **A person's identity across nodes is `(home node key, account id on the home node)`.** For an account made on a
   node, that is `(that node's key, its id)`. For a vouched account, it is `(users.home_node, users.home_user)`, as
   today. Names are never used to match people.
2. **Access that comes from another node is marked with that node** (`project_members.via_peer`). A same-account pull
   only updates or removes rows marked with that peer. Grants made here are never touched by a pull.
3. **A pairing's cloning switch is stored as on/off/unset.** Unset means the default for its kind: on for same
   account, off for different account.
4. **On a different-account clone, the node admin who started the pull becomes a viewer** of the copy, unless the
   source lists them higher. That way they can see what they pulled and remove it. The source's project admins become
   owners here (decision 3). Nobody else's access is sent to a different-account node: member lists are private.
5. **"Removed on the other node" is a table of events**, shown until a project admin dismisses one. Old versions are
   never dropped (gc already keeps every indexed snapshot). A rewritten line's old head can be kept as a line here with
   one click, using the existing fork-line.
6. **Same-account pairing reuses the existing vouch flow** with a `purpose` field, so the person signs in through their
   home node as decision 1 requires.

## Stage 1: schema (migration v26)

One append-only migration at the end of `MIGRATIONS` in `src/db/mod.rs`, with a comment in the same style as v25:

```sql
ALTER TABLE peers ADD COLUMN kind TEXT NOT NULL DEFAULT 'other';      -- 'same' | 'other'
ALTER TABLE peers ADD COLUMN cloning INTEGER;                         -- NULL = default for kind, 0 off, 1 on
ALTER TABLE project_members ADD COLUMN via_peer TEXT;                 -- peer pubkey a grant came from; NULL = made here
CREATE TABLE project_member_claims (                                  -- access waiting for a person with no account here yet
    project_id INTEGER NOT NULL REFERENCES projects(id),
    home_node  TEXT NOT NULL,
    home_user  INTEGER NOT NULL,
    name       TEXT NOT NULL,
    access     TEXT NOT NULL,
    via_peer   TEXT NOT NULL,
    PRIMARY KEY (project_id, home_node, home_user)
);
CREATE TABLE peer_removals (                                          -- what a pull saw the other node remove
    id         INTEGER PRIMARY KEY,
    peer_key   TEXT NOT NULL,
    project_id INTEGER NOT NULL REFERENCES projects(id),
    kind       TEXT NOT NULL,                                         -- 'line_deleted' | 'history_rewritten' | 'unshared'
    line       TEXT,
    old_head   TEXT,
    new_head   TEXT,
    seen_at    INTEGER NOT NULL,
    dismissed_at INTEGER
);
CREATE UNIQUE INDEX peer_removals_once ON peer_removals(peer_key, project_id, kind, COALESCE(line, ''), COALESCE(old_head, ''));
```

Repo functions (`src/repo/peers.rs`, `src/repo/access.rs`, and a new `src/repo/removals.rs` added to `repo/mod.rs`):

- `Peer` gains `kind: PeerKind { Same, Other }` and `cloning: Option<bool>`. `set_peer_kind`,
  `set_peer_cloning`, and `cloning_allowed(peer) -> bool`, which applies the default.
- `identity_of(user_id) -> (home_node, home_user)` and `user_for_identity(home_node, home_user) -> Option<i64>`,
  using the node's own key for local accounts.
- `set_member_via(project, user_id, access, via_peer)`, `members_via(project, via_peer)`, and
  `remove_member_via(...)`, which refuses to remove the last owner or the creator (log it and keep the row).
- Claims: `add_claim`, and `apply_claims_for(user_id)`, called from `linked_user` in `src/repo/linked.rs` when an
  account is created or found, so access waiting for a person arrives the first time they sign in.
- Removals: `record_removal` (ignore duplicates through the unique index), `removals(project, include_dismissed)`,
  `dismiss_removal(id)`.

Tests in the matching `*_tests.rs` or `src/repo/tests.rs`: the migration applies to a v25 database (copy the pattern
used for earlier migrations), the cloning defaults by kind, claim to membership on first sign-in, and that
`via_peer` removals never touch local grants, the creator or the last owner.

Commit: "Schema v26: pairing kind, cloning switch, carried access, removal events".

## Stage 2: removals show up in a pull (no protocol change)

In `src/peer/pull.rs`, inside `pull_project` before `record_mirror_lines`, compare what is here with the peer's `refs`:

- A mirror line for this peer (`mirror_status` / `remote_name`) whose `remote_name` is missing from `refs`, or has no
  head there: record `line_deleted` with its current head. The mirror line stays exactly as it is.
- A line whose new head does not descend from the mirror's current head: record `history_rewritten` with old and new
  heads, then move the mirror as today. Use the ancestry check the merge code already uses (`merged_into` in
  `src/repo/lines.rs`). Don't write a second one.

In the pull-everything path (where the peer's `hello` listing is walked: `src/server/nodes.rs` jobs, `peer pull`,
`peer sync`, `src/server/peer/sync_now.rs`), a project here that has mirror lines from this peer but is no longer in
its listing gets `unshared`. Nothing is removed.

Add a `removals` field to `ProjectPull` and print it in `peer pull` / `peer status` / `peer sync`: "deleted on MacMini:
line demo (kept here at 3f2a…)", "MacMini rewrote main: 4 versions it no longer has are kept here".

Tests in `src/peer/pull.rs` with the existing `Fake` source:
- a deleted line keeps its mirror and is reported once, even after a second pull;
- a purge on the source (use `purge` from `src/repo/purge.rs` on the fake's repo) leaves every old snapshot readable
  here, records `history_rewritten`, and `gc` (dry run) does not list the old objects;
- an unshared project keeps everything and is reported.

Commit: "Pulls report what the other node removed and keep it here".

## Stage 3: node admin acts only on the node, except harm-reducing ones

Today `machine_routes` in `src/server/routes.rs` already needs an admin at this computer with a passkey
(`session::require_machine_admin`). Close the gaps and add the exceptions:

1. Audit every `require_admin` / `require_admin_browser` call outside `machine_routes` (`src/server/nodes.rs`,
   `storage.rs`, `node_info.rs`, `webauthn.rs`, `accounts.rs`). Each one either moves under `require_machine_admin`
   or gets a one-line comment saying why it is harmless from elsewhere (reads, the update check). Put the table of
   what you decided in the commit message.
2. Harm-reducing changes stay allowed from another device for an admin with a fresh session, without the locality or
   passkey check: turning sign-in off for a peer, turning cloning off for a pairing, setting a pairing back to
   `other`, unpairing, and revoking any token. Do it with one helper, e.g. `fn harm_reducing(req) -> bool` beside
   `require_machine_admin`, which looks at the route and the body flag ("allowed": false). Turning anything **on**
   still needs the full check. Log each remote harm-reducing change with `log_info!`.
3. New `POST /api/nodes/{peer}/cloning {allowed: bool|null}` and the matching CLI `stemma peer cloning <peer>
   on|off|default`.
4. New "remove this copy" for a node admin, which works even when they have no access to the project (decision 3):
   `POST /api/storage/copies/{uid}/remove`, a machine route, so only at the node with a passkey. It uses the existing
   permanent project delete under the existing warning rules (`docs/sync-model.md` "Warnings before destroying a local
   copy"). It only accepts projects that came from a peer, meaning they have mirror lines. A project made here is the
   project admins' to delete. The CLI already covers this through `project delete` with the data dir; add
   `--copy-of-peer` there only if it needs a separate guard.

Tests in `src/server/security_tests.rs` / `access_tests.rs`: a remote admin gets 403 for each change that turns
something on and 200 for each harm-reducing one; a remove-copy from a remote browser is refused; a local one without a
passkey gets the `needs: passkey` answer.

Run the `exposure-check` skill after this stage and fix anything it finds.

Commit: "Node admin changes only at the node, except ones that reduce harm".

## Stage 4: project admins decide which nodes may clone and push

Today `peer allow` / `peer allow-push` and `POST /api/nodes/{peer}/grants` are node-admin acts. Add the project-level
way and keep the CLI, since the command line already needs the data dir:

- `GET /api/projects/{project}/nodes` (viewer): every paired node with its kind, whether it may read and push this
  project, the cloning switch's effect, mirror lines from it (`mirror_status`: ahead, behind, same), last activity
  (`peer_activity`), and open removals.
- `POST /api/projects/{project}/nodes/{peer}` (owner access) `{read?: bool, push?: bool}`. Turning `read` on is refused
  with a plain message when the pairing's cloning is off. Turning things off is always allowed.
- `nodes::set_grants` stays for the node admin (machine route) but also refuses `read` on when cloning is off.
- Turning cloning off for a pairing does not revoke grants already given. It only stops new ones, and `hello` stops
  listing those projects to that peer. Test both.

Tests in `src/server/peer_tests.rs`: an editor can't change grants; an owner can; cloning off blocks read and hides the
project from `hello`; a different-account pairing starts with cloning off.

Commit: "Project admins choose which nodes may clone and push".

## Stage 5: access travels with a clone (peer protocol, additive)

Source side (`src/server/peer/mod.rs`): new `GET /api/peer/projects/{uid}/members`, under `require_peer` and only for
a project that peer may read, the same as `refs`. It answers `{"members": [{"home", "user", "name", "access"}]}` using
`identity_of`. For a `same` pairing it lists every member. For `other` it lists owners only.

Pulling side (`src/peer/pull.rs`: the `Source` trait, its `HttpSource` at about line 467 and the test `Fake`): add
`fn members(&self, uid) -> Result<Option<Vec<RemoteMember>>, String>`, defaulting to `Ok(None)` for old nodes, like
`file_meta`. Then:

- **First clone** (`create_mirrored_project`): stop calling `grant_admins_owner` when the source answered `members`. For
  each listed owner (and for `same`, every member), map the identity to an account here (`user_for_identity`). If
  there is one, `set_member_via`. If not, `add_claim`. Then make the admin who started the pull a viewer if they got
  nothing higher (choice 4). An old source that answers `None` keeps today's behaviour (`grant_admins_owner`), with a
  test.
- **Every later pull from a `same` pairing:** bring the `via_peer` rows and claims in step with the list: add, change
  level, remove what the source no longer lists. Never touch rows with `via_peer` NULL. Different-account pairings only
  apply owners at the first clone and never again (decision 3: after cloning each node's list is its own).
- The person's identity must come out the same on both sides. Add a test with three in-process nodes: A (home), B (same
  account) and C (different account), where a person from A is vouched on B and C.

Pushing (`src/peer/push.rs`) does not carry access. Leave it alone.

Commit: "A clone takes its project admins from the source; same-account nodes keep access in step".

## Stage 6: same-account pairing through the home node

Signed messages (`src/identity/signin.rs`): add `purpose` to `Request` and `Assertion` with
`#[serde(default, skip_serializing_if = "Option::is_none")]`, values `None` (sign in, as today) or
`"same-account"`. Check how the signature covers the message before changing it: a message without `purpose` must
encode to exactly the same bytes as today, so sign-ins with old nodes keep working (test it with a fixed message).

Flow (`src/server/vouch.rs`, `src/web/ts/vouch.ts`, sync settings in `src/web/ts/nodes.ts`):

1. On B, a node admin at the node with a passkey presses "this is my node too" on the pairing with A. It is a machine
   route, `POST /api/nodes/{peer}/same-account/start`, and it makes a `Request` with purpose `same-account` and sends
   the browser to A, as sign-in elsewhere does now. A must be reachable from this browser (public address or tailnet).
   If it isn't, say so and stop: no same-account without the home node.
2. A shows a confirmation that names B and says what it means ("your projects and your access to them will be copied
   to B when it pulls; you stay admin only on A"). A signs the assertion only for an account that is **node admin on
   A** and only for a paired B. Otherwise it gives a plain refusal.
3. Back on B, `POST /api/signin/from` (or a sibling route) checks the assertion and its purpose and spends the nonce.
   Then B calls A over the peer API: new `POST /api/peer/same-account` (signed, `require_peer`) carrying the
   assertion. A verifies it is its own fresh signature for B, then sets `peers.kind = 'same'` for B. B sets
   `kind = 'same'` for A only after A says yes. B also links the person's account (`linked_user`) and runs
   `apply_claims_for`.
4. Either side can set it back to `other` (harm-reducing, so allowed from anywhere), and tells the other side through
   the same peer route with `{"kind": "other"}`. Going back to other removes nothing; `via_peer` rows stop being kept
   in step.

Never make the person an admin on B (`Repo::set_role` already refuses for vouched accounts; keep the test).

Tests: `src/server/vouch_tests.rs` for the purpose round trip, an old-format message, a refusal for a non-admin, and a
nonce used twice; `src/server/peer_tests.rs` for both sides ending up `same`, and A refusing a forged or stale
assertion.

Commit: "Pair your own nodes as the same account through your home node".

## STOP A: redeploy the Mac mini

Stages 1–6 are done and committed, and `/regress --full` passes. Before any live test the Mac mini has to serve the new
peer routes and the vouch purpose. Stop and tell the owner, in this order:

1. The branch to deploy and its last commit.
2. **The migration to v26 is one-way.** After it runs, an older `stemma` refuses that database (`DbError::TooNew`), so
   going back means restoring a copy. Back up first on the Mac mini:
   `stemma backup --data-dir /Volumes/Stemma/stemma <second drive>`, then `stemma verify` on the copy.
3. Then `/redeploy` on the Mac mini, from this branch, and `/check-logs` afterwards.
4. The Windows node (`C:\stemma`) needs the same build to try it live. Ask whether to run `/redeploy` here. Its store
   holds no projects yet, so the migration costs nothing to undo, but it is still the owner's call.

Wait for the owner to say both are done.

## Stage 7: live check against the Mac mini (read-mostly)

With the owner watching, from this PC's browser on `http://localhost:8080`:

1. Sync settings: pair as the same account with MacMini (stage 6 flow). Confirm both sides now say `same`.
2. Pull MP3_Library and SCOTTY_MUSIC (about 7.4 GB; there is room). Confirm alex sees both here with the same access as
   on the Mac mini, and that no one became admin of this node.
3. Make one small version here on SCOTTY_MUSIC, push it, and confirm it arrives on the Mac mini as `main@<this node>`.
   Merging it there is the owner's to do.

Only steps 1–3, nothing destructive, and no removal tests against the live nodes: those are covered by tests. Write
what happened under "Live check" at the end of this file. If a step fails, fix it on the branch with a test. If the fix
touches the Mac mini's side, **STOP** again for a redeploy.

## Stage 8: the project page shows where the project is held

`src/web/ts/project.ts` (and a small new module if it grows past about 100 lines): a "held on" row under the project
header, from `GET /api/projects/{project}/nodes`. Show each node with a copy as a chip: name, `same` / `other`, "in
step", "3 behind" or "2 ahead", and a removals badge. Each chip has the one button that moves it: pull (existing
`POST /api/projects/{project}/peer-sync`) or push (existing push job). Project admins also see the read and push toggles
from stage 4 and can dismiss a removal or "keep as a line" (existing `fork-line` from `old_head`). Large touch targets,
and it works on iOS Safari. Add `check()`s to `tools/ui/` for the row, a removal badge and the toggles being hidden from
an editor.

Commit: "Project page: where it is held, and what the other nodes removed".

## Stage 9: docs, screenshots, PR

- `docs/sync-model.md`: change the section's status to built, and add what this plan's choices settled (the identity
  pair, `via_peer`, claims, removal events). `docs/threat-model.md`: node admin only at the node, the harm-reducing
  exceptions, and that access travels only from a same-account pairing or as owners at the first clone.
  `docs/architecture.md`: the new peer routes. Add "Status: built" at the top of this file and keep it as the record.
- Run `/screenshots` (throwaway nodes, dark only) and add a shot of the project page with its "held on" row.
- `/regress --full` once more.
- **Stop before pushing.** Tell the owner the branch is ready, list the commits, and ask whether to push and open the
  PR. After the merge, the owner redeploys the Mac mini from `main` (the same build as STOP A, so no migration).

## Stage 10 (proposed, owner-approved to plan; build after stages 7 to 9): a vouched account can be admin of its own node

The gap: someone starts as a contributor on another person's node (the Mac mini), then stands up their own (Scotty).
Their account and projects already follow them (same-account pairing), but on their own node they stay a guest: the
server refuses to make a vouched account a node admin ("make a separate account on this node for that"), so Scotty
needs a second, local `admin`. The goal is that `alex` signed in on Scotty is that node's admin, and on the Mac mini
is that node's admin where `alex` is local.

Design (to confirm before building; it contradicts the current rule and changes `docs/sync-model.md` and
`docs/threat-model.md`):

- A vouched account may be made node admin only when the node it comes from is paired as `same`. `other` never allows it.
- The local admin grants it, per account, at the computer (`require_machine_admin`, like everything that turns something on).
- Revoking works from any device (harm-reducing). Unpairing, or switching the pairing to `other`, drops the role at once.
  Nothing is deleted.
- The dangerous node-admin actions still need the at-computer passkey here, so a vouch alone cannot do them remotely.
- Cost, stated plainly: this node then trusts the other node's vouching for admin, not only for project access. A
  taken-over `alex` on the Mac mini could sign in as admin on Scotty. The explicit per-account grant is the choice.
- Touches only the node where the account is a guest; the Mac mini should not need a redeploy (confirm when building).

Not in this stage: making Scotty `alex`'s home node (the vouching direction reversing). That is a larger identity
change; record it in `docs/ideas.md`.

## Deviations

- Stage 5, "the admin who started the pull becomes a viewer": the pull runs as a CLI process that cannot know who
  pressed the button, so every node admin on the receiving node becomes a viewer of the clone (unless the source lists
  them higher). Commit "A clone takes its project admins from the source; …".
- Stage 5, consequence worth knowing: a clone whose source lists no owner that has an account here (a different-account
  clone of a project whose admins have never signed in here) has no owner until one signs in through their home node;
  until then its project admins' only way in is a node admin removing the copy.
- Stage 6, "A must be reachable from this browser: if it isn't, say so and stop": the page's CSP (`default-src 'self'`)
  forbids probing another origin, so the server cannot check this. A node with no address on record is refused up front;
  otherwise the page says the browser has to be able to open the address, and the browser's own error shows if it can't.
- Stage 6, B also turns on "sign in with this node" for A as part of finishing (the admin just agreed to it), so the
  person can actually sign in on B through A.
- Stage 4, the node admin's cloning switch also makes the read endpoints answer not-found (not just `hello`), so a
  paired node cannot fetch a granted project by address while cloning is off.
- Stage 3, the "kind" route (`POST /api/nodes/{peer}/kind`) only accepts `other`; `same` goes through the home-node flow.
- `cargo clippy --all-targets -- -D warnings` fails on this Windows machine on an unused `dir` in `client/localcopy.rs`
  tests (it is only used under `cfg(unix)`); it predates this branch and is left alone. The UI check also fails one
  check here, "a file the synced folder holds plays from the folder, not the node" (localcopy again, not touched).
- Stage 8, the chips say "behind", "ahead", "diverged" or "in step" with no counts: the nodes route sends each line's
  state, not how many versions apart. Added `POST /api/projects/{project}/removals/{id}/dismiss` (owner only), which
  the plan assumed existed.
- `tools/regress.sh --full` on this Windows machine: `exposure`, `perf budget` and `screenshots` could not run (they
  call `python3`, which is only `py` here), and `clippy --all-targets` stops at the `dir` warning above.

## Live check

Steps 1 and 2 were done by the owner in Firefox against the live Mac mini (`node.sndbyte.link`), with this node
running the new build:

- Step 1, pairing as the same account through the home node: worked. The paired node shows as `same`.
- Step 2, pulling both projects (MP3_Library, SCOTTY_MUSIC; about 7.1 GB in 490 s): worked. The vouched `alex` is owner
  of both here, the node's own `admin` is a viewer, and only `admin` is a node admin. While it ran the projects page
  showed the two projects arriving with progress (added after the owner asked for it).
- Step 3, a small version pushed to the Mac mini: **not done.** Local `main` is empty, the signed-in account was the
  viewer `admin`, and the Mac mini's project admin had not allowed this node to push. Not verified.

Found while checking: a vouched account cannot be node admin here, which makes the node's controls and the account that
owns the projects two different people. Stage 10 records the fix. Waveforms were off on this node by its own setting
(`previews_off`), not a bug.
