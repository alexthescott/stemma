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

## Hand-off check (Windows 11, a fresh user or VM, throwaway data only, never the live store)

- [ ] SmartScreen path matches the README; the licence page shows; no administrator prompt.
- [ ] Start menu: **Stemma** with the icon; opening it brings up the page (setup on a new computer).
- [x] Right-click `stemma.exe` ▸ Properties ▸ Details: Stemma, the version, AGPL-3.0-only (read back from
      the release build 2026-12-13; icon present; the setup builds with `make-installer.ps1`, unsigned).
- [~] Task Manager and the tray show the Stemma icon; a tray notification says "Stemma", not
      "Windows PowerShell".
      2026-12-14, on the author's install: `Get-StartApps` lists **Stemma** as `app.stemma`, and the
      notification history (`wpndatabase.db`) files the tray's toasts under `app.stemma` with the title
      "Stemma". The icons in Task Manager and the notification area are still to be looked at by eye.
- [~] A song uploaded to a store on a USB stick draws its waveform (the bundled ffmpeg).
      2026-12-13: the staged payload, run from a scratch folder against a throwaway store, made a waveform
      from a WAV (the waveform kind is off by default; switch it on in settings). Not tried on a USB stick.
- [~] Setup run again over it (same version, then a newer one): no "file in use" error, settings kept.
      Same version, over a running install, silent: done 2026-12-13 (exit 0, services back, settings and store
      untouched, `verify` OK). A newer version, and the interactive run, are still open.
- [~] Convert to mp3 works with the bundled ffmpeg: right-click a WAV (or a video) ▸ **Convert to mp3…**
      finishes, downloads and plays. The Windows ffmpeg is cross-built with LAME 3.100 (whose 2017
      configure scripts are the risk); the release workflow checks the encoder is present, not that it
      runs. `ffmpeg -hide_banner -encoders | findstr libmp3lame` beside `stemma.exe` is the quick look.
      2026-12-19, Windows 11: stemma's own mp3 arguments run against the installed ffmpeg (gyan.dev, GPL) gave a
      320 kbps, 44.1 kHz mp3 that ffprobe reads back; the wav convert passes the headless UI check. Not tried with the
      release's LGPL cross-build, or by clicking through the dialog to mp3.
- [ ] Settings ▸ Apps ▸ Uninstall: the Start entry and background parts go, the store stays.
- [~] Unplug the store's USB stick while Stemma runs: the page says the drive is not connected, and
      serving resumes when it is back. Automated on Windows since 2026-12-14
      (`a_server_whose_drive_letter_goes_away_waits_for_it_and_serves_again`: the store is on a `subst`
      letter that is taken away and given back). A real stick pulled out is still to be tried.
- [x] The window (tray's **Open Stemma**, `stemma window --stdin`, WebView2): `window::the_window_runs_the_passkey_step_in_the_browser_and_closes_with_the_tray`
      runs on Windows since 2026-12-19 (ignored by default: `cargo test --test it window -- --ignored`; needs a desktop session).
- [ ] Windows Firewall, if the node is shared: allow **Private networks** only.

## Not done

- No code signing (a certificate costs money per year); no `.msi` (the `.exe` setup does the same job
  for one person, and group policy deployment is not a need yet).
- The installer has not been run end to end on a second computer by the author; the checklist above is
  that run.
