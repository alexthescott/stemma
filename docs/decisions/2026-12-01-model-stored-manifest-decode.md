# Manifests read back from the store skip the canonical re-encode when their hash matches

## Context

`Manifest::decode` re-encodes what it parsed and compares bytes, so non-canonical input is rejected
(`docs/encoding.md`). That re-encode was most of the cost of reading a manifest: the file tree, the
history filtered by path, upload planning, storage accounting and the startup preview pass all read
manifests from the store. Reads don't check the hash by default (`verify_on_read` is off).

## Decision

- `Manifest::decode_stored(bytes, id)` hashes the bytes (blake3, far cheaper than re-encoding JSON).
  When they hash to `id`, it parses them without the re-encode; otherwise it falls back to the full
  `decode`.
- This is sound because every path that puts a manifest into the store has already checked it is
  canonical: `Repo::commit` and purge store `Manifest::encode` output; pull decodes each manifest
  before storing it; a received push goes through `push::check_object`, which decodes. Bytes with
  the same hash are those same bytes.
- Everything that takes a manifest from outside stays on the strict `decode`: pull, received pushes,
  backup restores, and `stemma verify`, whose job is to find damage.

## Consequences

- A non-canonical manifest could only be accepted on read if it had been put into the store by
  something that skipped those checks; `stemma verify` would still report it.
- Corrupt bytes (hash mismatch) get exactly the old behavior.

## Affected files

- `src/model/mod.rs`: `Manifest::decode_stored`, `decode_fields`
- `src/repo/mod.rs`: `manifest_of`, `log_touching`
- `src/server/state.rs`, `src/server/peer/mod.rs`, `src/server/upload/declare.rs`, `src/repo/storage.rs`
