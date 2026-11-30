# Case-only renames on drives that ignore case

## Context

APFS and NTFS ignore case by default. When the node renames `Kick.wav` to `kick.wav` (or a folder `Samples/` to `samples/`), both names are one file on such a drive. The ordinary plan, write the new name and then remove the old one, would remove the only copy. A folder renamed only in case would also be reported as moved back by the next scan if its spelling on disk were left alone.

## Decision

* Whether two names are one file is read from the folders' directory listings, which keep names as they were written, not from inode numbers. It works the same on every system and needs no platform code: on a drive that tells case apart, the new name is missing or spelled as itself.
* Such files are renamed in place, each folder on the way and then the file, never written and removed. A folder already spelled the new way (renamed for another file in it) is left as it is, so several renames out of one folder work in any order.
* Every pair is found before anything is renamed, because renaming a folder changes how the next pair's old name is spelled on disk.
* A case-only rename counts as a move, not a removal, in plans and in the "unsynced" warnings.

## Consequences

On a case-sensitive drive these paths do nothing special and the ordinary write-then-remove runs. The bring-in, the plain pull and the hard pull each detect case renames before their first change.

## Affected files

- `src/client/down/localfiles.rs`: `same_file_by_case`, `spelled_here`, `listed_as`, `rename_case`
- `src/client/down/applying.rs`: `case_renames`, `files_to_remove`
- `src/client/down/mirror.rs`: `rename_cases_in_place`
- `src/client/mergeapply.rs`: `case_renames`
