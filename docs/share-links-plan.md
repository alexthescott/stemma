# Plan 5 of 5: public share links with a password and expiry

Branch `feat/share-links`. Changes CLAUDE.md ("Comments and public share links" are out of scope) and spec §8 first, with the owner's go-ahead. Needs a security review before merging.

## What the owner gets
- On a project or a single file: "share link" ▸ set a password and an expiry date (required, no "never") ▸ copy the link.
- The person opening it sees a plain player page: listen (and download, if allowed). No sign-in, no browsing beyond what was shared.
- A list of live links per project, each of which can be revoked at once.

## How
1. Schema: `share_links (id, project_id, path NULL for whole project, version_id, password_hash, expires_at, allow_download, created_by, revoked_at)`. The link names a fixed version, so later uploads aren't exposed without a new link.
2. The token is 32 random bytes in the URL; the password is hashed with argon2 (already a dependency, `Cargo.toml`). Rate-limit wrong passwords per link.
3. A separate set of routes under `/s/{token}`, checked by their own extractor, that can only read what the link names. They never touch the signed-in session or cookies of the app.
4. The page is served from `/s/` with a strict CSP; it reuses the player and waveform code but not the app shell.
5. Only reachable on a public address if the owner has one (`docs/hosting.md`, `public_urls`); off by default per project.
6. Owners and editors can create links; viewers can't.

## Tests
- Rust: expired, revoked, wrong password and a path outside the link are all refused; there's a limit on attempts; a link can't reach another project or `/api/`.
- Add the routes to `route_walk_tests.rs` and `exposure_tests.rs`.
- UI: open a link, enter the password, play; after revoking it, the same page refuses.

## Estimate
2 to 3 days, plus the security review.
