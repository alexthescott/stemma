//! What the tray reads, and when: docs/sync-model.md, "Live status".

use super::mark;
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

const POLL: Duration = Duration::from_secs(15 * 60);
const HEAD_CHECK: Duration = Duration::from_secs(60);
/// Three missed keep-alives (the server sends one every 15 s).
const EVENTS_SILENCE: Duration = Duration::from_secs(45);
const REFRESH: &str = "refresh";
const OPEN: &str = "open-window";
const OPEN_BROWSER: &str = "open-web";
const RESTART: &str = "restart";
const NOTIFY: &str = "toggle-notifications";
const UPDATE: &str = "check-updates";
const LOGIN: &str = "toggle-login";
const LOGS: &str = "open-logs";
const QUIT: &str = "quit";

enum Wake {
    CheckNow,
    Heard,
}

enum Msg {
    Status(Box<Result<Status, String>>),
    Menu(MenuId),
    Restarted,
    Quit,
    Notice(String),
    Redraw,
}

/// While this file exists, the tray sends no notifications.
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

/// Cached: asking runs the service manager a few times, and the menu is redrawn on every status.
static AT_LOGIN: std::sync::Mutex<Option<AtLogin>> = std::sync::Mutex::new(None);

fn at_login() -> AtLogin {
    let mut kept = AT_LOGIN.lock().unwrap_or_else(|e| e.into_inner());
    *kept.get_or_insert_with(|| {
        crate::service::home_dir().map_or(AtLogin::NotSetUp, |h| crate::service::at_login(&h))
    })
}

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

/// A person pressed it, so the answer is shown even with notifications off.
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

/// Two pixels a cell. macOS shows the 44 px icon at the 22 pt menu-bar height, so a cell is one
/// point; Windows shows the 32 px icon at 16 px or 32 px, whole pixels either way.
#[cfg(target_os = "macos")]
const PAD: usize = 6;
#[cfg(windows)]
const PAD: usize = 0;

fn icon(dot: Dot, frame: usize) -> Icon {
    let frames = mark::frames(dot);
    let (px, side) = mark::rgba(&frames[frame % frames.len()], mark::colour(dot), 2, PAD);
    Icon::from_rgba(px, side, side).expect("a generated icon is always valid")
}

/// Ink-only states are templates on macOS, so the menu bar picks black or white.
fn set_icon(tray: &TrayIcon, dot: Dot, frame: usize) {
    let icon = Some(icon(dot, frame));
    #[cfg(target_os = "macos")]
    let _ = if mark::colour(dot) == mark::INK {
        tray.set_icon_templated(icon)
    } else {
        tray.set_icon(icon)
    };
    #[cfg(windows)]
    let _ = tray.set_icon(icon);
}

fn stemma(args: &[&str]) -> std::io::Result<Command> {
    let mut cmd = Command::new(std::env::current_exe()?);
    cmd.args(args).stdin(Stdio::null());
    crate::service::schtasks::no_window(&mut cmd);
    Ok(cmd)
}

/// Includes the local server's access token.
fn client_mode_url() -> Option<String> {
    let dir = crate::client::creds::config_dir().ok()?;
    let url = std::fs::read_to_string(dir.join(crate::client::URL_FILE)).ok()?;
    Some(url.trim().to_owned()).filter(|u| !u.is_empty())
}

/// Loopback only.
struct Local {
    host: String,
    token: String,
    agent: ureq::Agent,
}

fn local_endpoint() -> Option<Local> {
    let (host, token) = model::parse_local_url(&client_mode_url()?)?;
    let agent = ureq::Agent::config_builder()
        .tls_config(crate::net::http::tls())
        .timeout_global(Some(Duration::from_secs(5)))
        .build()
        .into();
    Some(Local { host, token, agent })
}

impl Local {
    fn cookie(&self) -> String {
        format!("stemma_local={}", self.token)
    }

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

