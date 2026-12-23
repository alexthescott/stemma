use super::args::UserCommand;
use super::CliResult;
use crate::repo::{DataDir, Repo, UserId};
use crate::server::auth::hash_password;
use std::error::Error;
use std::path::Path;

/// Asked twice when prompted; checked against the password policy.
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

/// Without `base_url`, uses the address that reaches the most people.
fn print_invite(dd: &DataDir, name: &str, token: &str, base_url: Option<&str>) {
    use crate::net::reach::{self, Reach};
    let chosen = if let Some(u) = base_url {
        Some((u.trim_end_matches('/').to_owned(), None))
    } else {
        let bind = DataDir::serving_addr(dd.root());
        let lan = bind
            .filter(|b| b.ip().is_unspecified())
            .and_then(|_| reach::lan_ip());
        reach::addresses(&dd.config.public_urls, bind, lan)
            .into_iter()
            .next()
            .map(|a| (a.url, Some(a.reach)))
    };
    let (url, reach) =
        chosen.unwrap_or_else(|| (crate::DEFAULT_WEB_URL.to_owned(), Some(Reach::ThisComputer)));
    println!("Send {name} this link (single use, valid 7 days):");
    println!("  {url}/#/invite/{token}");
    println!("They choose their own password; you never see it.");
    if reach == Some(Reach::ThisComputer) {
        println!(
            "Note: this address only works on this computer. Add the address others reach this \
             node at to `public_urls` in config.toml, or pass --base-url."
        );
    }
}

/// An unreachable node is named; its session still ends within a day.
fn sign_out_elsewhere(dd: &DataDir, repo: &Repo, id: Option<UserId>) {
    let (Some(id), Ok(peers)) = (id, repo.list_peers()) else {
        return;
    };
    if peers.iter().all(|p| p.url.is_none()) {
        return;
    }
    let Ok(key) = super::peer::node_key(dd) else {
        return;
    };
    for (name, r) in crate::peer::signout::tell_peers(&key, &peers, id.at_home()) {
        if let Err(e) = r {
            eprintln!("could not tell {name} (sessions it holds end within a day): {e}");
        }
    }
}

pub(super) fn user_command(dd: &DataDir, repo: &mut Repo, command: UserCommand) -> CliResult {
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
            print_invite(dd, &name, &token, base_url.as_deref());
        }
        UserCommand::Invite { name, base_url } => {
            let (token, hash) = new_invite();
            repo.create_invite(&name, &hash, repo.now() + INVITE_TTL_SECS)?;
            print_invite(dd, &name, &token, base_url.as_deref());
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
            let id = repo.user_by_name(&name)?.map(|u| u.id);
            repo.set_password(&name, &crate::server::auth::hash_password(&password)?, None)?;
            println!("password updated; {name} was signed out everywhere");
            sign_out_elsewhere(dd, repo, id);
        }
        UserCommand::Reset {
            name,
            password_stdin,
        } => {
            let password = read_new_password(password_stdin, &name)?;
            let id = repo.user_by_name(&name)?.map(|u| u.id);
            repo.reset_sign_in(&name, &hash_password(&password)?)?;
            println!(
                "{name} can sign in with the new password; their passkeys were removed and they \
                 were signed out everywhere (add a passkey again from settings)"
            );
            sign_out_elsewhere(dd, repo, id);
        }
        UserCommand::Remove { name } => {
            let id = repo.user_by_name(&name)?.map(|u| u.id);
            repo.remove_user(&name)?;
            println!("removed {name}");
            sign_out_elsewhere(dd, repo, id);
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

/// Names a file whose first line is the admin password (containers, provisioning scripts).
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

pub(super) fn init(
    root: &Path,
    admin_name: &str,
    password_stdin: bool,
    remember: bool,
) -> CliResult {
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
    if remember {
        remember_location(root)?;
    } else {
        println!(
            "Next: `stemma --data-dir {} serve`. Add --remember to init (or set data_dir in the user config) to leave out --data-dir.",
            root.display()
        );
    }
    Ok(())
}

fn remember_location(root: &Path) -> CliResult {
    let config = super::user_config_path().ok_or("no config folder: HOME is not set")?;
    let absolute = crate::platform::canonicalize(root)?;
    crate::repo::remember_data_dir(&config, &absolute)
        .map_err(|e| format!("the store was created, but not remembered: {e}"))?;
    println!("remembered it in {}", config.display());
    Ok(())
}
