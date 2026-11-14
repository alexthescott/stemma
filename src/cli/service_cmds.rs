//! Installing and running Stemma as a background service.

use super::args::{ServiceCommand, ServiceInstall};
use super::{data_root, CliResult};
use crate::repo::DataDir;
use std::error::Error;
use std::path::{Path, PathBuf};

pub(super) fn service_command(command: ServiceCommand, data_dir: Option<PathBuf>) -> CliResult {
    use crate::service::{self, Kind, Manager};
    let home = service::home_dir()?;
    match command {
        ServiceCommand::Install(install) => install_service(install, data_dir, &home)?,
        ServiceCommand::Uninstall { kind } => {
            let removed = uninstall_kind(kind, &home)?;
            let outcome = if removed {
                "stopped and removed"
            } else {
                "was not installed"
            };
            println!("{} {outcome}", kind.label());
        }
        ServiceCommand::Run {
            kind,
            keep_awake,
            log,
            args,
        } => service::schtasks::run(kind, keep_awake, &log, &args)?,
        ServiceCommand::Status => {
            for kind in Kind::ALL {
                let state = match Manager::current() {
                    Manager::TaskScheduler => {
                        service::schtasks::state(kind, &service::log_path(&home, kind))
                    }
                    Manager::Launchd => service::state(kind, &home),
                    Manager::Systemd => {
                        service::systemd::state(kind, &service::systemd::default_unit_dir(&home))
                    }
                };
                println!("{:<18} {}", kind.label(), state_text(state));
            }
        }
    }
    Ok(())
}

/// Stops and removes one service. False when it was not installed.
pub(super) fn uninstall_kind(
    kind: crate::service::Kind,
    home: &Path,
) -> Result<bool, Box<dyn Error>> {
    use crate::service::{self, Launchctl, Manager};
    Ok(match Manager::current() {
        Manager::TaskScheduler => service::schtasks::uninstall(kind)?,
        Manager::Launchd => service::uninstall(kind, home, Launchctl::Run)?,
        Manager::Systemd => {
            service::systemd::uninstall(kind, &service::systemd::default_unit_dir(home), false)?
        }
    })
}

fn state_text(state: crate::service::State) -> String {
    use crate::service::State;
    match state {
        State::NotInstalled => "not installed".to_owned(),
        State::Installed => "installed, not running".to_owned(),
        State::Running(Some(pid)) => format!("running (pid {pid})"),
        State::Running(None) => "running".to_owned(),
    }
}

fn install_service(install: ServiceInstall, data_dir: Option<PathBuf>, home: &Path) -> CliResult {
    let exe = crate::platform::simplify(std::env::current_exe()?);
    warn_if_build_binary(&exe.to_string_lossy());
    install_service_of(&exe, install, data_dir, home)
}

/// Installs one service that runs `exe` (the running program, or the copy `stemma install` made).
pub(super) fn install_service_of(
    exe: &Path,
    install: ServiceInstall,
    data_dir: Option<PathBuf>,
    home: &Path,
) -> CliResult {
    use crate::service::{self, Kind, Manager, Spec};
    if install.kind == Kind::Tray && !cfg!(any(target_os = "macos", windows)) {
        return Err("the tray is only available on macOS and Windows for now".into());
    }
    let exe = exe.to_string_lossy().into_owned();
    let args = service_args(&install, data_dir)?;
    let spec = Spec {
        kind: install.kind,
        exe,
        args,
        caffeinate: install.kind == Kind::Serve && !install.no_caffeinate,
        log: service::log_path(home, install.kind).display().to_string(),
    };
    match Manager::current() {
        Manager::TaskScheduler => install_windows_task(&spec, &install),
        Manager::Launchd => install_launch_agent(&spec, &install, home),
        Manager::Systemd => install_systemd_unit(&spec, &install, home),
    }
}

/// A binary inside `target/` disappears on `cargo clean`; say so before an agent depends on it.
fn warn_if_build_binary(exe: &str) {
    let in_build = ["debug", "release"].iter().any(|d| {
        exe.contains(&format!("/target/{d}/")) || exe.contains(&format!("\\target\\{d}\\"))
    });
    if !in_build {
        return;
    }
    let stable = if cfg!(windows) {
        r"%LOCALAPPDATA%\Programs\stemma"
    } else if cfg!(target_os = "macos") {
        "/usr/local/bin"
    } else {
        "~/.local/bin"
    };
    eprintln!(
        "note: this agent will run {exe}, a build-folder binary that `cargo clean` removes; \
         for a permanent install copy it somewhere stable (e.g. {stable}) and run `service install` from there"
    );
}

