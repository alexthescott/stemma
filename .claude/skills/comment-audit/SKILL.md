---
name: comment-audit
description: Strictly audit source comments in the current diff (or named files) — delete anything the code already says, move design rationale into ADRs under docs/decisions/, cut hazard notes to one line, flag unlinked TODOs — without changing any code. Use before a PR, after a large generated change, or when asked to "clean up comments" / "audit comments".
argument-hint: "[files...]"
allowed-tools: Bash(python3 tools/comment_check.py:*), Bash(git diff:*), Read, Grep
---

# Comment audit

Target: the files named in the request; otherwise everything changed against `main` (`git diff --name-only main...HEAD` plus `git diff --name-only HEAD` and untracked files), limited to `src/`, `tools/`, `tests/` sources (`.rs .ts .mjs .js .py .sh`). Never edit `src/web/assets/*.js` (generated): audit the `.ts` and run `npm run build`.

## The bar

**A comment has to earn its line.** The default is delete. Keep a comment only if a competent reader, with the code, the names and the types in front of them, would get something wrong or waste real time without it. Doc comments (`///`, `//!`, JSDoc) and comments in tests are held to the same bar as any other comment; neither is protected by its kind.

Ask of each comment: *what does this say that the code does not?* If the answer is "nothing" or "the same thing in English", it goes. If the answer is one fact, the comment becomes that one fact.

Classify every comment in the target into exactly one category and act on it.

## 1. Noise: delete
- Restates the name, type or signature: `/// The user's id.` on `user_id: UserId`; `/// Returns the project.` on `fn project() -> Project`; `/// What the server said about X.` on a struct of the server's reply.
- Narration of what the next lines do (`// read the config`, `// now save it`), including "first… then…" walk-throughs of a function body.
- Section dividers and banners of any kind (`// ---- x ----`, `// === x ===`, `// MARK:`), milestone or build-plan labels (`M7`, "Part I2").
- History: "used to", "moved here from", "as before", "now that…", "(was X)". Git keeps history.
- Test comments that repeat the test name or the assertion (`// the upload is refused` above `assert_eq!(status, 403)`).
- Stale text that no longer matches the code. Fix it only if the corrected fact clears the bar; otherwise delete it.
- Apologies or hedges for code that reads fine.

## 2. Rationale: extract to an ADR, then delete
A *why* that runs to more than two lines — a design choice, workaround, product rule or trade-off — belongs in a document, not beside a line. **`docs/README.md` is the single index of where each rule lives; start there.**
- If a doc already owns it, don't duplicate: delete, or leave a one-line pointer where the code would mislead without it.
- Otherwise write the ADR **first**, before touching any source file: `docs/decisions/YYYY-MM-DD-<area>-<kebab-topic>.md` (today's date), one decision per file; append if one on that topic exists. Shape: `# <title>`, `## Context`, `## Decision`, `## Consequences`, `## Affected files` (repo-relative paths with item names). Short, plain prose like the rest of `docs/`. Add a row for it to the decisions table in `docs/README.md`.
- Replace the comment with nothing, or a one-line pointer to the ADR if the code would mislead without it.
- Don't edit the design docs from this skill. If a comment shows a doc disagrees with the code (e.g. spec §6's peak count), record it in the ADR and list it in the summary for the owner. Never touch `docs/spec.md` §4/§5.

**Pointer form** (the only way a comment refers to a doc): `docs/<file>.md`, plus `, "<Heading>"` (a heading of that file, matched from its start) or `§N` for a spec section, e.g. `// why: docs/sync-model.md, "Files-only mode"`. Look the heading up before writing it, and keep the pointer on one line so it can be checked. `tools/comment_check.py` fails on a pointer whose file or heading doesn't exist, and on an ADR missing from `docs/README.md`.

## 3. Hazards and contracts: keep as one line
Keep, cut to a single line (two at most when the fact genuinely needs it):
- Subtle edge cases, races, OS/filesystem quirks (fsync, rename atomicity, Windows/macOS/iOS Safari behavior), external API quirks, performance traps, regex/math/encoding invariants.
- A doc comment's *contract* beyond the signature: a precondition, unit, range, error case, panic, side effect, or what `None`/empty means. Keep only that part.
- A test comment that says *why* the expected value is what it is, when that isn't obvious.

