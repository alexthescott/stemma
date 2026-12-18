# One audio element for the whole app

## Context

Musicians move between folders, files and projects while listening. If each file page owned its own
`<audio>`, playback would stop on every navigation, and the lock screen's controls would point at an
element that no longer exists.

## Decision

- `player.ts` owns one audio element for the whole app. It lives in the document but outside `#app`
  (the part pages replace): iOS only lets the lock screen scrub an element that is in the page.
- On iPhone and iPad the lock screen gets no next/previous track handlers, only ±10 s skips: with a
  `nexttrack` or `previoustrack` handler set, iOS shows the scrub bar but won't let it be dragged
  (bisected on an iPad, 2026-12-18; either one alone is enough). A draggable bar was preferred over
  track skips there. Other platforms keep both.
- Pages attach views to it (the waveform player in the file viewer); a docked bar and a full "now
  playing" sheet (`dock.ts`) show it whenever a track is loaded.
- Navigation builds the next page off-screen and swaps it in whole, so the audio element is never
  touched by a page change.
- The queue is the audio files of the folder being viewed, in album order (disc and track tags), or name
  order for folders too big to be albums.

## Consequences

- Playback and lock-screen controls survive any navigation.
- On iOS, changing track from the lock screen isn't possible; that happens in the app.
- Everything that changes the track goes through `player.ts`; views only listen (`onChange`).

## Affected files

- `src/web/ts/player.ts`: `loadTrack`, `setQueue`, `resume`, `syncMediaSession`
- `src/web/ts/dock.ts`: `mountDock`
- `src/web/ts/app.ts`: `frame`
