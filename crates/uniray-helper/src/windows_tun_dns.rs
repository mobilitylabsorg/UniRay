use serde_json::Value;
#[cfg(windows)]
use std::io;
use std::net::IpAddr;
#[cfg(windows)]
use std::net::UdpSocket;
#[cfg(windows)]
use std::path::Path;
#[cfg(windows)]
use std::time::Duration;

#[cfg(windows)]
use crate::dns_probe;
#[cfg(windows)]
use crate::tun_failure::TunFailure;

pub struct Probe {
    name: String,
    server: IpAddr,
    /// The adapter's own address, which the core gives it once it is created.
    #[cfg_attr(not(windows), allow(dead_code))]
    address: Option<IpAddr>,
}

/// The Wintun adapter Xray creates for the tunnel is present.
#[cfg(windows)]
pub(crate) fn adapter_exists(name: &str) -> bool {
    interface_index(name).is_ok()
}

impl Probe {
    #[cfg(windows)]
    pub fn from_config(path: &Path) -> io::Result<Self> {
        let config: Value = serde_json::from_reader(std::fs::File::open(path)?)?;
        Self::from_value(&config)
            .ok_or_else(|| io::Error::other("missing TUN interface or numeric DNS server"))
    }

    fn from_value(config: &Value) -> Option<Self> {
        let inbound = config["inbounds"]
            .as_array()?
            .iter()
            .find(|inbound| inbound["protocol"] == "tun")?;
        let settings = &inbound["settings"];
        let name = settings["name"].as_str()?;
        let server = settings["dns"]
            .as_array()?
            .iter()
            .find_map(|entry| entry.as_str()?.parse().ok())?;
        let address = settings["gateway"]
            .as_array()
            .into_iter()
            .flatten()
            .find_map(|entry| entry.as_str()?.split('/').next()?.parse().ok());
        (!name.is_empty() && !name.contains('\0')).then(|| Self {
            name: name.into(),
            server,
            address,
        })
    }

    /// A name resolves through the tunnel.
    #[cfg(windows)]
    pub fn check(&self) -> io::Result<()> {
        if self.ask(dns_probe::A, dns_probe::resolves)? {
            Ok(())
        } else {
            Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "DNS did not return a successful answer",
            ))
        }
    }

    /// What is broken, after [`check`](Self::check) kept failing. The error of
    /// the check does not tell: a silent server and a silent core look alike.
    #[cfg(windows)]
    pub fn failure(&self) -> TunFailure {
        // Twice, as UDP may lose one.
        let answered = (0..2).any(|_| {
            self.ask(dns_probe::TXT, dns_probe::answers)
                .unwrap_or(false)
        });
        TunFailure::of(answered, self.configured())
    }

    /// The adapter exists and has the address of the config.
    #[cfg(windows)]
    fn configured(&self) -> bool {
        let Ok(index) = interface_index(&self.name) else {
            return false;
        };
        self.address
            .is_none_or(|address| has_address(index, address))
    }

    #[cfg(windows)]
    fn ask(&self, kind: u16, accept: fn(&[u8], &[u8]) -> bool) -> io::Result<bool> {
        let index = interface_index(&self.name)?;
        let local = if self.server.is_ipv4() {
            "0.0.0.0:0"
        } else {
            "[::]:0"
        };
        let socket = UdpSocket::bind(local)?;
        bind_to_interface(&socket, self.server, index)?;
        socket.set_read_timeout(Some(Duration::from_millis(650)))?;
        socket.set_write_timeout(Some(Duration::from_millis(250)))?;
        socket.connect((self.server, 53))?;
        let query = dns_probe::query(socket.local_addr()?.port().to_be_bytes(), kind);
        socket.send(&query)?;
        let mut reply = [0; 512];
        let len = socket.recv(&mut reply)?;
        Ok(accept(&query, &reply[..len]))
    }
}

