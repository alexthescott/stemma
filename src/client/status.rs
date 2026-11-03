//! `stemma status`: one read-only view of this computer, for people, scripts and the tray.
//!
//! The model is built from plain inputs (a host probe and the saved links) so it can be tested
//! without a clock, a server or a real store. Nothing here changes anything on disk.

use super::links::Links;
use serde::Serialize;
use std::path::Path;

#[derive(Serialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum HostState {
    /// No data directory is configured on this computer.
    NotConfigured,
    /// The configured data directory is not an initialized store (drive unplugged, wrong path).
    DriveMissing,
    /// A store is present and nothing is serving it.
    Stopped,
    /// A `stemma serve` process holds the store's lock.
    Serving,
    /// The store exists but could not be checked.
    Unknown,
}

#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct Host {
    pub state: HostState,
    pub data_dir: Option<String>,
    pub message: String,
}

#[derive(Serialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum FolderState {
    /// The linked folder no longer exists at its path.
    FolderMissing,
    /// Linked, but never synced.
    NeverSynced,
    /// Last synced at the time recorded (remote and local checks come in the next step).
    Synced,
}

#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct FolderStatus {
    pub dir: String,
    pub project: String,
    pub server: String,
    pub line: String,
    pub state: FolderState,
    /// Short version id of the last synced version.
    pub last_synced: Option<String>,
    /// Unix seconds of the last sync, when recorded.
    pub last_synced_at: Option<u64>,
    /// Seconds since the last sync, relative to the `now` the status was built with.
    pub age_secs: Option<u64>,
}

#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct Status {
    pub host: Host,
    pub folders: Vec<FolderStatus>,
}

/// Builds the status. `folder_exists` is injected so tests need no real folders.
pub fn build(host: Host, links: &Links, now: u64, folder_exists: impl Fn(&Path) -> bool) -> Status {
    let folders = links
        .links
        .iter()
        .map(|l| {
            let state = if !folder_exists(Path::new(&l.dir)) {
                FolderState::FolderMissing
            } else if l.last_synced.is_none() {
                FolderState::NeverSynced
            } else {
                FolderState::Synced
            };
            FolderStatus {
                dir: l.dir.clone(),
                project: l.project.clone(),
                server: l.server.clone(),
                line: l.line.clone(),
                state,
                last_synced: l
                    .last_synced
                    .as_deref()
                    .map(|h| h[..h.len().min(12)].to_owned()),
                last_synced_at: l.last_synced_at,
                age_secs: l.last_synced_at.map(|t| now.saturating_sub(t)),
            }
        })
        .collect();
    Status { host, folders }
}

/// Probes the data directory without changing it. `serving` is true when another process
/// holds the store's lock.
pub fn probe_host(data_dir: Option<&Path>, serving: impl Fn(&Path) -> Option<bool>) -> Host {
    let Some(dir) = data_dir else {
        return Host {
            state: HostState::NotConfigured,
            data_dir: None,
            message: "no data directory configured on this computer".into(),
        };
    };
    let shown = Some(dir.display().to_string());
    match serving(dir) {
        None => Host {
            state: HostState::DriveMissing,
            data_dir: shown,
            message: "not found or not an initialized store (is the drive plugged in?)".into(),
        },
        Some(true) => Host {
            state: HostState::Serving,
            data_dir: shown,
            message: "serving".into(),
        },
        Some(false) => Host {
            state: HostState::Stopped,
            data_dir: shown,
            message: "store present, server not running".into(),
        },
    }
}

/// "3 h ago", "12 min ago", "just now".
pub fn ago(secs: u64) -> String {
    match secs {
        0..=59 => "just now".into(),
        60..=3599 => format!("{} min ago", secs / 60),
        3600..=86_399 => format!("{} h ago", secs / 3600),
        _ => format!("{} d ago", secs / 86_400),
    }
}

/// The human-readable form printed by `stemma status`.
pub fn render_text(s: &Status) -> String {
    let mut out = String::new();
    let host_line = match &s.host.data_dir {
        Some(d) => format!("Server: {} ({d})", s.host.message),
        None => format!("Server: {}", s.host.message),
    };
    out.push_str(&host_line);
    out.push('\n');
    if s.folders.is_empty() {
        out.push_str("Folders: none linked. Use: stemma link <project> --dir <folder>\n");
        return out;
    }
    out.push_str("Folders:\n");
    for f in &s.folders {
        let state = match f.state {
            FolderState::FolderMissing => "folder missing".to_owned(),
            FolderState::NeverSynced => "never synced".to_owned(),
            FolderState::Synced => match (f.age_secs, &f.last_synced) {
                (Some(age), Some(v)) => format!("synced {} (version {v})", ago(age)),
                _ => "synced".to_owned(),
            },
        };
        out.push_str(&format!(
            "  {}\n    -> {:?} on {} (line {:?}): {state}\n",
            f.dir, f.project, f.server, f.line
        ));
    }
    out
}

