---
name: check-logs
description: Scan the Stemma service logs (serve, watch, tray) for errors, panics, repeated warnings and crash loops, then summarize and diagnose. Use for "check the logs", "anything wrong with the server", or after a redeploy.
---

# Check Stemma logs

Logs live in `~/Library/Logs/stemma-{serve,watch,tray}.log` (tracing output; launchd captures stdout+stderr).

1. Service state: `launchctl list | grep app.stemma` (a non-zero or `-` PID/exit status in the 1st/2nd column means crashed or not running) and `test -d /Volumes/Stemma/stemma`.
2. For each log, look at recent signal, not the whole file:
   `tail -n 300 <log> | grep -nE 'ERROR|WARN|panic|thread .* panicked|refus|failed|timed out|Too many open'`
   Also check for crash loops: many startup lines ("listening on") in a short window.
3. Group repeated lines and count them instead of pasting duplicates. Ignore expected noise (e.g. 401s from logged-out clients) but mention if they spike.
4. For each real problem: name the likely cause, point to the code (`file:line` via grep), and say whether it needs a fix. Offer the fix; do not change code or restart services unless asked.
5. If everything is clean, say so in one line with the time range checked.
