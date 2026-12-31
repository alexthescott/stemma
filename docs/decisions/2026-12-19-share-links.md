# Public share links have a password, an expiry and one fixed version

## Context

The owner wants to send a track to someone with no account: a page to listen on, nothing else.
CLAUDE.md and the spec listed public share links as out of scope; the owner lifted that on
2026-12-19 for exactly this shape.

## Decision

- A link names one version (a snapshot, fixed when the link is made) and either one file or all of
  it. Later uploads are not exposed; a new link is needed.
- A password (8 characters or more, argon2id like accounts) and an expiry (1 to 365 days) are
  required. There is no "never".
- The address holds a 256-bit random token; only its BLAKE3 hash is stored, so the database can't
  reveal a working link, and the address can't be listed again after it is made.
- Off by default per project (`projects.share_links`). Only an owner turns it on; turning it off
  ends every link of the project. Editors and owners make and revoke links; viewers can't.
- The visitor's routes (`/s/{token}/...`) read no cookie and set none. A correct password gives an
  unlock token kept in memory for an hour (a restart asks again); each page request carries it as
  `u`. It opens only the link it was made for.
- Wrong passwords count against the visitor's address and against the link, before the slow
  password check, with the same limiter as sign-in. An unknown, expired or revoked link, and a
  wrong password, all answer the same 401.
- The page is `/s/{token}` plus `/linkpage.js`, not the app shell, under the app's own CSP
  (`script-src 'self'`). Files are sent with `Cache-Control: private, no-store`.
- "Allow download" decides whether the page offers a download and whether `download=1` is
  honoured. Without it the link serves only what the page plays or shows, audio and images; any
  other file (a DAW session, a PDF, a video, text) is refused, since sending it could only be a
  download. It does not stop a determined visitor from saving what the player streams; the
  audio's bytes reach the browser either way.
- Reachable on whatever address the node already answers on: a link is only useful from outside
  when the owner has a public address (`docs/hosting.md`, `public_urls`).

## Consequences

- A purge that removes a file from history leaves a link to it dead (the page says so). Every other
  link on the project moves to the rewritten version, so none serves the purged file while its old
  objects wait for gc.
- Links are not synced between nodes.
