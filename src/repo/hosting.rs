//! How this computer takes part, chosen once and remembered in the user config (beside
//! `data_dir`): only syncing folders with a node, or hosting a node; and, for a host, who can
//! reach it.
//!
//! Every reach keeps `stemma serve` on loopback. A tailnet or public address is put in front of it
//! by something else on this computer (`tailscale serve`, a Cloudflare Tunnel, Caddy), so the
//! server never listens on a network interface unless someone asks for that by hand
//! (`--bind ... --allow-remote`).
//!
//! ```toml
//! data_dir = "/Volumes/Stemma/stemma"
//! role = "host"
//!
//! [reach]
//! mode = "tailnet"
//! port = 9000
//! public_url = "https://node.example.com"   # only for mode = "public"
//! ```

use super::datadir::DataDirError;
use serde::{Deserialize, Serialize};
use std::fs;
use std::io;
use std::net::SocketAddr;
use std::path::Path;

/// The port `stemma serve` listens on when nothing else is said.
pub const DEFAULT_PORT: u16 = 8080;

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    /// Real folders for the DAW; the history stays on a node somewhere else.
    Client,
    /// Keeps a store: the full history, other computers sync with it.
    Host,
}

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Role::Client => "client",
            Role::Host => "host",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "client" => Some(Role::Client),
            "host" => Some(Role::Host),
            _ => None,
        }
    }
}

/// Who can reach a node.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum ReachMode {
    /// Only this computer.
    #[default]
    Local,
    /// Devices on the same Tailscale network, through `tailscale serve`.
    Tailnet,
    /// Anyone on the internet, through a tunnel or proxy the person runs.
    Public,
}

impl ReachMode {
    pub fn as_str(self) -> &'static str {
        match self {
            ReachMode::Local => "local",
            ReachMode::Tailnet => "tailnet",
            ReachMode::Public => "public",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "local" => Some(ReachMode::Local),
            "tailnet" => Some(ReachMode::Tailnet),
            "public" => Some(ReachMode::Public),
            _ => None,
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default)]
pub struct Reach {
    #[serde(default)]
    pub mode: ReachMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    /// The public address a tunnel or proxy serves this node at (`mode = "public"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_url: Option<String>,
}

/// What the user config says about this computer's part. A missing `role` is read from whether a
/// store is remembered: a computer that has one hosts it.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Hosting {
    pub role: Option<Role>,
    pub reach: Reach,
    /// Whether the config remembers a store (`data_dir`).
    pub has_store: bool,
}

impl Hosting {
    pub fn role(&self) -> Role {
        self.role.unwrap_or(if self.has_store {
            Role::Host
        } else {
            Role::Client
        })
    }

    pub fn port(&self) -> u16 {
        self.reach.port.unwrap_or(DEFAULT_PORT)
    }

    /// Where `stemma serve` listens: always loopback (see the module notes).
    pub fn bind(&self) -> SocketAddr {
        SocketAddr::from(([127, 0, 0, 1], self.port()))
    }
}

#[derive(Deserialize, Default)]
struct OnDisk {
    role: Option<Role>,
    #[serde(default)]
    reach: Reach,
    data_dir: Option<String>,
}

fn read_table(config: &Path) -> Result<toml::Table, DataDirError> {
    match fs::read_to_string(config) {
        Ok(text) => text
            .parse()
            .map_err(|e| DataDirError::BadConfig(format!("{}: {e}", config.display()))),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(toml::Table::new()),
        Err(e) => Err(e.into()),
    }
}

/// Reads the role and reach from the user config. A missing file is a fresh computer.
pub fn load(config: &Path) -> Result<Hosting, DataDirError> {
    let text = match fs::read_to_string(config) {
        Ok(t) => t,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Hosting::default()),
        Err(e) => return Err(e.into()),
    };
    let d: OnDisk = toml::from_str(&text)
        .map_err(|e| DataDirError::BadConfig(format!("{}: {e}", config.display())))?;
    Ok(Hosting {
        role: d.role,
        reach: d.reach,
        has_store: d.data_dir.is_some_and(|s| !s.is_empty()),
    })
}

/// Writes the role and reach, keeping every other key (`data_dir` above all). Staged beside the
/// file and renamed, so a reader never sees half of it.
pub fn save(config: &Path, role: Option<Role>, reach: &Reach) -> Result<(), DataDirError> {
    let mut table = read_table(config)?;
    match role {
        Some(r) => {
            table.insert("role".into(), toml::Value::String(r.as_str().into()));
        }
        None => {
            table.remove("role");
        }
    }
    let reach_table =
        toml::Value::try_from(reach).map_err(|e| DataDirError::BadConfig(format!("reach: {e}")))?;
    table.insert("reach".into(), reach_table);
    if let Some(parent) = config.parent() {
        fs::create_dir_all(parent)?;
    }
    let staged = config.with_extension("toml.new");
    fs::write(&staged, toml::to_string_pretty(&table).unwrap_or_default())?;
    fs::rename(&staged, config)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fresh_computer_syncs_folders_on_loopback() {
        let d = tempfile::tempdir().unwrap();
        let h = load(&d.path().join("config.toml")).unwrap();
        assert_eq!(h.role(), Role::Client);
        assert_eq!(h.reach.mode, ReachMode::Local);
        assert_eq!(h.bind().to_string(), "127.0.0.1:8080");
    }

    #[test]
    fn a_remembered_store_means_this_computer_hosts_it() {
        let d = tempfile::tempdir().unwrap();
        let config = d.path().join("config.toml");
        fs::write(&config, "data_dir = 'C:\\stemma'\n").unwrap();
        assert_eq!(load(&config).unwrap().role(), Role::Host);
    }

    #[test]
    fn the_choice_is_kept_beside_the_store_and_read_back() {
        let d = tempfile::tempdir().unwrap();
        let config = d.path().join("config.toml");
        fs::write(&config, "data_dir = '/Volumes/Stemma/stemma'\n").unwrap();
        let reach = Reach {
            mode: ReachMode::Tailnet,
            port: Some(9000),
            public_url: None,
        };
        save(&config, Some(Role::Host), &reach).unwrap();
        let h = load(&config).unwrap();
        assert_eq!(h.role, Some(Role::Host));
        assert_eq!(h.reach, reach);
        assert_eq!(h.bind().to_string(), "127.0.0.1:9000");
        // The store is still remembered.
        let text = fs::read_to_string(&config).unwrap();
        assert!(text.contains("/Volumes/Stemma/stemma"), "{text}");
    }
}
