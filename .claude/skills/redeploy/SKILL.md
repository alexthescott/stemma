---
name: redeploy
description: Rebuild the release binary, install it, and restart whichever Stemma services exist on this computer (launchd on the Mac, Task Scheduler on Windows). Works on a machine with a store (full node) or without one (sync-only client). Use for "rebuild and re-serve", "re-serve our instance", "migrate and re-serve" (e.g. after a git pull).
---

# Redeploy the local Stemma instance

`tools/redeploy.py` does the whole thing on macOS and Windows (standard library only):

```sh
python3 tools/redeploy.py --dry-run   # detect the mode, services and port; change nothing
python3 tools/redeploy.py             # build, install, restart, verify, report
python3 tools/redeploy.py --json      # the report as JSON
```

(On this Mac, cargo is not on the default PATH: `export PATH=/opt/homebrew/opt/rustup/bin:$PATH` first.)

What it does, so you can read its report:

- **Detect:** store mode (the drive at `/Volumes/Stemma/stemma`, or on Windows a remembered `data_dir`) or client mode (sync-only; **not a failure**, never create a store or pass a data dir). Only services that exist are restarted: plists in `~/Library/LaunchAgents/app.stemma.{serve,watch,tray}.plist`, or the `\Stemma\` tasks. The port comes from the plist's `--bind` or `stemma service status`, never hard-coded.
- **Build:** `cargo build --release`. On failure it stops and shows the last errors. On Windows, "os error 4551" means Smart App Control blocked a build script: say so and stop; turning it off is the owner's decision.
- **Install:** Mac: copy to `~/.local/bin/stemma.new`, then atomic rename (never copy over the running binary), then `launchctl kickstart -k` per service. A service launchd then refuses for its code signature (`OS_REASON_CODESIGNING`: it pinned the old binary; `serve` escapes this by starting through `caffeinate`) is unloaded and loaded again with `bootout` + `bootstrap`, as `stemma service install` does; the report lists it under `reloaded_for_code_signature`. Windows: `target\release\stemma.exe install` (copies itself, re-registers and restarts `serve` and `tray`), and `stemma service install watch` if `watch` was installed.
- **Verify (after ~4s):** HTTP on the port must be 200, 302 or 401 (401 is the login wall in client mode); ERROR/panic lines written to the service logs since the restart; the startup line (`listening on`, or "sync only" in client mode); no service left without a PID.

Exit status is 0 only when all of that passed. Never run a second `stemma serve` by hand; it fights the LOCK file or the running service's port. It never edits a plist or config, and never commits or pushes.

## Your part

- Relay the report: mode, build result, restarted or skipped services (no `watch` plist on this Mac is expected), HTTP status, log problems.
- Failures that need a person: in store mode the drive vanished between detect and verify (launchd keeps retrying; the user re-plugs it and re-runs `/redeploy`); in client mode a serve plist that points at a store that does not exist here (report it, do not edit it without asking).
- On a log problem, run `python3 tools/check_logs.py` for the diagnosis.

## Notes

- Schema migrations run automatically on start (store mode), so "migrate and re-serve" needs nothing extra.
- Client mode does not auto-switch if a drive is plugged in later. The serve plist has no data dir, so it stays sync-only until the plist or `STEMMA_DATA_DIR` / config `data_dir` is changed.
- `tools/build-install.sh` / `build-install.ps1` are for someone installing from source for the first time (they can install Rust). This skill is for the owner's already-installed instance.
