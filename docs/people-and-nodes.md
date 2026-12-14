# People, nodes and consumers

How the parties relate when there are many of each, how accounts are managed, and how a person moves from
using someone else's node to running their own, and back. This page collects what is in `docs/sync-model.md`,
`docs/threat-model.md`, `docs/architecture.md` and `docs/hosting.md`; it decides nothing new.

Labels: **built** is in the code. **inferred** follows from built parts but is not a written flow.
**gap** is not built.

## The parties

| Party | What it is | Holds a store? |
|---|---|---|
| **Node** | `stemma serve` with a data dir: node key, accounts, projects | yes |
| **Client** (consumer) | `stemma install --role client`: syncs folders with one or more nodes, serves a local page (`kind: client`) | no, only a cache |
| **Browser guest** (consumer) | a phone or another computer opening a node's page (`kind: remote`) | no |

A node is also a consumer of other nodes when it pulls from them.

## Node to node (N nodes)

Pairing is pairwise, made once with a one-time code, and never transitive: A-B and B-C give A nothing with C.
Each pairing has:

| Property | Values | Default |
|---|---|---|
| kind | `same` (one person runs both) or `other` | chosen by the admin on each side |
| cloning | on, off, unset | unset = on for `same`, off for `other` |
| sign in with this node | the peer may vouch for its people here | off |
| pull / push | per project, allowed by a project admin | none |

Shapes this produces:

- A personal cluster pairs every node as `same`. Access travels with projects; one "sync" pulls, fast-forwards
  lines that are behind, and pushes, for every project held.
- Hub and spokes is a host paired `other` with each friend's node. Projects are chosen one at a time; no
  access travels.
- A backup node has a pull-only pairing. Pulls only add, so it keeps everything if the source fails.
- A friend mesh is a set of independent pairings. A cloned project keeps one id on every copy; the project page's "held
  on" row lists each node, its kind, how far ahead or behind it is, and removals it reported.
- Sign-in federation goes one hop only. A vouches for its own accounts, never for someone another node
  signed in.
- Diverged histories are two heads, and a person decides between them. Nothing merges automatically.

A pull never deletes. A line deleted, a project unshared or history rewritten on the other node is recorded as an event
on the project page; the local copy stays.

## Consumer to node

A consumer may hold several sign-ins, one per node key; a node reachable at several addresses counts as one.

| Consumer | How they sign in | Standing |
|---|---|---|
| Direct member | invite link sets a password; passkey and API tokens optional | member of that node |
| Vouched visitor | signs in on B through home node A; no password is copied | member, no projects until B's admin shares some; a day at most |
| Same-account admin | a vouched account on a `same` pairing, made admin by B's local admin | admin, but changes the machine only from a browser on B's own computer, confirmed by signing in through A there |
| Browser guest | the `remote` page | uses projects; no folder screens, no machine changes |

A person's identity on a node is the pair (home node key, account id on it), never a name. The same human is a
separate identity on each node unless a `same` pairing joins them.

## Account management

**Two kinds of admin**

| | Node admin | Project admin (`owner`) |
|---|---|---|
| Scope | the machine and its drive | one project |
| Does | accounts, pairing, storage, `gc`, backups, permanent deletes | shares the project, sets members, allows cloning and push |
| Travels? | never | copied once, at cloning; after that each node's list is its own |
| From another device | refused, except harm-reducing acts (unpair, sign-in off, cloning off, mark `other`, revoke a token) | normal |
| Turning something on | fresh `localhost` passkey at the node's computer, ten minutes | not needed |

**Lifecycle of an account on a node**

1. Created by invite only (`stemma user add`, or the page): a single-use link, seven days. No open registration.
2. A person with no account yet can be given access through `project_member_claims`; it applies at their first
   vouched sign-in.
3. Password is the baseline; a passkey is additive. An admin with a passkey for the address they sign in at must use
   it; a passkey for another address (the `localhost` one, from a phone) doesn't count. If lost, `stemma user reset`
   on the node's computer (a new password, and the account's passkeys, tokens and sessions removed). `user passwd`
   alone keeps the passkeys.
