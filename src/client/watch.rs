//! `stemma watch`: keep linked folders synced without anyone typing `stemma sync`.
//!
//! This is opt-in twice over: nothing runs unless the person starts `stemma watch`, and every
//! version it makes is marked (`sync::AUTO_PREFIX`) so the history can fold them away. It never
//! changes a local file; it only calls the same sync round `stemma sync` does, so all of that
//! round's safety rules (deletion guard, mid-sync change abort, branch instead of overwrite)
//! apply unchanged.
//!
//! Change detection is a cheap stat-only scan every few seconds (no hashing, no extra crate,
//! identical on macOS, Linux and Windows). A change only triggers a sync once the folder has
//! been *quiet* for a while, which both debounces bursts of saves and keeps a DAW that is
//! still bouncing a 2 GB file from being synced half-written. Errors back off exponentially
//! per link, so an unplugged drive or an offline server never turns into a hot loop. An error
//! that needs someone to act (an expired sign-in, names the server refuses, a deletion the
//! guard stops) is not retried on that schedule: the link waits for the folder to change, or
//! for the longest backoff, so the same doomed round isn't repeated meanwhile.

use super::creds;
use super::error::ClientResult;
use super::links::{self, Link};
use super::scan;
use super::sync::{self, Options};
use super::CliResult;
use crate::ingest::IgnoreRules;
use std::path::Path;
use std::time::{Duration, Instant};

#[derive(Clone, Debug)]
pub struct Config {
    /// How often folders are scanned for changes.
    pub interval: Duration,
    /// How long a folder must stay unchanged before it is synced.
    pub quiet: Duration,
    /// Sync at least this often even if no change was seen (cheap: unchanged files are cached).
    pub recheck: Duration,
    /// Longest wait between retries after repeated failures.
    pub max_backoff: Duration,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            interval: Duration::from_secs(5),
            quiet: Duration::from_secs(30),
            recheck: Duration::from_secs(15 * 60),
            max_backoff: Duration::from_secs(10 * 60),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Action {
    Wait,
    Sync,
}

/// The per-folder decision logic. Time is passed in so tests don't sleep.
#[derive(Debug, Default)]
pub struct Tracker {
    /// Fingerprint of the folder when it was last synced.
    synced: Option<u64>,
    /// The most recent fingerprint and when it first appeared.
    seen: Option<u64>,
    changed_at: Duration,
    last_sync_at: Duration,
    failures: u32,
    retry_at: Duration,
    /// After an error that needs someone to act: the fingerprint it failed on. A different
    /// fingerprint ends the wait early.
    blocked_on: Option<u64>,
}

impl Tracker {
    pub fn observe(&mut self, fp: u64, now: Duration, cfg: &Config) -> Action {
        if now < self.retry_at {
            if self.blocked_on.is_none_or(|b| b == fp) {
                return Action::Wait;
            }
            // The folder changed while it waited: treat it like any other change.
            self.retry_at = Duration::ZERO;
        }
        self.blocked_on = None;
        if self.synced == Some(fp) {
            self.seen = Some(fp);
            return if now.saturating_sub(self.last_sync_at) >= cfg.recheck {
                Action::Sync
            } else {
                Action::Wait
            };
        }
        if self.seen != Some(fp) {
            // New or still-changing: restart the quiet period.
            self.seen = Some(fp);
            self.changed_at = now;
            return Action::Wait;
        }
        if now.saturating_sub(self.changed_at) >= cfg.quiet {
            Action::Sync
        } else {
            Action::Wait
        }
    }

    /// `fp` is the fingerprint taken *before* the sync, so an edit made during it shows up as
    /// a difference on the next scan instead of being forgotten.
    pub fn synced(&mut self, fp: u64, now: Duration) {
        self.synced = Some(fp);
        self.last_sync_at = now;
        self.failures = 0;
        self.retry_at = Duration::ZERO;
        self.blocked_on = None;
    }

    /// A sync of fingerprint `fp` failed in a way that retrying won't fix by itself. Waits
    /// until the folder changes, or `max_backoff` at the longest (for fixes made elsewhere, such
    /// as signing in again). Returns that longest wait.
    pub fn blocked(&mut self, fp: u64, now: Duration, cfg: &Config) -> Duration {
        self.failures = self.failures.saturating_add(1);
        let wait = cfg.max_backoff.max(cfg.interval);
        self.retry_at = now + wait;
        self.blocked_on = Some(fp);
        self.seen = Some(fp);
        self.changed_at = now;
        wait
    }

