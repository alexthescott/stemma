use crate::client::progress::Snapshot;
use crate::client::status::{ago, FolderState, FolderStatus, HostState, Status};
use serde::Deserialize;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dot {
    Green,
    Amber,
    Red,
    Syncing,
    Grey,
}

impl Dot {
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
        | FolderState::LineGone
        | FolderState::FolderMissing => Dot::Amber,
        FolderState::Diverged | FolderState::Error => Dot::Red,
        FolderState::Offline => Dot::Grey,
    }
}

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

fn clock(secs: u64) -> String {
    if secs >= 3600 {
        format!("{}h {:02}m", secs / 3600, secs % 3600 / 60)
    } else {
        format!("{}:{:02}", secs / 60, secs % 60)
    }
}

pub fn transfer_line(t: &Snapshot) -> String {
    let verb = if t.direction == "up" {
        "uploading"
    } else {
        "downloading"
    };
    let mut parts = vec![
        format!("{verb} {} of {} files", t.files_done, t.files_total),
        format!(
            "{} of {}",
            crate::human::bytes(t.bytes_done),
            crate::human::bytes(t.bytes_total)
        ),
    ];
    if t.speed_bps > 0 {
        parts.push(format!("{}/s", crate::human::bytes(t.speed_bps)));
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
        FolderState::LineGone => "its line was deleted on the server".to_owned(),
        FolderState::NeverSynced => "never synced".to_owned(),
        FolderState::FolderMissing => "folder missing".to_owned(),
        FolderState::Offline => "server unreachable".to_owned(),
        FolderState::Error => format!("error: {}", f.detail.as_deref().unwrap_or("unknown")),
    };
    format!("{}: {what}", folder_name(f))
}

const STORAGE_WARN_PERCENT: u64 = 90;

/// Only changes are announced, never the same problem twice in a row; with no `prev`, a problem
/// already there is mentioned once.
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
    // why: docs/sync-model.md, "Live status" (step 8)
    if let Some(prev) = prev {
        for f in now
            .folders
            .iter()
            .filter(|f| f.state == FolderState::Behind)
        {
            let was = prev
                .folders
                .iter()
                .find(|o| o.dir == f.dir && o.server == f.server);
            if !was.is_some_and(|o| o.state == f.state && o.node_head == f.node_head) {
                out.push(format!("{}: the node has a newer version", folder_name(f)));
            }
        }
    }
    let missing = |s: &Status| s.host.state == HostState::DriveMissing;
    if missing(now) && !prev.is_some_and(missing) {
        out.push("The server's drive is missing. Is it plugged in?".to_owned());
    }
    let nearly_full = |s: &Status| {
        s.host
            .storage
            .and_then(|u| u.percent_of_limit())
            .is_some_and(|p| p >= STORAGE_WARN_PERCENT)
    };
    if nearly_full(now) && !prev.is_some_and(nearly_full) {
        let pct = now
            .host
            .storage
            .and_then(|u| u.percent_of_limit())
            .unwrap_or(0);
        out.push(format!(
            "The store is {pct}% of its limit. Free space or raise it with `stemma storage --limit`."
        ));
    }
    out
}

/// A restart (a redeploy, a kickstart) takes a few seconds and is not worth a notification.
pub const DOWN_GRACE: Duration = Duration::from_secs(10);

/// Speaks only once the server has been silent past [`DOWN_GRACE`], and only once.
#[derive(Debug, Default)]
pub struct Liveness {
    down_since: Option<Instant>,
    told: bool,
    pub misses: u32,
}

impl Liveness {
    /// `alive` is `None` when there was nothing to ask (no local address), which changes nothing.
    pub fn step(&mut self, alive: Option<bool>, now: Instant) -> Option<&'static str> {
        match alive {
            None => None,
            Some(true) => {
                self.down_since = None;
                self.misses = 0;
                std::mem::take(&mut self.told).then_some("Stemma's server is answering again.")
            }
            Some(false) => {
                self.misses = self.misses.saturating_add(1);
                let since = *self.down_since.get_or_insert(now);
                if !self.told && now.duration_since(since) >= DOWN_GRACE {
                    self.told = true;
                    return Some("Stemma's server is not answering. Folders keep their changes until it does.");
                }
                None
            }
        }
    }

    pub fn wait(&self, usual: Duration) -> Duration {
        let shift = self.misses.min(5);
        (usual * 2u32.pow(shift))
            .min(Duration::from_secs(30))
            .max(usual)
    }
}

