//! Commands that work on this computer's linked folders, with no store of their own.

use super::args::Command;
use super::service_cmds::service_command;
use super::{user_config_path, CliResult};
use crate::repo::{resolve_data_dir, DATA_DIR_ENV};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Commands that run on this computer and talk to a server; they never open a store.
pub(super) fn client_command(command: Command, data_dir: Option<PathBuf>) -> CliResult {
    use crate::client;
    // These never read the sign-in folder.
    match command {
        Command::Service { command } => return service_command(command, data_dir),
        Command::Install {
            no_load,
            print,
            role,
            reach,
            port,
            public_url,
        } => {
            let choice = super::install_cmds::Choice {
                role,
                reach,
                port,
                public_url,
            };
            return if print {
                super::install_cmds::print_install(&choice)
            } else {
                super::install_cmds::install(no_load, &choice)
            };
        }
        Command::Uninstall => return super::install_cmds::uninstall(),
        Command::Open => return super::install_cmds::open(),
        Command::Tray {
            print_launchd: false,
        } => return crate::tray::run(),
        Command::Watch {
            print_launchd: true,
            ..
        }
        | Command::Tray {
            print_launchd: true,
        } if !cfg!(target_os = "macos") => {
            return Err(
                "--print-launchd writes a macOS launchd agent; on this system use `stemma service install` \
                 (add --print to see what it would set up)"
                    .into(),
            )
        }
        Command::Watch {
            target,
            print_launchd: true,
            ..
        } => return print_watch_launchd(target.as_deref()),
        Command::Tray {
            print_launchd: true,
        } => return print_tray_launchd(),
        _ => {}
    }
    let cfg = client::creds::config_dir()?;
    match command {
        Command::Login {
            url,
            user,
            password_stdin,
            device,
            expires_days,
        } => client::login(
            client::LoginRequest {
                url,
                user,
                password_stdin,
                device,
                expires_days,
            },
            &cfg,
        ),
        Command::Logout { url } => client::logout(url.as_deref(), &cfg),
        Command::Whoami { url } => client::whoami(url.as_deref(), &cfg),
        Command::Projects { url } => client::list_projects(url.as_deref(), &cfg),
        Command::Link {
            project,
            dir,
            server,
            line,
            create,
        } => client::link(
            client::LinkRequest {
                project,
                dir,
                server,
                line,
                create,
            },
            &cfg,
        ),
        Command::Status { json, remote } => status_command(data_dir, json, remote, &cfg),
        Command::Links => client::list_links(&cfg),
        Command::Unlink { target } => client::unlink(&target, &cfg),
        Command::Sync {
            target,
            force,
            down,
            hard,
            yes,
        } => client::sync_links(
            target.as_deref(),
            client::SyncMode::from_flags(down, hard, force),
            yes,
            &cfg,
        ),
        Command::Reconcile {
            target,
            action,
            yes,
            label,
            choices,
            json: _,
        } => client::flow::cli(
            &client::flow::CliRequest {
                target,
                action: action.action(),
                yes,
                label,
                choices,
            },
            &cfg,
        ),
        Command::Purge {
            project,
            paths,
            yes,
            server,
        } => client::purge_history(&project, &paths, yes, server.as_deref(), &cfg),
        Command::Watch {
            target, interval, ..
        } => {
            let watch_cfg = client::watch::Config {
                interval: interval.map_or(client::watch::DEFAULT_INTERVAL, |s| {
                    Duration::from_secs(s.max(1))
                }),
            };
            client::watch::watch(target.as_deref(), &watch_cfg, &cfg)
        }
        _ => unreachable!("answered above, or not a client command (run_with sends only those)"),
    }
}

impl super::args::ReconcileFlags {
    /// The one action these flags ask for. The first flag set wins, in the order a person would
    /// reach for them: set changes aside, put them back, forget them, take the node's, bring the
    /// node's in; with none it only looks.
    fn action(&self) -> crate::client::flow::Action {
        use crate::client::flow::Action;
        if self.stash {
            Action::Stash
        } else if self.reapply {
            Action::Reapply
        } else if self.discard_stash {
            Action::DiscardStash
        } else if self.take_theirs {
            Action::TakeTheirs {
                push_first: !self.no_push,
            }
        } else if self.apply {
            Action::Apply
        } else {
            Action::Inspect
        }
    }
}

/// `stemma status`: this computer's folders, and the store's state when it has one.
fn status_command(data_dir: Option<PathBuf>, json: bool, remote: bool, cfg: &Path) -> CliResult {
    let env = std::env::var(DATA_DIR_ENV).ok();
    let data = resolve_data_dir(data_dir, env, user_config_path().as_deref()).ok();
    crate::client::status::run(data.as_deref(), json, remote, cfg)
}

/// `stemma tray --print-launchd`: the macOS agent that starts the tray at login.
fn print_tray_launchd() -> CliResult {
    let exe = std::env::current_exe()?;
    let log = crate::client::creds::config_dir()?.join("tray.log");
    print!(
        "{}",
        crate::tray::model::launchd_plist(&exe.display().to_string(), &log.display().to_string())
    );
    Ok(())
}

fn print_watch_launchd(target: Option<&str>) -> CliResult {
    let exe = std::env::current_exe()?.to_string_lossy().into_owned();
    let log = std::env::var("HOME")
        .map(|h| format!("{h}/Library/Logs/stemma-watch.log"))
        .unwrap_or_else(|_| "/tmp/stemma-watch.log".into());
    print!(
        "{}",
        crate::client::watch::launchd_plist(&exe, target, &log)
    );
    eprintln!("Easier: `stemma service install watch` writes and starts this for you.");
    Ok(())
}
