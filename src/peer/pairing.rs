//! The joining side of pairing, shared by `stemma peer add` and the web UI's "Join a node".

use crate::identity::{NodeKey, SignFor, PAIRING_AUDIENCE};
use crate::net::host::{check_transport, parse_server_url};
use crate::net::http::Http;
use crate::repo::{pairing_proof, pairing_secret};
use serde_json::json;

/// The proof, made from the pairing secret, that the answering node really holds the code.
/// A node in the middle of the exchange doesn't, so it can't swap in its own key.
pub fn pairing_mac(secret: &str, answerer_pubkey: &str, joiner_pubkey: &str) -> String {
    let key = blake3::derive_key("stemma pairing v2", secret.as_bytes());
    blake3::keyed_hash(
        &key,
        format!("{answerer_pubkey}\n{joiner_pubkey}").as_bytes(),
    )
    .to_hex()
    .to_string()
}

/// The node that answered a pairing request, once it has proved it holds the code.
#[derive(Debug, PartialEq, Eq)]
pub struct Joined {
    pub pubkey: String,
    /// What it calls itself.
    pub name: String,
    /// The address to reach it at (normalized).
    pub url: String,
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Asks the node at `url` to pair using its one-time `code`. `me` is what it should call us, and
/// `my_url` (optional) is the address it can use to reach us.
/// Stores nothing: the caller records the peer only if this returns `Ok`.
pub fn join(
    key: &NodeKey,
    url: &str,
    code: &str,
    me: &str,
    my_url: Option<&str>,
    insecure: bool,
) -> Result<Joined, String> {
    let server = parse_server_url(url).map_err(|e| e.to_string())?;
    check_transport(&server, insecure).map_err(|e| e.to_string())?;
    let secret = pairing_secret(code.trim());
    let reply = Http::new(&server, None)
        .signed(
            "POST",
            "/api/peer/pair",
            Some(&json!({
                "proof": pairing_proof(&secret, &key.public_hex()),
                "name": me,
                // Where the other node can reach us, if we want it to be able to fetch from or
                // push to us. Without it only this side can start a transfer.
                "url": my_url,
            })),
            &SignFor {
                key,
                to: PAIRING_AUDIENCE,
            },
            now(),
        )
        .map_err(|e| e.to_string())?;
    if !reply.ok() {
        return Err(reply.body["error"]
            .as_str()
            .map_or_else(|| format!("status {}", reply.status), str::to_owned));
    }
    let pubkey = reply.body["pubkey"].as_str().unwrap_or("");
    let name = reply.body["name"].as_str().unwrap_or("");
    let mac = reply.body["mac"].as_str().unwrap_or("");
    // Only a node that knew the code can have made this. If it doesn't match, whatever answered
    // is not the node that made the code, so nothing is stored.
    if mac != pairing_mac(&secret, pubkey, &key.public_hex()) {
        return Err(
            "the other node could not prove it holds the pairing code; not paired \
             (is something in the way of this connection?)"
                .into(),
        );
    }
    Ok(Joined {
        pubkey: pubkey.to_owned(),
        name: name.to_owned(),
        url: server.base.clone(),
    })
}
