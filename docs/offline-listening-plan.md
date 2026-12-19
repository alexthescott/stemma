# Plan 1 of 5: offline listening on clients that don't host a node

Worktree `../Stemma-feature-gap`, branch `feat/offline-listening` (cut from `research/feature-gap`).

## What the owner gets
- On a phone or another computer, a "keep offline" choice on a track and on a project.
- Kept tracks play without the node: on a plane, or when the Mac Mini is asleep.
- The device-cache screen lists them with their sizes and can remove them.
- On the node's own computer the choice is hidden (`instance().kind === 'host'`), because the files are already there.

## How
1. Add a third cache, `stemma-audio-v1`, filled only when the owner presses "keep offline" (no automatic caching, so `webcache.rs` keeps its "only what is named" rule).
2. The page downloads the file into that cache with a plain GET (no Range). For a project, that means every audio file in its current version, one at a time, with progress shown.
3. Playback: the service worker still never answers a Range request (it breaks iOS scrubbing). Instead, when the node can't be reached, the player sets `audio.src` to a blob URL made from the cached copy. Blob URLs can be scrubbed on iOS Safari.
4. A kept copy is tied to its content hash. When a newer version appears, it's marked "older version kept", not replaced on its own.
5. A 401, 403 or 404 for a kept file deletes the copy, the same rule the data cache already follows.
6. `devicecache.ts` gets a fourth group, "tracks kept offline", with per-project removal.

## Tests
- `tools/ui/` scenario: keep a track, stop the throwaway node, play it, scrub it.
- Scenario: the "keep offline" choice is hidden when `kind` is host.
- Scenario: access removed, then the kept copy is gone after the next answer.
- Update the spec, plus the "Client web cache" notes in `docs/architecture.md`, before the code.

## Open questions for the owner
- Keep the original file (a wav can be hundreds of MB) or an mp3 made through the existing convert route? I'd suggest mp3 for files over 50 MB, the original otherwise.
- Should a files-only client (`kind === 'client'`) get the choice too? Its synced folders may already hold the files. I'd hide it there as well.
- A size cap: should "keep offline" stop at the browser's storage quota with a message, or have its own setting?

## Estimate
About 1 day, plus the headless UI check and screenshots of the device-cache screen.
