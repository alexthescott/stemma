//! `stemma service` on Windows: a per-user Task Scheduler task that starts at log on.
//!
//! Task Scheduler's "restart on failure" only covers a task that cannot *start*, not a program
//! that exits with an error, so it cannot do what launchd's KeepAlive does (bring the server back
//! once the USB drive is plugged in again). The task therefore runs `stemma service run`, a small
//! supervisor in this binary that keeps the agent running, writes its log, keeps the PC awake
//! while serving, and ties the agent to itself so ending the task ends the agent too.
//!
//! Why a task and not a Windows Service: a service runs outside the user's session, so it cannot
//! see the user's drive letters, mapped drives or credentials (BUILD_PLAN Part I2).
//!
//! The task XML and the command-line quoting are plain functions, tested everywhere. Only the
//! calls to `schtasks.exe` and the process handling are Windows-specific.

use super::{Kind, Res, Spec, State};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

/// Task Scheduler folder that holds Stemma's tasks.
pub const FOLDER: &str = "Stemma";

/// How long the supervisor waits before restarting an agent that stopped (launchd's
/// ThrottleInterval in the macOS agent).
pub const RESTART_PAUSE: Duration = Duration::from_secs(30);

/// Windows 11: per-user Task Scheduler tasks.
pub struct TaskScheduler;

impl super::ServiceManager for TaskScheduler {
    fn render(&self, spec: &Spec) -> Res<String> {
        Ok(task_xml(spec, &current_user()?))
    }

    fn install(&self, spec: &Spec, _home: &Path, no_load: bool) -> Res<Vec<String>> {
        let name = install(spec, !no_load)?;
        let mut told = vec![format!(
            "registered Task Scheduler task {name} (runs at every log on)"
        )];
        told.push(if no_load {
            format!("not started; it starts at next log on (or: schtasks /Run /TN {name})")
        } else {
            format!("started. Log: {}", spec.log)
        });
        if spec.hosts_store {
            told.push(
                "While it runs the PC will not go to sleep (pass --no-caffeinate to allow it).\n\
                 It runs only while you are logged on; to serve after a restart, set Windows to sign in \
                 automatically or stay signed in.\n\
                 If the drive is unplugged the server keeps retrying every 30 seconds until it is back."
                    .into(),
            );
        }
        Ok(told)
    }

    fn uninstall(&self, kind: Kind, _home: &Path) -> Res<bool> {
        uninstall(kind)
    }

    fn state(&self, kind: Kind, home: &Path) -> State {
        state(kind, &super::log_path(home, kind))
    }

    fn starts_at_login(&self, kind: Kind, _home: &Path) -> Res<bool> {
        let out = schtasks(&["/Query", "/TN", &task_name(kind), "/XML"])?;
        if !out.status.success() {
            return Err(format!("could not read task {}", task_name(kind)).into());
        }
        // Drop NULs in case the console handed the XML over as UTF-16.
        Ok(task_enabled(
            &String::from_utf8_lossy(&out.stdout).replace('\0', ""),
        ))
    }

    /// A disabled task does not run at log on, and cannot be run by hand either until it is
    /// enabled again; what is running now keeps running.
    fn set_starts_at_login(&self, kind: Kind, _home: &Path, on: bool) -> Res<()> {
        let flag = if on { "/ENABLE" } else { "/DISABLE" };
        check(
            &schtasks(&["/Change", "/TN", &task_name(kind), flag])?,
            "change the task",
        )
    }
}

/// Whether a task's XML (`schtasks /Query /XML`, not localized) says the task is enabled: its
/// `<Settings>` hold `<Enabled>false</Enabled>` when it is not. Triggers have their own
/// `<Enabled>`, which is not this.
fn task_enabled(xml: &str) -> bool {
    let settings = xml
        .split_once("<Settings>")
        .and_then(|(_, rest)| rest.split_once("</Settings>"))
        .map_or("", |(inside, _)| inside);
    !settings.contains("<Enabled>false</Enabled>")
}