4. Sessions: admin twelve hours, member thirty days, vouched one day.
5. Removal refuses the last admin and the only owner of any project. It ends sessions, tokens, passkeys and
   memberships, and signs the person out on nodes that vouched for them.
6. A password change on the home node signs the person out on every node that vouched for them.
7. Unpairing a node signs out everyone it vouched for and demotes any admin it vouched for. Their accounts and
   access stay in case the pairing returns. The other node is told (`POST /api/peer/unpaired`, signed) and removes
   its side the same way; one that is off keeps a pairing whose every request is refused, until its admin unpairs.

## From consumer to hoster and back

### 0. Browser guest (built)

An invite link and a password or passkey. Nothing installed.

### 1. Client with the local page (built)

`stemma install --role client` serves the page for this computer's folders. The person signs in to one or more nodes,
links folders, and pushes or brings in changes. Work lives in the folder until pushed. Nothing a person made is
replaced without a copy in `.stemma-trash/`.

### 2. Graduation to a node (inferred)

1. `stemma init --data-dir <path>` creates a store and a local admin. This is a **new identity**, separate from the
   member account on the host's node.
2. `stemma install --role host --reach local|tailnet|public` chooses how it is reached.
3. The two node admins pair the nodes. The kind decides what follows:

   | Kind | Result |
   |---|---|
   | `other` | The graduate clones projects one at a time, where the host's project admins allow it (cloning is off by default). Project admins come along at cloning; nothing else travels. The old account stays a member of the host. |
   | `same` | Needs the host's admin to accept that both nodes are one person's own, and sign-in through the host. Not appropriate where the host's admin is a different person from the graduate. |

4. Optionally each side turns on "sign in with this node", so the old account still works on the host and the
   graduate's own people can sign in to the new node.
5. Folders move by `unlink` then `link` against the new node; files are untouched.

Gaps:

- Making your own node the home of your account is built (`docs/sync-model.md`, "Moving an account's home"): the member account on the host is converted in place and then answers to the new node.
- Gap: there is no guided "promote this client to a node".
- A member who is not a project admin cannot take a project with them; the host's project admin must allow the clone.

### 3. Demotion: retiring a node (partly built)

Possible now:

- Push or back up first (`peer push`, `stemma backup`) so a surviving node holds the history.
- Unpair (either side; the other is told when it is reachable), so vouched sessions end and vouched admins are
  demoted now instead of within a day.
- `stemma service uninstall serve` (and `watch`, `tray`). The data dir is never removed by any command.
- `stemma install --role client` to keep syncing folders against a node that still exists.

What others see:

- Peers keep every copy they pulled. A peer that never unpaired sees the node as unreachable.
- Folders linked to the dead node report "node not reachable" and keep their files.
- People it vouched for lose their sessions within a day, or at once if unpaired.

Gaps:

- Gap: there is no single "retire this node" command (unpair everyone, tell clients where the data went, hand over project admin).
- Gap: nothing tells linked clients to follow a project to another node; they need to sign in again and link again.
- Open decision (threat model): a node restored on a new computer without `node.key` is a new node to its peers.
  A store that already has history refuses to start without its key files rather than make new ones
  (`repo::refuse_lost_identity`); `stemma backup` keeps them.

## Scenarios to check

| Scenario | Expected |
|---|---|
| Friend joins by invite, links a folder, later starts a node paired `other` | Clone needs the host's project admin to allow it; the old account stays a member |
| One person runs three nodes | `same` pairings; admin on the spares via a vouched account confirmed at the computer |
| Host removes a friend's account while the friend's node is paired | Vouched sessions end elsewhere; the friend's node keeps its own clones |
| Graduated friend deletes their node | Hosts keep what they pulled; folder links break until pointed at a surviving node |
| N friends each host a node, all paired `other` with one hub | No gossip between friends; a project reaches another friend only through its own pairing and allow |
