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
    if !all_running || !installed_from(&me, &dest) {
        install(false, &Choice::default())?;
    }
    wait_for_page();
    open()
}

/// Beside the installed program: which program it was copied from, and what it became.
pub(super) const SOURCE_RECORD: &str = "stemma.source";

/// Notes that `dest` was installed from `source`. The two differ on macOS, where the copy is
/// signed again. A record that cannot be written only costs a reinstall at the next opening.
pub(super) fn record_source(source: &Path, dest: &Path) {
    if let Some(record) = source_record(source, dest) {
        let _ = std::fs::write(dest.with_file_name(SOURCE_RECORD), record);
    }
}

/// `dest` is `me`, or is still what installing `me` made of it. A newer download, or anything
/// else that replaced the installed copy, is not.
fn installed_from(me: &Path, dest: &Path) -> bool {
    let Some(now) = source_record(me, dest) else {
        return false;
    };
    let same_bytes = digest(me) == digest(dest);
    same_bytes
        || std::fs::read_to_string(dest.with_file_name(SOURCE_RECORD)).is_ok_and(|r| r == now)
}

fn source_record(source: &Path, dest: &Path) -> Option<String> {
    Some(format!("{}\n{}\n", digest(source)?, digest(dest)?))
}

fn digest(path: &Path) -> Option<blake3::Hash> {
    let mut h = blake3::Hasher::new();
    h.update_reader(std::fs::File::open(path).ok()?).ok()?;
    Some(h.finalize())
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
    fn a_copy_signed_again_at_install_is_not_reinstalled() {
        let d = tempfile::tempdir().unwrap();
        let (app, dest) = (d.path().join("app"), d.path().join("stemma"));
        std::fs::write(&app, b"one build, signed in the bundle").unwrap();
        std::fs::write(&dest, b"one build, signed on its own").unwrap();
        assert!(!installed_from(&app, &dest), "no record yet");
        record_source(&app, &dest);
        assert!(installed_from(&app, &dest));
        // A newer download.
        std::fs::write(&app, b"newer build").unwrap();
        assert!(!installed_from(&app, &dest));
        // The installed copy replaced by something else, the old app opened again.
        std::fs::write(&app, b"one build, signed in the bundle").unwrap();
        std::fs::write(&dest, b"a build from source").unwrap();
        assert!(!installed_from(&app, &dest));
    }

    #[test]
    fn the_same_bytes_need_no_record_and_a_missing_program_is_not_installed() {
        let d = tempfile::tempdir().unwrap();
        let (a, b) = (d.path().join("a"), d.path().join("b"));
        std::fs::write(&a, b"one build").unwrap();
        std::fs::write(&b, b"one build").unwrap();
        assert!(installed_from(&a, &b));
        assert!(!installed_from(&a, &d.path().join("missing")));
        assert!(!installed_from(&d.path().join("missing"), &b));
    }
}