pub fn task_name(kind: Kind) -> String {
    format!(r"\{FOLDER}\{}", kind.name())
}

fn xml(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// Quotes one argument the way the Microsoft C runtime (and Rust's `std::env::args`) splits a
/// command line: quotes when needed, backslashes doubled only before a quote.
pub fn quote_arg(a: &str) -> String {
    if !a.is_empty() && !a.contains([' ', '\t', '"']) {
        return a.to_owned();
    }
    let mut out = String::from('"');
    let mut slashes = 0usize;
    for c in a.chars() {
        match c {
            '\\' => slashes += 1,
            '"' => {
                out.extend(std::iter::repeat_n('\\', slashes * 2 + 1));
                out.push('"');
                slashes = 0;
            }
            _ => {
                out.extend(std::iter::repeat_n('\\', slashes));
                out.push(c);
                slashes = 0;
            }
        }
    }
    out.extend(std::iter::repeat_n('\\', slashes * 2));
    out.push('"');
    out
}

/// The supervisor's arguments: `service run <kind> [--keep-awake] --log <file> -- <agent args>`.
pub fn supervisor_args(spec: &Spec) -> Vec<String> {
    let mut args = vec!["service".into(), "run".into(), spec.kind.name().into()];
    if spec.caffeinate {
        args.push("--keep-awake".into());
    }
    args.extend(["--log".into(), spec.log.clone(), "--".into()]);
    args.extend(spec.args.iter().cloned());
    args
}

/// The Task Scheduler definition for `spec`, for `user` (`DOMAIN\name`).
///
/// It runs through `conhost.exe --headless` so no console window opens at log on. No password is
/// stored (`InteractiveToken`: it runs only while the user is logged on), it never times out, it
/// runs on battery, and a second start while one is running is ignored.
pub fn task_xml(spec: &Spec, user: &str) -> String {
    let mut argv = vec!["--headless".to_owned(), quote_arg(&spec.exe)];
    argv.extend(supervisor_args(spec).iter().map(|a| quote_arg(a)));
    let workdir = Path::new(&spec.exe)
        .parent()
        .map(|p| p.display().to_string())
        .unwrap_or_default();
    format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.4" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo>
    <Description>Stemma {name} (installed by `stemma service install {name}`)</Description>
    <URI>{uri}</URI>
  </RegistrationInfo>
  <Triggers>
    <LogonTrigger>
      <Enabled>true</Enabled>
      <UserId>{user}</UserId>
    </LogonTrigger>
  </Triggers>
  <Principals>
    <Principal id="Author">
      <UserId>{user}</UserId>
      <LogonType>InteractiveToken</LogonType>
      <RunLevel>LeastPrivilege</RunLevel>
    </Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <AllowHardTerminate>true</AllowHardTerminate>
    <StartWhenAvailable>true</StartWhenAvailable>
    <RunOnlyIfNetworkAvailable>false</RunOnlyIfNetworkAvailable>
    <IdleSettings>
      <StopOnIdleEnd>false</StopOnIdleEnd>
      <RestartOnIdle>false</RestartOnIdle>
    </IdleSettings>
    <AllowStartOnDemand>true</AllowStartOnDemand>
    <Enabled>true</Enabled>
    <Hidden>false</Hidden>
    <RunOnlyIfIdle>false</RunOnlyIfIdle>
    <WakeToRun>false</WakeToRun>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <Priority>7</Priority>
    <RestartOnFailure>
      <Interval>PT1M</Interval>
      <Count>999</Count>
    </RestartOnFailure>
  </Settings>
  <Actions Context="Author">
    <Exec>
      <Command>conhost.exe</Command>
      <Arguments>{args}</Arguments>
      <WorkingDirectory>{workdir}</WorkingDirectory>
    </Exec>
  </Actions>
</Task>
"#,
        name = spec.kind.name(),
        uri = xml(&task_name(spec.kind)),
        user = xml(user),
        args = xml(&argv.join(" ")),
        workdir = xml(&workdir),
    )
}

