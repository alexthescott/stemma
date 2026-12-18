# Changelog

Every release, newest first. Versions follow [semantic versioning](https://semver.org); before 1.0 any
release may change how things work, but never what is already stored: a store made by an older release
is always opened (and upgraded) by a newer one, and a newer store is refused by an older release rather
than damaged.

## 0.0.2 (2026-12-18)

A store opened by 0.0.2 is upgraded in place (a copy of the database is kept first, as
before). After that, 0.0.1 refuses to open it rather than misread it, so upgrade every computer that
opens the same store.

**Your files and your drive**

- When a folder and the store are on the same drive and the drive supports it (APFS on a Mac, ReFS or a
  Dev Drive on Windows), files of 4 MB and up are stored as copy-on-write clones: they share disk space
  with the folder's copy instead of taking it twice. Checkouts, downloads and linked folders on the
  node's own computer get clones too.
- `stemma share-space` turns the separate copies an older store already holds into clones.

**Sound**

- Right-click a sound or video file and choose **convert to wav** or **convert to mp3**. You can
  download the result, or add it to the project next to the original (editors). The original never
  changes. Packages now include LAME, so mp3 works out of the box.
- iOS: the lock-screen scrub bar can now be dragged. The skip buttons are gone from the lock screen.

**Projects**

- Make your own folders on the project list and move projects into them. Each person has their own.
- A project without a cover gets a generated picture (a Chladni plate); **new picture** draws another.

**Sync**

- The plan before bringing changes in now counts and lists empty folders that it makes or removes.
- The tray notices a moved line or a changed sync record within a minute, not after 15.

**Menu bar and windows**

- The menu bar icon's **Open Stemma** opens the page in a window of its own, and **Open in browser**
  is still there. Passkeys in the window are confirmed in your browser, which hands the result back.

**Interface**

- The page's text is lowercase throughout, matching the rest of the design.

**Fixes**

- Erasing files from history (purge) could delete a piece of a file that a later version still
  needed, when that file shared bytes with an erased one (silence in audio, or a copy under another
  name). The later version then failed to open. Purge now checks every version it rewrites.
- An upload cut off mid-file and resumed could write the file twice over itself. A commit that the
  page gave up on is kept, so trying again works instead of saying the upload is gone.
- Dropping files right after leaving a project page, before it finished loading, could upload them
  into that project. They now go where you are.
- Making a line no longer reloads the page, which stopped playback and uploads in progress.
- After a restart or a dropped connection, the page could keep hiding the people page, admin mode and
  folders until you reloaded it. It now asks again.
- A failed preview no longer leaves a copy of the file (possibly gigabytes) in the store's `tmp`
  folder.
- Adding a passkey asks for your password in a masked field, which password managers can fill,
  instead of a browser prompt that showed it.
- A text preview of a very large file no longer loads the whole file.
- A downloaded script or program keeps its "can run" permission, or the sync says it couldn't.
- Moving a linked folder fails with a message if its sync records can't move with it, instead of
  quietly losing them.

**Security**

- Dependencies with advisories updated, including ed25519-dalek 3 (RUSTSEC-2026-0620) and serde_json
  (RUSTSEC-2026-0649, RUSTSEC-2026-0650).
- Stemma no longer follows HTTP redirects. A node could answer a signed request with a redirect,
  and the request's signature headers would go along to the other address.
- A paired node's list of projects or members is refused if it isn't understood, rather than
  trimmed without a word.

**Known issues**

- Windows: block cloning on ReFS and Dev Drive has not run on a real volume yet; on any failure Stemma
  stores the file as before (`docs/known-bugs.md`).
- The window has been tested on macOS only.

## 0.0.1 (2026-12-13)

The first public release.

**Install**

- Packages for macOS (`.dmg`, Apple Silicon and Intel), Windows (installer and portable `.zip`) and
  Linux (`.deb`, AppImage, `.tar.gz`), each with its own ffmpeg for previews. Builds are not signed:
  see [Installing an unsigned app](README.md#installing-an-unsigned-app).
- The Windows installer is per person (no administrator), shows the licence, and `stemma.exe` has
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
