# Hosting Stemma

Stemma is one binary plus a data directory. There are three ways people run it, and one way people
use it without running anything.

| You are | Setup | Reach it from |
|---|---|---|
| At home, one machine (Mac Mini) | `stemma serve`, data on an external drive | the same Wi-Fi |
| Sharing with friends, no public server | the same, plus **Tailscale** | friends you add to your tailnet |
| A public address, served from home | the same, plus **Cloudflare Tunnel** (or **Caddy** and a forwarded port) | anyone with the link and an account |
| Wanting a public address | a small VPS with **Docker Compose + Caddy** | anyone with the link and an account |
| A friend of the host | nothing: open an invite link in a browser | wherever the host is reachable |

Stemma never phones home, never needs an outside service, and does not do TLS itself: HTTPS comes
from whatever is in front of it (Cloudflare, Caddy or Tailscale). Whichever way people reach a node,
**its own settings are only ever changed at the node's computer** (see "Changing this computer's
settings" below).

## Role and reach, chosen once

`stemma install` asks two things, remembers them in the user config beside `data_dir`, and keeps them
on every later install (an upgrade no longer resets how the node is reached):

```sh
stemma install --role client                                # sync folders with a node; nothing to reach
stemma install --role host --reach local                    # this computer only
stemma install --role host --reach tailnet                  # devices on your tailnet
stemma install --role host --reach public --public-url https://node.example.com
stemma install --role host --reach tailnet --port 9000      # any of them on another port
```

Stemma itself always listens on `127.0.0.1`; the reach is something else on this computer in front of it:

| reach | what Stemma does | what you do |
|---|---|---|
| `local` | nothing | nothing |
| `tailnet` | runs `tailscale serve --bg <port>` and adds the `https://<computer>.<tailnet>.ts.net` address to the store's `public_urls` | install Tailscale and sign in (section 2, steps 1–3) |
| `public` | adds the address to `public_urls`, then checks it leads to this node (it asks both for the node's key) | run the tunnel or proxy (section 2b) |

The same choice is on the page (`GET`/`POST /api/reach`, a change to this computer, so it needs the
localhost passkey), and it applies without a restart. Whenever the addresses change, and at every start,
the node tells its paired nodes where it answers (`POST /api/peer/addresses`, signed), so either side of a
pairing can start a transfer. Pairing also sends this node's address by itself now; `--my-url` is only
needed to name a different one.

## 1. At home (Mac Mini)

```sh
stemma init --data-dir /Volumes/<Drive>/stemma           # once; sets the admin password
caffeinate -s stemma serve --data-dir /Volumes/<Drive>/stemma
```

* Default bind is `127.0.0.1:8080`, which only this machine can reach.
* To use it from other devices on your Wi-Fi: add `--bind 0.0.0.0:8080 --allow-remote`, then open
  `http://<machine>.local:8080` (macOS shares its name over Bonjour). The connection is plain HTTP on your LAN:
  fine at home, **not** across the internet. Do **not** add `--secure-cookies` here; browsers drop
  `Secure` cookies on plain HTTP and signing in would fail without an error.
* Format the drive APFS. Do not use exFAT/FAT for the store.

### Start at login

```sh
stemma service install serve --data-dir /Volumes/<Drive>/stemma    # add --bind/--allow-remote as above
stemma service status
stemma service uninstall serve
```

This writes `~/Library/LaunchAgents/app.stemma.serve.plist` and starts it. The server runs under
`caffeinate -s` (so the Mac stays awake on power), with Homebrew on its `PATH` so ffmpeg is found, and
launchd restarts it if it stops. If the drive isn't mounted yet when you sign in, the server refuses to start and
launchd retries every 30 seconds until the drive appears. Logs: `~/Library/Logs/stemma-serve.log`.

* It is a per-user launch agent, not a system daemon, because the drive and the tray belong to the signed-in user.
  Set the Mac Mini to sign in automatically after a restart (System Settings > Users & Groups).
* Run `service install` from the binary you intend to keep (for example one copied to `/usr/local/bin`), not
  from `target/`, which `cargo clean` removes. macOS may ask once whether `stemma` may use the removable volume.
* The same command installs `watch` (folder sync on a laptop) and `tray` (the menu-bar icon).

### Own and encrypt the store drive

macOS mounts external drives with **ownership ignored** by default: every account on the Mac sees
every file as its own, so the owner-only modes Stemma sets on the data directory and `node.key` do
nothing. `stemma serve` warns when it finds this. And a drive that is not encrypted gives everything
to whoever holds it (see `docs/threat-model.md`). Both are fixed in place, without reformatting.
Make a backup first (`stemma backup`, below).

```sh
diskutil info /Volumes/<Drive> | grep -E 'Owners|Encrypted|FileVault|Device Identifier'
sudo diskutil enableOwnership /Volumes/<Drive>    # Owners: Enabled; it stays set for this volume
diskutil apfs encryptVolume <Device Identifier> -user disk    # asks for a new password
diskutil apfs list    # shows "Encryption Progress" until it is done
```

* Encryption runs in the background while the drive stays in use; the server can keep serving.
* Write the password down somewhere safe: without it the store is gone. When macOS first asks for it
  after a restart, select *Remember this password in my keychain*, so the drive unlocks when you sign in with
  no one at the screen. Until it is unlocked the server refuses to start and launchd retries every
  30 seconds, as for a drive that is late to mount.
* Restart the server afterwards (*Restart Stemma* in the tray, or
  `launchctl kickstart -k gui/$(id -u)/app.stemma.serve`) and check the warning
  about ownership is gone from `~/Library/Logs/stemma-serve.log`.

## 1b. At home (Windows 11)

```powershell
stemma init --data-dir E:\stemma                          # once; sets the admin password
stemma --data-dir E:\stemma serve
```

* Format the drive **NTFS**. exFAT/FAT have no reliable crash behaviour (and no hard links, which
  `sync --down` uses to never overwrite a file that appears mid-download).
* USB drive letters can change between plug-ins. Give the drive a fixed letter in *Disk Management*
  (*Change Drive Letter and Paths*), or mount it as a folder (for example `C:\Drives\Music`), and point
  `--data-dir` there. If the letter is missing the server refuses to start rather than create an empty store;
  with the store set in the user config (as `stemma install` does) a new letter is found by itself
  ("When the drive's name changes").
  A third way is the drive's volume path, which stays the same whatever letter it gets: list it with
  `Get-Volume | Select DriveLetter,FileSystemLabel,Path`, then use `\\?\Volume{<guid>}\stemma` as the
  data directory (checked 2026-12-13: `init`, `verify` and `serve` all work on such a path). Quote it, and
  type it in PowerShell: Git Bash rewrites the leading `\\?\`.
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

### Reaching it from other devices (Tailscale on Windows)

Keep Stemma on `127.0.0.1` and let Tailscale carry the traffic (section 2 has the reasoning):

```powershell
winget install Tailscale.Tailscale                       # then sign in from the tray icon
stemma --data-dir E:\stemma service install serve        # binds 127.0.0.1:9000
tailscale serve --bg 9000
tailscale serve status                                   # prints https://<pc>.<tailnet>.ts.net
```

* Never use `tailscale funnel` unless you mean to publish the node to the whole internet (section 2).
* Tailscale starts before anyone signs in, but the Stemma task doesn't (see above), so after a restart the
  address answers only once you sign in. A client that starts before Tailscale is connected retries.
* Keep the PC awake while it serves: the supervisor stops sleep for as long as it runs. If the PC still
  sleeps (a laptop lid, or a policy), check `powercfg /requests` while the server runs, and set the plan's
  sleep to "never" on mains power: `powercfg /change standby-timeout-ac 0`.
* No `0.0.0.0` bind is needed, so Defender Firewall has nothing to ask about and nothing is opened on the LAN.

## 2. Friends without opening ports: Tailscale

Tailscale puts your devices on a private network (a "tailnet"). Your phone can then reach the Mac Mini
from anywhere over HTTPS, and nothing is exposed to the public internet.

1. Install Tailscale on the host (`brew install --cask tailscale-app`, or the Mac App Store), open it and
   sign in. Allow the network extension when macOS asks.
2. Install Tailscale on your phone and sign in with the same account.
3. In the admin console (`login.tailscale.com`, **DNS** tab), keep **MagicDNS** on and enable
   **HTTPS Certificates**.
4. On the host, put HTTPS in front of Stemma (use the port `stemma serve` listens on):

   ```sh
   tailscale serve --bg 8080
   tailscale serve status        # prints the URL, e.g. https://mac-mini.tail1234.ts.net
   ```

   `--bg` keeps it running across reboots. The first request may take a few seconds while the
   certificate is issued. (If `tailscale` is not on your `PATH`, the CLI lives at
   `/Applications/Tailscale.app/Contents/MacOS/Tailscale`.)
5. Open that URL on your phone and sign in. Tap Share > Add to Home Screen to open it like an app.

Notes:

* Stemma itself can stay on `127.0.0.1`. `tailscale serve` runs on the same machine and connects over
  loopback. If you also bind `0.0.0.0` for Wi-Fi access, both keep working.
* You do **not** need `--secure-cookies`: `tailscale serve` sends `X-Forwarded-Proto: https`, so cookies
  are marked `Secure` on the Tailscale URL and stay plain on LAN HTTP. Adding the flag while you also use
  plain `http://` on the LAN would break signing in there.
* Everyone coming in through `tailscale serve` appears as `127.0.0.1`, so they share one sign-in
  rate-limit bucket. One bucket is fine for a small trusted tailnet. Do not add `--trust-proxy` while the
  port is also reachable on the LAN.

### Devices without Tailscale: Funnel

A phone that can't run Tailscale (for example a work phone whose own VPN can't run alongside it) can
use **Tailscale Funnel**, which publishes the same `https://…ts.net` address to the whole internet.
Your sign-in page is then public, so lock Stemma down to Tailscale first:

