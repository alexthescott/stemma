# Known bugs

Open problems we know about but haven't fixed yet. Add an entry when a bug can't be fixed right away. Remove it when the fix ships with its regression test (CLAUDE.md §13b).

## Windows block cloning has not run on a real ReFS volume

- **Seen:** 2026-12-13, when clone-backed file objects landed (`decisions/2026-12-13-store-clone-file-objects.md`).
- **Symptom:** none known. The Windows path in `src/platform/clone.rs` (`FSCTL_DUPLICATE_EXTENTS_TO_FILE` on ReFS / Dev Drive) has been compiled and reviewed, but it has only been run where it reports "not here" (NTFS, so chunks are used as before).
- **Safety:** any failure removes the half-made clone and falls back to chunks. The stored bytes are hashed from the clone itself, and a sync handoff is refused if that hash differs from the client's.
- **To check:** on Windows 11, create a Dev Drive (a VHDX is fine), put a store and a folder on it, and `stemma snapshot --dir` a folder with a 1 GB WAV whose size is not a multiple of 4096. Free space should barely move, the snapshot should say the file shares disk space, `stemma verify` should pass, and editing the WAV afterwards must not change what `stemma checkout` restores.

## iOS lock screen: you can't drag the scrub bar

- **Seen:** 2026-11-12, iOS PWA, MP3 and M4A files.
- **Symptom:** the lock-screen / Control Center player shows the track and position, but you can't grab the scrub bar. It acts as read-only.
- **Where:** `src/web/ts/player.ts` (the shared `audio` element, `mountDock()`, `syncPosition()`, the `seekto` media-session handler).
- **Ruled out on the server:** Range / 206 replies, reply headers, the stream limit (`MAX_STREAMS`), and compression. The frontend has no AudioContext.
- **Tried:**
  1. `bf9ff85`: `seekto` uses `fastSeek` and reports the target; `syncPosition` sets `playbackState`. This did not fix it on the phone.
  2. `0c7e2b7`: the shared `audio` element was never attached to the document, so `mountDock()` now appends it to `body`. A ui_check check covers it. This is on `main`; it hasn't been confirmed on a device yet.
  3. `aa6aeb5`: while `audio.duration` is `Infinity` or `NaN`, `setPositionState` uses the duration the server measured, and the position is reported again after new metadata and on `canplay`/`playing`. Not confirmed on a device yet. `stemmaMedia()` in the Web Inspector console shows what the player knows.
- **To check on the phone:** fully close the PWA, reopen it, play an MP3, lock the phone and drag the bar.
- **If it still fails:** use Safari Web Inspector on the PWA and look at `audio.seekable`, `audio.duration` (`Infinity` or `NaN` makes iOS disable scrubbing), and `navigator.mediaSession.playbackState` and `setPositionState` while it's playing.
