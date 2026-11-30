//! `stemma install`, `uninstall` and `open`: the way a person who never opens a terminal twice
//! gets Stemma onto a computer and back to its page.
//!
//! `install` copies the program to a folder of the person's own, then starts it at every login:
//! the page for this computer's folders (`serve` with no store, which serves a store instead once
//! one is remembered in the user config) and, where there is one, the status icon. It never
//! touches a store or a folder, and running it again upgrades.

use super::args::ServiceInstall;
use super::service_cmds::{install_service_of, uninstall_kind};
use super::CliResult;
use crate::repo::hosting::{self, Hosting, ReachMode, Role};
use crate::service::{self, Kind};
use std::path::{Path, PathBuf};

fn exe_name() -> &'static str {
    if cfg!(windows) {
        "stemma.exe"
    } else {
        "stemma"
    }
}

/// The services `install` sets up here: the page, and the status icon where the system has one.
fn kinds() -> Vec<Kind> {
    let mut kinds = vec![Kind::Serve];
    if cfg!(any(target_os = "macos", windows)) {
        kinds.push(Kind::Tray);
    }
    kinds
}

/// What `stemma install` was told about this computer's part; anything not given is kept from
/// the last install (the user config), so an upgrade never changes how the node is reached.
#[derive(Default)]
pub(super) struct Choice {
    pub role: Option<String>,
    pub reach: Option<String>,
    pub port: Option<u16>,
    pub public_url: Option<String>,
}

impl Choice {
    fn is_empty(&self) -> bool {
        self.role.is_none()
            && self.reach.is_none()
            && self.port.is_none()
            && self.public_url.is_none()
    }
}

/// The saved choice with this install's flags applied, checked for sense.
fn settle(saved: Hosting, choice: &Choice) -> Result<Hosting, Box<dyn std::error::Error>> {
    let mut h = saved;
    if let Some(r) = &choice.role {
        h.role = Some(Role::parse(r).ok_or_else(|| format!("unknown role {r:?}"))?);
    }
    if let Some(m) = &choice.reach {
        h.reach.mode = ReachMode::parse(m).ok_or_else(|| format!("unknown reach {m:?}"))?;
    }
    if let Some(p) = choice.port {
        if p == 0 {
            return Err("the port must be a number from 1 to 65535".into());
        }
        h.reach.port = Some(p);
    }
    if let Some(u) = &choice.public_url {
        let url = crate::net::host::parse_server_url(u)?;
        if !url.https {
            return Err("the public address must start with https://".into());
        }
        h.reach.public_url = Some(url.base);
    }
    if h.role() == Role::Client && h.reach.mode != ReachMode::Local {
        return Err(
            "only a computer that hosts a node can be reached from elsewhere; add --role host \
             (and set up a store with `stemma init --remember`), or use --reach local"
                .into(),
        );
    }
    if h.reach.mode == ReachMode::Public && h.reach.public_url.is_none() {
        return Err(
            "--reach public needs --public-url https://… (the address your tunnel or proxy serves)"
                .into(),
        );
    }
    Ok(h)
}

fn request(kind: Kind, no_load: bool, print: bool, hosting: &Hosting) -> ServiceInstall {
    ServiceInstall {
        kind,
        // Always loopback: a tailnet or public address is put in front by something else.
        bind: hosting.bind(),
        allow_remote: false,
        secure_cookies: false,
        trust_proxy: false,
        // A laptop that only syncs folders should sleep when it likes; a host should not.
        no_caffeinate: hosting.role() != Role::Host,
        // No `--data-dir` either way: `serve` serves the store the user config remembers.
        sync_only: true,
        target: None,
        no_load,
        print,
    }
}

