# `stemma snapshot` skips files whose size and modified time are unchanged

## Context

`stemma snapshot` read and hashed every file in the folder each time: about 0.2 s for 3,000 files
and 62 MB on the dev Mac, and minutes for a real session folder of many gigabytes on a USB drive,
even when one file changed. The sync client already skips unchanged files by caching hashes against
size and modified time (`client::scan`).

## Decision

- A snapshot remembers, per folder and store, each file's size, modified time (nanoseconds) and
  content hash. On the next snapshot, a file whose size and modified time both match is not read:
  its entry (hash and chunk list) is taken from the target line's current head.
- An entry is reused only when that head holds the same path with the same hash and size. The
  head's chunks are known to be in the store, so a reused entry can never name a missing chunk (a
  `gc` or a purge since the last snapshot simply means the file is read again).
- Files modified within 2 s of the snapshot starting are not remembered, since a second edit in the
  same timestamp tick would be invisible (git's "racily clean" rule, as in `client::scan`).
- The cache is `<cache dir>/snapshot-<blake3(store path, folder path)>.json`, written atomically.
  It is outside the data directory (no change to the layout in `docs/spec.md` §5), and losing or
  damaging it only costs time: a file that won't parse reads as empty. `STEMMA_CACHE_DIR` moves it
  (tests and the perf tools use this so nothing lands in the real `~/Library/Caches`).
- `stemma snapshot --rehash` ignores the cache and reads every file.

## Consequences

- An edit that keeps both the file's size and its modified time to the nanosecond is not seen by a
  snapshot. Ordinary editors and DAWs always move the modified time; tools that restore it on
  purpose (some `rsync`/`cp -p`/`touch -r` uses, backup restores) can do this. The owner accepted
  this (2026-12-01); `--rehash` is the escape hatch, and `stemma verify` is unaffected because it
  checks stored objects, not the folder.
- The snapshot line prints how many files were reused (`N unchanged since the last snapshot`).
- Uploads through the web UI and the sync client don't use this cache: the client has its own.

## Affected files

- `src/ingest/statcache.rs`: `StatCache`, `Reuse`
- `src/ingest/mod.rs`: `ingest_dir_reusing`, `store_files`
- `src/cli/store_cmds.rs`: `snapshot_command`, `snapshot_cache_path`
- `src/platform.rs`: `mtime_ns`, `cache_dir`, `CACHE_DIR_ENV`
