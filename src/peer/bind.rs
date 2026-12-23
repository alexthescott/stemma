//! Sending this node's key binding to a paired node and taking its binding in return.
//! why: docs/crypto.md, "Node identity and binding"

use crate::identity::{Binding, NodeKey, PubKey, SignFor};
use crate::net::host::{check_transport, parse_server_url};
use crate::net::http::Http;

/// Sends `key`'s binding to the node at `peer_url`, which this node names `to`. Returns the
/// binding it answered with; `None` from a node older than ML-DSA, which has no such route.
pub fn exchange(key: &NodeKey, peer_url: &str, to: &PubKey) -> Result<Option<Binding>, String> {
    let server = parse_server_url(peer_url).map_err(|e| e.to_string())?;
    check_transport(&server).map_err(|e| e.to_string())?;
    let body = serde_json::to_value(key.binding()).map_err(|e| e.to_string())?;
    let reply = Http::new(&server, None)
        .signed(
            "POST",
            "/api/peer/bind",
            Some(&body),
            &SignFor { key, to },
            crate::platform::now_secs(),
        )
        .map_err(|e| e.to_string())?;
    if reply.status == 404 || reply.status == 405 {
        return Ok(None);
    }
    reply.expect_ok()?;
    // A 200 whose binding can't be read is a peer we misunderstand, not one without binding.
    serde_json::from_value(reply.body["binding"].clone())
        .map(Some)
        .map_err(|e| format!("the peer's binding was not understood: {e}"))
}
