---
name: size
description: Report how big the Stemma repo is, on disk (working tree, .git, target/, node_modules, screenshots, largest files) and in source (lines of Rust, TypeScript, generated JS, tests, docs; per module area; longest files). Use for "how big is the repo", "size check", "what is bloating", "where is the code", or before a PR that adds assets or large modules.
argument-hint: "[--check | --json | --top N | --save FILE | --baseline FILE]"
allowed-tools: Bash(python3 tools/size.py:*), Bash(git count-objects:*), Read
---

# Repo size

Read-only. Run:

```
python3 tools/size.py            # text report
python3 tools/size.py --top 30   # longer lists
python3 tools/size.py --json     # everything, machine-readable
python3 tools/size.py --check    # exit 1 past a ceiling; prints only the breaches
python3 tools/size.py --save OUT.json            # keep headline metrics
python3 tools/size.py --baseline OLD.json        # print deltas against a saved run
```

## Budget (`--check`)

Ceilings live in `tools/size_budget.json`: tracked bytes, `.git`, screenshots, the longest production Rust file, production lines, plus a per-file cap on bytes and on production lines, with `allow_large` / `allow_long` lists for reviewed exceptions. `--check` also fails when a `src/web/ts/*.ts` has no generated `assets/*.js` (forgotten `npm run build`). Like `tools/perf_budget.json`: raise a ceiling only with the number that justifies it, and say why in the commit. Adding to an allow list means the file was looked at.

## What it measures

- **On disk**: tracked working tree, `.git`, `target/`, `node_modules/`, `docs/screenshots`; bytes by extension; the largest tracked files.
- **Source**: Rust lines split into production, `tests/` and inline `#[cfg(test)]` modules (everything from the first `#[cfg(test)]` line to EOF; approximate); TypeScript vs generated `src/web/assets/*.js`; tools; markdown. Rust lines per top-level area under `src/` (the layers in `tests/it/layers.rs`); longest files.

## How to report

1. Run the script, then summarize in a few lines: the totals, which area is biggest, anything odd.
2. Flag, with a reason: a tracked file over ~1 MB (binary assets and screenshots bloat `.git` forever; CLAUDE.md says keep images small), a Rust or TS file much longer than its neighbours (split candidate), generated JS drifting far from its TS (run `npm run build`), and `.git` much larger than the tracked tree.
3. For history bloat, offer `git count-objects -vH` and `git rev-list --objects --all | git cat-file --batch-check='%(objecttype) %(objectname) %(objectsize) %(rest)' | sort -k3 -n -r | head`. Do not rewrite history or delete `target/` unless asked.
4. To compare with an earlier run: `--save` into the scratchpad before the change, `--baseline` after. Never commit the reports.
   After a PR that adds assets or big modules, run `--check` and report breaches.
5. Do not edit code. Suggest splits or cleanups as ideas; a real one goes in `docs/ideas.md` per CLAUDE.md.
