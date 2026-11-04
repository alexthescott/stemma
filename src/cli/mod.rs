//! Command-line interface (`clap` derive). Thin: parsing, prompts and printing
//! only; all behaviour lives in `repo`, `ingest` and `store`.

use crate::ingest::{ingest_dir, IgnoreRules};
use crate::repo::{
    checkout, gc_execute, gc_plan, resolve_data_dir, verify, DataDir, Repo, DATA_DIR_ENV, MAIN_LINE,
};
use crate::server::auth::hash_password;
use crate::APP_NAME;
use clap::{Parser, Subcommand};
use std::error::Error;
use std::io::BufRead;
use std::path::{Path, PathBuf};
use std::time::Duration;

mod peer;

type CliResult = Result<(), Box<dyn Error>>;

#[derive(Parser)]
#[command(name = APP_NAME, version, about = "Versioned, forkable file hub for creatives")]
struct Cli {
    /// Data directory (or set STEMMA_DATA_DIR, or `data_dir` in the user config file).
    #[arg(long, global = true, value_name = "PATH")]
    data_dir: Option<PathBuf>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Create a new store and set the admin password.
    Init {
        /// Name of the admin account.
        #[arg(long, default_value = "admin")]
        admin_name: String,
        /// Read the password from the first line of stdin instead of prompting.
        /// (Containers can instead set STEMMA_ADMIN_PASSWORD_FILE to a file holding it.)
        #[arg(long)]
        password_stdin: bool,
    },
    /// Sign in to a Stemma server from this computer (stores a per-device token).
    Login {
        /// The server, e.g. https://files.example.com or http://stemma.local:8090
        url: String,
        /// Your account name (asked for if omitted).
        #[arg(long)]
        user: Option<String>,
        /// Read the password from the first line of stdin instead of prompting.
        #[arg(long)]
        password_stdin: bool,
        /// What to call this computer in the server's list of devices (default: its host name).
        #[arg(long)]
        device: Option<String>,
        /// How long the sign-in lasts (default 365, at most 3650).
        #[arg(long)]
        expires_days: Option<u64>,
        /// Allow plain http:// to a server on the public internet (your password would be readable).
        #[arg(long)]
        insecure: bool,
    },
    /// Sign this computer out of a server and revoke its token.
    Logout {
        /// Which server (optional when you are signed in to only one).
        url: Option<String>,
    },
    /// Show who you are signed in as.
    Whoami { url: Option<String> },
    /// List the projects you can see on a server (and their lines).
    #[command(alias = "ls")]
    Projects {
        /// Which server (optional when you are signed in to only one).
        url: Option<String>,
    },
    /// Tie a folder on this computer to a project on a server (then `stemma sync` sends it up).
    Link {
        /// The project's name on the server.
        project: String,
        /// The folder to sync. Link a subfolder to sync just that part of a bigger folder.
        #[arg(long)]
        dir: PathBuf,
        /// Which server (optional when you are signed in to only one).
        #[arg(long)]
        server: Option<String>,
        /// The line this folder syncs to (default: `<you>@<this computer>`).
        #[arg(long)]
        line: Option<String>,
        /// Create the project if it does not exist yet.
        #[arg(long)]
        create: bool,
    },
    /// List the folders linked to projects.
    Links,
    /// Stop syncing a folder. Nothing is deleted, locally or on the server.
    Unlink {
        /// The folder path, or the project name.
        target: String,
    },
    /// Send changes in linked folders up to their projects.
    Sync {
        /// Which link (folder path or project name); all of them if omitted.
        target: Option<String>,
        /// Allow a version that removes most of the files (normally refused: it usually
        /// means a drive is unplugged or the path is wrong).
        #[arg(long, conflicts_with = "down")]
        force: bool,
        /// Instead of sending changes up, bring down newer work on the folder's line (for
        /// example from another computer that shares the line). Only onto a folder with no
        /// unsynced changes; it never overwrites or deletes anything it did not sync itself.
        #[arg(long)]
        down: bool,
        /// Hard mode (a preview unless --yes is also given). Pushing: also erase the files this
        /// sync left out from the server's older versions, permanently. With --down: make the
        /// folder identical to the server's version, moving local edits and extra files into
        /// `.stemma-trash/` (never deleting them).
        #[arg(long, alias = "purge-removed")]
        hard: bool,
        /// With --hard: actually do it (the default is to show what would happen).
        #[arg(long, requires = "hard")]
        yes: bool,
    },
    /// Permanently erase files or folders from every version of a project on the server.
    /// Shows what would happen unless --yes is given. Versions get new ids; other projects,
    /// peers and copies on other computers are not touched.
    Purge {
        /// The project's name on the server.
        project: String,
        /// Files or folders inside the project (e.g. `Samples/old` or `bounce.wav`).
        #[arg(required = true)]
        paths: Vec<String>,
        /// Actually erase (the default is a dry run).
        #[arg(long)]
        yes: bool,
        /// Which server (optional when you are signed in to only one).
        #[arg(long)]
        server: Option<String>,
    },
    /// Show this computer's state: the server (if any) and each linked folder. Read-only, and it
    /// works without a network connection.
    Status {
        /// Print JSON (for scripts and the tray) instead of text.
        #[arg(long)]
        json: bool,
        /// Also ask each server and scan each folder: shows unsynced changes, newer work on the
        /// server, and offline servers. Read-only, but needs the network and reads every folder.
        #[arg(long)]
        remote: bool,
    },
    /// Show sync state as a menu-bar icon (macOS): a coloured dot and a menu of folders, with
    /// "Sync now". It runs `stemma status --json --remote` every minute; no sync logic of its own.
    Tray {
        /// Print a macOS launchd agent that opens the tray at login, then exit.
        #[arg(long)]
        print_launchd: bool,
    },
    /// Keep linked folders synced automatically: a change is sent up once the folder has been
    /// quiet for a while. Versions it makes are marked "auto:" and folded in the history.
    Watch {
        /// Which link (folder path or project name); all of them if omitted.
        target: Option<String>,
        /// Seconds without further edits before a change is synced.
        #[arg(long, default_value_t = 30)]
        quiet: u64,
        /// Seconds between checks for changes.
        #[arg(long, default_value_t = 5)]
        interval: u64,
        /// Print a macOS launchd agent that runs this at login, then exit.
        #[arg(long)]
        print_launchd: bool,
    },
    /// Run Stemma at login on macOS (a launchd agent): the server, folder watcher or tray.
    Service {
        #[command(subcommand)]
        command: ServiceCommand,
    },
    /// Manage accounts (invite people, reset passwords).
    User {
        #[command(subcommand)]
        command: UserCommand,
    },
    /// This node's identity (used to pair with other nodes).
    Node {
        #[command(subcommand)]
        command: peer::NodeCommand,
    },
    /// Pair with other nodes and choose what they may read.
    Peer {
        #[command(subcommand)]
        command: peer::PeerCommand,
    },
    /// Manage projects.
    Project {
        #[command(subcommand)]
        command: ProjectCommand,
    },
    /// Ingest a folder as a new version.
    Snapshot {
        project: String,
        #[arg(long)]
        dir: PathBuf,
        #[arg(long, default_value = MAIN_LINE)]
        line: String,
        #[arg(short, long)]
        message: String,
        /// Defaults to $USER.
        #[arg(long)]
        author: Option<String>,
    },
    /// Show version history of a line.
    Log {
        project: String,
        #[arg(long, default_value = MAIN_LINE)]
        line: String,
    },
    /// Start a new line at a snapshot (same project).
    Fork {
        project: String,
        /// Snapshot id (or unique prefix) or line name.
        #[arg(long)]
        from: String,
        #[arg(long)]
        line: String,
    },
    /// Create a new project from a snapshot, sharing all data.
    ForkProject {
        project: String,
        #[arg(long)]
        from: String,
        #[arg(long)]
        name: String,
    },
    /// Bring one line's work into another, file by file. Shows what would happen unless
    /// --yes is given. Files only one side changed are taken automatically; files both sides
    /// changed are conflicts you choose between (nothing is ever overwritten silently).
    Merge {
        project: String,
        /// The line whose work you want to bring in.
        from: String,
        /// The line that receives it.
        #[arg(long, default_value = MAIN_LINE)]
        into: String,
        /// Actually merge (the default is to show what would happen).
        #[arg(long)]
        yes: bool,
        /// For this conflicting path keep the version on the receiving line. Repeatable.
        #[arg(long = "ours", value_name = "PATH")]
        ours: Vec<String>,
        /// For this conflicting path take the version from the other line. Repeatable.
        #[arg(long = "theirs", value_name = "PATH")]
        theirs: Vec<String>,
        /// For this conflicting path keep ours and add theirs beside it under a new name.
        #[arg(long = "both", value_name = "PATH")]
        both: Vec<String>,
        /// Settle every conflict not named above the same way: ours, theirs or both.
        #[arg(long, value_name = "CHOICE")]
        take: Option<String>,
        #[arg(short, long)]
        message: Option<String>,
        /// Defaults to $USER.
        #[arg(long)]
        author: Option<String>,
    },
    /// Write a version out as real files into an empty directory.
    Checkout {
        project: String,
        /// Snapshot id (or unique prefix) or line name.
        reference: String,
        #[arg(long)]
        to: PathBuf,
    },
    /// Start the web server.
    Serve {
        #[arg(long, default_value = "127.0.0.1:8080")]
        bind: std::net::SocketAddr,
        /// Required to bind a non-loopback address (the app speaks plain HTTP; put
        /// Tailscale or a TLS-terminating proxy in front).
        #[arg(long)]
        allow_remote: bool,
        /// Always mark cookies Secure (when a proxy terminates HTTPS).
        #[arg(long)]
        secure_cookies: bool,
        /// Trust the last X-Forwarded-For entry as the client address. Only behind your own
        /// reverse proxy (e.g. Caddy); otherwise anyone could forge it and dodge rate limits.
        #[arg(long)]
        trust_proxy: bool,
        /// Do not build waveforms and thumbnails ahead of time; make them only when a file is
        /// first opened.
        #[arg(long)]
        no_prebuild: bool,
    },
    /// Copy the whole store to another folder or drive. Incremental, checked as it copies, and
    /// safe while the server is running. The copy is itself a store (`stemma verify --data-dir`).
    Backup {
        /// The backup folder (empty, or a previous backup made by this command).
        #[arg(long)]
        to: PathBuf,
        /// Also remove from the backup what the store has since dropped (gc, purge, delete).
        /// Without this a backup only grows.
        #[arg(long)]
        mirror: bool,
        /// Re-read what is already in the backup and recopy anything damaged (slow).
        #[arg(long)]
        deep: bool,
        /// Afterwards, rehash everything in the backup (slow on a big store).
        #[arg(long)]
        verify: bool,
    },
    /// Rehash stored objects and report corruption or missing data.
    Verify {
        #[arg(long)]
        project: Option<String>,
    },
    /// Find (and with --delete, remove) objects no snapshot can reach.
    Gc {
        /// Actually delete. Without this flag gc only reports (dry run).
        #[arg(long)]
        delete: bool,
        /// Never touch unreachable objects younger than this (protects in-flight snapshots).
        #[arg(long, default_value_t = 3600)]
        grace_secs: u64,
    },
    /// Manage the derived-preview cache (thumbnails, waveforms, audio proxies).
    Previews {
        #[command(subcommand)]
        command: PreviewsCommand,
    },
}

