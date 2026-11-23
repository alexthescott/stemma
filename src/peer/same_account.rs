//! Telling a paired node that the two nodes are one person's (or no longer are). The person's
//! agreement is the home node's signed assertion (`identity::signin`, purpose `same-account`); the
//! visiting node shows it to the home node, which checks it is its own and still fresh before it
//! believes it. Either side can say "other" again, which removes nothing.

use crate::identity::{NodeKey, SignFor};
use crate::net::host::{check_transport, parse_server_url};
use crate::net::http::Http;
use serde_json::{json, Value};

fn send(key: &NodeKey, peer_url: &str, peer_key: &str, body: &Value) -> Result<(), String> {
    let server = parse_server_url(peer_url).map_err(|e| e.to_string())?;
    check_transport(&server, false).map_err(|e| e.to_string())?;
    let reply = Http::new(&server, None)
        .signed(
            "POST",
            "/api/peer/same-account",
            Some(body),
            &SignFor { key, to: peer_key },
            crate::platform::now_secs(),
        )
        .map_err(|e| e.to_string())?;
    if !reply.ok() {
        return Err(reply.error_message());
    }
    Ok(())
}

/// Shows the home node the assertion its person agreed with; it marks the pairing as one person's.
pub fn confirm(
    key: &NodeKey,
    peer_url: &str,
    peer_key: &str,
    assertion: &str,
) -> Result<(), String> {
    send(key, peer_url, peer_key, &json!({ "assertion": assertion }))
}

/// Tells the other node the pairing is a different person's again.
pub fn set_other(key: &NodeKey, peer_url: &str, peer_key: &str) -> Result<(), String> {
    send(key, peer_url, peer_key, &json!({ "kind": "other" }))
}
