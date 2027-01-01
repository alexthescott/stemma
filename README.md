# Stemma

A self-hostable, cross-platform file hub for creatives (musicians first). Files live in a
content-addressed, versioned store; the web UI gives you waveform playback, image
thumbnails, version history and cheap forks. One binary, no cloud, no telemetry.

Versions are snapshots in a DAG, like git but for big binaries and people who don't program. A fork is a new
line pointing at an existing snapshot, so it doesn't copy any data. Files are split into content-defined chunks, and an
unchanged chunk is stored once across versions, forks and projects.

What works today: one node with accounts and per-project sharing, passkeys, merging, folder sync from your computers
(including files-only computers that keep no store), node-to-node fetch and push, signing in on one node with an account
from another, public share links with a password and an expiry, timestamped comments on tracks, offline listening on a
phone, a status icon and a window of its own. `docs/architecture.md` explains how it fits together, `docs/hosting.md`
how to expose a server, `docs/spec.md` has the full design and `docs/README.md` indexes the rest.

## A look around

The web UI (screenshots are taken in the dark theme, against a throwaway store with mock data).

Audio keeps playing while you browse. The bar at the bottom has previous and next, and **auto-next** (on by default, remembered for your account) plays the folder's tracks in album order, by disc and track tag, else by name, and skips any track that can't play.

A project can have a cover. Stemma turns any photo into a 1-bit dithered plate for the project list and doesn't keep the original.

A project page is mostly its files. The header is one row: the name, a few chips to glance at (sync state, the line, who can see
it, how big it is), each opening a drawer with the rest, and **upload**. History is a narrow graph beside the files: your line,
any copy of it that has diverged, and the two lines touched most recently, with the quieter lines folded into small markers.
Hover over a version for its card; click it (or the widen button) for the full history, which draws every line.

