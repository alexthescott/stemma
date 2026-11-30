//! The tray shell around [`super::model`]: icon, menu, event loop and a polling thread. The same
//! code runs as the macOS menu-bar icon and the Windows notification-area icon; only opening a
//! URL, notifications and "Restart" differ (see the `os` module at the bottom).

use super::model::{self, Dot};
use crate::client::status::Status;
use crate::service::AtLogin;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tao::event::{Event, StartCause};
use tao::event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy};
use tray_icon::menu::{Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder};

/// How often the tray looks on its own (owner-decided 2026-11-24; `stemma watch` stays hourly).
/// Reading only: it asks where each folder stands and changes nothing.
const POLL: Duration = Duration::from_secs(15 * 60);
/// How long the event stream may stay silent before the tray stops trusting it. The server sends a
/// keep-alive every 15 s, so this is three missed in a row.
const EVENTS_SILENCE: Duration = Duration::from_secs(45);
const REFRESH: &str = "refresh";
const OPEN: &str = "open-web";
const RESTART: &str = "restart";
const NOTIFY: &str = "toggle-notifications";
const UPDATE: &str = "check-updates";
const LOGIN: &str = "toggle-login";
const LOGS: &str = "open-logs";
const QUIT: &str = "quit";

/// What wakes the polling thread before its wait is over.
enum Wake {
    /// "Check now": look at every folder again.
    CheckNow,
    /// The server said something changed (or its event stream opened or closed): read activity.
    Heard,
}

enum Msg {
    Status(Box<Result<Status, String>>),
    Menu(MenuId),
    /// "Restart" has done its part; this tray should now exit.
    Restarted,
    /// "Quit" has stopped the server and the watcher; this tray should now exit.
    Quit,
    /// Something to tell the person, unless they turned notifications off.
    Notice(String),
    /// Something the menu shows changed; draw it again from the last status.
    Redraw,
}

/// The file that, while it exists, keeps the tray from sending notifications.
const QUIET_FILE: &str = "tray-notifications-off";

fn quiet_path() -> Option<std::path::PathBuf> {
    Some(crate::client::creds::config_dir().ok()?.join(QUIET_FILE))
}

fn notifications_on() -> bool {
    quiet_path().is_none_or(|p| !p.exists())
}

fn set_notifications(on: bool) {
    let Some(path) = quiet_path() else { return };
    let _ = if on {
        std::fs::remove_file(&path)
    } else {
        std::fs::write(&path, b"")
    };
}

/// Whether Stemma starts when this person logs in. Asking runs the service manager a few times,
/// and the menu is drawn on every status, so the answer is kept until "Start at login" changes it.
static AT_LOGIN: std::sync::Mutex<Option<AtLogin>> = std::sync::Mutex::new(None);

fn at_login() -> AtLogin {
    let mut kept = AT_LOGIN.lock().unwrap_or_else(|e| e.into_inner());
    *kept.get_or_insert_with(|| {
        crate::service::home_dir().map_or(AtLogin::NotSetUp, |h| crate::service::at_login(&h))
    })
}

/// "Start at login": turns it off when it is on, on otherwise, for every installed agent, off
/// the event loop. Nothing is uninstalled or stopped; it decides only what starts at next login.
fn toggle_at_login(redraw: impl FnOnce() + Send + 'static) {
    let on = at_login() != AtLogin::On;
    std::thread::spawn(move || {
        let result = crate::service::home_dir().and_then(|h| crate::service::set_at_login(&h, on));
        if let Err(e) = result {
            os::notify(&format!("Could not change starting at login: {e}"));
        }
        *AT_LOGIN.lock().unwrap_or_else(|e| e.into_inner()) = None;
        redraw();
    });
}

/// "Open logs": the folder the service logs are written to.
fn open_logs() {
    let dir = crate::platform::log_dir().or_else(|| {
        let home = crate::service::home_dir().ok()?;
        let log = crate::service::log_path(&home, crate::service::Kind::Serve);
        log.parent().map(std::path::Path::to_path_buf)
    });
    match dir {
        Some(d) if d.is_dir() => os::open_folder(&d),
        _ => os::notify("No logs yet: Stemma has not been installed as a service here."),
    }
}

