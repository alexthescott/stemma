//! `stemma watch`: look at linked folders now and then and say when one needs a person.
//!
//! Strictly read-only. It never uploads, never changes a local file and never makes a version:
//! pushing, bringing in and reconciling are explicit actions in the web UI or on the command
//! line. Each round it compares every folder with its node (the same comparison as
//! `stemma reconcile`) and prints a line when a folder's state is new or has changed, so the
//! log reads as a history of what needed attention and when. Errors never stop the loop; an
//! unplugged drive or offline node is simply reported as that state.

use super::flow;
use super::links;
use super::status::FolderState;
use super::CliResult;
use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

/// How often folders are looked at unless told otherwise.
pub const DEFAULT_INTERVAL: Duration = Duration::from_secs(60 * 60);

/// The waits before looking again at folders whose node did not answer at start-up.
const STARTUP_RETRIES: [Duration; 4] = [
    Duration::from_secs(15),
    Duration::from_secs(30),
    Duration::from_secs(60),
    Duration::from_secs(120),
];

#[derive(Clone, Debug)]
pub struct Config {
    /// How long to wait between rounds.
    pub interval: Duration,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            interval: DEFAULT_INTERVAL,
        }
    }
}

fn stamp() -> String {
    // No date crate in the client; the time of day is enough to read a log.
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    format!(
        "[{:02}:{:02}:{:02}]",
        secs / 3600 % 24,
        secs / 60 % 60,
        secs % 60
    )
}

/// A short phrase for what a state means for the person.
fn describe(state: FolderState, mine: usize, behind: usize) -> String {
    match state {
        FolderState::Synced => "in sync".into(),
        FolderState::Pending => format!("{mine} file(s) changed here, not pushed"),
        FolderState::Behind => format!("the node is ahead by {behind} version(s)"),
        FolderState::Diverged => format!(
            "diverged: {mine} file(s) changed here and the node moved on by {behind} version(s)"
        ),
        FolderState::LineGone => "its line was deleted on the node; files untouched".into(),
        FolderState::Offline => "the node cannot be reached".into(),
        FolderState::FolderMissing => "the folder cannot be found (is a drive unplugged?)".into(),
        FolderState::NeverSynced => "never synced".into(),
        FolderState::Error => "could not be checked".into(),
    }
}

/// One round: compares every picked folder and reports the ones whose state changed since the
/// last round (`seen` remembers the previous state per folder). Returns the folders whose node
/// did not answer.
fn round(dir: &Path, picked: &[String], seen: &mut BTreeMap<String, FolderState>) -> Vec<String> {
    let mut offline = Vec::new();
    let all = match links::load(dir) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{} cannot read the linked folders: {e}", stamp());
            return offline;
        }
    };
    for link in all.links.iter().filter(|l| picked.contains(&l.dir)) {
        match flow::inspect(link, dir) {
            Ok(i) => {
                if i.state == FolderState::Offline {
                    offline.push(link.dir.clone());
                }
                if seen.insert(link.dir.clone(), i.state) != Some(i.state) {
                    println!(
                        "{} {} ({}): {}",
                        stamp(),
                        link.dir,
                        link.project,
                        describe(i.state, i.mine.len(), i.theirs.len())
                    );
                }
            }
            Err(e) => eprintln!("{} {}: {e}", stamp(), link.dir),
        }
    }
    offline
}

/// Looks again, a few times, at folders whose node did not answer on the first round. At login or
/// after a restart the node may still be starting, and the next regular round is an hour away.
fn settle(
    mut offline: Vec<String>,
    mut look: impl FnMut(&[String]) -> Vec<String>,
    mut wait: impl FnMut(Duration),
) {
    for delay in STARTUP_RETRIES {
        if offline.is_empty() {
            return;
        }
        wait(delay);
        offline = look(&offline);
    }
}

