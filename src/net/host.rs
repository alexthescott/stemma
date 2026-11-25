//! Parsing server addresses and deciding whether plain HTTP is acceptable for them.
//!
//! The client sends a password once and then a long-lived token with every request, so it
//! refuses plain `http://` to a host that is on the public internet. Private networks (your
//! LAN, loopback, Tailscale) are fine: nothing crosses the open internet in cleartext there.

use super::error::{ClientError, ClientResult};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

/// A validated server address: `scheme://host[:port]`, no path, no credentials.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerUrl {
    pub base: String,
    pub https: bool,
    pub host: String,
}

pub fn parse_server_url(input: &str) -> ClientResult<ServerUrl> {
    parse(input).map_err(ClientError::Invalid)
}

fn parse(input: &str) -> Result<ServerUrl, String> {
    let input = input.trim();
    let (scheme, rest) = input
        .split_once("://")
        .ok_or("the address must start with http:// or https://")?;
    let scheme = scheme.to_ascii_lowercase();
    let https = match scheme.as_str() {
        "https" => true,
        "http" => false,
        other => {
            return Err(format!(
                "unsupported scheme {other:?}; use http:// or https://"
            ))
        }
    };
    let (authority, tail) = match rest.find(['/', '?', '#']) {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, ""),
    };
    if !(tail.is_empty() || tail == "/") {
        return Err(
            "the address must be just the server (no path), e.g. https://files.example.com".into(),
        );
    }
    if authority.is_empty() || authority.contains('@') || authority.contains(char::is_whitespace) {
        return Err("the address must look like https://host or https://host:port".into());
    }
    let (host, port) = split_host_port(authority)?;
    if host.is_empty() {
        return Err("the address has no host name".into());
    }
    let host = host.to_ascii_lowercase();
    let shown_host = if host.contains(':') {
        format!("[{host}]")
    } else {
        host.clone()
    };
    let base = match port {
        Some(p) => format!("{scheme}://{shown_host}:{p}"),
        None => format!("{scheme}://{shown_host}"),
    };
    Ok(ServerUrl { base, https, host })
}

fn split_host_port(authority: &str) -> Result<(String, Option<u16>), String> {
    let bad_port = || "the port must be a number between 1 and 65535".to_owned();
    if let Some(rest) = authority.strip_prefix('[') {
        let (host, after) = rest.split_once(']').ok_or("unterminated [IPv6] address")?;
        return match after {
            "" => Ok((host.to_owned(), None)),
            _ => {
                let p = after.strip_prefix(':').ok_or_else(bad_port)?;
                Ok((host.to_owned(), Some(parse_port(p).ok_or_else(bad_port)?)))
            }
        };
    }
    match authority.rsplit_once(':') {
        Some((host, p)) => Ok((host.to_owned(), Some(parse_port(p).ok_or_else(bad_port)?))),
        None => Ok((authority.to_owned(), None)),
    }
}

fn parse_port(p: &str) -> Option<u16> {
    p.parse::<u16>().ok().filter(|p| *p != 0)
}

/// Suffixes routers give machines on a home network. `.home.arpa` is the one RFC 8375 sets
/// aside; `.lan` and `.home` are common router defaults that ICANN will not delegate; `.internal`
/// is reserved for private use.
const LAN_SUFFIXES: [&str; 4] = [".lan", ".home", ".home.arpa", ".internal"];

/// True for hosts whose traffic stays on a private network: loopback, RFC 1918, link-local,
/// Tailscale's 100.64.0.0/10, IPv6 loopback/unique-local/link-local, `localhost`, `*.local`
/// (Bonjour/mDNS), `*.ts.net` (Tailscale), the names home routers hand out (`*.lan`, `*.home`,
/// `*.home.arpa`, `*.internal`; none of them can be registered on the internet) and single-label
/// names (a LAN host called `stemma`).
pub fn is_private_host(host: &str) -> bool {
    let host = host.trim_matches(['[', ']']).to_ascii_lowercase();
    if let Ok(ip) = host.parse::<IpAddr>() {
        return match ip {
            IpAddr::V4(v4) => private_v4(v4),
            IpAddr::V6(v6) => private_v6(v6),
        };
    }
    let host = host.trim_end_matches('.');
    host == "localhost"
        || host.ends_with(".localhost")
        || host.ends_with(".local")
        || host.ends_with(".ts.net")
        || LAN_SUFFIXES.iter().any(|s| host.ends_with(s))
        || !host.contains('.')
}