/// "Check for updates": asks once, off the event loop, and says what it found. A person pressed
/// the button, so the answer is shown even with notifications turned off.
fn check_for_updates() {
    std::thread::spawn(|| {
        let current = env!("CARGO_PKG_VERSION");
        match crate::net::update::check(current) {
            Ok(l) if l.newer => {
                os::notify(&format!("Stemma {} is out (this is {current}).", l.version));
                if model::is_web_address(&l.page) {
                    os::open_url(&l.page);
                }
            }
            Ok(_) => os::notify(&format!("Stemma {current} is the newest release.")),
            Err(e) => os::notify(&format!("Could not check for updates: {e}")),
        }
    });
}

/// A filled circle on a transparent square.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "the edge alpha is clamped to 0..=1 before it is scaled to a byte"
)]
fn icon(dot: Dot) -> Icon {
    const N: u32 = 36;
    let (r, g, b) = dot.rgb();
    let c = (N as f32 - 1.0) / 2.0;
    let radius = N as f32 / 2.0 - 4.0;
    let mut px = Vec::with_capacity((N * N * 4) as usize);
    for y in 0..N {
        for x in 0..N {
            let d = ((x as f32 - c).powi(2) + (y as f32 - c).powi(2)).sqrt();
            // One pixel of soft edge.
            let a = (radius + 0.5 - d).clamp(0.0, 1.0);
            px.extend_from_slice(&[r, g, b, (a * 255.0) as u8]);
        }
    }
    Icon::from_rgba(px, N, N).expect("a generated icon is always valid")
}

/// This same binary with `args`, with no console window of its own on Windows.
fn stemma(args: &[&str]) -> std::io::Result<Command> {
    let mut cmd = Command::new(std::env::current_exe()?);
    cmd.args(args).stdin(Stdio::null());
    crate::service::schtasks::no_window(&mut cmd);
    Ok(cmd)
}

/// The address `stemma serve` left when it runs without a store (it includes its access token).
fn client_mode_url() -> Option<String> {
    let dir = crate::client::creds::config_dir().ok()?;
    let url = std::fs::read_to_string(dir.join(crate::client::URL_FILE)).ok()?;
    Some(url.trim().to_owned()).filter(|u| !u.is_empty())
}

/// The local server the tray can read activity from: its address and access token, from the
/// `local-url` file `stemma serve` leaves while it runs. Loopback only.
struct Local {
    host: String,
    token: String,
    agent: ureq::Agent,
}

fn local_endpoint() -> Option<Local> {
    let (host, token) = model::parse_local_url(&client_mode_url()?)?;
    let agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(5)))
        .build()
        .into();
    Some(Local { host, token, agent })
}

impl Local {
    fn cookie(&self) -> String {
        format!("stemma_local={}", self.token)
    }

    /// `GET /api/local/activity`; `None` when the server is gone or does not answer.
    fn activity(&self) -> Option<model::Activity> {
        self.agent
            .get(&format!("http://{}/api/local/activity", self.host))
            .header("Cookie", self.cookie())
            .call()
            .ok()?
            .body_mut()
            .read_json()
            .ok()
    }

    /// Reads `GET /api/local/events` until it ends, is silent for [`EVENTS_SILENCE`], or the polling
    /// thread is gone, waking that thread for every event. False when the stream never opened (the
    /// server is down, or is an older one without it).
    fn events(&self, wake: &std::sync::mpsc::Sender<Wake>, listening: &AtomicBool) -> bool {
        use std::io::BufRead;
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_connect(Some(Duration::from_secs(2)))
            .timeout_recv_response(Some(Duration::from_secs(5)))
            .timeout_per_read(Some(EVENTS_SILENCE))
            .build()
            .into();
        let Ok(res) = agent
            .get(&format!("http://{}/api/local/events", self.host))
            .header("Cookie", self.cookie())
            .call()
        else {
            return false;
        };
        listening.store(true, Ordering::SeqCst);
        let mut events = model::EventLines::default();
        for line in std::io::BufReader::new(res.into_body().into_reader()).lines() {
            let Ok(line) = line else { break };
            if events.line(&line).is_some() && wake.send(Wake::Heard).is_err() {
                break;
            }
        }
        true
    }

    /// `POST /api/local/check`: has the server look at every folder now. The answer is not used;
    /// the tray reads the same look with `stemma status`, and the page shows what the server saw.
    fn check(&self) {
        let _ = self
            .agent
            .post(&format!("http://{}/api/local/check", self.host))
            .header("Cookie", self.cookie())
            .header("x-stemma-local", "1")
            .send_empty();
    }
}

