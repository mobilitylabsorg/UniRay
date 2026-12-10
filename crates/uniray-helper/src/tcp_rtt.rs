//! Honest TCP delay under the Kill Switch. The app cannot time a handshake
//! past the tunnel itself while the Kill Switch is armed (PF lets out only
//! the core's group, the Windows firewall only the helper's program and
//! Xray's), and a plain connect is answered by the TUN's own stack in 1-7 ms.
//! This runs in a process the Kill Switch lets out: the connect is bound to
//! the physical interface, timed, and closed. Nothing is ever sent.
//!
//! What it may touch is deliberately narrow: only the IP:port pairs the app
//! hands over (names are resolved by the app), at most [`MAX_TARGETS`] of them
//! per run, never loopback, link-local, multicast, unspecified or broadcast
//! addresses and never port 0. It writes no data to a socket and reads none.

use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::process::ExitCode;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde_json::Value;
use socket2::{Domain, Protocol, SockAddr, Socket, Type};

/// Targets in one run.
pub const MAX_TARGETS: usize = 64;
/// The longest a single target gets.
pub const MAX_TIMEOUT: Duration = Duration::from_secs(10);
/// Connects in flight at once.
const WORKERS: usize = 16;
/// The request is a few kilobytes at most.
const MAX_INPUT: u64 = 64 * 1024;

pub struct Job {
    /// The physical interface to bind to (macOS).
    pub interface: String,
    /// The uplink's IPv4 address to bind to (Windows).
    #[cfg_attr(not(windows), allow(dead_code))]
    pub source: Option<Ipv4Addr>,
    pub targets: Vec<SocketAddr>,
    pub timeout: Duration,
}

/// An address a delay test may connect to.
pub fn allowed(addr: &SocketAddr) -> bool {
    if addr.port() == 0 {
        return false;
    }
    let ip = match addr.ip() {
        IpAddr::V6(ip) => ip.to_ipv4_mapped().map_or(IpAddr::V6(ip), IpAddr::V4),
        ip => ip,
    };
    let link_local = match ip {
        IpAddr::V4(ip) => ip.is_link_local() || ip.is_broadcast(),
        IpAddr::V6(ip) => ip.is_unicast_link_local(),
    };
    !(ip.is_loopback() || ip.is_multicast() || ip.is_unspecified() || link_local)
}

/// Validates the app's request. Anything outside the limits is refused whole.
pub fn parse(input: &[u8]) -> io::Result<Job> {
    let bad = |what: &str| io::Error::new(io::ErrorKind::InvalidInput, what.to_owned());
    let value: Value = serde_json::from_slice(input).map_err(io::Error::other)?;
    let targets = value["targets"].as_array().ok_or_else(|| bad("no targets"))?;
    if targets.len() > MAX_TARGETS {
        return Err(bad("too many targets"));
    }
    let targets = targets
        .iter()
        .map(|target| {
            let ip: IpAddr = target[0].as_str()?.parse().ok()?;
            let port = u16::try_from(target[1].as_u64()?).ok()?;
            Some(SocketAddr::new(ip, port)).filter(allowed)
        })
        .collect::<Option<Vec<_>>>()
        .ok_or_else(|| bad("target not allowed"))?;
    let timeout = Duration::from_millis(value["timeout_ms"].as_u64().ok_or_else(|| bad("no timeout"))?)
        .clamp(Duration::from_millis(100), MAX_TIMEOUT);
    let interface = value["interface"].as_str().unwrap_or_default();
    if interface.len() > 31 || interface.chars().any(|c| c.is_control() || c == '\0') {
        return Err(bad("bad interface"));
    }
    let source = match value["source"].as_str() {
        Some(text) => Some(text.parse().map_err(|_| bad("bad source address"))?),
        None => None,
    };
    Ok(Job { interface: interface.to_owned(), source, targets, timeout })
}

/// Binds `socket` to the physical interface, so that the connect leaves past
/// the tunnel.
fn bind_to_uplink(socket: &Socket, addr: &SocketAddr, job: &Job) -> io::Result<()> {
    #[cfg(target_os = "macos")]
    {
        let name = std::ffi::CString::new(job.interface.as_str()).map_err(io::Error::other)?;
        // SAFETY: `name` is a NUL-terminated string.
        let index = std::num::NonZeroU32::new(unsafe { libc::if_nametoindex(name.as_ptr()) })
            .ok_or_else(io::Error::last_os_error)?;
        if addr.is_ipv4() { socket.bind_device_by_index_v4(Some(index)) } else { socket.bind_device_by_index_v6(Some(index)) }
    }
    #[cfg(windows)]
    {
        // Only an IPv4 source address is known.
        let source = job.source.filter(|_| addr.is_ipv4()).ok_or_else(|| io::Error::other("no IPv4 source address"))?;
        // The source address alone does not keep the connect out of the TUN:
        // its routes win for a public destination. IP_UNICAST_IF does.
        use std::os::windows::io::AsRawSocket;
        use windows_sys::Win32::Networking::WinSock::{setsockopt, IPPROTO_IP, IP_UNICAST_IF};
        let index = interface_index(&job.interface)?.to_be();
        // SAFETY: a live socket and a 4-byte option value.
        let result = unsafe {
            setsockopt(socket.as_raw_socket() as usize, IPPROTO_IP, IP_UNICAST_IF, (&raw const index).cast(), 4)
        };
        if result != 0 {
            return Err(io::Error::last_os_error());
        }
        socket.bind(&SockAddr::from(SocketAddr::from((source, 0))))
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = (socket, addr, job);
        Err(io::Error::other("unsupported platform"))
    }
}