#[derive(Subcommand)]
enum PreviewsCommand {
    /// Shrink previews/ to a size budget, oldest files first. Dry run unless --delete.
    Prune {
        /// Keep at most this many megabytes of previews.
        #[arg(long, value_name = "MB")]
        max_mb: u64,
        /// Actually delete. Without this flag prune only reports.
        #[arg(long)]
        delete: bool,
    },
}

#[derive(Subcommand)]
enum ServiceCommand {
    /// Install (or replace) the agent and start it. Takes effect at every login.
    Install {
        kind: crate::service::Kind,
        /// serve: address to listen on.
        #[arg(long, default_value = "127.0.0.1:8080")]
        bind: std::net::SocketAddr,
        /// serve: allow a non-loopback address (see `stemma serve --help`).
        #[arg(long)]
        allow_remote: bool,
        /// serve: mark cookies Secure (when HTTPS is terminated in front, e.g. tailscale serve).
        #[arg(long)]
        secure_cookies: bool,
        /// serve: trust X-Forwarded-For from a reverse proxy.
        #[arg(long)]
        trust_proxy: bool,
        /// serve: do not wrap the server in `caffeinate -s` (which keeps the Mac awake).
        #[arg(long)]
        no_caffeinate: bool,
        /// watch: only this link (folder path or project name); all links if omitted.
        #[arg(long)]
        target: Option<String>,
        /// Write the agent file but do not start it.
        #[arg(long)]
        no_load: bool,
        /// Only print the agent file; change nothing.
        #[arg(long)]
        print: bool,
    },
    /// Stop an agent and remove it.
    Uninstall { kind: crate::service::Kind },
    /// Show which agents are installed and running.
    Status,
}