/// Puts the reach in place before the page starts: `tailscale serve` for a tailnet, and the
/// address in the store's `public_urls` so the node answers at it and offers it to others.
/// Returns the address other computers use, if there is one.
fn apply_reach(hosting: &Hosting) -> Result<Option<String>, Box<dyn std::error::Error>> {
    let url = match hosting.reach.mode {
        ReachMode::Local => return Ok(None),
        ReachMode::Tailnet => crate::net::tailscale::serve(hosting.port())?,
        ReachMode::Public => hosting.reach.public_url.clone().unwrap_or_default(),
    };
    if hosting.has_store {
        let root = super::data_root(None)?;
        let mut dd = crate::repo::DataDir::open(&root)?;
        if dd.add_public_url(&url)? {
            println!("added {url} to the store's public addresses");
        }
    }
    Ok(Some(url))
}

/// After the page starts: does the public address lead to this node? Asks both for the node's
/// key and compares. Only says what it found; a tunnel set up later is fine.
fn check_reach(port: u16, url: &str) {
    use crate::net::host::parse_server_url;
    use crate::net::http::probe_node;
    let Ok(local) = parse_server_url(&format!("http://127.0.0.1:{port}")) else {
        return;
    };
    let Ok(remote) = parse_server_url(url) else {
        return;
    };
    let mut mine = None;
    for _ in 0..10 {
        mine = probe_node(&local).flatten();
        if mine.is_some() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_secs(1));
    }
    match (mine, probe_node(&remote)) {
        (Some(a), Some(Some(b))) if a == b => println!("checked: {url} reaches this node"),
        (_, Some(_)) => println!(
            "warning: {url} answers, but not as this node; check where your tunnel or proxy points"
        ),
        (_, None) => println!(
            "note: {url} does not answer yet; once your tunnel or proxy is running it will"
        ),
    }
}

/// Copies the running program to `dest`, beside it first and then renamed, so a program that is
/// already running from there is never half replaced. Does nothing when it already is `dest`.
fn copy_program(dest: &Path) -> CliResult {
    copy_program_from(&std::env::current_exe()?, dest)
}

fn copy_program_from(me: &Path, dest: &Path) -> CliResult {
    let same = |a: &Path, b: &Path| matches!((a.canonicalize(), b.canonicalize()), (Ok(a), Ok(b)) if a == b);
    if same(me, dest) {
        return Ok(());
    }
    let parent = dest.parent().ok_or("no folder to install into")?;
    std::fs::create_dir_all(parent)?;
    let staged = parent.join(format!("{}.new", exe_name()));
    std::fs::copy(me, &staged)?;
    #[cfg(windows)]
    sweep_set_aside(parent);
    if let Err(e) = std::fs::rename(&staged, dest) {
        // Windows will not replace a program that is running (the page, the tray, a long
        // `sync --down`), but it will rename one: set the running copy aside under a name no
        // other running copy holds, then put the new one in its place. Set-aside copies go at
        // a later install, once nothing runs them.
        #[cfg(windows)]
        if let Some(aside) = free_aside_name(parent) {
            if std::fs::rename(dest, &aside).is_ok() {
                if std::fs::rename(&staged, dest).is_ok() {
                    return Ok(());
                }
                let _ = std::fs::rename(&aside, dest);
            }
        }
        let _ = std::fs::remove_file(&staged);
        return Err(format!(
            "could not replace {} ({e}); if Stemma is running, run `stemma uninstall` first and try again",
            dest.display()
        )
        .into());
    }
    Ok(())
}

/// Copies an earlier install set aside: `stemma.old.exe`, `stemma.old-1.exe`, ...
#[cfg(windows)]
fn set_aside_names(parent: &Path) -> impl Iterator<Item = PathBuf> + '_ {
    std::iter::once(parent.join("stemma.old.exe"))
        .chain((1..100).map(move |n| parent.join(format!("stemma.old-{n}.exe"))))
}

/// Removes the set-aside copies nothing runs any more; one still running stays (Windows
/// refuses to delete it) and goes at a later install.
#[cfg(windows)]
fn sweep_set_aside(parent: &Path) {
    for p in set_aside_names(parent) {
        let _ = std::fs::remove_file(p);
    }
}

