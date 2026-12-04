# Known bugs

Open problems we know about but haven't fixed yet. Add an entry when a bug can't be fixed right away. Remove it when the fix ships with its regression test (CLAUDE.md §13b).

## A first push of more than ~8,800 versions is too large

- **Seen:** 2026-12-04, by arithmetic, with ML-DSA signatures (`docs/crypto.md`).
- **Symptom:** a push sends every signature on the versions the other node lacks in one finish request, capped at 128 MB. With ML-DSA each version carries ~15 KB of signature, so a first push of more than about 8,800 versions to an upgraded node is refused as too large. Pulls fetch signatures in batches and are not affected; nor are pushes to a node older than ML-DSA, which is sent Ed25519 signatures only.
- **Where:** `src/peer/push.rs` (`push_with_plan`), `PUSH_FINISH_BODY` in `src/server/peer/mod.rs`.
- **Fix:** send signatures in batches before `finish`, as a pull fetches them.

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
