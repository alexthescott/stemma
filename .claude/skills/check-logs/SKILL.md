---
name: check-logs
description: Scan the Stemma service logs (serve, watch, tray) for errors, panics, repeated warnings and crash loops, then summarize and diagnose. Use for "check the logs", "anything wrong with the server", "what went wrong", or after a redeploy.
---

# Check Stemma logs

Logs live in `~/Library/Logs/stemma-{serve,watch,tray}.log` (launchd sends stdout and stderr there). A log over 5 MB is moved to `<log>.1` when its service starts, so look there too for older history.

## The line format (`src/logging.rs`)

```
2026-11-11T19:45:02-08:00 WARN [sync] a plan preview refused: another sync of this folder is already running (bringing in the node's version, started 19:44:58 by `stemma serve`, process 57784)
<local time with offset>  <LEVEL> [<component>] <message>
```

- Levels: `ERROR` (something failed), `WARN` (refused or degraded), `INFO` (startup, jobs starting and finishing, slow requests), `DEBUG` (only with `STEMMA_LOG=debug`).
- Components: `serve`, `http` (one line per refused, failed or slow request: `METHOD /route/{pattern} → status in Nms: reason`), `job` (sync-screen jobs), `nodes`, `peer`, `sync` (folder locks), `watch`, `store`, `preview`, `passkey`, `tray`, `api` (internal errors), `log`.
- Times are local, with the offset, so they line up with what the owner saw on screen.
- Lines from older binaries have no timestamp (`Stemma listening on ...`, `warning: ...`, `[03:42:41] ...` in UTC). Say so if the window you're reading is mostly old-format.

## Steps

1. Service state: `launchctl list | grep app.stemma` (a `-` PID or non-zero exit status in the 1st/2nd column means crashed or not running) and `test -d /Volumes/Stemma/stemma`.
2. If the owner names a time ("at 7:45 something went wrong"), read the lines around it first:
   `grep -n '^2026-11-11T19:4' <log>` (adjust the prefix), across all three logs, and line up the events.
3. Otherwise look at recent signal, not the whole file:
   `tail -n 400 <log> | grep -nE ' (ERROR|WARN) |panic|panicked'`
   and crash loops: many `[serve] ... listening on` lines close together.
4. Group repeated lines and count them instead of pasting duplicates. 401s and missing pages are not logged by design; a spike of `http ... → 429` means someone is guessing passwords.
5. For each real problem: name the likely cause, point to the code (`file:line` via grep of the component or message), and say whether it needs a fix. A `sync` refusal names the holder (what, when, which process): check that process's log for the same time. Offer the fix; do not change code or restart services unless asked.
6. If the logs can't explain what happened, say what line was missing and where it would go: that's a gap in `src/logging.rs` usage worth fixing.
7. If everything is clean, say so in one line with the time range checked.

The sandbox may block `lsof` and connections to localhost; ask the owner to run `! curl ...` or `! lsof ...` rather than guessing.

## Windows

Logs are `%LOCALAPPDATA%\stemma\logs\stemma-{serve,watch,tray}.log` (moved to `.old` past 10 MB by the
`stemma service run` supervisor, which also adds its own `[service]` lines when it restarts an agent). Service
state: `stemma service status` and `schtasks /Query /FO LIST /TN \Stemma\serve`. Line format and the steps are the
same as above.