/// The account tasks are registered for: `%USERDOMAIN%\%USERNAME%`.
pub fn current_user() -> Res<String> {
    let name = std::env::var("USERNAME").map_err(|_| "USERNAME is not set")?;
    Ok(match std::env::var("USERDOMAIN") {
        Ok(d) if !d.is_empty() => format!(r"{d}\{name}"),
        _ => name,
    })
}

/// Where the supervisor records its process id, so `service status` can tell running from not.
pub fn pid_path(log: &Path, kind: Kind) -> PathBuf {
    log.with_file_name(format!("stemma-{}.pid", kind.name()))
}

fn schtasks(args: &[&str]) -> Res<std::process::Output> {
    if !cfg!(windows) {
        return Err("Task Scheduler is Windows only".into());
    }
    Ok(Command::new("schtasks.exe").args(args).output()?)
}

fn check(out: &std::process::Output, what: &str) -> Res<()> {
    if out.status.success() {
        return Ok(());
    }
    let mut msg = String::from_utf8_lossy(&out.stderr).trim().to_owned();
    if msg.is_empty() {
        msg = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    }
    Err(format!("{what} failed: {msg}").into())
}

/// UTF-16 LE with a byte-order mark: the encoding `schtasks /Create /XML` reads reliably.
fn utf16_file(text: &str) -> Vec<u8> {
    let mut bytes = vec![0xFF, 0xFE];
    for u in text.encode_utf16() {
        bytes.extend(u.to_le_bytes());
    }
    bytes
}

/// Registers (or replaces) the task and, with `start_now`, (re)starts it. Returns the task name.
pub fn install(spec: &Spec, start_now: bool) -> Res<String> {
    let name = task_name(spec.kind);
    if let Some(dir) = Path::new(&spec.log).parent() {
        std::fs::create_dir_all(dir)?;
    }
    let staged = std::env::temp_dir().join(format!(
        "stemma-task-{}-{}.xml",
        spec.kind.name(),
        std::process::id()
    ));
    std::fs::write(&staged, utf16_file(&task_xml(spec, &current_user()?)))?;
    // Replacing a running task: stop the old one first so the new definition is what runs.
    if exists(spec.kind) {
        let _ = schtasks(&["/End", "/TN", &name]);
        wait_stopped(spec.kind)?;
    }
    let created = schtasks(&[
        "/Create",
        "/TN",
        &name,
        "/XML",
        &staged.to_string_lossy(),
        "/F",
    ]);
    let _ = std::fs::remove_file(&staged);
    check(&created?, "registering the task")?;
    if start_now {
        // The old supervisor may take a moment to exit and release the store's lock; the new
        // one simply retries until it can (see `run`).
        check(&schtasks(&["/Run", "/TN", &name])?, "starting the task")?;
    }
    Ok(name)
}

/// Stops and removes the task. Returns false if it was not installed.
pub fn uninstall(kind: Kind) -> Res<bool> {
    let name = task_name(kind);
    if !exists(kind) {
        return Ok(false);
    }
    let _ = schtasks(&["/End", "/TN", &name]);
    check(
        &schtasks(&["/Delete", "/TN", &name, "/F"])?,
        "removing the task",
    )?;
    wait_stopped(kind)?;
    Ok(true)
}