    /// False when the stream never opened (the server is down, or older than the stream).
    fn events(&self, wake: &std::sync::mpsc::Sender<Wake>, listening: &AtomicBool) -> bool {
        use std::io::BufRead;
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .tls_config(crate::net::http::tls())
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

    fn check(&self) {
        let _ = self
            .agent
            .post(&format!("http://{}/api/local/check", self.host))
            .header("Cookie", self.cookie())
            .header("x-stemma-local", "1")
            .send_empty();
    }
}

/// Each reconnect reads `local-url` again: the token changes when the server restarts.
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

/// Any answer counts, even an error status; only no answer at all is a miss.
fn answering(base: &str) -> bool {
    if !model::is_web_address(base) {
        return false;
    }
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .tls_config(crate::net::http::tls())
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

fn fetch_status() -> Result<Status, String> {
    let out = stemma(&["status", "--json", "--remote"])
        .and_then(|mut c| c.output())
        .map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_owned());
    }
    serde_json::from_slice(&out.stdout).map_err(|e| format!("status was not understood: {e}"))
}

fn config_stamp() -> Option<std::time::SystemTime> {
    crate::client::config_stamp(&crate::client::creds::config_dir().ok()?)
}

/// One request per folder worth it (`model::worth_a_head_check`); a folder whose node can't be asked
/// is left out (the next look says why). Why: docs/sync-model.md, "Live status" (step 6).
fn line_heads(look: &Status) -> Vec<(String, Option<String>)> {
    let Ok(cfg) = crate::client::creds::config_dir() else {
        return Vec::new();
    };
    let Ok(links) = crate::client::links::load(&cfg) else {
        return Vec::new();
    };
    look.folders
        .iter()
        .filter(|f| model::worth_a_head_check(f))
        .filter_map(|f| links.links.iter().find(|l| l.dir == f.dir))
        .filter_map(|l| {
            let head = crate::client::status::line_head(l, &cfg).ok()?;
            Some((l.dir.clone(), head))
        })
        .collect()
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
    menu.append(&MenuItem::with_id(OPEN, "Open Stemma", true, None))?;
    menu.append(&MenuItem::with_id(
        OPEN_BROWSER,
        "Open in browser",
        true,
        None,
    ))?;
    menu.append(&MenuItem::with_id(REFRESH, "Check now", true, None))?;
    menu.append(&MenuItem::with_id(RESTART, "Restart Stemma", true, None))?;
    menu.append(&MenuItem::with_id(LOGS, "Open logs", true, None))?;
    menu.append(&PredefinedMenuItem::separator())?;
    menu.append(&MenuItem::with_id(QUIT, "Quit Stemma", true, None))?;
    Ok(menu)
}

/// Sets the tooltip and menu; the caller draws the icon for the state returned.
fn show(tray: &TrayIcon, result: &Result<Status, String>) -> Dot {
    let (dot, tip) = match result {
        Ok(s) => (model::overall(s), model::tooltip(s)),
        Err(_) => (Dot::Grey, "Stemma: status unavailable".to_owned()),
    };
    let _ = tray.set_tooltip(Some(tip));
    if let Ok(menu) = menu_for(result) {
        tray.set_menu(Some(Box::new(menu)));
    }
    dot
}

pub fn run() -> Result<(), Box<dyn std::error::Error>> {
    let mut builder = EventLoopBuilder::<Msg>::with_user_event();
    // `main` runs the CLI on a big-stack thread; a Windows message loop belongs to its thread.
    #[cfg(target_os = "windows")]
    {
        use tao::platform::windows::EventLoopBuilderExtWindows;
        builder.with_any_thread(true);
    }
    #[cfg_attr(not(target_os = "macos"), expect(unused_mut))]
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

    let mut shell = Shell {
        tray: None,
        last: None,
        dot: Dot::Grey,
        frame: 0,
        frame_due: None,
        proxy,
        nudge,
        window: None,
    };
    event_loop.run(move |event, _, flow| {
        match event {
            Event::NewEvents(StartCause::Init) => shell.start(),
            Event::NewEvents(StartCause::ResumeTimeReached { .. }) => shell.next_frame(),
            Event::UserEvent(Msg::Status(r)) => shell.on_status(*r),
            Event::UserEvent(Msg::Notice(text)) => {
                if notifications_on() {
                    os::notify(&text);
                }
            }
            Event::UserEvent(Msg::Redraw) => shell.redraw(),
            Event::UserEvent(Msg::Quit) => {
                shell.tray = None;
                *flow = ControlFlow::Exit;
                return;
            }
            Event::UserEvent(Msg::Restarted) => {
                shell.tray = None;
                *flow = ControlFlow::ExitWithCode(super::RESTART_EXIT_CODE);
                return;
            }
            Event::UserEvent(Msg::Menu(id)) => shell.on_menu(id.as_ref()),
            _ => {}
        }
        *flow = shell
            .frame_due
            .map_or(ControlFlow::Wait, ControlFlow::WaitUntil);
    })
}

