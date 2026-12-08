# Changelog

Every release, newest first. Versions follow [semantic versioning](https://semver.org); before 1.0 any
release may change how things work, but never what is already stored: a store made by an older release
is always opened (and upgraded) by a newer one, and a newer store is refused by an older release rather
than damaged.

## 0.0.1 (unreleased)

The first public release.

**Install**

- Packages for macOS (`.dmg`, Apple Silicon and Intel), Windows (installer and portable `.zip`) and
  Linux (`.deb`, AppImage, `.tar.gz`), each with its own ffmpeg for previews. Builds are not signed:
  see [Installing an unsigned app](README.md#installing-an-unsigned-app).
- The Windows installer is per person (no administrator), shows the licence, and `stemma.exe` carries
  Stemma's icon and file properties.
- Linux runs the server and folder sync; the status icon in the menu bar is macOS and Windows only.

**Your store and its drive**

- A drive that is unplugged while the server runs is waited for: the server's address says the drive is
  not connected, and serving resumes by itself when it is back.
- A drive that comes back under another name (`Stemma 1`, another drive letter) is found by the store's
  identity, never by creating an empty store in its place.
- `stemma move-store` moves the store to another drive; `stemma restore-store` makes a store from a
  backup. Backups belong to one store and refuse another's.
- `stemma init` refuses exFAT and FAT drives (they can lose files when unplugged), on Windows too.
- Before an upgrade changes the database, a copy of it is kept (`meta.db.pre-v<N>`); `stemma verify`
  checks the database too.
- A full drive or a busy database is said plainly instead of "internal error".

**Accounts and keys**

- An admin's passkey made at `localhost` no longer locks them out from a phone or another computer.
- `stemma user reset <name>`: a new password, and the account's passkeys, tokens and sessions removed,
  for someone locked out.
- Back up the node's identity key, locked with a passphrase, to keep off the drive: the nodes page,
  or `stemma node export-key` (and `import-key`). A store whose key file went missing refuses to
  start instead of becoming a new node.
- Choosing how the node is reached (Tailscale or a public address) sets up passkeys for that address.
- Unpairing tells the other node, which removes its side too.
- The sign-in page warns when a password would cross the network unencrypted.
- Setting up a node says how to lock the drive with a password, and whether previews will work.
- Check for updates shows what the new release brings and links the download for this computer.
- The database file and the admin's session cookie are kept as tight as their contents need.

**Known issues**

- iOS: the lock-screen scrub bar can't be dragged (`docs/known-bugs.md`).
