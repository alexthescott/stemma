# Making a release

The steps, in order, for every release. Nothing is public until the last one. What the packages hold
and do is in [install.md](install.md).

## Before

1. **Formats.** If anything in `docs/spec.md` §4 or §5, `docs/encoding.md` or the database schema
   changed since the last release, the owner has read the change. A store written by this release must
   open in every later one; a migration is append-only (`src/db/mod.rs`).
2. **Version.** Set `version` in `Cargo.toml`, and in `CHANGELOG.md` turn `## <version> (unreleased)`
   into `## <version> (<date>)`. The release notes are that section, so write it for the people who
   will read it: what changed for them, and the known issues.
3. **Checks**, all green on this machine:
   - `tools/regress.sh --full --slow`
   - `cargo audit` and `cargo deny check licenses`
   - `/exposure-check` (local, tailnet and public)
   - `/screenshots`, so the README matches what ships
4. **The upgrade test** (below), from the previous release to this one.

## Building

5. Start **Actions ▸ Release ▸ Run workflow** with the version (or
   `gh workflow run release.yml -f version=<version>`). It runs the whole CI battery on Linux, macOS
   and Windows first; then builds ffmpeg (cached between releases), the license notice, and every
   package; then makes a **draft** release with `SHA256SUMS` and notes from the changelog.
   The Linux arm64 ffmpeg builds on a `ubuntu-24.04-arm` runner, which a private repository may not
   have; the job then waits for one.

## Trying the packages by hand

6. On a clean computer or VM of each kind, with throwaway data only, never the live store:
   - **macOS 15 or later:** open the `.dmg`, drag Stemma to Applications, open it, go through
     **Open Anyway**. The page opens. Set up a store on a USB stick (APFS), upload a song: its
     waveform draws (the bundled ffmpeg). Eject the stick: the page says the drive is not connected.
     Plug it back in under another name (rename it in Finder first): the store is found again. Quit
     from the menu bar icon, open Stemma again: it comes back. `~/.local/bin/stemma uninstall --all`
     lists what it would remove and keeps the store.
   - **Windows 11:** (the full checklist is in [windows.md](windows.md)) the setup `.exe` through SmartScreen; Stemma opens from the Start menu; the
     tray's notifications say "Stemma", not "Windows PowerShell"; the same drive steps with a drive
     letter change; uninstall from Settings ▸ Apps keeps the store.
   - **Ubuntu 24.04:** `sudo apt install ./stemma-*.deb`, open Stemma from the menu; the page
     opens; `systemctl --user status stemma-serve` is running; it still runs after logging out and
     back in. The AppImage on a second machine (or after `apt remove`) does the same.
   - **Two nodes:** pair the Mac and the Windows node, sign in on one with an account of the other,
     push a project both ways, unpair from one side: the other says it was unpaired.
7. Publish the draft.

## The upgrade test

Before every release from the second on: install the previous release, make a store with a few
projects, versions, a passkey and a paired node, then install the new one and open it.

- The server starts, and the log says which migrations ran.
- `meta.db.pre-v<N>` sits beside `meta.db` (the copy taken before migrating).
- `stemma verify` passes, including the database check.
- Signing in, playing, uploading, pulling and pushing all work, and the passkey still signs in.
- On macOS, the "removable volume" question comes once and the server waits for it (install.md).
