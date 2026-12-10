//! Protocol shared by the macOS application and its installed daemon.
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io::{self, BufRead, Read, Write};
use std::net::IpAddr;
use std::os::unix::net::UnixStream;

pub const SUPPORT: &str = "/Library/Application Support/UniRay";
pub const SOCKET: &str = "/Library/Application Support/UniRay/helper.sock";
pub const MAX_MESSAGE: u64 = 16 * 1024 * 1024;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Engine {
    pub mode: String,
    pub config: Value,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "command", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    Status,
    Start {
        config: Value,
        log_path: String,
        policy: Option<Value>,
        engines: Vec<Engine>,
    },
    ReleaseKillSwitch,
    /// A throwaway Xray for delay tests while the Kill Switch is armed: the
    /// service runs the installed `uniray-xray` with `config` as the
    /// approved user, in the Kill Switch's core group (so that the sockets the
    /// test binds past the tunnel are let out), until this connection closes.
    /// It answers `Started`, or `Error`.
    Probe { config: Value },
    /// The TCP handshake time to each of `targets` (addresses, never names),
    /// bound to the physical `interface`, for the delay test while the Kill
    /// Switch is armed. The service connects and closes, nothing is sent; it
    /// refuses loopback, link-local and multicast addresses and more than a
    /// few dozen targets. It answers `TcpRtt`, or `Error`.
    TcpRtt { interface: String, targets: Vec<(IpAddr, u16)>, timeout_ms: u64 },
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Response {
    Ready,
    NeedsApproval,
    /// The digest of the privileged part of the installed copy, as a hex
    /// string: the answer to `Status`.
    Payload(String),
    Started(u32),
    Busy,
    Error(String),
    /// The answer to `TcpRtt`: milliseconds per target, `None` for a failure.
    TcpRtt(Vec<Option<u32>>),
}

pub fn send<T: Serialize>(stream: &mut UnixStream, message: &T) -> io::Result<()> {
    let mut bytes = serde_json::to_vec(message).map_err(io::Error::other)?;
    if bytes.len() as u64 >= MAX_MESSAGE {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "helper message too large",
        ));
    }
    bytes.push(b'\n');
    stream.write_all(&bytes)
}

pub fn receive<T: serde::de::DeserializeOwned>(
    reader: &mut impl BufRead,
    limit: u64,
) -> io::Result<T> {
    let mut line = Vec::new();
    reader.take(limit).read_until(b'\n', &mut line)?;
    if line.last() != Some(&b'\n') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "incomplete helper message",
        ));
    }
    serde_json::from_slice(&line).map_err(io::Error::other)
}