pub fn host_line(s: &Status) -> Option<String> {
    let full = s
        .host
        .storage
        .and_then(|u| u.percent_of_limit())
        .filter(|p| *p >= STORAGE_WARN_PERCENT)
        .map(|p| format!(" (store {p}% full)"))
        .unwrap_or_default();
    match s.host.state {
        HostState::NotConfigured => None,
        HostState::Serving => Some(format!("Server: running{full}")),
        HostState::Stopped => Some(format!("Server: not running{full}")),
        HostState::DriveMissing => Some("Server: drive missing".to_owned()),
        HostState::Unknown => Some("Server: unknown".to_owned()),
    }
}

/// `GET /api/local/activity`, read so a transfer started in the page shows at once.
#[derive(Deserialize, Debug, Clone, Default, PartialEq, Eq)]
pub struct Activity {
    #[serde(default)]
    pub jobs: Vec<ActivityJob>,
    #[serde(default)]
    pub busy: Vec<ActivityBusy>,
}

#[derive(Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct ActivityJob {
    pub folder: String,
    pub progress: ActivityProgress,
}

#[derive(Deserialize, Debug, Clone, Default, PartialEq, Eq)]
pub struct ActivityProgress {
    pub files_total: u64,
    pub files_done: u64,
    pub bytes_total: u64,
    pub bytes_done: u64,
    /// Moved by an earlier run; not counted as speed.
    #[serde(default)]
    pub bytes_resumed: u64,
    #[serde(default)]
    pub current: String,
}

#[derive(Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct ActivityBusy {
    pub folder: String,
}

impl Activity {
    pub fn is_idle(&self) -> bool {
        self.jobs.is_empty() && self.busy.is_empty()
    }

    pub fn moved(&self) -> Vec<(String, u64)> {
        self.jobs
            .iter()
            .map(|j| {
                let p = &j.progress;
                (
                    j.folder.clone(),
                    p.bytes_done.saturating_sub(p.bytes_resumed),
                )
            })
            .collect()
    }
}

/// `before` and `ms` (an earlier [`Activity::moved`] and the time since) give the speed. A job
/// whose folder is not linked yet (a first bring-in) gets a row of its own.
pub fn with_activity(
    mut s: Status,
    a: &Activity,
    before: &[(String, u64)],
    ms: u64,
    now_ms: u64,
) -> Status {
    for b in &a.busy {
        if let Some(f) = s.folders.iter_mut().find(|f| f.dir == b.folder) {
            f.syncing = true;
        }
    }
    for j in &a.jobs {
        let p = &j.progress;
        let moved = p.bytes_done.saturating_sub(p.bytes_resumed);
        let speed = before
            .iter()
            .find(|(d, _)| *d == j.folder)
            .filter(|_| ms > 0)
            .map_or(0, |(_, was)| moved.saturating_sub(*was) * 1000 / ms);
        let eta = (speed > 0).then(|| p.bytes_total.saturating_sub(p.bytes_done) / speed);
        let snap = Snapshot {
            direction: "down".into(),
            files_done: p.files_done,
            files_total: p.files_total,
            bytes_done: p.bytes_done,
            bytes_total: p.bytes_total,
            current: p.current.clone(),
            speed_bps: speed,
            eta_secs: eta,
            updated_at_ms: now_ms,
        };
        if let Some(f) = s.folders.iter_mut().find(|f| f.dir == j.folder) {
            f.syncing = true;
            f.transfer = Some(snap);
        } else {
            s.folders.push(FolderStatus {
                dir: j.folder.clone(),
                project: String::new(),
                server: String::new(),
                line: String::new(),
                state: FolderState::NeverSynced,
                last_synced: None,
                last_synced_at: None,
                age_secs: None,
                changes: None,
                detail: None,
                syncing: true,
                transfer: Some(snap),
                merged_into: None,
                node_head: None,
            });
        }
    }
    s
}

/// `http://localhost:PORT/?t=TOKEN`; `None` for anything that is not a loopback address.
pub fn parse_local_url(url: &str) -> Option<(String, String)> {
    let rest = url.trim().strip_prefix("http://")?;
    let (host, query) = rest.split_once("/?")?;
    // The whole authority must be a loopback name and a port. A prefix test would pass
    // `127.0.0.1:80@evil.example`, whose real host is evil.example.
    let loopback = ["127.0.0.1:", "localhost:", "[::1]:"].iter().any(|p| {
        host.strip_prefix(p)
            .is_some_and(|port| !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()))
    });
    let token = query.split('&').find_map(|p| p.strip_prefix("t="))?;
    (loopback && !token.is_empty()).then(|| (host.to_owned(), token.to_owned()))
}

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

