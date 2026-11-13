//! The addresses this node can be opened at, and who each one reaches, for links handed to other
//! people (invites). A link is made before anyone knows where its reader will be, so the best
//! address is the one that reaches the most people: the public address, then the tailnet, then the
//! local network, then this computer only.

use super::host::is_private_host;
use std::net::{IpAddr, SocketAddr, UdpSocket};

/// Who can open an address. Ordered widest first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Reach {
    /// Anyone on the internet.
    Internet,
    /// Devices on this Tailscale network.
    Tailnet,
    /// Devices on the same local network (wifi).
    Lan,
    /// Only a browser on this computer.
    ThisComputer,
}

impl Reach {
    pub fn as_str(self) -> &'static str {
        match self {
            Reach::Internet => "internet",
            Reach::Tailnet => "tailnet",
            Reach::Lan => "lan",
            Reach::ThisComputer => "this-computer",
        }
    }
}

/// One way to open this node: a base URL (no trailing slash) and who it reaches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Address {
    pub url: String,
    pub reach: Reach,
}

/// Who can reach `host` (a name or IP, IPv6 with or without brackets).
pub fn reach_of(host: &str) -> Reach {
    let h = host.trim_matches(['[', ']']).to_ascii_lowercase();
    let h = h.trim_end_matches('.');
    if let Ok(ip) = h.parse::<IpAddr>() {
        if ip.is_loopback() {
            return Reach::ThisComputer;
        }
        if let IpAddr::V4(v4) = ip {
            let [a, b, ..] = v4.octets();
            if a == 100 && (64..128).contains(&b) {
                return Reach::Tailnet;
            }
        }
    }
    if h == "localhost" || h.ends_with(".localhost") {
        Reach::ThisComputer
    } else if h.ends_with(".ts.net") {
        Reach::Tailnet
    } else if is_private_host(h) {
        Reach::Lan
    } else {
        Reach::Internet
    }
}

/// The host part of an `http(s)://host[:port][/...]` URL.
fn url_host(url: &str) -> Option<&str> {
    let rest = url.split_once("://")?.1;
    let authority = rest.split(['/', '?', '#']).next()?;
    if authority.contains('@') {
        return None;
    }
    if let Some(v6) = authority.strip_prefix('[') {
        return v6.split_once(']').map(|(h, _)| h);
    }
    Some(authority.split(':').next().unwrap_or(authority)).filter(|h| !h.is_empty())
}

fn ip_url(ip: IpAddr, port: u16) -> String {
    match ip {
        IpAddr::V4(v4) => format!("http://{v4}:{port}"),
        IpAddr::V6(v6) => format!("http://[{v6}]:{port}"),
    }
}

/// Every address this node answers on, widest reach first.
///
/// - `public_urls`: the configured public addresses (`config.toml`), already checked at startup.
/// - `bind`: what `stemma serve` listens on, if it is running.
/// - `lan_ip`: this computer's address on the local network, used only when `bind` is all
///   interfaces (a server on loopback can't be reached from the wifi, so it is never offered).
pub fn addresses(
    public_urls: &[String],
    bind: Option<SocketAddr>,
    lan_ip: Option<IpAddr>,
) -> Vec<Address> {
    let mut out: Vec<Address> = public_urls
        .iter()
        .filter_map(|u| {
            let url = u.trim().trim_end_matches('/').to_owned();
            let reach = reach_of(url_host(&url)?);
            Some(Address { url, reach })
        })
        .collect();
    if let Some(b) = bind {
        let ip = b.ip();
        if ip.is_unspecified() {
            if let Some(lan) = lan_ip.filter(|l| reach_of(&l.to_string()) != Reach::ThisComputer) {
                out.push(Address {
                    url: ip_url(lan, b.port()),
                    reach: reach_of(&lan.to_string()),
                });
            }
            out.push(Address {
                url: format!("http://localhost:{}", b.port()),
                reach: Reach::ThisComputer,
            });
        } else if ip.is_loopback() {
            out.push(Address {
                url: format!("http://localhost:{}", b.port()),
                reach: Reach::ThisComputer,
            });
        } else {
            out.push(Address {
                url: ip_url(ip, b.port()),
                reach: reach_of(&ip.to_string()),
            });
        }
    }
    out.sort_by_key(|a| a.reach); // stable: configured order is kept within a reach
    let mut seen = std::collections::HashSet::new();
    out.retain(|a| seen.insert(a.url.to_ascii_lowercase()));
    out
}