```sh
stemma service install serve --data-dir /Volumes/<Drive>/stemma --bind 127.0.0.1:8080 --trust-proxy
tailscale funnel --bg 8080           # replaces `tailscale serve`; `tailscale funnel --https=443 off` undoes it
```

* `--bind 127.0.0.1` means only Tailscale (on the same machine) can reach Stemma. Use the `ts.net`
  address at home too; plain `http://<machine>.local` stops working.
* `--trust-proxy` gives each visitor their own sign-in rate limit. Tailscale replaces any
  `X-Forwarded-For` the visitor sends with their real address, so it can't be forged. It is only
  safe because of the loopback bind.
* Passkeys keep working: the hostname is the same.
* Funnel traffic goes through Tailscale's relays, which have bandwidth limits that Tailscale doesn't
  publish. Browsing and audio previews are fine; very large downloads may be slower than over the
  tailnet.
* To test Funnel, use a device that's off your tailnet (a phone on cellular with Tailscale off).
  Requests from the serving machine itself to its own Funnel address fail.
* Friends: share the host machine with them from the admin console (**Machines** > the host > **Share**).
  Then create their account. With the tailnet URL in `public_urls` the invite link uses it (a
  public address, if you have one, comes first; the dialog in **People** offers both). Or give it
  by hand: `stemma user add sam --base-url https://mac-mini.tail1234.ts.net`.

## 2b. A public address from home: Cloudflare Tunnel, or Caddy and a forwarded port

For a domain of your own (say `sndbyte.link`) pointing at the machine at home, with the node on a
subdomain such as `node.sndbyte.link`.

Whatever handles the traffic, tell Stemma its public address in `<data_dir>/config.toml`:

```toml
public_urls = ["https://node.sndbyte.link"]
client_ip_header = "cf-connecting-ip"      # Cloudflare; "x-real-ip" with the Caddy setup below
passkey_rp_id = "node.sndbyte.link"
passkey_origins = ["https://node.sndbyte.link"]
```

and keep Stemma on loopback (`--bind 127.0.0.1:9000`), so only the tunnel or proxy on the same
machine can reach it. With `public_urls` set:

