//! The command-line client: sign in to a server, keep a per-device API token, and (in later
//! milestones) sync folders with it. Nothing here touches a local object store.

pub mod creds;
pub mod device;
pub mod down;
pub mod flow;
pub mod links;
pub mod localcopy;
pub mod lock;
pub mod mergeapply;
pub mod nodes;
pub mod overview;
pub mod progress;
pub mod reconcile;
mod reply;
pub mod resume;
pub mod scan;
pub mod scope;
pub mod stash;
pub mod status;
pub mod sync;
#[cfg(test)]
mod testkit;
mod upload;
mod voice;
pub mod watch;
pub mod webcache;

pub use crate::net::{error, host, http};
pub use voice::Voice;

pub(crate) use host::parse_server_url;

/// Where the running server leaves its address (with the token) for the tray to open.
pub const URL_FILE: &str = "local-url";
use host::{check_transport, ServerUrl};
use http::{enc, Http};
use serde_json::json;
use std::error::Error;
use std::io::Write;
use std::path::Path;

type CliResult = Result<(), Box<dyn Error>>;

/// What `stemma login` was asked to do.
pub struct LoginRequest {
    pub url: String,
    pub user: Option<String>,
    pub password_stdin: bool,
    pub device: Option<String>,
    pub expires_days: Option<u64>,
}

pub(crate) use crate::platform::now_secs;

/// This computer's name, for the server's list of signed-in devices.
pub(crate) fn default_device_name() -> String {
    let from_command = std::process::Command::new("hostname")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned());
    let name = from_command
        .filter(|n| !n.is_empty())
        .or_else(|| std::env::var("COMPUTERNAME").ok())
        .or_else(|| std::env::var("HOSTNAME").ok())
        .unwrap_or_else(|| std::env::consts::OS.to_owned());
    name.chars()
        .filter(|c| !c.is_control())
        .take(80)
        .collect::<String>()
}

fn read_line_prompt(prompt: &str) -> Result<String, Box<dyn Error>> {
    eprint!("{prompt}");
    std::io::stderr().flush()?;
    Ok(crate::platform::read_stdin_line()?.trim().to_owned())
}

/// Picks the stored server a command refers to: the one named, or the only one there is.
fn pick_server(
    creds: &creds::Credentials,
    named: Option<&str>,
) -> Result<(ServerUrl, creds::Entry), Box<dyn Error>> {
    if let Some(url) = named {
        let server = parse_server_url(url)?;
        let entry = creds.servers.get(&server.base).ok_or_else(|| {
            format!(
                "not signed in to {}; run: stemma login {}",
                server.base, server.base
            )
        })?;
        return Ok((server, entry.clone()));
    }
    match creds.servers.len() {
        0 => Err("not signed in to any server; run: stemma login <address>".into()),
        1 => {
            let (base, entry) = creds.servers.iter().next().expect("one entry");
            Ok((parse_server_url(base)?, entry.clone()))
        }
        _ => {
            let list: Vec<_> = creds.servers.keys().map(String::as_str).collect();
            Err(format!(
                "signed in to several servers ({}); say which one",
                list.join(", ")
            )
            .into())
        }
    }
}

/// The result of a successful sign-in.
pub struct SignedIn {
    pub server: String,
    pub user: String,
    pub role: String,
    pub device: String,
    pub expires_at: u64,
}

