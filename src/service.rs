//! `stemma service`: install Stemma as a background service, so the server (or the folder watcher,
//! or the tray) starts at login and comes back if it stops: a launchd login agent on macOS, a
//! Task Scheduler task on Windows (`schtasks`), a systemd user unit on Linux (`systemd`).
//!
//! The plist text and the file locations are plain functions, tested everywhere. Only the calls
//! to `launchctl` are macOS-specific, and they are skipped with `--no-load`.
//!
//! Why a *login agent* and not a system daemon: the data usually lives on an external drive that
//! macOS mounts for the logged-in user, and the tray needs the user's session. The Mac Mini
//! should be set to log in automatically after a restart.

use std::error::Error;
use std::path::{Path, PathBuf};
use std::process::Command;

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

impl Manager {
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
    pub log: String,
}

fn xml(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// The launchd property list for `spec`.
pub fn plist(spec: &Spec) -> String {
    let mut argv: Vec<&str> = Vec::new();
    if spec.caffeinate {
        argv.extend(["/usr/bin/caffeinate", "-s"]);
    }
    argv.push(&spec.exe);
    argv.extend(spec.args.iter().map(String::as_str));
    let args: String = argv
        .iter()
        .map(|a| format!("    <string>{}</string>\n", xml(a)))
        .collect();
    // The server must come back when the drive it needs is mounted late: it exits with an error
    // while the store is missing, and launchd retries (no more often than ThrottleInterval).
    // The tray is different: quitting from its menu should stick.
    let keep_alive = match spec.kind {
        Kind::Tray => "<dict>\n    <key>SuccessfulExit</key>\n    <false/>\n  </dict>",
        _ => "<true/>",
    };
    let process = match spec.kind {
        Kind::Tray => "Interactive",
        _ => "Background",
    };
    // launchd starts agents with a bare PATH; ffmpeg and ffprobe live in Homebrew's directory.
    let path = "/opt/homebrew/bin:/opt/homebrew/sbin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin";
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
<plist version=\"1.0\">\n\
<dict>\n\
  <key>Label</key>\n  <string>{label}</string>\n\
  <key>ProgramArguments</key>\n  <array>\n{args}  </array>\n\
  <key>EnvironmentVariables</key>\n  <dict>\n    <key>PATH</key>\n    <string>{path}</string>\n  </dict>\n\
  <key>RunAtLoad</key>\n  <true/>\n\
  <key>KeepAlive</key>\n  {keep_alive}\n\
  <key>ThrottleInterval</key>\n  <integer>30</integer>\n\
  <key>ProcessType</key>\n  <string>{process}</string>\n\
  <key>StandardOutPath</key>\n  <string>{log}</string>\n\
  <key>StandardErrorPath</key>\n  <string>{log}</string>\n\
</dict>\n\
</plist>\n",
        label = spec.kind.label(),
        log = xml(&spec.log),
    )
}

