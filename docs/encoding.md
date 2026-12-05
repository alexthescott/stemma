# Canonical encoding (format_version 1)

Manifests and snapshots are stored as **canonical JSON**. Identical logical content must
produce identical bytes, because `id = blake3(bytes)`. This is a file-format commitment:
changing any rule below requires bumping `format_version`.

## Rules

1. UTF-8, no BOM, no trailing newline, **no whitespace** between tokens.
2. Object keys are sorted by byte order (all keys are ASCII).
3. Numbers are non-negative integers only (`size`, `timestamp`, `format_version`). No floats,
   no exponents, no leading zeros, no `+`/`-`.
4. Strings are emitted as raw UTF-8. Only `"`, `\`, and control characters (U+0000–U+001F)
   are escaped, using `\"`, `\\`, `\n`, `\r`, `\t`, `\b`, `\f`, or `\u00XX` (lowercase hex).
   Non-ASCII characters are never `\u`-escaped.
5. Hashes are 64 lowercase hex characters. Uppercase is rejected.
6. Arrays keep their meaningful order (see below).

The reference implementation is `src/model/mod.rs`. Decoders **re-encode and compare**, so any
non-canonical input (extra keys, whitespace, unsorted entries) is rejected. One exception: a
manifest read back from this node's own store whose bytes still hash to its id skips the re-encode,
because it was checked before it was stored (`Manifest::decode_stored`; see
`decisions/2026-12-01-model-stored-manifest-decode.md`). Anything from outside, and `stemma verify`,
always gets the full check.

## Manifest

```json
{"entries":[{"chunks":["<hex>"],"executable":false,"file_hash":"<hex>","path":"a/b.wav","size":123}],"format_version":1}
```

With empty folders (below), a `dirs` key sits first, sorted among the keys like any other:

```json
{"dirs":["Ableton Project Info"],"entries":[],"format_version":1}
```

- `entries` are sorted by `path` in byte order; duplicate paths are an error.
- `path`: relative, `/`-separated, Unicode NFC (enforced at ingest, milestone M4).
- `file_hash = blake3(entire file)`; `chunks` are the ordered chunk ids (empty for an empty file).
- mtime, permissions other than the executable bit, and ownership are **not** recorded.

### Empty folders

`dirs` lists the folders with nothing under them, so a folder that only marks something survives
the trip: Ableton calls a folder a Live Project only if it holds an `Ableton Project Info/`
folder, and that folder is empty until Live writes into it.

- Only the *leaves*: a folder with a file or another folder under it is implied by the path of
  what is under it and is never listed. A folder holding only ignored files (`.DS_Store`) is empty.
- Byte-sorted, no duplicates, same path rules as `path` (relative, `/`-separated, NFC).
- A folder may not share its path with a file or sit inside one.
- The key is **absent when the list is empty**, so every manifest written before folders were
  recorded keeps its bytes and its id, and `format_version` stays 1. That is why this is not a
  format break for stored data. A node from before the key rejects a manifest that has it as
  non-canonical, so a peer pull from a build older than this one fails on a version with an empty
  folder; upgrade the older node.
- A version that empties a folder by adding a file to it, or drops a folder by deleting it, is just
  a different list: nothing special is recorded for removals.

How a folder is synced, and when one is removed from a computer, is in `sync-model.md`
("Empty folders").

## Snapshot

```json
{"author":"Alex","format_version":1,"manifest_id":"<hex>","message":"...","parents":["<hex>"],"timestamp":1700000000}
```

- `parents` order is significant (0 = first version, 1 = normal, 2+ reserved for merges).
- `timestamp` is Unix **seconds**, UTC.
- Phase 2 will add optional `signature` and `author_pubkey` keys; they are absent in v1, and
  v1 decoders reject them as non-canonical.

## Golden tests

`src/model/tests.rs` pins the exact bytes and ids for an empty manifest, a multi-file manifest,
a snapshot, and a Unicode path. If one fails, the encoding changed.

## Signatures (detached; no effect on any id)

A node vouches for a snapshot by signing its id with both of its keys, one row each in the
`snapshot_sigs` table (signer's public key and signature, hex), beside the snapshot and never
inside it. Each algorithm signs its own message:

- Ed25519: `"stemma-snapshot-v1\n" + <64 hex digits of the snapshot id>`
- ML-DSA-87: `"stemma-snapshot-v2\n" + <64 hex digits of the snapshot id>`

A node signs the versions it made before it had an ML-DSA key with that key too, at the next
start, for each one whose Ed25519 signature still verifies. A user's key signs the same two
messages. Because they are not part of the canonical encoding, adding signing changed no snapshot
id, manifest id or chunk id, and the golden tests are unchanged. The `signature` and
`author_pubkey` fields once reserved in the snapshot encoding stay unused.

Request signatures between nodes use a different prefix (`stemma-peer-v1`), so a signature made
for one purpose can never be replayed as the other.

## Key and signature algorithms

A public key names its algorithm, so a signature row says how to check it (`crypto.md`):

- 64 bare hex digits is an Ed25519 key. It is the only spelling of one: `ed25519:<hex>` is
  refused, so a key compares equal everywhere it is stored (`peers`, `snapshot_sigs.signer`).
- Any other algorithm is `<name>:<hex>`, the name 1–16 lowercase letters and digits.

A node passes the names it can verify when it asks a peer for signatures (`algs`, on
`/api/peer/projects/<uid>/signatures`) and when it answers a push (`sig_algs`, in the reply to
`have`). A peer sends only signatures in those algorithms; a node that names none is older than
the list and gets Ed25519 only.

A signature in an algorithm this build does not know is skipped on a pull or push, never stored
and never fatal; one in a known algorithm that does not verify still stops the transfer. `stemma
verify` does not count an unknown algorithm as damage, so a database a newer build wrote to can
still be checked by an older one.
