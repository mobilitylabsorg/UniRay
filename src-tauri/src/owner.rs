//! Which app made a connection (desktop): the access log line names the
//! client's socket (`from 127.0.0.1:51514 accepted ...`), and the system knows
//! which process owns that socket. The lookup runs when the line arrives, as a
//! short-lived socket is gone a moment later; every failure is `None`.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// The client socket of an access line: `from tcp:127.0.0.1:5 accepted ...`
/// or `from [::1]:5 accepted ...` -> (tcp?, address, port).
pub fn source_of(text: &str) -> Option<(bool, Option<IpAddr>, u16)> {
    let rest = text.strip_prefix("from ")?;
    let source = rest.split_once(" accepted ")?.0.trim();
    let (tcp, source) = match source.split_once(':') {
        Some(("tcp", rest)) => (true, rest),
        Some(("udp", rest)) => (false, rest),
        _ => (true, source),
    };
    let (host, port) = source.rsplit_once(':')?;
    let port = port.parse().ok()?;
    let ip = host.trim_start_matches('[').trim_end_matches(']').parse().ok();
    // A UDP flow is marked in the destination: `accepted udp:host:53`.
    let udp_target = text.split_once(" accepted ").is_some_and(|(_, rest)| rest.starts_with("udp:"));
    Some((tcp && !udp_target, ip, port))
}

/// Own processes are never the owner of a client socket.
fn is_own(name: &str) -> bool {
    let lower = name.to_lowercase();
    lower.starts_with("uniray") || lower == "xray" || lower == "xray.exe"
}

static CACHE: Mutex<Option<HashMap<(bool, u16), (Instant, String)>>> = Mutex::new(None);
const CACHE_TTL: Duration = Duration::from_millis(1500);
const BUDGET: Duration = Duration::from_millis(40);

/// The name of the process that owns the local socket, if the system says.
pub fn lookup(tcp: bool, ip: Option<IpAddr>, port: u16) -> Option<String> {
    {
        let mut cache = CACHE.lock().ok()?;
        let cache = cache.get_or_insert_with(HashMap::new);
        if cache.len() > 512 {
            cache.retain(|_, (at, _)| at.elapsed() < CACHE_TTL);
        }
        if let Some((at, name)) = cache.get(&(tcp, port)) {
            if at.elapsed() < CACHE_TTL {
                return Some(name.clone());
            }
        }
    }
    let name = platform::lookup(tcp, ip, port, Instant::now() + BUDGET).filter(|name| !name.is_empty() && !is_own(name))?;
    if let Ok(mut cache) = CACHE.lock() {
        cache.get_or_insert_with(HashMap::new).insert((tcp, port), (Instant::now(), name.clone()));
    }
    Some(name)
}

/// The owner of the client socket named by an access log line.
pub fn of_access_line(text: &str) -> Option<String> {
    let (tcp, ip, port) = source_of(text)?;
    lookup(tcp, ip, port)
}

#[cfg(target_os = "linux")]
mod platform {
    use super::*;

    /// One socket of `/proc/net/{tcp,udp}[6]`: (local address, local port, inode).
    pub(super) fn parse_net(text: &str) -> Vec<(Option<IpAddr>, u16, u64)> {
        text.lines()
            .skip(1)
            .filter_map(|line| {
                let mut fields = line.split_whitespace();
                let local = fields.nth(1)?;
                // sl local rem st tx:rx tr:when retrnsmt uid timeout inode
                let inode: u64 = fields.nth(7)?.parse().ok()?;
                let (addr, port) = local.split_once(':')?;
                Some((decode_ip(addr), u16::from_str_radix(port, 16).ok()?, inode))
            })
            .filter(|(_, _, inode)| *inode != 0)
            .collect()
    }

