//! End to end through real Xray processes, entirely on loopback:
//!
//! ```text
//! test --HTTP proxy--> client xray --VLESS--> server xray --> local HTTP server
//!                      (our config)
//! ```
//!
//! Proves that a config generated from a share link carries traffic and that
//! the traffic counters appear where the app reads them. Skipped without
//! `UNIRAY_XRAY_BIN`, see `xray_validate.rs`.

use std::io::{Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream, UdpSocket};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use uniray_core::config::{build, build_direct, Corp, Engine, LogSink, Runtime};
use uniray_core::links::parse_link;
use uniray_core::model::{RoutingPreset, Settings};

const UUID: &str = "5783a3e7-e373-51cd-8642-c83782b807c5";
const BODY: &str = "hello through the tunnel";

struct Xray(Child);

impl Drop for Xray {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn free_port() -> u16 {
    TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap().local_addr().unwrap().port()
}

fn start_xray(xray: &str, dir: &Path, name: &str, config: &Value) -> Xray {
    let path = dir.join(name);
    std::fs::write(&path, serde_json::to_vec_pretty(config).unwrap()).unwrap();
    let child = Command::new(xray)
        .arg("run")
        .arg("-c")
        .arg(&path)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("start xray");
    Xray(child)
}

fn wait_for_port(port: u16) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while TcpStream::connect((Ipv4Addr::LOCALHOST, port)).is_err() {
        assert!(Instant::now() < deadline, "port {port} did not open");
        thread::sleep(Duration::from_millis(50));
    }
}

/// Serves `BODY` to every connection.
///
/// The whole request is read before the answer: a request that comes in two
/// pieces through the proxies and is closed on with its second half unread
/// makes the kernel reset the connection, which can throw the answer away
/// before the proxy reads it (a 503 now and then, in CI too).
fn serve_http() -> u16 {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
            let mut request = Vec::new();
            let mut chunk = [0u8; 2048];
            while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                match stream.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => request.extend_from_slice(&chunk[..n]),
                }
            }
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{BODY}",
                BODY.len()
            );
        }
    });
    port
}

/// `GET url` through an HTTP proxy (or directly when `via` is the origin).
fn http_get(via: u16, url: &str, host: &str) -> String {
    let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, via)).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    write!(stream, "GET {url} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n").unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    response
}

#[test]
fn traffic_flows_and_is_counted() {
    check_vless_traffic(false);
}

#[test]
fn subscription_routes_user_traffic_past_the_provider_api() {
    check_vless_traffic(true);
}

