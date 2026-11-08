//! What this computer follows on each node it is signed in to: every project the node shares
//! (`node`), or only the projects it has been told to bring in (`projects`, the default).
//!
//! Following is always explicit either way: projects that are shared but not brought in are
//! listed as "not following" and nothing is downloaded until the person asks. The scope only
//! decides how that list is presented. It is kept in `scope.toml` in the client config directory.

use super::creds;
use super::error::{ClientError, ClientResult};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

const FILE: &str = "scope.toml";

#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Scope {
    /// Everything the node shares with this person.
    Node,
    /// Only the projects brought in one by one.
    #[default]
    Projects,
}

#[derive(Serialize, Deserialize, Default)]
struct File {
    #[serde(default)]
    servers: BTreeMap<String, Scope>,
}

fn read(dir: &Path) -> File {
    std::fs::read_to_string(dir.join(FILE))
        .ok()
        .and_then(|t| toml::from_str(&t).ok())
        .unwrap_or_default()
}

/// The scope for a server, or `projects` when none was chosen or the file can't be read.
pub fn load(dir: &Path, server: &str) -> Scope {
    read(dir).servers.get(server).copied().unwrap_or_default()
}

pub fn save(dir: &Path, server: &str, scope: Scope) -> ClientResult<()> {
    let mut f = read(dir);
    f.servers.insert(server.to_owned(), scope);
    std::fs::create_dir_all(dir)
        .map_err(|e| ClientError::local("cannot create the config directory", e))?;
    let text = toml::to_string_pretty(&f).map_err(|e| ClientError::Local(e.to_string()))?;
    creds::write_private(dir, FILE, &text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_to_projects_and_is_kept_per_server() {
        let d = tempfile::tempdir().unwrap();
        assert_eq!(load(d.path(), "http://a"), Scope::Projects);
        save(d.path(), "http://a", Scope::Node).unwrap();
        assert_eq!(load(d.path(), "http://a"), Scope::Node);
        assert_eq!(load(d.path(), "http://b"), Scope::Projects);
        save(d.path(), "http://a", Scope::Projects).unwrap();
        assert_eq!(load(d.path(), "http://a"), Scope::Projects);
    }

    #[test]
    fn a_damaged_file_means_projects() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join(FILE), "servers = [[[").unwrap();
        assert_eq!(load(d.path(), "http://a"), Scope::Projects);
    }
}