Commonly over-cut. Before deleting a doc comment, check it doesn't carry one of these, and keep just that fact if it does:
- a duration, limit or unit (`hidden for 14 days`; name the constant if there is one);
- an error variant a caller must handle (`a missing chunk is StoreError::Missing`);
- what a time window or count measures (from which event to which);
- why an order or a preference is what it is (which flag wins, which server is preferred);
- a rule stated in a test (`moving between loud states is news; recovering is not`).

A security or regression fact in a test may go when the test name or the assertion message already says it (`assert!(…, "token leaked into log")`).

Never deleted, only tightened:
- `// SAFETY:` notes on `unsafe`, and the reasons beside entries pinned in `tests/it/hygiene.rs`.
- Anything about the data directory, atomic writes, deletion/purge safety, the file format, or why a path is never built from user input.
- Security reasoning (auth, signatures, CSP, what the update check sends).

Not comments, leave untouched:
- `///` on clap items (`#[derive(Parser|Args|Subcommand|ValueEnum)]`, in `src/cli/args.rs`, `src/cli/peer.rs`, `src/service.rs` and elsewhere): they are the `--help` text.
- Migration history in `src/db/mod.rs`.
- Script usage headers at the top of `tools/*.sh`/`*.py`.

## 4. Deferrals and legal: keep untouched, flag
License headers, linter/compiler directives (`eslint-disable`, `@ts-expect-error`, `@ts-ignore`, `# noqa`, `# type: ignore`), and TODO/FIXME/XXX/HACK. Leave them as they are. A deferral written without a marker ("Parked:", "later", "for now") becomes a `TODO`. A marker with no link is listed in the summary (the `comments` regress stage fails on it; the fix is to link an issue, `TODO(#123): ...`, or the doc that tracks it (`docs/....md`; not a URL in Rust, which `tests/it/hygiene.rs` pins), or resolve it — ask the owner which).

## Rules
1. Change nothing but comments: no code, types, attributes or formatting. Rust `#[...]` attributes are code. When deleting a comment leaves two blank lines, remove one. Rewrap rewritten comments to 100 columns. Keep each file's line endings (CRLF on a Windows checkout). Run `cargo fmt` at the end: removing a field's doc can change how rustfmt lays out a struct, and that whitespace-only reflow is expected (the `--diff` check ignores whitespace).
2. Order: ADRs, then source edits.
3. Verify, and report any failure rather than "fixing" code to make it pass:
   - `python3 tools/comment_check.py --diff` against the commit you started from (`--diff HEAD` for an uncommitted audit; add paths to limit it): must print "only comments changed".
   - `python3 tools/comment_check.py`: no unlinked markers, no dead doc pointers, every ADR in `docs/README.md`.
   - `tools/regress.sh` (fmt, clippy, tests, the TypeScript build check); `--full` when `src/web/` or `src/server/` changed. After editing `.ts`, `npm run build` first.
4. Don't commit unless asked.

## Large targets (all of `src/`)
Split by area into parallel subagents, one per set of disjoint paths (e.g. server; cli; client; repo; peer+net+identity; web; service+tray+top-level files; model+store+db+ingest+preview). Give each one:
- its paths, and this skill to follow;
- ADR names prefixed with its area, so names can't collide;
- its own scratchpad subfolder for helper scripts (a shared folder let auditors overwrite each other's);
- no cargo or npm while others are editing (except the web auditor's `npm run build`); its check is `--diff HEAD <its paths>`;
- a request for its counts, its ADRs, and the five deletions it was least sure of.

The lead then reads every "least sure" list against the over-cut checklist above and restores what fails it. Add the new ADRs to `docs/README.md`, and run the whole-tree checks and the full battery once at the end.

## Output
End with one table, then the lists:

| category | count |
|---|---|
| deleted (1) | n |
| extracted to ADR (2) | n |
| kept / tightened (3) | n kept, m tightened |
| flagged (4) | n |

- New or changed ADRs: their paths.
- Unlinked TODO/FIXME markers: `path:line` each.
- Docs that disagree with the code, for the owner to settle.