/// Waits (up to 10 s) for the supervisor recorded in the pid file to exit, so a caller that
/// says "stopped" is telling the truth and the store's lock is free again.
fn wait_stopped(kind: Kind) -> Res<()> {
    let log = super::log_path(&super::home_dir()?, kind);
    let Some(pid) = std::fs::read_to_string(pid_path(&log, kind))
        .ok()
        .and_then(|s| s.trim().parse::<u32>().ok())
    else {
        return Ok(());
    };
    for _ in 0..50 {
        if !imp::alive(pid) {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    Err(format!("the task was ended but stemma (pid {pid}) is still running").into())
}

fn exists(kind: Kind) -> bool {
    schtasks(&["/Query", "/TN", &task_name(kind)]).is_ok_and(|o| o.status.success())
}

pub fn state(kind: Kind, log: &Path) -> State {
    if !exists(kind) {
        return State::NotInstalled;
    }
    let pid = std::fs::read_to_string(pid_path(log, kind))
        .ok()
        .and_then(|s| s.trim().parse::<u32>().ok());
    match pid {
        Some(p) if imp::alive(p) => State::Running(Some(p)),
        _ => State::Installed,
    }
}

/// Logs over this size are moved to `<name>.old` when the supervisor starts.
const LOG_ROTATE_BYTES: u64 = 10 << 20;

fn open_log(log: &Path) -> std::io::Result<std::fs::File> {
    if let Some(dir) = log.parent() {
        std::fs::create_dir_all(dir)?;
    }
    if std::fs::metadata(log).is_ok_and(|m| m.len() > LOG_ROTATE_BYTES) {
        let _ = std::fs::rename(log, log.with_extension("log.old"));
    }
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log)
}

/// One supervisor line in the same shape as every other log line (local time, level,
/// `[service]`), so `/check-logs` reads the supervisor and the agent alike.
fn line(level: crate::logging::Level, msg: std::fmt::Arguments) -> String {
    let ts = crate::logging::timestamp(crate::platform::now_secs());
    crate::logging::format_line(&ts, level, "service", msg)
}

/// `stemma service run`: the supervisor the task starts. Runs `stemma <args>` and starts it
/// again (after [`RESTART_PAUSE`]) whenever it stops, e.g. because the data drive is not
/// plugged in yet. Never returns unless it cannot start at all.
pub fn run(kind: Kind, keep_awake: bool, log: &Path, args: &[String]) -> Res<()> {
    use crate::logging::Level;
    use std::io::Write;
    let exe = std::env::current_exe()?;
    let mut out = open_log(log)?;
    std::fs::write(pid_path(log, kind), std::process::id().to_string())?;
    if keep_awake {
        imp::keep_awake();
    }
    let job = imp::Job::new()?;
    // Ending the task (`schtasks /End`, uninstall, Task Scheduler at log off) kills only the
    // task's own process, the headless conhost; it does not take us down with it. So leave when
    // it goes: exiting closes the job, which stops the agent too.
    imp::exit_with_parent();
    loop {
        writeln!(
            out,
            "{}",
            line(
                Level::Info,
                format_args!("starting stemma {}", args.join(" "))
            )
        )?;
        let mut cmd = Command::new(&exe);
        cmd.args(args)
            .env(SUPERVISED_ENV, "1")
            .stdin(std::process::Stdio::null())
            .stdout(out.try_clone()?)
            .stderr(out.try_clone()?);
        imp::no_window(&mut cmd);
        let mut pause = RESTART_PAUSE;
        match cmd.spawn() {
            Ok(mut child) => {
                job.add(&child);
                let status = child.wait()?;
                match after_exit(kind, status.code()) {
                    Next::Stop => {
                        let msg = line(Level::Info, format_args!("tray quit; stopping"));
                        writeln!(out, "{msg}")?;
                        return Ok(());
                    }
                    Next::Now => pause = Duration::ZERO,
                    Next::Later => {}
                }
                let msg = line(
                    Level::Warn,
                    format_args!(
                        "stemma stopped ({status}); starting again in {}s",
                        pause.as_secs()
                    ),
                );
                writeln!(out, "{msg}")?;
            }
            Err(e) => writeln!(
                out,
                "{}",
                line(Level::Error, format_args!("cannot start stemma: {e}"))
            )?,
        }
        std::thread::sleep(pause);
    }
}

/// Set in the agent's environment by the supervisor, so the tray knows a "Restart" will be
/// handled by starting it again.
pub const SUPERVISED_ENV: &str = "STEMMA_SUPERVISED";

#[derive(Debug, PartialEq, Eq)]
enum Next {
    /// Do not start it again (the tray was quit from its menu, like launchd's `SuccessfulExit`).
    Stop,
    /// Start it again right away (the tray's "Restart Stemma").
    Now,
    /// Start it again after [`RESTART_PAUSE`] (a crash, or the store's drive not mounted yet).
    Later,
}

fn after_exit(kind: Kind, code: Option<i32>) -> Next {
    match (kind, code) {
        (Kind::Tray, Some(0)) => Next::Stop,
        (Kind::Tray, Some(c)) if c == crate::tray::RESTART_EXIT_CODE => Next::Now,
        _ => Next::Later,
    }
}

/// Ends an installed task and waits for it to be gone, leaving it registered so it starts again at
/// the next log on ("Quit" in the tray). False when it is not installed.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn stop(kind: Kind) -> Res<bool> {
    if !exists(kind) {
        return Ok(false);
    }
    let _ = schtasks(&["/End", "/TN", &task_name(kind)]);
    wait_stopped(kind)?;
    Ok(true)
}