/// Holds the local server's `/api/local/events` open and wakes the polling thread whenever the
/// server says something, and when the stream opens or ends, so idle activity is read on news and
/// not every few seconds. Reconnects with a growing pause (the token changes when the server
/// restarts, so `local-url` is read again each time). Returns when the polling thread is gone.
fn listen_for_events(wake: &std::sync::mpsc::Sender<Wake>, listening: &AtomicBool) {
    const FIRST_PAUSE: Duration = Duration::from_secs(2);
    let mut pause = FIRST_PAUSE;
    loop {
        if let Some(l) = local_endpoint() {
            if l.events(wake, listening) {
                pause = FIRST_PAUSE;
                listening.store(false, Ordering::SeqCst);
                if wake.send(Wake::Heard).is_err() {
                    return;
                }
            }
        }
        std::thread::sleep(pause);
        pause = (pause * 2).min(Duration::from_secs(30));
    }
}

/// Whether something answers HTTP at `base` (this computer's own server). Any answer counts, even
/// an error status: it is up. Only no answer at all is a miss.
fn answering(base: &str) -> bool {
    if !model::is_web_address(base) {
        return false;
    }
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(2)))
        .build()
        .into();
    !matches!(
        agent
            .get(&format!("{}/healthz", base.trim_end_matches('/')))
            .call(),
        Err(ureq::Error::Io(_)
            | ureq::Error::ConnectionFailed
            | ureq::Error::Timeout(_)
            | ureq::Error::HostNotFound)
    )
}

/// Runs this same binary as `stemma status --json --remote`.
fn fetch_status() -> Result<Status, String> {
    let out = stemma(&["status", "--json", "--remote"])
        .and_then(|mut c| c.output())
        .map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_owned());
    }
    serde_json::from_slice(&out.stdout).map_err(|e| format!("status was not understood: {e}"))
}

fn menu_for(result: &Result<Status, String>) -> Result<Menu, tray_icon::menu::Error> {
    let menu = Menu::new();
    let disabled = |text: &str| MenuItem::new(text, false, None);
    match result {
        Ok(s) => {
            if let Some(h) = model::host_line(s) {
                menu.append(&disabled(&h))?;
            }
            if s.folders.is_empty() {
                menu.append(&disabled("No folders linked"))?;
            }
            for f in &s.folders {
                menu.append(&disabled(&model::folder_line(f)))?;
            }
        }
        Err(e) => menu.append(&disabled(&format!("Status unavailable: {e}")))?,
    }
    menu.append(&PredefinedMenuItem::separator())?;
    menu.append(&disabled(&format!("Stemma {}", env!("CARGO_PKG_VERSION"))))?;
    let (login_text, can_toggle) = model::login_line(at_login());
    menu.append(&MenuItem::with_id(LOGIN, login_text, can_toggle, None))?;
    menu.append(&MenuItem::with_id(
        NOTIFY,
        format!(
            "Notifications: {}",
            if notifications_on() { "on" } else { "off" }
        ),
        true,
        None,
    ))?;
    menu.append(&MenuItem::with_id(UPDATE, "Check for updates…", true, None))?;
    menu.append(&PredefinedMenuItem::separator())?;
    menu.append(&MenuItem::with_id(OPEN, "Open web UI", true, None))?;
    menu.append(&MenuItem::with_id(REFRESH, "Check now", true, None))?;
    menu.append(&MenuItem::with_id(RESTART, "Restart Stemma", true, None))?;
    menu.append(&MenuItem::with_id(LOGS, "Open logs", true, None))?;
    menu.append(&PredefinedMenuItem::separator())?;
    menu.append(&MenuItem::with_id(QUIT, "Quit Stemma Tray", true, None))?;
    Ok(menu)
}

fn show(tray: &TrayIcon, result: &Result<Status, String>) {
    let (dot, tip) = match result {
        Ok(s) => (model::overall(s), model::tooltip(s)),
        Err(_) => (Dot::Grey, "Stemma: status unavailable".to_owned()),
    };
    let _ = tray.set_icon(Some(icon(dot)));
    let _ = tray.set_tooltip(Some(tip));
    if let Ok(menu) = menu_for(result) {
        tray.set_menu(Some(Box::new(menu)));
    }
}