const DEFAULT_BASE_URL: &str = "http://127.0.0.1:8080";

#[derive(Subcommand)]
enum UserCommand {
    /// Create an account and print a one-time invite link (valid 7 days).
    Add {
        name: String,
        /// Give the account admin rights (sees every project, manages users).
        #[arg(long)]
        admin: bool,
        /// Address people use to reach this server; only used to print the link.
        #[arg(long, default_value = DEFAULT_BASE_URL)]
        base_url: String,
    },
    /// Print a fresh invite link for an existing account (also resets a forgotten password).
    Invite {
        name: String,
        #[arg(long, default_value = DEFAULT_BASE_URL)]
        base_url: String,
    },
    List,
    /// Set a password directly.
    Passwd {
        name: String,
        /// Read the password from the first line of stdin instead of prompting.
        #[arg(long)]
        password_stdin: bool,
    },
    Remove {
        name: String,
    },
    /// Change an account's role: admin or member.
    Role {
        name: String,
        role: String,
    },
}

#[derive(Subcommand)]
enum ProjectCommand {
    Create {
        name: String,
    },
    List,
    /// Give someone access to a project (default: view only).
    Share {
        name: String,
        user: String,
        /// viewer, editor or owner.
        #[arg(long, default_value = "viewer")]
        access: String,
    },
    /// Take someone's access to a project away.
    Unshare {
        name: String,
        user: String,
    },
    /// Who has access to a project.
    Members {
        name: String,
    },
    /// Hide a project and make it read-only. Keeps all history and files; undo with `restore`.
    Archive {
        name: String,
    },
    /// Bring an archived project back.
    Restore {
        name: String,
    },
    /// Permanently delete a project's history. Shows what would happen unless --yes is given.
    /// Files are not removed here; run `stemma gc --delete` afterwards to reclaim space.
    /// (The web UI's permanent delete also frees the files straight away.)
    Delete {
        name: String,
        /// Actually delete (the default is a dry run).
        #[arg(long)]
        yes: bool,
    },
    /// Show or extend a project's ignore patterns (basename globs; trailing / = directories only).
    Ignore {
        name: String,
        /// Pattern to add to the current list. Repeatable.
        #[arg(long = "add")]
        add: Vec<String>,
    },
}

pub fn run() -> CliResult {
    run_with(Cli::parse())
}

fn user_config_path() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
    Some(base.join(APP_NAME).join("config.toml"))
}

fn data_root(flag: Option<PathBuf>) -> Result<PathBuf, Box<dyn Error>> {
    let env = std::env::var(DATA_DIR_ENV).ok();
    Ok(resolve_data_dir(flag, env, user_config_path().as_deref())?)
}

