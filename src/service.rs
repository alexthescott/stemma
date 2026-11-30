//! `stemma service`: install Stemma as a background service, so the server (or the folder watcher,
//! or the tray) starts at login and comes back if it stops: a launchd login agent on macOS, a
//! Task Scheduler task on Windows (`schtasks`), a systemd user unit on Linux (`systemd`).
//!
//! This file holds what the three share: what can be installed (`Kind`), what an install is
//! (`Spec`), which manager this system has (`Manager`), and where the logs go.

use std::error::Error;
use std::path::{Path, PathBuf};

pub mod launchd;
pub mod schtasks;
pub mod systemd;

type Res<T> = Result<T, Box<dyn Error>>;

#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum Kind {
    /// The web server (`stemma serve`).
    Serve,
    /// Folder sync in the background (`stemma watch`).
    Watch,
    /// The menu-bar status icon (`stemma tray`).
    Tray,
}

impl Kind {
    pub const ALL: [Kind; 3] = [Kind::Serve, Kind::Watch, Kind::Tray];

    pub fn label(self) -> &'static str {
        match self {
            Kind::Serve => "app.stemma.serve",
            Kind::Watch => "app.stemma.watch",
            Kind::Tray => "app.stemma.tray",
        }
    }

    /// What a person sees this agent called on this system: the launchd label on the Mac, the
    /// Task Scheduler task (`\Stemma\serve`) on Windows.
    pub fn shown(self) -> String {
        if cfg!(windows) {
            schtasks::task_name(self)
        } else {
            self.label().to_owned()
        }
    }

    fn name(self) -> &'static str {
        match self {
            Kind::Serve => "serve",
            Kind::Watch => "watch",
            Kind::Tray => "tray",
        }
    }
}

/// What keeps Stemma running on this operating system. Each has its own module; the commands ask
/// `Manager::current()` once instead of testing the operating system wherever they differ.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Manager {
    /// macOS: this module.
    Launchd,
    /// Windows 11: `schtasks`.
    TaskScheduler,
    /// Linux, including a Raspberry Pi: `systemd`.
    Systemd,
}

/// What "Quit Stemma" in the tray stops, in this order: the server and the folder watcher. Never
/// the tray itself, which leaves on its own. They stay installed and start again at next login.
pub const QUIT_STOPS: [Kind; 2] = [Kind::Serve, Kind::Watch];

/// What every manager can do with a service. Each lives in its own module; callers hold one
/// through `Manager::implementation` and never test the operating system themselves.
pub trait ServiceManager {
    /// The definition as text (a plist, a task, a unit), for `--print`.
    fn render(&self, spec: &Spec) -> Res<String>;
    /// Writes the definition and, unless `no_load`, starts it. Returns what to tell the person.
    fn install(&self, spec: &Spec, home: &Path, no_load: bool) -> Res<Vec<String>>;
    /// Stops and removes it. False when it was not installed.
    fn uninstall(&self, kind: Kind, home: &Path) -> Res<bool>;
    fn state(&self, kind: Kind, home: &Path) -> State;
    /// Whether this installed agent starts at login.
    fn starts_at_login(&self, kind: Kind, home: &Path) -> Res<bool>;
    /// Turns starting at login on or off. Never removes the agent and never stops or starts what
    /// is running now: it only decides whether the agent starts at the next login, so the tray can
    /// turn its own agent off and keep running.
    fn set_starts_at_login(&self, kind: Kind, home: &Path, on: bool) -> Res<()>;
}

/// Whether Stemma starts at login, over every agent installed on this computer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AtLogin {
    /// Nothing installed (`stemma service install` was never run).
    NotSetUp,
    On,
    Off,
    /// Some installed agents start at login and some do not.
    Partly,
}

impl AtLogin {
    /// From each installed agent's answer; an agent that cannot say counts as on (the default).
    pub fn from_answers(answers: &[bool]) -> Self {
        match (answers.iter().any(|a| *a), answers.iter().all(|a| *a)) {
            _ if answers.is_empty() => AtLogin::NotSetUp,
            (_, true) => AtLogin::On,
            (false, _) => AtLogin::Off,
            _ => AtLogin::Partly,
        }
    }
}

