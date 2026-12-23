//! The joining side of pairing, shared by `stemma peer add` and the web UI's "Join a node".

use crate::identity::{NodeKey, PubKey, SignFor, PAIRING_AUDIENCE};
use crate::net::host::{check_transport, parse_server_url};
use crate::net::http::Http;
use crate::repo::{pairing_proof, pairing_secret};
use serde_json::json;

/// The proof, made from the pairing secret, that the answering node really holds the code.
/// A node in the middle of the exchange doesn't, so it can't swap in its own key.
pub fn pairing_mac(secret: &str, answerer_pubkey: &PubKey, joiner_pubkey: &PubKey) -> String {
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
    pub pubkey: PubKey,
    pub name: String,
    /// Normalized.
    pub url: String,
}

use crate::platform::now_secs as now;

/// The key the node at `url` announces to anyone (`GET /api/instance`). `None` when it can't be
/// read: an older node, or one that can't be reached, where the real request then says why.
pub fn announced_key(url: &str) -> Option<String> {
    let server = parse_server_url(url).ok()?;
    let reply = Http::new(&server, None).get("/api/instance").ok()?;
    reply.body["node"]
        .as_str()
        .filter(|k| !k.is_empty())
        .map(str::to_owned)
}

/// A paired node whose address now answers with another key: it was reset, restored without its
/// key, or the address belongs to another node now. `pinned` is the key kept at pairing.
pub fn key_changed(name: &str, url: &str, pinned: &str, announced: &str) -> String {
    format!(
        "{name:?} at {url} now answers with a different key than when you paired \
         (fingerprint was {}, now {}). It was reset or restored without its key, or that \
         address belongs to another node now. If you expect this, remove the old pairing \
         (stemma peer remove {name}) and pair again.",
        crate::identity::fingerprint(pinned),
        crate::identity::fingerprint(announced),
    )
}

/// Before a code is spent: refuses when a node already paired at `url` now announces another
/// key, so the person learns why instead of ending with a pairing on one side only.
pub fn check_not_replaced(peers: &[(crate::repo::Peer, PubKey)], url: &str) -> Result<(), String> {
    let Ok(server) = parse_server_url(url) else {
        return Ok(());
    };
    let Some(announced) = announced_key(url) else {
        return Ok(());
    };
    for (p, pinned) in peers {
        if p.url.as_deref() == Some(server.base.as_str()) && **pinned != *announced {
            if peers.iter().any(|(_, k)| **k == *announced) {
                return Ok(());
            }
            return Err(key_changed(&p.name, &server.base, pinned, &announced));
        }
    }
    Ok(())
}

/// `me` is what the other node should call us. Stores nothing: the caller records the peer
/// only if this returns `Ok`.
pub fn join(
    key: &NodeKey,
    url: &str,
    code: &str,
    me: &str,
    my_url: Option<&str>,
) -> Result<Joined, String> {
    let server = parse_server_url(url).map_err(|e| e.to_string())?;
    check_transport(&server).map_err(|e| e.to_string())?;
    let secret = pairing_secret(code.trim());
    let reply = Http::new(&server, None)
        .signed(
            "POST",
            "/api/peer/pair",
            Some(&json!({
                "proof": pairing_proof(&secret, &key.public_key()),
                "name": me,
                // Without it only this side can start a transfer.
                "url": my_url,
            })),
            &SignFor {
                key,
                to: PAIRING_AUDIENCE,
            },
            now(),
        )
        .map_err(|e| e.to_string())?;
    reply.expect_ok()?;
    let pubkey = PubKey::parse(reply.body["pubkey"].as_str().unwrap_or("")).ok();
    let name = reply.body["name"].as_str().unwrap_or("");
    let mac = reply.body["mac"].as_str().unwrap_or("");
    // Only a node that knew the code can make this; on a mismatch nothing is stored.
    let proven = pubkey.filter(|k| mac == pairing_mac(&secret, k, &key.public_key()));
    let Some(pubkey) = proven else {
        return Err(
            "the other node could not prove it holds the pairing code; not paired \
             (is something in the way of this connection?)"
                .into(),
        );
    };
    Ok(Joined {
        pubkey,
        name: name.to_owned(),
        url: server.base,
    })
}
