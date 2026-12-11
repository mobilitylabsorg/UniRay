//! TUN transport exceptions for the Kill Switch: a PF anchor on macOS and
//! Windows Firewall rules on Windows. The privileged helper accepts only the
//! tunnel interface, its gateway CIDRs and socket addresses, never rules from
//! a profile.
use std::collections::{BTreeMap, BTreeSet};
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::error::{CmdError, CmdResult};
use crate::state::write_private;
use serde_json::Value;
#[cfg(any(target_os = "macos", windows))]
use uniray_core::corp::CorpNetwork;
#[cfg(any(target_os = "macos", windows))]
use uniray_core::model::Server;

#[cfg(target_os = "macos")]
pub fn armed() -> bool {
    // The token is cleared by a reboot; the daemon then restores the block
    // from the marker. Between boot and that restore the marker alone counts,
    // so that the release path stays open. Keep in sync with `MARKER` in
    // `crates/uniray-helper/src/kill_switch.rs`.
    Path::new("/var/run/dev.uniray.app.pf-token").exists()
        || Path::new("/Library/Application Support/UniRay/kill-switch.armed").exists()
}

/// The helper leaves this file while the Windows firewall rules are active.
/// Keep in sync with `crates/uniray-helper/src/kill_switch_windows.rs`.
#[cfg(windows)]
fn state_path() -> PathBuf {
    let base = std::env::var_os("ProgramData")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"));
    base.join("UniRay").join("kill-switch.json")
}

#[cfg(windows)]
pub fn armed() -> bool {
    state_path().exists()
}

#[cfg(target_os = "macos")]
pub async fn release(helper: PathBuf) -> CmdResult<()> {
    use super::elevated::{LaunchError, Process};

    if !armed() {
        return Ok(());
    }
    tokio::task::spawn_blocking(move || Process::release_kill_switch(&helper))
        .await
        .map_err(|err| CmdError::core(err.to_string()))?
        .map_err(|err| match err {
            LaunchError::Cancelled => CmdError::new("elevationCancelled", "administrator rights were not granted"),
            LaunchError::Failed(message) => CmdError::core(format!("Kill Switch: {message}")),
        })
}

/// The release is a one-shot elevated run of the helper, so it needs the UAC
/// prompt just like arming the tunnel does.
#[cfg(windows)]
pub async fn release(helper: PathBuf) -> CmdResult<()> {
    use super::elevated::{LaunchError, Process};

    if !armed() {
        return Ok(());
    }
    tokio::task::spawn_blocking(move || {
        let args = [std::ffi::OsStr::new("--release-kill-switch")];
        let process = Process::launch(&helper, &args)?;
        if !process.wait(Some(180_000)) {
            process.terminate();
            return Err(LaunchError::Failed("the helper did not finish releasing the Kill Switch".into()));
        }
        match process.exit_code() {
            Some(0) => Ok(()),
            _ => Err(LaunchError::Failed(
                "the release failed; see %ProgramData%\\UniRay\\kill-switch.log".into(),
            )),
        }
    })
    .await
    .map_err(|err| CmdError::core(err.to_string()))?
    .map_err(|err| match err {
        LaunchError::Cancelled => CmdError::new("elevationCancelled", "administrator rights were not granted"),
        LaunchError::Failed(message) => CmdError::core(format!("Kill Switch: {message}")),
    })
}

fn endpoint(settings: &Value) -> Option<(String, u16)> {
    let address = settings["address"].as_str()?;
    let port = settings["port"]
        .as_u64()
        .and_then(|n| u16::try_from(n).ok())
        .or_else(|| settings["port"].as_str()?.parse().ok())?;
    (port != 0).then(|| (address.to_owned(), port))
}

fn saved_hosts(dir: &Path) -> BTreeMap<String, BTreeSet<IpAddr>> {
    std::fs::read(dir.join("kill-switch-hosts.json"))
        .ok()
        .and_then(|data| serde_json::from_slice(&data).ok())
        .unwrap_or_default()
}