/// Whether the agents installed here start at login.
pub fn at_login(home: &Path) -> AtLogin {
    let m = Manager::current().implementation();
    let answers: Vec<bool> = Kind::ALL
        .iter()
        .filter(|k| m.state(**k, home) != State::NotInstalled)
        .map(|k| m.starts_at_login(*k, home).unwrap_or(true))
        .collect();
    AtLogin::from_answers(&answers)
}

/// Turns starting at login on or off for every installed agent. Returns the kinds changed.
pub fn set_at_login(home: &Path, on: bool) -> Res<Vec<Kind>> {
    let m = Manager::current().implementation();
    let mut done = Vec::new();
    for kind in Kind::ALL {
        if m.state(kind, home) == State::NotInstalled {
            continue;
        }
        m.set_starts_at_login(kind, home, on)?;
        done.push(kind);
    }
    Ok(done)
}

impl Manager {
    /// The code that does this manager's work.
    pub fn implementation(self) -> &'static dyn ServiceManager {
        match self {
            Manager::Launchd => &launchd::Launchd,
            Manager::TaskScheduler => &schtasks::TaskScheduler,
            Manager::Systemd => &systemd::Systemd,
        }
    }

    pub fn current() -> Manager {
        if cfg!(windows) {
            Manager::TaskScheduler
        } else if cfg!(target_os = "macos") {
            Manager::Launchd
        } else {
            Manager::Systemd
        }
    }
}

/// Everything needed to write one agent.
#[derive(Clone, Debug)]
pub struct Spec {
    pub kind: Kind,
    /// The stemma binary.
    pub exe: String,
    /// Arguments after the binary (`--data-dir X serve --bind ...`).
    pub args: Vec<String>,
    /// Run under `caffeinate -s` so the Mac does not sleep while serving.
    pub caffeinate: bool,
    /// This serves a store kept on this computer, not just this computer's own folders. Installing
    /// it then says what a host needs to know (log in after a restart, a drive that may be late).
    pub hosts_store: bool,
    pub log: String,
}

/// The agent's log, in the folder every other Stemma log goes to (`platform::log_dir`).
pub fn log_path(home: &Path, kind: Kind) -> PathBuf {
    let dir = crate::platform::log_dir().unwrap_or_else(|| {
        home.join(match Manager::current() {
            Manager::Launchd => "Library/Logs",
            Manager::TaskScheduler => "AppData/Local/stemma/logs",
            Manager::Systemd => ".local/state/stemma",
        })
    });
    dir.join(format!("stemma-{}.log", kind.name()))
}

/// `$HOME`, else `%USERPROFILE%` (Windows sets only the latter).
pub fn home_dir() -> Res<PathBuf> {
    ["HOME", "USERPROFILE"]
        .iter()
        .find_map(|k| std::env::var_os(k).filter(|v| !v.is_empty()))
        .map(PathBuf::from)
        .ok_or_else(|| "neither HOME nor USERPROFILE is set".into())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    NotInstalled,
    /// The file exists but launchd is not running it (or this is not macOS).
    Installed,
    Running(Option<u32>),
}

#[cfg(test)]
mod quit_tests {
    use super::*;

    #[test]
    fn at_login_sums_up_the_installed_agents() {
        assert_eq!(AtLogin::from_answers(&[]), AtLogin::NotSetUp);
        assert_eq!(AtLogin::from_answers(&[true, true]), AtLogin::On);
        assert_eq!(AtLogin::from_answers(&[false, false]), AtLogin::Off);
        assert_eq!(AtLogin::from_answers(&[true, false]), AtLogin::Partly);
    }

    #[test]
    fn quitting_stops_the_server_and_the_watcher_but_never_the_tray_itself() {
        assert_eq!(QUIT_STOPS, [Kind::Serve, Kind::Watch]);
        assert!(!QUIT_STOPS.contains(&Kind::Tray));
    }
}