/// When serving, this computer's own server: a folder's server may be another machine, or none.
pub fn web_url(s: &Status) -> String {
    if s.host.state == HostState::Serving {
        if let Some(local) = &s.host.web_url {
            return local.clone();
        }
    }
    s.folders.first().map_or_else(
        || crate::DEFAULT_WEB_URL.to_owned(),
        |f| at_localhost(&f.server),
    )
}

/// Passkeys and the sign-in cookie belong to `localhost`; `127.0.0.1` is a second, signed-out site.
/// Only an exact loopback IP and port is rewritten: `127.0.0.1:80@evil.example` is another host.
fn at_localhost(url: &str) -> String {
    let Some(authority) = url.strip_prefix("http://") else {
        return url.to_owned();
    };
    for loopback in ["127.0.0.1:", "[::1]:"] {
        let Some(rest) = authority.strip_prefix(loopback) else {
            continue;
        };
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        if digits > 0 && (digits == rest.len() || rest[digits..].starts_with('/')) {
            return format!("http://localhost:{rest}");
        }
    }
    url.to_owned()
}

pub fn ui_url(s: &Status, client_mode_url: Option<&str>) -> String {
    if s.host.state == HostState::Serving {
        if let Some(local) = &s.host.web_url {
            return local.clone();
        }
    }
    client_mode_url.map_or_else(|| web_url(s), str::to_owned)
}

/// What the tray opens comes partly from files, and the system's "open" runs anything else.
pub fn is_web_address(url: &str) -> bool {
    url.starts_with("http://") || url.starts_with("https://")
}

