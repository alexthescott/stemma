# Acceptance tests (docs/spec.md §7)

| # | Requirement | Test(s) |
|---|---|---|
| 1 | Chunk -> reassemble round trip, empty files, chunk-size boundaries | `store::tests::round_trips_at_size_boundaries`, `empty_file_has_no_chunks`, `files_over_4_gib_stream_correctly` (ignored; run with `--ignored`) |
| 2 | Same input -> identical manifest and snapshot ids | `repo::tests::same_input_gives_identical_ids`, `ingest::tests::same_folder_twice_gives_identical_manifest` |
| 3 | Small edit in a large file stores few new chunks | `store::tests::small_edit_in_large_file_adds_few_chunks` |
| 4 | Forking a project adds zero chunk files | `repo::tests::fork_project_copies_nothing`, `server::tests::write_endpoints_need_csrf_and_work_with_it` |
| 5 | `verify` detects a corrupted and a deleted chunk | `repo::tests::verify_detects_corrupted_chunk`, `verify_detects_deleted_chunk`, `tests/it/cli.rs::full_workflow` |
| 6 | `gc` never reports a reachable chunk as garbage (random fork/snapshot graphs) | `repo::tests::gc_property_random_fork_graphs` (25 seeds) |
| 7 | Encoding golden tests | `model::tests::golden_*` |
| 8 | Path normalization and collision tests | `ingest::path::tests::*`, `ingest::tests::manifest_paths_are_nfc`, `case_collision_is_rejected_when_filesystem_allows_it` |
