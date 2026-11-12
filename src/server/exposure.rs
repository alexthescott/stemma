//! Which addresses this node answers at, and what the proxy in front of it may tell us.
//!
//! Stemma never terminates TLS itself. A node is reached in one of three ways, and the same rules
//! cover all of them without knowing which proxy is in use:
//!
//! - on this computer or the home network (`http://localhost:9000`, `http://mac-mini.local:9000`,
//!   `http://192.168.1.20:9000`): plain HTTP is fine, nothing leaves the network;
//! - through a tailnet (`tailscale serve`), which adds HTTPS;
//! - at a public address (Cloudflare Tunnel, or Caddy behind a forwarded port), which adds HTTPS.
//!
//! With no `public_urls` configured every host name is answered, as before. Once any is listed:
//!
//! - a request must name a listed address, a passkey origin, loopback, a private or tailnet IP
//!   address, or a `.local` name; anything else (a DNS-rebinding page, someone else's domain
//!   pointed at this machine, a public IP address) is refused;
//! - a request for a listed address must have reached the proxy over HTTPS; a page load is sent to
//!   the HTTPS address, anything else is refused. This catches a port forwarded straight to
//!   Stemma, which would otherwise serve the public name over plain HTTP.

use super::error::ApiError;
use super::state::AppState;
use axum::extract::{Request, State};
use axum::http::{header, HeaderMap, HeaderName, Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Redirect, Response};
use std::net::IpAddr;

#[derive(Debug, Default, Clone)]
pub struct Exposure {
    /// Lower-case `host[:port]` of each public address, with `:443` dropped.
    public: Vec<String>,
    /// Other HTTPS hosts the owner configured (passkey origins); answered, but not forced.
    also: Vec<String>,
    /// Where the proxy on this computer writes the visitor's address.
    client_ip_header: Option<HeaderName>,
}

/// `https://host[:port]` with nothing after it but an optional `/`, as a normalized authority.
fn https_authority(url: &str) -> Result<String, String> {
    let rest = url
        .strip_prefix("https://")
        .ok_or_else(|| format!("{url:?} must start with https://"))?;
    let rest = rest.strip_suffix('/').unwrap_or(rest);
    let (host, port) = match rest.rsplit_once(':') {
        Some((h, p)) => (h, Some(p)),
        None => (rest, None),
    };
    let host_ok = !host.is_empty()
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-');
    let port_ok = port.is_none_or(|p| !p.is_empty() && p.parse::<u16>().is_ok());
    if !host_ok || !port_ok {
        return Err(format!(
            "{url:?} must be just https:// and a host name, with no path"
        ));
    }
    Ok(normalize(rest))
}

/// Lower case, without the default HTTPS port.
fn normalize(authority: &str) -> String {
    let a = authority.to_ascii_lowercase();
    a.strip_suffix(":443").map(str::to_owned).unwrap_or(a)
}

/// The host part of a `Host` value, without port or IPv6 brackets.
fn host_name(authority: &str) -> &str {
    if let Some(v6) = authority.strip_prefix('[') {
        return v6.split(']').next().unwrap_or("");
    }
    authority.split(':').next().unwrap_or("")
}

/// An address that can only be reached from this computer, the home network or a tailnet.
fn ip_is_nearby(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let [a, b, ..] = v4.octets();
            v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                // Tailscale's CGNAT range, 100.64.0.0/10.
                || (a == 100 && (64..128).contains(&b))
        }
        IpAddr::V6(v6) => {
            let first = v6.segments()[0];
            v6.is_loopback()
                || (first & 0xfe00) == 0xfc00 // unique local, incl. Tailscale's fd7a:115c:a1e0::/48
                || (first & 0xffc0) == 0xfe80 // link local
        }
    }
}

impl Exposure {
    pub fn from_config(
        public_urls: &[String],
        passkey_origins: &[String],
        client_ip_header: Option<&str>,
    ) -> Result<Self, String> {
        let public = public_urls
            .iter()
            .map(|u| https_authority(u).map_err(|e| format!("public_urls: {e}")))
            .collect::<Result<Vec<_>, _>>()?;
        let also = passkey_origins
            .iter()
            .filter_map(|o| https_authority(o).ok())
            .collect();
        let client_ip_header = client_ip_header
            .filter(|h| !h.trim().is_empty())
            .map(|h| {
                HeaderName::from_bytes(h.trim().to_ascii_lowercase().as_bytes())
                    .map_err(|_| format!("client_ip_header: {h:?} is not a header name"))
            })
            .transpose()?;
        Ok(Self {
            public,
            also,
            client_ip_header,
        })
    }

    /// Whether this node answers a request naming `host`.
    pub fn host_allowed(&self, host: &str) -> bool {
        if self.public.is_empty() {
            return true;
        }
        let host = normalize(host);
        if self.public.contains(&host) || self.also.contains(&host) {
            return true;
        }
        let name = host_name(&host);
        name == "localhost"
            || name.ends_with(".local")
            || name.parse::<IpAddr>().is_ok_and(ip_is_nearby)
    }

