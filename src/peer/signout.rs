//! Telling paired nodes that one of this node's people must sign in again: their password changed
//! or their account is gone. A node that let this one vouch for them ends their sessions there at
//! once, instead of when the day-long session runs out. Best effort: a node that is off misses
//! it, and the session it holds still ends within a day.

use crate::identity::{NodeKey, SignFor};
use crate::net::host::{check_transport, parse_server_url};
use crate::net::http::Http;
use crate::repo::Peer;
use serde_json::json;

/// Tells the peer at `peer_url` (key `peer_key`) to sign out this node's account `user`.
pub fn signout(key: &NodeKey, peer_url: &str, peer_key: &str, user: i64) -> Result<(), String> {
    let server = parse_server_url(peer_url).map_err(|e| e.to_string())?;
    check_transport(&server, false).map_err(|e| e.to_string())?;
    let reply = Http::new(&server, None)
        .signed(
            "POST",
            "/api/peer/signout",
            Some(&json!({ "user": user })),
            &SignFor { key, to: peer_key },
            crate::platform::now_secs(),
        )
        .map_err(|e| e.to_string())?;
    if !reply.ok() {
        return Err(reply.error_message());
    }
    Ok(())
}

/// Tells every peer with an address. Returns each peer's name and how it went.
pub fn tell_peers(key: &NodeKey, peers: &[Peer], user: i64) -> Vec<(String, Result<(), String>)> {
    peers
        .iter()
        .filter_map(|p| {
            let url = p.url.as_deref()?;
            Some((p.name.clone(), signout(key, url, &p.pubkey, user)))
        })
        .collect()
}