/// The servers' IPv4 endpoints the Windows helper's delay test may reach
/// (`kill-switch-probe.json`, read by the privileged helper beside the policy
/// when it arms the firewall). The helper's program is allowed out under the
/// Kill Switch for those addresses only, so another process running it cannot
/// use it to reach anything else. Names come from the saved resolutions.
#[cfg_attr(not(windows), allow(dead_code))]
pub(super) fn write_probe_scope(servers: &[Server], dir: &Path) -> std::io::Result<()> {
    let saved = saved_hosts(dir);
    let probes: BTreeSet<SocketAddr> = servers
        .iter()
        .flat_map(|server| {
            let ips: Vec<IpAddr> = match server.address.parse::<IpAddr>() {
                Ok(ip) => vec![ip],
                Err(_) => saved.get(&server.address).into_iter().flatten().copied().collect(),
            };
            ips.into_iter().map(|ip| SocketAddr::new(ip, server.port))
        })
        .filter(|addr| addr.is_ipv4() && !addr.ip().is_loopback() && !addr.ip().is_unspecified() && addr.port() != 0)
        .collect();
    write_private(&dir.join("kill-switch-probe.json"), &serde_json::to_vec(&probes).map_err(std::io::Error::other)?)
}

pub(super) fn cached_ip(dir: &Path, host: &str, ipv6: bool) -> Option<IpAddr> {
    saved_hosts(dir)
        .get(host)?
        .iter()
        .find(|ip| ip.is_ipv4() || ipv6)
        .copied()
}

/// The names `prepare` will have to resolve for this run: the selected
/// server and the corporate gateways. Not the direct DNS endpoint: no program
/// but Xray talks to it, and Xray has its own rule.
#[cfg(any(target_os = "macos", windows))]
pub(super) fn hosts_to_remember(
    server: Option<&Server>,
    corps: &[CorpNetwork],
) -> Vec<(String, u16)> {
    let mut hosts = Vec::new();
    if let Some(server) = server {
        hosts.push((server.address.clone(), server.port));
    }
    for corp in corps {
        if let Ok(info) = corp.info() {
            hosts.push((info.host, 443));
        }
    }
    hosts.retain(|(host, _)| !host.trim().is_empty());
    hosts.sort();
    hosts.dedup();
    hosts
}

/// Every name a later run may have to resolve with ordinary DNS blocked:
/// each server of the list (any can be chosen, or switched to by
/// auto-failover, after a reboot) and every corporate gateway.
#[cfg(any(target_os = "macos", windows))]
pub(super) fn every_host(servers: &[Server], corps: &[CorpNetwork]) -> Vec<(String, u16)> {
    let mut hosts = hosts_to_remember(None, corps);
    hosts.extend(servers.iter().map(|server| (server.address.clone(), server.port)));
    hosts.retain(|(host, _)| !host.trim().is_empty());
    hosts.sort();
    hosts.dedup();
    hosts
}

/// Resolves `hosts` while the previous tunnel still passes DNS and remembers
/// the answers for `prepare`, which runs after the Kill Switch has installed
/// its idle policy and ordinary DNS stops working. Best effort: a name that
/// does not resolve keeps whatever an earlier run saved. With `prune`, `hosts`
/// is the whole list ([`every_host`]): names no longer in it are forgotten.
#[cfg(any(target_os = "macos", windows))]
pub(super) async fn remember(hosts: &[(String, u16)], dir: &Path, prune: bool) {
    use futures_util::StreamExt;

    // Owned first: the future is spawned, and a borrowing filter in it is
    // not Send for every lifetime.
    let names: Vec<(String, u16)> =
        hosts.iter().filter(|(host, _)| host.parse::<IpAddr>().is_err()).cloned().collect();
    let lookups = names.into_iter().map(|(host, port)| async move {
            let found = tokio::time::timeout(
                Duration::from_secs(3),
                tokio::net::lookup_host((host.clone(), port)),
            )
            .await;
            let ips = match found {
                Ok(Ok(addrs)) => addrs
                    .map(|addr| addr.ip())
                    .filter(|ip| !ip.is_loopback())
                    .collect::<BTreeSet<_>>(),
                _ => BTreeSet::new(),
            };
            (host, ips)
        });
    // A list of a few hundred servers: a few lookups at a time.
    let found: Vec<_> = futures_util::stream::iter(lookups).buffer_unordered(16).collect().await;
    let mut cache = saved_hosts(dir);
    let mut changed = false;
    if prune {
        let before = cache.len();
        cache.retain(|host, _| hosts.iter().any(|(name, _)| name == host));
        changed = cache.len() != before;
    }
    for (host, ips) in found {
        if !ips.is_empty() && cache.get(&host) != Some(&ips) {
            cache.insert(host, ips);
            changed = true;
        }
    }
    if changed {
        if let Ok(bytes) = serde_json::to_vec(&cache) {
            let _ = write_private(&dir.join("kill-switch-hosts.json"), &bytes);
        }
    }
}

