# Known bugs

Open problems we know about but haven't fixed yet. Add an entry when a bug can't be fixed right away. Remove it when the fix ships with its regression test (CLAUDE.md §13b).

## iOS lock screen: you can't drag the scrub bar

- **Seen:** 2026-11-12, iOS PWA, MP3 and M4A files.
- **Symptom:** the lock-screen / Control Center player shows the track and position, but you can't grab the scrub bar. It acts as read-only.
- **Where:** `src/web/ts/player.ts` (the shared `audio` element, `mountDock()`, `syncPosition()`, the `seekto` media-session handler).
- **Ruled out on the server:** Range / 206 replies, reply headers, the stream limit (`MAX_STREAMS`), and compression. The frontend has no AudioContext.
- **Tried:**
  1. `bf9ff85`: `seekto` uses `fastSeek` and reports the target; `syncPosition` sets `playbackState`. This did not fix it on the phone.
  2. `0c7e2b7`: the shared `audio` element was never attached to the document, so `mountDock()` now appends it to `body`. A ui_check check covers it. This is on `main`; it hasn't been confirmed on a device yet.
- **To check on the phone:** fully close the PWA, reopen it, play an MP3, lock the phone and drag the bar.
- **If it still fails:** use Safari Web Inspector on the PWA and look at `audio.seekable`, `audio.duration` (`Infinity` or `NaN` makes iOS disable scrubbing), and `navigator.mediaSession.playbackState` and `setPositionState` while it's playing.

## A folder renamed only in case is not followed on a case-insensitive drive

- **Seen:** 2026-11-29, found while fixing case-only file renames (`a_case_only_rename_from_elsewhere_keeps_the_file`).
- **Symptom:** another computer renames `Samples/` to `samples/`. On APFS or NTFS the folder here keeps its old spelling, because the files are written into the existing folder. The next scan then sees `Samples/...` and reports it as moved back.
- **Where:** `same_file_by_case` in `src/client/down/localfiles.rs` only handles a file's own name; the folder rename would need to happen first in `down/applying.rs`, `down/mirror.rs` and `mergeapply.rs`.
- **Not lost:** no file is deleted. It's a naming loop, not data loss.