fn service_command(command: ServiceCommand, data_dir: Option<PathBuf>) -> CliResult {
    use crate::service::{self, Kind, Spec, State};
    let home = service::home_dir()?;
    match command {
        ServiceCommand::Install {
            kind,
            bind,
            allow_remote,
            secure_cookies,
            trust_proxy,
            no_caffeinate,
            target,
            no_load,
            print,
        } => {
            let exe = std::env::current_exe()?.to_string_lossy().into_owned();
            if exe.contains("/target/debug/") || exe.contains("/target/release/") {
                eprintln!(
                    "note: this agent will run {exe}, a build-folder binary that `cargo clean` removes; \
                     for a permanent install copy it somewhere stable (e.g. /usr/local/bin) and run `service install` from there"
                );
            }
            let mut args = Vec::new();
            match kind {
                Kind::Serve => {
                    // The agent runs with no shell, so the data directory must be spelled out
                    // and absolute. Refuse now (rather than fail at every login) if it is not a
                    // store, or if the drive is unplugged.
                    let root = data_root(data_dir)?;
                    DataDir::open(&root)?;
                    let root = std::fs::canonicalize(&root)?;
                    args.extend(["--data-dir".into(), root.to_string_lossy().into_owned()]);
                    args.extend(["serve".into(), "--bind".into(), bind.to_string()]);
                    if !bind.ip().is_loopback() && !allow_remote {
                        return Err(format!(
                            "{bind} is not a loopback address; add --allow-remote to expose Stemma beyond this machine"
                        )
                        .into());
                    }
                    for (on, flag) in [
                        (allow_remote, "--allow-remote"),
                        (secure_cookies, "--secure-cookies"),
                        (trust_proxy, "--trust-proxy"),
                    ] {
                        if on {
                            args.push(flag.into());
                        }
                    }
                }
                Kind::Watch => {
                    args.push("watch".into());
                    args.extend(target);
                }
                Kind::Tray => args.push("tray".into()),
            }
            let spec = Spec {
                kind,
                exe,
                args,
                caffeinate: kind == Kind::Serve && !no_caffeinate,
                log: service::log_path(&home, kind).display().to_string(),
            };
            if print {
                print!("{}", service::plist(&spec));
                return Ok(());
            }
            let path = service::install(&spec, &home, !no_load)?;
            println!("wrote {}", path.display());
            if no_load {
                println!("not started; it will start at next login (or: launchctl bootstrap gui/$(id -u) {})", path.display());
            } else {
                println!(
                    "started; it will start again at every login. Log: {}",
                    spec.log
                );
            }
            if kind == Kind::Serve {
                println!(
                    "The Mac Mini should log in automatically after a restart (System Settings > Users & Groups).\n\
                     If the drive is unplugged the server keeps retrying every 30 seconds until it is back."
                );
            }
        }
        ServiceCommand::Uninstall { kind } => {
            if service::uninstall(kind, &home, true)? {
                println!("{} stopped and removed", kind.label());
            } else {
                println!("{} was not installed", kind.label());
            }
        }
        ServiceCommand::Status => {
            for kind in Kind::ALL {
                let text = match service::state(kind, &home) {
                    State::NotInstalled => "not installed".to_owned(),
                    State::Installed => "installed, not running".to_owned(),
                    State::Running(Some(pid)) => format!("running (pid {pid})"),
                    State::Running(None) => "running".to_owned(),
                };
                println!("{:<18} {text}", kind.label());
            }
        }
    }
    Ok(())
}

/// How `stemma log` words who vouches for a version.
fn sig_text(s: &crate::repo::SigStatus) -> String {
    use crate::repo::SigStatus::*;
    match s {
        ThisNode => "by this node".to_owned(),
        Peer(n) => format!("by peer {n}"),
        UnknownKey(k) => format!(
            "by a key you have not paired with ({})",
            crate::peer::identity::fingerprint(k)
        ),
        Unsigned => "no (nobody vouches for this version)".to_owned(),
    }
}

fn open_repo(root: &Path) -> Result<(DataDir, Repo), Box<dyn Error>> {
    let dd = DataDir::open(root)?;
    let repo = Repo::open(&dd)?;
    Ok((dd, repo))
}