    /// The kernel prints each 32-bit word of the address in host (little) endian.
    fn decode_ip(hex: &str) -> Option<IpAddr> {
        let word = |at: usize| u32::from_str_radix(hex.get(at..at + 8)?, 16).ok().map(|word| word.swap_bytes());
        match hex.len() {
            8 => Some(IpAddr::from(word(0)?.to_be_bytes())),
            32 => {
                let mut bytes = [0u8; 16];
                for index in 0..4 {
                    bytes[index * 4..index * 4 + 4].copy_from_slice(&word(index * 8)?.to_be_bytes());
                }
                Some(IpAddr::from(bytes))
            }
            _ => None,
        }
    }

    /// Of the sockets on `port` the one on `ip` first, so a core socket on
    /// another address with the same port number does not win.
    pub(super) fn inodes(sockets: &[(Option<IpAddr>, u16, u64)], ip: Option<IpAddr>, port: u16) -> Vec<u64> {
        let mut found: Vec<(bool, u64)> = sockets.iter().filter(|s| s.1 == port).map(|s| (ip.is_some() && s.0 == ip, s.2)).collect();
        found.sort_by_key(|(exact, _)| !exact);
        found.into_iter().map(|(_, inode)| inode).collect()
    }

    pub(super) fn lookup(tcp: bool, ip: Option<IpAddr>, port: u16, deadline: Instant) -> Option<String> {
        let files: [&str; 2] = if tcp { ["/proc/net/tcp", "/proc/net/tcp6"] } else { ["/proc/net/udp", "/proc/net/udp6"] };
        let mut sockets = Vec::new();
        for file in files {
            if let Ok(text) = std::fs::read_to_string(file) {
                sockets.extend(parse_net(&text));
            }
        }
        let wanted = inodes(&sockets, ip, port);
        if wanted.is_empty() {
            return None;
        }
        let targets: Vec<String> = wanted.iter().map(|inode| format!("socket:[{inode}]")).collect();
        let mut best: Option<String> = None;
        for entry in std::fs::read_dir("/proc").ok()?.flatten() {
            if Instant::now() > deadline {
                break;
            }
            let file_name = entry.file_name();
            let Some(pid) = file_name.to_str().filter(|name| name.bytes().all(|b| b.is_ascii_digit())) else { continue };
            let Ok(fds) = std::fs::read_dir(format!("/proc/{pid}/fd")) else { continue };
            for fd in fds.flatten() {
                let Ok(link) = std::fs::read_link(fd.path()) else { continue };
                let Some(link) = link.to_str() else { continue };
                if !link.starts_with("socket:[") {
                    continue;
                }
                if let Some(rank) = targets.iter().position(|target| target == link) {
                    let Ok(comm) = std::fs::read_to_string(format!("/proc/{pid}/comm")) else { continue };
                    let comm = comm.trim().to_owned();
                    if is_own(&comm) {
                        continue;
                    }
                    // The first (best matching) socket wins.
                    if rank == 0 {
                        return Some(comm);
                    }
                    best.get_or_insert(comm);
                }
            }
        }
        best
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        const TCP: &str = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode
   0: 0100007F:C8DA 0100007F:01BB 01 00000000:00000000 00:00000000 00000000  1000        0 123456 1 0000000000000000 100 0 0 10 0
   1: 0100007F:1F90 00000000:0000 0A 00000000:00000000 00:00000000 00000000     0        0 0 1 0000000000000000 100 0 0 10 0
   2: 0501A8C0:C8DA 0100007F:01BB 01 00000000:00000000 00:00000000 00000000  1000        0 777 1 0000000000000000 100 0 0 10 0
";
        const TCP6: &str = "  sl  local_address                         remote_address                        st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode
   0: 00000000000000000000000001000000:D431 00000000000000000000000000000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 555 1 0000000000000000 100 0 0 10 0
";

        #[test]
        fn parses_ipv4_sockets_and_skips_inode_zero() {
            let sockets = parse_net(TCP);
            assert_eq!(sockets.len(), 2);
            assert_eq!(sockets[0], (Some("127.0.0.1".parse().unwrap()), 0xC8DA, 123456));
            assert_eq!(sockets[1].0, Some("192.168.1.5".parse().unwrap()));
        }

        #[test]
        fn parses_ipv6_sockets() {
            let sockets = parse_net(TCP6);
            assert_eq!(sockets, vec![(Some("::1".parse().unwrap()), 0xD431, 555)]);
        }

        #[test]
        fn same_port_prefers_the_socket_on_the_address() {
            let sockets = parse_net(TCP);
            assert_eq!(inodes(&sockets, Some("192.168.1.5".parse().unwrap()), 0xC8DA), vec![777, 123456]);
            assert_eq!(inodes(&sockets, Some("127.0.0.1".parse().unwrap()), 0xC8DA), vec![123456, 777]);
            assert!(inodes(&sockets, None, 1).is_empty());
        }
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use super::*;
    use std::ffi::c_void;

    const PROC_PIDLISTFDS: i32 = 1;
    const PROC_PIDFDSOCKETINFO: i32 = 3;
    const PROX_FDTYPE_SOCKET: u32 = 2;
    /// Offsets in `struct socket_fdinfo` (proc_fileinfo 24 bytes, then socket_info).
    const OFF_PROTOCOL: usize = 24 + 156; // soi_protocol
    const OFF_KIND: usize = 24 + 232; // soi_kind
    const OFF_LPORT: usize = 24 + 240 + 4; // soi_proto.pri_in.insi_lport
    const SOCKET_FDINFO_SIZE: usize = 792;

    /// A `socket_fdinfo` buffer -> (tcp?, local port), for an IP socket.
    pub(super) fn socket_port(info: &[u8]) -> Option<(bool, u16)> {
        let int = |at: usize| info.get(at..at + 4).map(|b| i32::from_ne_bytes(b.try_into().unwrap()));
        let kind = int(OFF_KIND)?;
        // SOCKINFO_IN = 1, SOCKINFO_TCP = 2
        if kind != 1 && kind != 2 {
            return None;
        }
        let tcp = match int(OFF_PROTOCOL)? {
            6 => true,
            17 => false,
            _ => return None,
        };
        let port = u16::from_be(int(OFF_LPORT)? as u16);
        Some((tcp, port))
    }

    fn name_of(pid: i32) -> Option<String> {
        let mut buf = vec![0u8; 4096];
        // SAFETY: the buffer is as long as stated.
        let len = unsafe { libc::proc_pidpath(pid, buf.as_mut_ptr() as *mut c_void, buf.len() as u32) };
        if len > 0 {
            let path = String::from_utf8_lossy(&buf[..len as usize]).into_owned();
            return path.rsplit('/').next().map(str::to_owned);
        }
        let len = unsafe { libc::proc_name(pid, buf.as_mut_ptr() as *mut c_void, buf.len() as u32) };
        (len > 0).then(|| String::from_utf8_lossy(&buf[..len as usize]).into_owned())
    }

    pub(super) fn lookup(tcp: bool, _ip: Option<IpAddr>, port: u16, deadline: Instant) -> Option<String> {
        // SAFETY: all buffers are sized by what the calls report.
        unsafe {
            let count = libc::proc_listallpids(std::ptr::null_mut(), 0);
            if count <= 0 {
                return None;
            }
            let mut pids = vec![0i32; count as usize + 64];
            let bytes = libc::proc_listallpids(pids.as_mut_ptr() as *mut c_void, (pids.len() * 4) as i32);
            if bytes <= 0 {
                return None;
            }
            pids.truncate(bytes as usize / 4);
            let mut fds = vec![0u8; 8 * 4096];
            let mut info = vec![0u8; SOCKET_FDINFO_SIZE];
            for pid in pids {
                if Instant::now() > deadline {
                    return None;
                }
                if pid <= 0 {
                    continue;
                }
                let size = libc::proc_pidinfo(pid, PROC_PIDLISTFDS, 0, fds.as_mut_ptr() as *mut c_void, fds.len() as i32);
                if size <= 0 {
                    continue; // another user's process, or gone
                }
                for entry in fds[..size as usize].chunks_exact(8) {
                    let fd = i32::from_ne_bytes(entry[0..4].try_into().unwrap());
                    let kind = u32::from_ne_bytes(entry[4..8].try_into().unwrap());
                    if kind != PROX_FDTYPE_SOCKET {
                        continue;
                    }
                    let got = libc::proc_pidfdinfo(pid, fd, PROC_PIDFDSOCKETINFO, info.as_mut_ptr() as *mut c_void, info.len() as i32);
                    if got < OFF_LPORT as i32 + 4 {
                        continue;
                    }
                    if socket_port(&info) == Some((tcp, port)) {
                        if let Some(name) = name_of(pid).filter(|name| !is_own(name)) {
                            return Some(name);
                        }
                    }
                }
            }
        }
        None
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// A child process (not named like this app) listens; its name comes back.
        #[test]
        fn finds_the_owner_of_a_local_socket() {
            use std::io::BufRead;
            let Ok(mut child) = std::process::Command::new("python3")
                .args(["-c", "import socket,time;s=socket.socket();s.bind(('127.0.0.1',0));s.listen();print(s.getsockname()[1],flush=True);time.sleep(10)"])
                .stdout(std::process::Stdio::piped())
                .spawn()
            else {
                return;
            };
            let mut line = String::new();
            std::io::BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
            let port: u16 = line.trim().parse().unwrap();
            let name = lookup(true, None, port, Instant::now() + Duration::from_secs(5));
            let _ = child.kill();
            assert!(name.expect("owner").to_lowercase().contains("python"));
        }
    }
}

#[cfg(windows)]
mod platform {
    use super::*;
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::NetworkManagement::IpHelper::{GetExtendedTcpTable, GetExtendedUdpTable};
    use windows_sys::Win32::System::Threading::{OpenProcess, QueryFullProcessImageNameW};

    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    const TCP_TABLE_OWNER_PID_ALL: i32 = 5;
    const UDP_TABLE_OWNER_PID: i32 = 1;
    const AF_INET: u32 = 2;
    const AF_INET6: u32 = 23;

