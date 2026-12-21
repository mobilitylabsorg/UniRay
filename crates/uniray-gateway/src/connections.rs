//! The connections the core made lately, read from its access log:
//! `from 192.168.1.7:51514 accepted tcp:example.com:443 [mixed -> proxy]`.
//!
//! Xray keeps no list of live connections, so this is what was opened, not
//! what is still open. Mirrors `src/lib/connections.ts` of the desktop app
//! (the same lines, the same rows); here it runs on the gateway, so that the
//! browser gets a short list instead of the raw log.

use std::collections::HashMap;
use std::net::IpAddr;

use serde::Serialize;

/// How many rows one answer holds: the list is for picking, not an archive.
pub const ROWS: usize = 200;

#[derive(Debug, PartialEq)]
pub struct Access {
    /// The device that asked: an address without the port.
    pub source: String,
    pub network: &'static str,
    pub host: String,
    pub port: u16,
    /// The outbound's tag, as the core logs it.
    pub outbound: String,
}

#[derive(Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Connection {
    pub host: String,
    /// `domain` or `ip`.
    pub kind: &'static str,
    /// The latest one's.
    pub port: u16,
    pub network: &'static str,
    /// `proxy`, `direct`, `block`, `corp` or `other`.
    pub route: &'static str,
    pub outbound: String,
    pub count: u32,
    /// Unix milliseconds of the latest.
    pub last: u64,
    pub sources: Vec<String>,
}

/// `host:port` or `[v6]:port` -> the two parts.
fn split_port(value: &str) -> Option<(String, u16)> {
    let (host, port) = value.rsplit_once(':')?;
    let port = port.parse().ok()?;
    let host = host.trim_start_matches('[').trim_end_matches(']');
    (!host.is_empty()).then(|| (host.to_owned(), port))
}

/// The target of a plain-HTTP proxy request, which Xray logs as a URL.
fn split_url(value: &str) -> Option<(String, u16)> {
    let (scheme, rest) = value.split_once("://")?;
    let default = match scheme.to_ascii_lowercase().as_str() {
        "https" => 443,
        "http" => 80,
        _ => return None,
    };
    let authority = rest.split(['/', '?', '#']).next()?;
    let (host, port) = if let Some(inner) = authority.strip_prefix('[') {
        let (host, tail) = inner.split_once(']')?;
        (host, tail.strip_prefix(':'))
    } else {
        match authority.split_once(':') {
            Some((host, port)) => (host, Some(port)),
            None => (authority, None),
        }
    };
    let port = match port {
        Some(port) => port.parse().ok()?,
        None => default,
    };
    (!host.is_empty()).then(|| (host.to_owned(), port))
}

pub fn parse_access(text: &str) -> Option<Access> {
    let rest = text.trim().strip_prefix("from ")?;
    let (source, rest) = rest.split_once(" accepted ")?;
    let source = source.strip_prefix("tcp:").or_else(|| source.strip_prefix("udp:")).unwrap_or(source);
    let (target, route) = rest.split_once(" [")?;
    let route = route.trim_end().strip_suffix(']')?;

    // Through the HTTP proxy the target has no network: `//host:port` for
    // CONNECT, a whole URL for plain HTTP.
    let (network, target) = match target.trim().split_once(':') {
        Some(("tcp", tail)) => ("tcp", split_port(tail)?),
        Some(("udp", tail)) => ("udp", split_port(tail)?),
        _ if target.trim().starts_with("//") => ("tcp", split_port(target.trim().trim_start_matches("//"))?),
        _ => ("tcp", split_url(target.trim())?),
    };
    // `inbound -> outbound`, or `inbound >> outbound` when a balancer picked it.
    let outbound = route.rsplit_once(" -> ").or_else(|| route.rsplit_once(" >> ")).map_or(route, |(_, out)| out).trim();
    if outbound.is_empty() {
        return None;
    }
    let source = split_port(source).map_or_else(|| source.to_owned(), |(host, _)| host);
    Some(Access { source, network, host: target.0.to_ascii_lowercase(), port: target.1, outbound: outbound.to_owned() })
}

