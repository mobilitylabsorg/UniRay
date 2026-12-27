//! Whether a server really carries traffic: a small HTTP request through the
//! running core, or through a throwaway one for a server that is not in use.
//! An open port proves little: a blocked server often still accepts TCP.

use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use uniray_core::config;
use uniray_core::engine as core_engine;
use uniray_core::model::{Server, ServerSource, Settings};

use crate::app::{free_port, terminate};
use crate::engine;
use crate::options::Options;

/// The inbound of the running core that the live probe uses. Its lines are
/// kept out of the Connections page.
pub const TAG_IN: &str = "uniray-probe";
const HOST: &str = "cp.cloudflare.com";
const PATH: &str = "/generate_204";
const TIMEOUT: Duration = Duration::from_secs(8);
const START_TIMEOUT: Duration = Duration::from_secs(10);

/// Adds a loopback inbound whose traffic always goes where the server's config
/// sends everything, whatever rules the user has: with "Cloudflare directly"
/// a probe through the ordinary proxy port would call a dead tunnel healthy.
pub fn add_inbound(config: &mut Value, port: u16, proxy_tags: &[String]) {
    let narrowing = ["domain", "ip", "source", "sourcePort", "port", "protocol", "inboundTag", "user", "attrs", "localIP", "localPort", "process"];
    let is_proxy = |rule: &Value| rule["outboundTag"].as_str().is_some_and(|tag| proxy_tags.iter().any(|proxy| proxy == tag));
    let mut route = json!({ "inboundTag": [TAG_IN] });
    let catch_all = config["routing"]["rules"].as_array().into_iter().flatten().find(|rule| {
        !narrowing.iter().any(|key| rule.get(*key).is_some()) && (rule["balancerTag"].is_string() || is_proxy(rule))
    });
    match (catch_all, proxy_tags.first()) {
        (Some(rule), _) if rule["balancerTag"].is_string() => route["balancerTag"] = rule["balancerTag"].clone(),
        (Some(rule), _) => route["outboundTag"] = rule["outboundTag"].clone(),
        (None, Some(tag)) => route["outboundTag"] = json!(tag),
        (None, None) => return,
    }
    if let Some(inbounds) = config["inbounds"].as_array_mut() {
        inbounds.push(json!({ "tag": TAG_IN, "listen": "127.0.0.1", "port": port, "protocol": "http" }));
    }
    if config["routing"]["rules"].is_array() {
        config["routing"]["rules"].as_array_mut().expect("checked").insert(0, route);
    } else {
        config["routing"]["rules"] = json!([route]);
    }
}

/// The time of one request through the HTTP proxy on `port`. Quick failures
/// are tried again until the timeout: a balancer that has just started knows
/// no live server yet.
pub fn request(port: u16) -> Option<u64> {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        let started = Instant::now();
        if attempt(port, deadline) == Some(204) {
            return Some(started.elapsed().as_millis() as u64);
        }
        if Instant::now() + Duration::from_secs(1) >= deadline {
            return None;
        }
        thread::sleep(Duration::from_secs(1));
    }
}

/// The status of the answer. Plain HTTP in the proxy form, so that the status
/// is the site's: to CONNECT Xray says 200 before it has reached anything.
fn attempt(port: u16, deadline: Instant) -> Option<u16> {
    let left = || deadline.checked_duration_since(Instant::now()).filter(|left| !left.is_zero());
    let mut stream = TcpStream::connect_timeout(&SocketAddr::from((Ipv4Addr::LOCALHOST, port)), left()?).ok()?;
    stream.set_write_timeout(left()).ok()?;
    write!(stream, "GET http://{HOST}{PATH} HTTP/1.1\r\nHost: {HOST}\r\nConnection: close\r\n\r\n").ok()?;
    let mut head = Vec::new();
    let mut buffer = [0u8; 64];
    while !head.contains(&b'\n') && head.len() < 256 {
        stream.set_read_timeout(Some(left()?)).ok()?;
        match stream.read(&mut buffer).ok()? {
            0 => break,
            count => head.extend_from_slice(&buffer[..count]),
        }
    }
    status_of(&head)
}

fn status_of(head: &[u8]) -> Option<u16> {
    let line = std::str::from_utf8(head.split(|byte| *byte == b'\n').next()?).ok()?;
    line.strip_prefix("HTTP/1.")?.split_whitespace().nth(1)?.parse().ok()
}

/// Whether [`works`] can send a real request through `server`: a second Xray
/// needs memory that the low-memory setup (`HOT_RULES=0`) does not have; the
/// engine's own probe is small.
pub fn can_verify(options: &Options, server: &Server) -> bool {
    options.hot_rules || matches!(server.source, ServerSource::WireGuard(_) | ServerSource::Naive(_))
}

/// Servers with no TCP port to knock on.
pub fn is_udp(server: &Server) -> bool {
    matches!(server.source, ServerSource::WireGuard(_))
        || server.protocol.starts_with("hysteria")
        || server.protocol.contains("quic")
        || matches!(server.transport.as_str(), "kcp" | "mkcp" | "quic" | "hysteria" | "udp")
}