struct Shell {
    tray: Option<TrayIcon>,
    last: Option<Result<Status, String>>,
    dot: Dot,
    frame: usize,
    /// When an animated state shows its next frame; `None` while the icon stands still.
    frame_due: Option<Instant>,
    proxy: EventLoopProxy<Msg>,
    nudge: std::sync::mpsc::Sender<Wake>,
    /// The window (`stemma window --stdin`) and our end of its input: the window closes when
    /// that ends, so it goes when the tray does.
    window: Option<(std::process::Child, std::process::ChildStdin)>,
}

impl Shell {
    fn start(&mut self) {
        let builder = TrayIconBuilder::new().with_tooltip("Stemma: checking...");
        #[cfg(target_os = "macos")]
        let builder = builder.with_icon_templated(icon(Dot::Grey, 0));
        #[cfg(windows)]
        let builder = builder.with_icon(icon(Dot::Grey, 0));
        self.tray = match builder.build() {
            Ok(t) => Some(t),
            Err(e) => {
                log_error!("tray", "could not create the tray icon: {e}");
                None
            }
        };
        os::first_run_hint();
    }

    fn on_status(&mut self, r: Result<Status, String>) {
        if let Some(t) = &self.tray {
            let dot = show(t, &r);
            self.draw(dot);
        }
        if let Ok(now) = &r {
            let before = self.last.as_ref().and_then(|l| l.as_ref().ok());
            if notifications_on() {
                for msg in model::notifications(before, now) {
                    os::notify(&msg);
                }
            }
        }
        self.last = Some(r);
    }

    fn redraw(&mut self) {
        if let (Some(t), Some(r)) = (&self.tray, &self.last) {
            let dot = show(t, r);
            self.draw(dot);
        }
    }

    /// A new state starts at its first frame; the same state keeps its place in the animation.
    fn draw(&mut self, dot: Dot) {
        if dot != self.dot {
            self.dot = dot;
            self.frame = 0;
        }
        let Some(t) = &self.tray else { return };
        set_icon(t, dot, self.frame);
        let animated = mark::frames(dot).len() > 1;
        self.frame_due = animated.then(|| Instant::now() + mark::FRAME_TIME);
    }

    fn next_frame(&mut self) {
        if self.frame_due.is_some_and(|due| Instant::now() >= due) {
            self.frame += 1;
            self.draw(self.dot);
        }
    }

    fn send_later(&self, msg: fn() -> Msg) -> impl FnOnce() + Send + 'static {
        let p = self.proxy.clone();
        move || {
            let _ = p.send_event(msg());
        }
    }

    /// Brings the window forward, opening it if it is not open; the browser if it can't open.
    fn open_window(&mut self) {
        use std::io::Write;
        let Some(url) = web_ui_url(self.last.as_ref()) else {
            return;
        };
        if let Some((child, input)) = &mut self.window {
            let alive = matches!(child.try_wait(), Ok(None));
            if alive && writeln!(input, "{url}").is_ok() {
                return;
            }
            let _ = child.kill();
            let _ = child.wait(); // so a closed window leaves no zombie behind
            self.window = None;
        }
        let started = stemma(&["window", "--stdin"]).and_then(|mut c| {
            let mut child = c.stdin(Stdio::piped()).spawn()?;
            let mut input = child.stdin.take().ok_or(std::io::ErrorKind::BrokenPipe)?;
            writeln!(input, "{url}")?;
            Ok((child, input))
        });
        match started {
            Ok(w) => self.window = Some(w),
            Err(e) => {
                log_warn!(
                    "tray",
                    "could not open the window, opening the browser: {e}"
                );
                os::open_url(&url);
            }
        }
    }

    fn on_menu(&mut self, id: &str) {
        match id {
            QUIT => {
                // The icon goes first, so it does not linger while the server and watcher stop.
                self.tray = None;
                self.window = None;
                os::quit(self.send_later(|| Msg::Quit));
            }
            REFRESH => {
                let _ = self.nudge.send(Wake::CheckNow);
            }
            NOTIFY => {
                set_notifications(!notifications_on());
                self.redraw();
            }
            UPDATE => check_for_updates(),
            LOGIN => toggle_at_login(self.send_later(|| Msg::Redraw)),
            LOGS => open_logs(),
            RESTART => os::restart(self.send_later(|| Msg::Restarted)),
            OPEN => self.open_window(),
            OPEN_BROWSER => {
                if let Some(url) = web_ui_url(self.last.as_ref()) {
                    os::open_url(&url);
                }
            }
            _ => {}
        }
    }
}

