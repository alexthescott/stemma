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
            println!("{} {outcome}", kind.shown());
        }
        ServiceCommand::Run {
            kind,
            keep_awake,
            log,
            args,
        } => service::schtasks::run(kind, keep_awake, &log, &args)?,
        ServiceCommand::Status => {
            for kind in Kind::ALL {
                let state = Manager::current().implementation().state(kind, &home);
                println!("{:<18} {}", kind.shown(), state_text(state));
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
    use crate::service::Manager;
    Manager::current().implementation().uninstall(kind, home)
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
    install_service_of(&exe, &install, data_dir, home)
}

/// Installs one service that runs `exe` (the running program, or the copy `stemma install` made).
pub(super) fn install_service_of(
    exe: &Path,
    install: &ServiceInstall,
    data_dir: Option<PathBuf>,
    home: &Path,
) -> CliResult {
    use crate::service::{self, Kind, Manager, Spec};
    if install.kind == Kind::Tray && !cfg!(any(target_os = "macos", windows)) {
        return Err("the tray is only available on macOS and Windows for now".into());
    }
    let exe = exe.to_string_lossy().into_owned();
    let args = service_args(install, data_dir)?;
    let spec = Spec {
        kind: install.kind,
        exe,
        args,
        caffeinate: install.kind == Kind::Serve && !install.no_caffeinate,
        hosts_store: install.kind == Kind::Serve && !install.sync_only,
        log: service::log_path(home, install.kind).display().to_string(),
    };
    let manager = Manager::current().implementation();
    if install.print {
        print!("{}", manager.render(&spec)?);
        return Ok(());
    }
    for line in manager.install(&spec, home, install.no_load)? {
        println!("{line}");
    }
    Ok(())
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
