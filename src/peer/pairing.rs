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
    /// What it calls this node.
    pub me: String,
}

/// What the other node should call this one.
#[derive(Clone, Copy, Debug)]
pub enum CallMe<'a> {
    /// The person's own choice: a clash is theirs to settle.
    Exactly(&'a str),
    /// The computer's name, numbered when the other node already knows one called that.
    Like(&'a str),
}

/// How many numbered names are tried before giving up.
const NAME_TRIES: u32 = 20;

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

/// Before a code is spent: refuses a name the person chose for the node at `url` when another
/// node here already has it.
pub fn check_name_free(
    peers: &[(crate::repo::Peer, PubKey)],
    name: &str,
    url: &str,
) -> Result<(), String> {
    let Some((_, holder)) = peers.iter().find(|(p, _)| p.name == name) else {
        return Ok(());
    };
    match announced_key(url) {
        Some(announced) if **holder != *announced => Err(format!(
            "already exists: peer {name:?}. Choose another name for this node here (on the \
             command line: --name). Its code has not been used."
        )),
        _ => Ok(()),
    }
}

/// Stores nothing: the caller records the peer only if this returns `Ok`.
pub fn join(
    key: &NodeKey,
    url: &str,
    code: &str,
    me: CallMe,
    my_url: Option<&str>,
) -> Result<Joined, String> {
    let (name, tries) = match me {
        CallMe::Exactly(n) => (n, 1),
        CallMe::Like(n) => (n, NAME_TRIES),
    };
    // The other node keeps its code when it refuses a name, so asking again is safe.
    for n in 1..=tries {
        let asked = match n {
            1 => name.to_owned(),
            n => crate::repo::numbered_peer_name(name, n),
        };
        if let Some(joined) = join_as(key, url, code, &asked, my_url)? {
            return Ok(joined);
        }
    }
    Err(format!(
        "already exists: peer {name:?} on the other node. Choose what it should call this one \
         (--as <name>) and use the same code again; it has not been used."
    ))
}

/// `None` when the other node already has a node called `me`.
fn join_as(
    key: &NodeKey,
    url: &str,
    code: &str,
    me: &str,
    my_url: Option<&str>,
) -> Result<Option<Joined>, String> {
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
    if reply.status == 409 {
        return Ok(None);
    }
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
    Ok(Some(Joined {
        pubkey,
        name: name.to_owned(),
        url: server.base,
        me: me.to_owned(),
    }))
}
