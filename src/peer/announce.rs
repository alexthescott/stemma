//! Telling paired nodes where this one can be reached, at start and when its addresses change.
//! why: docs/hosting.md (`POST /api/peer/addresses`).

use crate::identity::{NodeKey, SignFor};
use crate::net::host::{check_transport, parse_server_url};
use crate::net::http::Http;
use crate::net::reach::{reach_of, Reach};
use serde_json::json;

pub const MAX_ADDRESSES: usize = 8;
const MAX_URL: usize = 200;

/// Valid, normalized, in the order given; never loopback (it would lead back to this computer).
pub fn usable(given: &[String]) -> Vec<String> {
    given
        .iter()
        .take(MAX_ADDRESSES)
        .filter(|u| u.len() <= MAX_URL)
        .filter_map(|u| parse_server_url(u).ok())
        .filter(|u| reach_of(&u.host) != Reach::ThisComputer)
        .map(|u| u.base)
        .collect()
}

/// Keeps `current` while it is among `given`, else the first (the peer lists its widest reach
/// first). `None` leaves the record as it is.
pub fn address_to_keep(current: Option<&str>, given: &[String]) -> Option<String> {
    let given = usable(given);
    if current.is_some_and(|c| given.iter().any(|g| g == c)) {
        return None;
    }
    given.into_iter().next()
}

pub fn announce(
    key: &NodeKey,
    peer_url: &str,
    peer_key: &str,
    addresses: &[String],
) -> Result<(), String> {
    let server = parse_server_url(peer_url).map_err(|e| e.to_string())?;
    check_transport(&server).map_err(|e| e.to_string())?;
    let reply = Http::new(&server, None)
        .signed(
            "POST",
            "/api/peer/addresses",
            Some(&json!({ "addresses": addresses })),
            &SignFor { key, to: peer_key },
            crate::platform::now_secs(),
        )
        .map_err(|e| e.to_string())?;
    if !reply.ok() {
        return Err(reply.error_message());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn loopback_and_junk_are_never_recorded() {
        assert_eq!(
            usable(&v(&[
                "http://localhost:8080",
                "http://127.0.0.1:9000",
                "not an address",
                "https://scotty.tail1234.ts.net/",
            ])),
            v(&["https://scotty.tail1234.ts.net"])
        );
    }

    #[test]
    fn a_working_address_on_record_is_kept() {
        let given = v(&["https://node.example.com", "https://scotty.tail1234.ts.net"]);
        assert_eq!(
            address_to_keep(Some("https://scotty.tail1234.ts.net"), &given),
            None
        );
        assert_eq!(
            address_to_keep(Some("https://gone.example.com"), &given).as_deref(),
            Some("https://node.example.com")
        );
        assert_eq!(
            address_to_keep(None, &given).as_deref(),
            Some("https://node.example.com")
        );
        assert_eq!(address_to_keep(None, &[]), None);
    }
}
