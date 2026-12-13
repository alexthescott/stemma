# Installing Stemma

What each release package holds, what opening Stemma does, and how it comes off again. For running a
node (reach, public addresses, the drive), see [hosting.md](hosting.md).

## The packages

Every release (`.github/workflows/release.yml`, started by hand, published by hand after
[release.md](release.md)) carries the same program in these forms:

| download | for | holds |
|---|---|---|
| `stemma-<v>-macos-universal.dmg` | Mac, Apple Silicon and Intel | `Stemma.app` (the program and its ffmpeg in `Contents/MacOS`) and a note on opening an unsigned app |
| `stemma-<v>-windows-<arch>-setup.exe` | Windows 10 and 11 | a per-person installer (no administrator) into `%LOCALAPPDATA%\Programs\stemma`, with a Start menu entry |
| `stemma-<v>-linux-<arch>.deb` | Ubuntu, Debian, Raspberry Pi OS | `/usr/bin/stemma`, its ffmpeg in `/usr/lib/stemma`, a menu entry |
| `stemma-<v>-linux-<arch>.AppImage` | other Linux | the same, in one file |
| `.tar.gz` / `.zip` | scripts, `install.sh` / `install.ps1` | the program, its ffmpeg and the licenses |

Each has its own ffmpeg and ffprobe (for waveforms, audio previews and thumbnails): LGPL builds made
from FFmpeg's own source by `packaging/ffmpeg/build.sh`, pinned by hash. Stemma uses the copy beside
it first, then one on `PATH`, then the usual package-manager folders (`src/preview/ffmpeg.rs`).

None of them is signed: signing needs a paid Apple Developer ID and a Windows code-signing
certificate. The README's "Installing an unsigned app" says what macOS and Windows ask, and
`SHA256SUMS` on the release page lets anyone check a download.

Linux has no status icon (it is macOS and Windows only); everything else is the same.

## What opening Stemma does

Opening the app, the Start menu entry, the Linux menu entry or the AppImage runs `stemma launch`
(the `.app` runs it when started with no command; typed in a terminal, `stemma` with no command only
prints help):

1. If the installed copy (`~/.local/bin/stemma`, or `%LOCALAPPDATA%\Programs\stemma\stemma.exe`)
   did not come from this one, or a background part is missing or stopped, it does
   what `stemma install` does: copies itself and its ffmpeg there and starts the background parts
   at login. Settings chosen earlier (host or client, reach, port) are kept.
   Installing notes, in `stemma.source` beside the copy, the hash of the program it came from and
   of what it became: comparing the two programs is not enough, because macOS signs the copy again
   (below).
2. It waits up to 20 seconds for the page to answer, then opens it in the browser. On a new
   computer that page is the setup.

So an update is: install the new package, then open Stemma. The services always run the installed
copy, never the one in the disk image, the AppImage or `Downloads`, so ejecting or deleting those
is safe.

When something fails, it says so in a window (there is no terminal to read): a dialog on macOS, a
message box on Windows, `zenity` on Linux where it is installed.

On macOS, the installed copy has the download mark ("quarantine") taken off and is signed again,
ad hoc, on its own: the person already chose to open the app, and the app's signature covers the
program only inside the bundle.

### macOS asks about the drive after each update

A store on an external drive makes macOS ask whether Stemma may use files on a removable volume.
macOS remembers the answer per build of an unsigned program, so it asks again after every update,
and the server waits until someone answers. The note in the disk image and the release notes say
so.

## Removing it

`stemma uninstall` stops and removes the background parts and leaves the program and its settings.
`stemma uninstall --all` lists what else it would remove: the program and its ffmpeg, this
computer's settings (sign-ins and linked-folder records), cache and logs. With `--yes` it removes
them. A store is never removed, even one kept inside those folders (`src/cli/install_cmds.rs`,
`remove_keeping_stores`, tested), and synced folders are never touched.

The Windows uninstaller runs `stemma uninstall --all --yes`. On a Mac, move `Stemma.app` to the
Trash afterwards; with the `.deb`, `sudo apt remove stemma`.
