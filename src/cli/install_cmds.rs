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

fn request(kind: Kind, no_load: bool, print: bool) -> ServiceInstall {
    ServiceInstall {
        kind,
        bind: crate::DEFAULT_BIND.parse().expect("a valid address"),
        allow_remote: false,
        secure_cookies: false,
        trust_proxy: false,
        // A laptop that only syncs folders should sleep when it likes.
        no_caffeinate: true,
        sync_only: true,
        target: None,
        no_load,
        print,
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

pub(super) fn install(no_load: bool, print: bool) -> CliResult {
    let home = service::home_dir()?;
    let dest = destination()?;
    if !print {
        copy_program(&dest)?;
        println!("installed {}", dest.display());
    }
    for kind in kinds() {
        install_service_of(&dest, request(kind, no_load, print), None, &home)?;
    }
    if print {
        return Ok(());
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
    #[cfg(windows)]
    use super::*;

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