/// This computer's address on its local network: the one the system would send from to reach
/// another network. Connecting a UDP socket only picks a route; nothing is sent.
pub fn lan_ip() -> Option<IpAddr> {
    let s = UdpSocket::bind("0.0.0.0:0").ok()?;
    s.connect("192.0.2.1:9").ok()?; // TEST-NET-1: never a real host
    let ip = s.local_addr().ok()?.ip();
    (!ip.is_unspecified() && !ip.is_loopback()).then_some(ip)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn urls(v: &[Address]) -> Vec<(&str, Reach)> {
        v.iter().map(|a| (a.url.as_str(), a.reach)).collect()
    }

    #[test]
    fn hosts_are_classed_by_who_can_reach_them() {
        assert_eq!(reach_of("node.example.com"), Reach::Internet);
        assert_eq!(reach_of("203.0.113.5"), Reach::Internet);
        assert_eq!(reach_of("mini.tail1234.ts.net"), Reach::Tailnet);
        assert_eq!(reach_of("100.101.102.103"), Reach::Tailnet);
        assert_eq!(reach_of("192.168.1.20"), Reach::Lan);
        assert_eq!(reach_of("mini.local"), Reach::Lan);
        assert_eq!(reach_of("localhost"), Reach::ThisComputer);
        assert_eq!(reach_of("127.0.0.1"), Reach::ThisComputer);
        assert_eq!(reach_of("[::1]"), Reach::ThisComputer);
    }

    #[test]
    fn the_widest_address_comes_first_whatever_order_they_are_configured_in() {
        let public = vec![
            "https://mini.tail1234.ts.net/".to_owned(),
            "https://node.example.com".to_owned(),
        ];
        let a = addresses(
            &public,
            Some("127.0.0.1:9000".parse().unwrap()),
            Some("192.168.1.20".parse().unwrap()),
        );
        assert_eq!(
            urls(&a),
            vec![
                ("https://node.example.com", Reach::Internet),
                ("https://mini.tail1234.ts.net", Reach::Tailnet),
                ("http://localhost:9000", Reach::ThisComputer),
            ],
            "a server on loopback is never offered at its wifi address: nobody there could open it"
        );
    }

    #[test]
    fn a_server_on_all_interfaces_is_offered_on_the_wifi() {
        let a = addresses(
            &[],
            Some("0.0.0.0:9000".parse().unwrap()),
            Some("192.168.1.20".parse().unwrap()),
        );
        assert_eq!(
            urls(&a),
            vec![
                ("http://192.168.1.20:9000", Reach::Lan),
                ("http://localhost:9000", Reach::ThisComputer)
            ]
        );
        // On Tailscale-only machines the route out may be the tailnet itself.
        let t = addresses(
            &[],
            Some("0.0.0.0:9000".parse().unwrap()),
            Some("100.101.102.103".parse().unwrap()),
        );
        assert_eq!(t[0].reach, Reach::Tailnet);
    }

    #[test]
    fn a_server_bound_to_one_address_is_only_offered_there() {
        let a = addresses(
            &[],
            Some("100.101.102.103:9000".parse().unwrap()),
            Some("192.168.1.20".parse().unwrap()),
        );
        assert_eq!(
            urls(&a),
            vec![("http://100.101.102.103:9000", Reach::Tailnet)]
        );
    }

    #[test]
    fn nothing_running_and_nothing_configured_offers_nothing() {
        assert!(addresses(&[], None, None).is_empty());
        let a = addresses(&["https://node.example.com".to_owned()], None, None);
        assert_eq!(
            urls(&a),
            vec![("https://node.example.com", Reach::Internet)]
        );
    }
}