/// Signs in with a known name and password and stores the device token. No prompts, so the
/// command line and the local web UI share it.
pub fn login_with(
    url: &str,
    user: &str,
    password: &str,
    device: Option<String>,
    expires_days: Option<u64>,
    dir: &Path,
) -> Result<SignedIn, Box<dyn Error>> {
    let server = parse_server_url(url)?;
    check_transport(&server)?;
    if user.is_empty() {
        return Err("no name given".into());
    }
    let device = device.unwrap_or_else(default_device_name);
    let mut creds = creds::load(dir)?;
    let previous = creds.servers.get(&server.base).cloned();

    let mut body = json!({ "name": user, "password": password, "device": device });
    if let Some(days) = expires_days {
        body["expires_days"] = json!(days);
    }
    let reply = Http::new(&server, None).post_json("/api/token-login", &body)?;
    if !reply.ok() {
        let mut msg = reply.error_message();
        if let (429, Some(wait)) = (reply.status, reply.retry_after) {
            msg = format!("{msg} (retry in {wait}s)");
        }
        return Err(msg.into());
    }
    let field = |k: &str| {
        reply
            .body
            .get(k)
            .and_then(|v| v.as_str())
            .map(str::to_owned)
    };
    let token = field("token").ok_or("the server's reply had no token")?;
    let who = field("user").unwrap_or_else(|| user.to_owned());
    let expires_at = reply
        .body
        .get("expires_at")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0);

    let mut entry = creds::Entry {
        user: who.clone(),
        token,
        device: device.clone(),
        expires_at,
        ..Default::default()
    };
    nodes::learn_from(&mut entry, &reply.body);
    creds.servers.insert(server.base.clone(), entry);
    // Signed in to a node already known at another address: keep one sign-in, at this address.
    let folded = nodes::fold_duplicates(&mut creds, &server.base);
    creds::save(dir, &creds)?;
    let old: Vec<String> = folded.iter().map(|(s, _)| s.clone()).collect();
    nodes::repoint(dir, &old, &server.base)?;

    // Signing in again replaces this device's token; don't leave the old one lingering on the server.
    if let Some(old) = previous {
        let _ = Http::new(&server, Some(old.token)).delete("/api/tokens/current");
    }
    for (s, e) in folded {
        nodes::revoke(&s, e);
    }
    Ok(SignedIn {
        server: server.base,
        user: who,
        role: field("role").unwrap_or_default(),
        device,
        expires_at,
    })
}

pub fn login(req: LoginRequest, dir: &Path) -> CliResult {
    let user = match req.user {
        Some(u) => u,
        None => read_line_prompt("Name: ")?,
    };
    if user.is_empty() {
        return Err("no name given".into());
    }
    let password = if req.password_stdin {
        crate::platform::read_stdin_line()?
    } else {
        rpassword::prompt_password(format!("Password for {user}: "))?
    };
    let s = login_with(
        &req.url,
        &user,
        &password,
        req.device,
        req.expires_days,
        dir,
    )?;
    let days = s.expires_at.saturating_sub(now_secs()) / 86_400;
    println!(
        "Signed in to {} as {}{} on \"{}\". The token expires in about {days} days.",
        s.server,
        s.user,
        if s.role.is_empty() {
            String::new()
        } else {
            format!(" ({})", s.role)
        },
        s.device
    );
    Ok(())
}

pub fn logout(url: Option<&str>, dir: &Path) -> CliResult {
    let mut creds = creds::load(dir)?;
    let (server, entry) = pick_server(&creds, url)?;
    // Forget locally first: even if the server can't be reached, this device is signed out.
    creds.servers.remove(&server.base);
    creds::save(dir, &creds)?;
    if let Some(cache) = creds::cache_dir() {
        webcache::Store::new(&cache).purge(&server.base, &entry.user);
    }
    match Http::new(&server, Some(entry.token)).delete("/api/tokens/current") {
        Ok(r) if r.ok() || r.status == 401 || r.status == 404 => {
            println!("Signed out of {}.", server.base);
        }
        Ok(r) => println!(
            "Signed out locally. The server said: {} (revoke this device from its Devices page).",
            r.error_message()
        ),
        Err(e) => println!(
            "Signed out locally, but could not tell the server ({e}). Revoke this device from its Devices page."
        ),
    }
    Ok(())
}

pub fn whoami(url: Option<&str>, dir: &Path) -> CliResult {
    let creds = creds::load(dir)?;
    let (server, entry) = pick_server(&creds, url)?;
    let reply = nodes::http_for(&server.base, &entry)?.get("/api/me")?;
    if reply.status == 401 {
        return Err(format!(
            "the token for {} is no longer valid (expired or revoked); run: stemma login {}",
            server.base, server.base
        )
        .into());
    }
    if !reply.ok() {
        return Err(reply.error_message().into());
    }
    let name = reply
        .body
        .get("user")
        .and_then(|v| v.as_str())
        .unwrap_or("?");
    let role = reply
        .body
        .get("role")
        .and_then(|v| v.as_str())
        .unwrap_or("?");
    println!("{name} ({role}) at {}", server.base);
    Ok(())
}