pub fn run() -> Result<(), Box<dyn std::error::Error>> {
    #[allow(unused_mut)]
    let mut builder = EventLoopBuilder::<Msg>::with_user_event();
    // `main` runs the CLI on a big-stack thread, so this is never the process's first thread.
    // Windows message loops belong to whichever thread creates them, so allow it there.
    #[cfg(target_os = "windows")]
    {
        use tao::platform::windows::EventLoopBuilderExtWindows;
        builder.with_any_thread(true);
    }
    #[allow(unused_mut)]
    let mut event_loop = builder.build();
    #[cfg(target_os = "macos")]
    {
        use tao::platform::macos::{ActivationPolicy, EventLoopExtMacOS};
        // A menu-bar app: no Dock icon, no app menu.
        event_loop.set_activation_policy(ActivationPolicy::Accessory);
    }
    let proxy = event_loop.create_proxy();

    let p = proxy.clone();
    MenuEvent::set_event_handler(Some(move |e: MenuEvent| {
        let _ = p.send_event(Msg::Menu(e.id));
    }));

    let (nudge, wake) = std::sync::mpsc::channel::<Wake>();
    let listening = Arc::new(AtomicBool::new(false));
    let (n, l) = (nudge.clone(), Arc::clone(&listening));
    std::thread::spawn(move || listen_for_events(&n, &l));
    let p = proxy.clone();
    std::thread::spawn(move || poll_status(&p, &wake, &listening));

    let mut tray: Option<TrayIcon> = None;
    let mut last: Option<Result<Status, String>> = None;
    event_loop.run(move |event, _, flow| {
        *flow = ControlFlow::Wait;
        match event {
            Event::NewEvents(StartCause::Init) => {
                tray = match TrayIconBuilder::new()
                    .with_icon(icon(Dot::Grey))
                    .with_tooltip("Stemma: checking...")
                    .build()
                {
                    Ok(t) => Some(t),
                    Err(e) => {
                        log_error!("tray", "could not create the tray icon: {e}");
                        None
                    }
                };
                os::first_run_hint();
            }
            Event::UserEvent(Msg::Status(r)) => {
                if let Some(t) = &tray {
                    show(t, &r);
                }
                if let Ok(now) = &*r {
                    let before = last.as_ref().and_then(|l| l.as_ref().ok());
                    if notifications_on() {
                        for msg in model::notifications(before, now) {
                            os::notify(&msg);
                        }
                    }
                }
                last = Some(*r);
            }
            Event::UserEvent(Msg::Notice(text)) => {
                if notifications_on() {
                    os::notify(&text);
                }
            }
            Event::UserEvent(Msg::Redraw) => {
                if let (Some(t), Some(r)) = (&tray, &last) {
                    show(t, r);
                }
            }
            Event::UserEvent(Msg::Quit) => {
                tray = None;
                *flow = ControlFlow::Exit;
            }
            Event::UserEvent(Msg::Restarted) => {
                tray = None;
                *flow = ControlFlow::ExitWithCode(super::RESTART_EXIT_CODE);
            }
            Event::UserEvent(Msg::Menu(id)) => match id.as_ref() {
                QUIT => {
                    // Quitting quits Stemma, not only its icon: the server and the watcher stop
                    // too (they start again at next login). The icon goes first so it does not
                    // linger while they wind down.
                    tray = None;
                    let p = proxy.clone();
                    os::quit(move || {
                        let _ = p.send_event(Msg::Quit);
                    });
                }
                REFRESH => {
                    let _ = nudge.send(Wake::CheckNow);
                }
                NOTIFY => {
                    set_notifications(!notifications_on());
                    // The menu says which it is now.
                    if let (Some(t), Some(r)) = (&tray, &last) {
                        show(t, r);
                    }
                }
                UPDATE => check_for_updates(),
                LOGIN => {
                    let p = proxy.clone();
                    toggle_at_login(move || {
                        let _ = p.send_event(Msg::Redraw);
                    });
                }
                LOGS => open_logs(),
                RESTART => {
                    let p = proxy.clone();
                    os::restart(move || {
                        let _ = p.send_event(Msg::Restarted);
                    });
                }
                OPEN => open_web_ui(last.as_ref()),
                _ => {}
            },
            _ => {}
        }
    })
}