* The node answers only its public name, `localhost`, private and tailnet IP addresses and `.local`
  names. Any other host name (someone else's domain pointed at your IP, a DNS-rebinding page) gets
  `421`.
* The public name is only served over HTTPS. A plain-HTTP request for it is sent to `https://`, and a
  sign-in or any other change over plain HTTP is refused. The refusal catches a port forwarded straight to
  Stemma by mistake.
* Cookies are `Secure` and HSTS is sent there.
* `client_ip_header` gives each visitor their own sign-in limit. It is believed only on connections
  from this computer, where the tunnel or proxy runs.
* `public_urls` must be `https://` addresses. Anything else stops the server from starting.

Check the result from outside with `python3 tools/exposure_check.py --live https://node.sndbyte.link`
(read-only, see `/exposure-check`).

### Cloudflare Tunnel (no open ports)

`cloudflared` runs next to Stemma and keeps an outgoing connection to Cloudflare. Nothing is
forwarded on the router and your home IP address stays private. It works the same on macOS,
Windows and Linux.

```sh
brew install cloudflared            # Windows: winget install Cloudflare.cloudflared
cloudflared tunnel login            # pick the sndbyte.link zone
cloudflared tunnel create stemma
cloudflared tunnel route dns stemma node.sndbyte.link
```

`~/.cloudflared/config.yml`:

```yaml
tunnel: stemma
credentials-file: /Users/<you>/.cloudflared/<tunnel-id>.json
ingress:
  - hostname: node.sndbyte.link
    service: http://127.0.0.1:9000
  - service: http_status:404
```

Then install it as a service (Windows and Linux: `cloudflared service install` as administrator/root).

On macOS, run `cloudflared service install` **without** `sudo` to get a per-user launch agent that
reads `~/.cloudflared/config.yml` and starts with the `app.stemma.*` agents. With `sudo` you get a
boot-time daemon, which reads `/etc/cloudflared/` instead. The agent it writes runs bare `cloudflared`,
which exits without starting the tunnel (its log says to "use `cloudflared tunnel run`"). Add the
two arguments and reload it:

```sh
P=~/Library/LaunchAgents/com.cloudflare.cloudflared.plist
plutil -insert ProgramArguments.1 -string tunnel "$P"
plutil -insert ProgramArguments.2 -string run "$P"
launchctl bootout gui/$(id -u)/com.cloudflare.cloudflared; launchctl bootstrap gui/$(id -u) "$P"
grep -c "Registered tunnel connection" ~/Library/Logs/com.cloudflare.cloudflared.err.log   # > 0
```

Running `cloudflared service install` again rewrites the plist, so repeat this afterwards.

* Moving from Tailscale Funnel to the tunnel: `tailscale funnel off` also removes the `tailscale serve`
  setup. Run `tailscale serve --bg 9000` afterwards if the tailnet address should keep working, and
  keep it in `public_urls` (or `passkey_origins`) so Stemma answers it.
* Only set `client_ip_header = "cf-connecting-ip"` once Funnel is off. Funnel also connects from this
  computer, so through it anyone could send that header and dodge the sign-in limit.
* Right after `cloudflared tunnel route dns`, the node's own Mac may still have "no such name"
  cached and fail to reach the address while other machines can. Wait, or flush:
  `sudo dscacheutil -flushcache; sudo killall -HUP mDNSResponder`.

* Leave Cloudflare's caching at its default. Stemma marks account data `no-store`, and file
  addresses don't have an extension Cloudflare would cache. Don't add a "Cache Everything" rule.
* Cloudflare refuses request bodies over 100 MB on its free plan. Stemma never sends one: the web
  page, folder sync and zips go up in 8 MB pieces, and nodes send one ≤4 MB chunk per request.
  Downloads have no such limit, and streaming starts at once, well inside Cloudflare's 100-second
  wait for a first byte.
* Cloudflare's terms limit serving a large share of non-HTML content (video, big downloads)
  through its free proxy. Streaming audio to a handful of people is the kind of use it tolerates,
  but nobody can promise that. If it becomes a problem, Tailscale (above) or Caddy (below) carry the
  same node without changes.
* Don't put Cloudflare Access in front of the whole host. Other nodes and synced folders reach the
  node with their own keys and tokens and would be shut out.

### Caddy and a forwarded port (any OS, no third party in the path)

Forward ports 80 and 443 on the router to the machine, install Caddy (`brew install caddy`,
`winget install CaddyServer.Caddy`, or your Linux package manager), and use a `Caddyfile`:

```
node.sndbyte.link {
    reverse_proxy 127.0.0.1:9000 {
        header_up X-Real-IP {remote_host}
    }
}
```

Caddy gets and renews the certificate itself. Set `client_ip_header = "x-real-ip"`. Point a DNS record
for `node.sndbyte.link` at your home IP (Cloudflare "DNS only", grey cloud), with a dynamic-DNS
updater if your provider changes it. Forward to Caddy, never to Stemma's port: Stemma speaks only
plain HTTP, and with `public_urls` set it refuses to serve the public name that way anyway.

### Changing this computer's settings

People reach a node from anywhere, but what the node's computer is set up to do (the storage limit
and previews, which nodes it trusts, who has an account, linked folders) is changed only at that
computer. Viewing it works from anywhere.

* Open `http://localhost:9000` **on the node's computer** (not `127.0.0.1`: passkeys need the name
  `localhost`). Screen Sharing from another Mac counts.