/// Stops an installed task and starts it again; a task that is not installed is left alone.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn restart(kind: Kind) -> Res<()> {
    if !exists(kind) {
        return Ok(());
    }
    let name = task_name(kind);
    let _ = schtasks(&["/End", "/TN", &name]);
    wait_stopped(kind)?;
    check(&schtasks(&["/Run", "/TN", &name])?, "starting the task")
}

/// Starts `cmd` without a console window of its own (Windows; a no-op elsewhere).
pub fn no_window(cmd: &mut Command) {
    imp::no_window(cmd);
}

#[cfg(windows)]
mod imp {
    /// The size of a Win32 struct, as the API wants it. Every one is far under 4 GiB; if one were
    /// not, the call would refuse the saturated size rather than read past the struct.
    fn size_u32<T>() -> u32 {
        u32::try_from(std::mem::size_of::<T>()).unwrap_or(u32::MAX)
    }

    use std::os::windows::io::AsRawHandle;
    use std::os::windows::process::CommandExt;
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
        SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };
    use windows_sys::Win32::System::Power::{
        SetThreadExecutionState, ES_CONTINUOUS, ES_SYSTEM_REQUIRED,
    };
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, WaitForSingleObject, CREATE_NO_WINDOW, INFINITE,
        PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
    };

    /// A job object that kills every process in it when the supervisor exits, so ending the
    /// task (which kills the supervisor) also stops the server it started.
    pub struct Job(HANDLE);

    impl Job {
        pub fn new() -> std::io::Result<Self> {
            // SAFETY: plain Win32 calls; the handle is owned by `Job` and closed in Drop.
            unsafe {
                let h = CreateJobObjectW(std::ptr::null(), std::ptr::null());
                if h.is_null() {
                    return Err(std::io::Error::last_os_error());
                }
                let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
                info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                let ok = SetInformationJobObject(
                    h,
                    JobObjectExtendedLimitInformation,
                    (&info as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                    size_u32::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>(),
                );
                if ok == 0 {
                    let e = std::io::Error::last_os_error();
                    CloseHandle(h);
                    return Err(e);
                }
                Ok(Job(h))
            }
        }

        pub fn add(&self, child: &std::process::Child) {
            // SAFETY: both handles are valid for the duration of the call.
            unsafe {
                AssignProcessToJobObject(self.0, child.as_raw_handle() as HANDLE);
            }
        }
    }

    impl Drop for Job {
        fn drop(&mut self) {
            // SAFETY: the handle came from CreateJobObjectW and is closed once.
            unsafe {
                CloseHandle(self.0);
            }
        }
    }

    pub fn no_window(cmd: &mut std::process::Command) {
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    /// Keeps the PC from sleeping while this process runs (the Windows `caffeinate -s`).
    pub fn keep_awake() {
        // SAFETY: no pointers involved.
        unsafe {
            SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED);
        }
    }

    /// Exits this process when its parent exits (see `run`). The handle is opened once and
    /// kept, so a recycled process id can't fool it.
    pub fn exit_with_parent() {
        let Some(parent) = parent_pid() else { return };
        // SAFETY: the handle is checked before use and lives for the rest of the process.
        let h = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, parent) };
        if h.is_null() {
            return;
        }
        let h = h as usize; // a plain handle value is fine to move to the thread
        std::thread::spawn(move || {
            // SAFETY: waits on the handle opened above, which is never closed.
            unsafe { WaitForSingleObject(h as HANDLE, INFINITE) };
            std::process::exit(0);
        });
    }

    fn parent_pid() -> Option<u32> {
        use windows_sys::Win32::System::Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
            TH32CS_SNAPPROCESS,
        };
        let me = std::process::id();
        // SAFETY: the snapshot handle is closed before returning; `e` is sized as required.
        unsafe {
            let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            if snap.is_null() || snap == windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE {
                return None;
            }
            let mut e: PROCESSENTRY32W = std::mem::zeroed();
            e.dwSize = size_u32::<PROCESSENTRY32W>();
            let mut found = None;
            let mut ok = Process32FirstW(snap, &mut e);
            while ok != 0 {
                if e.th32ProcessID == me {
                    found = Some(e.th32ParentProcessID);
                    break;
                }
                ok = Process32NextW(snap, &mut e);
            }
            CloseHandle(snap);
            found
        }
    }

    pub fn alive(pid: u32) -> bool {
        const STILL_ACTIVE: u32 = 259;
        // SAFETY: the handle is checked and closed; `code` outlives the call.
        unsafe {
            let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if h.is_null() {
                return false;
            }
            let mut code = 0u32;
            let ok = GetExitCodeProcess(h, &mut code);
            CloseHandle(h);
            ok != 0 && code == STILL_ACTIVE
        }
    }
}

