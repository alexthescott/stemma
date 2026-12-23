//! Asks paired nodes to end vouched sessions of one of this node's people (docs/sync-model.md).
//! Best effort: a node that is off misses it, and its session still ends within a day.

use crate::identity::signin::HomeUser;
use crate::identity::{NodeKey, PubKey, SignFor};
use crate::net::host::{check_transport, parse_server_url};
use crate::net::http::Http;
use crate::repo::Peer;
use serde_json::json;

pub fn signout(
    key: &NodeKey,
    peer_url: &str,
    peer_key: &PubKey,
    user: HomeUser,
) -> Result<(), String> {
    let server = parse_server_url(peer_url).map_err(|e| e.to_string())?;
    check_transport(&server).map_err(|e| e.to_string())?;
    let reply = Http::new(&server, None)
        .signed(
            "POST",
            "/api/peer/signout",
            Some(&json!({ "user": user })),
            &SignFor { key, to: peer_key },
            crate::platform::now_secs(),
        )
        .map_err(|e| e.to_string())?;
    reply.expect_ok()?;
    Ok(())
}

/// Peers without an address are skipped.
pub fn tell_peers(
    key: &NodeKey,
    peers: &[Peer],
    user: HomeUser,
) -> Vec<(String, Result<(), String>)> {
    peers
        .iter()
        .filter_map(|p| {
            let url = p.url.as_deref()?;
            Some((p.name.clone(), signout(key, url, &p.pubkey, user)))
        })
        .collect()
}
