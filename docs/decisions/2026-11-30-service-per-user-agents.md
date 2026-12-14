# Background services are per-user agents, never system services

## Context

`stemma service install` keeps the server, the folder watcher and the tray running. Every
operating system offers a system-wide way (a launchd daemon, a Windows Service, a systemd system
unit) and a per-user way. The store usually lives on an external drive mounted for the person who
is logged in, the files it serves belong to that person, the tray needs their session, and nothing
Stemma does needs root or administrator rights.

## Decision

Install per-user agents only:

- macOS: a per-user launchd agent in `~/Library/LaunchAgents` (see `docs/hosting.md`, "Start at login").
- Windows: a per-user Task Scheduler task under `\Stemma\` with `InteractiveToken` (no stored
  password). A Windows Service runs outside the user's session and cannot see their drive letters,
  mapped drives or credentials.
- Linux: a systemd user unit in `$XDG_CONFIG_HOME/systemd/user` (else `~/.config/systemd/user`).
  Installing `serve` also tries `loginctl enable-linger`, so the unit runs at boot with nobody signed
  in, which a headless Raspberry Pi needs. Linger is best effort: without it the unit still starts when
  someone signs in, which is all a desktop needs.

The definition text (plist, task XML, unit) and file locations are plain functions tested on every
platform; only the calls to `launchctl`, `schtasks` and `systemctl`/`loginctl` are OS-specific, and
`--no-load` skips them.

## Consequences

- A Mac or Windows host must sign in automatically after a restart to serve; installing a host says so.
- No administrator password is needed to install, upgrade or remove the services.
- A late or missing drive is handled by restarting the agent (launchd `KeepAlive` with
  `ThrottleInterval` 30, systemd `Restart=always` with `RestartSec=30` and no start limit, and the
  Windows supervisor), not by the system waiting for a mount.

## Affected files

- `src/service.rs`: `Manager`, `ServiceManager`, `Spec`
- `src/service/launchd.rs`: `plist`, `install`
- `src/service/schtasks.rs`: `task_xml`, `install`
- `src/service/systemd.rs`: `unit`, `unit_dir`, `install`, `enable_linger`