    pub fn failed(&mut self, now: Duration, cfg: &Config) -> Duration {
        self.failures = self.failures.saturating_add(1);
        let factor = 1u32 << self.failures.min(16);
        let wait = cfg
            .interval
            .saturating_mul(factor)
            .min(cfg.max_backoff)
            .max(cfg.interval);
        self.retry_at = now + wait;
        self.blocked_on = None;
        // Look at the folder fresh once the wait is over.
        self.seen = None;
        wait
    }
}

/// A cheap summary of "what is in this folder right now": names, sizes and mtimes.
fn fingerprint(files: &[scan::ScanFile]) -> u64 {
    let mut h = blake3::Hasher::new();
    for f in files {
        h.update(f.rel.as_bytes());
        h.update(&[0]);
        h.update(&f.size.to_le_bytes());
        h.update(&f.mtime_ns.to_le_bytes());
    }
    let hash = h.finalize();
    u64::from_le_bytes(hash.as_bytes()[..8].try_into().expect("8 bytes"))
}

fn stamp() -> String {
    // No date crate in the client; seconds since start are enough to read a log.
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

/// Saves a link's progress without clobbering links added or removed while we were running.
fn persist(cfg_dir: &Path, link: &Link, original_dir: &str) -> ClientResult<()> {
    let mut all = links::load(cfg_dir)?;
    if let Some(slot) = all.links.iter_mut().find(|l| l.dir == original_dir) {
        slot.line.clone_from(&link.line);
        slot.last_synced.clone_from(&link.last_synced);
        links::save(cfg_dir, &all)?;
    }
    Ok(())
}

pub fn watch(target: Option<&str>, cfg: &Config, dir: &Path) -> CliResult {
    let all = links::load(dir)?;
    let picked: Vec<usize> = match target {
        Some(t) => {
            let hits = all.select(t);
            if hits.is_empty() {
                return Err(format!(
                    "no linked folder or project matches {t:?}; see: stemma links"
                )
                .into());
            }
            hits
        }
        None => (0..all.links.len()).collect(),
    };
    if picked.is_empty() {
        return Err("no folders are linked; use: stemma link <project> --dir <folder>".into());
    }
    // Fail early and clearly if we are not signed in, instead of retrying forever.
    let creds = creds::load(dir)?;
    for &i in &picked {
        if !creds.servers.contains_key(&all.links[i].server) {
            return Err(format!(
                "not signed in to {}; run: stemma login {}",
                all.links[i].server, all.links[i].server
            )
            .into());
        }
    }

    let mut watched: Vec<(Link, Tracker)> = picked
        .iter()
        .map(|&i| (all.links[i].clone(), Tracker::default()))
        .collect();
    println!(
        "Watching {} folder{}. A change is synced after {}s without further edits. Ctrl-C to stop.",
        watched.len(),
        if watched.len() == 1 { "" } else { "s" },
        cfg.quiet.as_secs()
    );
    for (l, _) in &watched {
        println!("  {} -> {} ({})", l.dir, l.project, l.server);
    }
    let start = Instant::now();
    loop {
        let now = start.elapsed();
        for (link, tracker) in &mut watched {
            let sc = match scan::scan(Path::new(&link.dir), &IgnoreRules::default()) {
                Ok(sc) => sc,
                Err(e) => {
                    let wait = tracker.failed(now, cfg);
                    eprintln!(
                        "{} {}: {e} (retrying in {}s)",
                        stamp(),
                        link.dir,
                        wait.as_secs()
                    );
                    continue;
                }
            };
            let fp = fingerprint(&sc.files);
            if tracker.observe(fp, now, cfg) != Action::Sync {
                continue;
            }
            let original_dir = link.dir.clone();
            let opts = Options {
                force: false,
                quiet: true,
                auto: true,
            };
            match sync::sync_once(link, dir, &opts) {
                Ok(r) => {
                    tracker.synced(fp, start.elapsed());
                    if !r.up_to_date {
                        println!(
                            "{} {}: synced ({} new, {} changed, {} removed; {} uploaded){}",
                            stamp(),
                            original_dir,
                            r.added,
                            r.modified,
                            r.removed,
                            sync::human_bytes(r.uploaded_bytes),
                            if r.branched {
                                format!(
                                    "; the line had moved, so this folder now follows {:?}",
                                    r.line
                                )
                            } else {
                                String::new()
                            }
                        );
                    }
                    if let Err(e) = persist(dir, link, &original_dir) {
                        eprintln!("{} could not save link state: {e}", stamp());
                    }
                }
                Err(e) if e.needs_attention() => {
                    let wait = tracker.blocked(fp, start.elapsed(), cfg);
                    eprintln!(
                        "{} {original_dir}: {e} (trying again when the folder changes, or in {}s)",
                        stamp(),
                        wait.as_secs()
                    );
                }
                Err(e) => {
                    let wait = tracker.failed(start.elapsed(), cfg);
                    eprintln!(
                        "{} {original_dir}: {e} (retrying in {}s)",
                        stamp(),
                        wait.as_secs()
                    );
                }
            }
        }
        std::thread::sleep(cfg.interval);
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

    fn cfg() -> Config {
        Config {
            interval: Duration::from_secs(5),
            quiet: Duration::from_secs(30),
            recheck: Duration::from_secs(600),
            max_backoff: Duration::from_secs(60),
        }
    }
    fn s(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    #[test]
    fn syncs_only_after_the_quiet_period() {
        let c = cfg();
        let mut t = Tracker::default();
        assert_eq!(t.observe(1, s(0), &c), Action::Wait);
        assert_eq!(t.observe(1, s(25), &c), Action::Wait);
        assert_eq!(t.observe(1, s(30), &c), Action::Sync);
    }

    #[test]
    fn more_edits_restart_the_quiet_period() {
        let c = cfg();
        let mut t = Tracker::default();
        t.observe(1, s(0), &c);
        assert_eq!(t.observe(2, s(20), &c), Action::Wait);
        // 30 s after the first change but only 15 s after the second.
        assert_eq!(t.observe(2, s(35), &c), Action::Wait);
        assert_eq!(t.observe(2, s(50), &c), Action::Sync);
    }

    #[test]
    fn nothing_to_do_once_synced_until_recheck() {
        let c = cfg();
        let mut t = Tracker::default();
        t.synced(7, s(0));
        assert_eq!(t.observe(7, s(100), &c), Action::Wait);
        assert_eq!(t.observe(7, s(599), &c), Action::Wait);
        assert_eq!(t.observe(7, s(600), &c), Action::Sync);
    }

    #[test]
    fn an_edit_during_a_sync_is_not_forgotten() {
        let c = cfg();
        let mut t = Tracker::default();
        t.synced(1, s(10)); // fingerprint taken before the sync started
        assert_eq!(t.observe(2, s(15), &c), Action::Wait);
        assert_eq!(t.observe(2, s(45), &c), Action::Sync);
    }

    #[test]
    fn failures_back_off_and_cap_then_reset() {
        let c = cfg();
        let mut t = Tracker::default();
        assert_eq!(t.failed(s(0), &c), s(10));
        assert_eq!(t.failed(s(10), &c), s(20));
        assert_eq!(t.failed(s(30), &c), s(40));
        assert_eq!(t.failed(s(70), &c), s(60)); // capped
        assert_eq!(t.failed(s(130), &c), s(60));
        // Nothing happens while waiting.
        assert_eq!(t.observe(9, s(131), &c), Action::Wait);
        t.synced(9, s(200));
        assert_eq!(t.failed(s(200), &c), s(10));
    }

    #[test]
    fn a_blocked_link_waits_for_a_change_to_the_folder() {
        let c = cfg();
        let mut t = Tracker::default();
        assert_eq!(t.blocked(4, s(0), &c), s(60));
        // The same folder is not tried again early...
        assert_eq!(t.observe(4, s(5), &c), Action::Wait);
        assert_eq!(t.observe(4, s(59), &c), Action::Wait);
        // ...but an edit ends the wait, then the usual quiet period applies.
        assert_eq!(t.observe(5, s(10), &c), Action::Wait);
        assert_eq!(t.observe(5, s(39), &c), Action::Wait);
        assert_eq!(t.observe(5, s(40), &c), Action::Sync);
    }

    #[test]
    fn a_blocked_link_tries_again_after_the_longest_backoff() {
        let c = cfg();
        let mut t = Tracker::default();
        t.blocked(4, s(0), &c);
        assert_eq!(t.observe(4, s(59), &c), Action::Wait);
        assert_eq!(t.observe(4, s(60), &c), Action::Sync);
        // A later ordinary failure backs off from where the count left off, not as if blocked.
        assert_eq!(t.failed(s(60), &c), s(20));
        assert_eq!(t.observe(5, s(70), &c), Action::Wait);
    }

    #[test]
    fn fingerprint_changes_with_name_size_or_mtime() {
        let f = |rel: &str, size, mtime_ns| scan::ScanFile {
            rel: rel.into(),
            abs: rel.into(),
            size,
            mtime_ns,
        };
        let base = fingerprint(&[f("a", 1, 1), f("b", 2, 2)]);
        assert_eq!(base, fingerprint(&[f("a", 1, 1), f("b", 2, 2)]));
        assert_ne!(base, fingerprint(&[f("a", 1, 1), f("c", 2, 2)]));
        assert_ne!(base, fingerprint(&[f("a", 1, 1), f("b", 3, 2)]));
        assert_ne!(base, fingerprint(&[f("a", 1, 1), f("b", 2, 3)]));
        assert_ne!(base, fingerprint(&[f("a", 1, 1)]));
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
