---
name: redeploy
description: Rebuild the release binary, install it to ~/.local/bin, and restart the Stemma launchd services (serve/watch/tray) on this Mac. Use for "rebuild and re-serve", "re-serve our instance", "migrate and re-serve" (e.g. after a git pull).
---

# Redeploy the local Stemma instance

The live instance is run by launchd (`app.stemma.serve`, `app.stemma.watch`, `app.stemma.tray`), using the binary at `~/.local/bin/stemma` and the store at `/Volumes/Stemma/stemma`. Never start a second `stemma serve` by hand; it fights the LOCK file.

1. Check the store drive is mounted: `test -d /Volumes/Stemma/stemma`. If not, stop and tell the user (launchd will keep retrying on its own).
2. Build (rustup is not on the default PATH):
   `export PATH=/opt/homebrew/opt/rustup/bin:$PATH; cargo build --release 2>&1 | tail -5`
   Stop if the build fails and show the errors.
3. Install atomically (never copy over a running binary):
   `cp target/release/stemma ~/.local/bin/stemma.new && mv ~/.local/bin/stemma.new ~/.local/bin/stemma`
4. Restart: `U=$(id -u); for s in serve watch tray; do launchctl kickstart -k gui/$U/app.stemma.$s; done`
5. Verify (wait ~4s): `curl -fsS -o /dev/null -w '%{http_code}\n' http://127.0.0.1:9000/` should print 200 or 302, and `tail -n 20 ~/Library/Logs/stemma-serve.log` should show no ERROR/panic. Schema migrations run automatically on start, so a "migrate" request needs nothing extra; confirm the log shows the migration line, if any.
6. Report: build result, HTTP status, and any warnings from the log. Do not commit or push unless asked.
