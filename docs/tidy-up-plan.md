# Plan: tidy-up left from the code scan

Not started. Written 2026-12-21. Small, separate items; none is a known bug. Look at the code before each one: some may
have been settled since. One commit per group, `/regress` before each, `/regress --full` for the web and server groups.

## 1. Web: one way to run a button

About 50 places in `src/web/ts` set `disabled = true`, clear an error line, wait, show the error and set it back.
`act()` in `folderkit.ts` already does this.

1. Move `act()` to `dom.ts`, unchanged, and have `folderkit.ts` use it from there.
2. Convert file by file, the simple ones first: `nodes.ts` (7 places), `push.ts`, `fetchpanel.ts`, `storage.ts`, `views.ts`.
3. Leave alone those that do more than this: `upload.ts`, `passkey.ts`, `formdialog.ts`.
4. The error line keeps `role="alert"`, and focus stays on the button after a failure (`tools/ui/a11y.mjs`: add a check).

## 2. Web: smaller items

- One `filekinds.ts` for the lists of audio, image and text extensions (`folderkit.ts` has its own `AUDIO` and `IMAGE`).
- `offline.ts` keeps a blob address for each kept track until the page is closed. Release it when the copy is
  removed, unless that track is playing.
- Live regions that hold a whole table or change every second (`upload-summary`, the transfer box): announce one short
  line instead.
- Keep focus where it was when the sync page redraws itself.

## 3. UI check: wait for a thing, not a time

About 70 fixed `sleep()`s in `tools/ui/`, most in `desktop.mjs` (17), `phone.mjs` and `folders.mjs` (8 each) and
`messynotes.mjs` (6).

1. Replace each with `waitFor` on what it is waiting for.
2. Keep one only where the check is that nothing happens, and say so beside it.
3. Use `page.fresh()` where a scenario navigates and then reloads. Starting a second navigation while the first still
   ran hung 5 of 14 runs before `offline.mjs` and `sharelinks.mjs` used it.
4. Time the whole suite before and after (703 checks took about 9 minutes), and run it three times to show it is steady.

## 4. Rust: smaller items

- Reads that go through the writer connection only by habit (`signin.rs`, `webauthn.rs`, `accounts.rs`): use
  `with_read`. Leave a read that decides a write in the same call.
- `declare` in `upload/declare.rs` clones what it needs from the whole upload; borrow or take only the fields used.
- `client/overview.rs`: a sync settings file that can't be read is logged now. Show it on the page as well.
- The 409 for "no changes" is recognised by its text. Add a `code` field and keep the text for older clients.
- A hard pull shows no progress; give it the `Progress` an ordinary pull has.
- Give ffmpeg a list of allowed input formats beside the allowed protocols (`preview/ffmpeg.rs`, `SAFE_INPUT`). Test
  every format in `docs/spec.md` first: a missing one would break previews.
- Two comments in `server/api/projects.rs` say "Owner (or admin)". Check them against what the code allows.

## Not worth doing

- Splitting `src/repo/mod.rs` further, or an index change on `snapshot_parents`: no measured gain.
- A faster pull: 8.8 s against a floor of 8.1 s for 40 versions.