#[cfg(not(windows))]
mod imp {
    pub struct Job;
    impl Job {
        pub fn new() -> std::io::Result<Self> {
            Ok(Job)
        }
        pub fn add(&self, _child: &std::process::Child) {}
    }
    pub fn no_window(_cmd: &mut std::process::Command) {}
    pub fn exit_with_parent() {}
    pub fn keep_awake() {}
    pub fn alive(_pid: u32) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_task_is_enabled_unless_its_settings_say_otherwise() {
        let on = "<Task><Triggers><LogonTrigger><Enabled>false</Enabled></LogonTrigger></Triggers>\
                  <Settings><Hidden>true</Hidden></Settings></Task>";
        assert!(
            super::task_enabled(on),
            "a trigger's Enabled is not the task's"
        );
        let off = "<Task><Settings><Enabled>false</Enabled></Settings></Task>";
        assert!(!super::task_enabled(off));
        assert!(super::task_enabled(
            "<Task><Settings><Enabled>true</Enabled></Settings></Task>"
        ));
    }

    use super::*;

    fn spec(kind: Kind) -> Spec {
        Spec {
            kind,
            exe: r"C:\Program Files\Stemma & Co\stemma.exe".into(),
            args: vec![
                "--data-dir".into(),
                r"E:\My <Drive>\stemma".into(),
                "serve".into(),
            ],
            caffeinate: true,
            hosts_store: true,
            log: r"C:\Users\a\AppData\Local\stemma\logs\stemma-serve.log".into(),
        }
    }

