//! Per-user agents under launchd (macOS), Task Scheduler (Windows) and systemd (Linux).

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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Manager {
    Launchd,
    TaskScheduler,
    Systemd,
}

/// What the tray's "Quit Stemma" stops, in order; never the tray itself, which exits on its own.
pub const QUIT_STOPS: [Kind; 2] = [Kind::Serve, Kind::Watch];

pub trait ServiceManager {
    fn render(&self, spec: &Spec) -> Res<String>;
    /// Starts it unless `no_load`. Returns lines to tell the person.
    fn install(&self, spec: &Spec, home: &Path, no_load: bool) -> Res<Vec<String>>;
    /// False when it was not installed.
    fn uninstall(&self, kind: Kind, home: &Path) -> Res<bool>;
    fn state(&self, kind: Kind, home: &Path) -> State;
    #[cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))] // only the tray asks
    fn starts_at_login(&self, kind: Kind, home: &Path) -> Res<bool>;
    #[cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))] // only the tray asks
    /// Affects only the next login: never removes, stops or starts the agent, so the tray can turn
    /// its own agent off and keep running.
    fn set_starts_at_login(&self, kind: Kind, home: &Path, on: bool) -> Res<()>;
}

#[cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))] // only the tray asks
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AtLogin {
    NotSetUp,
    On,
    Off,
    Partly,
}

#[cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))] // only the tray asks
impl AtLogin {
    pub fn from_answers(answers: &[bool]) -> Self {
        match (answers.iter().any(|a| *a), answers.iter().all(|a| *a)) {
            _ if answers.is_empty() => AtLogin::NotSetUp,
            (_, true) => AtLogin::On,
            (false, _) => AtLogin::Off,
            _ => AtLogin::Partly,
        }
    }
}

#[cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))] // only the tray asks
pub fn at_login(home: &Path) -> AtLogin {
    let m = Manager::current().implementation();
    let answers: Vec<bool> = Kind::ALL
        .iter()
        .filter(|k| m.state(**k, home) != State::NotInstalled)
        .map(|k| m.starts_at_login(*k, home).unwrap_or(true))
        .collect();
    AtLogin::from_answers(&answers)
}

#[cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))] // only the tray asks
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

#[derive(Clone, Debug)]
pub struct Spec {
    pub kind: Kind,
    pub exe: String,
    pub args: Vec<String>,
    pub caffeinate: bool,
    /// Serves a store kept on this computer, so installing adds the hosting advice.
    pub hosts_store: bool,
    pub log: String,
}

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
    /// Defined, but not running (or its manager cannot say).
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
