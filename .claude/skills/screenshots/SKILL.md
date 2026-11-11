---
name: screenshots
description: Regenerate the README screenshots (docs/screenshots) and run the UI end-to-end check against throwaway nodes. Use before opening or updating a PR that touches the web UI, or when asked for "new screenshots".
---

# README screenshots + UI check

CLAUDE.md §12.8 requires fresh screenshots before every UI PR. `tools/ui_check.mjs` does it headlessly against throwaway data dirs on spare ports (18480/18481), so it never touches `/Volumes/Stemma` or steals focus.

1. `export PATH=/opt/homebrew/opt/rustup/bin:$PATH; cargo build 2>&1 | tail -3`
2. `node tools/ui_check.mjs --shots docs/screenshots`
3. Confirm it exited 0 and that no leftover `stemma` processes remain on ports 18480/18481/19333.
4. Check the images are still small (`ls -lh docs/screenshots`); downscale anything that grew a lot.
5. Check README.md still references every image; add a line for any new screen. Dark theme only (the owner's choice); no light copies.
6. Report what changed. Commit only when asked.
