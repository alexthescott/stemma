//! The sync overview: every linked folder's state against its node, the projects a node shares
//! that this computer is not following, and how this computer is set up. Read-only; this is
//! what the web UI shows and what the hourly check refreshes.

use super::creds::Entry;
use super::flow;
use super::links::{self, Link, Links};
use super::{creds, device, parse_server_url, scope};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

fn folder_json(link: &Link, cfg: &Path) -> Value {
    let base = json!({
        "dir": link.dir,
        "project": link.project,
        "server": link.server,
        "line": link.line,
        "last_synced_at": link.last_synced_at,
    });
    let mut merged_into = Value::Null;
    let (state, detail, mine, behind, conflicts, stash) = match flow::inspect(link, cfg) {
        Ok(i) => {
            merged_into = json!(i.merged_into);
            (
                serde_json::to_value(i.state).unwrap_or(Value::Null),
                i.detail,
                i.mine.len(),
                i.theirs.len(),
                i.plan.as_ref().map_or(0, |p| p.conflicts.len()),
                serde_json::to_value(&i.stash).unwrap_or(Value::Null),
            )
        }
        Err(e) => (json!("error"), Some(e.to_string()), 0, 0, 0, Value::Null),
    };
    let mut v = base;
    v["state"] = state;
    v["detail"] = json!(detail);
    v["mine"] = json!(mine);
    v["behind"] = json!(behind);
    v["conflicts"] = json!(conflicts);
    v["stash"] = stash;
    v["merged_into"] = merged_into;
    v
}

/// Where a project not followed yet would most likely go: a folder already named for it in the
/// usual places (so an empty folder made ahead of time is found), else a new one in `Music` if
/// that exists, else in the home folder.
pub fn suggest_dir(home: &Path, project: &str) -> PathBuf {
    let music = home.join("Music");
    [music.join(project), home.join(project)]
        .into_iter()
        .find(|p| p.is_dir())
        .unwrap_or_else(|| {
            if music.is_dir() {
                music.join(project)
            } else {
                home.join(project)
            }
        })
}

/// Projects the node shares that no folder here follows. `Err` carries why the node could not be asked.
fn not_following(server: &str, entry: &Entry, links: &Links) -> Result<Vec<Value>, String> {
    let home = crate::platform::home_dir();
    let url = parse_server_url(server).map_err(|e| e.to_string())?;
    let reply = super::nodes::http_for(server, entry)
        .and_then(|h| h.get("/api/projects"))
        .map_err(|e| e.to_string())?;
    if !reply.ok() {
        return Err(reply.error_message());
    }
    let followed: BTreeSet<&str> = links
        .links
        .iter()
        .filter(|l| l.server == url.base)
        .map(|l| l.project.as_str())
        .collect();
    Ok(reply.body["projects"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|p| !followed.contains(p.get("name").and_then(Value::as_str).unwrap_or("")))
        .map(|p| {
            json!({
                "server": url.base,
                "project": p["name"],
                "access": p["access"],
                "suggested_dir": suggest_dir(&home, p.get("name").and_then(Value::as_str).unwrap_or("")),
                "lines": p["lines"].as_array().map(|a| a.iter().filter_map(|l| l["name"].as_str()).collect::<Vec<_>>()),
            })
        })
        .collect())
}

/// Builds the whole overview. Slow when many folders need hashing or the node is far away, so
/// callers keep the result and refresh it on request and once an hour.
pub fn build(cfg: &Path, now: u64) -> Value {
    let all = links::load(cfg).unwrap_or_default();
    let folders: Vec<Value> = all.links.iter().map(|l| folder_json(l, cfg)).collect();

    let signed_in = creds::load(cfg).unwrap_or_default();
    let mut remotes = Vec::new();
    let mut shared = Vec::new();
    for (server, entry) in &signed_in.servers {
        let mut remote = json!({
            "server": server,
            "user": entry.user,
            "device": entry.device,
            "scope": scope::load(cfg, server),
            "error": Value::Null,
        });
        match not_following(server, entry, &all) {
            Ok(list) => shared.extend(list),
            Err(e) => remote["error"] = json!(e),
        }
        remotes.push(remote);
    }
    json!({
        "checked_at": now,
        "mode": device::load(cfg),
        "remotes": remotes,
        "folders": folders,
        "not_following": shared,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_install_has_nothing_to_show() {
        let cfg = tempfile::tempdir().unwrap();
        let v = build(cfg.path(), 42);
        assert_eq!(v["checked_at"], 42);
        assert_eq!(v["mode"], "folder");
        assert_eq!(v["folders"], json!([]));
        assert_eq!(v["remotes"], json!([]));
    }

    #[test]
    fn a_missing_folder_shows_up_without_asking_the_node() {
        let cfg = tempfile::tempdir().unwrap();
        let all = Links {
            links: vec![Link {
                dir: "/nowhere/at/all".into(),
                server: "http://127.0.0.1:1".into(),
                project: "p".into(),
                line: "main".into(),
                last_synced: Some("v1".into()),
                last_synced_at: Some(5),
            }],
        };
        links::save(cfg.path(), &all).unwrap();
        let v = build(cfg.path(), 1);
        assert_eq!(v["folders"][0]["state"], "folder_missing");
        assert_eq!(v["folders"][0]["project"], "p");
    }

    #[test]
    fn the_suggested_folder_finds_one_made_ahead_of_time() {
        let home = tempfile::tempdir().unwrap();
        let h = home.path();
        // Nothing yet: a new folder in the home folder.
        assert_eq!(suggest_dir(h, "MP3_Library"), h.join("MP3_Library"));
        // With a Music folder, new projects go there.
        std::fs::create_dir_all(h.join("Music")).unwrap();
        assert_eq!(
            suggest_dir(h, "MP3_Library"),
            h.join("Music").join("MP3_Library")
        );
        // A folder already made for the project wins, wherever it is.
        std::fs::create_dir_all(h.join("MP3_Library")).unwrap();
        assert_eq!(suggest_dir(h, "MP3_Library"), h.join("MP3_Library"));
        std::fs::create_dir_all(h.join("Music").join("MP3_Library")).unwrap();
        assert_eq!(
            suggest_dir(h, "MP3_Library"),
            h.join("Music").join("MP3_Library")
        );
    }
}