/// Sends the status to the event loop: the full look (`stemma status --remote`) at start, every 15 minutes,
/// on "Check now" (a message on `wake`) and when a transfer ends. What is moving right now is read
/// from the local server every second while something moves; while idle, when its event stream
/// says so (`listening`), or every few seconds without one. Returns when the event loop is gone.
fn poll_status(
    p: &EventLoopProxy<Msg>,
    wake: &std::sync::mpsc::Receiver<Wake>,
    listening: &AtomicBool,
) {
    let mut base: Result<Status, String> = Err("checking...".into());
    let mut next_look = Instant::now();
    let mut forced = false;
    let mut was_moving = false;
    let mut prev: (Vec<(String, u64)>, Instant) = (Vec::new(), Instant::now());
    let mut liveness = model::Liveness::default();
    loop {
        let local = local_endpoint();
        if forced || Instant::now() >= next_look {
            if forced {
                if let Some(l) = &local {
                    l.check(); // so the page's look is as fresh as the tray's
                }
            }
            base = fetch_status();
            next_look = Instant::now() + POLL;
            forced = false;
        }
        let act = local.as_ref().and_then(Local::activity);
        // The local server answering is the sign it is up. With no address on record (it is not
        // running, or it keeps no such file) there is nothing to ask, and nothing is said.
        let alive = match (&local, &base) {
            (Some(_), _) => Some(act.is_some()),
            // A node serving a store here keeps no local address: ask the address it was set up at.
            (None, Ok(s)) if s.host.state != crate::client::status::HostState::NotConfigured => {
                s.host.web_url.as_deref().map(answering)
            }
            _ => None,
        };
        if let Some(text) = liveness.step(alive, Instant::now()) {
            let _ = p.send_event(Msg::Notice(text.to_owned()));
        }
        let moving = act.as_ref().is_some_and(|a| !a.is_idle());
        let shown = match (&base, &act) {
            (Ok(s), Some(a)) => {
                let ms = crate::platform::millis(prev.1.elapsed());
                let now_ms = crate::platform::now_millis();
                Ok(model::with_activity(s.clone(), a, &prev.0, ms, now_ms))
            }
            (b, _) => b.clone(),
        };
        prev = (
            act.as_ref().map(model::Activity::moved).unwrap_or_default(),
            Instant::now(),
        );
        // A transfer that just ended: look again at once so the dot settles on the truth.
        if was_moving && !moving {
            forced = true;
        }
        was_moving = moving;
        if p.send_event(Msg::Status(Box::new(shown))).is_err() {
            return; // the event loop is gone
        }
        let wait = liveness.wait(model::idle_wait(
            moving,
            local.is_some() && listening.load(Ordering::SeqCst),
            next_look.saturating_duration_since(Instant::now()),
        ));
        match wake.recv_timeout(wait) {
            Ok(Wake::CheckNow) => forced = true,
            Ok(Wake::Heard) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return,
        }
    }
}

/// Opens the page that fits the last status: this node's, or the sync-only client's.
fn open_web_ui(last: Option<&Result<Status, String>>) {
    let client_url = client_mode_url();
    let url = match last {
        Some(Ok(s)) => model::ui_url(s, client_url.as_deref()),
        _ => client_url.unwrap_or_else(|| crate::DEFAULT_WEB_URL.to_owned()),
    };
    // Only ever a web address: `open` and the Windows shell take file paths too.
    if model::is_web_address(&url) {
        os::open_url(&url);
    }
}

#[cfg(target_os = "macos")]
mod os {
    use super::*;

    pub fn first_run_hint() {}

    pub fn open_url(url: &str) {
        open(std::ffi::OsStr::new(url));
    }

    /// Shows a folder in the Finder.
    pub fn open_folder(dir: &std::path::Path) {
        open(dir.as_os_str());
    }

    fn open(what: &std::ffi::OsStr) {
        let _ = Command::new("open").arg(what).spawn();
    }

