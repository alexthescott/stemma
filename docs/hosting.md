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

## 2. Friends without opening ports: Tailscale

Install Tailscale on the host and on each friend's device, and share the host machine with them. They
reach it at the host's tailnet name. Run `tailscale serve` in front of Stemma to get HTTPS on that name,
and then add `--secure-cookies`. Nothing is exposed to the public internet.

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

* One USB drive or one VPS disk is a single point of failure. Run `stemma verify`, then copy the whole data
  directory (rsync, Backblaze B2, ...). Stop the server or use a filesystem snapshot for the copy.
* Upgrading: replace the binary or `docker compose build && docker compose up -d`. Database migrations run
  forward only on startup; a database from a *newer* build is refused with a clear message rather than
  damaged. `previews/` is a cache and safe to delete.

## Security checklist

* Admin password is long and unique; people get invite links rather than shared passwords.
* The public setup is behind Caddy (HTTPS); the Stemma port is not published to the host.
* Backups exist and `stemma verify` passes before you rely on them.
* Keep `--trust-proxy` off unless a proxy you control is the only way in.