| | |
|---|---|
| ![Project list](docs/screenshots/projects.png) | ![Project page: files and history](docs/screenshots/project.png) |
| ![Audio viewer with waveform](docs/screenshots/audio-dark.png) | ![Image thumbnails in a folder](docs/screenshots/images-dark.png) |
| ![Now-playing bar with auto-next while browsing a folder](docs/screenshots/audio-queue-dark.png) | ![Storage: drive, limit and every project's size](docs/screenshots/storage.png) |
| ![Nodes: linking, directions, fetch](docs/screenshots/nodes.png) | ![Your own folders on the project list](docs/screenshots/project-folders.png) |
| ![An open folder with its projects](docs/screenshots/project-folder-open.png) | ![A project card's menu: move to a folder, or a new generated picture](docs/screenshots/project-menu.png) |

On a phone (every page is checked at phone, tablet and desktop sizes, with 44-point touch targets):

| | | |
|---|---|---|
| ![Project list on a phone](docs/screenshots/projects-phone.png) | ![Project page on a phone](docs/screenshots/project-phone.png) | ![Audio viewer on a phone](docs/screenshots/audio-phone.png) |

## Install

Download the package for your computer from the [latest release](https://github.com/alexthescott/stemma/releases/latest):

| your computer | download |
|---|---|
| Mac (Apple Silicon or Intel), macOS 11 or later | `stemma-<version>-macos-universal.dmg`: open it, drag **Stemma** into **Applications**, open it from there |
| Windows 10 or 11 | `stemma-<version>-windows-x86_64-setup.exe` (`aarch64` for Windows on Arm) |
| Ubuntu, Debian, Raspberry Pi OS | `stemma-<version>-linux-<x86_64 or aarch64>.deb`: `sudo apt install ./stemma-*.deb` |
| other Linux | `stemma-<version>-linux-<x86_64 or aarch64>.AppImage`: make it executable and open it |

Then open **Stemma**. It sets itself up to start when you sign in (a small icon appears in the menu bar or
notification area on macOS and Windows; **Open Stemma** in its menu shows the web UI in a window of its own, and
**Open in browser** is there too) and opens its page in your browser, which walks you through
the rest: keeping a store on this computer's drive, or syncing folders with another node. Each package
includes ffmpeg, so waveforms and previews work straight away. To update, install the new package
and open Stemma again. `docs/install.md` has the details.

### Installing an unsigned app

Stemma is free software from a small project that doesn't pay Apple or Microsoft to sign its builds, so
the first time you open it your computer warns you. To check that a download is the real one, compare
it with `SHA256SUMS` on the release page (`shasum -a 256 <file>` on a Mac or Linux,
`Get-FileHash <file>` in PowerShell).

**macOS.** Opening Stemma the first time says Apple "could not verify" it, with only **Done** and **Move
to Trash**. Choose **Done**, open **System Settings ▸ Privacy & Security**, scroll down to the message about
Stemma, click **Open Anyway** and confirm. (Right-click ▸ Open no longer works since macOS 15.) macOS
asks once per update. You may also see "Background items added" naming Stemma (or an unidentified
developer): that is the part that keeps your files available while you're signed in. If your store is
on an external drive, macOS asks whether Stemma may use files on a removable volume: choose **Allow**.
Because the build is unsigned, it asks again after each update, and Stemma waits until you answer.

**Windows.** SmartScreen says "Windows protected your PC". Click **More info**, then **Run anyway**. If
**Smart App Control** is on (Windows 11), it may block the installer outright with no way past it; use
the portable `stemma-<version>-windows-<arch>.zip` instead (unzip it and run `stemma.exe launch`), or
see "Setup on Windows" below. If you let other computers reach this one, Windows Firewall asks whether
Stemma may accept connections: allow **Private networks** only.

**Linux.** Nothing to confirm. The `.deb` is checked by `apt` like any local package.

### Uninstalling

`stemma uninstall` stops Stemma and removes it from the items that open when you sign in. `stemma uninstall --all` lists
what else it would remove (the program, its settings, cache and logs) and removes them with `--yes`.
Your stores and synced folders are never removed. On Windows, use **Settings ▸ Apps**, which does the same;
on a Mac, then move Stemma to the Trash; with the `.deb`, `sudo apt remove stemma`.

## Build

```sh
cargo build --release          # binary: target/release/stemma
cargo test                     # unit + integration tests
cargo test --release -- --ignored   # also streams a 5 GiB file through the store
```

Optional, for previews: `brew install ffmpeg` (waveforms, audio proxies, TIFF/HEIC thumbnails).
The release packages include their own (`packaging/ffmpeg/build.sh`). Without ffmpeg everything else
works and the UI shows a banner.

## Quick start

```sh
stemma init --data-dir /Volumes/MyDrive/stemma          # prompts for the admin password
stemma project create album
stemma snapshot album --dir ~/Music/album-session -m "first take"   # later snapshots skip files whose size and modified time are unchanged; --rehash reads all
stemma log album
stemma fork album --from main --line alt                    # a new line; zero bytes copied
stemma checkout album main --to ~/Desktop/restore           # real files on disk (empty dir only)
stemma verify                                               # rehash everything
stemma merge album alt --into main                          # show what bringing line `alt` into `main` would do; add --yes (and --take/--theirs/--ours for conflicts)
stemma backup --to /Volumes/Backup/stemma                   # incremental, hash-checked copy of the whole store (safe while serving)
stemma purge album "Samples/old" --yes                     # erase a file/folder from EVERY version on the server (dry run without --yes)
stemma project archive album                                # hide it and make it read-only; keeps all history and files
stemma project restore album                                # bring an archived project back
stemma project delete album                                 # permanent; dry run, add --yes (files stay until gc; the web UI frees them at once)
stemma gc                                                   # dry run; add --delete to remove garbage
stemma previews prune --max-mb 2000                         # cap the preview cache (dry run; add --delete)
stemma serve                                                # http://127.0.0.1:8080
```

### Choosing the data directory

In order of precedence: `--data-dir`, the `STEMMA_DATA_DIR` environment variable, then
`data_dir = "..."` in `~/.config/stemma/config.toml`. If the directory is missing or not an
initialized store (for example the USB drive is unplugged), Stemma stops with an error; it never
creates a fresh store on the boot volume. Only `stemma init` creates one.

### What gets ingested

* Paths are stored relative, `/`-separated and Unicode NFC.
* Default ignores: `.DS_Store`, `Thumbs.db`, `desktop.ini`, `._*`, `*.tmp`, Ableton `Backup/`, and
  Finder's `Icon\r`. Extend per project with `stemma project ignore <name> --add '<pattern>'`
  (basename globs; a trailing `/` matches directories only).
* Symlinks are skipped with a warning, never followed.
* A folder is **rejected whole** (nothing is written) when it contains names that cannot exist on
  every platform: case-only collisions (`Kick.wav` vs `kick.wav`), Windows-reserved names (`CON`, `NUL`, ...),
  trailing dots/spaces, `<>:"|?*`, control characters, or non-UTF-8 names. The error lists every
  offender. Rename them, or ignore them on purpose.
* Empty folders are kept, whether they come from a folder on disk, an upload or the web UI. Ableton needs this:
  a project folder isn't a Live Project without its `Ableton Project Info/` folder, which starts empty.

## Working with files in the browser (like a desktop)

The files of a version are laid out like a desktop: **icons** or a **list**. The list's **columns** button picks
what it shows (kind, items, size, added, changed, changed by, plays); click a column's title to sort by it. Added and
changed come from the version history: the store keeps no file times of its own.

![The files of a version as icons](docs/screenshots/files-desktop.png)

![The files as a list, with the column picker open](docs/screenshots/files-list.png)

* Click to select, double-click (or press Enter) to open. Shift-, Ctrl- or ⌘-click, or drag a box, to select several;
  use the arrow keys and type-ahead to move. On a phone, tap to open, and long-press (or tap the ⋯ button) for the menu.
* Right-click an item for open, edit text, download, favorite and label, rename (F2), duplicate (⌘D),
  cut/copy/paste (⌘X/⌘C/⌘V), move to…, delete and get info (⌘I). Right-click empty space for **new folder**, **new text file**,
  upload here, paste, select all and the view and sort options.
* Drag an item onto a folder, or onto a folder name in the path bar, to move it; hold Option/Alt to copy.
  Drop files from your computer onto a folder to upload into it.
* Use **new text file** and **edit text** to write a text or markdown file in the browser, up to 1 MB.
* Right-click a sound or video file and choose **convert to wav** or **convert to mp3** to download the sound as that
  format, or add it to the project as a pending change.

![The right-click menu](docs/screenshots/files-menu.png)

![Converting a recording to wav](docs/screenshots/convert.png)

None of this touches the store as you go. Every change collects in a **pending changes** bar (new items are marked **+**,
edited **~**, moved or renamed **→**), and **save version** turns them all into one new version; undo (⌘Z) or discard
at any point. Nothing is copied: renaming, moving and copying only change the version's file list, and a copy shares its
data with the original. If the line moved on while you were arranging, nothing is saved over the newer work.

![Pending changes, ready to save](docs/screenshots/files-pending.png)

You can only change the latest version of a line you may write to (editors work on a line of their own; an old version, a copy of
a line from another node and view-only access are read-only, and the page says why). Old versions always keep what you deleted.

## Uploading from the browser

On a project page, click **upload** or drag a folder, files or a `.zip` onto the page.
Nothing changes until you press **save version**:

1. Files stream to the server one at a time (multi-GB files are fine; the server's memory stays flat).
2. A summary shows what is new, changed, unchanged or removed compared with the current version.
3. Choose how it applies: **add or overwrite only these files** (default, keeps everything else) or
   **replace the whole version** (the new version is exactly what you uploaded; older versions keep the rest).
4. Add an optional message and save. The new snapshot goes on the line you are viewing.

Files of 32 MB or more upload in 8 MB pieces and resume after a dropped connection (the dialog shows
"connection problem, retrying"; the server tells the client where to continue). A `.zip` is sent in one request, so very large
zips are better unpacked first. Closing the page abandons an upload in progress; unfinished uploads expire after 12 hours.

The same rules as `stemma snapshot` apply: junk files are skipped, the folder you dropped (or the one a zip was made
from) is not part of the paths, and names that can't exist on every platform or that collide by case are listed and
block saving until you rename them. Zips may be deflate-compressed; entries that try to escape the project
(`../x`) are rejected. A version identical to the current one is refused rather than saved empty.

## Comments, plays and public links

* On a track's page, **comment here** leaves a comment at the moment that is playing; it shows as a mark on the waveform,
  and anyone who can see the project can reply (one level). A comment belongs to the file's content: a new version of the
  track starts with none, and an older version in the history keeps its own. Comments travel with a pull between nodes.
* Each file counts how many times it was played on this node, with no names kept. The file list can show it as the
  **plays** column.
* To send a track to someone with no account, choose **public link…** in the project's menu (the whole version) or on a
  file's page (that file). An owner first turns on public links for the project (they are off by default); after that,
  anyone who can edit makes and revokes links. A link always has a password (8 characters
  or more) and an expiry (1 to 365 days), shows one fixed version, and can be revoked. The visitor gets a page that plays the
  files and nothing else. The reasons are in `docs/decisions/2026-12-19-share-links.md`.

## Inviting a friend (accounts and sharing)

```sh
stemma user add sam                                      # prints a one-time invite link (valid 7 days)
stemma project share album sam --access editor           # viewer | editor | owner
stemma project members album
```

Or do both in the browser: **people** (admins) to invite, **share** on a project (owners) to grant access.
The link uses the address that reaches the most people: a public address from `public_urls`, then
your tailnet, then the wifi (only if `serve` listens beyond this computer). The browser dialog offers
the others too; `--base-url` picks one by hand. The invite link lets them choose their own password; the same mechanism resets a forgotten one
(`stemma user invite sam`, or **reset password link**).

* Projects are private to their members. Everyone, admins included, sees only the projects they own or that were shared
  with them; admins also manage people. A project has one or more **owners** (never zero), and clicking the
  lock chip next to a project's name shows who owns it and who else can see it.
* Projects made on the command line need an owner: `stemma project create album --owner alex` (the only admin is assumed
  if you leave `--owner` out; with several admins it is required).
  Projects pulled from a paired node are owned by the admins.
* Upgrading: any existing project that has no owner is handed to all current admins, so nothing becomes unreachable.
* A viewer can browse, download and preview. An editor can also upload new versions and create lines, and an owner can
  also share the project. A project someone can't see answers exactly like one that doesn't exist.
* Members can create their own projects (they own them). Forking makes you the owner of the fork.
* Every version records who made it, so the history shows `alex` and `sam` side by side.
* Editors work on a line of their own. An editor's first upload creates a line named after them (started from the line they were
  viewing); you review it and **merge…** it into `main`. Editors can merge `main` into *their own* line to catch up, but not into `main`.
* A merge compares the two lines against their last common version, file by file. It takes changes only one side made;
  a file both sides changed differently is a conflict you decide on (keep yours, take theirs, or keep both:
  theirs is added as `name (from sam).ext`). A line that hasn't changed since the other branched moves forward. The
  result is a version with two parents, so history shows exactly what was combined and never re-conflicts on the same changes.
* To reach your server from another machine use **Tailscale** (share the machine with them; no ports opened) and run
  `stemma serve --allow-remote` (add `--secure-cookies` only when the connection is HTTPS, for example through `tailscale serve`).
  Avoid exposing it directly to the internet; for a public address see [docs/hosting.md](docs/hosting.md).

### Passkeys (Touch ID, Face ID, Android, Windows Hello)

Sign in with a passkey instead of a password. On the computer running the server, passkeys work
at `http://localhost:8080` with no setup. Open the account menu next to your name, choose **passkeys**,
then **add a passkey**. Sign out and use **sign in with a passkey**.

To use passkeys from your phone or another device, the browser needs HTTPS on one stable hostname,
which a passkey is then tied to. Choosing how the node is reached (`stemma install --reach tailnet`,
`--reach public --public-url https://…`, or settings ▸ reach) sets this up: the first HTTPS
address becomes the passkey host and stays it. Doing it by hand, with Tailscale:

```sh
tailscale serve --bg 8080            # serves https://<machine>.<tailnet>.ts.net -> 127.0.0.1:8080
```

Then set the relying party in `<data_dir>/config.toml` to that name and restart `stemma serve`:

```toml
passkey_rp_id  = "macmini.your-tailnet.ts.net"
passkey_origins = ["https://macmini.your-tailnet.ts.net"]
```

Open that `https://…ts.net` address on the phone, sign in with your password once, add a passkey,
and from then on Touch ID / Face ID / the Android prompt signs you in with no username. Members can
still use their password anywhere; an admin's password stops working at any address where they
have a passkey. Lost it? `stemma user reset <name>` on the node's computer sets a new password and
removes that account's passkeys. (`passkey_rp_id` can't change later without invalidating passkeys
already registered, so pick the hostname you'll keep.)

## Signing in from another computer

A computer that isn't the server signs in once and gets its own token, which you can revoke (no browser needed):

```sh
stemma login https://files.example.com --user sam     # asks for the password; add --device "Sam's laptop" to name it
stemma whoami                                         # who am I signed in as
stemma logout                                         # forget the token and revoke it on the server
```

* The token is stored in `~/.config/stemma/credentials.toml` (mode 0600), shown nowhere, and listed (name, last used, expiry,
  never the secret) under **devices** in the web UI, where each one can be revoked on its own.
* It acts as you: same role, same project access. It lasts a year by default (`--expires-days`), and changing your password
  or being removed signs every device out.
* The client refuses plain `http://` to a host on the public internet (so your password and token never cross it in
  cleartext), with no override. LAN addresses and names (`*.local`, `*.lan`, `*.home.arpa`, `*.internal`, a name with
  no dot), loopback and Tailscale addresses are fine.
* To sync a folder, see the next section.

### Signing in with your account from another node

If you have an account on one node (say the Mac Mini) and want to use another node (say a friend's PC, or your own
Windows machine), you don't need a second password. The other node's admin turns on **sign in with this node** for
your node (sync page, under **accounts** or the node itself). Its sign-in page then offers **sign in with mac-mini**:
you sign in at your own node as usual, it asks you to confirm, and you come back signed in.

* The other node doesn't keep a password of yours. You get an account there of your own (named after you, or `you@mac-mini` if
  the name is taken), with no projects until its admin shares some.
* A session made this way lasts a day. Changing your password at home, being removed there, or the other node turning the
  option off or unlinking your node signs you out there at once.

![Your home node asks before signing you in elsewhere](docs/screenshots/signin-vouch.png)

If you set up a node of your own, you can make it your account's home: the node you joined first then signs you
in through yours, and nothing is copied either way (`docs/sync-model.md`, "Moving an account's home").

| Your new node asks before taking the account | Done: the old node now signs you in through yours |
|---|---|
| ![Confirming the move on your own node](docs/screenshots/move-vouch.png) | ![The account now signs in through your node](docs/screenshots/move-done.png) |

## Syncing a folder from your computer

Point a folder (the whole thing, or one subfolder) at a project and send it up without the web UI:

```sh
stemma login https://files.example.com --user sam
stemma link MYMusic --dir ~/Music/SCOTTY_MUSIC/MYMusic --create    # --create makes the project if it is new
stemma sync                                                        # sends what changed; run it whenever you like
stemma links                                                       # what is linked
stemma unlink MYMusic                                              # stop syncing (nothing is deleted anywhere)
```

* Each computer syncs to **its own line** (`<you>@<computer>`), so two machines never fight over `main`; you review and merge
  from the web UI. If the project's `main` already has your files, the first sync costs nothing.
* Only changes travel. Unchanged files are recognised by content (a rename doesn't send any bytes) and a hash cache makes a re-sync of a
  large folder near-instant. Big files go up in resumable pieces.
* Plain `sync` and `sync --down` are *soft*: they never delete anything on your computer or erase anything
  from the server's history. The `--hard` forms are explicit, show a preview, and only act with `--yes`:

  | | Soft (default) | Hard (`--hard`, preview unless `--yes`) |
  |---|---|---|
  | **Push** (`sync`) | what you deleted locally becomes a new version without it; older versions keep it | the same, then those files are **erased from every version on the server** (permanent; same as `stemma purge`) |
  | **Pull** (`sync --down`) | brings newer work down onto a folder with no local changes; never overwrites or deletes anything it didn't sync | makes the folder **identical** to the server's version: local edits and extra files are moved to `.stemma-trash/<time>/` inside the folder (never deleted); files the project ignores are left alone |

  A hard pull may overwrite work the server has never seen, so its preview warns about those files; they end up in the trash.
* Safety checks: a folder that suddenly has far fewer files (an unplugged drive, a wrong path) is refused unless you pass
  `--force`; a file that changes while it is being sent aborts that round; and if the line was changed on the server since your
  last sync, your work is saved on a new line (`...-diverged-<id>`) instead of overwriting theirs.
* Skipped with a warning (never renamed): symlinks, names Windows can't have, non-UTF-8 names. Junk (`.DS_Store`, `Backup/`, ...)
  is ignored. Empty folders are synced, and an empty folder removed on one side is removed on the other.
* `stemma sync --down` brings a folder up to the latest of its line, for example on a second
  computer that shares it (`stemma link PROJECT --dir ... --line <the shared line>`). It only ever applies onto a folder with
  **no unsynced changes**; otherwise it touches nothing and tells you what is different. Run `stemma sync` first to save your
  work (if the line moved meanwhile it goes on its own line, to merge in the web UI). Files are fetched and checked first, then
  swapped in one by one; it never overwrites or deletes anything that isn't exactly the version it last synced, and if it is
  interrupted, running it again finishes the job.

### Keeping an eye on folders: `stemma watch`

```sh
stemma watch                 # look at every linked folder once an hour; Ctrl-C stops it
stemma service install watch # start it at login (macOS launch agent / Windows scheduled task); `--print` shows it first
```

`stemma watch` only **looks**. It compares each folder with its node and prints a line when a folder's state is new or has
changed ("changed here, not pushed", "diverged", "the node cannot be reached"). It never sends a version and never changes a
file: pushing, bringing changes in and reconciling are things you do, in the web UI or with `stemma sync` and
`stemma reconcile`.

### Folders that drift apart: the sync screens and `stemma reconcile`

A folder follows a line on a node. When the folder has changed **and** the node has moved on, it has *diverged*. This computer
doesn't keep versions of its own (files-only mode), so what you changed is the folder as it is now; the node is the source of
truth, and a folder only shows up in the node's history when you push it.

The screens are the **projects table** of the sync page in the main web app (`#/sync`; `#/sync/folders` and `#/folders` still land there): on a node they sit in the same app, top bar and theme as
projects. On a computer with no store, `stemma serve` serves the same app with a short nav (folders and set up) and no sign-in. It
doesn't need a data directory, but one that is configured and missing is still an error:

```sh
stemma serve --bind 127.0.0.1:9000   # no data dir configured: sync-only. Prints an address with an access token to open
```

| Where each folder stands | Reconciling a diverged folder |
|---|---|
| ![The folders overview](docs/screenshots/local-overview.png) | ![The reconcile screen](docs/screenshots/local-reconcile.png) |

| Setting up a computer | The plan, before anything changes |
|---|---|
| ![Connecting and choosing what to follow](docs/screenshots/local-setup.png) | ![A plan of every file operation](docs/screenshots/local-plan.png) |

| Bringing a project into a folder | The plan while another sync of the folder runs |
|---|---|
| ![Choosing a folder and seeing what will happen before bringing a project in](docs/screenshots/local-bring.png) | ![A calm "already running" note with that sync's progress](docs/screenshots/local-plan-busy.png) |

| Applying the plan | |
|---|---|
| ![The plan page while it applies: bytes and files done, and the file being brought in](docs/screenshots/local-plan-applying.png) | |

The folders page shows which folders are followed and where each stands (in sync, changed here, node is ahead, diverged, node not reachable,
folder not found), the projects the node shares that you are not following (nothing downloads until you bring one in), and a
reconcile screen for a diverged folder: what changed here, what the node has, the files that differ with this folder's and the
node's versions side by side, and four ways forward:

* bring in theirs and merge: a three-way merge in the folder. It brings in files only the node changed and leaves files only you
  changed alone; for a file both changed you choose mine, theirs or keep both. A plan lists every file operation first.
  Anything it replaces that the node has never seen is kept in `.stemma-trash/` first. A file the node only moved or renamed is
  copied from where it already is in the folder, not downloaded again. If another sync of the folder is already running, the
  plan page says so and follows its progress, then shows the fresh plan once it ends.
* push mine alongside: send the folder to the node on a line of its own; its `main` is not touched.
* stash my changes: set your changed files aside, bring the folder to the node's newest version, reapply later.
* take theirs: make the folder match the node. Your changes are pushed to their own line first, so nothing is lost.

The same operations from the command line, as JSON (changing anything needs `--yes`; without it they preview):

```sh
stemma reconcile <folder>                                  # what changed here, what the node has, the plan
stemma reconcile <folder> --apply --choose kick.wav=both --label sam   # preview the merge
stemma reconcile <folder> --apply --choose kick.wav=both --label sam --yes
stemma reconcile <folder> --stash          # then: --reapply --yes
stemma reconcile <folder> --take-theirs --yes
```

A project's own page also shows the folder on this computer that follows it: the sync chip in the header says how it stands
("in sync", "changed here", "diverged"...), and opens to show it next to the node's version (what the node has, what changed
here, and what to do about it). The project list shows what follows what.

![A project page with the folder that follows it](docs/screenshots/project-local-folder.png)

While the node is unreachable the folder's changes are still listed, from a small cache of the last version's file list.

The folder suggested for a project not followed yet is one already named for it (in `~/Music` or your home folder), else a new
one in `~/Music`. The "choose…" button lists folders on this computer so you can pick or add one.

If you move a followed folder, the overview shows it as "folder not found": open it and choose **locate folder** to point the link at
its new place (everything the link remembered comes with it). If it was deleted, choose **stop following**; neither touches a file
on this computer or anything on the node, and the project is offered again as "not following" to bring in to a new folder.

### When a transfer is cut off

A timeout or dropped connection doesn't throw away what already moved. The folder is marked **interrupted**, says how much arrived
and why it stopped, and offers **resume**. The state survives a restart, and running the same `stemma` command again continues the transfer.

![An interrupted folder with a resume button](docs/screenshots/local-interrupted.png)

* Coming down, each finished file is kept as a checked temporary file in the folder (`*.stemma-part.tmp`), and a partial one
  continues from where it stopped. No real file is touched until everything has arrived, and a first bring-in stays listed.
* Going up, the node holds on to what it received, so resuming sends only what's missing and a big file continues from its last
  piece. A push starts over if the node restarted, or if a file it had been told about has since been deleted from the folder.

### Offline: what your computers and phone keep

So that pages open quickly and what you've seen stays browsable when the node can't be reached, Stemma keeps listings and small
previews: file trees, project and version lists, thumbnails, waveforms, covers and avatars. Audio and original files always stream
from the node. While the node answers it is still asked every time, so revoked access takes effect at once.

* A computer with no store keeps them in the system's cache folder (`~/Library/Caches/stemma`, `%LOCALAPPDATA%\stemma\cache`, or
  `~/.cache/stemma`): up to 512 MiB, per account on each node, cleared by `stemma logout`. You can always delete it.
* A browser or home-screen app on a node keeps them with a service worker, along with the app itself, and clears them when you
  sign out. This needs HTTPS or localhost, and the phone may clear it whenever it likes; see `docs/hosting.md`.

When the node stops answering, the screen fills with a sketch that says so, counts down to the next try and offers "retry now".
"browse what's kept" puts it away, and the kept pages stay open under a banner that keeps counting.

![The node can't be reached: the offline screen](docs/screenshots/offline-screen.png)


![The node can't be reached: a kept page with the banner](docs/screenshots/offline-banner.png)

Stemma never looks for updates by itself. Settings ▸ about has a button that asks github.com's release list once, when you press it.

![Settings: about, with the check for updates button](docs/screenshots/settings-about.png)

### Setup on macOS

Client setup for a Mac that syncs folders to a Stemma server (for example a Mac Mini on the same network, port 9000).

1. Install Rust: `brew install rust`. For previews on the server, also `brew install ffmpeg`.
2. Build the client with `cargo build --release`. The binary is `target/release/stemma`.
3. Sign in: `stemma login http://<mac-mini-address>:9000 --user <name> --device "<this Mac>"` and enter the password. The token is stored in `~/.config/stemma/credentials.toml`. LAN names (`*.local`) and private IPs are allowed over plain `http://`.
4. Link and sync a folder: `stemma link <project> --dir <folder> --create`, then `stemma sync`. Each Mac syncs to its own line; review and merge in the web UI.
5. Open the sync screens: `stemma serve --bind 127.0.0.1:9000` (on a computer with no store) and open the address it prints. Optionally `stemma watch` reports when a folder needs you.

On the server Mac, start with `--allow-remote` and a non-loopback `--bind` (for example `--bind 0.0.0.0:9000 --allow-remote`), and run `caffeinate -s` to keep it awake.

### Setup on Linux

Install the `.deb` (Ubuntu, Debian, Raspberry Pi OS) or the AppImage from the release, then open
**Stemma** from your applications menu (or run `stemma launch`). Stemma sets up a systemd user service
(no root) that starts when you sign in, and opens the page. There is no status icon on Linux:
`stemma status` says the same things.

To keep a node running when nobody is signed in (a Raspberry Pi in a cupboard), your user's services
must run while nobody is signed in ("linger"). Stemma turns that on when it can; when it can't, it says to run
`sudo loginctl enable-linger $USER` once. `docs/hosting.md` covers reaching it from other computers.

From source: `cargo build --release`, then `target/release/stemma install`. For previews,
`sudo apt install ffmpeg` (or your distribution's equivalent).

### Setup on Windows

The CLI, the server, the web UI, folder sync and `stemma service` work on Windows 11 (built and tested
with MSVC), including the tray icon.

1. Install the tools (one administrator prompt, for the C++ build tools):
   ```powershell
   winget install -e --id Microsoft.VisualStudio.2022.BuildTools --override "--quiet --wait --add Microsoft.VisualStudio.Workload.VCTools --includeRecommended"
   winget install -e --id Rustlang.Rustup
   winget install -e --id Gyan.FFmpeg      # optional, only for previews on a server
   ```
   Open a new terminal afterwards so `cargo` and `ffmpeg` are on `PATH`.
2. Build with `cargo build --release`. The binary is `target\release\stemma.exe`; copy it
   somewhere stable such as `%LOCALAPPDATA%\Programs\stemma` and add that folder to your `PATH`.
3. Sign in: `stemma login http://<server>:9000 --user <name> --device "<this PC>"`. On Windows the token goes into
   **Credential Manager** (look for `stemma:<server>`); `%APPDATA%\stemma\credentials.toml` keeps only the user name,
   device and expiry, and is readable by your account alone.
4. Link and sync a folder: `stemma link <project> --dir <folder> --create`, then `stemma sync`.
5. Optionally, run `stemma watch`, or `stemma service install watch` to start it at every log on (Task Scheduler), and
   `stemma service install tray` for the status icon in the notification area.

Windows specifics:

* Smart App Control (Windows 11, *Windows Security > App & browser control*) can refuse to run a `stemma.exe`
  you just built ("An Application Control policy has blocked this file"), because it is unsigned and new to
  Microsoft's reputation service. It decides per build, so one build can run and the next be blocked; `cargo test`
  then fails to start the test binaries. Either develop on a machine with Smart App Control off (a Windows security
  choice only you should make), or keep a release build that runs and install from that.
* You can pipe a password from PowerShell (`'...' | stemma init --password-stdin`). Stemma strips the invisible
  byte-order mark PowerShell adds.
* A file open in another program (a DAW playing a sample) can't be replaced on Windows. `sync --down` retries for a
  few seconds, then stops with a message naming the file; nothing is half-written, and running it again finishes.
* Folder paths match without regard to case (`C:\Music` is `c:\music`). Long paths (over 260 characters) work
  without changing any Windows setting. Symlinks and junctions are skipped with a warning, never followed.
* Running a server on Windows (NTFS, fixed drive letters, start at log on): see `docs/hosting.md`, section 1b.

## Checking sync state: `stemma status` and the tray

```
stemma status             # this computer's server and each linked folder; offline, read-only
stemma status --remote    # also asks the server and scans folders: pending / behind / diverged / offline
stemma status --json      # the same, for scripts
stemma tray               # status icon (macOS menu bar, Windows notification area): the stemma mark, with a corner glyph when something needs a sync, needs you, is syncing or is unknown; a menu of folders, "Open sync"
stemma service install tray   # open the tray at login
```

The tray only shows what `stemma status --json --remote` reports (checked every 15 minutes, or "Check now") and opens the sync
screens; it never changes a folder. It notifies only for a conflict (changed here and on the server), an error, or a missing server
drive. On Windows, notifications are ordinary Windows toasts, and Windows 11 first puts a new icon behind the ^
in the taskbar (pin it under *Settings > Personalization > Taskbar > Other system tray icons*); Quit from its menu
stays quit until the next log on. The tray is not available on Linux yet (`stemma status` is).

## Pairing nodes and pulling from a friend

```
# on the node that has the work (it must be reachable by the other, e.g. over Tailscale)
stemma peer invite                      # prints a one-time code, valid 15 minutes
stemma peer allow bob album             # after bob has paired: nothing is shared until you say so

# on the node that wants a copy
stemma peer add https://their.node --code <code> --as bob --name alice
stemma peer pull alice                  # copies history; their lines appear as main@alice
stemma peer sync alice --ff             # pull, then move forward your lines that are only behind
stemma peer status                      # where each copied line stands (works offline)
```

A pull only adds. Your own lines are never moved or overwritten: their `main` shows up as `main@alice` next to yours,
and when both of you have added versions they are two heads. The project page shows an `@alice` banner on a
copied line with the safe next step (move forward, merge, or make a line from it) and a **sync now** button. Pairing
is one-directional in what it enables: the node that ran `peer add` knows the other's address. Add `--my-url <your address>`
when linking if the other side should be able to reach you as well (the nodes section of the sync page has a field for it).

## Storage and the limit

`stemma storage` (and the **storage** tab of settings in the web UI) shows what the store takes and what is left (example output):

```
Store: 126.4 GB of 500 GB limit (25% used)
Drive: 612 GB free of 1.0 TB
Project                               Total  Only here     Shared
Night Drive                          41.2 GB    18.0 GB    23.2 GB
Field Recordings                      9.8 GB     9.8 GB        0 B
```

Chunks are shared between versions, lines and copies from other nodes, so a project's size is not a plain sum:
**only here** is what deleting the project would free, **shared** is data a copy from another node also uses. Sizes use
drive units (1 GB = 1,000,000,000 bytes).

A new store gets a **500 GB limit** (change it on the storage tab of settings, or `stemma storage --limit 750GB`, or
`--limit none`; an older store has no limit until you set one). The limit only decides what *new* data is accepted:
an upload, a fetch or a push that would pass it is refused **before anything is written**, with the numbers in the
message. Nothing already stored is ever removed because of it. Stemma also keeps 1 GiB of the drive free
no matter what, so the database and previews are never starved. A local `stemma snapshot` is your own act and is not
refused; it prints a warning if the store ends up over its limit. Add `--within-limit` to have it refuse instead,
before writing anything (it reads the folder twice to count only what is new).

![Over the storage limit](docs/screenshots/storage-over-limit.png)

## Nodes: fetch and push

The **nodes** section of the sync page (admins) links to other Stemma nodes and runs the exchanges. **Nothing syncs by itself:** every
transfer is a button press that moves whole versions (snapshots), so you always know what moved and when. (`stemma watch`
only looks at your folders; it never sends anything either.)

* To link a node, *create an invite code* on one node and enter its address and the code on the other. Give your own
  address when linking if the other node should be able to reach you too; leave it out for a laptop behind a router
  (it can still push to you). Compare the fingerprints both sides show.
* Directions are per project and per node. For each of your projects: may this node **fetch** it from you (↓), may it
  **push** into it (↑). The other half, what *you* may do on *them*, is read live from the node.
* Press **fetch** to ask every linked node what it has that you don't: new versions, new lines, about how many bytes. The check only
  looks. Nothing downloads until you press *download*, and the download refuses up front if it won't fit under your limit.
  Fetched lines arrive as copies named `line@node`; yours never move.
* To push, on a project's page or under the node, pick a node that accepts pushes and the lines to send, preview
  ("3 versions, about 1.2 MB"), send. They arrive on the other node as `line@you`. Its own lines never move; the people
  there merge with the normal merge dialog. The other node must have the project already (matched by its `uid`, from an
  earlier fetch) and must have allowed pushes for it.
* The same from the command line: `stemma peer check|pull|push <node> ... [--dry-run] [--json]`,
  `stemma peer allow-push|deny-push <node> <project>`. `stemma peer signin <node> on|off` lets a node's people sign
  in here, and `stemma peer address <node> <url>` changes where it is reached. See `docs/sync.md`.

| Fetching from a node | Pushing a project | On a phone |
|---|---|---|
| ![Fetching from a linked node](docs/screenshots/nodes-fetch.png) | ![The push dialog](docs/screenshots/push-dialog.png) | ![The Nodes page at phone width](docs/screenshots/nodes-phone.png) |

### The sync page

The sync page itself is ordered by urgency: a **map** (this computer, the node, the nodes linked to it, and what waits on each
link), **needs you** (folders and lines that wait for a decision), **safe moves**, then one **projects table** with each
project's folder here and where it stands on every linked node (more than four linked nodes fold into one column). Every state
is a word and a glyph, so colour is never the only signal.

**Safe moves** is the batch: the pushes and bring-ins that lose nothing, shown as one plan and run only as planned. A diverged
folder is never in it, and neither is a bring-in that would delete files or ask a question; those are listed as left out, with
why. If a folder changed since the plan was shown, running it is refused and the new plan is shown instead.

![Safe moves: the plan, before anything runs](docs/screenshots/sync-safe-moves.png)

### Setup

Every setting about computers and nodes is on its own screen, **setup** (`#/sync/setup`), a rail of plain sections that each show
what they are set to now: **this computer** (hosting a node or syncing folders only, and which node its folders use), **reach**
(who can reach this node: only this computer, your tailnet, or a public address), **nodes** (the nodes you exchange versions
with) and **accounts** (who this computer is signed in as, which projects it lists, and which nodes may sign people in here).
The old addresses (`#/sync/nodes`, `#/sync/reach`, ...) open it at that section.

![The setup screen](docs/screenshots/sync-settings.png)

## Running the server

```sh
caffeinate -s stemma serve          # keep a Mac Mini awake while serving
```

* Binds `127.0.0.1:8080` by default. A non-loopback address requires `--allow-remote` and prints a warning.
* The app speaks plain HTTP. For access from other machines use **Tailscale** (recommended) or put a
  TLS-terminating reverse proxy in front; then pass `--secure-cookies` (or send `X-Forwarded-Proto: https`).
* `serve` and `gc` take an exclusive lock on `LOCK`, so they can't run at the same time.
  `snapshot`, `fork`, `checkout`, `verify` work while the server is up.
* Sign-in attempts are rate limited (5 failures in 5 minutes per address and per user name).

## Operating notes (Mac Mini + external drive)

* Format the drive **APFS** (or Mac OS Extended); avoid exFAT/FAT for the store.
* A single drive is a single point of failure. Run `stemma backup --to <second drive folder>` regularly (it is
  incremental and checks every object); copy that folder offsite if you like. Previews regenerate and are not backed up.
* To start the server when you sign in: `stemma service install serve` (see docs/hosting.md).
* Previews are a cache and can grow; `stemma previews prune --max-mb N` trims the oldest (dry run unless `--delete`).

## Known limits

* DAW projects that reference samples by absolute path will not relink on another machine (see docs/spec.md §9).
* On Windows the executable bit doesn't exist: a file keeps the bit it had in the previous version while its
  content is unchanged, and new files are saved as not executable.
* `stemma sync --down` follows the folder's own line only.
* Comments are for audio files only, and a public share link always has a password and an expiry.
* Nodes exchange work only when someone presses fetch or push; nothing syncs between them automatically. The `stemma sync` above is
  a computer talking to one server, not node-to-node.