/// The outbound's tag in a word: `proxy` and the servers of chains and rules
/// (`proxy-...`) are the VPN, `corp...` a work network.
pub fn route_of(outbound: &str) -> &'static str {
    match outbound {
        "direct" => "direct",
        "block" => "block",
        "proxy" | "fragment" => "proxy",
        _ if outbound.starts_with("proxy-") => "proxy",
        _ if outbound.starts_with("corp") => "corp",
        _ => "other",
    }
}

pub fn is_ip(host: &str) -> bool {
    host.parse::<IpAddr>().is_ok()
}

/// The core's own lookups and counters are not the user's connections.
fn own(access: &Access) -> bool {
    matches!(access.outbound.as_str(), "dns-out" | "metrics" | "dns")
}

/// Where dnsmasq on OpenWrt keeps the DHCP leases.
pub const LEASES: &str = "/tmp/dhcp.leases";

/// The names of the devices from dnsmasq's lease file, one lease per line:
/// `expiry mac ip hostname clientid`. A device that gave no name has `*`.
/// Returns address -> hostname.
pub fn parse_leases(text: &str) -> HashMap<String, String> {
    text.lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let (_expiry, _mac, ip, name) = (fields.next()?, fields.next()?, fields.next()?, fields.next()?);
            (name != "*" && ip.parse::<IpAddr>().is_ok()).then(|| (ip.to_owned(), name.to_owned()))
        })
        .collect()
}

/// The names for the devices (addresses) the rows were made by.
pub fn devices_of(rows: &[Connection], leases: &HashMap<String, String>) -> HashMap<String, String> {
    rows.iter()
        .flat_map(|row| row.sources.iter())
        .filter_map(|source| leases.get(source).map(|name| (source.clone(), name.clone())))
        .collect()
}

