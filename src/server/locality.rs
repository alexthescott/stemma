//! Is this browser on the same computer as the server?
//!
//! The web UI is served in three situations, and the page needs to know which (`/api/instance`):
//!
//! - `host`: a node with a store, opened on the node's own computer. Its admin may manage that
//!   computer's linked folders.
//! - `client`: `stemma serve` with no store (client mode), always on this computer; it proxies a
//!   node and manages this computer's folders.
//! - `remote`: a node opened from somewhere else (a phone, a laptop, `tailscale serve`). There is
//!   no Stemma on that side to sync with, and the node's own folders are not that person's to see.
//!
//! "Local" fails closed: the connection must come from loopback, the `Host` must name loopback
//! (a `tailscale serve` or other proxy on the same machine passes on its own public name, and a
//! DNS-rebinding page has its own name too), and no proxy header may be present.

use axum::extract::ConnectInfo;
use axum::http::{header, HeaderMap};
use serde::Serialize;
use std::net::SocketAddr;

/// The host names a browser on this computer reaches loopback by.
const LOOPBACK_NAMES: [&str; 3] = ["127.0.0.1", "localhost", "[::1]"];

/// Headers a reverse proxy adds. Any of them means the browser is somewhere else.
const PROXY_HEADERS: [&str; 4] = [
    "x-forwarded-for",
    "x-forwarded-host",
    "forwarded",
    "x-real-ip",
];

fn host_header(headers: &HeaderMap) -> &str {
    headers
        .get(header::HOST)
        .and_then(|h| h.to_str().ok())
        .unwrap_or("")
}

/// The `Host` names loopback on exactly this port (client mode, which knows its port).
pub fn host_is_loopback_on(headers: &HeaderMap, port: u16) -> bool {
    let host = host_header(headers);
    LOOPBACK_NAMES.iter().any(|n| host == format!("{n}:{port}"))
}

/// The `Host` names loopback, with any port or none.
fn host_is_loopback(headers: &HeaderMap) -> bool {
    let host = host_header(headers);
    LOOPBACK_NAMES.iter().any(|n| {
        host == *n
            || host
                .strip_prefix(n)
                .and_then(|rest| rest.strip_prefix(':'))
                .is_some_and(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
    })
}

fn proxied(headers: &HeaderMap) -> bool {
    PROXY_HEADERS.iter().any(|h| headers.contains_key(*h))
        || headers.keys().any(|k| k.as_str().starts_with("tailscale-"))
}

/// True only for a browser on this computer talking to this server directly.
pub fn is_local(peer: Option<&ConnectInfo<SocketAddr>>, headers: &HeaderMap) -> bool {
    peer.is_some_and(|p| p.0.ip().is_loopback()) && host_is_loopback(headers) && !proxied(headers)
}

#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Host,
    Client,
    Remote,
}

/// What `/api/instance` answers: which situation the page is in and what it may offer.
#[derive(Serialize, Debug, PartialEq, Eq)]
pub struct Instance {
    pub kind: Kind,
    /// This server has a store of its own (a node).
    pub store: bool,
    /// This computer's linked folders can be managed from this page.
    pub local_folders: bool,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

    fn headers(pairs: &[(&'static str, &str)]) -> HeaderMap {
        let mut h = HeaderMap::new();
        for (k, v) in pairs {
            h.insert(*k, v.parse().unwrap());
        }
        h
    }

    fn peer(ip: IpAddr) -> ConnectInfo<SocketAddr> {
        ConnectInfo(SocketAddr::new(ip, 50000))
    }

    const LO: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);

    #[test]
    fn a_browser_on_this_computer_is_local() {
        for host in [
            "127.0.0.1:9000",
            "localhost:9000",
            "[::1]:9000",
            "localhost",
        ] {
            assert!(
                is_local(Some(&peer(LO)), &headers(&[("host", host)])),
                "{host}"
            );
        }
        let v6 = peer(IpAddr::V6(Ipv6Addr::LOCALHOST));
        assert!(is_local(Some(&v6), &headers(&[("host", "[::1]:9000")])));
    }

    #[test]
    fn tailscale_serve_on_the_same_computer_is_remote() {
        // It connects from loopback, but names the tailnet host and adds its own headers.
        let ts = "alexs-mac-mini.tail8fc87f.ts.net";
        assert!(!is_local(Some(&peer(LO)), &headers(&[("host", ts)])));
        let only_headers = headers(&[
            ("host", "127.0.0.1:9000"),
            ("tailscale-user-login", "someone@example.com"),
        ]);
        assert!(!is_local(Some(&peer(LO)), &only_headers));
    }

    #[test]
    fn any_proxy_header_makes_it_remote() {
        for h in PROXY_HEADERS {
            let hs = headers(&[("host", "localhost:9000"), (h, "203.0.113.5")]);
            assert!(!is_local(Some(&peer(LO)), &hs), "{h}");
        }
    }

    #[test]
    fn another_computer_is_remote_whatever_it_claims() {
        let lan = peer(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 20)));
        assert!(!is_local(
            Some(&lan),
            &headers(&[("host", "localhost:9000")])
        ));
        // No connection info at all: fail closed.
        assert!(!is_local(None, &headers(&[("host", "localhost:9000")])));
    }

    #[test]
    fn look_alike_host_names_are_remote() {
        for host in [
            "localhost.evil.example",
            "127.0.0.1.nip.io",
            "localhost:",
            "localhost:9x",
            "",
        ] {
            assert!(
                !is_local(Some(&peer(LO)), &headers(&[("host", host)])),
                "{host}"
            );
        }
    }

    #[test]
    fn client_mode_wants_its_own_port() {
        assert!(host_is_loopback_on(&headers(&[("host", "localhost:9")]), 9));
        assert!(!host_is_loopback_on(
            &headers(&[("host", "localhost:80")]),
            9
        ));
        assert!(!host_is_loopback_on(
            &headers(&[("host", "evil.example")]),
            9
        ));
    }
}
