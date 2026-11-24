//! Linux (a Raspberry Pi, a home server): a systemd *user* unit, so the server or the folder
//! watcher starts at boot and comes back if it stops.
//!
//! The unit text and file locations are plain functions, tested everywhere. Only the calls to
//! `systemctl` and `loginctl` are Linux-specific, and `--no-load` skips them.
//!
//! Why a *user* unit and not a system one: the data lives on a drive mounted for a person, the
//! files it serves belong to that person, and nothing here needs root. `loginctl enable-linger`
//! lets that person's units run at boot with nobody logged in, which is what a headless Pi needs.

use super::{Kind, Spec, State};
use std::error::Error;
use std::path::{Path, PathBuf};
use std::process::Command;

type Res<T> = Result<T, Box<dyn Error>>;

/// The unit's file name, e.g. `stemma-serve.service`.
pub fn unit_name(kind: Kind) -> String {
    format!("stemma-{}.service", kind.name())
}

/// Where systemd looks for a person's own units: `$XDG_CONFIG_HOME/systemd/user`, else
/// `~/.config/systemd/user`. `xdg` is the value of `XDG_CONFIG_HOME`, passed in so tests control it.
pub fn unit_dir(home: &Path, xdg: Option<PathBuf>) -> PathBuf {
    xdg.filter(|p| p.is_absolute())
        .unwrap_or_else(|| home.join(".config"))
        .join("systemd/user")
}

/// `unit_dir` for this process's environment.
pub fn default_unit_dir(home: &Path) -> PathBuf {
    unit_dir(home, xdg_config_home())
}

fn xdg_config_home() -> Option<PathBuf> {
    std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// One word of an `ExecStart=` line. systemd splits on spaces and reads `%` and `$` itself, so a
/// path such as `/media/pi/My Music/stemma` needs quotes, and those characters need doubling.
fn word(s: &str) -> String {
    let escaped = s
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('%', "%%")
        .replace('$', "$$");
    format!("\"{escaped}\"")
}

/// Linux: systemd user units.
pub struct Systemd;

impl super::ServiceManager for Systemd {
    fn render(&self, spec: &Spec) -> Res<String> {
        Ok(unit(spec))
    }

    fn install(&self, spec: &Spec, home: &Path, no_load: bool) -> Res<Vec<String>> {
        let done = install(spec, &default_unit_dir(home), no_load)?;
        let mut told = vec![format!("wrote {}", done.path.display())];
        told.push(if no_load {
            format!(
                "not started; it starts at next login (or: systemctl --user enable --now {})",
                unit_name(spec.kind)
            )
        } else {
            format!("started; it starts again at every login. Log: {}", spec.log)
        });
        if spec.hosts_store {
            if done.lingering {
                told.push("It also starts at boot, before anyone logs in.".into());
            } else if !no_load {
                told.push(
                    "To start at boot with nobody logged in, run: sudo loginctl enable-linger $USER"
                        .into(),
                );
            }
            told.push(
                "If the drive is not mounted yet the server keeps retrying every 30 seconds until it is.\n\
                 Mount it by a fixed name (an /etc/fstab line with nofail), not by whichever /dev/sdX it got."
                    .into(),
            );
        }
        Ok(told)
    }

    fn uninstall(&self, kind: Kind, home: &Path) -> Res<bool> {
        uninstall(kind, &default_unit_dir(home), false)
    }

    fn state(&self, kind: Kind, home: &Path) -> State {
        state(kind, &default_unit_dir(home))
    }

    fn starts_at_login(&self, kind: Kind, _home: &Path) -> Res<bool> {
        // `is-enabled` exits non-zero for "disabled", so read the word, not the status.
        let out = systemctl(&["is-enabled", &unit_name(kind)])?;
        Ok(String::from_utf8_lossy(&out.stdout).trim() == "enabled")
    }

    fn set_starts_at_login(&self, kind: Kind, _home: &Path, on: bool) -> Res<()> {
        let out = systemctl(&[if on { "enable" } else { "disable" }, &unit_name(kind)])?;
        if !out.status.success() {
            return Err(format!(
                "systemctl could not change {}: {}",
                unit_name(kind),
                String::from_utf8_lossy(&out.stderr).trim()
            )
            .into());
        }
        Ok(())
    }
}

/// The systemd unit for `spec`.
pub fn unit(spec: &Spec) -> String {
    let exec: Vec<String> = std::iter::once(spec.exe.as_str())
        .chain(spec.args.iter().map(String::as_str))
        .map(word)
        .collect();
    // A server whose drive is not mounted yet exits with an error; keep trying until it is.
    // Stopping it on purpose (`systemctl stop`, `service uninstall`) sticks.
    let network = match spec.kind {
        Kind::Serve => "After=network-online.target\nWants=network-online.target\n",
        _ => "",
    };
    format!(
        "[Unit]\n\
         Description=Stemma ({name})\n\
         {network}\
         StartLimitIntervalSec=0\n\
         \n\
         [Service]\n\
         ExecStart={exec}\n\
         Restart=always\n\
         RestartSec=30\n\
         StandardOutput=append:{log}\n\
         StandardError=append:{log}\n\
         \n\
         [Install]\n\
         WantedBy=default.target\n",
        name = spec.kind.name(),
        exec = exec.join(" "),
        log = spec.log,
    )
}

fn systemctl(args: &[&str]) -> Res<std::process::Output> {
    if !cfg!(target_os = "linux") {
        return Err("systemd is Linux only; use --print to see the unit, or --no-load".into());
    }
    Ok(Command::new("systemctl")
        .arg("--user")
        .args(args)
        .output()?)
}

/// What `install` did beyond writing the file, for the caller to tell the person.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Installed {
    pub path: PathBuf,
    /// The unit will run at boot with nobody logged in (`loginctl enable-linger` worked).
    pub lingering: bool,
}

