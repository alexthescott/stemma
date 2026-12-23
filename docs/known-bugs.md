# Known bugs

Open problems we know about but haven't fixed yet. Add an entry when a bug can't be fixed right away. Remove it when the fix ships with its regression test (CLAUDE.md §13b).

## A file name that differs only in case, changed on both sides, needs a rename by hand

- Seen: 2026-12-23, two computers on one line (Windows; a Mac's default drive ignores case too).
- Symptom: they add `New Take.wav` and I add `new take.wav`, or they rename `Mix.wav` to `mix.wav` while I edit it. On a drive that ignores case the two names are one file, but the three-way plan compares names exactly, so it shows no conflict (or one under the old name only). Bringing it in is then refused with "already exists here but is not part of any synced version".
- Safety: nothing is changed or lost. Renaming my file (or choosing "theirs", or take theirs, which keeps mine in `.stemma-trash/`) settles it.
- To fix: pair such names in `client::reconcile::plan` on a drive that ignores case, and offer them as a conflict with mine, theirs or both.

## Windows block cloning has not run on a real ReFS volume

- Seen: 2026-12-13, when clone-backed file objects landed (`decisions/2026-12-13-store-clone-file-objects.md`).
- Symptom: none known. The Windows path in `src/platform/clone.rs` (`FSCTL_DUPLICATE_EXTENTS_TO_FILE` on ReFS / Dev Drive) has been compiled and reviewed, but it has only been run where it reports "not here" (NTFS, so chunks are used as before).
- Safety: any failure removes the half-made clone and falls back to chunks. The stored bytes are hashed from the clone itself, and a sync handoff is refused if that hash differs from the client's.
- To check: on Windows 11, create a Dev Drive (a VHDX is fine), put a store and a folder on it, and `stemma snapshot --dir` a folder with a 1 GB WAV whose size is not a multiple of 4096. Free space should barely move, the snapshot should say the file shares disk space, `stemma verify` should pass, and editing the WAV afterwards must not change what `stemma checkout` restores.


