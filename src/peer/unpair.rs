//! Tells a node it was unpaired, so it drops its side too (docs/people-and-nodes.md, rule 7).
//! Best effort: a node that is off keeps a pairing whose every request is now refused.

use crate::identity::{NodeKey, SignFor};
use crate::net::host::{check_transport, parse_server_url};
use crate::net::http::Http;
use crate::repo::Peer;
use serde_json::json;

/// `Ok(false)` when the peer has no address to tell.
pub fn tell(key: &NodeKey, peer: &Peer) -> Result<bool, String> {
    let Some(url) = peer.url.as_deref() else {
        return Ok(false);
    };
    let server = parse_server_url(url).map_err(|e| e.to_string())?;
    check_transport(&server).map_err(|e| e.to_string())?;
    Http::new(&server, None)
        .signed(
            "POST",
            "/api/peer/unpaired",
            Some(&json!({})),
            &SignFor {
                key,
                to: &peer.pubkey,
            },
            crate::platform::now_secs(),
        )
        .map_err(|e| e.to_string())?
        .expect_ok()?;
    Ok(true)
}