/// Writes the unit into `units` (see `unit_dir`) and, unless `no_load`, enables and starts it. An existing unit is replaced.
pub fn install(spec: &Spec, units: &Path, no_load: bool) -> Res<Installed> {
    let path = units.join(unit_name(spec.kind));
    std::fs::create_dir_all(path.parent().expect("has a parent"))?;
    std::fs::create_dir_all(Path::new(&spec.log).parent().unwrap_or(Path::new("/")))?;
    crate::platform::replace_file(&path, unit(spec).as_bytes())?;
    let mut done = Installed {
        path,
        lingering: false,
    };
    if no_load {
        return Ok(done);
    }
    run(&["daemon-reload"])?;
    run(&["enable", "--now", &unit_name(spec.kind)])?;
    // `enable --now` does not restart a unit that was already running with the old text.
    run(&["restart", &unit_name(spec.kind)])?;
    if spec.kind == Kind::Serve {
        done.lingering = enable_linger();
    }
    Ok(done)
}

fn run(args: &[&str]) -> Res<()> {
    let out = systemctl(args)?;
    if out.status.success() {
        return Ok(());
    }
    Err(format!(
        "systemctl --user {} failed: {}",
        args.join(" "),
        String::from_utf8_lossy(&out.stderr).trim()
    )
    .into())
}

/// Lets this person's units run at boot with nobody logged in. Best effort: without it the server
/// still starts at login, which is all a desktop needs.
fn enable_linger() -> bool {
    let Some(user) = ["USER", "LOGNAME"]
        .iter()
        .find_map(|k| std::env::var(k).ok().filter(|v| !v.is_empty()))
    else {
        return false;
    };
    Command::new("loginctl")
        .args(["enable-linger", &user])
        .output()
        .is_ok_and(|o| o.status.success())
}

/// Stops and removes the unit. Returns false if nothing was installed.
pub fn uninstall(kind: Kind, units: &Path, no_load: bool) -> Res<bool> {
    let path = units.join(unit_name(kind));
    if !path.is_file() {
        return Ok(false);
    }
    if !no_load {
        // "Not loaded" is not an error here: the point is that it is gone afterwards.
        let _ = systemctl(&["disable", "--now", &unit_name(kind)]);
    }
    std::fs::remove_file(&path)?;
    if !no_load {
        let _ = systemctl(&["daemon-reload"]);
    }
    Ok(true)
}

/// Pulls `MainPID=N` out of `systemctl show` output; 0 means no process.
fn running_pid(show: &str) -> Option<u32> {
    show.lines()
        .find_map(|l| l.strip_prefix("MainPID="))
        .and_then(|n| n.trim().parse().ok())
        .filter(|&pid| pid != 0)
}

