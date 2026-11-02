//! The command-line client: sign in to a server, keep a per-device API token, and (in later
//! milestones) sync folders with it. Nothing here touches a local object store.

pub mod creds;
pub mod host;
pub mod http;

use host::{check_transport, parse_server_url, ServerUrl};
use http::Http;
use serde_json::json;
use std::error::Error;
use std::io::{BufRead, Write};
use std::path::Path;

type CliResult = Result<(), Box<dyn Error>>;

/// What `stemma login` was asked to do.
pub struct LoginRequest {
    pub url: String,
    pub user: Option<String>,
    pub password_stdin: bool,
    pub device: Option<String>,
    pub expires_days: Option<u64>,
    pub insecure: bool,
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// This computer's name, for the server's list of signed-in devices.
fn default_device_name() -> String {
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
    let mut line = String::new();
    std::io::stdin().lock().read_line(&mut line)?;
    Ok(line.trim().to_owned())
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

pub fn login(req: LoginRequest, dir: &Path) -> CliResult {
    let server = parse_server_url(&req.url)?;
    check_transport(&server, req.insecure)?;

    let user = match req.user {
        Some(u) => u,
        None => read_line_prompt("Name: ")?,
    };
    if user.is_empty() {
        return Err("no name given".into());
    }
    let password = if req.password_stdin {
        let mut line = String::new();
        std::io::stdin().lock().read_line(&mut line)?;
        line.trim_end_matches(['\r', '\n']).to_owned()
    } else {
        rpassword::prompt_password(format!("Password for {user}: "))?
    };

    let device = req.device.unwrap_or_else(default_device_name);
    let mut creds = creds::load(dir)?;
    let previous = creds.servers.get(&server.base).cloned();

    let mut body = json!({ "name": user, "password": password, "device": device });
    if let Some(days) = req.expires_days {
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
    let who = field("user").unwrap_or(user);
    let role = field("role").unwrap_or_default();
    let expires_at = reply
        .body
        .get("expires_at")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);

    creds.servers.insert(
        server.base.clone(),
        creds::Entry {
            user: who.clone(),
            token: token.clone(),
            device: device.clone(),
            expires_at,
        },
    );
    creds::save(dir, &creds)?;

    // Signing in again replaces this device's token; don't leave the old one lingering on the server.
    if let Some(old) = previous {
        let _ = Http::new(&server, Some(old.token)).delete("/api/tokens/current");
    }

    let days = expires_at.saturating_sub(now_secs()) / 86_400;
    println!(
        "Signed in to {} as {who}{} on \"{device}\". The token expires in about {days} days.",
        server.base,
        if role.is_empty() {
            String::new()
        } else {
            format!(" ({role})")
        }
    );
    Ok(())
}

pub fn logout(url: Option<&str>, dir: &Path) -> CliResult {
    let mut creds = creds::load(dir)?;
    let (server, entry) = pick_server(&creds, url)?;
    // Forget locally first: even if the server can't be reached, this device is signed out.
    creds.servers.remove(&server.base);
    creds::save(dir, &creds)?;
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
    let reply = Http::new(&server, Some(entry.token)).get("/api/me")?;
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