pub fn plist_path(home: &Path, kind: Kind) -> PathBuf {
    home.join("Library/LaunchAgents")
        .join(format!("{}.plist", kind.label()))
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

fn uid() -> Res<String> {
    if !cfg!(target_os = "macos") {
        return Err("launchd is macOS only".into());
    }
    let out = Command::new("/usr/bin/id").arg("-u").output()?;
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

fn launchctl(args: &[&str]) -> Res<std::process::Output> {
    if !cfg!(target_os = "macos") {
        return Err("launchd is macOS only; use --print to see the agent, or --no-load".into());
    }
    Ok(Command::new("/bin/launchctl").args(args).output()?)
}

/// Whether installing or uninstalling also starts or stops the agent through `launchctl` now,
/// or only writes or removes its file (it then takes effect at the next login).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Launchctl {
    Run,
    Skip,
}

/// Writes the agent file and, with [`Launchctl::Run`], (re)starts it under launchd.
/// Returns the path written. An existing agent is replaced.
pub fn install(spec: &Spec, home: &Path, launchctl_now: Launchctl) -> Res<PathBuf> {
    let path = plist_path(home, spec.kind);
    std::fs::create_dir_all(path.parent().expect("has a parent"))?;
    std::fs::create_dir_all(Path::new(&spec.log).parent().unwrap_or(Path::new("/")))?;
    // Write beside the target, then rename, so launchd never reads half a file.
    let staged = path.with_extension("plist.new");
    std::fs::write(&staged, plist(spec))?;
    std::fs::rename(&staged, &path)?;
    if launchctl_now == Launchctl::Run {
        let domain = format!("gui/{}", uid()?);
        // Replacing a loaded agent: unload the old one first. "Not loaded" is not an error.
        let _ = launchctl(&["bootout", &format!("{domain}/{}", spec.kind.label())]);
        // bootout returns before the old process has finished exiting (a server shuts down
        // gracefully), and bootstrap fails with "5: Input/output error" until it has. Retry briefly.
        let mut out = launchctl(&["bootstrap", &domain, &path.to_string_lossy()])?;
        for _ in 0..20 {
            if out.status.success() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(500));
            out = launchctl(&["bootstrap", &domain, &path.to_string_lossy()])?;
        }
        if !out.status.success() {
            return Err(format!(
                "launchctl bootstrap failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            )
            .into());
        }
    }
    Ok(path)
}

/// Removes the agent's file, first stopping it with [`Launchctl::Run`]. Returns false if
/// nothing was installed.
pub fn uninstall(kind: Kind, home: &Path, launchctl_now: Launchctl) -> Res<bool> {
    let path = plist_path(home, kind);
    if launchctl_now == Launchctl::Run {
        let domain = format!("gui/{}", uid()?);
        let _ = launchctl(&["bootout", &format!("{domain}/{}", kind.label())]);
    }
    match std::fs::remove_file(&path) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

/// Restarts every installed agent under launchd (`launchctl kickstart -k`: stop, then start).
/// `Tray` is restarted last, because when the caller is the tray, restarting it ends the caller.
/// Returns the kinds that were restarted; agents that are not installed are skipped.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))] // the macOS tray's "Restart"
pub fn restart_all(home: &Path) -> Res<Vec<Kind>> {
    let domain = format!("gui/{}", uid()?);
    let mut done = Vec::new();
    for kind in restart_order() {
        if !plist_path(home, kind).is_file() {
            continue;
        }
        let out = launchctl(&["kickstart", "-k", &format!("{domain}/{}", kind.label())])?;
        if !out.status.success() {
            return Err(format!(
                "could not restart {}: {}",
                kind.label(),
                String::from_utf8_lossy(&out.stderr).trim()
            )
            .into());
        }
        done.push(kind);
    }
    Ok(done)
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn restart_order() -> [Kind; 3] {
    [Kind::Serve, Kind::Watch, Kind::Tray]
}

#[derive(Debug, PartialEq, Eq)]
pub enum State {
    NotInstalled,
    /// The file exists but launchd is not running it (or this is not macOS).
    Installed,
    Running(Option<u32>),
}

/// Pulls `pid = N` out of `launchctl print` output.
fn running_pid(print: &str) -> Option<u32> {
    print.lines().find_map(|l| {
        l.trim()
            .strip_prefix("pid = ")
            .and_then(|n| n.trim().parse().ok())
    })
}

pub fn state(kind: Kind, home: &Path) -> State {
    if !plist_path(home, kind).is_file() {
        return State::NotInstalled;
    }
    let Ok(domain) = uid().map(|u| format!("gui/{u}")) else {
        return State::Installed;
    };
    match launchctl(&["print", &format!("{domain}/{}", kind.label())]) {
        Ok(out) if out.status.success() => {
            State::Running(running_pid(&String::from_utf8_lossy(&out.stdout)))
        }
        _ => State::Installed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(kind: Kind) -> Spec {
        Spec {
            kind,
            exe: "/Users/a&b/stemma".into(),
            args: vec![
                "--data-dir".into(),
                "/Volumes/My <Drive>/stemma".into(),
                "serve".into(),
            ],
            caffeinate: true,
            log: "/Users/a/Library/Logs/stemma-serve.log".into(),
        }
    }

    #[test]
    fn plist_escapes_and_orders_arguments() {
        let p = plist(&spec(Kind::Serve));
        assert!(p.contains("<string>app.stemma.serve</string>"));
        assert!(p.contains("/Users/a&amp;b/stemma"));
        assert!(p.contains("/Volumes/My &lt;Drive&gt;/stemma"));
        let c = p.find("caffeinate").unwrap();
        let e = p.find("/Users/a&amp;b").unwrap();
        let s = p.find("<string>serve</string>").unwrap();
        assert!(c < e && e < s, "caffeinate wraps the binary: {p}");
        assert!(p.contains("/opt/homebrew/bin"), "ffmpeg must be on PATH");
    }

    #[test]
    fn serve_always_restarts_but_a_quit_tray_stays_quit() {
        assert!(plist(&spec(Kind::Serve)).contains("<key>KeepAlive</key>\n  <true/>"));
        let tray = plist(&spec(Kind::Tray));
        assert!(tray.contains("SuccessfulExit"));
        assert!(tray.contains("Interactive"));
    }

    #[test]
    fn no_caffeinate_means_the_binary_is_first() {
        let mut s = spec(Kind::Watch);
        s.caffeinate = false;
        assert!(!plist(&s).contains("caffeinate"));
    }

    #[test]
    fn install_writes_atomically_and_replaces_then_uninstall_removes() {
        let home = tempfile::tempdir().unwrap();
        let mut s = spec(Kind::Serve);
        // Inside the temp home: on Windows log_path() is the real %LOCALAPPDATA%.
        s.log = home
            .path()
            .join("Library/Logs/stemma-serve.log")
            .display()
            .to_string();
        let path = install(&s, home.path(), Launchctl::Skip).unwrap();
        assert_eq!(path, plist_path(home.path(), Kind::Serve));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), plist(&s));
        assert!(!path.with_extension("plist.new").exists());
        // Installing again replaces it.
        s.args.push("--allow-remote".into());
        install(&s, home.path(), Launchctl::Skip).unwrap();
        assert!(std::fs::read_to_string(&path)
            .unwrap()
            .contains("--allow-remote"));
        assert!(uninstall(Kind::Serve, home.path(), Launchctl::Skip).unwrap());
        assert!(!uninstall(Kind::Serve, home.path(), Launchctl::Skip).unwrap());
        assert_eq!(state(Kind::Serve, home.path()), State::NotInstalled);
    }

    #[test]
    fn the_tray_is_restarted_last() {
        assert_eq!(restart_order().last(), Some(&Kind::Tray));
        assert_eq!(restart_order().len(), Kind::ALL.len());
    }

    #[test]
    fn pid_is_read_from_launchctl_print() {
        let text = "app.stemma.serve = {\n\tstate = running\n\tpid = 4242\n\tlast exit code = 0\n}";
        assert_eq!(running_pid(text), Some(4242));
        assert_eq!(running_pid("state = waiting"), None);
    }
}