/// What the Kill Switch leaves open on the local network (the policy file's
/// fourth element): the uplink interface (macOS follows its subnet with PF's
/// own `(if:network)`) and its directly-connected IPv4 subnets as a fallback
/// and for Windows, which has no such thing.
pub type Lan = (Option<String>, BTreeSet<String>);

/// The uplink's own subnet, never anything wider than `/16`: a router that
/// reports `10.0.0.0/8` must not open the corporate ranges through the LAN.
#[cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]
pub fn lan_of(uplink: &crate::uplink::Uplink) -> Lan {
    let subnet = uplink.address.zip(uplink.prefix).filter(|(_, prefix)| (16..=30).contains(prefix)).map(|(address, prefix)| {
        let net = std::net::Ipv4Addr::from(u32::from(address) & (u32::MAX << (32 - prefix)));
        format!("{net}/{prefix}")
    });
    let interface = cfg!(target_os = "macos").then(|| uplink.name.clone());
    (interface, subnet.into_iter().collect())
}

pub async fn prepare(
    config: &Value,
    mut peers: BTreeSet<SocketAddr>,
    corporate_hosts: &[(String, IpAddr)],
    lan: Option<Lan>,
    dir: &Path,
) -> CmdResult<PathBuf> {
    let tun = config["inbounds"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|i| i["protocol"] == "tun")
        .ok_or_else(|| CmdError::core("Kill Switch requires a managed TUN interface"))?;
    let interface = tun["settings"]["name"]
        .as_str()
        .ok_or_else(|| CmdError::core("missing TUN name"))?;
    // The gateway CIDRs as they are: the helper turns them into the tunnel's
    // subnets, since the interface sits on another host of each (`.2`), not on
    // the gateway (`.1`).
    let sources: BTreeSet<String> = tun["settings"]["gateway"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|gateway| Some(gateway.as_str()?.to_owned()))
        .collect();
    if sources.is_empty() {
        return Err(CmdError::core("missing TUN gateway addresses"));
    }
    let mut targets = BTreeSet::new();
    for outbound in config["outbounds"].as_array().into_iter().flatten() {
        let settings = &outbound["settings"];
        targets.extend(endpoint(settings));
        for name in ["servers", "vnext"] {
            targets.extend(
                settings[name]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(endpoint),
            );
        }
        let download = &outbound["streamSettings"]["xhttpSettings"];
        for obj in [
            &download["downloadSettings"],
            &download["extra"]["downloadSettings"],
        ] {
            targets.extend(endpoint(obj));
        }
    }
    // A reconnect while PF is armed can precede DNS recovery. Fall back only
    // to addresses resolved for this exact host on a previous run.
    let cache_path = dir.join("kill-switch-hosts.json");
    let mut cache = saved_hosts(dir);
    for (host, ip) in corporate_hosts {
        cache.insert(host.clone(), BTreeSet::from([*ip]));
    }
    for (host, port) in targets {
        if let Ok(ip) = host.parse::<IpAddr>() {
            peers.insert(SocketAddr::new(ip, port));
            continue;
        }
        let ips = match tokio::time::timeout(
            Duration::from_secs(3),
            tokio::net::lookup_host((host.as_str(), port)),
        )
        .await
        {
            Ok(Ok(addrs)) => addrs.map(|addr| addr.ip()).collect::<BTreeSet<_>>(),
            _ => BTreeSet::new(),
        };
        if !ips.is_empty() {
            cache.insert(host.clone(), ips);
        }
        let ips = cache.get(&host).ok_or_else(|| {
            CmdError::core(format!(
                "Kill Switch cannot resolve the VPN endpoint {host}: DNS is blocked and its address \
                 was never saved. Turn the Kill Switch off to connect once, or use the server's IP address"
            ))
        })?;
        peers.extend(ips.iter().map(|ip| SocketAddr::new(*ip, port)));
    }
    peers.retain(|peer| !peer.ip().is_loopback());
    write_private(
        &cache_path,
        &serde_json::to_vec(&cache).map_err(|e| CmdError::io(e.into()))?,
    )
    .map_err(CmdError::io)?;
    let path = dir.join("kill-switch.json");
    write_private(
        &path,
        &serde_json::to_vec(&(interface, sources, peers, lan)).map_err(|e| CmdError::io(e.into()))?,
    )
    .map_err(CmdError::io)?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every server is remembered, not only the selected one, and a full
    /// remember forgets the servers that are gone.
    #[cfg(any(target_os = "macos", windows))]
    #[tokio::test]
    async fn every_server_is_remembered_and_gone_ones_forgotten() {
        let server = |address: &str| {
            let mut server = uniray_core::links::parse_link(
                "vless://00000000-0000-0000-0000-000000000000@192.0.2.1:443?security=tls#s",
            )
            .unwrap();
            server.address = address.into();
            server
        };
        let servers = [server("localhost"), server("192.0.2.9"), server(""), server("localhost")];
        let hosts = every_host(&servers, &[]);
        assert_eq!(
            hosts,
            [("192.0.2.9".to_owned(), 443), ("localhost".to_owned(), 443)]
        );

        let dir = std::env::temp_dir().join(uniray_core::model::new_id());
        std::fs::create_dir(&dir).unwrap();
        let old: BTreeMap<String, BTreeSet<IpAddr>> =
            [("gone.test".to_owned(), BTreeSet::from(["198.51.100.1".parse().unwrap()]))].into();
        std::fs::write(dir.join("kill-switch-hosts.json"), serde_json::to_vec(&old).unwrap()).unwrap();
        // Without prune (a reconnect's few names) the others stay.
        remember(&[("unresolvable.invalid".to_owned(), 443)], &dir, false).await;
        assert!(saved_hosts(&dir).contains_key("gone.test"));
        remember(&hosts, &dir, true).await;
        assert!(!saved_hosts(&dir).contains_key("gone.test"));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Two OpenVPN networks in one run: both gateways are looked up ahead of
    /// the policy, and both servers' addresses are allowed peers.
    #[cfg(any(target_os = "macos", windows))]
    #[tokio::test]
    async fn two_openvpn_gateways_are_both_allowed() {
        let network = |name: &str, host: &str| CorpNetwork {
            id: name.into(),
            name: name.into(),
            profile: format!("client\nremote {host} 1194\n"),
            ..Default::default()
        };
        let corps = [network("a", "vpn-a.test"), network("b", "198.51.100.7")];
        assert_eq!(
            hosts_to_remember(None, &corps),
            [("198.51.100.7".to_owned(), 443), ("vpn-a.test".to_owned(), 443)]
        );

        let dir = std::env::temp_dir().join(uniray_core::model::new_id());
        std::fs::create_dir(&dir).unwrap();
        let config = serde_json::json!({
            "inbounds": [{"protocol":"tun","settings":{"name":"utun9","gateway":["172.19.0.1/30"]}}],
            // Each network's tunnel is a SOCKS outbound on loopback: not a peer itself.
            "outbounds": [
                {"settings":{"address":"192.0.2.5","port":443}},
                {"settings":{"address":"127.0.0.1","port":40200}},
                {"settings":{"address":"127.0.0.1","port":40210}}
            ]
        });
        // What `Runtime::engines` hands over: each engine's way out.
        let engines = ["203.0.113.4:1194", "198.51.100.7:1194"].map(|peer| peer.parse().unwrap()).into();
        let path = prepare(
            &config,
            engines,
            &[("vpn-a.test".into(), "203.0.113.4".parse().unwrap())],
            None,
            &dir,
        )
        .await
        .unwrap();
        let (_, _, peers, lan): (String, BTreeSet<String>, BTreeSet<SocketAddr>, Option<Lan>) =
            serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        for peer in ["203.0.113.4:1194", "198.51.100.7:1194", "192.0.2.5:443"] {
            assert!(peers.contains(&peer.parse().unwrap()), "{peer}");
        }
        assert!(peers.iter().all(|peer| !peer.ip().is_loopback()));
        assert_eq!(lan, None);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_lan_is_the_uplinks_own_narrow_subnet() {
        let uplink = |address: &str, prefix| crate::uplink::Uplink {
            name: "en0".into(),
            kind: "wifi",
            address: address.parse().ok(),
            prefix: Some(prefix),
        };
        let (interface, subnets) = lan_of(&uplink("192.168.119.37", 24));
        assert_eq!(interface.is_some(), cfg!(target_os = "macos"));
        assert_eq!(subnets, ["192.168.119.0/24".to_owned()].into());
        // Too wide (could swallow the corporate ranges) or a host route: nothing.
        assert!(lan_of(&uplink("10.4.5.6", 8)).1.is_empty());
        assert!(lan_of(&uplink("10.4.5.6", 32)).1.is_empty());
    }

    #[test]
    fn the_probe_scope_is_the_servers_ipv4_endpoints() {
        let dir = std::env::temp_dir().join(uniray_core::model::new_id());
        std::fs::create_dir(&dir).unwrap();
        let saved: BTreeMap<String, BTreeSet<IpAddr>> =
            [("vpn.example.com".to_owned(), BTreeSet::from(["198.51.100.1".parse().unwrap(), "2001:db8::1".parse().unwrap()]))].into();
        std::fs::write(dir.join("kill-switch-hosts.json"), serde_json::to_vec(&saved).unwrap()).unwrap();
        let server = |address: &str, port: u16| {
            let link = format!("vless://5783a3e7-e373-51cd-8642-c83782b807c5@{address}:{port}?security=tls#S");
            uniray_core::links::parse_link(&link).unwrap()
        };
        let servers = [server("vpn.example.com", 443), server("203.0.113.7", 8443), server("127.0.0.1", 1080), server("unknown.test", 443)];
        write_probe_scope(&servers, &dir).unwrap();
        let probes: BTreeSet<SocketAddr> = serde_json::from_slice(&std::fs::read(dir.join("kill-switch-probe.json")).unwrap()).unwrap();
        assert_eq!(probes, ["198.51.100.1:443", "203.0.113.7:8443"].map(|probe| probe.parse().unwrap()).into());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    /// Exactly the transports' endpoints: the direct DNS (DoH on 443) is not
    /// among them, or any program could use it to leave the tunnel.
    async fn collects_only_numeric_transport_and_bootstrap_exceptions() {
        let dir = std::env::temp_dir().join(uniray_core::model::new_id());
        std::fs::create_dir(&dir).unwrap();
        let config = serde_json::json!({
            "inbounds": [{"protocol":"tun","settings":{"name":"utun9","gateway":["172.19.0.1/30","fdfe:dcba:9876::1/126"]}}],
            "outbounds": [
                {"settings":{"address":"192.0.2.5","port":443}},
                {"settings":{"vnext":[{"address":"2001:db8::3","port":"8443"}]}},
                {"settings":{"servers":[{"address":"127.0.0.1","port":25000}]}},
                {"streamSettings":{"xhttpSettings":{"extra":{"downloadSettings":{"address":"192.0.2.10","port":1443}}}}}
            ]
        });
        let engine = ["192.0.2.3:1194".parse().unwrap()].into();
        let path = prepare(
            &config,
            engine,
            &[("intranet.test".into(), "192.0.2.3".parse().unwrap())],
            Some((Some("en0".into()), ["192.168.119.0/24".to_owned()].into())),
            &dir,
        )
        .await
        .unwrap();
        let (interface, sources, peers, lan): (String, BTreeSet<String>, BTreeSet<SocketAddr>, Option<Lan>) =
            serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        assert_eq!(interface, "utun9");
        assert_eq!(lan, Some((Some("en0".into()), ["192.168.119.0/24".to_owned()].into())));
        assert_eq!(
            cached_ip(&dir, "intranet.test", false),
            Some("192.0.2.3".parse().unwrap())
        );
        assert_eq!(
            sources,
            ["172.19.0.1/30", "fdfe:dcba:9876::1/126"].map(str::to_owned).into()
        );
        assert_eq!(
            peers,
            [
                "192.0.2.5:443",
                "[2001:db8::3]:8443",
                "192.0.2.10:1443",
                "192.0.2.3:1194"
            ]
            .map(|s| s.parse().unwrap())
            .into()
        );
        std::fs::remove_dir_all(dir).unwrap();
    }
}