/// `stemma projects` (alias `ls`): the projects this account can see on the server.
pub fn list_projects(url: Option<&str>, dir: &Path) -> CliResult {
    let creds = creds::load(dir)?;
    let (server, entry) = pick_server(&creds, url)?;
    let reply = nodes::http_for(&server.base, &entry)?.get("/api/projects")?;
    if reply.status == 401 {
        return Err(not_signed_in_hint(&server).into());
    }
    if !reply.ok() {
        return Err(reply.error_message().into());
    }
    let projects = reply
        .body
        .get("projects")
        .and_then(|v| v.as_array())
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    if projects.is_empty() {
        println!("No projects on {}.", server.base);
        return Ok(());
    }
    for p in projects {
        let name = p.get("name").and_then(|v| v.as_str()).unwrap_or("?");
        let access = p.get("access").and_then(|v| v.as_str()).unwrap_or("?");
        let lines: Vec<&str> = p
            .get("lines")
            .and_then(|v| v.as_array())
            .map(|ls| ls.iter().filter_map(|l| l.get("name")?.as_str()).collect())
            .unwrap_or_default();
        let forked = p
            .get("forked_from")
            .and_then(|f| f.get("project")?.as_str())
            .map(|from| format!("  (forked from {from})"))
            .unwrap_or_default();
        println!("{name}  [{access}]  lines: {}{forked}", lines.join(", "));
    }
    Ok(())
}

/// What `stemma link` was asked to do.
pub struct LinkRequest {
    pub project: String,
    pub dir: std::path::PathBuf,
    pub server: Option<String>,
    pub line: Option<String>,
    pub create: bool,
}

fn not_signed_in_hint(server: &ServerUrl) -> String {
    format!(
        "the token for {} is no longer valid; run: stemma login {}",
        server.base, server.base
    )
}

/// Ties a local folder to a project on a server. Nothing is uploaded until `stemma sync`.
pub fn link(req: LinkRequest, dir: &Path) -> CliResult {
    let creds = creds::load(dir)?;
    let (server, entry) = pick_server(&creds, req.server.as_deref())?;
    let folder = crate::platform::canonicalize(&req.dir)
        .map_err(|e| format!("cannot use {}: {e}", req.dir.display()))?;
    if !folder.is_dir() {
        return Err(format!("{} is not a folder", folder.display()).into());
    }
    let folder_str = folder
        .to_str()
        .ok_or("the folder's path is not valid UTF-8")?
        .to_owned();
    let line = req
        .line
        .unwrap_or_else(|| format!("{}@{}", entry.user, entry.device));
    if line.trim().is_empty() || line.chars().any(char::is_control) {
        return Err("the line name must be non-empty with no control characters".into());
    }

    let http = nodes::http_for(&server.base, &entry)?;
    let url = format!("/api/projects/{}", enc(&req.project));
    let mut detail = http.get(&url)?;
    if detail.status == 401 {
        return Err(not_signed_in_hint(&server).into());
    }
    if detail.status == 404 {
        if !req.create {
            return Err(format!(
                "there is no project {:?} on {} (or you can't see it). Add --create to make it.",
                req.project, server.base
            )
            .into());
        }
        let made = http.post_json("/api/projects", &json!({ "name": req.project }))?;
        if !made.ok() {
            return Err(made.error_message().into());
        }
        println!("Created project {:?} on {}.", req.project, server.base);
        detail = http.get(&url)?;
    }
    if !detail.ok() {
        return Err(detail.error_message().into());
    }
    let access = detail.body["access"].as_str().unwrap_or("");
    if access != "editor" && access != "owner" {
        return Err(format!(
            "you only have view access to {:?}; ask its owner for editor access to sync a folder up",
            req.project
        )
        .into());
    }

    links::update(dir, |all| {
        all.add(links::Link {
            dir: folder_str.clone(),
            server: server.base.clone(),
            project: req.project.clone(),
            line: line.clone(),
            last_synced: None,
            last_synced_at: None,
        })
    })?;
    println!(
        "Linked {folder_str}\n  -> {:?} on {} (line {line:?}).\nRun `stemma sync` to send it up. Nothing on this computer is ever changed or deleted by syncing.",
        req.project, server.base
    );
    Ok(())
}

pub fn list_links(dir: &Path) -> CliResult {
    let all = links::load(dir)?;
    if all.links.is_empty() {
        println!("No folders are linked. Use: stemma link <project> --dir <folder>");
    }
    for l in &all.links {
        let synced = l
            .last_synced
            .as_deref()
            .map_or("never synced".to_owned(), |h| {
                format!("last synced version {}", &h[..h.len().min(12)])
            });
        println!(
            "{}\n  -> {:?} on {} (line {:?}), {synced}",
            l.dir, l.project, l.server, l.line
        );
    }
    Ok(())
}

