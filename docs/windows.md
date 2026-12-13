# Windows: building and handing off the installer

How the Windows package is made, what is inside it, and what a person checks by hand before a release.
What it does once installed is in [install.md](install.md); the release steps in [release.md](release.md).

## What is inside stemma.exe

`build.rs` (Windows builds only) embeds three things, so Explorer, the taskbar, Task Manager and
SmartScreen show "Stemma" and not an anonymous program:

- the icon (`packaging/windows/stemma.ico`, 16 to 256 px);
- the Details tab: product, description, version (from `Cargo.toml`), publisher, licence;
- `packaging/windows/stemma.manifest`: runs as the person who opened it (never asks for administrator),
  Windows 10 and 11, UTF-8 as the code page, paths longer than 260 characters, per-monitor DPI.

The manifest goes in through the linker (`/MANIFEST:EMBED`, `/MANIFESTINPUT`), not as a resource.

## Build the setup program on this computer

1. Install Inno Setup 6 or 7: `winget install JRSoftware.InnoSetup`.
2. Get an ffmpeg folder holding `ffmpeg.exe`, `ffprobe.exe` and `LICENSE.ffmpeg.txt`. A release uses the
   LGPL build from `packaging/ffmpeg/build.sh` (the release workflow's `ffmpeg` job makes it). Any
   ffmpeg will do for a try-out, but never hand out one built with `--enable-gpl`.
3. Run:

   ```powershell
   packaging\windows\make-installer.ps1 -FfmpegDir C:\path\to\ffmpeg
   ```

   It builds `stemma.exe`, stages the payload (program, ffmpeg, licences) in `dist\stemma`, runs
   `packaging\windows\stemma.iss` and prints the file and its SHA-256:
   `dist\stemma-<version>-windows-<arch>-setup.exe`. `-Arch aarch64` builds for Windows on Arm (needs
   the Visual Studio ARM64 tools); `-Version` overrides `Cargo.toml`'s; `-Payload <folder>` packages a
   folder you assembled. `dist\THIRD_PARTY_LICENSES.txt` (from `cargo about`) is included when present.

The release workflow runs the same script on a Windows runner, so what you build here is what ships.

## What the installer does

Per person, no administrator: into `%LOCALAPPDATA%\Programs\stemma`, a Start menu entry that runs
`stemma launch` (with the app identity `app.stemma`, which names the tray's notifications), a licence
page, then "Open Stemma". Installing over a running copy stops it first. Uninstalling (Settings ▸ Apps)
runs `stemma uninstall --all --yes`: it removes the program, background parts, settings, cache and
logs, and never a store or a synced folder.

It is unsigned. SmartScreen says "Windows protected your PC": **More info ▸ Run anyway**
(README, "Installing an unsigned app"). Smart App Control can refuse it outright; the portable `.zip`
is the way round.

## Hand-off check (Windows 11, a clean user or VM, throwaway data only, never the live store)

- [ ] SmartScreen path matches the README; the licence page shows; no administrator prompt.
- [ ] Start menu: **Stemma** with the icon; opening it brings up the page (setup on a new computer).
- [x] Right-click `stemma.exe` ▸ Properties ▸ Details: Stemma, the version, AGPL-3.0-only (read back from
      the release build 2026-12-13; icon present; the setup builds with `make-installer.ps1`, unsigned).
- [ ] Task Manager and the tray show the Stemma icon; a tray notification says "Stemma", not
      "Windows PowerShell".
- [ ] A song uploaded to a store on a USB stick draws its waveform (the bundled ffmpeg).
- [~] Setup run again over it (same version, then a newer one): no "file in use" error, settings kept.
      Same version, over a running install, silent: done 2026-12-13 (exit 0, services back, settings and store
      untouched, `verify` OK). A newer version, and the interactive run, are still open.
- [ ] Settings ▸ Apps ▸ Uninstall: the Start entry and background parts go, the store stays.
- [ ] Unplug the store's USB stick while Stemma runs: the page says the drive is not connected, and
      serving resumes when it is back (the automated test for this cannot run on Windows).
- [ ] Windows Firewall, if the node is shared: allow **Private networks** only.

## Not done

- No code signing (a certificate costs money per year); no `.msi` (the `.exe` setup does the same job
  for one person, and group policy deployment is not a need yet).
- The installer has not been run end to end on a second computer by the author; the checklist above is
  that run.
