# Hosting Stemma

Stemma is one binary plus a data directory. There are three ways people run it, and one way people
use it without running anything.

| You are | Setup | Reach it from |
|---|---|---|
| At home, one machine (Mac Mini) | `stemma serve`, data on an external drive | the same Wi-Fi |
| Sharing with friends, no public server | the same, plus **Tailscale** | friends you add to your tailnet |
| Wanting a public address | a small VPS with **Docker Compose + Caddy** | anyone with the link and an account |
| A friend of the host | nothing: open an invite link in a browser | wherever the host is reachable |

Stemma never phones home, never needs an outside service, and does not do TLS itself: HTTPS comes
from Caddy (or Tailscale) in front of it.

## 1. At home (Mac Mini)

```sh
stemma init --data-dir /Volumes/<Drive>/stemma           # once; sets the admin password
caffeinate -s stemma serve --data-dir /Volumes/<Drive>/stemma
```

* Default bind is `127.0.0.1:8080`, which only this machine can reach.
* To use it from other devices on your Wi-Fi: add `--bind 0.0.0.0:8080 --allow-remote`, then open
  `http://<machine>.local:8080` (macOS shares its name over Bonjour). This is plain HTTP on your LAN:
  fine at home, **not** across the internet. Do **not** add `--secure-cookies` here; browsers drop
  `Secure` cookies on plain HTTP and login would silently fail.
* Format the drive APFS. Do not use exFAT/FAT for the store.

### Start at login

```sh
stemma service install serve --data-dir /Volumes/<Drive>/stemma    # add --bind/--allow-remote as above
stemma service status
stemma service uninstall serve
```

This writes `~/Library/LaunchAgents/app.stemma.serve.plist` and starts it. The server runs under
`caffeinate -s` (so the Mac stays awake on power), with Homebrew on its `PATH` so ffmpeg is found, and
launchd restarts it if it stops. If the drive is not mounted yet at login, the server refuses to start and
launchd retries every 30 seconds until it is. Logs: `~/Library/Logs/stemma-serve.log`.

* It is a *login* agent, not a system daemon, because the drive and the tray belong to the logged-in user.
  Set the Mac Mini to log in automatically after a restart (System Settings > Users & Groups).
* Run `service install` from the binary you intend to keep (for example one copied to `/usr/local/bin`), not
  from `target/`, which `cargo clean` removes. macOS may ask once whether `stemma` may use the removable volume.
* The same command installs `watch` (folder sync on a laptop) and `tray` (the menu-bar icon).

## 1b. At home (Windows 11)

```powershell
stemma init --data-dir E:\stemma                          # once; sets the admin password
stemma --data-dir E:\stemma serve
```

* Format the drive **NTFS**. exFAT/FAT have no reliable crash behaviour (and no hard links, which
  `sync --down` uses to never overwrite a file that appears mid-download).
* USB drive letters can change between plug-ins. Give the drive a fixed letter in *Disk Management*
  (*Change Drive Letter and Paths*), or mount it as a folder (for example `C:\Drives\Music`), and point
  `--data-dir` there. If the letter is missing the server refuses to start rather than create an empty store.
* Bind `0.0.0.0` on Windows only if you mean it: Defender Firewall then asks which networks to allow.
  Allow *Private* only, and check your home Wi-Fi is marked Private; allowing *Public* would expose the
  server on any café network the PC joins. Prefer Tailscale (section 2).
* ffmpeg: `winget install Gyan.FFmpeg`. Stemma also looks in winget, scoop and Chocolatey folders, so a
  server started at log on finds it even before `PATH` has been refreshed.

### Start at log on (Task Scheduler)

```powershell
stemma --data-dir E:\stemma service install serve        # add --bind/--allow-remote as above; --print shows the task
stemma service status
stemma service uninstall serve
```

This registers a per-user Task Scheduler task `\Stemma\serve` (no administrator rights, no stored
password) that starts at log on, hidden. It runs `stemma service run`, a small supervisor that:

* restarts the server 30 seconds after it stops, so a drive that is plugged in late, or a crash, heals by
  itself (Task Scheduler's own "restart on failure" does not cover a program that exits with an error);
* keeps the PC from sleeping while it runs (`--no-caffeinate` turns that off; the screen may still sleep);
* writes the log to `%LOCALAPPDATA%\stemma\logs\stemma-serve.log` (moved to `.old` past 10 MB);
* stops the server with it when the task is ended (`schtasks /End`, `service uninstall`, or log off).

It runs only while you are logged on: a user task cannot see a drive letter or credentials otherwise.
To serve after a restart, have Windows sign in automatically (or stay signed in and lock the screen).
`service install watch` does the same for folder sync. Run `service install` from the binary you mean to
keep (for example `%LOCALAPPDATA%\Programs\stemma\stemma.exe`), not from `target\`.

## 2. Friends without opening ports: Tailscale

Tailscale puts your devices on a private network (a "tailnet"). Your phone can then reach the Mac Mini
from anywhere over HTTPS, and nothing is exposed to the public internet.

1. Install Tailscale on the host (`brew install --cask tailscale-app`, or the Mac App Store), open it and
   sign in. Allow the network extension when macOS asks.
2. Install Tailscale on your phone and sign in with the same account.
3. In the admin console (login.tailscale.com, **DNS** tab), keep **MagicDNS** on and enable
   **HTTPS Certificates**.
4. On the host, put HTTPS in front of Stemma (use the port `stemma serve` listens on):

   ```sh
   tailscale serve --bg 8080
   tailscale serve status        # prints the URL, e.g. https://mac-mini.tail1234.ts.net
   ```

   `--bg` keeps it running across reboots. The first request may take a few seconds while the
   certificate is issued. (If `tailscale` is not on your `PATH`, the CLI lives at
   `/Applications/Tailscale.app/Contents/MacOS/Tailscale`.)
5. Open that URL on your phone and log in. Share > Add to Home Screen makes it feel like an app.

Notes:

* Stemma itself can stay on `127.0.0.1`. `tailscale serve` runs on the same machine and connects over
  loopback. If you also bind `0.0.0.0` for Wi-Fi access, both keep working.
* You do **not** need `--secure-cookies`: `tailscale serve` sends `X-Forwarded-Proto: https`, so cookies
  are marked `Secure` on the Tailscale URL and stay plain on LAN HTTP. Adding the flag while you also use
  plain `http://` on the LAN would break login there.
* Everyone coming in through `tailscale serve` appears as `127.0.0.1`, so they share one login
  rate-limit bucket. That is fine for a small trusted tailnet. Do not add `--trust-proxy` while the
  port is also reachable on the LAN.

### Devices without Tailscale: Funnel

A phone that can't run Tailscale (for example a work phone whose own VPN can't run alongside it) can
use **Tailscale Funnel**, which publishes the same `https://…ts.net` address to the whole internet.
Your login page is then public, so lock Stemma down to Tailscale first:

```sh
stemma service install serve --data-dir /Volumes/<Drive>/stemma --bind 127.0.0.1:8080 --trust-proxy
tailscale funnel --bg 8080           # replaces `tailscale serve`; `tailscale funnel --https=443 off` undoes it
```

* `--bind 127.0.0.1` means only Tailscale (on the same machine) can reach Stemma. Use the `ts.net`
  address at home too; plain `http://<machine>.local` stops working.
* `--trust-proxy` gives each visitor their own login rate limit. Tailscale replaces any
  `X-Forwarded-For` the visitor sends with their real address, so it can't be forged. It is only
  safe because of the loopback bind.
* Passkeys keep working: the hostname is the same.
* Funnel traffic goes through Tailscale's relays, which have bandwidth limits that Tailscale doesn't
  publish. Browsing and audio previews are fine; very large downloads may be slower than over the
  tailnet.
* To test Funnel, use a device that's off your tailnet (a phone on cellular with Tailscale off).
  Requests from the serving machine itself to its own Funnel address fail.
* Friends: share the host machine with them from the admin console (**Machines** > the host > **Share**).
  Then create their account with the tailnet URL as the base:
  `stemma user add sam --base-url https://mac-mini.tail1234.ts.net`.

## 3. A public address: VPS + Docker Compose + Caddy

Needs a domain pointing at the server and ports 80 and 443 open.

```sh
git clone <this repo> && cd stemma
docker compose run --rm -T stemma init --password-stdin <<< 'a-long-passphrase'   # once
STEMMA_DOMAIN=files.example.com docker compose up -d
docker compose exec stemma stemma user add sam --base-url https://files.example.com
```