/// The time of one request through `server`, past the tunnel.
pub fn through(options: &Options, server: &Server, uplink: Option<&str>, dir: &Path) -> Result<u64, String> {
    if let Some(run) = core_engine::prepare(server, free_port()?, false, &options.naive).map_err(|err| err.to_string())? {
        return engine::probe(&options.engine, &run, dir, &server.id).ok_or_else(|| "no answer".into());
    }
    let port = free_port()?;
    let settings = Settings { direct_dns: options.direct_dns.clone(), remote_dns: options.remote_dns.clone(), ..Settings::default() };
    let mut config = if config::probe_needs_own_core(server, &[], &settings) {
        config::build_probe_config(server, port, &settings)
    } else {
        config::build_probe(&[server], &[port], &settings)
    }
    .map_err(|err| err.to_string())?;
    if let Some(uplink) = uplink {
        bind_outbounds(&mut config, uplink);
    }

    let path = dir.join("probe.json");
    std::fs::create_dir_all(dir).map_err(|err| err.to_string())?;
    engine::write_private(&path, &serde_json::to_vec(&config).map_err(|err| err.to_string())?)?;
    let child = Command::new(&options.xray)
        .arg("run")
        .arg("-c")
        .arg(&path)
        .env("GOMEMLIMIT", "24MiB")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    let result = child.map_err(|err| err.to_string()).and_then(|mut child| {
        let deadline = Instant::now() + START_TIMEOUT;
        let ready = loop {
            if let Ok(Some(status)) = child.try_wait() {
                break Err(format!("xray refused the config ({status})"));
            }
            if TcpStream::connect_timeout(&SocketAddr::from((Ipv4Addr::LOCALHOST, port)), Duration::from_millis(200)).is_ok() {
                break Ok(());
            }
            if Instant::now() >= deadline {
                break Err("xray did not start in time".into());
            }
            thread::sleep(Duration::from_millis(100));
        };
        let result = ready.and_then(|()| request(port).ok_or_else(|| "no answer".into()));
        terminate(&mut child);
        result
    });
    let _ = std::fs::remove_file(&path);
    result
}

/// Sends the outbounds out of the physical interface, not into the tunnel of
/// the running core. One that dials through another leaves by that one.
fn bind_outbounds(config: &mut Value, uplink: &str) {
    for outbound in config["outbounds"].as_array_mut().into_iter().flatten() {
        let local = matches!(outbound["protocol"].as_str(), Some("blackhole" | "block" | "dns" | "loopback"));
        let chained = outbound["streamSettings"]["sockopt"]["dialerProxy"].as_str().is_some_and(|tag| !tag.is_empty()) || outbound["proxySettings"]["tag"].is_string();
        if !local && !chained {
            outbound["streamSettings"]["sockopt"]["interface"] = json!(uplink);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_probe_goes_where_everything_goes() {
        let tags = ["proxy".to_owned()];
        // A rule of the user's for some addresses is not "everything".
        let mut plain = json!({ "inbounds": [], "routing": { "rules": [{ "domain": ["domain:cloudflare.com"], "outboundTag": "proxy" }, { "network": "tcp,udp", "outboundTag": "direct" }] } });
        add_inbound(&mut plain, 5, &tags);
        assert_eq!(plain["routing"]["rules"][0], json!({ "inboundTag": [TAG_IN], "outboundTag": "proxy" }));
        assert_eq!(plain["inbounds"][0]["listen"], "127.0.0.1");

        let mut balanced = json!({ "inbounds": [], "routing": { "rules": [{ "ip": ["1.1.1.1"], "outboundTag": "direct" }, { "network": "tcp,udp", "balancerTag": "best" }] } });
        add_inbound(&mut balanced, 5, &tags);
        assert_eq!(balanced["routing"]["rules"][0], json!({ "inboundTag": [TAG_IN], "balancerTag": "best" }));

        let mut bare = json!({ "inbounds": [] });
        add_inbound(&mut bare, 5, &tags);
        assert_eq!(bare["routing"]["rules"][0]["outboundTag"], "proxy");
    }

    #[test]
    fn only_the_sites_own_answer_counts() {
        assert_eq!(status_of(b"HTTP/1.1 204 No Content\r\n"), Some(204));
        assert_eq!(status_of(b"HTTP/1.1 503 Service Unavailable\r\n"), Some(503));
        assert_eq!(status_of(b""), None);
        assert_eq!(status_of(b"junk 204\r\n"), None);
    }

    #[test]
    fn chained_outbounds_are_not_bound() {
        let mut config = json!({ "outbounds": [
            { "protocol": "vless" },
            { "protocol": "vless", "streamSettings": { "sockopt": { "dialerProxy": "hop" } } },
            { "protocol": "blackhole" },
        ] });
        bind_outbounds(&mut config, "eth0");
        assert_eq!(config["outbounds"][0]["streamSettings"]["sockopt"]["interface"], "eth0");
        assert!(config["outbounds"][1]["streamSettings"]["sockopt"].get("interface").is_none());
        assert!(config["outbounds"][2].get("streamSettings").is_none());
    }
}
