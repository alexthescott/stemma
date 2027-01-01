# Syncing between nodes

Two Stemma nodes can copy each other's history. This is **explicit and add-only**: a node
fetches what a peer has, or pushes lines of its own to a peer that allowed it, and the receiving
side records them as copies; it never moves, merges or overwrites its own work. When both sides
have changed the same line, that is shown as two heads and the person decides (merge, or keep
both). Nothing syncs in the background: every fetch and push is a command or a button press that
moves whole versions (snapshots).

## Model

* A **node** is a data directory with an Ed25519 key (`node.key`) and an ML-DSA-87 key
  (`node.pq.key`), both mode 0600 (`crypto.md`). `stemma node show`
  prints its fingerprint.
* A **project** has a `uid` (random, fixed at creation). Nodes match projects by `uid`, so
  either side may rename its copy.
* A **peer** is a node you have paired with. Pairing is one-directional in what it enables: the
  node that ran `peer add` can pull from the other. Pair the other way round to pull both ways
  (see "Pairing the other way round").
* A peer sees nothing until you run `peer allow <peer> <project>` (it may fetch the
  project). It may push into a project only after `peer allow-push <peer> <project>`. The two are
  independent, so a project can go one way, the other, both, or neither, per peer.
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
   Without `--as` the joiner offers its computer's name, and asks again as `<name>-2`, `-3` and so on
   while the host already knows another node called that (a refused name never spends the code). A name
   the person chose is not changed: a clash is refused, on either side, before the code is spent. The
   host's own name is numbered the same way on the joiner when it is taken there.
3. Both sides print the other's fingerprint. Compare it with `stemma node show` on the other
   machine for certainty.

### Pairing the other way round

A node has at most one peer record for each other node, whichever side ran `peer add`. When a
pairing arrives from a node that is already paired, by its Ed25519 key or by its id once its keys
are bound, the existing record is kept, with its name, grants and cloning switch, and its address
is updated when the pairing brings one. The code is still spent, and `--as` and `--name` are
ignored: `peer add` prints the name the node already has here. So after B pairs with A, A pairs
with B to pull from it, and B's grants go to the name B already uses for A.

Transport: use https or a private network (Tailscale). Plain http to a public address is always
refused, with no override: the pairing code never crosses the wire, and request signatures prevent
tampering, but nothing stops someone on the path reading the files themselves. Nothing is
encrypted by Stemma itself.

## Requests

Every peer request has five headers: the sender's public key, a timestamp, a random nonce,
a body hash, and a signature over `method, path+query, timestamp, nonce, body hash, the receiver's public key`. The signature is checked before the body is read, and the body against the signed hash afterwards. Naming the receiver means a request signed for one node is worthless at another (pairing, where the keys are not known yet, names `pairing` instead). Both nodes must run a version with this format. The receiver checks the
signature, that the time is within 5 minutes of its clock, that the key is a paired peer, and
that this nonce was never used by that peer (recorded for as long as its timestamp would still
be accepted). Failures are rate-limited per address and the replies reveal no more than needed. A
request that passes never meets that limit, so bad requests from a shared address (everyone behind
`tailscale serve`, one home network) can't lock out the paired node there. Pairing does meet it first,
because a one-time code can be guessed.

| Endpoint | Purpose |
|---|---|
| `POST /api/peer/pair` | pairing (signed by the joiner; needs a valid code) |
| `GET /api/peer/hello` | who we are, which projects the caller may read |
| `GET /api/peer/projects/{uid}/refs` | this node's own lines and their heads |
| `POST /api/peer/projects/{uid}/since` | snapshot ids the caller lacks, given heads it has |
| `POST /api/peer/projects/{uid}/signatures` | signatures for some snapshots |
| `GET /api/peer/projects/{uid}/objects/{hash}?in={snapshot}` | one object (Range supported) |
| `GET /api/peer/projects/{uid}/filemeta` | the project's file labels and notes, deletions included (never favorites) |
| `GET /api/peer/projects/{uid}/picture` | the project's picture: version, plate roll and cover, read at once (see "Project pictures") |
| `POST /api/peer/projects/{uid}/push/have` | push: which of these versions and chunks the receiver lacks, and how many bytes it can still take |
| `PUT /api/peer/projects/{uid}/push/objects/{hash}?kind=` | push: store one version, file list or chunk (hash-checked) |
| `POST /api/peer/projects/{uid}/push/finish` | push: record the versions and mirror lines, after everything is stored |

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

