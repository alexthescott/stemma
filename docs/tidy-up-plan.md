# Plan: tidy-up left from the code scan

Written 2026-12-21, done 2026-12-22 except what is listed below.

## Done

- **Web:** `act()` is in `dom.ts`, used where it fits exactly, and a failed button keeps focus. File kinds are in
  `filekinds.ts`. A removed offline copy lets go of its blob address unless the player is on it. The upload summary
  and the transfer box announce one short line. The sync page gives focus back after redrawing.
- **UI check:** waits replace the fixed sleeps. Those left are polling loops, gesture lengths and checks that
  nothing happens. The whole suite went from 457 s to about 405 s.
- **Rust:** all the small items, including the list of containers ffmpeg may open (`preview/ffmpeg.rs`).

## Left

- **Buttons left as they were**, because they do more than `act()`: they revert a checkbox, stay held until the
  browser leaves the page, disable a second button, word the error themselves or report it with `alert`
  (`push.ts`, `fetchpanel.ts`, `views.ts`, `vouch.ts` among them).
- **`no two projects share a plate`** (`tools/ui/plates.mjs`) can fail by chance: each project's seed is random.
  Seen once in three full runs.
- **HEIC** is opened by the `mov` entry in the ffmpeg list but has no test: ffmpeg cannot write one to read back.

## Not worth doing

- Splitting `src/repo/mod.rs` further, or an index change on `snapshot_parents`: no measured gain.
- A faster pull: 8.8 s against a floor of 8.1 s for 40 versions.
