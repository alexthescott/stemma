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
//! DNS-rebinding page has its own name too), no proxy header may be present, and a browser
//! `Origin`, when sent, must name loopback too.
//!
//! No header check can catch a proxy on the same machine that is set up to rewrite `Host` to
//! `localhost` and strip everything it adds. That is why changes to this computer also need a
//! fresh passkey made for `localhost` (`session::require_machine_admin`): a browser elsewhere
//! cannot produce one, whatever a proxy does to its requests.

use axum::extract::ConnectInfo;
use axum::http::{header, HeaderMap};
use serde::Serialize;
use std::net::SocketAddr;

/// The host names a browser on this computer reaches loopback by.
const LOOPBACK_NAMES: [&str; 3] = ["127.0.0.1", "localhost", "[::1]"];

/// Headers reverse proxies and tunnels add: the generic ones, then Caddy and nginx, Cloudflare,
/// Akamai/Fastly and Fly. Any of them means the browser is somewhere else. Tailscale's own
/// headers are matched by prefix in `proxied`.
pub(super) const PROXY_HEADERS: [&str; 14] = [
    "forwarded",
    "via",
    "x-forwarded-for",
    "x-forwarded-host",
    "x-forwarded-proto",
    "x-forwarded-port",
    "x-real-ip",
    "x-original-forwarded-for",
    "cf-connecting-ip",
    "cf-ray",
    "cf-visitor",
    "cdn-loop",
    "true-client-ip",
    "fly-client-ip",
];

/// `name` is a loopback name, with a numeric port or none.
fn names_loopback(name: &str) -> bool {
    LOOPBACK_NAMES.iter().any(|n| {
        name == *n
            || name
                .strip_prefix(n)
                .and_then(|rest| rest.strip_prefix(':'))
                .is_some_and(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
    })
}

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
    names_loopback(host_header(headers))
}

fn proxied(headers: &HeaderMap) -> bool {
    PROXY_HEADERS.iter().any(|h| headers.contains_key(*h))
        || headers.keys().any(|k| k.as_str().starts_with("tailscale-"))
}

/// A browser's `Origin`, when it sends one, names loopback. A browser elsewhere keeps its own
/// origin even when a proxy rewrites `Host`; `null` (sandboxed or opaque pages) is not local.
fn origin_is_loopback(headers: &HeaderMap) -> bool {
    let Some(origin) = headers.get(header::ORIGIN) else {
        return true;
    };
    origin
        .to_str()
        .ok()
        .and_then(|o| {
            o.strip_prefix("http://")
                .or_else(|| o.strip_prefix("https://"))
        })
        .is_some_and(names_loopback)
}

/// True only for a browser on this computer talking to this server directly.
pub fn is_local(peer: Option<&ConnectInfo<SocketAddr>>, headers: &HeaderMap) -> bool {
    peer.is_some_and(|p| p.0.ip().is_loopback())
        && host_is_loopback(headers)
        && !proxied(headers)
        && origin_is_loopback(headers)
}

/// Extracts whether the request comes from a browser on this computer (`is_local`).
pub struct Here(pub bool);

impl<S: Send + Sync> axum::extract::FromRequestParts<S> for Here {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(
        parts: &mut axum::http::request::Parts,
        _state: &S,
    ) -> Result<Self, Self::Rejection> {
        Ok(Here(is_local(parts.extensions.get(), &parts.headers)))
    }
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
    /// The node's public key, when this server is a node. A computer that knows a node by
    /// several addresses checks it before sending its token to one of the others.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub node: Option<String>,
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
    fn a_tunnel_or_proxy_on_the_same_computer_is_remote() {
        // cloudflared and Caddy connect over loopback but pass on the public host name...
        let tunnel = headers(&[
            ("host", "node.sndbyte.link"),
            ("cf-connecting-ip", "198.51.100.4"),
        ]);
        assert!(!is_local(Some(&peer(LO)), &tunnel));
        // ...and even when told to send `Host: localhost`, their own headers give them away.
        for h in [
            "cf-ray",
            "cdn-loop",
            "x-forwarded-proto",
            "via",
            "true-client-ip",
        ] {
            let hs = headers(&[("host", "localhost:9000"), (h, "x")]);
            assert!(!is_local(Some(&peer(LO)), &hs), "{h}");
        }
    }

    #[test]
    fn a_browser_elsewhere_keeps_its_origin_through_a_disguising_proxy() {
        // A proxy that rewrites Host and strips its own headers still passes on the browser's
        // Origin, which names the public address.
        for origin in [
            "https://node.sndbyte.link",
            "null",
            "http://localhost.evil.example",
            "http://localhost:9x",
        ] {
            let hs = headers(&[("host", "localhost:9000"), ("origin", origin)]);
            assert!(!is_local(Some(&peer(LO)), &hs), "{origin}");
        }
        let own = headers(&[
            ("host", "localhost:9000"),
            ("origin", "http://localhost:9000"),
        ]);
        assert!(is_local(Some(&peer(LO)), &own));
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