fn run_with(cli: Cli) -> CliResult {
    // Client commands talk to a server over HTTP and never need a local data directory.
    let command = match cli.command {
        Command::Login {
            url,
            user,
            password_stdin,
            device,
            expires_days,
            insecure,
        } => {
            return crate::client::login(
                crate::client::LoginRequest {
                    url,
                    user,
                    password_stdin,
                    device,
                    expires_days,
                    insecure,
                },
                &crate::client::creds::config_dir()?,
            );
        }
        Command::Logout { url } => {
            return crate::client::logout(url.as_deref(), &crate::client::creds::config_dir()?);
        }
        Command::Whoami { url } => {
            return crate::client::whoami(url.as_deref(), &crate::client::creds::config_dir()?);
        }
        Command::Projects { url } => {
            return crate::client::list_projects(
                url.as_deref(),
                &crate::client::creds::config_dir()?,
            );
        }
        Command::Link {
            project,
            dir,
            server,
            line,
            create,
        } => {
            return crate::client::link(
                crate::client::LinkRequest {
                    project,
                    dir,
                    server,
                    line,
                    create,
                },
                &crate::client::creds::config_dir()?,
            );
        }
        Command::Status { json, remote } => {
            let env = std::env::var(DATA_DIR_ENV).ok();
            let data =
                resolve_data_dir(cli.data_dir.clone(), env, user_config_path().as_deref()).ok();
            return crate::client::status::run(
                data.as_deref(),
                json,
                remote,
                &crate::client::creds::config_dir()?,
            );
        }
        Command::Tray { print_launchd } => {
            if print_launchd {
                let exe = std::env::current_exe()?;
                let log = crate::client::creds::config_dir()?.join("tray.log");
                print!(
                    "{}",
                    crate::tray::model::launchd_plist(
                        &exe.display().to_string(),
                        &log.display().to_string()
                    )
                );
                return Ok(());
            }
            return crate::tray::run();
        }
        Command::Service { command } => {
            return service_command(command, cli.data_dir.clone());
        }
        Command::Links => return crate::client::list_links(&crate::client::creds::config_dir()?),
        Command::Unlink { target } => {
            return crate::client::unlink(&target, &crate::client::creds::config_dir()?);
        }
        Command::Sync {
            target,
            force,
            down,
            hard,
            yes,
        } => {
            return crate::client::sync_links(
                target.as_deref(),
                force,
                down,
                hard,
                yes,
                &crate::client::creds::config_dir()?,
            );
        }
        Command::Purge {
            project,
            paths,
            yes,
            server,
        } => {
            return crate::client::purge_history(
                &project,
                &paths,
                yes,
                server.as_deref(),
                &crate::client::creds::config_dir()?,
            );
        }
        Command::Watch {
            target,
            quiet,
            interval,
            print_launchd,
        } => {
            if print_launchd {
                let exe = std::env::current_exe()?.to_string_lossy().into_owned();
                let log = std::env::var("HOME")
                    .map(|h| format!("{h}/Library/Logs/stemma-watch.log"))
                    .unwrap_or_else(|_| "/tmp/stemma-watch.log".into());
                print!(
                    "{}",
                    crate::client::watch::launchd_plist(&exe, target.as_deref(), &log)
                );
                eprintln!("Easier: `stemma service install watch` writes and starts this for you.");
                return Ok(());
            }
            let cfg = crate::client::watch::Config {
                interval: std::time::Duration::from_secs(interval.max(1)),
                quiet: std::time::Duration::from_secs(quiet),
                ..Default::default()
            };
            return crate::client::watch::watch(
                target.as_deref(),
                &cfg,
                &crate::client::creds::config_dir()?,
            );
        }
        other => other,
    };
    let root = data_root(cli.data_dir)?;
    match command {
        Command::Login { .. }
        | Command::Logout { .. }
        | Command::Whoami { .. }
        | Command::Projects { .. }
        | Command::Link { .. }
        | Command::Links
        | Command::Unlink { .. }
        | Command::Sync { .. }
        | Command::Purge { .. }
        | Command::Watch { .. }
        | Command::Status { .. }
        | Command::Service { .. }
        | Command::Tray { .. } => {
            unreachable!("client commands return before a data directory is resolved")
        }
        Command::Init {
            admin_name,
            password_stdin,
        } => init(&root, &admin_name, password_stdin),
        Command::User { command } => {
            let (_dd, mut repo) = open_repo(&root)?;
            user_command(&mut repo, command)
        }
        Command::Node { command } => {
            let dd = DataDir::open(&root)?;
            peer::node_command(&dd, command)
        }
        Command::Peer { command } => {
            let (dd, mut repo) = open_repo(&root)?;
            peer::peer_command(&dd, &mut repo, command)
        }
        Command::Project { command } => {
            let (_dd, mut repo) = open_repo(&root)?;
            match command {
                ProjectCommand::Create { name } => {
                    repo.create_project(&name)?;
                    println!("created project {name:?} with line {MAIN_LINE:?}");
                }
                ProjectCommand::Share { name, user, access } => {
                    let pid = repo.project_id(&name)?;
                    let level = crate::repo::Access::parse_grantable(&access)?;
                    repo.set_member(pid, &user, level)?;
                    println!("{user} now has {} access to {name:?}", level.as_str());
                }
                ProjectCommand::Unshare { name, user } => {
                    let pid = repo.project_id(&name)?;
                    repo.remove_member(pid, &user)?;
                    println!("{user} no longer has access to {name:?}");
                }
                ProjectCommand::Members { name } => {
                    let pid = repo.project_id(&name)?;
                    let members = repo.members(pid)?;
                    if members.is_empty() {
                        println!("(only admins)");
                    }
                    for m in members {
                        let note = if m.pending {
                            "  (invited, not set up yet)"
                        } else {
                            ""
                        };
                        println!("{:<24} {}{note}", m.user, m.access.as_str());
                    }
                }
                ProjectCommand::Archive { name } => {
                    let pid = repo.project_id(&name)?;
                    repo.archive_project(pid)?;
                    println!("archived {name:?}: hidden and read-only; history and files are kept (undo: stemma project restore {name:?})");
                }
                ProjectCommand::Restore { name } => {
                    let pid = repo.project_id(&name)?;
                    repo.restore_project(pid)?;
                    println!("restored {name:?}");
                }
                ProjectCommand::Delete { name, yes } => {
                    let pid = repo.project_id(&name)?;
                    let plan = if yes {
                        repo.delete_project(pid)?
                    } else {
                        repo.plan_delete_project(pid)?
                    };
                    let verb = if yes { "deleted" } else { "would delete" };
                    println!(
                        "{verb} project {name:?}: {} snapshot(s) removed, {} kept because other projects' history runs through them",
                        plan.snapshots_removed, plan.snapshots_kept
                    );
                    if !plan.forks.is_empty() {
                        println!("forks of it keep working: {}", plan.forks.join(", "));
                    }
                    if yes {
                        println!("files stay on disk until `stemma gc --delete`");
                    } else {
                        println!("dry run: nothing deleted (pass --yes to delete)");
                    }
                }
                ProjectCommand::Ignore { name, add } => {
                    let pid = repo.project_id(&name)?;
                    let mut patterns = repo.ignore_rules(pid)?.patterns().to_vec();
                    if !add.is_empty() {
                        patterns.extend(add);
                        repo.set_ignore_rules(pid, &IgnoreRules::new(patterns.clone()))?;
                    }
                    for p in repo.ignore_rules(pid)?.patterns() {
                        println!("{}", p.escape_debug());
                    }
                }
                ProjectCommand::List => {
                    for p in repo.projects()? {
                        match p.forked_from {
                            Some((_, snap)) => {
                                println!("{}  (forked from {})", p.name, short(&snap))
                            }
                            None => println!("{}", p.name),
                        }
                    }
                    for a in repo.archived_projects_for(0, crate::repo::Role::Admin)? {
                        println!("{}  (archived)", a.project.name);
                    }
                }
            }
            Ok(())
        }
        Command::Snapshot {
            project,
            dir,
            line,
            message,
            author,
        } => {
            let (dd, mut repo) = open_repo(&root)?;
            let pid = repo.project_id(&project)?;
            let rules = repo.ignore_rules(pid)?;
            let out = ingest_dir(repo.blobs(), &dir, &rules, &[dd.root().to_owned()])?;
            for w in &out.warnings {
                eprintln!("warning: {w}");
            }
            let author = author
                .or_else(|| std::env::var("USER").ok())
                .unwrap_or_else(|| "unknown".into());
            let id = repo.commit(pid, &line, &out.manifest, &author, &message)?;
            println!("{}  {} files, {} bytes", id, out.files, out.bytes);
            Ok(())
        }
        Command::Log { project, line } => {
            let (_dd, repo) = open_repo(&root)?;
            let pid = repo.project_id(&project)?;
            let log = repo.log(pid, &line)?;
            if log.is_empty() {
                println!("(no versions yet)");
            }
            let ids: Vec<_> = log.iter().map(|i| i.id).collect();
            let sigs = repo.signature_status(&ids)?;
            for info in log {
                let s = &info.snapshot;
                println!("snapshot {}", info.id);
                println!("author   {}", s.author);
                println!("signed   {}", sig_text(&sigs[&info.id]));
                println!("date     {}", s.timestamp);
                if let Some(first) = s.parents.first() {
                    println!("parent   {}", short(first));
                }
                println!("\n    {}\n", s.message);
            }
            Ok(())
        }
        Command::Fork {
            project,
            from,
            line,
        } => {
            let (_dd, mut repo) = open_repo(&root)?;
            let pid = repo.project_id(&project)?;
            let snap = repo.fork_line(pid, &from, &line)?;
            println!("line {line:?} now points at {}", short(&snap));
            Ok(())
        }
        Command::ForkProject {
            project,
            from,
            name,
        } => {
            let (_dd, mut repo) = open_repo(&root)?;
            let pid = repo.project_id(&project)?;
            repo.fork_project(pid, &from, &name)?;
            println!("created project {name:?} forked from {project:?} (no data copied)");
            Ok(())
        }
        Command::Merge {
            project,
            from,
            into,
            yes,
            ours,
            theirs,
            both,
            take,
            message,
            author,
        } => {
            use crate::repo::{AutoKind, MergeState, Resolution};
            let (_dd, mut repo) = open_repo(&root)?;
            let pid = repo.project_id(&project)?;
            let preview = repo.merge_preview(pid, &into, &from)?;
            let mut resolutions = std::collections::HashMap::new();
            let default = match take.as_deref() {
                None => None,
                Some("ours") => Some(Resolution::Ours),
                Some("theirs") => Some(Resolution::Theirs),
                Some("both") => Some(Resolution::Both),
                Some(other) => {
                    return Err(
                        format!("--take must be ours, theirs or both, not {other:?}").into(),
                    )
                }
            };
            for (paths, r) in [
                (&ours, Resolution::Ours),
                (&theirs, Resolution::Theirs),
                (&both, Resolution::Both),
            ] {
                for p in paths {
                    if !preview.conflicts.iter().any(|c| &c.path == p) {
                        return Err(format!("{p:?} is not one of the conflicting files").into());
                    }
                    if resolutions.insert(p.clone(), r).is_some() {
                        return Err(format!("{p:?} was given more than one choice").into());
                    }
                }
            }
            if let Some(r) = default {
                for c in &preview.conflicts {
                    resolutions.entry(c.path.clone()).or_insert(r);
                }
            }
            match preview.state {
                MergeState::UpToDate => {
                    println!("{into:?} already contains everything in {from:?}; nothing to do");
                    return Ok(());
                }
                MergeState::FastForward => println!(
                    "{into:?} has nothing {from:?} lacks, so it just moves forward to {} (no new version)",
                    short(&preview.theirs)
                ),
                MergeState::Diverged => {
                    println!("{from:?} and {into:?} both have changes the other lacks.");
                    for a in &preview.auto {
                        let verb = match a.kind {
                            AutoKind::Added => "adds",
                            AutoKind::Modified => "changes",
                            AutoKind::Deleted => "removes",
                        };
                        println!("  {from} {verb} {}", a.path);
                    }
                    let side = |e: &Option<crate::model::ManifestEntry>| match e {
                        Some(e) => format!("{} bytes", e.size),
                        None => "deleted".to_owned(),
                    };
                    for c in &preview.conflicts {
                        let chosen = match resolutions.get(&c.path) {
                            Some(Resolution::Ours) => "-> keep ours",
                            Some(Resolution::Theirs) => "-> take theirs",
                            Some(Resolution::Both) => "-> keep both",
                            None => "-> CHOOSE",
                        };
                        println!(
                            "  CONFLICT {}  (ours: {}, theirs: {})  {chosen}",
                            c.path,
                            side(&c.ours),
                            side(&c.theirs)
                        );
                    }
                }
            }
            let unresolved = preview
                .conflicts
                .iter()
                .filter(|c| !resolutions.contains_key(&c.path))
                .count();
            if unresolved > 0 {
                println!(
                    "{unresolved} conflict(s) need a choice: --ours/--theirs/--both <path>, or --take ours|theirs|both for all"
                );
            }
            if !yes {
                println!("dry run: nothing merged (pass --yes to merge)");
                return Ok(());
            }
            if unresolved > 0 {
                return Err("resolve the conflicts above first".into());
            }
            let author = author
                .or_else(|| std::env::var("USER").ok())
                .unwrap_or_else(|| "unknown".into());
            let message = message.unwrap_or_else(|| format!("Merge {from} into {into}"));
            let out = repo.apply_merge(pid, &into, &from, &resolutions, &author, &message)?;
            if out.fast_forward {
                println!("{into:?} moved forward to {}", short(&out.snapshot));
            } else {
                println!("merged into {into:?} as {}", short(&out.snapshot));
            }
            Ok(())
        }
        Command::Checkout {
            project,
            reference,
            to,
        } => {
            let (_dd, repo) = open_repo(&root)?;
            let pid = repo.project_id(&project)?;
            let snap = repo.resolve(pid, &reference)?;
            let r = checkout(&repo, &snap, &to)?;
            println!(
                "restored {} files ({} bytes) to {}",
                r.files,
                r.bytes,
                to.display()
            );
            Ok(())
        }
        Command::Verify { project } => {
            let (_dd, repo) = open_repo(&root)?;
            let pid = project.as_deref().map(|p| repo.project_id(p)).transpose()?;
            let report = verify(&repo, pid)?;
            for issue in &report.issues {
                println!("PROBLEM: {issue}");
            }
            println!(
                "checked {} snapshots, {} chunk reads: {}",
                report.snapshots,
                report.chunks_checked,
                if report.is_ok() {
                    "all OK".to_owned()
                } else {
                    format!("{} problem(s)", report.issues.len())
                }
            );
            if report.is_ok() {
                Ok(())
            } else {
                Err("verification failed".into())
            }
        }
        Command::Backup {
            to,
            mirror,
            deep,
            verify: verify_after,
        } => {
            let dd = DataDir::open(&root)?;
            let report = crate::repo::backup(
                &dd,
                &to,
                &crate::repo::BackupOptions { mirror, deep },
                &mut |p| {
                    eprintln!(
                        "  {}/{} objects checked, {} copied so far",
                        p.done,
                        p.total,
                        human_bytes(p.copied_bytes)
                    )
                },
            )?;
            println!(
                "copied {} objects ({}), {} already in the backup{}",
                report.copied,
                human_bytes(report.copied_bytes),
                report.already_there,
                if mirror {
                    format!(", {} removed", report.removed)
                } else {
                    String::new()
                }
            );
            if !report.is_ok() {
                for id in &report.corrupt {
                    println!("PROBLEM: object {id} in the store is corrupt; not copied");
                }
                return Err(
                    "the store has damaged objects, so the backup was not completed (the previous backup is untouched). Run `stemma verify`".into(),
                );
            }
            if verify_after {
                let bdd = DataDir::open(&to)?;
                let brepo = Repo::open(&bdd)?;
                let v = verify(&brepo, None)?;
                for issue in &v.issues {
                    println!("PROBLEM in backup: {issue}");
                }
                if !v.is_ok() {
                    return Err("the backup failed verification".into());
                }
                println!("backup verified: {} snapshots, all OK", v.snapshots);
            } else {
                println!(
                    "done. Check it any time with: stemma verify --data-dir {}",
                    to.display()
                );
            }
            Ok(())
        }
        Command::Serve {
            bind,
            allow_remote,
            secure_cookies,
            trust_proxy,
            no_prebuild,
        } => {
            if !bind.ip().is_loopback() {
                if !allow_remote {
                    return Err(format!(
                        "{bind} is not a loopback address; pass --allow-remote to expose Stemma beyond this machine"
                    )
                    .into());
                }
                eprintln!(
                    "WARNING: serving plain HTTP on {bind}. Anyone who can reach this address can attempt to log in. \
                     Prefer Tailscale or a TLS-terminating reverse proxy."
                );
            }
            let dd = DataDir::open(&root)?;
            let _lock = dd.lock_exclusive()?;
            let rt = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()?;
            rt.block_on(crate::server::serve(
                &dd,
                bind,
                crate::server::ServeOptions {
                    secure_cookies,
                    trust_proxy,
                    passkey_localhost_port: None,
                    prebuild_previews: !no_prebuild,
                },
            ))
        }
        Command::Gc { delete, grace_secs } => {
            let dd = DataDir::open(&root)?;
            // Exclusive: no server may be running while objects are removed.
            let _lock = dd.lock_exclusive()?;
            let repo = Repo::open(&dd)?;
            let plan = gc_plan(&repo, Duration::from_secs(grace_secs))?;
            println!(
                "{} objects reachable; {} unreachable ({} bytes); {} unreachable but too recent to touch",
                plan.reachable,
                plan.garbage.len(),
                plan.garbage_bytes(),
                plan.too_young
            );
            if !delete {
                println!(
                    "dry run: nothing deleted (pass --delete to remove the unreachable objects)"
                );
            } else {
                println!("deleted {} objects", gc_execute(&repo, &plan)?);
            }
            Ok(())
        }
        Command::Previews {
            command: PreviewsCommand::Prune { max_mb, delete },
        } => {
            let dd = DataDir::open(&root)?;
            // Exclusive: the server's preview workers must not be writing meanwhile.
            let _lock = dd.lock_exclusive()?;
            let mut repo = Repo::open(&dd)?;
            let plan =
                crate::preview::prune::plan(&dd.previews_dir(), max_mb.saturating_mul(1 << 20));
            println!(
                "{} preview files ({} bytes); {} to evict ({} bytes)",
                plan.total_files,
                plan.total_bytes,
                plan.evict.len(),
                plan.evict_bytes()
            );
            if !delete {
                println!("dry run: nothing deleted (pass --delete to evict them)");
            } else {
                let n = crate::preview::prune::execute(&mut repo, &plan)?;
                println!("deleted {n} files; they will be regenerated when next viewed");
            }
            Ok(())
        }
    }
}