    /// `host` is one of the public addresses, which are only ever served over HTTPS.
    pub fn is_public(&self, host: &str) -> bool {
        self.public.contains(&normalize(host))
    }

    /// The visitor's address as the proxy on this computer reported it.
    pub fn client_ip(&self, headers: &HeaderMap, peer_is_loopback: bool) -> Option<IpAddr> {
        let name = self.client_ip_header.as_ref()?;
        if !peer_is_loopback {
            return None;
        }
        headers.get(name)?.to_str().ok()?.trim().parse().ok()
    }
}

fn host_of(headers: &HeaderMap) -> &str {
    headers
        .get(header::HOST)
        .and_then(|h| h.to_str().ok())
        .unwrap_or("")
}

/// Refuses hosts this node does not answer to, and plain-HTTP requests for a public address.
pub async fn guard(State(state): State<AppState>, req: Request, next: Next) -> Response {
    let exposure = state.exposure();
    let host = host_of(req.headers());
    if !exposure.host_allowed(host) {
        return ApiError::new(
            StatusCode::MISDIRECTED_REQUEST,
            "this node does not answer at that address",
        )
        .into_response();
    }
    if exposure.is_public(host) && !super::session::is_https(req.headers(), false) {
        if matches!(*req.method(), Method::GET | Method::HEAD) {
            let path = req
                .uri()
                .path_and_query()
                .map_or("/", |p| p.as_str())
                .to_owned();
            return Redirect::permanent(&format!("https://{host}{path}")).into_response();
        }
        return ApiError::new(StatusCode::FORBIDDEN, "use the https:// address").into_response();
    }
    next.run(req).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn exp(public: &[&str]) -> Exposure {
        let urls: Vec<String> = public.iter().map(|s| (*s).to_owned()).collect();
        Exposure::from_config(&urls, &[], None).unwrap()
    }

    #[test]
    fn public_urls_must_be_plain_https_addresses() {
        for bad in [
            "http://node.sndbyte.link",
            "node.sndbyte.link",
            "https://node.sndbyte.link/path",
            "https://user@node.sndbyte.link",
            "https://node.sndbyte.link:99999",
            "https://",
        ] {
            assert!(
                Exposure::from_config(&[bad.to_owned()], &[], None).is_err(),
                "{bad}"
            );
        }
        for good in [
            "https://node.sndbyte.link",
            "https://node.sndbyte.link/",
            "https://Mac-Mini.tail1234.ts.net:8443",
        ] {
            assert!(
                Exposure::from_config(&[good.to_owned()], &[], None).is_ok(),
                "{good}"
            );
        }
    }

    #[test]
    fn with_nothing_configured_every_host_is_answered() {
        let e = exp(&[]);
        assert!(e.host_allowed("evil.example") && !e.is_public("evil.example"));
    }

    #[test]
    fn a_public_node_answers_its_names_and_the_home_network_only() {
        let e = exp(&["https://node.sndbyte.link"]);
        for ok in [
            "node.sndbyte.link",
            "NODE.sndbyte.link:443",
            "localhost:9000",
            "127.0.0.1:9000",
            "[::1]:9000",
            "192.168.1.20:9000",
            "10.0.0.5",
            "100.101.102.103:9000",
            "[fd7a:115c:a1e0::1]:9000",
            "mac-mini.local:9000",
        ] {
            assert!(e.host_allowed(ok), "{ok}");
        }
        for refused in [
            "evil.example",
            "sndbyte.link",
            "node.sndbyte.link.evil.example",
            "203.0.113.7:9000",
            "[2001:db8::1]:9000",
            "localhost.evil.example",
            "",
        ] {
            assert!(!e.host_allowed(refused), "{refused}");
        }
    }

    #[test]
    fn passkey_origins_are_answered_but_only_public_urls_are_forced_to_https() {
        let e = Exposure::from_config(
            &["https://node.sndbyte.link".to_owned()],
            &["https://mac-mini.tail1234.ts.net".to_owned()],
            None,
        )
        .unwrap();
        assert!(e.host_allowed("mac-mini.tail1234.ts.net"));
        assert!(!e.is_public("mac-mini.tail1234.ts.net"));
        assert!(e.is_public("node.sndbyte.link"));
    }

    #[test]
    fn the_client_ip_header_is_believed_only_from_this_computer() {
        let e = Exposure::from_config(&[], &[], Some("CF-Connecting-IP")).unwrap();
        let mut h = HeaderMap::new();
        h.insert("cf-connecting-ip", "198.51.100.4".parse().unwrap());
        assert_eq!(e.client_ip(&h, true), Some("198.51.100.4".parse().unwrap()));
        assert_eq!(e.client_ip(&h, false), None);
        h.insert("cf-connecting-ip", "not an address".parse().unwrap());
        assert_eq!(e.client_ip(&h, true), None);
        assert!(Exposure::from_config(&[], &[], Some("bad header")).is_err());
    }
}
