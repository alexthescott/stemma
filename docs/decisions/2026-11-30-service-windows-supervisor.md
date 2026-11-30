# On Windows, the task runs a supervisor (`stemma service run`)

## Context

launchd's `KeepAlive` and systemd's `Restart=always` bring a stopped server back, for example once
the USB drive holding the store is plugged in. Task Scheduler's "restart on failure" only covers a
task that cannot *start*, not a program that exits with an error, so it cannot do the same. Task
Scheduler also has no log redirection, and ending a task (`schtasks /End`, uninstall, log off) kills
only the task's own process.

## Decision

The task runs `conhost.exe --headless stemma service run <kind> ...` (headless, so no console
window opens at log on). The supervisor, in the same binary:

- starts `stemma <args>` and starts it again after `RESTART_PAUSE` (30 s, launchd's
  `ThrottleInterval`) whenever it stops; a tray that exits 0 (quit from its menu, like launchd's
  `SuccessfulExit`) stays stopped, and one that exits with `tray::RESTART_EXIT_CODE` comes back at
  once;
- sets `STEMMA_SUPERVISED` in the agent's environment, so the tray knows a "Restart" will be handled
  by starting it again;
- writes the agent's output to its log, moved to `.log.old` past 10 MB at start;
- keeps the PC awake while serving (`SetThreadExecutionState`, the Windows `caffeinate -s`);
- records its pid in `stemma-<kind>.pid`, so `service status` can tell running from not and stop or
  uninstall can wait (up to 10 s) until it has really exited and the store's lock is free;
- puts the agent in a job object with kill-on-close, and exits when its parent (the headless
  conhost) exits, holding the parent's handle so a recycled pid can't fool it. Ending the task kills
  only conhost; the supervisor then exits, closing the job, which stops the agent.

The task XML ignores a second start while one runs (`IgnoreNew`), never times out, and runs on battery.

## Consequences

- A late drive or a crash heals by itself, as on macOS and Linux.
- After a reinstall the new supervisor may start before the old one has released the store's lock;
  the agent just exits and is retried.

## Affected files

- `src/service/schtasks.rs`: `run`, `after_exit`, `Next`, `SUPERVISED_ENV`, `RESTART_PAUSE`,
  `task_xml`, `install`, `wait_stopped`, `pid_path`, `imp::Job`, `imp::exit_with_parent`,
  `imp::keep_awake`
