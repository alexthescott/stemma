# Backups run while the server is serving

## Context

`stemma backup` copies the whole store (database, objects, `config.toml`, `node.key`) to another directory: a second drive or a mounted share. Stopping the server for a backup would mean nobody can work while it runs, and a backup people have to schedule around tends not to happen.

## Decision

The backup is taken live, and is safe because of the order of its steps:

* Objects are immutable and named by their hash, so copying one can never race with a writer.
* The database is copied first, with SQLite's `VACUUM INTO` (a consistent snapshot). Objects are listed after it. The store writes objects before the rows that mention them, so every object the copied database refers to is already on disk when the listing runs.
* Nothing is placed at a final path until it is complete and fsynced. The new database goes in last, so an interrupted backup leaves the previous backup whole.
* A damaged source (an object failing its hash) or an incomplete one (an object its history needs is not there) keeps the previous database in place and the backup fails, with or without `--mirror`. `--mirror` (removing objects the store no longer has) runs only after that check; otherwise a store that lost files, or the wrong store, would take the backup's good copies with it. The same check guards `move-store` and `restore-store`.
* The destination must be empty or already hold the `BACKUP` marker, and a missing parent folder (an unplugged drive) is never created.

The backup is itself a data directory: `stemma verify --data-dir <backup>` checks it, and restoring is pointing `--data-dir` at it or copying it back.

## Consequences

Backups can run on a schedule without stopping the service. A backup only grows unless `--mirror` is asked for. A backup holds `node.key` and every stored file, so it is written owner-only.

## Affected files

- `src/repo/backup.rs`: `backup`, `snapshot_database`, `install_database`, `copy_atomic`, `prune_removed`, `missing_from_source`, `require_empty_or_backup`, `MARKER`
