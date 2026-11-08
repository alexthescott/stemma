//! This computer's role, chosen once and kept per device (`device.toml` in the client config
//! directory, not in the store):
//!
//! * `folder`: linked folders sync to a server with this computer's own token. No history and
//!   no node identity here.
//! * `node`: this computer runs its own store and key, pairs with peers, and pulls or pushes
//!   whole projects. It may still hold folder links to its own store.
//!
//! A missing or unreadable file means `folder`, so a damaged file never stops the tray.

use super::creds;
use super::error::{ClientError, ClientResult};
use serde::{Deserialize, Serialize};
use std::path::Path;

const FILE: &str = "device.toml";

#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    #[default]
    Folder,
    Node,
}

#[derive(Serialize, Deserialize, Default)]
struct File {
    #[serde(default)]
    mode: Mode,
}

/// The saved mode, or `folder` when there is none or it can't be read.
pub fn load(dir: &Path) -> Mode {
    std::fs::read_to_string(dir.join(FILE))
        .ok()
        .and_then(|text| toml::from_str::<File>(&text).ok())
        .map(|f| f.mode)
        .unwrap_or_default()
}

pub fn save(dir: &Path, mode: Mode) -> ClientResult<()> {
    std::fs::create_dir_all(dir)
        .map_err(|e| ClientError::local("cannot create the config directory", e))?;
    let text =
        toml::to_string_pretty(&File { mode }).map_err(|e| ClientError::Local(e.to_string()))?;
    creds::write_private(dir, FILE, &text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_or_damaged_file_is_folder_mode() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(load(dir.path()), Mode::Folder);
        std::fs::write(dir.path().join(FILE), "mode = [[[").unwrap();
        assert_eq!(load(dir.path()), Mode::Folder);
        std::fs::write(dir.path().join(FILE), "mode = \"banana\"\n").unwrap();
        assert_eq!(load(dir.path()), Mode::Folder);
    }

    #[test]
    fn saved_mode_round_trips_and_overwrites() {
        let dir = tempfile::tempdir().unwrap();
        save(dir.path(), Mode::Node).unwrap();
        assert_eq!(load(dir.path()), Mode::Node);
        save(dir.path(), Mode::Folder).unwrap();
        assert_eq!(load(dir.path()), Mode::Folder);
    }
}