/// The interface index of a Windows adapter by its name (the friendly name).
#[cfg(windows)]
fn interface_index(alias: &str) -> io::Result<u32> {
    use windows_sys::Win32::NetworkManagement::IpHelper::{ConvertInterfaceAliasToLuid, ConvertInterfaceLuidToIndex};
    use windows_sys::Win32::NetworkManagement::Ndis::NET_LUID_LH;

    let wide: Vec<u16> = alias.encode_utf16().chain([0]).collect();
    // SAFETY: plain data, filled in below.
    let mut luid: NET_LUID_LH = unsafe { std::mem::zeroed() };
    // SAFETY: `wide` is NUL-terminated and `luid` is a live output value.
    if unsafe { ConvertInterfaceAliasToLuid(wide.as_ptr(), &mut luid) } != 0 {
        return Err(io::Error::other("unknown interface"));
    }
    let mut index = 0u32;
    // SAFETY: both pointers are live.
    if unsafe { ConvertInterfaceLuidToIndex(&luid, &mut index) } != 0 {
        return Err(io::Error::other("unknown interface"));
    }
    Ok(index)
}

/// One handshake, in milliseconds; the socket closes on return.
fn time_connect(addr: SocketAddr, job: &Job, bound: bool) -> Option<u32> {
    let socket = Socket::new(Domain::for_address(addr), Type::STREAM, Some(Protocol::TCP)).ok()?;
    if bound {
        bind_to_uplink(&socket, &addr, job).ok()?;
    }
    let started = Instant::now();
    socket.connect_timeout(&SockAddr::from(addr), job.timeout).ok()?;
    Some(u32::try_from(started.elapsed().as_millis()).unwrap_or(u32::MAX))
}

fn measure_with(job: &Job, bound: bool) -> Vec<Option<u32>> {
    let results = Mutex::new(vec![None; job.targets.len()]);
    let next = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for _ in 0..WORKERS.min(job.targets.len()) {
            scope.spawn(|| loop {
                let index = next.fetch_add(1, Ordering::Relaxed);
                let Some(addr) = job.targets.get(index) else { break };
                let delay = time_connect(*addr, job, bound);
                results.lock().unwrap()[index] = delay;
            });
        }
    });
    results.into_inner().unwrap()
}

pub fn measure(job: &Job) -> Vec<Option<u32>> {
    measure_with(job, true)
}

/// `uniray-helper --tcp-rtt`: the request on stdin, the answer (one number or
/// `null` per target) on stdout.
pub fn main() -> ExitCode {
    let mut input = Vec::new();
    if io::stdin().take(MAX_INPUT).read_to_end(&mut input).is_err() {
        return ExitCode::FAILURE;
    }
    match parse(&input) {
        Ok(job) => {
            let answer = Value::from(measure(&job).into_iter().map(Value::from).collect::<Vec<_>>());
            let _ = io::stdout().write_all(answer.to_string().as_bytes());
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("uniray-helper: tcp-rtt: {err}");
            ExitCode::from(2)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    fn request(targets: Value) -> Vec<u8> {
        serde_json::to_vec(&serde_json::json!({ "interface": "en0", "timeout_ms": 1000, "targets": targets })).unwrap()
    }

    #[test]
    fn only_public_unicast_targets_pass() {
        for ok in ["1.1.1.1:443", "10.0.0.5:22", "[2606:4700::1111]:443"] {
            assert!(allowed(&ok.parse().unwrap()), "{ok}");
        }
        for bad in [
            "127.0.0.1:443", "[::1]:443", "169.254.1.1:443", "[fe80::1]:443", "224.0.0.1:443", "[ff02::1]:443",
            "0.0.0.0:443", "255.255.255.255:443", "1.1.1.1:0", "[::ffff:127.0.0.1]:443", "[::]:443",
        ] {
            assert!(!allowed(&bad.parse().unwrap()), "{bad}");
        }
    }

    #[test]
    fn request_limits_are_enforced() {
        assert_eq!(parse(&request(serde_json::json!([["1.1.1.1", 443]]))).unwrap().targets.len(), 1);
        let many: Vec<Value> = (0..=MAX_TARGETS).map(|_| serde_json::json!(["1.1.1.1", 443])).collect();
        assert!(parse(&request(Value::from(many))).is_err());
        // One refused target refuses the whole request; so does a name.
        assert!(parse(&request(serde_json::json!([["1.1.1.1", 443], ["127.0.0.1", 443]]))).is_err());
        assert!(parse(&request(serde_json::json!([["example.com", 443]]))).is_err());
        assert!(parse(&request(serde_json::json!([["1.1.1.1", 70000]]))).is_err());
        let long = serde_json::json!({ "interface": "x".repeat(40), "timeout_ms": 1, "targets": [] });
        assert!(parse(&serde_json::to_vec(&long).unwrap()).is_err());
        let slow = serde_json::json!({ "interface": "en0", "timeout_ms": 600000, "targets": [] });
        assert_eq!(parse(&serde_json::to_vec(&slow).unwrap()).unwrap().timeout, MAX_TIMEOUT);
    }

    #[test]
    fn times_a_handshake_and_reports_a_refusal() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let open = listener.local_addr().unwrap();
        let closed = {
            let free = TcpListener::bind("127.0.0.1:0").unwrap();
            free.local_addr().unwrap()
        };
        let job = Job { interface: String::new(), source: None, targets: vec![open, closed], timeout: Duration::from_secs(2) };
        let results = measure_with(&job, false);
        assert!(results[0].is_some_and(|ms| ms < 1000), "{results:?}");
        assert_eq!(results[1], None);
    }
}