#[cfg(windows)]
fn has_address(index: u32, address: IpAddr) -> bool {
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        GetUnicastIpAddressEntry, MIB_UNICASTIPADDRESS_ROW,
    };
    use windows_sys::Win32::Networking::WinSock::{AF_INET, AF_INET6};

    let mut row = MIB_UNICASTIPADDRESS_ROW {
        InterfaceIndex: index,
        ..Default::default()
    };
    // The union's IPv4 and IPv6 forms both start with the family; octets are
    // in network order as they are.
    match address {
        IpAddr::V4(ip) => {
            row.Address.Ipv4.sin_family = AF_INET;
            row.Address.Ipv4.sin_addr.S_un.S_addr = u32::from_ne_bytes(ip.octets());
        }
        IpAddr::V6(ip) => {
            row.Address.Ipv6.sin6_family = AF_INET6;
            row.Address.Ipv6.sin6_addr.u.Byte = ip.octets();
        }
    }
    // SAFETY: the row lives across the call, its key fields are set.
    unsafe { GetUnicastIpAddressEntry(&mut row) == 0 }
}

#[cfg(windows)]
fn interface_index(name: &str) -> io::Result<u32> {
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        ConvertInterfaceAliasToLuid, ConvertInterfaceLuidToIndex,
    };
    use windows_sys::Win32::NetworkManagement::Ndis::NET_LUID_LH;

    let name: Vec<_> = name.encode_utf16().chain(std::iter::once(0)).collect();
    let mut luid = NET_LUID_LH::default();
    let mut index = 0;
    // SAFETY: the alias is NUL-terminated and the output values live across both calls.
    let status = unsafe { ConvertInterfaceAliasToLuid(name.as_ptr(), &mut luid) };
    if status != 0 {
        return Err(io::Error::from_raw_os_error(status as i32));
    }
    let status = unsafe { ConvertInterfaceLuidToIndex(&luid, &mut index) };
    if status == 0 && index != 0 {
        Ok(index)
    } else if status != 0 {
        Err(io::Error::from_raw_os_error(status as i32))
    } else {
        Err(io::Error::new(
            io::ErrorKind::NotFound,
            "Wintun adapter index is unavailable",
        ))
    }
}

#[cfg(windows)]
fn bind_to_interface(socket: &UdpSocket, server: IpAddr, index: u32) -> io::Result<()> {
    use std::os::windows::io::AsRawSocket;
    use windows_sys::Win32::Networking::WinSock::{
        setsockopt, WSAGetLastError, IPPROTO_IP, IPPROTO_IPV6, IPV6_UNICAST_IF, IP_UNICAST_IF,
    };

    // Winsock expects the IPv4 interface index in network byte order and the
    // IPv6 index in host byte order. Zero would silently select the default route.
    let (level, option, value) = if server.is_ipv4() {
        (IPPROTO_IP, IP_UNICAST_IF, index.to_be_bytes())
    } else {
        (IPPROTO_IPV6, IPV6_UNICAST_IF, index.to_ne_bytes())
    };
    // SAFETY: the socket and option buffer remain valid for winsock.
    let result = unsafe {
        setsockopt(
            socket.as_raw_socket() as usize,
            level,
            option,
            value.as_ptr(),
            value.len() as i32,
        )
    };
    if result == 0 {
        Ok(())
    } else {
        // SAFETY: the calling thread just received the Winsock failure.
        Err(io::Error::from_raw_os_error(unsafe { WSAGetLastError() }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn uses_the_configured_tun_adapter_and_numeric_dns() {
        let config = json!({"inbounds": [
            {"protocol":"mixed", "settings":{"name":"wrong","dns":["8.8.8.8"]}},
            {"protocol":"tun", "settings":{"name":"UniRay TUN","dns":["not-numeric","1.1.1.1"],"gateway":["172.19.0.1/30","fdfe::1/126"]}}
        ]});
        let probe = Probe::from_value(&config).unwrap();
        assert_eq!(probe.name, "UniRay TUN");
        assert_eq!(probe.server.to_string(), "1.1.1.1");
        assert_eq!(probe.address.unwrap().to_string(), "172.19.0.1");
        assert!(Probe::from_value(&json!({"inbounds": []})).is_none());
    }
}
