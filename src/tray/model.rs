//! What the tray shows, as plain data: the colour of the dot and the lines of the menu.
//!
//! Built only from a [`Status`], so it is testable on every platform and the tray itself holds
//! no sync logic.

use crate::client::progress::Snapshot;
use crate::client::status::{ago, FolderState, FolderStatus, HostState, Status};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dot {
    /// Everything is synced.
    Green,
    /// Something needs a sync or a look.
    Amber,
    /// Something needs attention: a conflict, an error, or a missing drive.
    Red,
    /// A sync is moving files right now (in this window, the page, or the background).
    Syncing,
    /// Can't tell (offline, or nothing set up).
    Grey,
}

impl Dot {
    pub fn rgb(self) -> (u8, u8, u8) {
        match self {
            Dot::Green => (52, 199, 89),
            Dot::Amber => (255, 159, 10),
            Dot::Red => (255, 69, 58),
            Dot::Syncing => (10, 132, 255),
            Dot::Grey => (142, 142, 147),
        }
    }

    pub fn word(self) -> &'static str {
        match self {
            Dot::Green => "all synced",
            Dot::Amber => "needs a sync",
            Dot::Red => "needs attention",
            Dot::Syncing => "syncing",
            Dot::Grey => "unknown",
        }
    }
}

fn folder_dot(s: FolderState) -> Dot {
    match s {
        FolderState::Synced => Dot::Green,
        FolderState::Pending
        | FolderState::Behind
        | FolderState::NeverSynced
        | FolderState::FolderMissing => Dot::Amber,
        FolderState::Diverged | FolderState::Error => Dot::Red,
        FolderState::Offline => Dot::Grey,
    }
}

/// The worst state wins: red, then amber, then grey, then green. Nothing at all is grey.
pub fn overall(s: &Status) -> Dot {
    let mut dots: Vec<Dot> = s.folders.iter().map(|f| folder_dot(f.state)).collect();
    if s.folders.iter().any(|f| f.syncing) {
        dots.push(Dot::Syncing);
    }
    if s.host.state == HostState::DriveMissing {
        dots.push(Dot::Red);
    }
    if dots.is_empty() && s.host.state == HostState::NotConfigured {
        return Dot::Grey;
    }
    for d in [Dot::Red, Dot::Syncing, Dot::Amber, Dot::Grey] {
        if dots.contains(&d) {
            return d;
        }
    }
    if dots.is_empty() {
        Dot::Grey
    } else {
        Dot::Green
    }
}

fn folder_name(f: &FolderStatus) -> String {
    std::path::Path::new(&f.dir)
        .file_name()
        .map_or_else(|| f.dir.clone(), |n| n.to_string_lossy().into_owned())
}

/// One line for a folder, e.g. `Album: 2 unsynced changes`.
/// A size in the units people read off a download manager, e.g. `2.2 GB`.
fn size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut v = bytes as f64 / 1024.0;
    let mut i = 0;
    while v >= 1024.0 && i < UNITS.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    format!("{v:.1} {}", UNITS[i])
}

/// Time left as `3:05`, or `1h 02m` past an hour.
fn clock(secs: u64) -> String {
    if secs >= 3600 {
        format!("{}h {:02}m", secs / 3600, secs % 3600 / 60)
    } else {
        format!("{}:{:02}", secs / 60, secs % 60)
    }
}

/// One transfer, in words: `downloading 121 of 278 files · 1.2 GB of 2.2 GB · 4.2 MB/s · 3:05 left`.
pub fn transfer_line(t: &Snapshot) -> String {
    let verb = if t.direction == "up" {
        "uploading"
    } else {
        "downloading"
    };
    let mut parts = vec![
        format!("{verb} {} of {} files", t.files_done, t.files_total),
        format!("{} of {}", size(t.bytes_done), size(t.bytes_total)),
    ];
    if t.speed_bps > 0 {
        parts.push(format!("{}/s", size(t.speed_bps)));
    }
    if let Some(e) = t.eta_secs {
        parts.push(format!("{} left", clock(e)));
    }
    parts.join(" · ")
}

