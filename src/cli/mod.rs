//! Thin: parsing, prompts and printing only; behaviour lives in `repo`, `ingest` and `store`.

use crate::repo::{resolve_data_dir, DataDir, Repo, DATA_DIR_ENV};
use crate::APP_NAME;
use clap::Parser;
use std::error::Error;
use std::path::{Path, PathBuf};

mod peer;

mod args;
mod client_cmds;
mod install_cmds;
mod launch;
mod service_cmds;
mod store_cmds;
mod users;
use args::{Cli, Command, ServeArgs};
use client_cmds::client_command;
use store_cmds::store_command;

type CliResult = Result<(), Box<dyn Error>>;

pub fn run() -> CliResult {
    run_with(Cli::parse())
}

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
    let from_config = flag.is_none() && env.as_deref().is_none_or(str::is_empty);
    let config = user_config_path();
    let root = resolve_data_dir(flag, env, config.as_deref())?;
    match config.filter(|_| from_config) {
        Some(config) => Ok(follow_store(&config, root)),
        None => Ok(root),
    }
}

/// The store the user config names, followed to its drive's new mount point if it moved; and
/// which node it holds, recorded for next time. why: docs/hosting.md, "When the drive's name changes"
fn follow_store(config: &Path, root: PathBuf) -> PathBuf {
    use crate::repo::{find_moved_store, remember_node_id, remembered_store, repoint_data_dir};
    if DataDir::open(&root).is_ok() {
        if let Some(id) = crate::identity::stored_node_id(&root) {
            if let Err(e) = remember_node_id(config, &root, &id) {
                log_debug!("store", "could not record the store's node id: {e}");
            }
        }
        return root;
    }
    let Some((_, Some(id))) = remembered_store(config) else {
        return root;
    };
    let mounts: Vec<PathBuf> = crate::platform::volumes::mounted()
        .into_iter()
        .map(|(_, p)| p)
        .collect();
    let Some(found) = find_moved_store(&id, &root, &mounts) else {
        return root;
    };
    match repoint_data_dir(config, &root, &found) {
        Ok(()) => log_warn!(
            "store",
            "the store is no longer at {} but its drive is mounted at {}; using it there",
            root.display(),
            found.display()
        ),
        Err(e) => log_warn!(
            "store",
            "found the store at {} but could not update {}: {e}",
            found.display(),
            config.display()
        ),
    }
    found
}

fn open_repo(root: &Path) -> Result<(DataDir, Repo), Box<dyn Error>> {
    let dd = DataDir::open(root)?;
    let repo = Repo::open(&dd)?;
    Ok((dd, repo))
}

/// A configured but missing or uninitialized directory is not this case: that stays an error.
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

/// If first-run setup makes a store, this process goes on to serve it, on the same address.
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
    let Some(command) = cli.command else {
        if launch::started_as_app() {
            return launch::launch();
        }
        <Cli as clap::CommandFactory>::command().print_help()?;
        return Err("give a command, for example `stemma open`".into());
    };
    run_command(Given {
        command,
        data_dir: cli.data_dir,
    })
}

/// [`Cli`] with its command given.
struct Given {
    command: Command,
    data_dir: Option<PathBuf>,
}

fn run_command(cli: Given) -> CliResult {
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
        | Command::Uninstall { .. }
        | Command::Open
        | Command::Window { .. }
        | Command::Launch
        | Command::Tray { .. }) => client_command(command, cli.data_dir),
        command => store_command(command, &data_root(cli.data_dir)?),
    }
}

fn short(h: &crate::model::Hash) -> String {
    h.to_hex()[..12].to_owned()
}

#[cfg(test)]
mod tests {

    use super::users::*;

    #[test]
    fn reconcile_takes_one_action_at_a_time() {
        use clap::Parser;
        let parse = |flags: &[&str]| {
            let mut argv = vec!["stemma", "reconcile", "folder"];
            argv.extend_from_slice(flags);
            super::args::Cli::try_parse_from(argv)
        };
        for one in [
            "--apply",
            "--stash",
            "--reapply",
            "--discard-stash",
            "--take-theirs",
        ] {
            assert!(parse(&[one]).is_ok(), "{one} alone");
        }
        assert!(parse(&[]).is_ok(), "no action inspects");
        assert!(parse(&["--take-theirs", "--no-push"]).is_ok());
        for two in [
            ["--apply", "--reapply"],
            ["--reapply", "--discard-stash"],
            ["--discard-stash", "--take-theirs"],
            ["--take-theirs", "--apply"],
        ] {
            assert!(parse(&two).is_err(), "{two:?} together is refused");
        }
    }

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
