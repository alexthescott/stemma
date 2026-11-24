//! macOS: a launchd login agent, so the server (or the folder watcher, or the tray) starts at login
//! and comes back if it stops.
//!
//! The plist text and the file locations are plain functions, tested everywhere. Only the calls
//! to `launchctl` are macOS-specific, and they are skipped with `--no-load`.
//!
//! Why a *login agent* and not a system daemon: the data usually lives on an external drive that
//! macOS mounts for the logged-in user, and the tray needs the user's session. The Mac Mini
//! should be set to log in automatically after a restart.

use super::{Kind, Spec, State};
use std::error::Error;
use std::path::{Path, PathBuf};
use std::process::Command;

type Res<T> = Result<T, Box<dyn Error>>;

fn xml(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// macOS: launchd login agents.
pub struct Launchd;

impl super::ServiceManager for Launchd {
    fn render(&self, spec: &Spec) -> Res<String> {
        Ok(plist(spec))
    }

    fn install(&self, spec: &Spec, home: &Path, no_load: bool) -> Res<Vec<String>> {
        let launchctl = if no_load {
            Launchctl::Skip
        } else {
            Launchctl::Run
        };
        let path = install(spec, home, launchctl)?;
        let mut told = vec![format!("wrote {}", path.display())];
        told.push(if no_load {
            format!(
                "not started; it will start at next login (or: launchctl bootstrap gui/$(id -u) {})",
                path.display()
            )
        } else {
            format!(
                "started; it will start again at every login. Log: {}",
                spec.log
            )
        });
        if spec.hosts_store {
            told.push(
                "The Mac Mini should log in automatically after a restart (System Settings > Users & Groups).\n\
                 If the drive is unplugged the server keeps retrying every 30 seconds until it is back."
                    .into(),
            );
        }
        Ok(told)
    }

    fn uninstall(&self, kind: Kind, home: &Path) -> Res<bool> {
        uninstall(kind, home, Launchctl::Run)
    }

    fn state(&self, kind: Kind, home: &Path) -> State {
        state(kind, home)
    }

    fn starts_at_login(&self, kind: Kind, _home: &Path) -> Res<bool> {
        let out = launchctl(&["print-disabled", &format!("gui/{}", uid()?)])?;
        if !out.status.success() {
            return Err("launchctl print-disabled failed".into());
        }
        Ok(!is_disabled(
            &String::from_utf8_lossy(&out.stdout),
            kind.label(),
        ))
    }

    fn set_starts_at_login(&self, kind: Kind, _home: &Path, on: bool) -> Res<()> {
        let target = format!("gui/{}/{}", uid()?, kind.label());
        let out = launchctl(&[if on { "enable" } else { "disable" }, &target])?;
        if !out.status.success() {
            return Err(format!(
                "launchctl could not change {}: {}",
                kind.label(),
                String::from_utf8_lossy(&out.stderr).trim()
            )
            .into());
        }
        Ok(())
    }
}

/// Whether `launchctl print-disabled` lists `label` as disabled. Newer macOS says
/// `"label" => disabled`, older `"label" => true`. A label not listed is enabled.
fn is_disabled(print: &str, label: &str) -> bool {
    let quoted = format!("\"{label}\"");
    print.lines().any(|l| {
        l.trim()
            .strip_prefix(&quoted)
            .and_then(|rest| rest.trim().strip_prefix("=>"))
            .is_some_and(|v| matches!(v.trim(), "disabled" | "true"))
    })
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
    crate::platform::replace_file(&path, plist(spec).as_bytes())?;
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

/// Stops the server and the watcher for the tray's "Quit": `launchctl bootout` unloads them
/// (KeepAlive would start a merely stopped one again). Their files stay, so they come back at the
/// next login. Agents that are not installed are skipped; returns the kinds stopped.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))] // the macOS tray's "Quit"
pub fn stop_all(home: &Path) -> Res<Vec<Kind>> {
    let domain = format!("gui/{}", uid()?);
    let mut done = Vec::new();
    for kind in super::QUIT_STOPS {
        if !plist_path(home, kind).is_file() {
            continue;
        }
        // "Not loaded" (already stopped) is fine: the point is that it is not running afterwards.
        let _ = launchctl(&["bootout", &format!("{domain}/{}", kind.label())]);
        done.push(kind);
    }
    Ok(done)
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn restart_order() -> [Kind; 3] {
    [Kind::Serve, Kind::Watch, Kind::Tray]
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
            hosts_store: true,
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
    fn installing_without_loading_says_where_and_only_hosts_get_the_hosting_advice() {
        use crate::service::ServiceManager;
        let home = tempfile::tempdir().unwrap();
        let mut s = spec(Kind::Serve);
        s.log = home
            .path()
            .join("Library/Logs/stemma-serve.log")
            .display()
            .to_string();
        let told = Launchd.install(&s, home.path(), true).unwrap();
        assert!(
            told[0].starts_with("wrote ") && told[0].ends_with("app.stemma.serve.plist"),
            "{told:?}"
        );
        assert!(told[1].starts_with("not started"), "{told:?}");
        assert!(
            told.iter().any(|l| l.contains("log in automatically")),
            "a host is told to log in"
        );
        s.hosts_store = false;
        let told = Launchd.install(&s, home.path(), true).unwrap();
        assert!(
            !told.iter().any(|l| l.contains("Mac Mini")),
            "a sync-only computer is not: {told:?}"
        );
    }

    #[test]
    fn the_tray_is_restarted_last() {
        assert_eq!(restart_order().last(), Some(&Kind::Tray));
        assert_eq!(restart_order().len(), Kind::ALL.len());
    }

    #[test]
    fn disabled_labels_are_read_from_print_disabled_old_and_new() {
        let new = "\tdisabled services = {\n\t\t\"app.stemma.serve\" => enabled\n\
                   \t\t\"app.stemma.tray\" => disabled\n\t}\n";
        assert!(!is_disabled(new, "app.stemma.serve"));
        assert!(is_disabled(new, "app.stemma.tray"));
        assert!(
            !is_disabled(new, "app.stemma.watch"),
            "not listed is enabled"
        );
        let old = "\t\"app.stemma.watch\" => true\n\t\"app.stemma.serve\" => false\n";
        assert!(is_disabled(old, "app.stemma.watch"));
        assert!(!is_disabled(old, "app.stemma.serve"));
        assert!(!is_disabled(old, "app.stemma"), "a prefix is not the label");
    }

    #[test]
    fn pid_is_read_from_launchctl_print() {
        let text = "app.stemma.serve = {\n\tstate = running\n\tpid = 4242\n\tlast exit code = 0\n}";
        assert_eq!(running_pid(text), Some(4242));
        assert_eq!(running_pid("state = waiting"), None);
    }
}