pub fn unlink(target: &str, dir: &Path) -> CliResult {
    let mut all = links::load(dir)?;
    let hits = all.select(target);
    match hits.len() {
        0 => {
            return Err(format!(
                "no linked folder or project matches {target:?}; see: stemma links"
            )
            .into())
        }
        1 => {}
        _ => {
            let list: Vec<_> = hits.iter().map(|&i| all.links[i].dir.as_str()).collect();
            return Err(format!(
                "{target:?} matches several folders ({}); give the folder path",
                list.join(", ")
            )
            .into());
        }
    }
    // A sync of this folder (usually `stemma watch`) holds its lock; unlinking under it would
    // leave the lock and cache files behind (Windows refuses to delete a locked file).
    let id = links::link_id(&all.links[hits[0]].dir);
    let lock = lock::lock_link(dir, &id, "unlinking").map_err(|e| match e {
        error::ClientError::Busy(_) => {
            "this folder is being synced right now (is `stemma watch` running?); stop it, then unlink"
                .to_owned()
        }
        other => other.to_string(),
    })?;
    let gone = all.links.remove(hits[0]);
    links::update(dir, |now| {
        now.links.retain(|l| l.dir != gone.dir);
        Ok(())
    })?;
    let _ = std::fs::remove_file(dir.join(format!("cache-{id}.json")));
    drop(lock);
    let _ = std::fs::remove_file(dir.join(format!("link-{id}.lock")));
    let _ = std::fs::remove_file(lock::holder_path(dir, &id));
    println!(
        "Unlinked {}. Nothing was deleted: the folder and everything already on the server stay as they are.",
        gone.dir
    );
    Ok(())
}

fn print_report(link: &links::Link, r: &sync::Report) {
    for w in &r.warnings {
        eprintln!("warning: {w}");
    }
    if r.up_to_date {
        println!(
            "Up to date: {} ({} file{}, nothing to send)",
            link.dir,
            r.files,
            if r.files == 1 { "" } else { "s" }
        );
        if r.behind {
            println!(
                "The server has a newer version of {:?} on {}. To bring it here: stemma sync --down {}",
                link.project, r.line, link.dir
            );
        }
    } else {
        println!(
            "Synced {} -> {:?}/{}: {} new, {} changed, {} removed; sent {} file{} ({}), {} already on the server.",
            link.dir,
            link.project,
            r.line,
            r.added,
            r.modified,
            r.removed,
            r.uploaded_files,
            if r.uploaded_files == 1 { "" } else { "s" },
            crate::human::bytes(r.uploaded_bytes),
            crate::human::bytes(r.reused_bytes),
        );
    }
    if r.branched {
        println!(
            "Note: the line had changed on the server since the last sync, so nothing was overwritten. \
             This folder now follows its own line {:?}; merge it from the web UI when you want it in.",
            r.line
        );
    }
}

/// What `stemma sync` does to each folder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SyncMode {
    /// Send the folder's changes up. `force` allows a version that removes most of the files;
    /// `erase_removed` also erases what the sync left out from the server's older versions.
    Up { force: bool, erase_removed: bool },
    /// Bring newer work on the folder's line down, onto a folder with no unsynced changes.
    Down,
    /// Make the folder identical to the server's version, moving what differs into the trash.
    Mirror,
}

impl SyncMode {
    /// The mode the command line's `--down`, `--hard` and `--force` ask for.
    pub fn from_flags(down: bool, hard: bool, force: bool) -> Self {
        match (down, hard) {
            (true, true) => SyncMode::Mirror,
            (true, false) => SyncMode::Down,
            (false, erase_removed) => SyncMode::Up {
                force,
                erase_removed,
            },
        }
    }
}

/// Syncs the named link (folder or project), or every link if none is named. The destructive
/// modes only show what they would do unless `yes` is given.
pub fn sync_links(target: Option<&str>, mode: SyncMode, yes: bool, dir: &Path) -> CliResult {
    let mut all = links::load(dir)?;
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
    let mut failed = 0;
    for &i in &picked {
        if let Err(e) = sync_one(&mut all.links[i], mode, yes, dir) {
            failed += 1;
            eprintln!("error: {}: {e}", all.links[i].dir);
        }
    }
    if failed > 0 {
        return Err(format!("{failed} of {} syncs failed", picked.len()).into());
    }
    Ok(())
}