fn check_vless_traffic(subscription: bool) {
    let Ok(xray) = std::env::var("UNIRAY_XRAY_BIN") else {
        eprintln!("UNIRAY_XRAY_BIN is not set, skipping");
        return;
    };
    let dir = std::env::temp_dir().join(format!("uniray-xray-e2e-{subscription}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();

    let origin_port = serve_http();
    let (server_port, mixed_port, metrics_port) = (free_port(), free_port(), free_port());

    let _server = start_xray(
        &xray,
        &dir,
        "server.json",
        &json!({
            "log": { "loglevel": "none" },
            "inbounds": [{
                "listen": "127.0.0.1",
                "port": server_port,
                "protocol": "vless",
                "settings": { "clients": [{ "id": UUID }], "decryption": "none" },
            }],
            // A server-side freedom outbound refuses private targets unless
            // told otherwise, and the origin lives on loopback.
            "outbounds": [{
                "protocol": "freedom",
                "settings": { "finalRules": [{ "action": "allow", "ip": ["127.0.0.0/8"] }] },
            }],
        }),
    );
    wait_for_port(server_port);

    // Plain VLESS is allowed towards a private address, which loopback is.
    let server = if subscription {
        let provider = json!([{
            "api": { "tag": "api", "services": ["StatsService"] },
            "inbounds": [
                {"tag":"provider-api","protocol":"dokodemo-door"},
                {"tag":"provider-socks","protocol":"socks"}
            ],
            "outbounds": [
                {"tag":"drop","protocol":"blackhole"},
                {"tag":"upstream","protocol":"vless","settings":{
                    "vnext":[{"address":"127.0.0.1","port":server_port,"users":[{"id":UUID,"encryption":"none"}]}]
                }}
            ],
            "routing":{"rules":[
                {"type":"field","inboundTag":["provider-api"],"outboundTag":"api"},
                {"type":"field","inboundTag":["provider-socks"],"outboundTag":"upstream"}
            ]}
        }]);
        let (mut servers, errors) = uniray_core::subscription::parse_body(&provider.to_string());
        assert!(errors.is_empty());
        assert_eq!(servers.len(), 1);
        let server = servers.pop().unwrap();
        assert_eq!((server.protocol.as_str(), server.address.as_str(), server.port), ("vless", "127.0.0.1", server_port));
        server
    } else {
        parse_link(&format!("vless://{UUID}@127.0.0.1:{server_port}?type=tcp&security=none#local")).unwrap()
    };
    // The origin is on loopback too; route it through the proxy regardless.
    let settings = Settings { routing_preset: RoutingPreset::Global, ..Default::default() };
    let runtime = Runtime {
        tun: None,
        mixed_port: Some(mixed_port),
        metrics_port: Some(metrics_port), metrics_socket: None,
        log: LogSink::Stdout,
        engine: None,
        corps: Vec::new(),
    };
    let built = build(&server, &settings, &runtime).unwrap();
    let _client = start_xray(&xray, &dir, "client.json", &built.config);
    wait_for_port(mixed_port);
    wait_for_port(metrics_port);

    let origin = format!("127.0.0.1:{origin_port}");
    let response = http_get(mixed_port, &format!("http://{origin}/"), &origin);
    assert!(response.starts_with("HTTP/1.1 200"), "unexpected response: {response}");
    assert!(response.ends_with(BODY), "unexpected response: {response}");

    // Counters are flushed when the connection closes.
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let metrics = http_get(metrics_port, "/debug/vars", &format!("127.0.0.1:{metrics_port}"));
        let body = metrics.split_once("\r\n\r\n").expect("metrics response body").1;
        let body = &body[body.find('{').expect("JSON in metrics body")..=body.rfind('}').unwrap()];
        let vars: Value = serde_json::from_str(body).expect("metrics JSON");
        let counters = &vars["stats"]["outbound"][built.proxy_tags[0].as_str()];
        // Only the downlink is asserted: the request rides along with the
        // VLESS handshake, which Xray does not count as uplink.
        if counters["downlink"].as_u64().unwrap_or(0) >= BODY.len() as u64 {
            break;
        }
        assert!(Instant::now() < deadline, "no traffic counted: {}", vars["stats"]);
        thread::sleep(Duration::from_millis(100));
    }

    std::fs::remove_dir_all(&dir).ok();
}

/// The counters socket (Android) is a tunnel inbound, which Xray closes only
/// after the client ends its side. A reader that waits for EOF must do so.
#[cfg(unix)]
#[test]
fn metrics_socket_answers_and_closes() {
    use std::net::Shutdown;
    use std::os::unix::net::UnixStream;

    let Ok(xray) = std::env::var("UNIRAY_XRAY_BIN") else {
        eprintln!("UNIRAY_XRAY_BIN is not set, skipping");
        return;
    };
    let dir = std::env::temp_dir().join(format!("uniray-xray-sock-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let socket = dir.join("m.sock");

    let server = parse_link(&format!("vless://{UUID}@127.0.0.1:{}?type=tcp&security=none#local", free_port())).unwrap();
    let runtime = Runtime {
        tun: None,
        mixed_port: Some(free_port()),
        metrics_port: None,
        metrics_socket: Some(socket.to_string_lossy().into_owned()),
        log: LogSink::Stdout,
        engine: None,
        corps: Vec::new(),
    };
    let settings = Settings { routing_preset: RoutingPreset::Global, ..Default::default() };
    let built = build(&server, &settings, &runtime).unwrap();
    let _client = start_xray(&xray, &dir, "client.json", &built.config);

    let deadline = Instant::now() + Duration::from_secs(10);
    let mut stream = loop {
        match UnixStream::connect(&socket) {
            Ok(stream) => break stream,
            Err(_) if Instant::now() < deadline => thread::sleep(Duration::from_millis(50)),
            Err(err) => panic!("metrics socket did not open: {err}"),
        }
    };
    stream.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    stream.write_all(b"GET /debug/vars HTTP/1.0\r\nHost: localhost\r\n\r\n").unwrap();
    stream.shutdown(Shutdown::Write).unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).expect("the core closes the socket after answering");
    assert!(response.starts_with("HTTP/1.0 200"), "unexpected response: {response}");
    assert!(response.contains("\"stats\""), "no stats in: {response}");

    std::fs::remove_dir_all(&dir).ok();
}

/// A DNS server on loopback that answers every A query with `ip`, or that the
/// name does not exist. Returns its port.
fn serve_dns(ip: Option<Ipv4Addr>) -> u16 {
    let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = socket.local_addr().unwrap().port();
    thread::spawn(move || {
        let mut packet = [0u8; 1500];
        while let Ok((len, from)) = socket.recv_from(&mut packet) {
            // Header and the question, up to the name's end, type and class.
            let end = 12 + packet[12..len].iter().position(|byte| *byte == 0).unwrap() + 5;
            let mut answer = packet[..end].to_vec();
            answer[2..12].copy_from_slice(&[0x81, if ip.is_some() { 0x80 } else { 0x83 }, 0, 1, 0, ip.is_some() as u8, 0, 0, 0, 0]);
            if let Some(ip) = ip {
                answer.extend([0xc0, 12, 0, 1, 0, 1, 0, 0, 1, 44, 0, 4]);
                answer.extend(ip.octets());
            }
            let _ = socket.send_to(&answer, from);
        }
    });
    port
}

/// Asks the DNS server on `port` for the A record of `name`: the answer's
/// rcode and first address, or `None` without an answer in `timeout`.
fn lookup(port: u16, name: &str, timeout: Duration) -> Option<(u8, Option<Ipv4Addr>)> {
    let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    socket.set_read_timeout(Some(timeout)).unwrap();
    let mut query = vec![0x12, 0x34, 1, 0, 0, 1, 0, 0, 0, 0, 0, 0];
    for label in name.split('.') {
        query.push(label.len() as u8);
        query.extend(label.as_bytes());
    }
    query.extend([0, 0, 1, 0, 1]);
    socket.send_to(&query, (Ipv4Addr::LOCALHOST, port)).unwrap();
    let mut answer = [0u8; 1500];
    let len = socket.recv(&mut answer).ok()?;
    let ip = (answer[7] > 0).then(|| Ipv4Addr::new(answer[len - 4], answer[len - 3], answer[len - 2], answer[len - 1]));
    Some((answer[3] & 15, ip))
}

/// A corporate name is for the corporate DNS alone. Asking the network's DNS
/// when the corporate one does not answer (its tunnel is still connecting) or
/// does not know the name gave the public answer - no such name, or the
/// site's public address, which the system then kept for the record's TTL -
/// and told the network's DNS the company's internal names.
#[test]
fn corporate_names_never_resolve_through_the_networks_dns() {
    let Ok(xray) = std::env::var("UNIRAY_XRAY_BIN") else {
        eprintln!("UNIRAY_XRAY_BIN is not set, skipping");
        return;
    };
    let dir = std::env::temp_dir().join(format!("uniray-xray-e2e-corp-dns-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let public = Ipv4Addr::new(203, 0, 113, 7);
    let internal = Ipv4Addr::new(10, 8, 0, 31);
    let network_dns = serve_dns(Some(public));

    // The client's DNS on a loopback port, as the TUN's hijack would have it.
    let start_client = |name: &str, engine_port: u16| {
        let corp = Corp {
            engine: Engine { port: engine_port, user: "c".into(), pass: "cp".into(), bypass: Vec::new(), block_udp: false, sniff_excluded: Vec::new() },
            routes: vec!["10.8.0.0/24".into()],
            domains: vec!["domain:corp.test".into()],
            dns: vec!["10.8.0.1".parse().unwrap(), "10.8.0.2".parse().unwrap()],
            front: None,
            host: None,
        };
        let settings = Settings { routing_preset: RoutingPreset::Global, direct_dns: "127.0.0.1".into(), ..Default::default() };
        let runtime = Runtime { corps: vec![corp], ..Default::default() };
        let mut config = build_direct(&settings, &runtime).config;
        // Free for TCP and UDP, the inbound takes both.
        let port = std::iter::repeat_with(free_port).find(|port| UdpSocket::bind((Ipv4Addr::LOCALHOST, *port)).is_ok()).unwrap();
        config["inbounds"] = json!([{
            "tag": "dns-in", "listen": "127.0.0.1", "port": port, "protocol": "tunnel",
            "settings": { "address": "1.1.1.1", "port": 53, "network": "tcp,udp" },
        }]);
        config["outbounds"].as_array_mut().unwrap().push(json!({ "tag": "dns-out", "protocol": "dns" }));
        config["routing"]["rules"].as_array_mut().unwrap().insert(0, json!({ "inboundTag": ["dns-in"], "outboundTag": "dns-out" }));
        let servers = config["dns"]["servers"].as_array_mut().unwrap();
        // The default server, tagged since 7ef6df8: only its port changes, the tag routes it.
        let last = servers.last_mut().unwrap();
        assert_eq!(last["address"], "127.0.0.1");
        last["port"] = json!(network_dns);
        let client = start_xray(&xray, &dir, name, &config);
        wait_for_port(port);
        (client, port)
    };
    // The corporate tunnel: a SOCKS server that takes everything to its DNS.
    let start_tunnel = |name: &str, port: u16, dns: u16| {
        let tunnel = start_xray(&xray, &dir, name, &json!({
            "log": { "loglevel": "none" },
            "inbounds": [{
                "listen": "127.0.0.1", "port": port, "protocol": "socks",
                "settings": { "auth": "password", "accounts": [{ "user": "c", "pass": "cp" }], "udp": true, "ip": "127.0.0.1" },
            }],
            "outbounds": [{
                "protocol": "freedom",
                "settings": { "redirect": format!("127.0.0.1:{dns}"), "finalRules": [{ "action": "allow", "ip": ["127.0.0.0/8"] }] },
            }],
        }));
        wait_for_port(port);
        tunnel
    };

    // The tunnel is down: no public answer, however long it takes.
    let tunnel_port = free_port();
    let (_client, dns) = start_client("down.json", tunnel_port);
    assert_eq!(lookup(dns, "site.test", Duration::from_secs(5)), Some((0, Some(public))));
    let answer = lookup(dns, "site.corp.test", Duration::from_secs(12));
    assert!(answer.is_none_or(|(_, ip)| ip.is_none()), "with the tunnel down: {answer:?}");
    // It comes up: the internal address at once.
    let _tunnel = start_tunnel("up.json", tunnel_port, serve_dns(Some(internal)));
    assert_eq!(lookup(dns, "site.corp.test", Duration::from_secs(5)), Some((0, Some(internal))));

    // The corporate DNS does not know the name: that is the answer.
    let tunnel_port = free_port();
    let _tunnel = start_tunnel("unknown-tunnel.json", tunnel_port, serve_dns(None));
    let (_client, dns) = start_client("unknown.json", tunnel_port);
    assert_eq!(lookup(dns, "nosuch.corp.test", Duration::from_secs(12)), Some((3, None)));

    std::fs::remove_dir_all(&dir).ok();
}
