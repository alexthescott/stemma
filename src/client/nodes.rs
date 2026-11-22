//! A node is one node, whatever address it was reached at.
//!
//! Sign-ins are kept per address (the one typed at `stemma login` or on the page), but a node can
//! answer at several: a tailnet name, a public name, a LAN address. The node says which key it
//! has and where else it answers, and this module uses that to:
//!
//! - fold two sign-ins to the same node into one, so a node is never listed twice and an old
//!   address doesn't linger after signing in at a new one;
//! - try the node's other addresses when the signed-in one doesn't answer, checking each one is
//!   the same node before the token is sent there.

use super::creds::{self, Credentials, Entry};
use super::error::ClientResult;
use super::links;
use crate::locks::LockOrRecover;
use crate::net::host::{check_transport, parse_server_url, ServerUrl};
use crate::net::http::{probe_node, Http};
use serde_json::Value;
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// How long the address picked for a node is reused before it is checked again.
const PICK_TTL: Duration = Duration::from_secs(60);

fn picked() -> &'static Mutex<HashMap<String, (ServerUrl, Instant)>> {
    static P: OnceLock<Mutex<HashMap<String, (ServerUrl, Instant)>>> = OnceLock::new();
    P.get_or_init(|| Mutex::new(HashMap::new()))
}

/// The node's key and addresses from a reply that describes it (`/api/token-login`, `/api/node`).
pub fn learn_from(entry: &mut Entry, reply: &Value) {
    if let Some(k) = reply.get("node").and_then(Value::as_str) {
        entry.node = Some(k.to_owned());
    }
    if let Some(list) = reply.get("addresses").and_then(Value::as_array) {
        entry.addresses = list
            .iter()
            .filter_map(Value::as_str)
            .filter_map(|a| parse_server_url(a).ok())
            .map(|u| u.base)
            .collect();
    }
}

/// Removes every other sign-in to the node `server` is signed in to, and returns them (their
/// tokens are to be revoked). Links and other records that named them are re-pointed by
/// [`repoint`]. Nothing happens when the node's key isn't known.
pub fn fold_duplicates(creds: &mut Credentials, server: &str) -> Vec<(String, Entry)> {
    let Some(kept) = creds.servers.get(server) else {
        return Vec::new();
    };
    let Some(key) = kept.node.clone() else {
        return Vec::new();
    };
    // A sign-in whose node was never learned (the address did not answer back then) is the same
    // node when this one says it answers there; otherwise it would linger as a dead choice.
    let listed = kept.addresses.clone();
    let same: Vec<String> = creds
        .servers
        .iter()
        .filter(|(s, e)| {
            s.as_str() != server
                && match e.node.as_deref() {
                    Some(k) => k == key.as_str(),
                    None => listed.contains(s),
                }
        })
        .map(|(s, _)| s.clone())
        .collect();
    let mut gone = Vec::new();
    for s in same {
        if let Some(e) = creds.servers.remove(&s) {
            // The old address is still one way to reach the node.
            if let Some(kept) = creds.servers.get_mut(server) {
                if !kept.addresses.contains(&s) {
                    kept.addresses.push(s.clone());
                }
            }
            gone.push((s, e));
        }
    }
    gone
}

/// Folds away sign-ins that are only another address of a node already signed in to: one made
/// before the node said who it is (so it has no key), at an address the node now lists as its own.
/// Without this such a row lingers as a second, dead sign-in. Links that named it follow the node,
/// and the old token is told to stop (best effort, in the background). Does nothing when there is
/// nothing to fold; returns how many sign-ins were folded.
pub fn tidy(cfg: &Path) -> usize {
    let result = (|| -> ClientResult<Vec<(String, String, Entry)>> {
        let mut all = creds::load(cfg)?;
        let mut folded = Vec::new();
        let keepers: Vec<(String, Vec<String>)> = all
            .servers
            .iter()
            .filter(|(_, e)| e.node.is_some())
            .map(|(s, e)| (s.clone(), e.addresses.clone()))
            .collect();
        for (keeper, addresses) in keepers {
            for old in addresses.iter().filter(|a| **a != keeper) {
                if all.servers.get(old).is_some_and(|e| e.node.is_none()) {
                    if let Some(e) = all.servers.remove(old) {
                        folded.push((old.clone(), keeper.clone(), e));
                    }
                }
            }
        }
        if folded.is_empty() {
            return Ok(folded);
        }
        creds::save(cfg, &all)?;
        for (old, keeper, _) in &folded {
            repoint(cfg, std::slice::from_ref(old), keeper)?;
        }
        Ok(folded)
    })();
    match result {
        Ok(folded) => {
            let n = folded.len();
            for (old, keeper, e) in folded {
                log_info!(
                    "nodes",
                    "{old} is another address of {keeper}; one sign-in kept"
                );
                // The same node answers at either address, so its own address ends the token.
                std::thread::spawn(move || {
                    if let Ok(url) = parse_server_url(&keeper) {
                        let _ = Http::new(&url, Some(e.token)).delete("/api/tokens/current");
                    }
                });
            }
            n
        }
        Err(e) => {
            log_warn!("nodes", "could not tidy the sign-ins: {e}");
            0
        }
    }
}