fn private_v4(ip: Ipv4Addr) -> bool {
    let [a, b, ..] = ip.octets();
    ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || (a == 100 && (64..128).contains(&b))
}

fn private_v6(ip: Ipv6Addr) -> bool {
    if let Some(v4) = ip.to_ipv4_mapped() {
        return private_v4(v4);
    }
    let first = ip.segments()[0];
    ip.is_loopback() || (first & 0xfe00) == 0xfc00 || (first & 0xffc0) == 0xfe80
}

/// Refuses cleartext HTTP to public hosts. There is no override: a public node is reached through
/// https (Caddy, Cloudflare Tunnel; see docs/hosting.md) or a private network such as Tailscale.
pub fn check_transport(url: &ServerUrl) -> ClientResult<()> {
    if url.https || is_private_host(&url.host) {
        return Ok(());
    }
    Err(ClientError::Refused(format!(
        "refusing to use plain http:// to {}: it is not on a private network, so your password, \
         token and files would cross the internet unencrypted. Use its https:// address, or reach \
         it over a private network such as Tailscale.",
        url.host
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok(s: &str) -> ServerUrl {
        parse_server_url(s).unwrap_or_else(|e| panic!("{s}: {e}"))
    }

    #[test]
    fn parses_and_normalizes_addresses() {
        assert_eq!(
            ok("https://Files.Example.com").base,
            "https://files.example.com"
        );
        assert_eq!(
            ok("https://files.example.com/").base,
            "https://files.example.com"
        );
        assert_eq!(
            ok("HTTP://stemma.local:8090").base,
            "http://stemma.local:8090"
        );
        assert_eq!(ok("  http://127.0.0.1:8080  ").host, "127.0.0.1");
        assert_eq!(ok("http://[::1]:8080").base, "http://[::1]:8080");
        assert_eq!(ok("https://[2001:db8::1]").base, "https://[2001:db8::1]");
        assert!(ok("https://x").https && !ok("http://x").https);
    }

    #[test]
    fn rejects_things_that_are_not_a_plain_server_address() {
        for bad in [
            "",
            "files.example.com",
            "ftp://x",
            "https://",
            "https:///x",
            "https://user:pw@host",
            "https://host/stemma",
            "https://host?x=1",
            "https://host:0",
            "https://host:99999",
            "https://host:abc",
            "https://ho st",
            "http://[::1",
            "https://[::1]x",
            "javascript:alert(1)",
        ] {
            assert!(parse_server_url(bad).is_err(), "{bad:?} should be refused");
        }
    }

    #[test]
    fn knows_which_hosts_are_private() {
        for private in [
            "127.0.0.1",
            "localhost",
            "10.1.2.3",
            "172.16.0.1",
            "172.31.255.254",
            "192.168.1.20",
            "169.254.1.1",
            "100.64.0.1",
            "100.127.255.255",
            "::1",
            "fd12:3456::1",
            "fe80::1",
            "::ffff:192.168.0.1",
            "stemma",
            "alexthemacmini.local",
            "mini.tail1234.ts.net",
            "foo.localhost",
            "STEMMA.LOCAL",
            "studio.lan",
            "nas.home",
            "studio.home.arpa",
            "mini.internal",
            "Studio.LAN.",
        ] {
            assert!(is_private_host(private), "{private} should be private");
        }
        for public in [
            "8.8.8.8",
            "172.32.0.1",
            "172.15.0.1",
            "100.63.255.255",
            "100.128.0.1",
            "192.169.0.1",
            "2001:db8::1",
            "files.example.com",
            "example.com",
            "evil.local.example.com",
            "localhost.example.com",
            "lan.example.com",
            "studio.lan.example.com",
            "homelab.example.com",
        ] {
            assert!(!is_private_host(public), "{public} should be public");
        }
    }

    #[test]
    fn plain_http_is_only_allowed_on_private_networks() {
        assert!(check_transport(&ok("https://files.example.com")).is_ok());
        assert!(check_transport(&ok("http://stemma.local:8090")).is_ok());
        assert!(check_transport(&ok("http://192.168.1.5:8080")).is_ok());
        assert!(check_transport(&ok("http://studio.home.arpa:9000")).is_ok());
        let err = check_transport(&ok("http://files.example.com"))
            .unwrap_err()
            .to_string();
        assert!(err.contains("https://") && err.contains("files.example.com"));
        assert!(!err.contains("--insecure"), "{err}");
        assert!(check_transport(&ok("http://203.0.113.9")).is_err());
    }
}
