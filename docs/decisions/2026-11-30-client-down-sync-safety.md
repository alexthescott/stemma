# Bringing a folder down is boring and hard to get wrong

## Context

`stemma sync --down` (and the hard pull, bring-in and take-theirs that share its code in `src/client/down/`) is where the client writes into the person's working folder. A mistake there destroys music nobody else has. Crashes, unplugged USB drives, Ctrl-C and dropped connections are normal events, not edge cases.

## Decision

A plain pull follows five rules:

* **Only onto a clean folder.** The folder must match the version it last synced to exactly (same files, same bytes). Any local edit, new file or missing file leaves the folder completely alone, and the person is told why.
* **Divergence changes nothing.** If the folder has unsynced work and the line moved on the node, neither side is touched. `stemma sync` then saves the local work on its own line (the node never overwrites a moved line), and the incoming work stays on the original line.
* **Download everything first.** Every needed file is fetched into a temporary file next to its destination and checked against its hash before the first real file is touched, so a dropped connection or a corrupt transfer changes nothing. The temporary files stay after a failure: the next run reuses each finished one, carries on from where a partial one stopped, and removes any that no longer belong to what it is fetching.
* **Atomic, no-clobber commit.** Each file arrives by rename (replacing a file just re-verified to still be the synced one) or by hard link (which refuses to replace anything unexpected). Nothing outside the previous synced version is ever deleted, and nothing is removed recursively.
* **Crash-safe by being idempotent.** Before the first change, a small journal in the config directory (never in the folder) records "from version A to version B". Every file is always either its old or its new content, so after a crash the same command finishes the job. A file that is neither (edited meanwhile) stops the run and is never overwritten.

The hard pull (`--hard`) drops the first rule but keeps the others, and moves what it replaces into `.stemma-trash/<time>/` instead of deleting it.

## Consequences

A pull onto a dirty folder is refused rather than merged; merging is the explicit bring-in (`src/client/mergeapply.rs`), which follows the same fetch-first, re-check-each-file and trash rules. Interrupted pulls need no repair step. Temporary files can sit in a folder between runs; they carry a fixed suffix so they are never mistaken for a person's file.

## Affected files

- `src/client/down/mod.rs`: module rules, `PART_SUFFIX`, `DownError`, `ApplyOptions`, `Changes`
- `src/client/down/applying.rs`: `check_state`, `apply`, `install_new`, `commit_write`, `commit_remove`, `write_journal`, `clear_journal`
- `src/client/down/mirror.rs`: `TRASH_DIR`, `mirror_apply`, `move_to_trash`
- `src/client/down/transfer.rs`: `stage_all`, `fetch_one`