/// Signs this computer out of the node signed in at `server`: forgets the sign-in here first (so it
/// is gone even when the node cannot be reached), then asks the node to end the device's token.
/// Folders that followed the node stay as they are; they just have nothing to sync with until a
/// sign-in is made again. Returns whether the node confirmed ending the token.
pub fn sign_out(cfg: &Path, server: &str) -> ClientResult<bool> {
    let mut all = creds::load(cfg)?;
    let server = signed_in_as(&all, server);
    let Some(entry) = all.servers.remove(&server) else {
        return Err(super::error::ClientError::Refused(format!(
            "this computer is not signed in to {server}"
        )));
    };
    creds::save(cfg, &all)?;
    picked().lock_or_recover().remove(&server);
    if let Some(cache) = creds::cache_dir() {
        super::webcache::Store::new(&cache).purge(&server, &entry.user);
    }
    log_info!("nodes", "signed out of {server}");
    // Whichever address of the node answers can end the token.
    let home = parse_server_url(&server)?;
    let revoked = reachable(&server, &entry)
        .ok()
        .or(Some(home))
        .and_then(|url| {
            Http::new(&url, Some(entry.token))
                .delete("/api/tokens/current")
                .ok()
        })
        .is_some_and(|r| r.ok() || r.status == 401 || r.status == 404);
    Ok(revoked)
}

/// Links that followed a project at one of `old` now name `new`: the same node, the address that
/// is signed in.
pub fn repoint(cfg: &Path, old: &[String], new: &str) -> ClientResult<()> {
    if old.is_empty() {
        return Ok(());
    }
    if links::load(cfg)?
        .links
        .iter()
        .all(|l| !old.contains(&l.server))
    {
        return Ok(());
    }
    links::update(cfg, |all| {
        for l in all.links.iter_mut().filter(|l| old.contains(&l.server)) {
            l.server = new.to_owned();
        }
        Ok(())
    })
}

/// The signed-in address for `server`: itself when signed in there, else the sign-in that lists
/// it as another address of the same node (a page drawn before two sign-ins were folded together
/// still names the old one). Unknown addresses come back unchanged.
pub fn signed_in_as(creds: &Credentials, server: &str) -> String {
    if creds.servers.contains_key(server) {
        return server.to_owned();
    }
    creds
        .servers
        .iter()
        .find(|(_, e)| e.addresses.iter().any(|a| a == server))
        .map(|(s, _)| s.clone())
        .unwrap_or_else(|| server.to_owned())
}

/// The address to reach the node signed in at `server` by, right now.
///
/// The signed-in address is used whenever it answers. When it doesn't, each other address the
/// node gave is asked which node it is, and the first that names the same key is used. With no
/// key known, or none of them the same node, the signed-in address is returned and the caller
/// gets the usual "cannot reach" error from it.
pub fn reachable(server: &str, entry: &Entry) -> ClientResult<ServerUrl> {
    let home = parse_server_url(server)?;
    let (Some(key), false) = (entry.node.as_deref(), entry.addresses.is_empty()) else {
        return Ok(home);
    };
    if let Some((url, at)) = picked().lock_or_recover().get(server) {
        if at.elapsed() < PICK_TTL {
            return Ok(url.clone());
        }
    }
    let answers_as_node = |u: &ServerUrl| matches!(probe_node(u), Some(Some(k)) if k == key);
    let chosen = if probe_node(&home).is_some() {
        home.clone()
    } else {
        entry
            .addresses
            .iter()
            .filter(|a| a.as_str() != home.base)
            .filter_map(|a| parse_server_url(a).ok())
            .filter(|u| check_transport(u, false).is_ok())
            .find(|u| answers_as_node(u))
            .unwrap_or_else(|| home.clone())
    };
    if chosen != home {
        log_info!(
            "nodes",
            "{} does not answer; using {}, the same node",
            home.base,
            chosen.base
        );
    }
    picked()
        .lock_or_recover()
        .insert(server.to_owned(), (chosen.clone(), Instant::now()));
    Ok(chosen)
}

/// A client for the node signed in at `server`, at whichever of its addresses answers.
pub fn http_for(server: &str, entry: &Entry) -> ClientResult<Http> {
    let url = reachable(server, entry)?;
    check_transport(&url, false)?;
    Ok(Http::new(&url, Some(entry.token.clone())))
}

