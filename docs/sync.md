# Syncing between nodes

Two Stemma nodes can copy each other's history. This is **pull-based and add-only**: a node
fetches what a peer has and records it as copies; it never moves, merges or overwrites its own
work. When both sides have changed the same line, that is shown as two heads and the person
decides (merge, or keep both).

## Model

* A **node** is a data directory with an ed25519 key (`node.key`, mode 0600). `stemma node show`
  prints its fingerprint.
* A **project** has a `uid` (random, fixed at creation). Nodes match projects by `uid`, so
  either side may rename its copy.
* A **peer** is a node you have paired with. Pairing is one-directional in what it enables: the
  node that ran `peer add` can pull from the other. Pair the other way round to pull both ways.
* **Grants**: a peer sees nothing until you run `peer allow <peer> <project>`.
* A copied line is stored in the same project as `<line>@<peer>` (a *mirror*, flagged in the
  database so a line you made yourself with an `@` in its name is never mistaken for one).
  Mirrors are read-only to local work, are moved only by a pull of the same peer, and are never
  passed on to a third node.

## Pairing

1. On the host: `stemma peer invite` prints a one-time code (15 minutes, single use; only a hash
   is stored).
2. On the joiner: `stemma peer add <url> --code <code> --as <name the host will use for me>`.
   The request is signed with the joiner's key (proof it holds it). The host stores the joiner's
   key, and answers with its own key plus a keyed hash made from the code over both keys. The
   joiner stores the host only if that proof matches, so someone in the middle who doesn't know
   the code cannot substitute a key.
3. Both sides print the other's fingerprint. Compare it with `stemma node show` on the other
   machine for certainty.

Transport: use https or a private network (Tailscale). Plain http to a public address is refused
unless you pass `--insecure`; the pairing code is a secret, and request signatures prevent
tampering but not eavesdropping. Nothing is encrypted by Stemma itself.

## Requests

Every peer request carries four headers: the sender's public key, a timestamp, a random nonce
and a signature over `method, path+query, timestamp, nonce, hash(body)`. The receiver checks the
signature, that the time is within 5 minutes of its clock, that the key is a paired peer, and
that this nonce was never used by that peer (recorded for as long as its timestamp would still
be accepted). Failures are rate-limited per address and the replies reveal no more than needed.

| Endpoint | Purpose |
|---|---|
| `POST /api/peer/pair` | pairing (signed by the joiner; needs a valid code) |
| `GET /api/peer/hello` | who we are, which projects the caller may read |
| `GET /api/peer/projects/{uid}/refs` | this node's own lines and their heads |
| `POST /api/peer/projects/{uid}/since` | snapshot ids the caller lacks, given heads it has |
| `POST /api/peer/projects/{uid}/signatures` | signatures for some snapshots |
| `GET /api/peer/projects/{uid}/objects/{hash}?in={snapshot}` | one object (Range supported) |
| `GET /api/peer/projects/{uid}/filemeta` | the project's file labels and notes, deletions included (never favorites) |

An object is served only if it is that snapshot, its manifest, or a chunk of its manifest, for a
snapshot in a project the caller was granted. A project that isn't shared looks like one that
doesn't exist.

## A pull

1. Ask for the peer's lines and for the snapshot ids the local copy lacks.
2. Fetch each snapshot object, following parents we don't know, then each manifest, then every
   chunk we don't already hold (four at a time, three attempts each). **Every object is hashed
   before it is stored.** One whose bytes don't match its id is never stored or retried.
3. Verify every signature the peer sent. One that doesn't verify stops the pull.
4. Only now does the database learn anything: snapshots and signatures are recorded, then the
   mirror lines are created or moved.

So a pull that fails or is interrupted changes no rows and leaves at worst verified objects that
`stemma gc` can remove; running it again skips what is already stored. Chunks identical to ones
you already hold (the same file in another project, or added independently on both sides) cost
nothing to fetch.

### Labels and notes

The last step of a pull merges the peer's file labels and notes into the local project. This is
the one place a pull changes local state, because nothing can be lost: for a label the later
change wins (ordered by time, with the node key breaking ties), and notes are only ever added or
deleted, never edited. A deleted note and a cleared label are kept as markers, so a deletion
travels and an older copy can't bring it back. A local change is always stamped later than
anything this node has already seen for that file. Favorites belong to this node's users and are
never sent. If the peer can't send labels and notes (an older node, or an error), the history
is still pulled and the report says so.

## After a pull

`stemma peer status` (offline) and the web UI compare each mirror with your line of the same
name:

| State | Meaning | Next step |
|---|---|---|
| in sync | same version | nothing |
| fast-forward | peer is ahead; you have nothing it lacks | move forward (`peer sync --ff`, or the banner) |
| ahead | you are ahead | the peer gets it by pulling from you |
| diverged | both have new versions | merge in the web UI, or keep both |
| new | no local line of that name | make a line from it |

Merging reuses the normal merge: files only one side changed are taken automatically; files both
changed differently need your choice. The same file added independently on both sides is not a
conflict.

## Trust

* **Signatures are evidence, not permission.** Each version a node creates is signed with its key
  (detached; see `encoding.md`). Pulled versions keep their maker's signature, even through other
  nodes. They are labelled: by this node, by a paired peer, by a key you have not paired with, or
  unsigned. Nothing is refused or allowed because of the label, and an unsigned or unknown-signer
  version is accepted but flagged (`peer pull` summary, `stemma log`, the web history).
* Versions made before signing existed are unsigned. They are not backfilled, because signing
  them would vouch for things this node cannot show it made.
* Revoking: `peer deny` stops further reads at once; `peer remove` unpairs. Copies already pulled
  stay, and their signatures then read as "a key you have not paired with".
* A peer can read every object of a project you granted, including old versions. Treat a grant
  like sharing the whole folder history.

## Failure modes

| Situation | What happens |
|---|---|
| Peer unreachable / drops mid-pull | error; nothing recorded; rerun resumes |
| Peer sends a damaged object | pull stops with "wrong contents"; nothing stored from it |
| Peer is missing an object it advertised | pull fails; rerun after it is repaired |
| Forged or damaged signature | pull stops before anything is recorded |
| Clocks differ by more than 5 minutes | requests are refused with a message about clocks |
| Project name already used locally by another project | the copy is named `name@peer` |
| A line you own has the name of an incoming mirror | the pull stops; rename yours |
| Peer deletes a line | the mirror stays here (not yet pruned) |
| `stemma gc` | counts every snapshot, mirrors included, as reachable |
| You `purge` paths from a project's history | its versions get new ids. Forks, mirrored lines and other nodes keep their old copies (and the files); nothing is pushed or pulled to erase them. How a peer's next pull treats the rewritten ids has not been tested |

## Not done

Pushing, relaying through a third node as a first-class feature, per-user signing, pruning of
deleted remote lines, NAT traversal (use Tailscale), and streaming very large manifests.