fn xml(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Server-sent events: an event without data is not one (as browsers do).
#[derive(Default, Debug)]
pub struct EventLines {
    name: Option<String>,
    has_data: bool,
}

impl EventLines {
    pub fn line(&mut self, line: &str) -> Option<String> {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if line.is_empty() {
            let name = self.name.take();
            let had = std::mem::take(&mut self.has_data);
            return had.then(|| name.unwrap_or_else(|| "message".into()));
        }
        if line.starts_with(':') {
            return None;
        }
        let (field, value) = line.split_once(':').unwrap_or((line, ""));
        let value = value.strip_prefix(' ').unwrap_or(value);
        match field {
            "event" => self.name = Some(value.to_owned()),
            "data" => self.has_data = true,
            _ => {}
        }
        None
    }
}

/// `looked_at` is the config stamp read before the last look (`None`: no look yet, which the first
/// look takes care of).
pub fn config_changed(
    looked_at: Option<Option<std::time::SystemTime>>,
    now: Option<std::time::SystemTime>,
) -> bool {
    looked_at.is_some_and(|seen| seen != now)
}

/// The folders a head check asks about: those the last look saw a head for, and those whose node
/// it could not reach.
pub fn worth_a_head_check(f: &FolderStatus) -> bool {
    f.node_head.is_some() || f.state == FolderState::Offline
}

/// Whether a head check found a line that moved since the last look, or a node that answers again.
/// `heads` pairs a folder with its line's head now (`None`: the line is gone).
pub fn a_head_moved(last_look: &Status, heads: &[(String, Option<String>)]) -> bool {
    heads.iter().any(|(dir, now)| {
        last_look
            .folders
            .iter()
            .find(|f| &f.dir == dir)
            .is_some_and(|f| match &f.node_head {
                _ if f.state == FolderState::Offline => true,
                Some(seen) => now.as_ref() != Some(seen),
                None => false,
            })
    })
}

/// Idle with the event stream open, wait for the next look: the stream says when to read sooner.
pub fn idle_wait(moving: bool, listening: bool, until_look: Duration) -> Duration {
    const ACTIVE: Duration = Duration::from_secs(1);
    const IDLE: Duration = Duration::from_secs(4);
    if moving {
        ACTIVE
    } else if listening {
        until_look.max(ACTIVE)
    } else {
        IDLE
    }
}

/// The line, and whether it can be pressed.
pub fn login_line(state: crate::service::AtLogin) -> (String, bool) {
    use crate::service::AtLogin;
    match state {
        AtLogin::NotSetUp => (
            "Start at login: not set up (stemma service install)".into(),
            false,
        ),
        AtLogin::On => ("Start at login: on".into(), true),
        AtLogin::Off => ("Start at login: off".into(), true),
        AtLogin::Partly => ("Start at login: partly (press to turn on)".into(), true),
    }
}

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

/// For PowerShell's `-EncodedCommand` (Windows toasts).
#[cfg_attr(not(windows), allow(dead_code))]
pub fn base64(bytes: &[u8]) -> String {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_short_silence_is_not_announced_and_a_long_one_is_announced_once() {
        let mut l = Liveness::default();
        let t0 = Instant::now();
        assert_eq!(l.step(Some(false), t0), None);
        assert_eq!(l.step(Some(false), t0 + Duration::from_secs(5)), None);
        let told = l.step(Some(false), t0 + DOWN_GRACE);
        assert!(told.is_some_and(|m| m.contains("not answering")));
        assert_eq!(l.step(Some(false), t0 + DOWN_GRACE * 3), None, "only once");
    }

    #[test]
    fn a_restart_inside_the_grace_says_nothing_at_all() {
        let mut l = Liveness::default();
        let t0 = Instant::now();
        l.step(Some(false), t0);
        assert_eq!(l.step(Some(true), t0 + Duration::from_secs(4)), None);
        // And the clock starts again at the next silence.
        l.step(Some(false), t0 + Duration::from_secs(20));
        assert_eq!(l.step(Some(false), t0 + Duration::from_secs(25)), None);
    }

    #[test]
    fn coming_back_is_announced_only_after_going_away_was() {
        let mut l = Liveness::default();
        let t0 = Instant::now();
        l.step(Some(false), t0);
        l.step(Some(false), t0 + DOWN_GRACE);
        assert!(l
            .step(Some(true), t0 + DOWN_GRACE * 2)
            .is_some_and(|m| m.contains("again")));
        assert_eq!(l.step(Some(true), t0 + DOWN_GRACE * 3), None);
    }

    #[test]
    fn nothing_to_ask_changes_nothing() {
        let mut l = Liveness::default();
        let t0 = Instant::now();
        l.step(Some(false), t0);
        assert_eq!(l.step(None, t0 + DOWN_GRACE * 5), None);
        assert!(l.step(Some(false), t0 + DOWN_GRACE).is_some());
    }

    #[test]
    fn waits_grow_while_silent_and_stop_at_thirty_seconds() {
        let usual = Duration::from_secs(4);
        let mut l = Liveness::default();
        assert_eq!(l.wait(usual), usual);
        let t0 = Instant::now();
        for _ in 0..10 {
            l.step(Some(false), t0);
        }
        assert_eq!(l.wait(usual), Duration::from_secs(30));
        l.step(Some(true), t0);
        assert_eq!(l.wait(usual), usual);
    }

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
            merged_into: None,
            node_head: None,
        }
    }

    fn status(host: HostState, states: &[FolderState]) -> Status {
        Status {
            host: Host {
                state: host,
                data_dir: None,
                message: String::new(),
                web_url: None,
                storage: None,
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
            bytes_done: 1_200_000_000,
            bytes_total: 2_200_000_000,
            current: "x.wav".into(),
            speed_bps: 4_200_000,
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
        s.folders[0].transfer = Some(t);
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
    fn a_line_that_moved_on_the_node_is_noticed_by_the_head_check() {
        let mut look = status(HostState::Serving, &[FolderState::Synced]);
        look.folders[0].node_head = Some("v1".into());
        let heads = |h: Option<&str>| vec![("/m/Album".to_owned(), h.map(str::to_owned))];
        assert!(!a_head_moved(&look, &heads(Some("v1"))));
        assert!(a_head_moved(&look, &heads(Some("v2"))));
        assert!(a_head_moved(&look, &heads(None)), "the line was deleted");
        // A folder the look never saw a head for, or one not in the look, is left to the look.
        look.folders[0].node_head = None;
        assert!(!a_head_moved(&look, &heads(Some("v2"))));
        assert!(!a_head_moved(
            &look,
            &[("/elsewhere".into(), Some("v9".into()))]
        ));
        // The tray started before its node: the look said offline, and now the node answers.
        let offline = status(HostState::Serving, &[FolderState::Offline]);
        assert!(worth_a_head_check(&offline.folders[0]));
        assert!(a_head_moved(&offline, &heads(Some("v1"))));
        assert!(
            !worth_a_head_check(&look.folders[0]),
            "no head, not offline"
        );
    }

    #[test]
    fn a_sync_from_the_page_makes_the_tray_look_again() {
        // Bringing the node's version in changes no head on the node, only links.toml here.
        let cfg = tempfile::tempdir().unwrap();
        let before = crate::client::config_stamp(cfg.path());
        assert!(!config_changed(None, before), "before the first look");
        assert!(!config_changed(Some(before), before));
        std::fs::write(cfg.path().join("links.toml"), "").unwrap();
        let after = crate::client::config_stamp(cfg.path());
        assert!(config_changed(Some(before), after));
        assert!(!config_changed(Some(after), after));
    }

    #[test]
    fn falling_behind_is_announced_once_per_new_version() {
        let at = |state, head: &str| {
            let mut s = status(HostState::Serving, &[state]);
            s.folders[0].node_head = Some(head.into());
            s
        };
        let n = |p: &Status, s: &Status| notifications(Some(p), s);
        let synced = at(FolderState::Synced, "v1");
        let behind = at(FolderState::Behind, "v2");
        assert_eq!(
            n(&synced, &behind),
            vec!["Album: the node has a newer version".to_owned()]
        );
        assert_empty!(n(&behind, &behind));
        assert_eq!(n(&behind, &at(FolderState::Behind, "v3")).len(), 1);
        // Already behind when the tray starts: not news.
        assert_empty!(notifications(None, &behind));
    }

    #[test]
    fn notifies_only_on_new_conflicts_and_errors() {
        use FolderState::*;
        let st = |h, s: &[FolderState]| status(h, s);
        let n = |p: Option<&Status>, s: &Status| notifications(p, s);
        let ok = st(HostState::Stopped, &[Synced]);
        assert_empty!(n(
            None,
            &st(HostState::Stopped, &[Pending, Behind, Offline])
        ));
        let bad = st(HostState::Stopped, &[Diverged]);
        assert_eq!(n(Some(&ok), &bad).len(), 1);
        assert_empty!(n(Some(&bad), &bad));
        // Moving from one loud state to another is news; recovering is not.
        assert_eq!(n(Some(&bad), &st(HostState::Stopped, &[Error])).len(), 1);
        assert_empty!(n(Some(&bad), &ok));
        assert_eq!(n(None, &bad).len(), 1);
        let gone = st(HostState::DriveMissing, &[Synced]);
        assert_eq!(n(Some(&ok), &gone).len(), 1);
        assert_empty!(n(Some(&gone), &gone));
        let usage = |used| crate::client::status::StoreUsage {
            used_bytes: used,
            limit_bytes: Some(100),
            drive_free_bytes: None,
            shares_space: false,
        };
        let with = |used| {
            let mut s = st(HostState::Serving, &[Synced]);
            s.host.storage = Some(usage(used));
            s
        };
        assert_empty!(n(None, &with(89)));
        assert_eq!(n(Some(&with(89)), &with(90)).len(), 1);
        assert_empty!(n(Some(&with(90)), &with(95)));
        assert_eq!(
            host_line(&with(95)).unwrap(),
            "Server: running (store 95% full)"
        );
        assert_eq!(host_line(&with(10)).unwrap(), "Server: running");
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
            crate::DEFAULT_WEB_URL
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
        s.host.state = HostState::Stopped;
        assert_eq!(web_url(&s), "http://nas:8090");
    }

    #[test]
    fn a_folders_server_on_this_computer_opens_at_localhost() {
        // Just after a restart the tray's last look says "not serving", and the folders here were
        // linked at 127.0.0.1: opening that gave a page where no passkey can confirm anything.
        let mut s = status(HostState::Stopped, &[FolderState::Synced]);
        for (linked, opened) in [
            ("http://127.0.0.1:9000", "http://localhost:9000"),
            ("http://127.0.0.1:9000/", "http://localhost:9000/"),
            ("http://[::1]:9000", "http://localhost:9000"),
            ("http://localhost:9000", "http://localhost:9000"),
            ("http://nas:8090", "http://nas:8090"),
            (
                "http://127.0.0.1:80@evil.example",
                "http://127.0.0.1:80@evil.example",
            ),
            ("http://127.0.0.1:/x", "http://127.0.0.1:/x"),
        ] {
            s.folders[0].server = linked.into();
            assert_eq!(web_url(&s), opened, "{linked}");
        }
    }

    #[test]
    fn event_lines_name_each_event_and_skip_keep_alives() {
        let mut p = EventLines::default();
        let mut heard = Vec::new();
        for l in [
            "event: hello",
            "data: {\"from\":null}",
            "",
            ": keep-alive",
            "",
            "event: job\r",
            "data: {}\r",
            "data: more",
            "\r",
            "id: 7",
            "event: nodata",
            "",
            "data:x",
            "",
        ] {
            heard.extend(p.line(l));
        }
        assert_eq!(heard, ["hello", "job", "message"]);
    }

    #[test]
    fn the_tray_waits_on_the_stream_when_it_can_and_polls_when_it_cannot() {
        let look = Duration::from_secs(600);
        assert_eq!(idle_wait(true, true, look), Duration::from_secs(1));
        assert_eq!(idle_wait(false, true, look), look);
        assert_eq!(
            idle_wait(false, true, Duration::ZERO),
            Duration::from_secs(1),
            "a look that is due does not spin"
        );
        assert_eq!(idle_wait(false, false, look), Duration::from_secs(4));
    }

    #[test]
    fn the_login_line_says_the_state_and_is_pressable_only_when_installed() {
        use crate::service::AtLogin;
        assert_eq!(login_line(AtLogin::On), ("Start at login: on".into(), true));
        assert_eq!(
            login_line(AtLogin::Off),
            ("Start at login: off".into(), true)
        );
        assert!(login_line(AtLogin::Partly).1);
        let (text, pressable) = login_line(AtLogin::NotSetUp);
        assert!(text.contains("stemma service install") && !pressable);
    }

    #[test]
    fn plist_is_escaped_and_runs_the_tray() {
        let p = launchd_plist("/Users/a&b/stemma", "/l.log");
        assert!(p.contains("a&amp;b") && p.contains("<string>tray</string>"));
        assert!(p.contains("app.stemma.tray"));
    }

    #[test]
    fn activity_marks_folders_syncing_and_shows_speed() {
        let s = status(HostState::NotConfigured, &[FolderState::Synced]);
        let a = Activity {
            jobs: vec![ActivityJob {
                folder: "/m/Album".into(),
                progress: ActivityProgress {
                    files_total: 10,
                    files_done: 4,
                    bytes_total: 10_000_000,
                    bytes_done: 5_000_000,
                    bytes_resumed: 1_000_000,
                    current: "a.wav".into(),
                },
            }],
            busy: vec![],
        };
        let s = with_activity(s, &a, &[("/m/Album".into(), 2_000_000)], 1000, 1);
        assert_eq!(overall(&s), Dot::Syncing);
        let t = s.folders[0].transfer.as_ref().unwrap();
        assert_eq!(t.speed_bps, 2_000_000);
        assert_eq!(t.eta_secs, Some(2));
        assert!(folder_line(&s.folders[0]).contains("downloading 4 of 10 files"));
    }

    #[test]
    fn a_first_bring_in_gets_its_own_row_and_idle_is_idle() {
        let s = status(HostState::NotConfigured, &[]);
        let a = Activity {
            jobs: vec![ActivityJob {
                folder: "/m/New".into(),
                progress: ActivityProgress::default(),
            }],
            busy: vec![],
        };
        assert!(!a.is_idle());
        let s = with_activity(s, &a, &[], 0, 1);
        assert_eq!(s.folders.len(), 1);
        assert_eq!(overall(&s), Dot::Syncing);
        assert!(Activity::default().is_idle());
        let busy: Activity =
            serde_json::from_str(r#"{"jobs":[],"busy":[{"folder":"/x","project":"p"}]}"#).unwrap();
        assert!(!busy.is_idle());
    }

    #[test]
    fn local_url_is_loopback_only() {
        assert_eq!(
            parse_local_url("http://127.0.0.1:9100/?t=abc\n"),
            Some(("127.0.0.1:9100".into(), "abc".into()))
        );
        assert_eq!(parse_local_url("http://evil.example:80/?t=abc"), None);
        // Merely starting like a loopback address is not one: the token must never go there.
        assert_eq!(
            parse_local_url("http://127.0.0.1:80@evil.example/?t=abc"),
            None
        );
        assert_eq!(
            parse_local_url("http://localhost:1.evil.example/?t=abc"),
            None
        );
        assert_eq!(parse_local_url("http://127.0.0.1:/?t=abc"), None);
        assert_eq!(
            parse_local_url("http://[::1]:9100/?t=abc"),
            Some(("[::1]:9100".into(), "abc".into()))
        );
        assert_eq!(parse_local_url("http://127.0.0.1:9100/"), None);
        assert_eq!(parse_local_url("file:///etc/passwd"), None);
    }
}
