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
        #[arg(long)]
        password_stdin: bool,
    },
    /// Manage accounts (invite people, reset passwords).
    User {
        #[command(subcommand)]
        command: UserCommand,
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

fn open_repo(root: &Path) -> Result<(DataDir, Repo), Box<dyn Error>> {
    let dd = DataDir::open(root)?;
    let repo = Repo::open(&dd)?;
    Ok((dd, repo))
}

fn run_with(cli: Cli) -> CliResult {
    let root = data_root(cli.data_dir)?;
    match cli.command {
        Command::Init {
            admin_name,
            password_stdin,
        } => init(&root, &admin_name, password_stdin),
        Command::User { command } => {
            let (_dd, mut repo) = open_repo(&root)?;
            user_command(&mut repo, command)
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
            for info in log {
                let s = &info.snapshot;
                println!("snapshot {}", info.id);
                println!("author   {}", s.author);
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
        Command::Serve {
            bind,
            allow_remote,
            secure_cookies,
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
                crate::server::ServeOptions { secure_cookies },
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

fn init(root: &Path, admin_name: &str, password_stdin: bool) -> CliResult {
    let password = read_new_password(password_stdin, "Admin")?;
    let hash = hash_password(&password)?;
    let dd = DataDir::init(root)?;
    let mut repo = Repo::open(&dd)?;
    repo.create_user(admin_name, &hash)?;
    println!("initialized store at {}", root.display());
    Ok(())
}

fn short(h: &crate::model::Hash) -> String {
    h.to_hex()[..12].to_owned()
}