pub fn watch(target: Option<&str>, cfg: &Config, dir: &Path) -> CliResult {
    let all = links::load(dir)?;
    let picked: Vec<String> = match target {
        Some(t) => {
            let hits = all.select(t);
            if hits.is_empty() {
                return Err(format!(
                    "no linked folder or project matches {t:?}; see: stemma links"
                )
                .into());
            }
            hits.into_iter().map(|i| all.links[i].dir.clone()).collect()
        }
        None => all.links.iter().map(|l| l.dir.clone()).collect(),
    };
    if picked.is_empty() {
        return Err("no folders are linked; use: stemma link <project> --dir <folder>".into());
    }
    println!(
        "Looking at {} folder{} every {}s. This only looks: nothing is sent or changed. Ctrl-C to stop.",
        picked.len(),
        if picked.len() == 1 { "" } else { "s" },
        cfg.interval.as_secs()
    );
    let mut seen = BTreeMap::new();
    let offline = round(dir, &picked, &mut seen);
    settle(
        offline,
        |folders| round(dir, folders, &mut seen),
        std::thread::sleep,
    );
    loop {
        std::thread::sleep(cfg.interval);
        round(dir, &picked, &mut seen);
    }
}

/// A launchd agent that runs `stemma watch` at login and restarts it if it stops.
pub fn launchd_plist(exe: &str, target: Option<&str>, log: &str) -> String {
    fn esc(s: &str) -> String {
        s.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
    }
    let mut args = format!(
        "    <string>{}</string>\n    <string>watch</string>\n",
        esc(exe)
    );
    if let Some(t) = target {
        args.push_str(&format!("    <string>{}</string>\n", esc(t)));
    }
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
<plist version=\"1.0\">\n\
<dict>\n\
  <key>Label</key>\n  <string>app.stemma.watch</string>\n\
  <key>ProgramArguments</key>\n  <array>\n{args}  </array>\n\
  <key>RunAtLoad</key>\n  <true/>\n\
  <key>KeepAlive</key>\n  <true/>\n\
  <key>ProcessType</key>\n  <string>Background</string>\n\
  <key>StandardOutPath</key>\n  <string>{log}</string>\n\
  <key>StandardErrorPath</key>\n  <string>{log}</string>\n\
</dict>\n\
</plist>\n",
        log = esc(log)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folders_are_looked_at_again_until_the_node_answers() {
        let mut looks: Vec<Vec<String>> = Vec::new();
        let mut waits = 0;
        settle(
            vec!["a".to_owned(), "b".to_owned()],
            |folders| {
                looks.push(folders.to_vec());
                if looks.len() == 1 {
                    vec!["b".to_owned()]
                } else {
                    Vec::new()
                }
            },
            |_| waits += 1,
        );
        assert_eq!(looks, [vec!["a", "b"], vec!["b"]]);
        assert_eq!(waits, 2);
    }

    #[test]
    fn a_node_that_stays_away_is_left_for_the_regular_rounds() {
        let mut looks = 0;
        settle(
            vec!["a".to_owned()],
            |folders| {
                looks += 1;
                folders.to_vec()
            },
            |_| {},
        );
        assert_eq!(looks, STARTUP_RETRIES.len());
    }

    #[test]
    fn folders_that_answered_are_not_looked_at_again() {
        let mut looks = 0;
        settle(
            Vec::new(),
            |_| {
                looks += 1;
                Vec::new()
            },
            |_| panic!("nothing to wait for"),
        );
        assert_eq!(looks, 0);
    }

    #[test]
    fn plist_escapes_and_names_the_command() {
        let p = launchd_plist("/Users/a&b/stemma", Some("My <Proj>"), "/l.log");
        assert!(p.contains("/Users/a&amp;b/stemma"));
        assert!(p.contains("My &lt;Proj&gt;"));
        assert!(p.contains("<string>watch</string>"));
        assert!(p.contains("<key>KeepAlive</key>"));
        assert!(p.contains("<string>/l.log</string>"));
    }
}
