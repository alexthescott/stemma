//! The tray shell around [`super::model`]: icon, menu, event loop and a polling thread. The same
//! code runs as the macOS menu-bar icon and the Windows notification-area icon; only opening a
//! URL, notifications and "Restart" differ (see the `os` module at the bottom).

use super::model::{self, Dot};
use super::page::{self, Page};
use crate::client::status::Status;
use std::process::{Command, Stdio};
use std::time::Duration;
use tao::event::{Event, StartCause};
use tao::event_loop::{ControlFlow, EventLoopBuilder};
use tray_icon::menu::{Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder};

const POLL: Duration = Duration::from_secs(60);
const SYNC: &str = "sync-now";
const REFRESH: &str = "refresh";
const OPEN: &str = "open-web";
const OPEN_PAGE: &str = "open-page";
const RESTART: &str = "restart";
const QUIT: &str = "quit";

enum Msg {
    Status(Box<Result<Status, String>>),
    Menu(MenuId),
    /// "Restart" has done its part; this tray should now exit.
    Restarted,
}

/// A filled circle on a transparent square.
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
    menu.append(&MenuItem::with_id(SYNC, "Sync now", true, None))?;
    menu.append(&MenuItem::with_id(OPEN_PAGE, "Open sync page", true, None))?;
    menu.append(&MenuItem::with_id(OPEN, "Open web UI", true, None))?;
    menu.append(&MenuItem::with_id(REFRESH, "Refresh", true, None))?;
    menu.append(&MenuItem::with_id(RESTART, "Restart Stemma", true, None))?;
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
    let mut event_loop = EventLoopBuilder::<Msg>::with_user_event().build();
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

    // Polls on a timer, and as soon as it is nudged (after Sync now / Refresh).
    let (nudge, wake) = std::sync::mpsc::channel::<()>();
    let p = proxy.clone();
    std::thread::spawn(move || loop {
        if p.send_event(Msg::Status(Box::new(fetch_status()))).is_err() {
            return; // the event loop is gone
        }
        let _ = wake.recv_timeout(POLL);
    });

    let mut tray: Option<TrayIcon> = None;
    let mut last: Option<Result<Status, String>> = None;
    // The local sync page. If it can't start, the tray still works; the menu item says so.
    let page: Option<std::sync::Arc<Page>> = match crate::client::creds::config_dir()
        .map_err(|e| e.to_string())
        .and_then(|dir| page::start(dir).map_err(|e| e.to_string()))
    {
        Ok(p) => Some(p),
        Err(e) => {
            eprintln!("stemma tray: the sync page could not start: {e}");
            None
        }
    };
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
                        eprintln!("stemma tray: could not create the tray icon: {e}");
                        None
                    }
                };
                os::first_run_hint();
            }
            Event::UserEvent(Msg::Status(r)) => {
                if let Some(p) = &page {
                    p.set_status(&r);
                }
                if let Some(t) = &tray {
                    show(t, &r);
                }
                if let Ok(now) = &*r {
                    let before = last.as_ref().and_then(|l| l.as_ref().ok());
                    for msg in model::notifications(before, now) {
                        os::notify(&msg);
                    }
                }
                last = Some(*r);
            }
            Event::UserEvent(Msg::Restarted) => {
                tray = None;
                *flow = ControlFlow::ExitWithCode(super::RESTART_EXIT_CODE);
            }
            Event::UserEvent(Msg::Menu(id)) => match id.as_ref() {
                QUIT => {
                    // Drop the icon first so it does not linger in the notification area.
                    tray = None;
                    *flow = ControlFlow::Exit;
                }
                REFRESH => {
                    let _ = nudge.send(());
                }
                RESTART => {
                    let p = proxy.clone();
                    os::restart(move || {
                        let _ = p.send_event(Msg::Restarted);
                    });
                }
                OPEN_PAGE => match &page {
                    Some(p) => os::open_url(&p.url()),
                    None => eprintln!("stemma tray: the sync page is not running"),
                },
                OPEN => {
                    let url = match &last {
                        Some(Ok(s)) => model::web_url(s),
                        _ => "http://127.0.0.1:8080".to_owned(),
                    };
                    os::open_url(&url);
                }
                SYNC => {
                    // Run the real commands in the background (send changes up, then bring
                    // newer work down; each refuses by itself when unsafe), then refresh.
                    let nudge = nudge.clone();
                    std::thread::spawn(move || {
                        for args in [&["sync"][..], &["sync", "--down"][..]] {
                            if let Ok(mut c) = stemma(args) {
                                let _ = c.stdout(Stdio::null()).stderr(Stdio::null()).status();
                            }
                        }
                        let _ = nudge.send(());
                    });
                }
                _ => {}
            },
            _ => {}
        }
    })
}

#[cfg(target_os = "macos")]
mod os {
    use super::*;

    pub fn first_run_hint() {}

    pub fn open_url(url: &str) {
        let _ = Command::new("open").arg(url).spawn();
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

    /// Under launchd: restart every installed agent (the tray last, which replaces this
    /// process). Run by hand: start a fresh tray and call `exit` so this one quits.
    pub fn restart(exit: impl FnOnce() + Send + 'static) {
        let installed = crate::service::home_dir()
            .map(|h| crate::service::plist_path(&h, crate::service::Kind::Tray).is_file())
            .unwrap_or(false);
        if installed {
            std::thread::spawn(|| {
                if let Ok(home) = crate::service::home_dir() {
                    if let Err(e) = crate::service::restart_all(&home) {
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
        // Only ever a web address: the shell would happily open a file path too.
        if !(url.starts_with("http://") || url.starts_with("https://")) {
            return;
        }
        let mut cmd = Command::new("rundll32.exe");
        cmd.args(["url.dll,FileProtocolHandler", url]);
        let _ = cmd.spawn();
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