/// For a sign-in made before nodes said who they are: asks the node now and keeps the answer,
/// folding away any other sign-in to the same node. Quiet on failure; it is tried again later.
pub fn fill_in(cfg: &Path, server: &str, http: &Http) {
    let Ok(reply) = http.get("/api/node") else {
        return;
    };
    if !reply.ok() {
        return;
    }
    let result = (|| -> ClientResult<()> {
        let mut all = creds::load(cfg)?;
        let Some(e) = all.servers.get_mut(server) else {
            return Ok(());
        };
        let before = e.clone();
        learn_from(e, &reply.body);
        let gone = fold_duplicates(&mut all, server);
        if all.servers.get(server) == Some(&before) && gone.is_empty() {
            return Ok(());
        }
        creds::save(cfg, &all)?;
        let old: Vec<String> = gone.iter().map(|(s, _)| s.clone()).collect();
        repoint(cfg, &old, server)?;
        for (s, e) in gone {
            revoke(&s, e);
        }
        Ok(())
    })();
    if let Err(e) = result {
        log_warn!("nodes", "could not record which node {server} is: {e}");
    }
}

/// Tells a node, at an old address, to forget a token that is no longer kept. Best effort: the
/// address may well be the one that stopped answering.
pub fn revoke(server: &str, entry: Entry) {
    if let Ok(url) = parse_server_url(server) {
        let _ = Http::new(&url, Some(entry.token)).delete("/api/tokens/current");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn signed(node: Option<&str>) -> Entry {
        Entry {
            user: "alex".into(),
            token: "t".into(),
            device: "pc".into(),
            expires_at: u64::MAX,
            node: node.map(str::to_owned),
            addresses: Vec::new(),
        }
    }

    #[test]
    fn two_addresses_of_one_node_are_one_sign_in() {
        let mut c = Credentials::default();
        c.servers
            .insert("https://mini.tail0.ts.net".into(), signed(Some("aa")));
        c.servers
            .insert("https://node.example.com".into(), signed(Some("aa")));
        c.servers
            .insert("https://other.example.com".into(), signed(Some("bb")));
        let gone = fold_duplicates(&mut c, "https://node.example.com");
        assert_eq!(gone.len(), 1);
        assert_eq!(gone[0].0, "https://mini.tail0.ts.net");
        assert_eq!(
            c.servers.keys().cloned().collect::<Vec<_>>(),
            vec![
                "https://node.example.com".to_owned(),
                "https://other.example.com".to_owned()
            ]
        );
        // The old address is kept as another way to the node.
        assert_eq!(
            c.servers["https://node.example.com"].addresses,
            vec!["https://mini.tail0.ts.net".to_owned()]
        );
    }

    #[test]
    fn an_old_address_from_a_stale_page_means_the_sign_in_that_covers_it() {
        let mut c = Credentials::default();
        c.servers
            .insert("https://mini.tail0.ts.net".into(), signed(Some("aa")));
        c.servers
            .insert("https://node.example.com".into(), signed(Some("aa")));
        fold_duplicates(&mut c, "https://node.example.com");
        assert_eq!(
            signed_in_as(&c, "https://mini.tail0.ts.net"),
            "https://node.example.com"
        );
        assert_eq!(
            signed_in_as(&c, "https://elsewhere.example.com"),
            "https://elsewhere.example.com"
        );
    }

    #[test]
    fn a_dead_sign_in_the_node_lists_as_its_own_address_is_folded_away() {
        let mut c = Credentials::default();
        // Signed in at the tailnet name before it ever answered: no key, no addresses.
        c.servers
            .insert("https://mini.tail0.ts.net".into(), signed(None));
        c.servers
            .insert("https://unlisted.example.com".into(), signed(None));
        let mut kept = signed(Some("aa"));
        kept.addresses = vec![
            "https://node.example.com".into(),
            "https://mini.tail0.ts.net".into(),
        ];
        c.servers.insert("https://node.example.com".into(), kept);
        let gone = fold_duplicates(&mut c, "https://node.example.com");
        assert_eq!(gone.len(), 1);
        assert_eq!(gone[0].0, "https://mini.tail0.ts.net");
        // One the node does not claim is left alone.
        assert!(c.servers.contains_key("https://unlisted.example.com"));
    }

    fn config_with(entries: &[(&str, Entry)]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let mut c = Credentials::default();
        for (s, e) in entries {
            c.servers.insert((*s).to_owned(), e.clone());
        }
        creds::save(dir.path(), &c).unwrap();
        dir
    }

    #[test]
    fn tidy_folds_a_keyless_sign_in_the_node_lists_as_its_own_and_moves_the_links() {
        let mut kept = signed(Some("aa"));
        kept.addresses = vec!["http://127.0.0.1:1".into(), "http://127.0.0.1:2".into()];
        let dir = config_with(&[
            ("http://127.0.0.1:1", kept),
            ("http://127.0.0.1:2", signed(None)),
            ("http://127.0.0.1:3", signed(None)),
        ]);
        links::save(
            dir.path(),
            &links::Links {
                links: vec![links::Link {
                    dir: "/x".into(),
                    server: "http://127.0.0.1:2".into(),
                    project: "p".into(),
                    line: "main".into(),
                    last_synced: None,
                    last_synced_at: None,
                }],
            },
        )
        .unwrap();
        assert_eq!(tidy(dir.path()), 1);
        let after = creds::load(dir.path()).unwrap();
        let names: Vec<_> = after.servers.keys().cloned().collect();
        assert_eq!(names, vec!["http://127.0.0.1:1", "http://127.0.0.1:3"]);
        assert_eq!(
            links::load(dir.path()).unwrap().links[0].server,
            "http://127.0.0.1:1"
        );
        assert_eq!(tidy(dir.path()), 0, "nothing more to fold");
    }

    #[test]
    fn signing_out_forgets_the_sign_in_even_when_the_node_cannot_be_reached() {
        let dir = config_with(&[
            ("http://127.0.0.1:1", signed(Some("aa"))),
            ("http://127.0.0.1:3", signed(None)),
        ]);
        let revoked = sign_out(dir.path(), "http://127.0.0.1:1").unwrap();
        assert!(!revoked, "nothing answered to confirm it");
        let after = creds::load(dir.path()).unwrap();
        assert_eq!(
            after.servers.keys().cloned().collect::<Vec<_>>(),
            vec!["http://127.0.0.1:3"]
        );
        assert!(sign_out(dir.path(), "http://127.0.0.1:1").is_err());
    }

    #[test]
    fn a_node_whose_key_is_unknown_is_never_folded() {
        let mut c = Credentials::default();
        c.servers
            .insert("https://a.example.com".into(), signed(None));
        c.servers
            .insert("https://b.example.com".into(), signed(None));
        assert!(fold_duplicates(&mut c, "https://a.example.com").is_empty());
        assert_eq!(c.servers.len(), 2);
    }

    #[test]
    fn links_to_an_old_address_follow_the_node() {
        let cfg = tempfile::tempdir().unwrap();
        let link = |dir: &str, server: &str| links::Link {
            dir: dir.into(),
            server: server.into(),
            project: "p".into(),
            line: "main".into(),
            last_synced: None,
            last_synced_at: None,
        };
        links::save(
            cfg.path(),
            &links::Links {
                links: vec![
                    link("/a", "https://mini.tail0.ts.net"),
                    link("/b", "https://other.example.com"),
                ],
            },
        )
        .unwrap();
        repoint(
            cfg.path(),
            &["https://mini.tail0.ts.net".to_owned()],
            "https://node.example.com",
        )
        .unwrap();
        let after = links::load(cfg.path()).unwrap();
        assert_eq!(after.links[0].server, "https://node.example.com");
        assert_eq!(after.links[1].server, "https://other.example.com");
    }

    #[test]
    fn a_reply_names_the_node_and_its_usable_addresses() {
        let mut e = signed(None);
        learn_from(
            &mut e,
            &json!({ "node": "aa", "addresses": ["https://node.example.com/", "not a url"] }),
        );
        assert_eq!(e.node.as_deref(), Some("aa"));
        assert_eq!(e.addresses, vec!["https://node.example.com".to_owned()]);
    }

    /// The bug this module fixes: the signed-in address stopped answering (a tailnet name on a
    /// computer that left the tailnet) while the node was still up at another address.
    #[test]
    fn a_node_that_stopped_answering_at_one_address_is_reached_at_another() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let listener = rt
            .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
            .unwrap();
        let alive = format!("http://{}", listener.local_addr().unwrap());
        let app = axum::Router::new().route(
            "/api/instance",
            axum::routing::get(|| async { axum::Json(json!({ "node": "aa" })) }),
        );
        rt.spawn(async move { axum::serve(listener, app).await.unwrap() });

        // Port 9 on loopback: nothing listens, so the connection is refused at once.
        let dead = "http://127.0.0.1:9";
        let mut e = signed(Some("aa"));
        e.addresses = vec![alive.clone()];
        assert_eq!(reachable(dead, &e).unwrap().base, alive);

        // Another node at that address is never used, so the token is never sent to it.
        let mut wrong = signed(Some("bb"));
        wrong.addresses = vec![alive];
        let dead2 = "http://127.0.0.1:7";
        assert_eq!(reachable(dead2, &wrong).unwrap().base, dead2);
    }
}
