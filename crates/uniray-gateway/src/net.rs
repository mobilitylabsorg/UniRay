//! Network plumbing of the container: forwarding, the TUN device, which
//! prefixes go into the tunnel, and delay probes that bypass it.

use std::ffi::CString;
use std::io::Write;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, ToSocketAddrs};

use uniray_core::routes;
use std::time::{Duration, Instant};

/// Never sent into the tunnel: local networks (the LAN whose traffic the
/// container forwards must get its replies the normal way), loopback, link
/// local, CGNAT, multicast and reserved space.
const LOCAL_V4: [&str; 9] = [
    "0.0.0.0/8",
    "10.0.0.0/8",
    "100.64.0.0/10",
    "127.0.0.0/8",
    "169.254.0.0/16",
    "172.16.0.0/12",
    "192.168.0.0/16",
    "224.0.0.0/3",
    "198.18.0.0/15",
];

/// The IPv4 prefixes to route into the tunnel: everything except the local
/// ranges and `also_exclude` (e.g. the container's own DNS servers, so that
/// its system resolver never depends on the tunnel it serves).
pub fn tunnel_routes(also_exclude: &[Ipv4Addr]) -> Vec<String> {
    let mut holes: Vec<(IpAddr, u8)> = LOCAL_V4.iter().filter_map(|cidr| routes::parse_cidr(cidr)).collect();
    holes.extend(also_exclude.iter().map(|ip| (IpAddr::V4(*ip), 32)));
    routes::all_but(false, &holes)
}

/// The routing table and rule priority of `TUN_CLIENTS`.
const CLIENT_TABLE: &str = "7417";
const CLIENT_PRIORITY: &str = "7417";

/// Whether `value` is an IPv4 address or prefix, as `TUN_CLIENTS` takes.
pub fn valid_client(value: &str) -> bool {
    let (ip, len) = value.split_once('/').unwrap_or((value, "32"));
    ip.parse::<Ipv4Addr>().is_ok() && len.parse::<u8>().is_ok_and(|len| len <= 32)
}

/// The `ip` commands that send `clients` into `tun` and nothing else: one
/// rule per client to a table of its own whose default is the tunnel, the
/// local ranges thrown back to the main table so the LAN and the router
/// stay reachable. If the tunnel goes away its route goes with it, and the
/// clients fall through to the normal routes (direct), never to nothing.
pub fn client_routing_commands(tun: &str, clients: &[String]) -> Vec<Vec<String>> {
    let mut commands = vec![vec!["route", "replace", "default", "dev", tun, "table", CLIENT_TABLE]];
    for local in LOCAL_V4 {
        commands.push(vec!["route", "replace", "throw", local, "table", CLIENT_TABLE]);
    }
    let mut commands: Vec<Vec<String>> =
        commands.into_iter().map(|command| command.into_iter().map(str::to_owned).collect()).collect();
    for client in clients.iter().filter(|client| valid_client(client)) {
        commands.push(
            ["rule", "add", "from", client, "lookup", CLIENT_TABLE, "priority", CLIENT_PRIORITY]
                .into_iter()
                .map(str::to_owned)
                .collect(),
        );
    }
    commands
}

fn ip(args: &[String]) -> Result<(), String> {
    let output = std::process::Command::new("ip").args(args).output().map_err(|err| format!("ip: {err}"))?;
    if output.status.success() {
        Ok(())
    } else {
        Err(format!("ip {}: {}", args.join(" "), String::from_utf8_lossy(&output.stderr).trim()))
    }
}

/// Removes what [`client_routing_commands`] added; harmless when nothing is.
pub fn clear_client_routing() {
    let delete: Vec<String> = ["rule", "del", "priority", CLIENT_PRIORITY].into_iter().map(str::to_owned).collect();
    // One rule per client, all at our priority.
    for _ in 0..256 {
        if ip(&delete).is_err() {
            break;
        }
    }
    let _ = ip(&["route", "flush", "table", CLIENT_TABLE].map(str::to_owned));
}