    /// A macOS notification via `osascript`. The text is passed as arguments, never spliced
    /// into the script, so a folder name can't inject anything.
    pub fn notify(text: &str) {
        let _ = Command::new("osascript")
            .args([
                "-e",
                "on run argv",
                "-e",
                "display notification (item 1 of argv) with title \"Stemma\"",
                "-e",
                "end run",
                text,
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
    }

    /// Stops the server and the watcher, then calls `exit`. A failure is told, and the tray still goes.
    pub fn quit(exit: impl FnOnce() + Send + 'static) {
        std::thread::spawn(move || {
            if let Ok(home) = crate::service::home_dir() {
                if let Err(e) = crate::service::launchd::stop_all(&home) {
                    notify(&format!("Could not stop everything: {e}"));
                }
            }
            exit();
        });
    }

    /// Under launchd: restart every installed agent (the tray last, which replaces this
    /// process). Run by hand: start a fresh tray and call `exit` so this one quits.
    pub fn restart(exit: impl FnOnce() + Send + 'static) {
        let installed = crate::service::home_dir()
            .map(|h| crate::service::launchd::plist_path(&h, crate::service::Kind::Tray).is_file())
            .unwrap_or(false);
        if installed {
            std::thread::spawn(|| {
                if let Ok(home) = crate::service::home_dir() {
                    if let Err(e) = crate::service::launchd::restart_all(&home) {
                        notify(&format!("Restart failed: {e}"));
                    }
                }
            });
        } else if let Ok(exe) = std::env::current_exe() {
            if Command::new(exe).arg("tray").spawn().is_ok() {
                exit();
            }
        }
    }
}

#[cfg(windows)]
mod os {
    use super::*;
    use crate::service::{schtasks, Kind};

    /// Windows 11 tucks new tray icons into the overflow (^) menu. Say so once.
    pub fn first_run_hint() {
        let Some(dir) = crate::platform::config_base().map(|d| d.join("stemma")) else {
            return;
        };
        let marker = dir.join("tray-hint-shown");
        if marker.exists() {
            return;
        }
        notify(
            "Stemma is running. If you can't see its dot, click ^ in the taskbar; to keep it in \
             view, turn it on under Settings > Personalization > Taskbar > Other system tray icons.",
        );
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::fs::write(marker, "");
    }

    pub fn open_url(url: &str) {
        let mut cmd = Command::new("rundll32.exe");
        cmd.args(["url.dll,FileProtocolHandler", url]);
        let _ = cmd.spawn();
    }

    /// Shows a folder in File Explorer.
    pub fn open_folder(dir: &std::path::Path) {
        let _ = Command::new("explorer.exe").arg(dir).spawn();
    }

    /// A Windows toast, shown through PowerShell's own app identity so no installer or
    /// registration is needed. The text travels in an environment variable and is put into the
    /// XML with `SecurityElement::Escape`, never spliced into the script.
    pub fn notify(text: &str) {
        const SCRIPT: &str = r#"
$ErrorActionPreference = 'Stop'
[Windows.UI.Notifications.ToastNotificationManager, Windows.UI.Notifications, ContentType = WindowsRuntime] | Out-Null
[Windows.Data.Xml.Dom.XmlDocument, Windows.Data.Xml.Dom.XmlDocument, ContentType = WindowsRuntime] | Out-Null
$t = [System.Security.SecurityElement]::Escape($env:STEMMA_TOAST)
$x = New-Object Windows.Data.Xml.Dom.XmlDocument
$x.LoadXml("<toast><visual><binding template='ToastGeneric'><text>Stemma</text><text>$t</text></binding></visual></toast>")
$app = '{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}\WindowsPowerShell\v1.0\powershell.exe'
[Windows.UI.Notifications.ToastNotificationManager]::CreateToastNotifier($app).Show([Windows.UI.Notifications.ToastNotification]::new($x))
"#;
        // `-EncodedCommand` (base64 of UTF-16LE): passing the script as `-Command` loses its
        // double quotes on the way through the Windows command line.
        let script: Vec<u8> = SCRIPT.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let mut cmd = Command::new("powershell.exe");
        cmd.args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-EncodedCommand",
            &super::super::model::base64(&script),
        ])
        .env("STEMMA_TOAST", text)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
        schtasks::no_window(&mut cmd);
        let _ = cmd.spawn();
    }

    /// Stops the server and the watcher tasks, then calls `exit`. A failure is told, and the tray
    /// still goes. The tasks stay registered, so they start again at the next log on.
    pub fn quit(exit: impl FnOnce() + Send + 'static) {
        std::thread::spawn(move || {
            for kind in crate::service::QUIT_STOPS {
                if let Err(e) = schtasks::stop(kind) {
                    notify(&format!("Could not stop {}: {e}", kind.shown()));
                }
            }
            exit();
        });
    }

    /// Restarts the installed server and watcher tasks, then this tray: under the login task
    /// the supervisor starts a tray again at once when it sees [`super::super::RESTART_EXIT_CODE`];
    /// run by hand, a fresh tray is started here. Calls `exit` when this tray should quit.
    pub fn restart(exit: impl FnOnce() + Send + 'static) {
        std::thread::spawn(move || {
            for kind in [Kind::Serve, Kind::Watch] {
                if let Err(e) = schtasks::restart(kind) {
                    notify(&format!("Restart failed: {e}"));
                }
            }
            if std::env::var_os(schtasks::SUPERVISED_ENV).is_some() {
                return exit();
            }
            match stemma(&["tray"]).and_then(|mut c| c.spawn()) {
                Ok(_) => exit(),
                Err(e) => notify(&format!("Restart failed: {e}")),
            }
        });
    }
}
