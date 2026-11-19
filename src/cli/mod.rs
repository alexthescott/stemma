//! Command-line interface (`clap` derive). Thin: parsing, prompts and printing
//! only; all behaviour lives in `repo`, `ingest` and `store`.

use crate::repo::{resolve_data_dir, DataDir, Repo, DATA_DIR_ENV};
use crate::APP_NAME;
use clap::Parser;
use std::error::Error;
use std::path::{Path, PathBuf};

mod peer;

mod args;
mod client_cmds;
mod install_cmds;
mod service_cmds;
mod store_cmds;
mod users;
use args::*;
use client_cmds::*;
use store_cmds::*;

type CliResult = Result<(), Box<dyn Error>>;

pub fn run() -> CliResult {
    run_with(Cli::parse())
}

/// `config.toml` in the client config folder: `$STEMMA_CLIENT_DIR` when set (a test node or a
/// second setup on one computer, kept apart from the person's own), else the platform's.
fn user_config_path() -> Option<PathBuf> {
    if let Ok(dir) = crate::client::creds::config_dir() {
        return Some(dir.join("config.toml"));
    }
    Some(
        crate::platform::config_base()?
            .join(APP_NAME)
            .join("config.toml"),
    )
}

fn data_root(flag: Option<PathBuf>) -> Result<PathBuf, Box<dyn Error>> {
    let env = std::env::var(DATA_DIR_ENV).ok();
    Ok(resolve_data_dir(flag, env, user_config_path().as_deref())?)
}

fn open_repo(root: &Path) -> Result<(DataDir, Repo), Box<dyn Error>> {
    let dd = DataDir::open(root)?;
    let repo = Repo::open(&dd)?;
    Ok((dd, repo))
}

/// True when no data directory is configured anywhere (flag, environment or user config), so a
/// plain `stemma serve` has no store to serve and runs sync-only. A directory that is configured
/// but missing or uninitialized is not this case: that stays a clear error.
fn no_store_configured(flag: &Option<PathBuf>) -> bool {
    matches!(
        resolve_data_dir(
            flag.clone(),
            std::env::var(DATA_DIR_ENV).ok(),
            user_config_path().as_deref()
        ),
        Err(crate::repo::DataDirError::NoDataDir)
    )
}

/// `stemma serve` with no store: the sync screens and local API for this computer's folders, and
/// first-run setup. If setup makes a store, this process goes on to serve it, on the same address.
fn serve_client_mode(args: ServeArgs) -> CliResult {
    if !args.bind.ip().is_loopback() {
        return Err(format!(
            "{} is not a loopback address. Without a store on this computer, the sync screens are \
             only served to this computer.",
            args.bind
        )
        .into());
    }
    let cfg = crate::client::creds::config_dir()?;
    let user_config = user_config_path().ok_or("no config folder: HOME is not set")?;
    let setup = crate::server::client_setup::Setup::new(user_config);
    {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()?;
        rt.block_on(crate::server::client_mode::serve(
            cfg,
            args.bind,
            setup.clone(),
        ))?;
    }
    if !setup.created() {
        return Ok(());
    }
    // Setup remembered the new store in the user config, so it resolves like any other.
    store_command(Command::Serve(args), &data_root(None)?)
}

fn run_with(cli: Cli) -> CliResult {
    // The long-running services keep their logs in check before writing to them.
    match &cli.command {
        Command::Serve(_) => crate::logging::start_service_log("serve"),
        Command::Watch { .. } => crate::logging::start_service_log("watch"),
        Command::Tray { .. } => crate::logging::start_service_log("tray"),
        _ => {}
    }
    if matches!(cli.command, Command::Serve(_)) && no_store_configured(&cli.data_dir) {
        let Command::Serve(args) = cli.command else {
            unreachable!("checked above")
        };
        return serve_client_mode(args);
    }
    // Client commands talk to a server over HTTP and never need a local data directory.
    match cli.command {
        command @ (Command::Login { .. }
        | Command::Logout { .. }
        | Command::Whoami { .. }
        | Command::Projects { .. }
        | Command::Link { .. }
        | Command::Links
        | Command::Unlink { .. }
        | Command::Sync { .. }
        | Command::Reconcile { .. }
        | Command::Purge { .. }
        | Command::Watch { .. }
        | Command::Status { .. }
        | Command::Service { .. }
        | Command::Install { .. }
        | Command::Uninstall
        | Command::Open
        | Command::Tray { .. }) => client_command(command, cli.data_dir),
        command => store_command(command, &data_root(cli.data_dir)?),
    }
}

fn human_bytes(n: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut v = n as f64;
    let mut i = 0;
    while v >= 1024.0 && i < UNITS.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{n} B")
    } else {
        format!("{v:.1} {}", UNITS[i])
    }
}

fn short(h: &crate::model::Hash) -> String {
    h.to_hex()[..12].to_owned()
}

#[cfg(test)]
mod tests {

    use super::users::*;

    #[test]
    fn admin_password_file_is_first_line_and_policy_checked() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("pw");
        std::fs::write(&f, "correct horse battery\nsecond line ignored\n").unwrap();
        assert_eq!(password_from_file(&f).unwrap(), "correct horse battery");
        std::fs::write(&f, "correct horse battery\r\n").unwrap();
        assert_eq!(password_from_file(&f).unwrap(), "correct horse battery");
        std::fs::write(&f, "short\n").unwrap();
        assert!(password_from_file(&f).is_err(), "policy applies");
        std::fs::write(&f, "").unwrap();
        assert!(password_from_file(&f).is_err());
        let missing = dir.path().join("nope");
        let err = password_from_file(&missing).unwrap_err().to_string();
        assert!(err.contains("STEMMA_ADMIN_PASSWORD_FILE") && !err.contains("battery"));
    }
}
