//! why: docs/decisions/2026-11-30-cli-install-model.md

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

pub(super) fn kinds() -> Vec<Kind> {
    let mut kinds = vec![Kind::Serve];
    if cfg!(any(target_os = "macos", windows)) {
        kinds.push(Kind::Tray);
    }
    kinds
}

/// Anything not given is kept from the last install (the user config).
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

fn request(kind: Kind, hosting: &Hosting) -> ServiceInstall {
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
        no_load: false,
        print: false,
    }
}

/// Runs `tailscale serve` or writes `public_urls`; returns the address other computers use, if any.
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
        if let Some(line) = dd.adopt_passkey_address(&url)?.describe(&url) {
            println!("{line}");
        }
    }
    Ok(Some(url))
}

/// Only reports; a tunnel set up later is fine.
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

/// Writes beside `dest` then renames, so a running copy is never half replaced. No-op if already `dest`.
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
        // why: docs/decisions/2026-11-30-cli-windows-running-binary.md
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

/// The release's own ffmpeg and ffprobe go beside the installed `stemma`, where previews look
/// first. A build without them changes nothing; a failure only costs previews, so it is told,
/// not fatal.
fn copy_media_tools(dest_dir: &Path) {
    for name in ["ffmpeg", "ffprobe"] {
        let file = format!("{name}{}", std::env::consts::EXE_SUFFIX);
        let Some(src) = crate::preview::ffmpeg::bundled_dirs()
            .into_iter()
            .map(|d| d.join(&file))
            .find(|p| p.is_file())
        else {
            continue;
        };
        let dest = dest_dir.join(&file);
        if matches!((src.canonicalize(), dest.canonicalize()), (Ok(a), Ok(b)) if a == b) {
            continue;
        }
        let staged = dest_dir.join(format!("{file}.new"));
        let done = std::fs::copy(&src, &staged).and_then(|_| std::fs::rename(&staged, &dest));
        if done.is_ok() {
            crate::platform::unquarantine(&dest);
        }
        if let Err(e) = done {
            let _ = std::fs::remove_file(&staged);
            println!("note: could not copy {name} ({e}); previews use one installed on this computer instead");
        }
    }
}

#[cfg(windows)]
fn set_aside_names(parent: &Path) -> impl Iterator<Item = PathBuf> + '_ {
    std::iter::once(parent.join("stemma.old.exe"))
        .chain((1..100).map(move |n| parent.join(format!("stemma.old-{n}.exe"))))
}

/// One still running stays (Windows refuses to delete it) and goes at a later install.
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

pub(super) fn destination() -> Result<PathBuf, Box<dyn std::error::Error>> {
    let dir = crate::platform::install_dir().ok_or("cannot find a folder to install into")?;
    Ok(dir.join(exe_name()))
}

/// Changes nothing.
pub(super) fn print_install(choice: &Choice) -> CliResult {
    let home = service::home_dir()?;
    let dest = destination()?;
    let config = super::user_config_path().ok_or("cannot find a config folder")?;
    let hosting = settle(hosting::load(&config)?, choice)?;
    for kind in kinds() {
        install_service_of(
            &dest,
            &ServiceInstall {
                print: true,
                ..request(kind, &hosting)
            },
            None,
            &home,
        )?;
    }
    Ok(())
}