/// The command line the agent runs `stemma` with.
fn service_args(
    install: &ServiceInstall,
    data_dir: Option<PathBuf>,
) -> Result<Vec<String>, Box<dyn Error>> {
    use crate::service::Kind;
    let mut args = Vec::new();
    match install.kind {
        Kind::Serve => {
            // The agent runs with no shell, so the data directory must be spelled out
            // and absolute. Refuse now (rather than fail at every login) if it is not a
            // store, or if the drive is unplugged.
            if install.sync_only {
                // No `--data-dir`: `serve` then serves this computer's folders, and serves a store
                // instead once one is remembered in the user config (see `init --remember`).
                args.extend(["serve".into(), "--bind".into(), install.bind.to_string()]);
            } else {
                let root = data_root(data_dir)?;
                DataDir::open(&root)?;
                let root = crate::platform::canonicalize(&root)?;
                args.extend(["--data-dir".into(), root.to_string_lossy().into_owned()]);
                args.extend(["serve".into(), "--bind".into(), install.bind.to_string()]);
            }
            if !install.bind.ip().is_loopback() && !install.allow_remote {
                return Err(format!(
                    "{} is not a loopback address; add --allow-remote to expose Stemma beyond this machine",
                    install.bind
                )
                .into());
            }
            for (on, flag) in [
                (install.allow_remote, "--allow-remote"),
                (install.secure_cookies, "--secure-cookies"),
                (install.trust_proxy, "--trust-proxy"),
            ] {
                if on {
                    args.push(flag.into());
                }
            }
        }
        Kind::Watch => {
            args.push("watch".into());
            args.extend(install.target.clone());
        }
        Kind::Tray => args.push("tray".into()),
    }
    Ok(args)
}

fn install_windows_task(spec: &crate::service::Spec, install: &ServiceInstall) -> CliResult {
    use crate::service::{schtasks, Kind};
    if install.print {
        print!("{}", schtasks::task_xml(spec, &schtasks::current_user()?));
        return Ok(());
    }
    let name = schtasks::install(spec, !install.no_load)?;
    println!("registered Task Scheduler task {name} (runs at every log on)");
    if install.no_load {
        println!("not started; it starts at next log on (or: schtasks /Run /TN {name})");
    } else {
        println!("started. Log: {}", spec.log);
    }
    if install.kind == Kind::Serve && !install.sync_only {
        println!(
            "While it runs the PC will not go to sleep (pass --no-caffeinate to allow it).\n\
             It runs only while you are logged on; to serve after a restart, set Windows to sign in \
             automatically or stay signed in.\n\
             If the drive is unplugged the server keeps retrying every 30 seconds until it is back."
        );
    }
    Ok(())
}

fn install_launch_agent(
    spec: &crate::service::Spec,
    install: &ServiceInstall,
    home: &Path,
) -> CliResult {
    use crate::service::{self, Kind, Launchctl};
    if install.print {
        print!("{}", service::plist(spec));
        return Ok(());
    }
    let launchctl = if install.no_load {
        Launchctl::Skip
    } else {
        Launchctl::Run
    };
    let path = service::install(spec, home, launchctl)?;
    println!("wrote {}", path.display());
    if install.no_load {
        println!(
            "not started; it will start at next login (or: launchctl bootstrap gui/$(id -u) {})",
            path.display()
        );
    } else {
        println!(
            "started; it will start again at every login. Log: {}",
            spec.log
        );
    }
    if install.kind == Kind::Serve && !install.sync_only {
        println!(
            "The Mac Mini should log in automatically after a restart (System Settings > Users & Groups).\n\
             If the drive is unplugged the server keeps retrying every 30 seconds until it is back."
        );
    }
    Ok(())
}

fn install_systemd_unit(
    spec: &crate::service::Spec,
    install: &ServiceInstall,
    home: &Path,
) -> CliResult {
    use crate::service::{systemd, Kind};
    if install.print {
        print!("{}", systemd::unit(spec));
        return Ok(());
    }
    let units = systemd::default_unit_dir(home);
    let done = systemd::install(spec, &units, install.no_load)?;
    println!("wrote {}", done.path.display());
    if install.no_load {
        println!(
            "not started; it starts at next login (or: systemctl --user enable --now {})",
            systemd::unit_name(spec.kind)
        );
    } else {
        println!("started; it starts again at every login. Log: {}", spec.log);
    }
    if install.kind == Kind::Serve && !install.sync_only {
        if done.lingering {
            println!("It also starts at boot, before anyone logs in.");
        } else if !install.no_load {
            println!(
                "To start at boot with nobody logged in, run: sudo loginctl enable-linger $USER"
            );
        }
        println!(
            "If the drive is not mounted yet the server keeps retrying every 30 seconds until it is.\n\
             Mount it by a fixed name (an /etc/fstab line with nofail), not by whichever /dev/sdX it got."
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::Kind;

    fn install(kind: Kind, sync_only: bool) -> ServiceInstall {
        ServiceInstall {
            kind,
            bind: "127.0.0.1:8080".parse().unwrap(),
            allow_remote: false,
            secure_cookies: false,
            trust_proxy: false,
            no_caffeinate: false,
            sync_only,
            target: None,
            no_load: true,
            print: true,
        }
    }

    #[test]
    fn a_sync_only_server_names_no_data_directory() {
        let args = service_args(&install(Kind::Serve, true), None).unwrap();
        assert_eq!(args, ["serve", "--bind", "127.0.0.1:8080"]);
    }

    #[test]
    fn a_server_with_no_data_directory_is_refused_unless_it_is_sync_only() {
        // Not at every login, but now: with nothing to name, `serve` would quietly be the sync-only page.
        let dir = tempfile::tempdir().unwrap();
        let err = service_args(
            &install(Kind::Serve, false),
            Some(dir.path().join("missing")),
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("not an initialized Stemma store"), "{err}");
    }
}