Caddy gets and renews a Let's Encrypt certificate and forwards to Stemma over the private compose
network. Only Caddy publishes ports; Stemma is reachable solely through it. Leave `STEMMA_DOMAIN` unset
to try it at `https://localhost` with Caddy's local CA.

Flags the compose file passes, and why:

* `--allow-remote`: the container binds `0.0.0.0` inside its own network.
* `--secure-cookies`: Caddy always serves HTTPS, so cookies are marked `Secure`.
* `--trust-proxy`: read the client address from the `X-Forwarded-For` entry Caddy appends, so login
  rate limiting is per person rather than one shared bucket for everyone behind the proxy.
  **Only safe when nothing but your proxy can reach the Stemma port.** If the server is directly
  reachable, anyone could forge the header and dodge the limit.

Provisioning without a terminal: set `STEMMA_ADMIN_PASSWORD_FILE` to a file whose first line is the
password and run `stemma init`; the password is checked against the same policy as the interactive path.

`GET /healthz` returns `{"ok":true}` (or 503) with no other detail; the image's `HEALTHCHECK` uses it.

## For friends: no hosting needed

The host runs `stemma user add <name>` (or uses the People page) and sends the printed link. The friend
opens it, chooses their own password, and lands in the web UI: browse, preview, upload, fork. Projects
they can see are the ones the host shared with them (viewer or editor); an editor's uploads go to a line of
their own that the owner reviews and merges.

## Backups and upgrades

* One USB drive or one VPS disk is a single point of failure. Back up to a second drive:

  ```sh
  stemma backup --data-dir /Volumes/<Drive>/stemma --to /Volumes/<Backup>/stemma-backup
  ```

  It is incremental (the second run copies only what is new), safe while the server is running, and checks
  every object's hash as it copies. A damaged object in the live store stops the backup and leaves the
  previous one untouched (run `stemma verify` to see what is wrong). The backup folder is itself a store:
  `stemma verify --data-dir /Volumes/<Backup>/stemma-backup` checks it any time, and to restore you point
  `--data-dir` at it or copy it back. Options: `--verify` rehashes the whole backup afterwards, `--deep`
  rereads what is already in it, `--mirror` also removes objects the live store has since dropped (after
  `gc`, `purge` or a permanent delete); without it a backup only grows, which is the safer default.
  `backup` will not write into a folder that is not empty and not already a backup, and will not create
  a folder whose parent is missing (an unplugged drive).
* To copy it offsite instead (rsync, Backblaze B2, ...), copy the backup folder, not the live store.
* Upgrading: replace the binary or `docker compose build && docker compose up -d`. Database migrations run
  forward only on startup; a database from a *newer* build is refused with a clear message rather than
  damaged. `previews/` is a cache and safe to delete.

## Security checklist

* Admin password is long and unique; people get invite links rather than shared passwords.
* The public setup is behind Caddy (HTTPS); the Stemma port is not published to the host.
* Backups exist and `stemma verify` passes before you rely on them.
* Keep `--trust-proxy` off unless a proxy you control is the only way in.

## Storage limit and the drive

New stores start with a **500 GB** limit (see `config.toml`, `storage_limit_bytes`; an older store has none
until you set one). Change it with `stemma storage --limit 750GB` (or `none`), or on the **storage** tab of settings. A running
server picks a change up within a minute. The limit refuses *new* data (uploads, fetches, pushes) before anything
is written; it never deletes. Stemma also keeps 1 GiB of the drive free regardless, so the database and previews are
never starved: on a 1 TB USB drive, 500 GB leaves room for a backup copy of the previews, the database and growth you
haven't planned. `stemma storage` prints the store, the drive's free space and every project's size
(*only here* is what deleting that project would free; *shared* is data a fork or copy also uses).

## Phones and installed apps: offline use

A browser or home-screen app talks straight to the node, so a service worker (`sw.js`) keeps the app itself and the same
listings and previews as a computer's cache (see `docs/sync-model.md`), and shows them when the node cannot be reached.
Audio and original files always stream from the node.

- It needs HTTPS (Caddy, or Tailscale certificates) or localhost. Over plain HTTP the app works as before, online only.
- iOS and other systems may clear a site's stored data. Adding the app to the home screen helps, but treat it as best-effort:
  everything kept can be fetched again.
- Logging out clears the kept data on that device.
- While offline the top bar shows a generic name, because account details are never kept.