/// `stemma status [--json]`. `data_dir` is the store on this computer, if one is configured.
/// Read-only: no network, nothing created or changed.
pub fn run(
    data_dir: Option<&Path>,
    json: bool,
    config: &Path,
) -> Result<(), Box<dyn std::error::Error>> {
    let host = probe_host(data_dir, crate::repo::DataDir::probe_serving);
    let links = super::links::load(config)?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let status = build(host, &links, now, |p| p.is_dir());
    if json {
        println!("{}", serde_json::to_string_pretty(&status)?);
    } else {
        print!("{}", render_text(&status));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::links::Link;
    use super::*;

    fn link(dir: &str, synced: Option<(&str, u64)>) -> Link {
        Link {
            dir: dir.into(),
            server: "http://stemma.local:8090".into(),
            project: "album".into(),
            line: "alex@laptop".into(),
            last_synced: synced.map(|(h, _)| h.to_owned()),
            last_synced_at: synced.map(|(_, t)| t),
        }
    }

    fn host(state: HostState) -> Host {
        Host {
            state,
            data_dir: Some("/x".into()),
            message: "m".into(),
        }
    }

    #[test]
    fn folder_states() {
        let links = Links {
            links: vec![
                link("/gone", Some(("ab".repeat(32).as_str(), 100))),
                link("/new", None),
                link("/ok", Some(("cd".repeat(32).as_str(), 1000))),
            ],
        };
        let s = build(host(HostState::Stopped), &links, 1600, |p| {
            p != Path::new("/gone")
        });
        let states: Vec<_> = s.folders.iter().map(|f| f.state).collect();
        assert_eq!(
            states,
            [
                FolderState::FolderMissing,
                FolderState::NeverSynced,
                FolderState::Synced
            ]
        );
        assert_eq!(s.folders[2].age_secs, Some(600));
        assert_eq!(s.folders[2].last_synced.as_deref(), Some("cdcdcdcdcdcd"));
        assert_eq!(s.folders[1].age_secs, None);
    }

    #[test]
    fn synced_without_timestamp_has_no_age() {
        // Links saved before last_synced_at existed.
        let mut l = link("/old", Some(("ef".repeat(32).as_str(), 0)));
        l.last_synced_at = None;
        let s = build(
            host(HostState::Stopped),
            &Links { links: vec![l] },
            5000,
            |_| true,
        );
        assert_eq!(s.folders[0].state, FolderState::Synced);
        assert_eq!(s.folders[0].age_secs, None);
        let text = render_text(&s);
        assert!(text.contains(": synced"));
        assert!(!text.contains("ago"));
    }

    #[test]
    fn host_probe_maps_each_case() {
        assert_eq!(probe_host(None, |_| None).state, HostState::NotConfigured);
        let p = Path::new("/d");
        assert_eq!(probe_host(Some(p), |_| None).state, HostState::DriveMissing);
        assert_eq!(
            probe_host(Some(p), |_| Some(false)).state,
            HostState::Stopped
        );
        assert_eq!(
            probe_host(Some(p), |_| Some(true)).state,
            HostState::Serving
        );
    }

    #[test]
    fn ages_read_naturally() {
        assert_eq!(ago(5), "just now");
        assert_eq!(ago(120), "2 min ago");
        assert_eq!(ago(7200), "2 h ago");
        assert_eq!(ago(3 * 86_400), "3 d ago");
    }

    #[test]
    fn text_output_names_each_state() {
        let links = Links {
            links: vec![link("/gone", Some(("ab".repeat(32).as_str(), 0)))],
        };
        let s = build(host(HostState::Serving), &links, 7200, |_| false);
        let text = render_text(&s);
        assert!(text.starts_with("Server: m (/x)"));
        assert!(text.contains("folder missing"));
        let empty = build(host(HostState::Stopped), &Links::default(), 0, |_| true);
        assert!(render_text(&empty).contains("none linked"));
    }

    #[test]
    fn json_is_stable_snake_case() {
        let s = build(host(HostState::DriveMissing), &Links::default(), 0, |_| {
            true
        });
        let j = serde_json::to_value(&s).unwrap();
        assert_eq!(j["host"]["state"], "drive_missing");
        assert_eq!(j["folders"], serde_json::json!([]));
    }
}