pub fn state(kind: Kind, units: &Path) -> State {
    if !units.join(unit_name(kind)).is_file() {
        return State::NotInstalled;
    }
    let name = unit_name(kind);
    let active = systemctl(&["is-active", &name])
        .is_ok_and(|o| String::from_utf8_lossy(&o.stdout).trim() == "active");
    if !active {
        return State::Installed;
    }
    let pid = systemctl(&["show", "--property=MainPID", &name])
        .ok()
        .and_then(|o| running_pid(&String::from_utf8_lossy(&o.stdout)));
    State::Running(pid)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(kind: Kind) -> Spec {
        Spec {
            kind,
            exe: "/home/pi/.local/bin/stemma".into(),
            args: vec![
                "--data-dir".into(),
                "/media/pi/My Music/stemma".into(),
                "serve".into(),
            ],
            caffeinate: false,
            hosts_store: true,
            log: "/home/pi/.local/state/stemma/stemma-serve.log".into(),
        }
    }

    #[test]
    fn a_path_with_spaces_and_systemd_characters_stays_one_word() {
        let mut s = spec(Kind::Serve);
        s.args = vec!["/media/50%/\"q\"/$HOME".into()];
        let u = unit(&s);
        assert!(
            u.contains(
                "ExecStart=\"/home/pi/.local/bin/stemma\" \"/media/50%%/\\\"q\\\"/$$HOME\"\n"
            ),
            "{u}"
        );
        let plain = unit(&spec(Kind::Serve));
        assert!(plain.contains("\"/media/pi/My Music/stemma\""), "{plain}");
    }

    #[test]
    fn the_server_waits_for_the_network_and_always_comes_back() {
        let u = unit(&spec(Kind::Serve));
        assert!(u.contains("After=network-online.target"));
        assert!(u.contains("Restart=always\nRestartSec=30"));
        assert!(
            u.contains("StartLimitIntervalSec=0"),
            "a missing drive must not trip the limit"
        );
        assert!(u.contains("WantedBy=default.target"));
        assert!(u.contains("append:/home/pi/.local/state/stemma/stemma-serve.log"));
        assert!(!unit(&spec(Kind::Watch)).contains("network-online"));
    }

    // Unix paths: on Windows `/data/cfg` has no drive, so it is not absolute (and systemd is Linux).
    #[cfg(unix)]
    #[test]
    fn units_live_where_systemd_looks_for_a_persons_own() {
        let home = Path::new("/home/pi");
        assert_eq!(
            unit_dir(home, None),
            PathBuf::from("/home/pi/.config/systemd/user")
        );
        assert_eq!(
            unit_dir(home, Some("/data/cfg".into())),
            PathBuf::from("/data/cfg/systemd/user")
        );
        // A relative XDG_CONFIG_HOME is not valid; systemd ignores it, so do we.
        assert_eq!(
            unit_dir(home, Some("cfg".into())),
            PathBuf::from("/home/pi/.config/systemd/user")
        );
        assert_eq!(unit_name(Kind::Watch), "stemma-watch.service");
    }

    #[test]
    fn install_writes_atomically_replaces_and_uninstall_removes() {
        let home = tempfile::tempdir().unwrap();
        let units = unit_dir(home.path(), Some(home.path().join("cfg")));
        let mut s = spec(Kind::Serve);
        s.log = home
            .path()
            .join("logs/stemma-serve.log")
            .display()
            .to_string();
        let done = install(&s, &units, true).unwrap();
        assert_eq!(std::fs::read_to_string(&done.path).unwrap(), unit(&s));
        assert!(!done.path.with_extension("service.new").exists());
        assert!(!done.lingering, "nothing is loaded with --no-load");
        s.args.push("--allow-remote".into());
        install(&s, &units, true).unwrap();
        assert!(std::fs::read_to_string(&done.path)
            .unwrap()
            .contains("--allow-remote"));
        assert_eq!(state(Kind::Serve, &units), State::Installed);
        assert!(uninstall(Kind::Serve, &units, true).unwrap());
        assert!(!uninstall(Kind::Serve, &units, true).unwrap());
        assert_eq!(state(Kind::Serve, &units), State::NotInstalled);
    }

    #[test]
    fn the_pid_is_read_from_systemctl_show() {
        assert_eq!(running_pid("MainPID=4242\n"), Some(4242));
        assert_eq!(running_pid("MainPID=0\n"), None);
        assert_eq!(running_pid(""), None);
    }
}