/// Syncs one link in `mode`, prints what happened, and saves the link's new state.
fn sync_one(link: &mut links::Link, mode: SyncMode, yes: bool, dir: &Path) -> CliResult {
    match mode {
        SyncMode::Mirror => {
            let report = down::mirror_once(
                link,
                dir,
                if yes {
                    down::Mirror::Apply
                } else {
                    down::Mirror::Preview
                },
                Voice::Narrate,
            )?;
            down::print_mirror_report(link, &report);
            links::store_one(dir, link)?;
        }
        SyncMode::Down => {
            let report = down::pull_once(link, dir, Voice::Narrate)?;
            down::print_report(link, &report);
            links::store_one(dir, link)?;
        }
        SyncMode::Up {
            force,
            erase_removed,
        } => {
            let opts = sync::Options {
                force,
                voice: Voice::Narrate,
                progress: None,
            };
            let report = sync::sync_once(link, dir, &opts)?;
            print_report(link, &report);
            links::store_one(dir, link)?;
            if erase_removed && !report.removed_paths.is_empty() {
                println!(
                    "\nThe {} file(s) that sync just left out are still in older versions on the server.",
                    report.removed
                );
                let (http, _, _) = sync::connect(link, dir)?;
                run_purge(&http, &link.project, &report.removed_paths, yes)?;
            }
        }
    }
    Ok(())
}

/// `stemma purge <project> <path>...`: erase files or folders from every version of a project on
/// the server, permanently. Shows what would happen unless `yes` is given.
pub fn purge_history(
    project: &str,
    paths: &[String],
    yes: bool,
    url: Option<&str>,
    dir: &Path,
) -> CliResult {
    let creds = creds::load(dir)?;
    let (server, entry) = pick_server(&creds, url)?;
    let http = nodes::http_for(&server.base, &entry)?;
    run_purge(&http, project, paths, yes)
}

/// Asks the server what a purge would do, prints it, and only performs it when `yes` is set.
fn run_purge(http: &Http, project: &str, paths: &[String], yes: bool) -> CliResult {
    let url = format!("/api/projects/{}/purge", enc(project));
    let reply = http.post_json(&url, &json!({ "paths": paths, "dry_run": true }))?;
    if reply.status == 401 {
        return Err("not signed in; run: stemma login <server>".into());
    }
    if !reply.ok() {
        return Err(reply.error_message().into());
    }
    let plan = &reply.body["plan"];
    let n = |k: &str| plan[k].as_u64().unwrap_or(0);
    if n("files_matched") == 0 {
        println!("Nothing in {project:?}'s history matches those paths. Nothing to erase.");
        return Ok(());
    }
    println!("Erasing from the history of {project:?}:");
    println!(
        "  {} file(s), {} in {} version(s); {} version(s) get new ids; {} line(s) move",
        n("files_matched"),
        crate::human::bytes(n("bytes_matched")),
        n("versions_containing"),
        n("versions_rewritten"),
        n("lines_updated"),
    );
    println!(
        "  frees about {} on the server",
        crate::human::bytes(n("bytes_freed"))
    );
    let names = |k: &str| -> Vec<String> {
        plan[k]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default()
    };
    let live = names("live_in_lines");
    if !live.is_empty() {
        println!(
            "  WARNING: still in the latest version of: {}. They will be erased there too.",
            live.join(", ")
        );
    }
    let projects = names("held_by_projects");
    if n("held_by_other_projects") > 0 {
        println!(
            "  Kept on the server (not touched): other project(s) still hold copies{}",
            if projects.is_empty() {
                String::new()
            } else {
                format!(": {}", projects.join(", "))
            }
        );
    }
    let mirrors = names("held_by_mirror_lines");
    if !mirrors.is_empty() {
        println!(
            "  Kept (mirrored from other nodes, not touched): {}",
            mirrors.join(", ")
        );
    }
    println!("  Other computers or nodes that already copied these files keep their copies.");
    if !yes {
        println!("\ndry run: nothing erased. This can't be undone; add --yes to do it.");
        return Ok(());
    }
    let done = http.post_json(
        &url,
        &json!({ "paths": paths, "dry_run": false, "confirm": project }),
    )?;
    if !done.ok() {
        return Err(done.error_message().into());
    }
    println!(
        "\nErased. Freed {} ({} object(s)).",
        crate::human::bytes(done.body["bytes_freed"].as_u64().unwrap_or(0)),
        done.body["objects_removed"].as_u64().unwrap_or(0)
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::SyncMode;

    #[test]
    fn sync_flags_pick_one_mode() {
        assert_eq!(
            SyncMode::from_flags(false, false, false),
            SyncMode::Up {
                force: false,
                erase_removed: false
            }
        );
        assert_eq!(
            SyncMode::from_flags(false, true, true),
            SyncMode::Up {
                force: true,
                erase_removed: true
            }
        );
        assert_eq!(SyncMode::from_flags(true, false, false), SyncMode::Down);
        assert_eq!(SyncMode::from_flags(true, true, false), SyncMode::Mirror);
    }
}