pub fn folder_line(f: &FolderStatus) -> String {
    let n = f.changes.unwrap_or(0);
    if let Some(t) = &f.transfer {
        return format!("{}: {}", folder_name(f), transfer_line(t));
    }
    if f.syncing && !matches!(f.state, FolderState::Error | FolderState::Diverged) {
        return format!("{}: syncing…", folder_name(f));
    }
    let what = match f.state {
        FolderState::Synced => match f.age_secs {
            Some(a) => format!("synced {}", ago(a)),
            None => "synced".to_owned(),
        },
        FolderState::Pending => format!("{n} unsynced change{}", if n == 1 { "" } else { "s" }),
        FolderState::Behind => "newer version on the server".to_owned(),
        FolderState::Diverged => "changed here and on the server".to_owned(),
        FolderState::NeverSynced => "never synced".to_owned(),
        FolderState::FolderMissing => "folder missing".to_owned(),
        FolderState::Offline => "server unreachable".to_owned(),
        FolderState::Error => format!("error: {}", f.detail.as_deref().unwrap_or("unknown")),
    };
    format!("{}: {what}", folder_name(f))
}

/// Messages worth a notification: a folder that has just become diverged or errored, or a
/// drive that has just gone missing. Only changes are reported (never the same problem twice in
/// a row), and nothing else is ever announced. `prev` is the last status seen, if any; the very
/// first status after starting counts as a change, so a problem that already exists is
/// mentioned once.
pub fn notifications(prev: Option<&Status>, now: &Status) -> Vec<String> {
    let loud = |s: FolderState| matches!(s, FolderState::Diverged | FolderState::Error);
    let mut out = Vec::new();
    for f in now.folders.iter().filter(|f| loud(f.state)) {
        let was = prev.and_then(|p| {
            p.folders
                .iter()
                .find(|o| o.dir == f.dir && o.server == f.server)
        });
        if !was.is_some_and(|o| o.state == f.state) {
            out.push(folder_line(f));
        }
    }
    let missing = |s: &Status| s.host.state == HostState::DriveMissing;
    if missing(now) && !prev.is_some_and(missing) {
        out.push("The server's drive is missing. Is it plugged in?".to_owned());
    }
    out
}

/// The disabled header line about the server on this computer, if there is one.
pub fn host_line(s: &Status) -> Option<String> {
    match s.host.state {
        HostState::NotConfigured => None,
        HostState::Serving => Some("Server: running".to_owned()),
        HostState::Stopped => Some("Server: not running".to_owned()),
        HostState::DriveMissing => Some("Server: drive missing".to_owned()),
        HostState::Unknown => Some("Server: unknown".to_owned()),
    }
}

/// Hover text: the overall word plus a count of what is not synced.
pub fn tooltip(s: &Status) -> String {
    if let Some(t) = s.folders.iter().find_map(|f| f.transfer.as_ref()) {
        return format!("Stemma: {}", transfer_line(t));
    }
    let bad = s
        .folders
        .iter()
        .filter(|f| f.state != FolderState::Synced)
        .count();
    let d = overall(s);
    if bad == 0 {
        format!("Stemma: {}", d.word())
    } else {
        format!(
            "Stemma: {} ({bad} folder{})",
            d.word(),
            if bad == 1 { "" } else { "s" }
        )
    }
}

/// The web UI to open. When this computer is serving the store, its own server (a folder's
/// server may be another machine, or nothing). Otherwise the first linked folder's server, else
/// this computer's default.
pub fn web_url(s: &Status) -> String {
    if s.host.state == HostState::Serving {
        if let Some(local) = &s.host.web_url {
            return local.clone();
        }
    }
    s.folders
        .first()
        .map_or_else(|| "http://127.0.0.1:8080".to_owned(), |f| f.server.clone())
}

/// The web UI this computer's person should see. The client's own screens (`stemma serve` in
/// client mode, address and access token in `client_mode_url`) come first. This computer's node is
/// used only when it serves a store here. Falls back to `web_url` when neither is running.
pub fn ui_url(s: &Status, client_mode_url: Option<&str>) -> String {
    if s.host.state == HostState::Serving {
        if let Some(local) = &s.host.web_url {
            return local.clone();
        }
    }
    client_mode_url.map_or_else(|| web_url(s), str::to_owned)
}

/// True for an `http` or `https` address. What the tray opens comes partly from files and from the
/// status of folders, and the system's "open" command will run or show anything else it is given.
pub fn is_web_address(url: &str) -> bool {
    url.starts_with("http://") || url.starts_with("https://")
}

fn xml(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// A launchd agent that opens the tray at login and restarts it if it quits unexpectedly.
pub fn launchd_plist(exe: &str, log: &str) -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
<plist version=\"1.0\">\n\
<dict>\n\
  <key>Label</key>\n  <string>app.stemma.tray</string>\n\
  <key>ProgramArguments</key>\n  <array>\n    <string>{}</string>\n    <string>tray</string>\n  </array>\n\
  <key>RunAtLoad</key>\n  <true/>\n\
  <key>KeepAlive</key>\n  <dict>\n    <key>SuccessfulExit</key>\n    <false/>\n  </dict>\n\
  <key>ProcessType</key>\n  <string>Interactive</string>\n\
  <key>StandardOutPath</key>\n  <string>{log}</string>\n\
  <key>StandardErrorPath</key>\n  <string>{log}</string>\n\
</dict>\n\
</plist>\n",
        xml(exe),
        log = xml(log)
    )
}