/// Sends `clients` into `tun` once Xray has created it (see
/// [`client_routing_commands`]). Replies from the tunnel to a client come in
/// on `tun` from addresses the main table routes elsewhere, so strict
/// reverse path filtering is relaxed there.
pub fn apply_client_routing(tun: &str, clients: &[String]) -> Result<(), String> {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !std::path::Path::new(&format!("/sys/class/net/{tun}")).exists() {
        if Instant::now() >= deadline {
            return Err(format!("{tun} did not appear"));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    clear_client_routing();
    let _ = std::fs::write(format!("/proc/sys/net/ipv4/conf/{tun}/rp_filter"), b"2");
    for command in client_routing_commands(tun, clients) {
        ip(&command)?;
    }
    Ok(())
}

/// Nameservers of the container (`dns=` of the RouterOS container).
pub fn system_nameservers() -> Vec<Ipv4Addr> {
    std::fs::read_to_string("/etc/resolv.conf")
        .unwrap_or_default()
        .lines()
        .filter_map(|line| line.trim().strip_prefix("nameserver"))
        .filter_map(|ip| ip.trim().parse().ok())
        .collect()
}

/// The interface of the default route, before the tunnel takes over.
pub fn default_interface() -> Option<String> {
    std::fs::read_to_string("/proc/net/route")
        .ok()?
        .lines()
        .skip(1)
        .map(|line| line.split_whitespace().collect::<Vec<_>>())
        .find(|fields| fields.get(1) == Some(&"00000000") && fields.get(7) == Some(&"00000000"))
        .and_then(|fields| fields.first().map(|iface| iface.to_string()))
}

/// The gateway of the default route in `/proc/net/route` text.
fn default_gateway_in(route_table: &str) -> Option<Ipv4Addr> {
    route_table
        .lines()
        .skip(1)
        .map(|line| line.split_whitespace().collect::<Vec<_>>())
        .find(|fields| fields.get(1) == Some(&"00000000") && fields.get(7) == Some(&"00000000"))
        .and_then(|fields| u32::from_str_radix(fields.get(2)?, 16).ok())
        // The kernel prints the address's bytes as a native-order u32.
        .map(|gateway| Ipv4Addr::from(gateway.to_ne_bytes()))
        .filter(|gateway| !gateway.is_unspecified())
}

/// Points the container's resolver at the default gateway when it has none.
/// A RouterOS or Docker container gets an /etc/resolv.conf from its runtime,
/// but an LXC one created from the bare root filesystem (Proxmox, ostype
/// unmanaged) does not, and without it the first subscription fetch cannot
/// resolve anything. Home routers answer DNS on their own address.
pub fn ensure_nameserver() -> Result<Option<Ipv4Addr>, String> {
    if !system_nameservers().is_empty() {
        return Ok(None);
    }
    let routes = std::fs::read_to_string("/proc/net/route").map_err(|err| err.to_string())?;
    let gateway = default_gateway_in(&routes).ok_or("no nameserver and no default route to use as one")?;
    std::fs::write("/etc/resolv.conf", format!("nameserver {gateway}\n"))
        .map_err(|err| format!("cannot write /etc/resolv.conf ({err})"))?;
    Ok(Some(gateway))
}

/// MAC address of an interface; stable for a RouterOS veth.
pub fn mac_address(iface: &str) -> Option<String> {
    std::fs::read_to_string(format!("/sys/class/net/{iface}/address"))
        .ok()
        .map(|mac| mac.trim().to_owned())
        .filter(|mac| !mac.is_empty() && mac != "00:00:00:00:00:00")
}

/// Forwarding must be on for LAN traffic to pass through the container.
/// RouterOS usually has it on already; failing to set it is only logged.
pub fn enable_forwarding() -> Result<(), String> {
    let path = "/proc/sys/net/ipv4/ip_forward";
    if std::fs::read_to_string(path).is_ok_and(|value| value.trim() == "1") {
        return Ok(());
    }
    std::fs::OpenOptions::new()
        .write(true)
        .open(path)
        .and_then(|mut file| file.write_all(b"1"))
        .map_err(|err| format!("cannot enable IPv4 forwarding ({err}); enable it for the container"))
}

/// Creates /dev/net/tun when the container runtime did not provide it.
pub fn ensure_tun_device() -> Result<(), String> {
    let path = "/dev/net/tun";
    if std::path::Path::new(path).exists() {
        return Ok(());
    }
    std::fs::create_dir_all("/dev/net").map_err(|err| err.to_string())?;
    let c_path = CString::new(path).expect("static path");
    // SAFETY: mknod with a valid NUL-terminated path; 10:200 is the TUN device.
    let result = unsafe { libc::mknod(c_path.as_ptr(), libc::S_IFCHR | 0o666, libc::makedev(10, 200)) };
    if result == 0 {
        Ok(())
    } else {
        Err(format!("cannot create {path}: {}", std::io::Error::last_os_error()))
    }
}

/// Time of a TCP handshake with `host:port` in milliseconds, through `iface`
/// rather than the tunnel, or `None` on failure.
pub fn tcp_ping(host: &str, port: u16, iface: Option<&str>, timeout: Duration) -> Option<u64> {
    let addr = (host, port).to_socket_addrs().ok()?.find(SocketAddr::is_ipv4)?;
    let SocketAddr::V4(addr) = addr else { return None };
    // SAFETY: plain socket syscalls on a descriptor this function owns and
    // closes on every path.
    unsafe {
        let fd = libc::socket(libc::AF_INET, libc::SOCK_STREAM | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC, 0);
        if fd < 0 {
            return None;
        }
        let result = (|| {
            if let Some(iface) = iface {
                let name = CString::new(iface).ok()?;
                let bytes = name.as_bytes_with_nul();
                // Without it the probe would measure the tunnel, not the server.
                libc::setsockopt(
                    fd,
                    libc::SOL_SOCKET,
                    libc::SO_BINDTODEVICE,
                    bytes.as_ptr().cast(),
                    bytes.len() as libc::socklen_t,
                );
            }
            let sockaddr = libc::sockaddr_in {
                sin_family: libc::AF_INET as libc::sa_family_t,
                sin_port: port.to_be(),
                sin_addr: libc::in_addr { s_addr: u32::from(*addr.ip()).to_be() },
                sin_zero: [0; 8],
            };
            let started = Instant::now();
            let connected = libc::connect(
                fd,
                (&sockaddr as *const libc::sockaddr_in).cast(),
                std::mem::size_of::<libc::sockaddr_in>() as libc::socklen_t,
            );
            if connected != 0 && std::io::Error::last_os_error().raw_os_error() != Some(libc::EINPROGRESS) {
                return None;
            }
            let mut poll = libc::pollfd { fd, events: libc::POLLOUT, revents: 0 };
            if libc::poll(&mut poll, 1, timeout.as_millis() as libc::c_int) != 1 {
                return None;
            }
            let mut error: libc::c_int = 0;
            let mut len = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
            libc::getsockopt(fd, libc::SOL_SOCKET, libc::SO_ERROR, (&mut error as *mut libc::c_int).cast(), &mut len);
            (error == 0).then(|| started.elapsed().as_millis() as u64)
        })();
        libc::close(fd);
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clients_get_a_table_of_their_own_and_skip_bad_entries() {
        let clients = ["192.168.8.225".to_owned(), "10.1.2.0/24".to_owned(), "tv".to_owned(), "1.2.3.4/40".to_owned()];
        let commands: Vec<String> = client_routing_commands("uniray0", &clients).iter().map(|c| c.join(" ")).collect();
        assert_eq!(commands[0], "route replace default dev uniray0 table 7417");
        assert!(commands.contains(&"route replace throw 192.168.0.0/16 table 7417".to_owned()));
        let rules: Vec<&String> = commands.iter().filter(|c| c.starts_with("rule ")).collect();
        assert_eq!(
            rules,
            [
                "rule add from 192.168.8.225 lookup 7417 priority 7417",
                "rule add from 10.1.2.0/24 lookup 7417 priority 7417",
            ]
        );
        // The rules come last: the table is ready before anything uses it.
        assert!(commands.last().unwrap().starts_with("rule "));
    }

    fn covered(routes: &[String], ip: &str) -> bool {
        routes.iter().any(|route| routes::covers(route, ip.parse().unwrap()))
    }

    #[test]
    fn routes_cover_the_internet_but_not_local_networks() {
        let routes = tunnel_routes(&[]);
        for public in ["1.1.1.1", "8.8.8.8", "77.88.8.8", "172.15.255.255", "172.32.0.1", "192.169.0.1", "223.255.255.255"] {
            assert!(covered(&routes, public), "{public} should go into the tunnel");
        }
        for local in ["10.1.2.3", "192.168.88.10", "172.16.0.1", "172.31.255.254", "127.0.0.1", "100.64.0.1", "169.254.1.1", "239.255.255.250", "255.255.255.255"] {
            assert!(!covered(&routes, local), "{local} must not go into the tunnel");
        }
        // Few enough prefixes for a routing table.
        assert!(routes.len() < 80, "{} routes", routes.len());
    }

    #[test]
    fn default_gateway_comes_from_the_default_route() {
        let table = "Iface\tDestination\tGateway \tFlags\tRefCnt\tUse\tMetric\tMask\t\tMTU\tWindow\tIRTT\n\
                     eth0\t00000000\t010AA8C0\t0003\t0\t0\t0\t00000000\t0\t0\t0\n\
                     eth0\t000AA8C0\t00000000\t0001\t0\t0\t0\t00FFFFFF\t0\t0\t0\n";
        assert_eq!(default_gateway_in(table), Some(Ipv4Addr::new(192, 168, 10, 1)));
        let no_default = "Iface\tDestination\tGateway\n eth0\t000AA8C0\t00000000\t0001\t0\t0\t0\t00FFFFFF\n";
        assert_eq!(default_gateway_in(no_default), None);
    }

    #[test]
    fn extra_addresses_are_carved_out() {
        let routes = tunnel_routes(&["1.1.1.1".parse().unwrap()]);
        assert!(!covered(&routes, "1.1.1.1"));
        assert!(covered(&routes, "1.1.1.2"));
        assert!(covered(&routes, "1.0.0.1"));
    }
}
