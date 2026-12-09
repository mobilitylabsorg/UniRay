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

pub struct Probe {
    name: String,
    server: IpAddr,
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
        (!name.is_empty() && !name.contains('\0')).then(|| Self {
            name: name.into(),
            server,
        })
    }

    #[cfg(windows)]
    pub fn check(&self) -> io::Result<()> {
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
        let nonce = socket.local_addr()?.port().to_be_bytes();
        let mut query = *b"\x00\x00\x01\x00\x00\x01\x00\x00\x00\x00\x00\x00\x07example\x03com\x00\x00\x01\x00\x01";
        query[..2].copy_from_slice(&nonce);
        socket.send(&query)?;
        let mut reply = [0; 512];
        let len = socket.recv(&mut reply)?;
        if valid_answer(&query, &reply[..len]) {
            Ok(())
        } else {
            Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "DNS did not return a successful answer",
            ))
        }
    }
}

fn valid_answer(query: &[u8], reply: &[u8]) -> bool {
    reply.len() > query.len()
        && reply[..2] == query[..2]
        && reply[2] & 0xfa == 0x80 // Response, normal opcode, not truncated.
        && reply[3] & 0x0f == 0   // NOERROR.
        && reply[4..6] == [0, 1]
        && reply[6..8] != [0, 0]
        && reply[12..query.len()].eq_ignore_ascii_case(&query[12..])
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
            {"protocol":"tun", "settings":{"name":"UniRay TUN","dns":["not-numeric","1.1.1.1"]}}
        ]});
        let probe = Probe::from_value(&config).unwrap();
        assert_eq!(probe.name, "UniRay TUN");
        assert_eq!(probe.server.to_string(), "1.1.1.1");
        assert!(Probe::from_value(&json!({"inbounds": []})).is_none());
    }

    #[test]
    fn dns_readiness_requires_a_matching_successful_response() {
        let query = b"\x12\x34\x01\x00\x00\x01\x00\x00\x00\x00\x00\x00\x07example\x03com\x00\x00\x01\x00\x01";
        let mut answer = query.to_vec();
        answer[2..4].copy_from_slice(&[0x81, 0x80]);
        answer[7] = 1;
        answer.extend(b"\xc0\x0c\x00\x01\x00\x01\x00\x00\x00\x3c\x00\x04\xc0\x00\x02\x01");
        assert!(valid_answer(query, &answer));
        assert!(!valid_answer(query, query));
        answer[3] = 0x82;
        assert!(!valid_answer(query, &answer));
        answer[3] = 0x80;
        answer[0] ^= 1;
        assert!(!valid_answer(query, &answer));
    }
}
