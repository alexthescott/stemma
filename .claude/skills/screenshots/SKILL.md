---
name: screenshots
description: Regenerate the README screenshots (docs/screenshots) and run the UI end-to-end check against throwaway nodes. Use before opening or updating a PR that touches the web UI, or when asked for "new screenshots".
allowed-tools: Bash(cargo build:*), Bash(node tools/ui_check.mjs:*), Bash(python3 tools/shots_check.py:*), Bash(git status:*), Read
---

# README screenshots + UI check

CLAUDE.md §12.8 requires fresh screenshots before every UI PR. `tools/ui_check.mjs` does it headlessly against throwaway data dirs on spare ports (18480/18481), so it never touches `/Volumes/Stemma` or steals focus.

1. `export PATH=/opt/homebrew/opt/rustup/bin:$PATH; cargo build 2>&1 | tail -3`
2. `node tools/ui_check.mjs --shots docs/screenshots`
3. `python3 tools/shots_check.py` (also a stage of `tools/regress.sh --full`). It fails on: a README reference to a missing image, an image README never mentions, an image over 400 KB (`--max-kb`), a light-theme copy, a non-PNG/WebP file, or a throwaway node still listening on 18480/18481/19333.
4. If it reports an oversized image, downscale it. If it reports an unreferenced one, add a line for the new screen to README.md (dark theme only; no light copies).
5. Report what changed (`git status docs/screenshots`). Commit only when asked.