/// Standard base64 with padding, for PowerShell's `-EncodedCommand` (Windows toasts).
#[cfg_attr(not(windows), allow(dead_code))]
pub fn base64(bytes: &[u8]) -> String {
    const ABC: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            chunk.get(1).copied().unwrap_or(0),
            chunk.get(2).copied().unwrap_or(0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(ABC[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_matches_the_standard_vectors() {
        for (input, want) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("fooba", "Zm9vYmE="),
            ("foobar", "Zm9vYmFy"),
        ] {
            assert_eq!(base64(input.as_bytes()), want);
        }
        assert_eq!(base64(&[0xFF, 0xFE, 0xFD]), "//79");
    }
    use crate::client::status::Host;

    fn folder(dir: &str, state: FolderState) -> FolderStatus {
        FolderStatus {
            dir: dir.into(),
            project: "album".into(),
            server: "http://nas:8090".into(),
            line: "main".into(),
            state,
            last_synced: None,
            last_synced_at: None,
            age_secs: Some(120),
            changes: Some(2),
            detail: Some("not signed in".into()),
            syncing: false,
            transfer: None,
        }
    }

    fn status(host: HostState, states: &[FolderState]) -> Status {
        Status {
            host: Host {
                state: host,
                data_dir: None,
                message: String::new(),
                web_url: None,
            },
            folders: states.iter().map(|s| folder("/m/Album", *s)).collect(),
        }
    }

    #[test]
    fn a_live_transfer_shows_direction_files_size_speed_and_time() {
        let t = Snapshot {
            direction: "down".into(),
            files_done: 121,
            files_total: 278,
            bytes_done: 1_288_490_189,
            bytes_total: 2_362_232_012,
            current: "x.wav".into(),
            speed_bps: 4_404_019,
            eta_secs: Some(185),
            updated_at_ms: 0,
        };
        assert_eq!(
            transfer_line(&t),
            "downloading 121 of 278 files · 1.2 GB of 2.2 GB · 4.2 MB/s · 3:05 left"
        );
        let up = Snapshot {
            direction: "up".into(),
            speed_bps: 0,
            eta_secs: None,
            ..t.clone()
        };
        assert_eq!(
            transfer_line(&up),
            "uploading 121 of 278 files · 1.2 GB of 2.2 GB"
        );
        let mut s = status(HostState::NotConfigured, &[FolderState::Pending]);
        s.folders[0].syncing = true;
        s.folders[0].transfer = Some(t.clone());
        assert!(folder_line(&s.folders[0]).starts_with("Album: downloading 121 of 278 files"));
        assert!(tooltip(&s).starts_with("Stemma: downloading"));
        assert_eq!(clock(3725), "1h 02m");
    }

    #[test]
    fn a_running_sync_shows_syncing_unless_something_is_wrong() {
        use FolderState::*;
        let busy = |state| {
            let mut s = status(HostState::NotConfigured, &[state]);
            s.folders[0].syncing = true;
            s
        };
        assert_eq!(overall(&busy(Synced)), Dot::Syncing);
        assert_eq!(overall(&busy(Pending)), Dot::Syncing);
        assert_eq!(overall(&busy(Diverged)), Dot::Red);
        assert_eq!(folder_line(&busy(Pending).folders[0]), "Album: syncing…");
        assert_eq!(Dot::Syncing.word(), "syncing");
    }

    #[test]
    fn worst_state_wins() {
        use FolderState::*;
        let d = |h, s: &[FolderState]| overall(&status(h, s));
        assert_eq!(d(HostState::NotConfigured, &[Synced, Synced]), Dot::Green);
        assert_eq!(d(HostState::NotConfigured, &[Synced, Pending]), Dot::Amber);
        assert_eq!(d(HostState::NotConfigured, &[Pending, Diverged]), Dot::Red);
        assert_eq!(d(HostState::NotConfigured, &[Synced, Error]), Dot::Red);
        assert_eq!(d(HostState::NotConfigured, &[Synced, Offline]), Dot::Grey);
        assert_eq!(d(HostState::NotConfigured, &[Offline, Behind]), Dot::Amber);
        assert_eq!(d(HostState::NotConfigured, &[]), Dot::Grey);
        // A host with nothing linked is fine; a missing drive is not.
        assert_eq!(d(HostState::Serving, &[]), Dot::Grey);
        assert_eq!(d(HostState::Serving, &[Synced]), Dot::Green);
        assert_eq!(d(HostState::DriveMissing, &[Synced]), Dot::Red);
        assert_eq!(d(HostState::DriveMissing, &[]), Dot::Red);
    }

    #[test]
    fn lines_read_naturally() {
        let l = |s| folder_line(&folder("/m/Album", s));
        assert_eq!(l(FolderState::Synced), "Album: synced 2 min ago");
        assert_eq!(l(FolderState::Pending), "Album: 2 unsynced changes");
        assert_eq!(l(FolderState::Error), "Album: error: not signed in");
        let mut one = folder("/m/Album", FolderState::Pending);
        one.changes = Some(1);
        assert_eq!(folder_line(&one), "Album: 1 unsynced change");
    }

    #[test]
    fn notifies_only_on_new_conflicts_and_errors() {
        use FolderState::*;
        let st = |h, s: &[FolderState]| status(h, s);
        let n = |p: Option<&Status>, s: &Status| notifications(p, s);
        let ok = st(HostState::Stopped, &[Synced]);
        // Ordinary states are quiet.
        assert!(n(None, &st(HostState::Stopped, &[Pending, Behind, Offline])).is_empty());
        // A new conflict is announced once, not on every poll.
        let bad = st(HostState::Stopped, &[Diverged]);
        assert_eq!(n(Some(&ok), &bad).len(), 1);
        assert!(n(Some(&bad), &bad).is_empty());
        // Changing from one loud state to another is news; recovering is not.
        assert_eq!(n(Some(&bad), &st(HostState::Stopped, &[Error])).len(), 1);
        assert!(n(Some(&bad), &ok).is_empty());
        // A problem already there at startup is mentioned once.
        assert_eq!(n(None, &bad).len(), 1);
        // The drive.
        let gone = st(HostState::DriveMissing, &[Synced]);
        assert_eq!(n(Some(&ok), &gone).len(), 1);
        assert!(n(Some(&gone), &gone).is_empty());
    }

    #[test]
    fn tooltip_and_url() {
        let s = status(
            HostState::Stopped,
            &[FolderState::Synced, FolderState::Behind],
        );
        assert_eq!(tooltip(&s), "Stemma: needs a sync (1 folder)");
        assert_eq!(web_url(&s), "http://nas:8090");
        assert_eq!(
            web_url(&status(HostState::Serving, &[])),
            "http://127.0.0.1:8080"
        );
        assert_eq!(host_line(&s).as_deref(), Some("Server: not running"));
    }

    #[test]
    fn only_web_addresses_are_opened() {
        assert!(is_web_address("http://127.0.0.1:9000/?t=x"));
        assert!(is_web_address("https://node.example"));
        for bad in [
            "/Applications/Calc.app",
            "file:///etc/passwd",
            "-a Calc",
            "",
        ] {
            assert!(!is_web_address(bad), "{bad}");
        }
    }

    #[test]
    fn ui_url_is_the_client_unless_this_computer_serves_a_node() {
        let mut s = status(HostState::Serving, &[]);
        s.host.web_url = Some("http://127.0.0.1:9100".into());
        assert_eq!(
            ui_url(&s, Some("http://127.0.0.1:1/?t=x")),
            "http://127.0.0.1:9100"
        );
        let s = status(HostState::NotConfigured, &[]);
        assert_eq!(
            ui_url(&s, Some("http://127.0.0.1:1/?t=x")),
            "http://127.0.0.1:1/?t=x"
        );
        assert_eq!(ui_url(&s, None), web_url(&s));
    }

    #[test]
    fn web_url_prefers_this_computers_server_when_serving() {
        let mut s = status(HostState::Serving, &[FolderState::Behind]);
        s.host.web_url = Some("http://127.0.0.1:9100".into());
        assert_eq!(web_url(&s), "http://127.0.0.1:9100");
        // Not serving: the folder's own server is still what opens.
        s.host.state = HostState::Stopped;
        assert_eq!(web_url(&s), "http://nas:8090");
    }

    #[test]
    fn plist_is_escaped_and_runs_the_tray() {
        let p = launchd_plist("/Users/a&b/stemma", "/l.log");
        assert!(p.contains("a&amp;b") && p.contains("<string>tray</string>"));
        assert!(p.contains("app.stemma.tray"));
    }
}