So a pull that fails or is interrupted doesn't change any rows and leaves at worst verified objects that
`stemma gc` can remove; running it again skips what is already stored. Chunks identical to ones
you already hold (the same file in another project, or added independently on both sides) cost
nothing to fetch.

## A push

Push is a pull turned around, with the same rules, for a node that can't be reached by the one it
wants to give to (a laptop behind a router pushing to a Mac Mini). It needs a push grant on the
**receiving** node, and the receiver must already have the project (matched by `uid`, for example from an
earlier fetch); an ungranted project looks like one that doesn't exist.

1. **Plan** (`push/have`): the sender lists the versions reachable from the lines it is pushing and
   the chunks of the ones the receiver lacks, in batches of 5,000 ids. The receiver says which it
   lacks and how much room it has (see *Storage limit* below). A preview (`stemma peer push --dry-run`,
   or *preview* in the web UI) stops here and sends nothing.
2. **Upload** (`push/objects`): the missing versions, their file lists, then chunks (four at a time,
   three attempts each). The receiver checks every object's hash against its id and its kind (a version must
   decode, a file list must pass the same cross-platform path rules as a pull, a chunk is bounded)
   before storing it. A refusal (no room, not allowed) is not retried.
3. **Finish** (`push/finish`): the receiver verifies that every version's parents are known, its file
   list and every chunk are stored, and every signature holds, then, and only then, records the
   versions and files each pushed line as a **mirror named `<line>@<sender>`**. A long history is
   finished in batches of 2,000 versions, parents first, each with its own signatures (with ML-DSA
   a version has ~15 KB of them); every batch but the last says `"more": true`, so the receiver
   keeps what was uploaded, and the lines move with the last. Each batch is checked and recorded
   like a whole push, so an interruption leaves only complete versions behind.

So a push that fails or is interrupted doesn't change any rows, and a rerun skips what is stored. The
receiver never moves, merges or fast-forwards a line of its own: the people there merge the copy
with the ordinary merge dialog. Mirrors are read-only to local work and are not passed on to third
nodes, exactly as for a pull. A pusher can read nothing it wasn't granted: `have` only reveals
whether specific ids are held.

Request bodies are bounded: 1 MiB for control messages, 9 MiB for a version or chunk, 257 MiB
for a file list and 32 MiB for `finish`. A body larger than 1 MiB is only read for a node that is
already paired, so a stranger can't make this node buffer it.

## Storage limit

A node has an optional **storage limit** (`stemma storage --limit 500GB`, new stores start at 500 GB)
and always keeps 1 GiB of the drive free. It governs new data only: an upload, a fetch, a push, a conversion or text saved from the browser
that would pass it is refused before anything is written. A fetch estimates its size from the
file lists it has just read; a push asks the receiver for its room and refuses before sending
a byte; a pushed object past the limit is refused with `507`. Existing data is never removed
because of the limit.

### Labels and notes

The last step of a pull merges the peer's file labels and notes into the local project. This and
the project's picture (below) are the only places a pull changes local state, because nothing can
be lost: for a label the later
change wins (ordered by time, with the node key breaking ties), and notes are only ever added or
deleted, never edited. A deleted note and a cleared label are kept as markers, so a deletion
travels and an older copy can't bring it back. A local change is always stamped later than
anything this node has already seen for that file. Favorites belong to this node's users and are
never sent. Neither are play counts: each node counts its own listeners, per file content, with no
name kept (`file_listens`). If the peer can't send labels and notes (an older node, or an error), the history
is still pulled and the report says so.

