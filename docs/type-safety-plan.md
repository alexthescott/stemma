# Plan: types that rule out mix-ups (Rust)

Not started. Written 2026-12-21 after the code scan. None of this fixes a known bug: it makes a class of future
bugs fail to compile. Read CLAUDE.md first. Nothing here changes the database, a file format or a JSON reply.

## Why

- `ProjectId` is only another name for `i64` (`src/repo/mod.rs`), and a user's id is a bare `i64`. A call such as
  `set_member(project, user)` with its arguments swapped compiles, and would change access to the wrong project.
- Some rules live in comments or repeated checks: "the name was repeated", "this caller is a browser, not a token",
  "a finished job has a result or an error".

## Steps

One commit each, in this order. Each leaves every test passing and can be the last one done.

1. **`UserId`**: `pub struct UserId(i64)` in `src/repo/`, with `ToSql`, `FromSql`, `Serialize` as the same number,
   `Copy`, `Eq`, `Ord` and `Hash`. About 82 parameters and fields in 25 files. Start at `repo/users.rs` and
   `Session.user_id`, and let the compiler list the rest.
2. **`ProjectId`**: the same for the alias. About 200 uses in 31 files; most only pass it on, so few lines change.
   Do not implement `From<i64>`: the only ways in are a row read from the database and a test helper.
3. **`Session.auth`**: replace `token_id: Option<i64>` and the "empty for token callers" `csrf: String` with
   `enum Auth { Browser { csrf: String }, Token { id: i64 } }`. A `require_browser(&Session)` helper replaces the
   checks of `token_id.is_some()` in `vouch.rs`, `webauthn.rs`, `accounts.rs` and `account_move.rs`. Keep each
   route's own refusal text.
4. **`NodeJob` state**: in `src/server/nodes.rs`, replace `state: &'static str` with `result`, `error` and `finished`
   beside it by `enum JobState { Running, Done { result, finished }, Failed { error, result, finished } }`. The JSON
   stays as `NodeJob` in `src/web/ts/model.d.ts` has it: write it by hand and pin it with a test first.
5. **`Confirmed`**: a value only made by comparing the typed name with the project's. `delete_project` and
   `purge` in `src/server/api/projects.rs` each repeat that check; the functions that delete then take a `Confirmed`,
   so a new route cannot forget it. The command line makes one from its own prompt or `--yes`.
6. **`NodeKey`**: a node's public key is a `String` called `pubkey` in 24 files, and is easy to swap with a name or
   a uid. Wrap it, checked as hex when it is made. Database column and JSON names stay.

## Rules

- No behaviour change in these commits. A bug found on the way gets its own commit and test, before the step.
- Before step 4 and any other step that touches a serialized struct, add a test of the exact JSON.
- `tests/it/hygiene.rs` pins `unwrap`/`expect`: a conversion that can fail returns an error.
- Stop after any step where the types add more conversions than they remove. Steps 1 to 3 are worth the most.

## Done when

`/regress --full` passes, `rg "user(_id)?: i64" src` finds only the wrapper and SQL rows, and swapping a project and
a user in one call no longer compiles (a `compile_fail` doc test on `UserId`).
