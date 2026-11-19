//! Tailscale on this computer: is it here and signed in, what is this computer's tailnet name, and
//! putting `tailscale serve` in front of Stemma so devices on the tailnet reach it over HTTPS.
//!
//! Only the `tailscale` command line is used, with fixed arguments (never a shell line). Nothing
//! here installs Tailscale or signs in to it; that is the person's to do.

use serde_json::Value;
use std::path::PathBuf;
use std::process::Command;

/// Points at a `tailscale` program to use instead of looking for one (tests use a stand-in).
pub const TAILSCALE_ENV: &str = "STEMMA_TAILSCALE";

/// Where Tailscale puts its command line when it isn't on `PATH`.
fn known_places() -> Vec<PathBuf> {
    if cfg!(windows) {
        let mut v = Vec::new();
        for var in ["ProgramFiles", "ProgramW6432"] {
            if let Some(p) = std::env::var_os(var) {
                v.push(PathBuf::from(p).join("Tailscale").join("tailscale.exe"));
            }
        }
        v
    } else if cfg!(target_os = "macos") {
        vec![
            PathBuf::from("/Applications/Tailscale.app/Contents/MacOS/Tailscale"),
            PathBuf::from("/opt/homebrew/bin/tailscale"),
            PathBuf::from("/usr/local/bin/tailscale"),
        ]
    } else {
        vec![
            PathBuf::from("/usr/bin/tailscale"),
            PathBuf::from("/usr/local/bin/tailscale"),
        ]
    }
}

/// The `tailscale` program, if this computer has one.
pub fn find() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os(TAILSCALE_ENV).filter(|p| !p.is_empty()) {
        return Some(PathBuf::from(p));
    }
    let name = if cfg!(windows) {
        "tailscale.exe"
    } else {
        "tailscale"
    };
    std::env::var_os("PATH")
        .into_iter()
        .flat_map(|p| std::env::split_paths(&p).collect::<Vec<_>>())
        .map(|d| d.join(name))
        .chain(known_places())
        .find(|p| p.is_file())
}

/// What Tailscale says about this computer.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Status {
    /// Signed in and connected.
    pub running: bool,
    /// This computer's MagicDNS name, without the trailing dot (`scotty.tail1234.ts.net`).
    pub dns_name: Option<String>,
    /// This computer's tailnet addresses.
    pub ips: Vec<String>,
}

impl Status {
    /// The address devices on the tailnet open, once `tailscale serve` is set up.
    pub fn url(&self) -> Option<String> {
        self.dns_name.as_ref().map(|n| format!("https://{n}"))
    }
}

/// Reads `tailscale status --json`.
pub fn parse_status(json: &Value) -> Status {
    let me = &json["Self"];
    Status {
        running: json["BackendState"].as_str() == Some("Running"),
        dns_name: me["DNSName"]
            .as_str()
            .map(|s| s.trim_end_matches('.').to_ascii_lowercase())
            .filter(|s| !s.is_empty()),
        ips: me["TailscaleIPs"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect(),
    }
}

fn run(args: &[&str]) -> Result<String, String> {
    let exe = find().ok_or("Tailscale is not installed on this computer")?;
    let out = Command::new(&exe)
        .args(args)
        .output()
        .map_err(|e| format!("cannot run {}: {e}", exe.display()))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_owned();
        let said = if err.is_empty() {
            String::from_utf8_lossy(&out.stdout).trim().to_owned()
        } else {
            err
        };
        return Err(format!("tailscale {}: {said}", args.join(" ")));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// This computer's Tailscale state. `Err` when Tailscale isn't installed or doesn't answer.
pub fn status() -> Result<Status, String> {
    let text = run(&["status", "--json"])?;
    let json: Value = serde_json::from_str(&text).map_err(|e| format!("tailscale status: {e}"))?;
    Ok(parse_status(&json))
}

/// Whether `tailscale serve` already sends HTTPS on this computer's tailnet name to `port` on
/// loopback, read from `tailscale serve status --json`.
pub fn serves_port(json: &Value, port: u16) -> bool {
    let targets = [
        format!("http://127.0.0.1:{port}"),
        format!("http://localhost:{port}"),
    ];
    json["Web"]
        .as_object()
        .into_iter()
        .flat_map(|w| w.values())
        .filter_map(|site| site["Handlers"].as_object())
        .flat_map(|h| h.values())
        .filter_map(|h| h["Proxy"].as_str())
        .any(|p| targets.iter().any(|t| p.trim_end_matches('/') == t))
}

/// Whether `tailscale serve` sends this computer's tailnet name to `port` now.
pub fn serving(port: u16) -> bool {
    run(&["serve", "status", "--json"])
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .is_some_and(|j| serves_port(&j, port))
}

/// Puts `tailscale serve` in front of Stemma on `port` (HTTPS on this computer's tailnet name,
/// kept across restarts), unless it already is. Returns the tailnet address.
pub fn serve(port: u16) -> Result<String, String> {
    let st = status()?;
    if !st.running {
        return Err("Tailscale is installed but not signed in; open it and sign in first".into());
    }
    let url = st
        .url()
        .ok_or("Tailscale has no name for this computer; turn on MagicDNS in its admin console")?;
    let current = run(&["serve", "status", "--json"])
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .unwrap_or(Value::Null);
    if !serves_port(&current, port) {
        run(&["serve", "--bg", &port.to_string()])?;
    }
    Ok(url)
}

/// Stops `tailscale serve` sending this computer's tailnet name to Stemma.
pub fn unserve() -> Result<(), String> {
    run(&["serve", "--https=443", "off"]).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn status_names_this_computer_on_the_tailnet() {
        let s = parse_status(&json!({
            "BackendState": "Running",
            "Self": { "DNSName": "Scotty.tail1234.ts.net.", "TailscaleIPs": ["100.101.1.2", "fd7a:115c:a1e0::1"] }
        }));
        assert!(s.running);
        assert_eq!(s.url().as_deref(), Some("https://scotty.tail1234.ts.net"));
        assert_eq!(s.ips.len(), 2);
        let off = parse_status(&json!({ "BackendState": "NeedsLogin", "Self": {} }));
        assert!(!off.running);
        assert_eq!(off.url(), None);
    }

    #[test]
    fn serve_status_is_read_for_this_port_only() {
        let st = json!({
            "TCP": { "443": { "HTTPS": true } },
            "Web": { "scotty.tail1234.ts.net:443": { "Handlers": { "/": { "Proxy": "http://127.0.0.1:8080" } } } }
        });
        assert!(serves_port(&st, 8080));
        assert!(!serves_port(&st, 9000));
        assert!(!serves_port(&Value::Null, 8080));
    }
}