pub(super) fn install(no_load: bool, choice: &Choice) -> CliResult {
    let home = service::home_dir()?;
    let dest = destination()?;
    let config = super::user_config_path().ok_or("cannot find a config folder")?;
    let hosting = settle(hosting::load(&config)?, choice)?;
    if !choice.is_empty() {
        hosting::save(&config, hosting.role, &hosting.reach)?;
    }
    let me = std::env::current_exe()?;
    // Run from the installed copy, there is no source to note; the record stays as it was.
    let from_elsewhere = me.canonicalize().ok() != dest.canonicalize().ok();
    copy_program(&dest)?;
    crate::platform::unquarantine(&dest);
    crate::platform::sign_copy_from_app(&dest, super::launch::started_from_bundle());
    if from_elsewhere {
        super::launch::record_source(&me, &dest);
    }
    if let Some(dir) = dest.parent() {
        copy_media_tools(dir);
    }
    println!("installed {}", dest.display());
    let reached_at = apply_reach(&hosting)?;
    for kind in kinds() {
        install_service_of(
            &dest,
            &ServiceInstall {
                no_load,
                ..request(kind, &hosting)
            },
            None,
            &home,
        )?;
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

pub(super) fn uninstall(all: bool, yes: bool) -> CliResult {
    let home = service::home_dir()?;
    if all && !yes {
        println!("This would stop Stemma and remove:");
        for p in leftovers(&home)? {
            println!("  {}", p.display());
        }
        println!(
            "Your stores and synced folders stay, wherever they are. Run again with --yes to remove these."
        );
        return Ok(());
    }
    for kind in Kind::ALL {
        let outcome = if uninstall_kind(kind, &home)? {
            "stopped and removed"
        } else {
            "was not installed"
        };
        println!("{} {outcome}", kind.shown());
    }
    if !all {
        println!(
            "The program file {} and your stores and folders were left alone; delete the file if you like \
             (or run `stemma uninstall --all`).",
            destination()?.display()
        );
        return Ok(());
    }
    let mut kept = Vec::new();
    for p in leftovers(&home)? {
        kept.extend(remove_keeping_stores(&p));
    }
    for store in &kept {
        println!("kept the store at {}", store.display());
    }
    println!("Stemma is removed. Your stores and synced folders were left as they are.");
    if cfg!(target_os = "macos") {
        println!("If Stemma.app is in Applications, move it to the Trash.");
    }
    Ok(())
}

/// What `uninstall --all` removes: the installed program and its ffmpeg, the settings folder,
/// the cache and the logs. Only ones that exist.
fn leftovers(home: &Path) -> Result<Vec<PathBuf>, Box<dyn std::error::Error>> {
    let mut found = Vec::new();
    let dest = destination()?;
    if let Some(dir) = dest.parent() {
        for name in [exe_name(), "ffmpeg", "ffprobe", "ffmpeg.exe", "ffprobe.exe"] {
            found.push(dir.join(name));
        }
        found.push(dir.join(super::launch::SOURCE_RECORD));
        if cfg!(windows) {
            // The folder `install` made for Stemma alone (`%LOCALAPPDATA%\Programs\stemma`).
            found.push(dir.to_path_buf());
        }
    }
    found.extend(crate::client::creds::config_dir().ok());
    found.extend(crate::client::creds::cache_dir());
    for kind in Kind::ALL {
        found.push(service::log_path(home, kind));
    }
    if let Some(dir) = crate::platform::log_dir().filter(|d| d.ends_with("logs")) {
        found.push(dir);
    }
    found.retain(|p| p.exists());
    found.dedup();
    Ok(found)
}

/// A store: `config.toml` beside `objects/` (repo::DataDir).
fn is_store(dir: &Path) -> bool {
    dir.join("config.toml").is_file() && dir.join("objects").is_dir()
}

/// Removes `path`, except any store inside it (and the folders leading to one). Returns the
/// stores kept. Links are removed, never followed.
fn remove_keeping_stores(path: &Path) -> Vec<PathBuf> {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return Vec::new();
    };
    if !meta.is_dir() {
        if let Err(e) = std::fs::remove_file(path) {
            println!("could not remove {} ({e})", path.display());
        }
        return Vec::new();
    }
    if is_store(path) {
        return vec![path.to_path_buf()];
    }
    let mut kept = Vec::new();
    for entry in std::fs::read_dir(path).into_iter().flatten().flatten() {
        kept.extend(remove_keeping_stores(&entry.path()));
    }
    if kept.is_empty() {
        if let Err(e) = std::fs::remove_dir(path) {
            println!("could not remove {} ({e})", path.display());
        }
    }
    kept
}

/// The sync screens need the access token `serve` leaves in the `local-url` file while it runs.
/// The address of this computer's page, as the running server recorded it.
pub(super) fn page_url() -> String {
    crate::client::creds::config_dir()
        .ok()
        .and_then(|dir| std::fs::read_to_string(dir.join(crate::client::URL_FILE)).ok())
        .map(|u| u.trim().to_owned())
        .filter(|u| !u.is_empty())
        .unwrap_or_else(|| crate::DEFAULT_WEB_URL.to_owned())
}

pub(super) fn open() -> CliResult {
    let url = page_url();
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

    #[test]
    fn removing_the_leftovers_never_takes_a_store_inside_them() {
        let d = tempfile::tempdir().unwrap();
        let settings = d.path().join("stemma");
        std::fs::create_dir_all(settings.join("cache/thumbs")).unwrap();
        std::fs::write(settings.join("config.toml"), "data_dir = 'x'").unwrap();
        std::fs::write(settings.join("cache/thumbs/a.jpg"), b"x").unwrap();
        // Someone kept a store in the settings folder.
        let store = settings.join("library/store");
        std::fs::create_dir_all(store.join("objects/ab")).unwrap();
        std::fs::write(store.join("config.toml"), "").unwrap();
        std::fs::write(store.join("objects/ab/cd"), b"data").unwrap();
        assert_eq!(remove_keeping_stores(&settings), vec![store.clone()]);
        assert!(store.join("objects/ab/cd").is_file());
        assert!(!settings.join("config.toml").exists());
        assert!(!settings.join("cache").exists());
        // A folder with only the store's path left is kept; the rest went.
        let left: Vec<_> = std::fs::read_dir(&settings)
            .unwrap()
            .flatten()
            .map(|e| e.file_name())
            .collect();
        assert_eq!(left, ["library"]);
        // Without a store, everything goes.
        let plain = d.path().join("cache");
        std::fs::create_dir_all(plain.join("a/b")).unwrap();
        std::fs::write(plain.join("a/b/c"), b"x").unwrap();
        assert_empty!(remove_keeping_stores(&plain));
        assert!(!plain.exists());
    }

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
        let serve = request(Kind::Serve, &again);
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
        let laptop = request(Kind::Serve, &Hosting::default());
        assert!(laptop.no_caffeinate, "a laptop that only syncs may sleep");
    }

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
        // The first set-aside copy still runs (a long `sync --down`), so this one needs another name.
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