/// Password from stdin or an echo-free prompt (asked twice), checked against the policy.
fn read_new_password(from_stdin: bool, who: &str) -> Result<String, Box<dyn Error>> {
    let password = if from_stdin {
        let mut line = String::new();
        std::io::stdin().lock().read_line(&mut line)?;
        line.trim_end_matches(['\r', '\n']).to_owned()
    } else {
        let first = rpassword::prompt_password(format!("{who} password: "))?;
        if first != rpassword::prompt_password("Repeat password: ")? {
            return Err("passwords do not match".into());
        }
        first
    };
    crate::server::auth::check_password_policy(&password)?;
    Ok(password)
}

fn print_invite(name: &str, token: &str, base_url: &str) {
    println!("Send {name} this link (single use, valid 7 days):");
    println!("  {}/#/invite/{token}", base_url.trim_end_matches('/'));
    println!("They choose their own password; you never see it.");
}

fn user_command(repo: &mut Repo, command: UserCommand) -> CliResult {
    use crate::repo::Role;
    use crate::server::accounts::{new_invite, INVITE_TTL_SECS};
    match command {
        UserCommand::Add {
            name,
            admin,
            base_url,
        } => {
            let role = if admin { Role::Admin } else { Role::Member };
            let (token, hash) = new_invite();
            repo.add_pending_user(&name, role)?;
            repo.create_invite(&name, &hash, repo.now() + INVITE_TTL_SECS)?;
            println!("Created {} {name:?}.", role.as_str());
            print_invite(&name, &token, &base_url);
        }
        UserCommand::Invite { name, base_url } => {
            let (token, hash) = new_invite();
            repo.create_invite(&name, &hash, repo.now() + INVITE_TTL_SECS)?;
            print_invite(&name, &token, &base_url);
        }
        UserCommand::List => {
            for u in repo.list_users()? {
                let note = if u.pending {
                    "  (invited, not set up yet)"
                } else {
                    ""
                };
                println!("{:<24} {}{note}", u.name, u.role.as_str());
            }
        }
        UserCommand::Passwd {
            name,
            password_stdin,
        } => {
            let password = read_new_password(password_stdin, &name)?;
            repo.set_password(&name, &crate::server::auth::hash_password(&password)?, None)?;
            println!("password updated; {name} was signed out everywhere");
        }
        UserCommand::Remove { name } => {
            repo.remove_user(&name)?;
            println!("removed {name}");
        }
        UserCommand::Role { name, role } => {
            repo.set_role(&name, Role::try_parse(&role)?)?;
            println!("{name} is now {role}");
        }
    }
    Ok(())
}

