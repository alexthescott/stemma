---
name: regress
description: Run the Stemma regression battery (fmt, clippy, cargo tests, JS syntax, and optionally the headless UI end-to-end check) and report only what regressed. Use before commits, before PRs, after a refactor, or when asked to "run the tests" / "check for regressions".
---

# Regression battery

Run `tools/regress.sh` (quick) or `tools/regress.sh --full` (adds the headless-browser UI check, the exposure probe `/exposure-check`, the `cargo audit` advisory scan and the performance budget `tools/perf_check.py`; use when any `src/web/` or `src/server/` file changed). `--slow` adds the `#[ignore]`d tests; use it before a PR.

- It only uses temp dirs and spare ports. Never run it against, or point it at, `/Volumes/Stemma` or port 9000.
- On failure it prints the last 25 lines of each failing stage. Read the full log path it prints, diagnose, and report the root cause. Fix only if asked or if the failure is clearly from your own change.
- Report as one line per stage (PASS/FAIL), then the diagnosis for any failure. Do not paste passing output.
- After fixing a bug, add a test that fails without the fix (a Rust test for logic/server; a `check()` in `tools/ui_check.mjs` for UI) before calling it done. See CLAUDE.md §13b.