    static NAMES: Mutex<Option<HashMap<u32, (Instant, Option<String>)>>> = Mutex::new(None);

    /// (row size, local port offset, pid offset) of the table rows.
    fn layout(tcp: bool, v6: bool) -> (usize, usize, usize) {
        match (tcp, v6) {
            (true, false) => (24, 8, 20),
            (true, true) => (56, 20, 52),
            (false, false) => (12, 4, 8),
            (false, true) => (28, 20, 24),
        }
    }

    /// PIDs of the table's rows whose local port is `port`.
    pub(super) fn pids_in(table: &[u8], tcp: bool, v6: bool, port: u16) -> Vec<u32> {
        let (size, port_at, pid_at) = layout(tcp, v6);
        let Some(count) = table.get(0..4).map(|b| u32::from_ne_bytes(b.try_into().unwrap()) as usize) else { return Vec::new() };
        let mut pids = Vec::new();
        for row in table.get(4..).unwrap_or(&[]).chunks_exact(size).take(count) {
            // The port is in network byte order in the low 16 bits.
            let local = u16::from_be(u32::from_ne_bytes(row[port_at..port_at + 4].try_into().unwrap()) as u16);
            if local == port {
                pids.push(u32::from_ne_bytes(row[pid_at..pid_at + 4].try_into().unwrap()));
            }
        }
        pids
    }

