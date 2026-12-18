use super::peer;
use crate::repo::MAIN_LINE;
use crate::APP_NAME;
use clap::{Args, Parser, Subcommand};
use std::path::PathBuf;

#[derive(Parser)]
#[command(name = APP_NAME, version, about = "Versioned, forkable file hub for creatives")]
pub(super) struct Cli {
    /// Data directory (or set STEMMA_DATA_DIR, or `data_dir` in the user config file).
    #[arg(long, global = true, value_name = "PATH")]
    pub(super) data_dir: Option<PathBuf>,
    /// None only when nothing typed a command: the app, a shortcut (see `launch`).
    #[command(subcommand)]
    pub(super) command: Option<Command>,
}

#[derive(Subcommand)]
pub(super) enum Command {
    #[command(flatten)]
    Client(ClientCommand),
    #[command(flatten)]
    Store(StoreCommand),
}

/// Commands that run without a store: this computer's install, its linked folders and sign-ins.
#[derive(Subcommand)]
pub(super) enum ClientCommand {
    /// Put Stemma where it belongs on this computer and start it every time you sign in: the page for
    /// this computer's folders (and, where there is one, the status icon). Safe to run again to
    /// upgrade. Never touches a store or a folder.
    Install {
        /// Put the files in place but do not start anything now.
        #[arg(long)]
        no_load: bool,
        /// Only print what would be set up; change nothing.
        #[arg(long)]
        print: bool,
        /// What this computer does: `client` (sync folders with a node) or `host` (keep a store
        /// other computers sync with). Remembered; later installs keep it.
        #[arg(long, value_parser = ["client", "host"])]
        role: Option<String>,
        /// Who can reach this node: `local` (this computer only), `tailnet` (devices on your
        /// Tailscale network, through `tailscale serve`) or `public` (a tunnel or proxy you run,
        /// at --public-url). Remembered; later installs keep it.
        #[arg(long, value_parser = ["local", "tailnet", "public"])]
        reach: Option<String>,
        /// The port Stemma listens on, on this computer only (default 8080). Remembered.
        #[arg(long)]
        port: Option<u16>,
        /// For `--reach public`: the HTTPS address your tunnel or proxy serves this node at.
        #[arg(long)]
        public_url: Option<String>,
    },
    /// Stop and remove what `install` set up. A store and every folder stay as they are.
    Uninstall {
        /// Also remove the program, its settings (this computer's sign-ins and linked-folder
        /// records), cache and logs. Lists them first; nothing goes without --yes. A store is
        /// never removed, wherever it is.
        #[arg(long)]
        all: bool,
        /// With --all: remove them.
        #[arg(long, requires = "all")]
        yes: bool,
    },
    /// Open Stemma's page for this computer in the browser.
    Open,
    /// Open Stemma's page in a window of its own (macOS, Windows). The tray runs it.
    #[command(hide = true)]
    Window {
        /// The page to open; this computer's page if omitted.
        #[arg(long, conflicts_with = "stdin")]
        url: Option<String>,
        /// Read the page's address from standard input, one a line; the window closes when
        /// the input ends. How the tray runs it, keeping the access token off the command line.
        #[arg(long)]
        stdin: bool,
    },
    /// What opening the app or its shortcut does: install or upgrade this copy where needed,
    /// start Stemma, and open its page.
    #[command(hide = true)]
    Launch,
    /// Sign in to a Stemma server from this computer (stores a per-device token).
    Login {
        /// The server, for example https://files.example.com or http://stemma.local:8090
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
        #[command(flatten)]
        action: ReconcileFlags,
        /// Actually change the folder.
        #[arg(long)]
        yes: bool,
        /// Name used for the node's file kept beside mine ("both"), for example `kick (sam).wav`.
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
        /// Files or folders inside the project (for example `Samples/old` or `bounce.wav`).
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
    /// "Open sync". It runs `stemma status --json --remote` every 15 minutes (and on "Check now"), looks
    /// sooner when a folder's line moves on its node (a head check each minute), and hears transfers from this computer's sync server as they happen; no sync logic of its own.
    Tray {
        /// Print a macOS launchd agent that opens the tray when you sign in, then exit.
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
        /// Print a macOS launchd agent that runs this when you sign in, then exit.
        #[arg(long)]
        print_launchd: bool,
    },
    /// Run Stemma when you sign in (macOS: a launchd agent; Windows: a Task Scheduler task): the server, folder watcher or tray.
    Service {
        #[command(subcommand)]
        command: ServiceCommand,
    },
}

/// Commands that work on a store (`--data-dir`).
#[derive(Subcommand)]
pub(super) enum StoreCommand {
    /// Create a new store and set the admin password.
    // First in `--help`, where it was before the commands were split in two.
    #[command(display_order = 0)]
    Init {
        /// Name of the admin account.
        #[arg(long, default_value = "admin")]
        admin_name: String,
        /// Read the password from the first line of stdin instead of prompting.
        /// (Containers can instead set STEMMA_ADMIN_PASSWORD_FILE to a file holding it.)
        #[arg(long)]
        password_stdin: bool,
        /// Write this store's location to the user config file, so later commands, the
        /// background services and the tray find it without `--data-dir`.
        #[arg(long)]
        remember: bool,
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
    /// Move the store to another folder or drive. Copies while the server runs; the last
    /// changes are copied and the switch made once it is stopped. The old copy is left as it was.
    /// Without --yes, only says what it would do.
    MoveStore {
        /// The new folder (empty or missing; its parent must exist).
        #[arg(long)]
        to: PathBuf,
        #[arg(long)]
        yes: bool,
    },
    /// Make a new store from a backup and use it from now on. The backup is left as it was.
    /// Without --yes, only says what it would do.
    RestoreStore {
        /// A folder made by `stemma backup`.
        #[arg(long)]
        from: PathBuf,
        /// The new store's folder (empty or missing; its parent must exist).
        #[arg(long)]
        to: PathBuf,
        #[arg(long)]
        yes: bool,
    },
    /// Rehash stored objects and report corruption or missing data.
    Verify {
        #[arg(long)]
        project: Option<String>,
        /// Move damaged objects into `<data_dir>/quarantine/` (never deleted), so uploading the
        /// same content again, or copying it from a backup, stores a good one. Without it, only
        /// report.
        #[arg(long)]
        repair: bool,
    },
    /// Show how much room the store takes (per project, and the drive), and set the limit.
    Storage {
        /// Set the most the store may hold, for example `500GB` or `1.5TB`; `none` removes the limit.
        /// New data that would pass it is refused; nothing already stored is ever removed.
        #[arg(long, value_name = "SIZE")]
        limit: Option<String>,
        /// Machine-readable output.
        #[arg(long)]
        json: bool,
    },
    /// Make a folder's big files that the store already keeps share disk space with it
    /// (copy-on-write clones), freeing the store's separate copies. Same drive only. Without
    /// --yes it only reports what it would free.
    ShareSpace {
        /// The folder whose files to share (often one you snapshot or sync).
        #[arg(long)]
        dir: PathBuf,
        /// Actually replace the copies (the default is a dry run).
        #[arg(long)]
        yes: bool,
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
pub(super) struct SnapshotArgs {
    pub(super) project: String,
    #[arg(long)]
    pub(super) dir: PathBuf,
    #[arg(long, default_value = MAIN_LINE)]
    pub(super) line: String,
    #[arg(short, long)]
    pub(super) message: String,
    /// Defaults to $USER.
    #[arg(long)]
    pub(super) author: Option<String>,
    /// Refuse, and store nothing, if the new files would take the store past its storage limit
    /// or the drive below its free-space floor. Reads the folder twice. Without it a snapshot
    /// past the limit is kept with a warning.
    #[arg(long)]
    pub(super) within_limit: bool,
    /// Read every file, even ones whose size and modified time match the last snapshot of this
    /// folder (for an edit that kept its modified time).
    #[arg(long)]
    pub(super) rehash: bool,
}

#[derive(Args)]
pub(super) struct MergeArgs {
    pub(super) project: String,
    /// The line whose work you want to bring in.
    pub(super) from: String,
    /// The line that receives it.
    #[arg(long, default_value = MAIN_LINE)]
    pub(super) into: String,
    /// Actually merge (the default is to show what would happen).
    #[arg(long)]
    pub(super) yes: bool,
    /// For this conflicting path keep the version on the receiving line. Repeatable.
    #[arg(long = "ours", value_name = "PATH")]
    pub(super) ours: Vec<String>,
    /// For this conflicting path take the version from the other line. Repeatable.
    #[arg(long = "theirs", value_name = "PATH")]
    pub(super) theirs: Vec<String>,
    /// For this conflicting path keep ours and add theirs beside it under a new name.
    #[arg(long = "both", value_name = "PATH")]
    pub(super) both: Vec<String>,
    /// Settle every conflict not named above the same way: ours, theirs or both.
    #[arg(long, value_name = "CHOICE")]
    pub(super) take: Option<String>,
    #[arg(short, long)]
    pub(super) message: Option<String>,
    /// Defaults to $USER.
    #[arg(long)]
    pub(super) author: Option<String>,
}

/// The `reconcile` action flags: at most one (none inspects).
#[derive(Args)]
pub(super) struct ReconcileFlags {
    /// Bring the node's newer version in without losing local changes (preview without --yes).
    #[arg(long, group = "reconcile_action")]
    pub(super) apply: bool,
    /// Set this folder's changes aside and bring it to the node's newest version.
    #[arg(long, group = "reconcile_action")]
    pub(super) stash: bool,
    /// Put a stash back on top of the folder (preview without --yes).
    #[arg(long, group = "reconcile_action")]
    pub(super) reapply: bool,
    /// Forget the waiting stash (the copies stay in `.stemma-trash/`).
    #[arg(long, group = "reconcile_action")]
    pub(super) discard_stash: bool,
    /// Make the folder match the node's newest version. Pushes local changes first.
    #[arg(long, group = "reconcile_action")]
    pub(super) take_theirs: bool,
    /// With --take-theirs: do not push local changes first (they stay in `.stemma-trash/`).
    #[arg(long, requires = "take_theirs")]
    pub(super) no_push: bool,
}

#[derive(Args, Clone)]
pub(super) struct ServeArgs {
    #[arg(long, default_value = crate::DEFAULT_BIND)]
    pub(super) bind: std::net::SocketAddr,
    /// Required to bind a non-loopback address (the app speaks plain HTTP; put
    /// Tailscale or a TLS-terminating proxy in front).
    #[arg(long)]
    pub(super) allow_remote: bool,
    /// Always mark cookies Secure (when a proxy terminates HTTPS).
    #[arg(long)]
    pub(super) secure_cookies: bool,
    /// Trust the last X-Forwarded-For entry as the client address. Only behind your own
    /// reverse proxy (for example Caddy); otherwise anyone could forge it and dodge rate limits.
    #[arg(long)]
    pub(super) trust_proxy: bool,
    /// Do not build waveforms and thumbnails ahead of time; make them only when a file is
    /// first opened.
    #[arg(long)]
    pub(super) no_prebuild: bool,
}

#[derive(Args)]
pub(super) struct BackupArgs {
    /// The backup folder (empty, or a previous backup made by this command).
    #[arg(long)]
    pub(super) to: PathBuf,
    /// Also remove from the backup what the store has since dropped (gc, purge, delete).
    /// Without this a backup only grows.
    #[arg(long)]
    pub(super) mirror: bool,
    /// Re-read what is already in the backup and recopy anything damaged (slow).
    #[arg(long)]
    pub(super) deep: bool,
    /// Afterwards, rehash everything in the backup (slow on a big store).
    #[arg(long)]
    pub(super) verify: bool,
    /// The folder is a backup of a different store: replace it with this one.
    #[arg(long)]
    pub(super) other_store: bool,
}

#[derive(Subcommand)]
pub(super) enum PreviewsCommand {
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
pub(super) struct ServiceInstall {
    pub(super) kind: crate::service::Kind,
    /// serve: address to listen on.
    #[arg(long, default_value = crate::DEFAULT_BIND)]
    pub(super) bind: std::net::SocketAddr,
    /// serve: allow a non-loopback address (see `stemma serve --help`).
    #[arg(long)]
    pub(super) allow_remote: bool,
    /// serve: mark cookies Secure (when HTTPS is terminated in front, for example tailscale serve).
    #[arg(long)]
    pub(super) secure_cookies: bool,
    /// serve: trust X-Forwarded-For from a reverse proxy.
    #[arg(long)]
    pub(super) trust_proxy: bool,
    /// serve: do not wrap the server in `caffeinate -s` (which keeps the Mac awake).
    #[arg(long)]
    pub(super) no_caffeinate: bool,
    /// serve: no store on this computer; serve only the page for its linked folders. Without
    /// this, a data directory is required (and checked now, not at every sign-in).
    #[arg(long)]
    pub(super) sync_only: bool,
    /// watch: only this link (folder path or project name); all links if omitted.
    #[arg(long)]
    pub(super) target: Option<String>,
    /// Write the agent file but do not start it.
    #[arg(long)]
    pub(super) no_load: bool,
    /// Only print the agent file; change nothing.
    #[arg(long)]
    pub(super) print: bool,
}

#[derive(Subcommand)]
pub(super) enum ServiceCommand {
    /// Install (or replace) the agent and start it. Takes effect every time you sign in.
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

#[derive(Subcommand)]
pub(super) enum UserCommand {
    /// Create an account and print a one-time invite link (valid 7 days).
    Add {
        name: String,
        /// Give the account admin rights (sees every project, manages users).
        #[arg(long)]
        admin: bool,
        /// Address people use to reach this server; only used to print the link. Default: the
        /// one that reaches the most people (a public address, then the tailnet, then the wifi).
        #[arg(long)]
        base_url: Option<String>,
    },
    /// Print a fresh invite link for an existing account (also resets a forgotten password).
    Invite {
        name: String,
        /// As for `add`.
        #[arg(long)]
        base_url: Option<String>,
    },
    List,
    /// Set a password directly. Passkeys are kept; if one was lost, use `reset`.
    Passwd {
        name: String,
        /// Read the password from the first line of stdin instead of prompting.
        #[arg(long)]
        password_stdin: bool,
    },
    /// Locked out (lost passkey or forgotten password)? Sets a new password and removes the
    /// account's passkeys, API tokens and sessions, signing it out everywhere.
    Reset {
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
pub(super) enum ProjectCommand {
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