* The first time, add a passkey there (settings, then passkeys). On a Mac Mini without Touch ID, use
  your iPhone (scan the QR code) or a security key. This passkey is separate from any you use at
  `node.sndbyte.link`, because each passkey belongs to one address.
* Each change then asks for that passkey. A confirmation lasts 10 minutes for that browser.
* Lost the passkey? Run `stemma user reset <name>` on this computer: it sets a new password and
  removes the account's passkeys, so you can sign in at `http://localhost:9000` and add a new one. The
  command line (`stemma storage`, `stemma user`, `stemma peer`) also works without one, since it
  needs the data folder itself.

Why a passkey and not only "is this browser on this computer": a tunnel or proxy on the same
machine connects from `127.0.0.1` too. Stemma recognizes the headers Cloudflare, Caddy, Tailscale
and the common proxies add, and the visitor's `Origin`. But a proxy can be configured to hide all of
that. A passkey made for `localhost` can only be used by a browser that really is at `localhost`,
whatever a proxy does.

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
* `--trust-proxy`: read the client address from the `X-Forwarded-For` entry Caddy appends, so sign-in
  rate limiting is per person rather than one shared bucket for everyone behind the proxy.
  **Only safe when nothing but your proxy can reach the Stemma port.** If the server is directly
  reachable, anyone could forge the header and dodge the limit.

On a VPS there is no browser at the node's computer, so its own settings (storage limit, previews,
nodes, accounts) are changed with the command line, for example
`docker compose exec stemma stemma storage --limit 750GB`, or
`docker compose exec stemma stemma peer signin <node> on` to let a paired node's people sign in. Set `public_urls` in the store's
`config.toml` to your HTTPS address as well.

Provisioning without a terminal: set `STEMMA_ADMIN_PASSWORD_FILE` to a file whose first line is the
password and run `stemma init`; the password is checked against the same policy as the interactive path.

`GET /healthz` returns `{"ok":true}` (or 503) with no other detail; the image's `HEALTHCHECK` uses it.

## For friends: no hosting needed

The host runs `stemma user add <name>` (or uses the People page) and sends the printed link. The friend
opens it, chooses their own password, and arrives in the web UI: browse, preview, upload, fork. Projects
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
  `stemma verify --data-dir /Volumes/<Backup>/stemma-backup` checks it any time. To restore,
  `stemma restore-store --from <backup> --to <new folder> --yes` copies it into a new store and uses that
  from now on; it holds the node key, so it is the same node to its peers. Options: `--verify` rehashes the whole backup afterwards, `--deep`
  rereads what is already in it, `--mirror` also removes objects the live store has since dropped (after
  `gc`, `purge` or a permanent delete); without it a backup only grows, which is the safer default.
  `--mirror` removes nothing if the live store is missing anything its history needs (a lost file, or
  the wrong store), so damage on the live drive is never copied over the backup's good copies.
  `backup` will not write into a folder that is not empty and not already a backup, will not create
  a folder whose parent is missing (an unplugged drive), and will not write into a backup of another store
  (the `BACKUP` file names the node; `--other-store` replaces it).
* To move the store to another drive, run `stemma move-store --to /Volumes/<New>/stemma --yes`. It copies
  while the server runs; if the server holds the store it then asks you to quit Stemma and run the same
  command again, which copies the last changes and switches (the user config is pointed at the new folder).
  The old folder is left as it was until you delete it.
* To copy it offsite instead (rsync, Backblaze B2, ...), copy the backup folder, not the live store.
* Upgrading: replace the binary or `docker compose build && docker compose up -d`. Database migrations run
  forward only on startup; a database from a *newer* build is refused with a clear message rather than
  damaged. Before migrating, the database is copied as it was to `meta.db.pre-v<version>` beside it (the
  last two are kept), so going back to the older build is: stop it, put that copy back as `meta.db`.
  `stemma verify` also runs SQLite's integrity check on `meta.db`. `previews/` is a cache and safe to delete.

## Security checklist

* Admin password is long and unique; people get invite links rather than shared passwords.
* A public address is listed in `public_urls` (HTTPS only), and Stemma binds `127.0.0.1` behind
  Cloudflare Tunnel, Caddy or Tailscale. The Stemma port itself is never forwarded or published.
* The admin has a passkey made at `http://localhost:<port>` on the node's computer.
* `python3 tools/exposure_check.py --config <data_dir>` and `--live https://<your address>` are clean.
* Backups exist and `stemma verify` passes before you rely on them.
* Keep `--trust-proxy` off unless a proxy you control is the only way in. With a tunnel or proxy on
  the same machine, prefer `client_ip_header`, which is believed only from this computer.