    fn table(tcp: bool, v6: bool) -> Option<Vec<u8>> {
        let family = if v6 { AF_INET6 } else { AF_INET };
        let mut size = 0u32;
        let mut buf: Vec<u8> = Vec::new();
        for _ in 0..4 {
            // SAFETY: `buf` is at least `size` bytes long (or null with size 0).
            let status = unsafe {
                let pointer = if buf.is_empty() { std::ptr::null_mut() } else { buf.as_mut_ptr().cast() };
                if tcp {
                    GetExtendedTcpTable(pointer, &mut size, 0, family, TCP_TABLE_OWNER_PID_ALL, 0)
                } else {
                    GetExtendedUdpTable(pointer, &mut size, 0, family, UDP_TABLE_OWNER_PID, 0)
                }
            };
            match status {
                0 => {
                    buf.truncate(size as usize);
                    return Some(buf);
                }
                122 => buf = vec![0u8; size as usize + 4096], // ERROR_INSUFFICIENT_BUFFER
                _ => return None,
            }
        }
        None
    }

    fn name_of(pid: u32) -> Option<String> {
        if pid == 0 {
            return None;
        }
        if let Ok(mut names) = NAMES.lock() {
            let names = names.get_or_insert_with(HashMap::new);
            names.retain(|_, (at, _)| at.elapsed() < Duration::from_secs(30));
            if let Some((_, name)) = names.get(&pid) {
                return name.clone();
            }
        }
        let name = image_name(pid);
        if let Ok(mut names) = NAMES.lock() {
            names.get_or_insert_with(HashMap::new).insert(pid, (Instant::now(), name.clone()));
        }
        name
    }

