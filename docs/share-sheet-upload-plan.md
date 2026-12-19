# Plan 2 of 5: upload from the iOS share sheet (a test first)

Branch `feat/share-target`. Stop after step 2 if iOS refuses.

## What the owner gets
- In AirDrop, Files or Voice Memos: Share ▸ Stemma ▸ choose a project ▸ the file is uploaded.

## How
1. Spike (about 2 hrs): add `share_target` to `src/web/assets/site.webmanifest` (POST, multipart, accepting `audio/*`, `image/*` and `application/zip`). Install it to the home screen on a real iPhone and check whether Stemma appears in the share sheet. Safari's support for this has been uneven, so this is the go/no-go.
2. If it doesn't appear: record the result in `docs/ideas.md` and stop. Android Chrome alone would be a smaller win (owner's call).
3. If it does: the service worker catches the share POST to `/share-in`, puts the files in IndexedDB (not memory) and redirects to `#/share-in`.
4. `#/share-in` asks which project (or a new one) and hands the files to the existing upload flow (`upload.ts`), so chunking, resuming and naming stay in one place.
5. Signed out: keep the files and send the person through sign-in first, then resume.

## Tests and docs
- A UI scenario that POSTs a multipart share to the service worker and expects the picker.
- A note in `docs/architecture.md` on the share-in path; the server needs no new route.

## Estimate
2 hrs for the test; half a day more if it works.
