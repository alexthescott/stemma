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

The sync page lists **pending ops** per project. Each row is a button that runs exactly one op.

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

1. **Shared-node accounts.** Resolved by per-user keys (see Keys). Remaining work is wiring, listed above.
2. **Watch mode.** `stemma watch` auto-syncs a folder today. Under this model it should
   auto-snapshot locally and leave push to the person. Not yet changed.