    fn image_name(pid: u32) -> Option<String> {
        // SAFETY: the handle is closed below; the buffer length is passed in.
        unsafe {
            let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if handle.is_null() {
                return None;
            }
            let mut buf = vec![0u16; 1024];
            let mut len = buf.len() as u32;
            let ok = QueryFullProcessImageNameW(handle, 0, buf.as_mut_ptr(), &mut len);
            CloseHandle(handle);
            if ok == 0 {
                return None;
            }
            let path = String::from_utf16_lossy(&buf[..len as usize]);
            path.rsplit(['\\', '/']).next().map(str::to_owned)
        }
    }

    pub(super) fn lookup(tcp: bool, _ip: Option<IpAddr>, port: u16, _deadline: Instant) -> Option<String> {
        for v6 in [false, true] {
            let Some(table) = table(tcp, v6) else { continue };
            for pid in pids_in(&table, tcp, v6, port) {
                if let Some(name) = name_of(pid).filter(|name| !is_own(name)) {
                    return Some(name);
                }
            }
        }
        None
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn reads_the_rows_of_a_tcp_table() {
            let mut table = 2u32.to_ne_bytes().to_vec();
            for (port, pid) in [(0xC8DAu16, 4242u32), (80, 7)] {
                let mut row = [0u8; 24];
                row[8..12].copy_from_slice(&u32::from(port.to_be()).to_ne_bytes());
                row[20..24].copy_from_slice(&pid.to_ne_bytes());
                table.extend_from_slice(&row);
            }
            assert_eq!(pids_in(&table, true, false, 0xC8DA), vec![4242]);
            assert!(pids_in(&table, true, false, 1).is_empty());
        }
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
mod platform {
    use super::*;

    pub(super) fn lookup(_tcp: bool, _ip: Option<IpAddr>, _port: u16, _deadline: Instant) -> Option<String> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_client_socket_of_an_access_line() {
        assert_eq!(source_of("from 127.0.0.1:51514 accepted tcp:example.com:443 [mixed -> proxy]"), Some((true, Some("127.0.0.1".parse().unwrap()), 51514)));
        assert_eq!(source_of("from tcp:172.19.0.1:41234 accepted tcp:1.2.3.4:443 [tun >> proxy]"), Some((true, Some("172.19.0.1".parse().unwrap()), 41234)));
        assert_eq!(source_of("from udp:172.19.0.1:5353 accepted udp:8.8.8.8:53 [tun -> direct]"), Some((false, Some("172.19.0.1".parse().unwrap()), 5353)));
        assert_eq!(source_of("from [::1]:9 accepted tcp:x:1 [a -> b]").map(|s| s.2), Some(9));
        assert_eq!(source_of("[Warning] nothing"), None);
    }

    #[test]
    fn own_processes_are_not_owners() {
        assert!(is_own("xray") && is_own("Uniray.exe") && !is_own("chrome.exe"));
    }
}