/// Environment variable naming a file whose first line is the admin password (for containers
/// and provisioning scripts, where there is no terminal and a secret file beats a command line).
pub const ADMIN_PASSWORD_FILE_ENV: &str = "STEMMA_ADMIN_PASSWORD_FILE";

/// First line of `path`, without the line ending, checked against the password policy.
fn password_from_file(path: &Path) -> Result<String, Box<dyn Error>> {
    let text = std::fs::read_to_string(path).map_err(|e| {
        format!(
            "cannot read {ADMIN_PASSWORD_FILE_ENV} ({}): {e}",
            path.display()
        )
    })?;
    let password = text.lines().next().unwrap_or("").to_owned();
    crate::server::auth::check_password_policy(&password)?;
    Ok(password)
}

fn init(root: &Path, admin_name: &str, password_stdin: bool) -> CliResult {
    let from_file = std::env::var_os(ADMIN_PASSWORD_FILE_ENV).filter(|v| !v.is_empty());
    let password = match from_file {
        Some(file) if !password_stdin => password_from_file(Path::new(&file))?,
        _ => read_new_password(password_stdin, "Admin")?,
    };
    let hash = hash_password(&password)?;
    let dd = DataDir::init(root)?;
    let mut repo = Repo::open(&dd)?;
    repo.create_user(admin_name, &hash)?;
    println!("initialized store at {}", root.display());
    Ok(())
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
    use super::*;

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