Comments on a track are notes with a place: `at_ms` (a moment, in milliseconds) for a top-level
comment, and `parent` (the comment's id) for a reply, one level only. They merge by the same rules,
and a comment's replies are deleted with it. A comment belongs to the file content it was written
on, so the current version shows only its own and an older one in history shows its own. A puller
asks for them with `?comments=1` on the filemeta request; a node that does not ask (an older one)
gets only ordinary notes, so it never shows a reply without its comment. A reply whose comment has
not arrived is skipped and comes with a later pull.

### Project pictures

A project's picture (its plate roll and its cover, `docs/spec.md` 4.2 "Project pictures") is one
record with a version and the time of its last change. A pull asks the peer for the record after
the labels and notes and keeps whichever record is ahead:

- Every re-roll, cover upload, and removal of a cover adds 1 to the version and stamps the time,
  in the same transaction as the change. A removed cover is a record with no cover and a higher
  version, so an older copy can't bring it back.
- A higher version from the peer replaces roll and cover together; a lower one changes nothing.
- An equal version with different content (both nodes changed it since they last met) goes to the
  later change time; if the times are equal too, to the larger `(plate_roll, cover bytes)`, where
  no cover sorts lowest. Both nodes pick the same winner, so they converge.
- The record is read in one transaction on the peer and written in one on this node. Before
  anything is written the record is checked, so a cut-off or bad transfer leaves the old picture as
  it was: the cover must match its hash, be at most 1 MiB (a stored cover is a dithered 1-bit plate
  of a few tens of KB; the 25 MB limit is for photos uploaded here, before dithering), start with
  the PNG signature followed by an `IHDR` header whose width and height are each 1 to 4096; the
  version must be 1 to 2^40; and the change time must be no more than one day ahead of this
  node's clock, so a peer with a clock far in the future can't win every later tie.
- The version stops at 2^40. A node already there still re-rolls, sets and removes covers; the
  version stays at the ceiling and the change time decides between equal versions.

Pictures travel by pull only, like labels and notes; a push carries history alone. To move a
picture the other way, pull from the other node. A peer too old to send a picture is skipped
without a word, and one that fails to send it doesn't stop the history pull; the report says so.

Checking a node before downloading (`stemma peer check`, the fetch panel in the web UI) reads the
peer's picture too, without changing anything, and says when a pull would replace this node's
picture with a different one, so a project whose only difference is its picture still shows as
something to download ("newer picture"). A peer that can't send its picture is checked as if the
pictures matched. After the download, the result says which pictures were replaced.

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

* A signature is evidence, never permission. Each version a node creates is signed with its key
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
| Push to a project that isn't granted, or that the receiver doesn't have | "does not accept pushes to this project"; nothing sent |
| Push would pass the receiver's storage limit | refused before any object is sent (or `507` for a single object); nothing recorded |
| Push interrupted | the receiver recorded nothing; rerun skips what is stored |
| Pushed line name equals a line of the receiver's own | cannot happen: it is filed as `line@sender`; a clash with another node's mirror stops the push |
| Peer deletes a line | the mirror stays here (not yet pruned) |
| A node pairs with its own address | refused before the code is spent |
| A paired node's address answers with another key (it was reset, or restored without `node export-key`) | every peer command, and pairing again at that address, names the old and new fingerprints and asks for `peer remove` first; the code is not spent |
| A node shares a project it holds only as mirrors (A → B → C) | C makes no project and copies nothing; `peer check` and `peer pull` say B has no version of its own yet. B fast-forwards or merges a line of its own first, or C pairs with A |
| `stemma gc` | counts every snapshot, mirrors included, as reachable |
| You `purge` paths from a project's history | its versions get new ids. Forks, mirrored lines and other nodes keep their old copies (and the files); nothing is pushed or pulled to erase them. How a peer's next pull treats the rewritten ids has not been tested |

## Not done

Pushing a project the receiver doesn't have yet (the receiver must hold it first, from a fetch),
resuming a single large chunk mid-object, relaying through a third node as a first-class feature, per-user signing, pruning of
deleted remote lines, NAT traversal (use Tailscale), and streaming very large manifests.