#[cfg(windows)]
fn free_aside_name(parent: &Path) -> Option<PathBuf> {
    set_aside_names(parent).find(|p| !p.exists())
}

fn destination() -> Result<PathBuf, Box<dyn std::error::Error>> {
    let dir = crate::platform::install_dir().ok_or("cannot find a folder to install into")?;
    Ok(dir.join(exe_name()))
}

/// `stemma install --print`: the service definitions install would write, changing nothing.
pub(super) fn print_install(choice: &Choice) -> CliResult {
    let home = service::home_dir()?;
    let dest = destination()?;
    let config = super::user_config_path().ok_or("cannot find a config folder")?;
    let hosting = settle(hosting::load(&config)?, choice)?;
    for kind in kinds() {
        install_service_of(&dest, &request(kind, false, true, &hosting), None, &home)?;
    }
    Ok(())
}

/// `stemma install`: copies the program into place, records the hosting choice, puts the
/// reach in front, and installs and (unless `no_load`) starts the services.
pub(super) fn install(no_load: bool, choice: &Choice) -> CliResult {
    let home = service::home_dir()?;
    let dest = destination()?;
    let config = super::user_config_path().ok_or("cannot find a config folder")?;
    let hosting = settle(hosting::load(&config)?, choice)?;
    if !choice.is_empty() {
        hosting::save(&config, hosting.role, &hosting.reach)?;
    }
    copy_program(&dest)?;
    println!("installed {}", dest.display());
    let reached_at = apply_reach(&hosting)?;
    for kind in kinds() {
        install_service_of(&dest, &request(kind, no_load, false, &hosting), None, &home)?;
    }
    println!(
        "this computer: {}, reached {} (port {})",
        match hosting.role() {
            Role::Host => "hosts a node",
            Role::Client => "syncs folders",
        },
        match hosting.reach.mode {
            ReachMode::Local => "from this computer only",
            ReachMode::Tailnet => "over your tailnet",
            ReachMode::Public => "from the internet",
        },
        hosting.port()
    );
    if let Some(url) = &reached_at {
        println!("other computers use {url}");
        if !no_load {
            check_reach(hosting.port(), url);
        }
    }
    let on_path = std::env::var_os("PATH").is_some_and(|p| {
        std::env::split_paths(&p).any(|d| Some(d) == dest.parent().map(Path::to_path_buf))
    });
    if !on_path {
        println!(
            "note: {} is not on your PATH, so typing `stemma` in a terminal will not find it yet; \
             Stemma itself does not need that.",
            dest.parent()
                .map_or_else(String::new, |d| d.display().to_string())
        );
    }
    println!("\nNext: run `stemma open` (or use the Stemma icon) to finish setting up.");
    Ok(())
}

pub(super) fn uninstall() -> CliResult {
    let home = service::home_dir()?;
    for kind in Kind::ALL {
        let outcome = if uninstall_kind(kind, &home)? {
            "stopped and removed"
        } else {
            "was not installed"
        };
        println!("{} {outcome}", kind.shown());
    }
    println!(
        "The program file {} and your stores and folders were left alone; delete the file if you like.",
        destination()?.display()
    );
    Ok(())
}

