//! Command-line interface (`clap` derive). Thin: parsing, prompts and printing
//! only; all behaviour lives in `repo`, `ingest` and `store`.

use crate::ingest::{ingest_dir, IgnoreRules};
use crate::repo::{
    checkout, gc_execute, gc_plan, resolve_data_dir, verify, DataDir, Repo, DATA_DIR_ENV, MAIN_LINE,
};
use crate::server::auth::hash_password;
use crate::APP_NAME;
use clap::{Args, Parser, Subcommand};
use std::error::Error;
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
    /// Look at, and reconcile, a linked folder that has drifted from its line: what changed
    /// here, what the node has, and how to bring them together. Prints JSON. Changes nothing
    /// unless one of the action flags is given, and those need --yes where they alter files.
    Reconcile {
        /// Folder path or project name of the link.
        target: String,
        /// Bring the node's newer version in without losing local changes (preview without --yes).
        #[arg(long)]
        apply: bool,
        /// Set this folder's changes aside and bring it to the node's newest version.
        #[arg(long, conflicts_with_all = ["apply", "reapply"])]
        stash: bool,
        /// Put a stash back on top of the folder (preview without --yes).
        #[arg(long)]
        reapply: bool,
        /// Forget the waiting stash (the copies stay in `.stemma-trash/`).
        #[arg(long)]
        discard_stash: bool,
        /// Make the folder match the node's newest version. Pushes local changes first.
        #[arg(long)]
        take_theirs: bool,
        /// With --take-theirs: do not push local changes first (they stay in `.stemma-trash/`).
        #[arg(long, requires = "take_theirs")]
        no_push: bool,
        /// Actually change the folder.
        #[arg(long)]
        yes: bool,
        /// Name used for the node's file kept beside mine ("both"), e.g. `kick (sam).wav`.
        #[arg(long, default_value = "theirs")]
        label: String,
        /// A choice for a conflicting file: `path=mine`, `path=theirs` or `path=both`. Repeatable.
        #[arg(long = "choose")]
        choices: Vec<String>,
        /// Print JSON (this is the only format; the flag is accepted for scripts).
        #[arg(long)]
        json: bool,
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
    /// Show sync state as a tray icon (macOS menu bar, Windows notification area): a coloured dot and a menu of folders, with
    /// "Open sync". It runs `stemma status --json --remote` once an hour; no sync logic of its own.
    Tray {
        /// Print a macOS launchd agent that opens the tray at login, then exit.
        #[arg(long)]
        print_launchd: bool,
    },
    /// Look at linked folders every so often and report the ones that need you (changed here,
    /// the node moved on, or both). Read-only: it never sends or changes anything.
    Watch {
        /// Which link (folder path or project name); all of them if omitted.
        target: Option<String>,
        /// Seconds between looks (default: one hour).
        #[arg(long)]
        interval: Option<u64>,
        /// Ignored. Watch used to send changes up after this many quiet seconds; it no longer
        /// sends anything. Kept so services installed earlier keep starting.
        #[arg(long, hide = true)]
        quiet: Option<u64>,
        /// Print a macOS launchd agent that runs this at login, then exit.
        #[arg(long)]
        print_launchd: bool,
    },
    /// Run Stemma at login (macOS: a launchd agent; Windows: a Task Scheduler task): the server, folder watcher or tray.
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
    Snapshot(SnapshotArgs),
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
    /// Delete a line. It is kept for 14 days and can be restored; no version or file is removed.
    DeleteLine {
        project: String,
        line: String,
        /// Required when the line holds versions that no other line has.
        #[arg(long)]
        confirm: bool,
    },
    /// List the project's deleted lines that can still be restored.
    DeletedLines { project: String },
    /// Bring a deleted line back (under `--as` if its name has been taken).
    RestoreLine {
        project: String,
        line: String,
        #[arg(long = "as")]
        as_name: Option<String>,
    },
    /// Remove a deleted line now instead of in 14 days. No version or file is removed.
    PurgeLine { project: String, line: String },
    /// Create a new project from a snapshot, sharing all data.
    ForkProject {
        project: String,
        #[arg(long)]
        from: String,
        #[arg(long)]
        name: String,
        /// Who owns the new project (default: the only admin).
        #[arg(long)]
        owner: Option<String>,
    },
    /// Bring one line's work into another, file by file. Shows what would happen unless
    /// --yes is given. Files only one side changed are taken automatically; files both sides
    /// changed are conflicts you choose between (nothing is ever overwritten silently).
    Merge(MergeArgs),
    /// Write a version out as real files into an empty directory.
    Checkout {
        project: String,
        /// Snapshot id (or unique prefix) or line name.
        reference: String,
        #[arg(long)]
        to: PathBuf,
    },
    /// Start the web server.
    Serve(ServeArgs),
    /// Copy the whole store to another folder or drive. Incremental, checked as it copies, and
    /// safe while the server is running. The copy is itself a store (`stemma verify --data-dir`).
    Backup(BackupArgs),
    /// Rehash stored objects and report corruption or missing data.
    Verify {
        #[arg(long)]
        project: Option<String>,
    },
    /// Show how much room the store takes (per project, and the drive), and set the limit.
    Storage {
        /// Set the most the store may hold, e.g. `500GB` or `1.5TB`; `none` removes the limit.
        /// New data that would pass it is refused; nothing already stored is ever removed.
        #[arg(long, value_name = "SIZE")]
        limit: Option<String>,
        /// Machine-readable output.
        #[arg(long)]
        json: bool,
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

#[derive(Args)]
struct SnapshotArgs {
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
}

#[derive(Args)]
struct MergeArgs {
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
}

#[derive(Args)]
struct ServeArgs {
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
}

#[derive(Args)]
struct BackupArgs {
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

#[derive(clap::Args)]
struct ServiceInstall {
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
}

#[derive(Subcommand)]
enum ServiceCommand {
    /// Install (or replace) the agent and start it. Takes effect at every login.
    Install(ServiceInstall),
    /// Stop an agent and remove it.
    Uninstall { kind: crate::service::Kind },
    /// Show which agents are installed and running.
    Status,
    /// Windows: the supervisor the scheduled task runs. Keeps `stemma <ARGS>` running.
    #[command(hide = true)]
    Run {
        kind: crate::service::Kind,
        /// Keep the PC awake while this runs.
        #[arg(long)]
        keep_awake: bool,
        /// Append the agent's output here.
        #[arg(long)]
        log: PathBuf,
        #[arg(last = true)]
        args: Vec<String>,
    },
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
    /// Rename an account. Role, password, passkeys, sessions and shares are kept.
    Rename {
        name: String,
        new_name: String,
    },
}

#[derive(Subcommand)]
enum ProjectCommand {
    Create {
        name: String,
        /// Who owns it (default: the only admin). The project is private to its owners.
        #[arg(long)]
        owner: Option<String>,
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

fn service_command(command: ServiceCommand, data_dir: Option<PathBuf>) -> CliResult {
    use crate::service::{self, Kind, Launchctl};
    let home = service::home_dir()?;
    match command {
        ServiceCommand::Install(install) => install_service(install, data_dir, &home)?,
        ServiceCommand::Uninstall { kind } => {
            let removed = if cfg!(windows) {
                service::schtasks::uninstall(kind)?
            } else {
                service::uninstall(kind, &home, Launchctl::Run)?
            };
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
                let state = if cfg!(windows) {
                    service::schtasks::state(kind, &service::log_path(&home, kind))
                } else {
                    service::state(kind, &home)
                };
                println!("{:<18} {}", kind.label(), state_text(state));
            }
        }
    }
    Ok(())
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
    use crate::service::{self, Kind, Spec};
    if install.kind == Kind::Tray && !cfg!(any(target_os = "macos", windows)) {
        return Err("the tray is only available on macOS and Windows for now".into());
    }
    let exe = crate::platform::simplify(std::env::current_exe()?)
        .to_string_lossy()
        .into_owned();
    warn_if_build_binary(&exe);
    let args = service_args(&install, data_dir)?;
    let spec = Spec {
        kind: install.kind,
        exe,
        args,
        caffeinate: install.kind == Kind::Serve && !install.no_caffeinate,
        log: service::log_path(home, install.kind).display().to_string(),
    };
    if cfg!(windows) {
        install_windows_task(&spec, &install)
    } else {
        install_launch_agent(&spec, &install, home)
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
    } else {
        "/usr/local/bin"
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
            let root = data_root(data_dir)?;
            DataDir::open(&root)?;
            let root = crate::platform::canonicalize(&root)?;
            args.extend(["--data-dir".into(), root.to_string_lossy().into_owned()]);
            args.extend(["serve".into(), "--bind".into(), install.bind.to_string()]);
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
    if install.kind == Kind::Serve {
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
    if install.kind == Kind::Serve {
        println!(
            "The Mac Mini should log in automatically after a restart (System Settings > Users & Groups).\n\
             If the drive is unplugged the server keeps retrying every 30 seconds until it is back."
        );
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

/// `stemma serve` with no store: the sync screens and local API for this computer's folders.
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
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    rt.block_on(crate::server::client_mode::serve(cfg, args.bind))
}

fn run_with(cli: Cli) -> CliResult {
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
        | Command::Tray { .. }) => client_command(command, cli.data_dir),
        command => store_command(command, &data_root(cli.data_dir)?),
    }
}

/// Commands that run on this computer and talk to a server; they never open a store.
fn client_command(command: Command, data_dir: Option<PathBuf>) -> CliResult {
    use crate::client;
    // These never read the sign-in folder.
    match command {
        Command::Service { command } => return service_command(command, data_dir),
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
            insecure,
        } => client::login(
            client::LoginRequest {
                url,
                user,
                password_stdin,
                device,
                expires_days,
                insecure,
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
        Command::Status { json, remote } => {
            let env = std::env::var(DATA_DIR_ENV).ok();
            let data = resolve_data_dir(data_dir, env, user_config_path().as_deref()).ok();
            client::status::run(data.as_deref(), json, remote, &cfg)
        }
        Command::Tray { .. } => {
            let exe = std::env::current_exe()?;
            let log = cfg.join("tray.log");
            print!(
                "{}",
                crate::tray::model::launchd_plist(
                    &exe.display().to_string(),
                    &log.display().to_string()
                )
            );
            Ok(())
        }
        Command::Links => client::list_links(&cfg),
        Command::Unlink { target } => client::unlink(&target, &cfg),
        Command::Sync {
            target,
            force,
            down,
            hard,
            yes,
        } => client::sync_links(target.as_deref(), force, down, hard, yes, &cfg),
        Command::Reconcile {
            target,
            apply,
            stash,
            reapply,
            discard_stash,
            take_theirs,
            no_push,
            yes,
            label,
            choices,
            json: _,
        } => client::flow::cli(
            client::flow::CliRequest {
                target,
                action: reconcile_action(
                    apply,
                    stash,
                    reapply,
                    discard_stash,
                    take_theirs,
                    no_push,
                ),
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
        _ => unreachable!("run_with sends only client commands here"),
    }
}

/// The one action the `reconcile` flags ask for. The first flag set wins, in the order a person
/// would reach for them: set changes aside, put them back, forget them, take the node's, bring
/// the node's in; with none it only looks.
fn reconcile_action(
    apply: bool,
    stash: bool,
    reapply: bool,
    discard_stash: bool,
    take_theirs: bool,
    no_push: bool,
) -> crate::client::flow::Action {
    use crate::client::flow::Action;
    if stash {
        Action::Stash
    } else if reapply {
        Action::Reapply
    } else if discard_stash {
        Action::DiscardStash
    } else if take_theirs {
        Action::TakeTheirs {
            push_first: !no_push,
        }
    } else if apply {
        Action::Apply
    } else {
        Action::Inspect
    }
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

/// Commands that work on the store in the local data directory.
fn store_command(command: Command, root: &Path) -> CliResult {
    match command {
        Command::Login { .. }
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
        | Command::Tray { .. } => {
            unreachable!("client commands return before a data directory is resolved")
        }
        Command::Init {
            admin_name,
            password_stdin,
        } => init(root, &admin_name, password_stdin),
        Command::User { command } => {
            let (_dd, mut repo) = open_repo(root)?;
            user_command(&mut repo, command)
        }
        Command::Node { command } => {
            let dd = DataDir::open(root)?;
            peer::node_command(&dd, command)
        }
        Command::Peer { command } => {
            let (dd, mut repo) = open_repo(root)?;
            peer::peer_command(&dd, &mut repo, command)
        }
        Command::Project { command } => {
            let (_dd, mut repo) = open_repo(root)?;
            project_command(&mut repo, command)
        }
        Command::Snapshot(args) => snapshot_command(root, args),
        Command::Log { project, line } => log_command(root, &project, &line),
        Command::Fork {
            project,
            from,
            line,
        } => {
            let (_dd, mut repo) = open_repo(root)?;
            let pid = repo.project_id(&project)?;
            let snap = repo.fork_line(pid, &from, &line)?;
            println!("line {line:?} now points at {}", short(&snap));
            Ok(())
        }
        Command::DeleteLine {
            project,
            line,
            confirm,
        } => {
            let (_dd, mut repo) = open_repo(root)?;
            let pid = repo.project_id(&project)?;
            let only_here = repo
                .line_standings(pid)?
                .into_iter()
                .find(|l| l.name == line)
                .map_or(0, |l| l.only_here);
            if only_here > 0 && !confirm {
                return Err(format!(
                    "{line:?} holds {only_here} version(s) no other line has. They stay on the node \
                     and the line can be restored for 14 days. Run again with --confirm to delete it."
                )
                .into());
            }
            repo.purge_expired_lines()?;
            repo.delete_line(pid, &line, "cli")?;
            println!("line {line:?} deleted; restore it within 14 days with: stemma restore-line {project} {line}");
            Ok(())
        }
        Command::DeletedLines { project } => {
            let (_dd, mut repo) = open_repo(root)?;
            let pid = repo.project_id(&project)?;
            repo.purge_expired_lines()?;
            for d in repo.deleted_lines(pid)? {
                println!(
                    "{}  {} day(s) left  {} version(s) only here{}",
                    d.name,
                    d.seconds_left.div_ceil(86_400),
                    d.only_here,
                    d.merged_into
                        .map_or(String::new(), |m| format!("  merged into {m}"))
                );
            }
            Ok(())
        }
        Command::RestoreLine {
            project,
            line,
            as_name,
        } => {
            let (_dd, mut repo) = open_repo(root)?;
            let pid = repo.project_id(&project)?;
            let name = repo.restore_line(pid, &line, as_name.as_deref())?;
            println!("line {name:?} restored");
            Ok(())
        }
        Command::PurgeLine { project, line } => {
            let (_dd, mut repo) = open_repo(root)?;
            let pid = repo.project_id(&project)?;
            repo.purge_deleted_line(pid, &line)?;
            println!("line {line:?} removed for good (no version or file was deleted)");
            Ok(())
        }
        Command::ForkProject {
            project,
            from,
            name,
            owner,
        } => {
            let (_dd, mut repo) = open_repo(root)?;
            let owner_id = repo.cli_owner(owner.as_deref())?;
            let pid = repo.project_id(&project)?;
            repo.fork_project_owned(pid, &from, &name, owner_id)?;
            println!("created project {name:?} forked from {project:?} (no data copied)");
            Ok(())
        }
        Command::Merge(args) => merge_command(root, args),
        Command::Checkout {
            project,
            reference,
            to,
        } => {
            let (_dd, repo) = open_repo(root)?;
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
        Command::Verify { project } => verify_command(root, project.as_deref()),
        Command::Storage { limit, json } => storage_command(root, limit.as_deref(), json),
        Command::Backup(args) => backup_command(root, args),
        Command::Serve(args) => serve_command(root, args),
        Command::Gc { delete, grace_secs } => gc_command(root, delete, grace_secs),
        Command::Previews {
            command: PreviewsCommand::Prune { max_mb, delete },
        } => prune_previews_command(root, max_mb, delete),
    }
}

/// `--author`, else the login name ($USER, %USERNAME%), else "unknown".
fn author_or_user(author: Option<String>) -> String {
    author
        .or_else(crate::platform::user_name)
        .unwrap_or_else(|| "unknown".into())
}

fn project_command(repo: &mut Repo, command: ProjectCommand) -> CliResult {
    match command {
        ProjectCommand::Create { name, owner } => {
            let owner_id = repo.cli_owner(owner.as_deref())?;
            repo.create_project_owned(&name, owner_id)?;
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
                println!("(no owners; grant one with `stemma project share {name} <user> --access owner`)");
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
        ProjectCommand::Delete { name, yes } => delete_project(repo, &name, yes)?,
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
                    Some((_, snap)) => println!("{}  (forked from {})", p.name, short(&snap)),
                    None => println!("{}", p.name),
                }
            }
            for a in repo.archived_projects_all()? {
                println!("{}  (archived)", a.project.name);
            }
        }
    }
    Ok(())
}

/// `project delete`: a dry run unless `yes`.
fn delete_project(repo: &mut Repo, name: &str, yes: bool) -> CliResult {
    let pid = repo.project_id(name)?;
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
    Ok(())
}

fn snapshot_command(root: &Path, args: SnapshotArgs) -> CliResult {
    let (dd, mut repo) = open_repo(root)?;
    let pid = repo.project_id(&args.project)?;
    let rules = repo.ignore_rules(pid)?;
    let mut out = ingest_dir(repo.blobs(), &args.dir, &rules, &[dd.root().to_owned()])?;
    for w in &out.warnings {
        eprintln!("warning: {w}");
    }
    if !crate::ingest::TRACKS_EXECUTABLE {
        if let Some(head) = repo.line_head(pid, &args.line)? {
            out.manifest =
                crate::ingest::inherit_executable(out.manifest, &repo.manifest_of(&head)?)?;
        }
    }
    let author = author_or_user(args.author);
    let id = repo.commit(pid, &args.line, &out.manifest, &author, &args.message)?;
    println!("{}  {} files, {} bytes", id, out.files, out.bytes);
    // A local snapshot is the owner's own act and is never refused, but say so if it went over.
    if let Some(limit) = dd.config.storage_limit_bytes {
        if let Ok(used) = crate::repo::storage::used_bytes(repo.blobs()) {
            if used > limit {
                eprintln!(
                    "warning: the store now holds {} and its limit is {}. Raise it with `stemma storage --limit`, or free space.",
                    crate::repo::storage::human_bytes(used),
                    crate::repo::storage::human_bytes(limit)
                );
            }
        }
    }
    Ok(())
}

fn storage_command(root: &Path, limit: Option<&str>, json: bool) -> CliResult {
    use crate::repo::storage::{self, human_bytes as hb};
    let (mut dd, repo) = open_repo(root)?;
    if let Some(text) = limit {
        let new = if text.eq_ignore_ascii_case("none") {
            None
        } else {
            Some(storage::parse_size(text)?)
        };
        dd.set_storage_limit(new)?;
        match new {
            Some(n) => println!("Storage limit set to {}.", hb(n)),
            None => println!("Storage limit removed; only the drive's free space limits growth."),
        }
    }
    let report = storage::compute(&repo.storage_inputs()?, repo.blobs())?;
    let drive = crate::platform::disk_space(dd.root());
    let limit = dd.config.storage_limit_bytes;
    if json {
        println!(
            "{}",
            serde_json::json!({
                "bytes": report.bytes, "objects": report.objects,
                "unreferenced_bytes": report.unreferenced_bytes,
                "limit_bytes": limit,
                "drive_total_bytes": drive.map(|d| d.total),
                "drive_free_bytes": drive.map(|d| d.free),
                "projects": report.projects,
            })
        );
        return Ok(());
    }
    match limit {
        Some(l) => println!(
            "Store: {} of {} limit ({}% used)",
            hb(report.bytes),
            hb(l),
            report.bytes.saturating_mul(100) / l.max(1)
        ),
        None => println!("Store: {} (no limit set)", hb(report.bytes)),
    }
    if let Some(d) = drive {
        println!("Drive: {} free of {}", hb(d.free), hb(d.total));
    }
    if report.unreferenced_bytes > 0 {
        println!(
            "Unreferenced: {} (what `stemma gc --delete` would remove)",
            hb(report.unreferenced_bytes)
        );
    }
    let mut projects = report.projects;
    projects.sort_by_key(|p| std::cmp::Reverse(p.total_bytes));
    println!(
        "\n{:<32} {:>10} {:>10} {:>10}",
        "Project", "Total", "Only here", "Shared"
    );
    for p in projects {
        println!(
            "{:<32} {:>10} {:>10} {:>10}",
            p.name,
            hb(p.total_bytes),
            hb(p.unique_bytes),
            hb(p.shared_bytes)
        );
    }
    Ok(())
}

fn log_command(root: &Path, project: &str, line: &str) -> CliResult {
    let (_dd, repo) = open_repo(root)?;
    let pid = repo.project_id(project)?;
    let log = repo.log(pid, line)?;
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

fn merge_command(root: &Path, args: MergeArgs) -> CliResult {
    use crate::repo::MergeState;
    let (_dd, mut repo) = open_repo(root)?;
    let pid = repo.project_id(&args.project)?;
    let preview = repo.merge_preview(pid, &args.into, &args.from)?;
    let resolutions = merge_resolutions(&args, &preview)?;
    let (from, into) = (&args.from, &args.into);
    match preview.state {
        MergeState::UpToDate => {
            println!("{into:?} already contains everything in {from:?}; nothing to do");
            return Ok(());
        }
        MergeState::FastForward => println!(
            "{into:?} has nothing {from:?} lacks, so it just moves forward to {} (no new version)",
            short(&preview.theirs)
        ),
        MergeState::Diverged => print_divergence(from, into, &preview, &resolutions),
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
    if !args.yes {
        println!("dry run: nothing merged (pass --yes to merge)");
        return Ok(());
    }
    if unresolved > 0 {
        return Err("resolve the conflicts above first".into());
    }
    let author = author_or_user(args.author);
    let message = args
        .message
        .unwrap_or_else(|| format!("Merge {from} into {into}"));
    let out = repo.apply_merge(pid, into, from, &resolutions, &author, &message)?;
    if out.fast_forward {
        println!("{into:?} moved forward to {}", short(&out.snapshot));
    } else {
        println!("merged into {into:?} as {}", short(&out.snapshot));
    }
    Ok(())
}

/// The per-path choices from --ours/--theirs/--both, with --take filling in the rest.
fn merge_resolutions(
    args: &MergeArgs,
    preview: &crate::repo::MergePreview,
) -> Result<std::collections::HashMap<String, crate::repo::Resolution>, Box<dyn Error>> {
    use crate::repo::Resolution;
    let mut resolutions = std::collections::HashMap::new();
    let default = match args.take.as_deref() {
        None => None,
        Some("ours") => Some(Resolution::Ours),
        Some("theirs") => Some(Resolution::Theirs),
        Some("both") => Some(Resolution::Both),
        Some(other) => {
            return Err(format!("--take must be ours, theirs or both, not {other:?}").into())
        }
    };
    for (paths, r) in [
        (&args.ours, Resolution::Ours),
        (&args.theirs, Resolution::Theirs),
        (&args.both, Resolution::Both),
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
    Ok(resolutions)
}

/// What a diverged merge takes automatically, and each conflict with its chosen side.
fn print_divergence(
    from: &str,
    into: &str,
    preview: &crate::repo::MergePreview,
    resolutions: &std::collections::HashMap<String, crate::repo::Resolution>,
) {
    use crate::repo::{AutoKind, Resolution};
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

fn verify_command(root: &Path, project: Option<&str>) -> CliResult {
    let (_dd, repo) = open_repo(root)?;
    let pid = project.map(|p| repo.project_id(p)).transpose()?;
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

fn backup_command(root: &Path, args: BackupArgs) -> CliResult {
    let dd = DataDir::open(root)?;
    let options = crate::repo::BackupOptions {
        mirror: args.mirror,
        deep: args.deep,
    };
    let report = crate::repo::backup(&dd, &args.to, &options, &mut |p| {
        eprintln!(
            "  {}/{} objects checked, {} copied so far",
            p.done,
            p.total,
            human_bytes(p.copied_bytes)
        )
    })?;
    println!(
        "copied {} objects ({}), {} already in the backup{}",
        report.copied,
        human_bytes(report.copied_bytes),
        report.already_there,
        if args.mirror {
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
    if args.verify {
        verify_backup(&args.to)
    } else {
        println!(
            "done. Check it any time with: stemma verify --data-dir {}",
            args.to.display()
        );
        Ok(())
    }
}

fn verify_backup(to: &Path) -> CliResult {
    let bdd = DataDir::open(to)?;
    let brepo = Repo::open(&bdd)?;
    let v = verify(&brepo, None)?;
    for issue in &v.issues {
        println!("PROBLEM in backup: {issue}");
    }
    if !v.is_ok() {
        return Err("the backup failed verification".into());
    }
    println!("backup verified: {} snapshots, all OK", v.snapshots);
    Ok(())
}

fn serve_command(root: &Path, args: ServeArgs) -> CliResult {
    let bind = args.bind;
    if !bind.ip().is_loopback() {
        if !args.allow_remote {
            return Err(format!(
                "{bind} is not a loopback address; pass --allow-remote to expose Stemma beyond this machine"
            )
            .into());
        }
        eprintln!(
            "WARNING: serving plain HTTP on {bind}. Anyone who can reach this address can attempt to log in. \
             Prefer Tailscale or a TLS-terminating reverse proxy."
        );
        if !args.trust_proxy {
            eprintln!(
                "note: without --trust-proxy every client is counted by the address it connects from. \
                 Behind a reverse proxy that is the proxy itself, so failed logins by anyone lock out everyone."
            );
        }
    }
    let dd = DataDir::open(root)?;
    let _lock = dd.lock_exclusive()?;
    DataDir::record_serving(&_lock, bind)?;
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    rt.block_on(crate::server::serve(
        &dd,
        bind,
        crate::server::ServeOptions {
            secure_cookies: args.secure_cookies,
            trust_proxy: args.trust_proxy,
            passkey_localhost_port: None,
            prebuild_previews: !args.no_prebuild,
            local_sync_config: crate::client::creds::config_dir().ok(),
        },
    ))
}

fn gc_command(root: &Path, delete: bool, grace_secs: u64) -> CliResult {
    let dd = DataDir::open(root)?;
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
        println!("dry run: nothing deleted (pass --delete to remove the unreachable objects)");
    } else {
        println!("deleted {} objects", gc_execute(&repo, &plan)?);
    }
    Ok(())
}

fn prune_previews_command(root: &Path, max_mb: u64, delete: bool) -> CliResult {
    let dd = DataDir::open(root)?;
    // Exclusive: the server's preview workers must not be writing meanwhile.
    let _lock = dd.lock_exclusive()?;
    let mut repo = Repo::open(&dd)?;
    let plan = crate::preview::prune::plan(&dd.previews_dir(), max_mb.saturating_mul(1 << 20));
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

/// Password from stdin or an echo-free prompt (asked twice), checked against the policy.
fn read_new_password(from_stdin: bool, who: &str) -> Result<String, Box<dyn Error>> {
    let password = if from_stdin {
        crate::platform::read_stdin_line()?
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
        UserCommand::Rename { name, new_name } => {
            repo.rename_user(&name, &new_name)?;
            println!("renamed {name} to {new_name}; earlier versions still show {name} as author");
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
    let password = crate::platform::strip_bom(text.lines().next().unwrap_or("")).to_owned();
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