    #[test]
    fn arguments_are_quoted_like_the_c_runtime_splits_them() {
        assert_eq!(quote_arg("serve"), "serve");
        assert_eq!(quote_arg(""), r#""""#);
        assert_eq!(quote_arg(r"C:\My Music\x"), r#""C:\My Music\x""#);
        assert_eq!(quote_arg(r"C:\My Music\"), r#""C:\My Music\\""#);
        assert_eq!(quote_arg(r#"say "hi""#), r#""say \"hi\"""#);
        assert_eq!(quote_arg(r#"a\"b c"#), r#""a\\\"b c""#);
    }

    #[test]
    fn task_runs_the_supervisor_hidden_with_escaped_arguments() {
        let x = task_xml(&spec(Kind::Serve), r"PC\alex");
        assert!(x.contains(r"<URI>\Stemma\serve</URI>"));
        assert!(x.contains("<Command>conhost.exe</Command>"));
        assert!(x.contains(
            r"<Arguments>--headless &quot;C:\Program Files\Stemma &amp; Co\stemma.exe&quot; service run serve --keep-awake --log"
        ));
        assert!(
            x.contains(r"-- --data-dir &quot;E:\My &lt;Drive&gt;\stemma&quot; serve</Arguments>")
        );
        // `Path::parent` only splits on backslashes on Windows, where this task really runs.
        if cfg!(windows) {
            assert!(x.contains(
                r"<WorkingDirectory>C:\Program Files\Stemma &amp; Co</WorkingDirectory>"
            ));
        }
        assert!(x.contains(r"<UserId>PC\alex</UserId>"));
        assert!(x.contains("<LogonType>InteractiveToken</LogonType>"));
        assert!(x.contains("<ExecutionTimeLimit>PT0S</ExecutionTimeLimit>"));
        assert!(x.contains("<DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>"));
    }

    #[test]
    fn keep_awake_only_when_asked() {
        let mut s = spec(Kind::Watch);
        s.caffeinate = false;
        assert!(!supervisor_args(&s).contains(&"--keep-awake".to_owned()));
        assert_eq!(&supervisor_args(&s)[..3], ["service", "run", "watch"]);
    }

    #[test]
    fn a_quit_tray_stays_quit_and_a_restarted_one_comes_back_now() {
        assert_eq!(after_exit(Kind::Tray, Some(0)), Next::Stop);
        assert_eq!(
            after_exit(Kind::Tray, Some(crate::tray::RESTART_EXIT_CODE)),
            Next::Now
        );
        assert_eq!(after_exit(Kind::Tray, Some(1)), Next::Later);
        assert_eq!(after_exit(Kind::Tray, None), Next::Later);
        // The server and watcher always come back after the pause, even after a clean exit.
        assert_eq!(after_exit(Kind::Serve, Some(0)), Next::Later);
        assert_eq!(
            after_exit(Kind::Watch, Some(crate::tray::RESTART_EXIT_CODE)),
            Next::Later
        );
    }

    #[test]
    fn supervisor_lines_look_like_every_other_log_line() {
        let l = line(crate::logging::Level::Warn, format_args!("stemma stopped"));
        let (ts, rest) = l.split_once(' ').unwrap();
        assert!(ts.starts_with("20") && ts.contains('T'), "{l}");
        assert_eq!(rest, "WARN [service] stemma stopped");
    }

    #[test]
    fn the_task_file_is_utf16_with_a_bom() {
        let b = utf16_file("<a/>");
        assert_eq!(&b[..2], &[0xFF, 0xFE]);
        assert_eq!(b.len(), 2 + 4 * 2);
    }

    /// Really registers, starts, queries and removes a task. Run by hand on Windows:
    /// `cargo test -- --ignored scheduler_round_trip`.
    #[cfg(windows)]
    #[test]
    #[ignore]
    fn scheduler_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("stemma-watch.log");
        let s = Spec {
            kind: Kind::Watch,
            exe: std::env::current_exe().unwrap().display().to_string(),
            args: vec!["--help".into()],
            caffeinate: false,
            hosts_store: true,
            log: log.display().to_string(),
        };
        install(&s, false).unwrap();
        assert_eq!(state(Kind::Watch, &log), State::Installed);
        // "Start at login" in the tray: the real `/Query /XML` must read back what `/Change` wrote.
        use super::super::ServiceManager;
        let m = super::TaskScheduler;
        assert!(m.starts_at_login(Kind::Watch, dir.path()).unwrap());
        m.set_starts_at_login(Kind::Watch, dir.path(), false)
            .unwrap();
        assert!(!m.starts_at_login(Kind::Watch, dir.path()).unwrap());
        m.set_starts_at_login(Kind::Watch, dir.path(), true)
            .unwrap();
        assert!(m.starts_at_login(Kind::Watch, dir.path()).unwrap());
        assert!(uninstall(Kind::Watch).unwrap());
        assert!(!uninstall(Kind::Watch).unwrap());
        assert_eq!(state(Kind::Watch, &log), State::NotInstalled);
    }
}
