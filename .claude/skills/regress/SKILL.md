---
name: regress
description: Run the Stemma regression battery (fmt, clippy, cargo tests, TypeScript build, JS syntax, comment links; --full adds the headless UI check, exposure probe, cargo audit, perf budget and screenshot check) and report only what regressed. Use before commits, before PRs, after a refactor, or when asked to "run the tests" / "check for regressions".
argument-hint: "[--full | --slow]"
allowed-tools: Bash(tools/regress.sh:*), Bash(tools/needs.sh:*), Read, Grep
---

# Regression battery

Not sure which tier? `tools/needs.sh [BASE]` reads the changed files (against `main` by default) and prints which checks apply and why (`--full`, the exposure probe, screenshots, migrations, file-format areas).

Run `tools/regress.sh` (quick) or `tools/regress.sh --full` (adds the headless-browser UI check, the exposure probe `/exposure-check`, the `cargo audit` advisory scan, the performance budget `tools/perf_check.py` and the screenshot check `tools/shots_check.py`; use when any `src/web/` or `src/server/` file changed). `--slow` adds the `#[ignore]`d tests; use it before a PR.

The quick battery's `comments` stage (`tools/comment_check.py`) fails on a TODO/FIXME with no issue link, a comment pointing at a doc or heading that doesn't exist, or an ADR missing from `docs/README.md`. Before a PR, also run `/comment-audit` on the diff; it is a judgment pass, so it is not a stage.

- It only uses temp dirs and spare ports. Never run it against, or point it at, `/Volumes/Stemma` or port 9000.
- It prints `summary: <dir>/summary.json` at the end: `{"mode", "failed", "stages":[{"stage","status","seconds","log"}]}`. Read that instead of parsing the lines; each stage's `log` is the full output.
- On failure it prints the last 25 lines of each failing stage. Read the full log, diagnose, and report the root cause. Fix only if asked or if the failure is clearly from your own change.
- Report as one line per stage (PASS/FAIL), then the diagnosis for any failure. Do not paste passing output.
- After fixing a bug, add a test that fails without the fix (a Rust test for logic/server; a `check()` in `tools/ui_check.mjs` for UI) before calling it done. See CLAUDE.md §13b.