/// Returns when the event loop is gone.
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
    let mut next_heads = Instant::now() + HEAD_CHECK;
    let mut looked_at_config = None;
    loop {
        let local = local_endpoint();
        let config_now = config_stamp();
        // A sync, link or sign-in since the last look, from the page, the CLI or `watch`.
        forced |= model::config_changed(looked_at_config, config_now);
        if Instant::now() >= next_heads {
            next_heads = Instant::now() + HEAD_CHECK;
            if let Ok(look) = &base {
                forced |= model::a_head_moved(look, &line_heads(look));
            }
        }
        if forced || Instant::now() >= next_look {
            if forced {
                if let Some(l) = &local {
                    l.check(); // so the page's look is as fresh as the tray's
                }
            }
            looked_at_config = Some(config_now); // read before looking, as the server does
            base = fetch_status();
            next_look = Instant::now() + POLL;
            forced = false;
        }
        let act = local.as_ref().and_then(Local::activity);
        // With no local address on record there is nothing to ask, and nothing is said.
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
            return;
        }
        let wait = liveness.wait(model::idle_wait(
            moving,
            local.is_some() && listening.load(Ordering::SeqCst),
            next_look
                .min(next_heads)
                .saturating_duration_since(Instant::now()),
        ));
        match wake.recv_timeout(wait) {
            Ok(Wake::CheckNow) => forced = true,
            Ok(Wake::Heard) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return,
        }
    }
}

/// Only ever a web address: `open` and the Windows shell take file paths too.
fn web_ui_url(last: Option<&Result<Status, String>>) -> Option<String> {
    let client_url = client_mode_url();
    let url = match last {
        Some(Ok(s)) => model::ui_url(s, client_url.as_deref()),
        _ => client_url.unwrap_or_else(|| crate::DEFAULT_WEB_URL.to_owned()),
    };
    model::is_web_address(&url).then_some(url)
}

#[cfg(target_os = "macos")]
mod os {
    use super::*;

    pub fn first_run_hint() {}

    pub fn open_url(url: &str) {
        open(std::ffi::OsStr::new(url));
    }

    pub fn open_folder(dir: &std::path::Path) {
        open(dir.as_os_str());
    }

    fn open(what: &std::ffi::OsStr) {
        let _ = Command::new("open").arg(what).spawn();
    }

    /// The text is an argument, never spliced into the script: a folder name can't inject.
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

    /// A failure is told, and the tray still goes.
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

    /// Under launchd the tray restarts last, replacing this process; by hand, a fresh one starts.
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

    pub fn open_folder(dir: &std::path::Path) {
        let _ = Command::new("explorer.exe").arg(dir).spawn();
    }

    /// Uses PowerShell's app identity, so nothing is registered. The text travels in an environment
    /// variable, escaped with `SecurityElement::Escape`, never spliced into the script.
    pub fn notify(text: &str) {
        const SCRIPT: &str = r#"
$ErrorActionPreference = 'Stop'
[Windows.UI.Notifications.ToastNotificationManager, Windows.UI.Notifications, ContentType = WindowsRuntime] | Out-Null
[Windows.Data.Xml.Dom.XmlDocument, Windows.Data.Xml.Dom.XmlDocument, ContentType = WindowsRuntime] | Out-Null
$t = [System.Security.SecurityElement]::Escape($env:STEMMA_TOAST)
$x = New-Object Windows.Data.Xml.Dom.XmlDocument
$x.LoadXml("<toast><visual><binding template='ToastGeneric'><text>Stemma</text><text>$t</text></binding></visual></toast>")
$app = '{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}\WindowsPowerShell\v1.0\powershell.exe'
# The installer's Start menu shortcut registers Stemma's own name and icon for notifications.
if (Test-Path (Join-Path $env:APPDATA 'Microsoft\Windows\Start Menu\Programs\Stemma.lnk')) { $app = 'app.stemma' }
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

    /// A failure is told, and the tray still goes.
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

    /// Under the login task the supervisor restarts the tray on
    /// [`super::super::RESTART_EXIT_CODE`]; run by hand, a fresh tray is started here.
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
