# Changelog

Every release, newest first. Versions follow [semantic versioning](https://semver.org); before 1.0 any
release may change how things work, but never what is already stored: a store made by an older release
is always opened (and upgraded) by a newer one, and a newer store is refused by an older release rather
than damaged.

## 0.0.5 (2026-12-23)

A Windows and syncing release: fixes for folders that could get stuck, whole USB sticks as projects,
and pairing computers that share a name. Nothing about how things are stored has changed since 0.0.3.

**Syncing**

- On Windows, a read-only file (a sample off a disc or out of a zip) can be replaced, so it no longer
  leaves a folder stuck behind "open in another program".
- A file that became a folder, or a folder that became a file, no longer stops a folder following its
  line. Anything there that was never synced is named and left alone.
- A whole drive can be a project. The system's own folders, such as the recycle bin and
  System Volume Information, are left out.
- A save that fails because another program holds a file now names the file.
- A pull that takes the other node's history over yours shows its progress.
- A sync settings file that can't be read is reported on the sync page.

**Pairing**

- A name already taken no longer leaves half a pairing and a used-up code. A name you chose is checked
  first; a default name is numbered, so computers that share a name can pair.

**Windows**

- A quoted folder ending in a backslash, as Tab completion writes it, is read correctly.
- The folder picker offers every drive and accepts Explorer's "copy as path".
- `restore-store` works on a new computer with no store set up yet.
- A config file saved as UTF-16 is named as the problem instead of "not configured".
- Secret files written from an administrator's terminal can be read by your ordinary programs.

**In the browser**

- A button keeps keyboard focus after it has done its work or failed, and the sync page keeps it
  when it redraws.
- Screen readers hear one short line for the upload summary and transfers.

**Safety**

- ffmpeg now opens only a fixed list of file types.

**Known issues**

- A file name that differs only in capital letters, changed on both computers, has to be renamed by
  hand. Nothing is lost (`docs/known-bugs.md`).
- Share into Stemma has only been tried with a test request, not on a real iPhone.
- Windows: block cloning on ReFS and Dev Drive has not run on a real volume yet; on any failure Stemma
  stores the file as before (`docs/known-bugs.md`).
- The window has been tested on macOS only.

## 0.0.4 (2026-12-21)

A reliability release: fixes for uploads, syncing, purging and phone screens, and faster history and
page loads. Nothing about how things are stored has changed since 0.0.3.

**Faster**

- A folder's history and the "added" and "changed" dates no longer open every file list each time.
- Browser uploads and text edits are written to disk once per save instead of once per file.
- The page loads its parts together, and moving a file or folder copies the file tree once.

**Privacy and safety**

- A public link made before a purge could still list and play the purged file. A purge now moves the
  project's links to the rewritten version, and ends any link to a purged file.
- Saving, deleting, purging and clean-up running at the same moment can no longer leave a version that
  points at removed files.
- `verify` reports damaged files and carries on. A backup fails when the store has lost files.
- The copy of the database kept before an upgrade only gets its name once it is complete.
- Passkey password checks are counted before they are made.

**Uploads and storage**

- An upload that lost its connection while finishing now finishes, instead of being taken for done.
- Conversions and browser text edits count toward the storage limit, and large ones are no longer
  refused at 2 MB.
- A file that is also a folder in the same upload is listed as a problem before saving, not an error
  after.
- Leftover temporary files are removed at start and by `gc --delete`.

**Syncing**

- A folder stays in step when the answer to its push was lost.
- One transfer runs per node at a time, and it says what a pull left out.
- A pull stops at the first failure.
- `link --create` no longer leaves an empty project behind when the folder can't be linked.
- The tray, `status --remote` and the web page compare folders the same way.

**In the browser**

- Buttons, pickers, dialogs and long titles stay inside their frame on phones.
- A session that runs out keeps your offline tracks and shared files. Signing out, or someone else
  signing in, clears them.
- The sync page says what it could not read instead of showing it as in step.
- Better keyboard and screen reader support in dialogs, sliders and page changes.
- The second folder overview is gone; connecting a node opens the ordinary sync page.
- `stemma log` prints dates as local time.

**Known issues**

- Share into Stemma has only been tried with a test request, not on a real iPhone.
- Windows: block cloning on ReFS and Dev Drive has not run on a real volume yet; on any failure Stemma
  stores the file as before (`docs/known-bugs.md`).
- The window has been tested on macOS only.

## 0.0.3 (2026-12-20)

A store opened by 0.0.3 is upgraded in place (a copy of the database is kept first). After that,
0.0.2 refuses to open it rather than misread it, so upgrade every computer that opens the same store.
Paired nodes should all run 0.0.3: an older node can still pull and push, but it doesn't send or
receive project pictures or comments.

**Listening**

- Comments on a moment in a track: long-press the waveform to start one, tap a mark (or the list under
  the player) to jump there, and reply one level deep. Comments travel with notes on a pull.
- Play counts: a file counts a play after 30 seconds heard (half of a track under a minute), once per
  visit. Counts stay on each node, never say who listened, and show in the file list and the info panel.
- Offline listening: on a phone or laptop that opens a node from elsewhere, keep a track or a whole
  project's audio on the device and play it when the node can't be reached. While it can't be reached,
  the page shows a moving drawing until you choose to browse what's kept.

**Sharing**

- Public share links: a link to one fixed version of a project or file, with a password and an expiry
  that are both required. The owner turns links on for each project (off by default); editors make and
  revoke them. The person opening a link gets no account, cookie or session.
- Share into Stemma: on a phone, share files from another app to Stemma and pick the project they go
  into. Not yet tried on a real iPhone.

**Projects and files**

- Project pictures (a cover or the generated plate) now come along on a pull, as one record: the picture
  changed more times wins, and on a tie the one changed last.
- The file list has columns you pick: kind, items, size, added, changed, changed by and plays. Every
  column sorts, and the choice is kept for your account. Added and changed come from the line's history.
- File icons are 1-bit glyphs instead of emoji.
- Dates read the same everywhere ("20 dec, 11:31 am", with the year only when it isn't this one).
- Comparing versions or reviewing a conversion plays the sound in a small player drawn like the dock;
  starting one pauses the others.

**Fixes**

- Two syncs of one folder at the same time could make the second think the node was ahead and offer a
  branch. A sync that waited for another now starts from what that one recorded.
- A node given its own address could pair with itself. It is now refused before the code is spent.
- A peer that was reset answered every call with "peer signature not accepted", and pairing again left a
  half-pairing. Peer commands and pairing now say the key changed and show both fingerprints.
- A node that holds a project only as mirrors passed it on as an empty project. Check and pull now say
  it has no version of its own.
- A project, node or account named "." or ".." couldn't be opened and broke the sync page. Those names
  are refused.
- A stray % in the address or a share link left a blank page.
- A long branch name with no spaces pushed the project header off the screen.
- A file dropped on a page that takes no uploads opened in the browser in place of the app. A drop next
  to an open upload dialog opened a second one. A synced folder dropped into the browser uploaded its
  `.stemma-trash`.
- The changed-here text and the push button now count empty folders added or removed.
- The waveform's dither moves with the bars instead of sitting still behind them.

**Known issues**

- Share into Stemma has only been tried with a test request, not on a real iPhone.
- Windows: block cloning on ReFS and Dev Drive has not run on a real volume yet; on any failure Stemma
  stores the file as before (`docs/known-bugs.md`).
- The window has been tested on macOS only.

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