## Post-quantum HTTPS

Stemma doesn't do TLS itself, so how well a visitor's connection resists "record now, decrypt
later" depends on what sits in front of it (`crypto.md`, "Transport"):

* Cloudflare's edge offers the hybrid X25519MLKEM768 key exchange, but
  only over TLS 1.3. Check that **SSL/TLS → Edge Certificates → TLS 1.3** is on for the zone: with it
  off, visitors get TLS 1.2 and a classical key exchange.
* Caddy 2.10 or later (built with Go 1.24 or later) offers X25519MLKEM768 by default.
* `tailscale serve` terminates HTTPS with Go's TLS, which offers X25519MLKEM768
  (`tailscale version` shows the Go version; 1.24 or later). The WireGuard tunnel underneath is
  classical, but the HTTPS inside it is not.

`crypto.md`, "Transport", has a one-line check for any address.

Connections a node makes itself (pulls, pushes, sign-in on another node) offer X25519MLKEM768
first, whichever way the other node is reached.

Between nodes, every request and sign-in is also signed with ML-DSA-87, under keys the two nodes
bind when they pair and at each start (`crypto.md`, "Node identity and binding"). A node older
than ML-DSA cannot sync with this one until it is updated; `stemma peer list` shows which peers
are `post-quantum`.

## Storage limit and the drive

New stores start with a **500 GB** limit (see `config.toml`, `storage_limit_bytes`; an older store has none
until you set one). Change it with `stemma storage --limit 750GB` (or `none`), or on the **storage** tab of settings. A running
server picks a change up within a minute. The limit refuses *new* data (uploads, fetches, pushes) before anything
is written; it never deletes. Stemma also keeps 1 GiB of the drive free regardless, so the database and previews are
never starved: on a 1 TB USB drive, 500 GB leaves room for a backup copy of the previews, the database and growth you
haven't planned. `stemma storage` prints the store, the drive's free space and every project's size
(*only here* is what deleting that project would free; *shared* is data a fork or copy also uses).

### When the drive is unplugged

A serving node looks at its store every 10 seconds. Missing twice in a row (the drive was pulled or
went to sleep for good), it stops serving the store and its address shows one page instead, *the
store's drive is not connected*; the API answers `503` with `x-stemma-drive-missing`, so an open
page says the same in its banner. It looks again every few seconds, and when the store is back
(where it was, or found under a new name as below) it serves it again by itself, with no restart.
At startup a node waits the same way, but only for a store the user config has seen at that path;
a path that never held a store is an error, as before.

### When the drive's name changes

A drive can come back somewhere else: `/Volumes/Stemma 1` when macOS still holds the old name, another
drive letter on Windows, another `/media/<you>/…` folder on Linux. Stemma never makes an empty store in
its place. The user config remembers which node the store is (`node_id`, beside `data_dir`, recorded the
first time the store opens); when `data_dir` is not a store, Stemma looks at the top of each mounted drive
for a folder of the same name (or `stemma`) whose key files give that id, uses it, and updates `data_dir`
(the service log says so). A store with another id is never taken. A store passed with `--data-dir` or
`STEMMA_DATA_DIR` is used exactly as given.

## Phones and installed apps: offline use

A browser or home-screen app talks straight to the node, so a service worker (`sw.js`) keeps the app itself and the same
listings and previews as a computer's cache (see `docs/sync-model.md`), and shows them when the node cannot be reached.
Audio and original files always stream from the node.

- It needs HTTPS (Caddy, or Tailscale certificates) or localhost. Over plain HTTP the app works as before, online only.
- iOS and other systems may clear a site's stored data. Adding the app to the home screen helps, but treat it as best-effort:
  everything kept can be fetched again.
- Logging out clears the kept data on that device.
- While the node can't be reached the app fills the screen with "mouse study 02" (a generative sketch by the owner,
  `src/web/ts/mousestudy.ts`), says it is offline and counts down to the next try. "browse what's kept" puts it away
  until the node answers again. It is part of the app, so the service worker keeps it like every other asset; nothing is
  fetched from another origin. A computer with Stemma installed shows the same screen from its own server. A missing drive
  is not shown this way: the node answers then, and the banner says to plug it back in.
- While offline the top bar shows a generic name, because account details are never kept.
