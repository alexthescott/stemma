//! The first admin account and managing users.

use super::args::UserCommand;
use super::CliResult;
use crate::repo::{DataDir, Repo};
use crate::server::auth::hash_password;
use std::error::Error;
use std::path::Path;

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

pub(super) fn user_command(repo: &mut Repo, command: UserCommand) -> CliResult {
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
pub(super) fn password_from_file(path: &Path) -> Result<String, Box<dyn Error>> {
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

pub(super) fn init(root: &Path, admin_name: &str, password_stdin: bool) -> CliResult {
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
