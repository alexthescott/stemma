//! The sync overview the web UI shows. Read-only.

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
                i.mine.len() + i.folders_added.len() + i.folders_removed.len(),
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

/// A folder already named for the project in the usual places, else a new one in `Music` if that
/// exists, else in the home folder.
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

fn state_of(e: &super::error::ClientError) -> &'static str {
    use super::error::ClientError;
    match e {
        ClientError::SignIn(_) | ClientError::Server { status: 401, .. } => "sign_in_again",
        e if e.is_unreachable() => "unreachable",
        _ => "error",
    }
}

fn not_following(
    server: &str,
    entry: &Entry,
    links: &Links,
) -> Result<Vec<Value>, (&'static str, String)> {
    let home = crate::platform::home_dir();
    let url = parse_server_url(server).map_err(|e| ("error", e.to_string()))?;
    let reply = super::nodes::http_for(server, entry)
        .and_then(|h| h.get("/api/projects"))
        .map_err(|e| (state_of(&e), e.to_string()))?;
    if !reply.ok() {
        let state = if reply.status == 401 {
            "sign_in_again"
        } else {
            "error"
        };
        return Err((state, reply.error_message()));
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

/// Empty when it can't be read, with a line in the log: the page must not say "nothing here" for
/// a file it could not open without a trace.
pub(crate) fn or_say<T: Default>(read: super::error::ClientResult<T>) -> T {
    read.unwrap_or_else(|e| {
        log_warn_once!("nodes", "this computer's sync settings can't be read: {e}");
        T::default()
    })
}

/// `or_say`, noting the failure for the page as well.
fn or_note<T: Default>(read: super::error::ClientResult<T>, unreadable: &mut Vec<String>) -> T {
    if let Err(e) = &read {
        unreadable.push(e.to_string());
    }
    or_say(read)
}

/// Slow with many folders to hash or a far node: callers keep the result and refresh on request.
pub fn build(cfg: &Path, now: u64) -> Value {
    let mut unreadable = Vec::new();
    let all = or_note(links::load(cfg), &mut unreadable);
    let folders: Vec<Value> = all.links.iter().map(|l| folder_json(l, cfg)).collect();

    super::nodes::tidy(cfg);
    let signed_in = or_note(creds::load(cfg), &mut unreadable);
    let mut remotes = Vec::new();
    let mut shared = Vec::new();
    for (server, entry) in &signed_in.servers {
        let mut remote = json!({
            "server": server,
            "user": entry.user,
            "device": entry.device,
            "scope": scope::load(cfg, server),
            "addresses": entry.addresses.iter().filter(|a| *a != server).collect::<Vec<_>>(),
            "state": "signed_in",
            "error": Value::Null,
        });
        match not_following(server, entry, &all) {
            Ok(list) => shared.extend(list),
            Err((state, e)) => {
                remote["state"] = json!(state);
                remote["error"] = json!(e);
            }
        }
        remotes.push(remote);
    }
    json!({
        "checked_at": now,
        "mode": device::load(cfg),
        "remotes": remotes,
        "folders": folders,
        "not_following": shared,
        "unreadable": unreadable,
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
    fn a_node_that_does_not_answer_is_one_row_marked_unreachable() {
        let cfg = tempfile::tempdir().unwrap();
        let mut c = creds::Credentials::default();
        c.servers.insert(
            "http://127.0.0.1:1".into(),
            Entry {
                user: "alex".into(),
                token: "t".into(),
                device: "pc".into(),
                expires_at: u64::MAX,
                node: None,
                addresses: Vec::new(),
            },
        );
        creds::save(cfg.path(), &c).unwrap();
        let v = build(cfg.path(), 1);
        assert_eq!(v["remotes"].as_array().unwrap().len(), 1);
        assert_eq!(v["remotes"][0]["state"], "unreachable");
        assert!(v["remotes"][0]["error"].is_string());
    }

    #[test]
    fn a_settings_file_that_cannot_be_read_is_named_for_the_page() {
        let cfg = tempfile::tempdir().unwrap();
        assert_eq!(build(cfg.path(), 1)["unreadable"], json!([]));
        std::fs::write(cfg.path().join("links.toml"), b"[ not toml").unwrap();
        let v = build(cfg.path(), 1);
        assert_eq!(v["unreadable"].as_array().unwrap().len(), 1, "{v}");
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
        assert_eq!(suggest_dir(h, "MP3_Library"), h.join("MP3_Library"));
        std::fs::create_dir_all(h.join("Music")).unwrap();
        assert_eq!(
            suggest_dir(h, "MP3_Library"),
            h.join("Music").join("MP3_Library")
        );
        std::fs::create_dir_all(h.join("MP3_Library")).unwrap();
        assert_eq!(suggest_dir(h, "MP3_Library"), h.join("MP3_Library"));
        std::fs::create_dir_all(h.join("Music").join("MP3_Library")).unwrap();
        assert_eq!(
            suggest_dir(h, "MP3_Library"),
            h.join("Music").join("MP3_Library")
        );
    }
}
