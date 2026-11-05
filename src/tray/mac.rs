//! The macOS shell around [`super::model`]: icon, menu, event loop and a polling thread.

use super::model::{self, Dot};
use crate::client::status::Status;
use std::process::{Command, Stdio};
use std::time::Duration;
use tao::event::{Event, StartCause};
use tao::event_loop::{ControlFlow, EventLoopBuilder};
use tao::platform::macos::{ActivationPolicy, EventLoopExtMacOS};
use tray_icon::menu::{Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder};

const POLL: Duration = Duration::from_secs(60);
const SYNC: &str = "sync-now";
const REFRESH: &str = "refresh";
const OPEN: &str = "open-web";
const RESTART: &str = "restart";
const QUIT: &str = "quit";

enum Msg {
    Status(Box<Result<Status, String>>),
    Menu(MenuId),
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

/// Runs this same binary as `stemma status --json --remote`.
fn fetch_status() -> Result<Status, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let out = Command::new(exe)
        .args(["status", "--json", "--remote"])
        .stdin(Stdio::null())
        .output()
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
    menu.append(&MenuItem::with_id(OPEN, "Open web UI", true, None))?;
    menu.append(&MenuItem::with_id(REFRESH, "Refresh", true, None))?;
    menu.append(&MenuItem::with_id(RESTART, "Restart Stemma", true, None))?;
    menu.append(&PredefinedMenuItem::separator())?;
    menu.append(&MenuItem::with_id(QUIT, "Quit Stemma Tray", true, None))?;
    Ok(menu)
}

/// A macOS notification via `osascript`. The text is passed as arguments, never spliced into
/// the script, so a folder name can't inject anything.
fn notify(text: &str) {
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
    let mut event_loop = EventLoopBuilder::<Msg>::with_user_event().build();
    // A menu-bar app: no Dock icon, no app menu.
    event_loop.set_activation_policy(ActivationPolicy::Accessory);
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
                        eprintln!("stemma tray: could not create the menu-bar icon: {e}");
                        None
                    }
                };
            }
            Event::UserEvent(Msg::Status(r)) => {
                if let Some(t) = &tray {
                    show(t, &r);
                }
                if let Ok(now) = &*r {
                    let before = last.as_ref().and_then(|l| l.as_ref().ok());
                    for msg in model::notifications(before, now) {
                        notify(&msg);
                    }
                }
                last = Some(*r);
            }
            Event::UserEvent(Msg::Menu(id)) => match id.as_ref() {
                QUIT => *flow = ControlFlow::Exit,
                REFRESH => {
                    let _ = nudge.send(());
                }
                RESTART => {
                    // Under launchd: restart every installed agent (the tray last, which
                    // replaces this process). Run by hand: just start a fresh tray and quit.
                    let installed = crate::service::home_dir()
                        .map(|h| {
                            crate::service::plist_path(&h, crate::service::Kind::Tray).is_file()
                        })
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
                            *flow = ControlFlow::Exit;
                        }
                    }
                }
                OPEN => {
                    let url = match &last {
                        Some(Ok(s)) => model::web_url(s),
                        _ => "http://127.0.0.1:8080".to_owned(),
                    };
                    let _ = Command::new("open").arg(url).spawn();
                }
                SYNC => {
                    // Run the real commands in the background (send changes up, then bring
                    // newer work down; each refuses by itself when unsafe), then refresh.
                    let nudge = nudge.clone();
                    std::thread::spawn(move || {
                        if let Ok(exe) = std::env::current_exe() {
                            for args in [&["sync"][..], &["sync", "--down"][..]] {
                                let _ = Command::new(&exe)
                                    .args(args)
                                    .stdin(Stdio::null())
                                    .stdout(Stdio::null())
                                    .stderr(Stdio::null())
                                    .status();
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