/// One row per host, the latest first. `lines` are `(unix ms, text)`, oldest first.
pub fn summarize<'a>(lines: impl IntoIterator<Item = (u64, &'a str)>) -> Vec<Connection> {
    let mut by_host: HashMap<String, Connection> = HashMap::new();
    for (time, text) in lines {
        let Some(access) = parse_access(text) else { continue };
        if own(&access) {
            continue;
        }
        let route = route_of(&access.outbound);
        match by_host.get_mut(&access.host) {
            Some(known) => {
                known.count += 1;
                if !known.sources.contains(&access.source) {
                    known.sources.push(access.source);
                }
                if time >= known.last {
                    known.last = time;
                    known.port = access.port;
                    known.network = access.network;
                    known.route = route;
                    known.outbound = access.outbound;
                }
            }
            None => {
                let kind = if is_ip(&access.host) { "ip" } else { "domain" };
                by_host.insert(
                    access.host.clone(),
                    Connection {
                        host: access.host,
                        kind,
                        port: access.port,
                        network: access.network,
                        route,
                        outbound: access.outbound,
                        count: 1,
                        last: time,
                        sources: vec![access.source],
                    },
                );
            }
        }
    }
    let mut rows: Vec<Connection> = by_host.into_values().collect();
    rows.sort_by(|a, b| b.last.cmp(&a.last).then_with(|| a.host.cmp(&b.host)));
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_access_lines() {
        let line = "from 192.168.1.7:51514 accepted tcp:Example.com:443 [mixed -> proxy]";
        assert_eq!(
            parse_access(line),
            Some(Access { source: "192.168.1.7".into(), network: "tcp", host: "example.com".into(), port: 443, outbound: "proxy".into() })
        );
        let v6 = parse_access("from [fe80::1]:5 accepted udp:[2001:db8::1]:53 [tun >> proxy-3]").unwrap();
        assert_eq!((v6.source.as_str(), v6.network, v6.host.as_str(), v6.port, v6.outbound.as_str()), ("fe80::1", "udp", "2001:db8::1", 53, "proxy-3"));
        // A source with a network prefix.
        assert_eq!(parse_access("from tcp:10.0.0.2:9 accepted tcp:a.b:80 [tun -> direct]").unwrap().source, "10.0.0.2");
    }

    #[test]
    fn http_proxy_targets() {
        let connect = parse_access("from 127.0.0.1:5 accepted //example.com:443 [mixed -> proxy]").unwrap();
        assert_eq!((connect.host.as_str(), connect.port, connect.network), ("example.com", 443, "tcp"));
        let plain = parse_access("from 127.0.0.1:5 accepted http://example.com/path?q=1 [mixed -> direct]").unwrap();
        assert_eq!((plain.host.as_str(), plain.port), ("example.com", 80));
        let with_port = parse_access("from 127.0.0.1:5 accepted http://[::1]:8080/x [mixed -> direct]").unwrap();
        assert_eq!((with_port.host.as_str(), with_port.port), ("::1", 8080));
    }

    #[test]
    fn other_lines_are_not_access() {
        assert_eq!(parse_access("[Warning] core: something"), None);
        assert_eq!(parse_access("from 1.2.3.4:5 accepted tcp:a.b:99999 [x -> proxy]"), None);
        assert_eq!(parse_access("from 1.2.3.4:5 accepted tcp:a.b:80"), None);
    }

    #[test]
    fn routes_by_outbound() {
        assert_eq!(route_of("proxy"), "proxy");
        assert_eq!(route_of("proxy-7"), "proxy");
        assert_eq!(route_of("direct"), "direct");
        assert_eq!(route_of("block"), "block");
        assert_eq!(route_of("corp-1"), "corp");
        assert_eq!(route_of("whatever"), "other");
    }

    #[test]
    fn one_row_per_host_latest_first_without_own_lookups() {
        let lines = [
            (1, "from 10.0.0.2:1 accepted tcp:a.com:443 [tun -> proxy]"),
            (2, "from 10.0.0.3:1 accepted tcp:b.com:443 [tun -> direct]"),
            (3, "from 10.0.0.3:2 accepted tcp:a.com:80 [tun -> direct]"),
            (4, "from 10.0.0.3:2 accepted udp:1.1.1.1:53 [tun -> dns-out]"),
            (5, "from 127.0.0.1:2 accepted tcp:8.8.8.8:443 [tun -> block]"),
        ];
        let rows = summarize(lines);
        let hosts: Vec<_> = rows.iter().map(|row| row.host.as_str()).collect();
        assert_eq!(hosts, ["8.8.8.8", "a.com", "b.com"]);
        let a = &rows[1];
        assert_eq!((a.count, a.port, a.route, a.last), (2, 80, "direct", 3));
        assert_eq!(a.sources, ["10.0.0.2", "10.0.0.3"]);
        assert_eq!((rows[0].kind, a.kind), ("ip", "domain"));
    }

    #[test]
    fn leases_give_device_names() {
        let leases = parse_leases(
            "1734800000 aa:bb:cc:dd:ee:01 192.168.8.101 iPhone-Denis 01:aa:bb:cc:dd:ee:01\n\
             1734800001 aa:bb:cc:dd:ee:02 192.168.8.102 * *\n\
             garbage\n\
             1734800002 aa:bb:cc:dd:ee:03 192.168.8.103 laptop\n",
        );
        assert_eq!(leases.len(), 2);
        assert_eq!(leases["192.168.8.101"], "iPhone-Denis");
        assert_eq!(leases["192.168.8.103"], "laptop");
        let rows = summarize([(1, "from 192.168.8.101:5 accepted tcp:a.com:443 [tun -> proxy]"), (2, "from 192.168.8.102:5 accepted tcp:b.com:443 [tun -> proxy]")]);
        let devices = devices_of(&rows, &leases);
        assert_eq!(devices.len(), 1);
        assert_eq!(devices["192.168.8.101"], "iPhone-Denis");
    }
}