/// Opens this computer's page. The sync screens ask for an access token that `serve` leaves in
/// the `local-url` file while it runs; a node serving a store here is opened at its own address.
pub(super) fn open() -> CliResult {
    let from_file = crate::client::creds::config_dir()
        .ok()
        .and_then(|dir| std::fs::read_to_string(dir.join(crate::client::URL_FILE)).ok())
        .map(|u| u.trim().to_owned())
        .filter(|u| !u.is_empty());
    let url = from_file.unwrap_or_else(|| crate::DEFAULT_WEB_URL.to_owned());
    println!("opening {}", url.split("/?").next().unwrap_or(&url));
    crate::platform::open_url(&url)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn choice(role: Option<&str>, reach: Option<&str>, url: Option<&str>) -> Choice {
        Choice {
            role: role.map(str::to_owned),
            reach: reach.map(str::to_owned),
            port: None,
            public_url: url.map(str::to_owned),
        }
    }

    /// Running `stemma install` again (an upgrade) keeps how the node is reached: the saved
    /// choice is used, not a fresh default.
    #[test]
    fn an_upgrade_keeps_the_reach_it_was_given() {
        let saved = settle(
            Hosting {
                has_store: true,
                ..Default::default()
            },
            &Choice {
                port: Some(9000),
                ..choice(Some("host"), Some("tailnet"), None)
            },
        )
        .unwrap();
        let again = settle(saved.clone(), &Choice::default()).unwrap();
        assert_eq!(again, saved);
        let serve = request(Kind::Serve, false, false, &again);
        assert_eq!(serve.bind.to_string(), "127.0.0.1:9000");
        assert!(!serve.no_caffeinate, "a host stays awake");
        assert!(!serve.allow_remote, "never on a network interface");
    }

    #[test]
    fn a_choice_that_makes_no_sense_is_refused() {
        let fresh = Hosting::default();
        // A computer that only syncs folders has nothing for others to reach.
        assert!(settle(fresh.clone(), &choice(None, Some("tailnet"), None)).is_err());
        // Public needs the address, and it must be HTTPS.
        assert!(settle(fresh.clone(), &choice(Some("host"), Some("public"), None)).is_err());
        assert!(settle(
            fresh.clone(),
            &choice(
                Some("host"),
                Some("public"),
                Some("http://node.example.com")
            )
        )
        .is_err());
        let ok = settle(
            fresh,
            &choice(
                Some("host"),
                Some("public"),
                Some("https://node.example.com/"),
            ),
        )
        .unwrap();
        assert_eq!(
            ok.reach.public_url.as_deref(),
            Some("https://node.example.com")
        );
        let laptop = request(Kind::Serve, false, false, &Hosting::default());
        assert!(laptop.no_caffeinate, "a laptop that only syncs may sleep");
    }

    /// Upgrading while the installed copy runs (the page and the tray start at log on) must
    /// work: Windows refuses to overwrite a running program, so it is set aside instead.
    #[cfg(windows)]
    #[test]
    fn install_replaces_a_running_copy() {
        let me = std::env::current_exe().unwrap();
        let d = tempfile::tempdir().unwrap();
        let dest = d.path().join("stemma.exe");
        std::fs::copy(&me, &dest).unwrap();
        // The copied test binary, kept busy by the ignored sleeper below.
        let run = || {
            let child = std::process::Command::new(&dest)
                .args([
                    "--ignored",
                    "--exact",
                    "cli::install_cmds::tests::sleeper",
                    "--quiet",
                ])
                .stdout(std::process::Stdio::null())
                .spawn()
                .unwrap();
            std::thread::sleep(std::time::Duration::from_millis(500));
            child
        };
        let mut first = run();
        let one = copy_program_from(&me, &dest);
        // A second upgrade while the first set-aside copy still runs (a long `sync --down`
        // started before the last install) needs another name for the copy it sets aside.
        let mut second = if one.is_ok() { Some(run()) } else { None };
        let two = copy_program_from(&me, &dest);
        for c in std::iter::once(&mut first).chain(second.as_mut()) {
            let _ = c.kill();
            let _ = c.wait();
        }
        one.unwrap();
        two.unwrap();
        assert!(dest.exists());
        assert!(!d.path().join("stemma.exe.new").exists());
        assert!(d.path().join("stemma.old-1.exe").exists());
        // The next install clears the copies set aside, now that nothing runs them.
        copy_program_from(&me, &dest).unwrap();
        assert!(!d.path().join("stemma.old.exe").exists());
        assert!(!d.path().join("stemma.old-1.exe").exists());
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "helper process for install_replaces_a_running_copy"]
    fn sleeper() {
        std::thread::sleep(std::time::Duration::from_secs(10));
    }
}
