---
name: redeploy
description: Rebuild the release binary, install it to ~/.local/bin, and restart whichever Stemma launchd services exist on this Mac. Works on a machine with a store (full node) or without one (sync-only client). Use for "rebuild and re-serve", "re-serve our instance", "migrate and re-serve" (e.g. after a git pull).
---

# Redeploy the local Stemma instance

Stemma on this Mac runs under launchd. Which services exist depends on the machine, so detect first, never assume.

- Binary: `~/.local/bin/stemma`
- Services: `app.stemma.serve`, `app.stemma.watch`, `app.stemma.tray`. Only restart the ones whose plist exists in `~/Library/LaunchAgents/`.
- Never start a second `stemma serve` by hand; it fights the LOCK file or the running service's port.

## 0. Detect the mode (do not stop early)

```sh
STORE=/Volumes/Stemma/stemma
if test -d "$STORE"; then MODE=store; else MODE=client; fi
ls ~/Library/LaunchAgents/app.stemma.*.plist
```

- `store`: this machine has the drive. `serve` must use the store; if it is missing, that is an error (see step 5).
- `client`: no drive attached. This is **not** a failure. `stemma serve` with no data dir runs sync-only ("Stemma (sync only, no store on this computer)"). Redeploy as normal, then check the log for that line instead of store lines. Do not create a store, and do not pass a data dir.

Read the serve port from the plist (`ProgramArguments`, `--bind`), do not hard-code it. Current value on this Mac is `127.0.0.1:8080`. The port 9000 in older notes is stale.

## 1. Build (rustup is not on the default PATH)

```sh
export PATH=/opt/homebrew/opt/rustup/bin:$PATH; cargo build --release 2>&1 | tail -5
```

Stop if the build fails and show the errors. Build is the same in both modes.

## 2. Install atomically (never copy over a running binary)

```sh
cp target/release/stemma ~/.local/bin/stemma.new && mv ~/.local/bin/stemma.new ~/.local/bin/stemma
```

## 3. Restart the services that exist

```sh
U=$(id -u)
for s in serve watch tray; do
  if test -f ~/Library/LaunchAgents/app.stemma.$s.plist; then
    launchctl kickstart -k gui/$U/app.stemma.$s
  else
    echo "skip $s (no plist on this machine)"
  fi
done
```

On this Mac there is no `watch` plist, so it is skipped. That is expected.

## 4. Verify (wait ~4s)

- HTTP: `curl -sS -o /dev/null -w '%{http_code}\n' http://127.0.0.1:<port>/`. Healthy codes are `200`, `302`, or `401` (401 is the login wall in client mode, which is normal). Anything else, or connection refused, is a failure.
- Log: `tail -n 20 ~/Library/Logs/stemma-serve.log`. Look for ERROR/panic. In `store` mode, look for the migration line if any. In `client` mode, look for the "sync only" line.
- Tray: `launchctl list | grep stemma` should show a PID for each service that has a plist.

## 5. Failure handling

- `store` mode and the drive vanished between steps 0 and 4: report it. launchd keeps retrying; the user needs to re-plug the drive, then re-run `/redeploy`.
- `client` mode with a store-mode plist: the serve plist points at a store that does not exist here. Report it. Do not edit the plist without asking.

## 6. Report

Give: mode (store or client), build result, which services were restarted or skipped, HTTP status, and any warnings or errors from the logs. Do not commit or push unless asked.

## Notes

- Schema migrations run automatically on start (store mode), so "migrate and re-serve" needs nothing extra.
- Client mode does not auto-switch if a drive is plugged in later. The serve plist has no data dir, so it stays sync-only until the plist or `STEMMA_DATA_DIR` / config `data_dir` is changed.
