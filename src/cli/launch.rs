//! What opening Stemma does when nothing typed a command: the macOS app, the Windows Start menu
//! shortcut, the Linux desktop entry. why: docs/install.md, "What opening Stemma does"

use super::install_cmds::{destination, install, kinds, open, page_url, Choice};
use super::CliResult;
use crate::service::{self, Manager, State};
use std::path::Path;
use std::time::{Duration, Instant};

/// How long the page may take to answer after the services start.
const PAGE_WAIT: Duration = Duration::from_secs(20);

/// Installs this copy when it is not the installed one or a service is missing or stopped, then
/// opens the page. A failure is shown in a window: there is no terminal to read it in.
pub(super) fn launch() -> CliResult {
    let done = launch_steps();
    if let Err(e) = &done {
        crate::platform::alert(
            "Stemma could not start",
            &format!("{e}\n\nThe logs are in {}.", logs_folder()),
        );
    }
    done
}

fn launch_steps() -> CliResult {
    let home = service::home_dir()?;
    let manager = Manager::current();
    let services = manager.implementation();
    let me = std::env::current_exe()?;
    let dest = destination()?;
    let all_running = kinds()
        .into_iter()
        .all(|k| matches!(services.state(k, &home), State::Running(_)));
    if !all_running || !same_program(&me, &dest) {
        install(false, &Choice::default())?;
    }
    wait_for_page();
    open()
}

/// Byte for byte: a newer download replaces the installed copy, the same one is left running.
fn same_program(a: &Path, b: &Path) -> bool {
    let digest = |p: &Path| -> Option<blake3::Hash> {
        let mut h = blake3::Hasher::new();
        h.update_reader(std::fs::File::open(p).ok()?).ok()?;
        Some(h.finalize())
    };
    match (digest(a), digest(b)) {
        (Some(x), Some(y)) => x == y,
        _ => false,
    }
}

/// Opening the page before the server answers shows the browser's own error; past the wait it
/// opens anyway, and the page says what it can.
fn wait_for_page() {
    let Ok(url) = crate::net::host::parse_server_url(&page_url()) else {
        return;
    };
    let start = Instant::now();
    while start.elapsed() < PAGE_WAIT {
        if crate::net::http::probe_node(&url).is_some() {
            return;
        }
        std::thread::sleep(Duration::from_millis(300));
    }
}

fn logs_folder() -> String {
    service::home_dir()
        .map(|home| service::log_path(&home, service::Kind::Serve))
        .ok()
        .and_then(|p| p.parent().map(|d| d.display().to_string()))
        .unwrap_or_else(|| "the Stemma logs folder".into())
}

/// The program is the main executable of an `.app` bundle: Finder started it, with no command.
pub(super) fn started_as_app() -> bool {
    cfg!(target_os = "macos") && started_from_bundle()
}

/// This copy of the program is the one inside `Stemma.app`.
pub(super) fn started_from_bundle() -> bool {
    std::env::current_exe().is_ok_and(|exe| in_app_bundle(&exe))
}

/// `<something>.app/Contents/MacOS/<exe>`.
fn in_app_bundle(exe: &Path) -> bool {
    let mut up = exe.ancestors().skip(1);
    let (macos, contents, bundle) = (up.next(), up.next(), up.next());
    macos.is_some_and(|d| d.ends_with("MacOS"))
        && contents.is_some_and(|d| d.ends_with("Contents"))
        && bundle.is_some_and(|d| d.extension().is_some_and(|e| e == "app"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_app_bundles_own_program_counts_as_started_by_finder() {
        assert!(in_app_bundle(Path::new(
            "/Applications/Stemma.app/Contents/MacOS/stemma"
        )));
        assert!(in_app_bundle(Path::new(
            "/private/var/folders/x/AppTranslocation/1/d/Stemma.app/Contents/MacOS/stemma"
        )));
        assert!(!in_app_bundle(Path::new("/Users/me/.local/bin/stemma")));
        assert!(!in_app_bundle(Path::new(
            "/Applications/Stemma.app/Contents/Resources/stemma"
        )));
        assert!(!in_app_bundle(Path::new("/tmp/MacOS/Contents/stemma")));
    }

    #[test]
    fn the_same_bytes_are_the_same_program_and_a_missing_one_is_not() {
        let d = tempfile::tempdir().unwrap();
        let (a, b, c) = (d.path().join("a"), d.path().join("b"), d.path().join("c"));
        std::fs::write(&a, b"one build").unwrap();
        std::fs::write(&b, b"one build").unwrap();
        std::fs::write(&c, b"newer build").unwrap();
        assert!(same_program(&a, &b));
        assert!(!same_program(&a, &c));
        assert!(!same_program(&a, &d.path().join("missing")));
    }
}
