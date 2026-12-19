# Known bugs

Open problems we know about but haven't fixed yet. Add an entry when a bug can't be fixed right away. Remove it when the fix ships with its regression test (CLAUDE.md §13b).

## Windows block cloning has not run on a real ReFS volume

- Seen: 2026-12-13, when clone-backed file objects landed (`decisions/2026-12-13-store-clone-file-objects.md`).
- Symptom: none known. The Windows path in `src/platform/clone.rs` (`FSCTL_DUPLICATE_EXTENTS_TO_FILE` on ReFS / Dev Drive) has been compiled and reviewed, but it has only been run where it reports "not here" (NTFS, so chunks are used as before).
- Safety: any failure removes the half-made clone and falls back to chunks. The stored bytes are hashed from the clone itself, and a sync handoff is refused if that hash differs from the client's.
- To check: on Windows 11, create a Dev Drive (a VHDX is fine), put a store and a folder on it, and `stemma snapshot --dir` a folder with a 1 GB WAV whose size is not a multiple of 4096. Free space should barely move, the snapshot should say the file shares disk space, `stemma verify` should pass, and editing the WAV afterwards must not change what `stemma checkout` restores.


## Pairing both ways

- Seen: 2026-12-19, by `a_folder_synced_to_one_node_reaches_a_folder_synced_to_another_and_back` (`tests/it/peer_pairing.rs`).
- Symptom: B runs `peer add A --as bob`, then A runs `peer add B --as alicenode`. B now lists A twice: "alice" (post-quantum) and "alicenode" ("ed25519 only"), with the same fingerprint. B identifies A by the first record, so `peer allow alicenode <project>` never takes effect, and A is told B "shares no projects with you yet". `docs/sync.md` says to "pair the other way round to pull both ways", so following the docs fails.
- Workaround: on B, give grants to the name of the first pairing ("alice"). The test does this.
- To fix: when an invite comes from a key that is already paired, reuse that record (or refuse and name it) instead of adding a second one. Then switch the test's grant to "alicenode", or drop that name.
