//! Checks generated configs against a real Xray binary (`xray run -test`).
//!
//! Needs `UNIRAY_XRAY_BIN` (and `XRAY_LOCATION_ASSET` for the geo files);
//! without them the test is skipped, since the binary is not vendored.
//! `scripts/fetch-xray.sh` downloads it and prints both variables.

use std::path::Path;
use std::process::Command;

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use serde_json::{json, Value};
use uniray_core::config::{self, build, build_probe, Bypass, LogSink, Runtime, Tun};
use uniray_core::links::parse_link;
use uniray_core::model::{new_id, RouteAction, RoutingPreset, Routes, Rule, RuleAction, RuleKind, Server, ServiceAction, Settings};
use uniray_core::subscription::parse_response;

const UUID: &str = "5783a3e7-e373-51cd-8642-c83782b807c5";
const PBK: &str = "7xhH4b_VkliBxGulljcyPOH-bYUA2dl-XAdZAsfhk04";

fn links() -> Vec<String> {
    let vmess = json!({
        "v": "2", "ps": "vmess", "add": "vm.example.com", "port": "443", "id": UUID, "aid": "0", "scy": "auto",
        "net": "ws", "type": "none", "host": "vm.example.com", "path": "/v", "tls": "tls",
    });
    vec![
        format!("vless://{UUID}@example.com:443?type=tcp&security=reality&pbk={PBK}&fp=chrome&sni=www.microsoft.com&sid=6ba85179e30d4fc2&spx=%2F&flow=xtls-rprx-vision#reality"),
        format!("vless://{UUID}@203.0.113.7:443?type=ws&security=tls&sni=a.example.com&path=%2Fws&host=a.example.com&alpn=h2%2Chttp%2F1.1&allowInsecure=1#ws"),
        format!("vless://{UUID}@example.com:443?type=grpc&security=tls&sni=a.example.com&serviceName=svc&mode=multi#grpc"),
        format!("vless://{UUID}@example.com:443?type=xhttp&security=reality&pbk={PBK}&sni=a.example.com&path=%2Fx&mode=auto&extra=%7B%22xPaddingBytes%22%3A%22100-1000%22%7D#xhttp"),
        format!("vless://{UUID}@example.com:443?type=httpupgrade&security=tls&sni=a.example.com&path=%2Fu&host=a.example.com#httpupgrade"),
        // Xray refuses VLESS without transport security unless the server is private.
        format!("vless://{UUID}@10.0.0.1:80?type=tcp&headerType=http&host=a.example.com&path=%2F#raw-http"),
        format!("vmess://{}", STANDARD.encode(vmess.to_string())),
        "socks://dXNlcjpwYXNz@127.0.0.1:1080#office".to_owned(),
        "trojan://password@tr.example.com:443?sni=tr.example.com&fp=chrome#trojan".to_owned(),
        format!("ss://{}@ss.example.com:8388#ss", STANDARD.encode("aes-256-gcm:password")),
        "ss://2022-blake3-aes-128-gcm:MTIzNDU2Nzg5MDEyMzQ1Ng%3D%3D@ss.example.com:8388#ss2022".to_owned(),
        "hy2://secret@hy.example.com:443?sni=hy.example.com&obfs=salamander&obfs-password=mask#hysteria".to_owned(),
    ]
}

fn json_subscription_servers() -> Vec<Server> {
    // The legacy layout JSON subscriptions still use: `vnext`, `network`,
    // `publicKey`, plus the removed `allowInsecure`.
    let body = json!([{
        "remarks": "legacy json",
        "dns": { "servers": ["1.1.1.1"] },
        "inbounds": [{ "tag": "socks", "port": 10808, "protocol": "socks" }],
        "outbounds": [
            {
                "tag": "proxy",
                "protocol": "vless",
                "settings": { "vnext": [{ "address": "example.com", "port": 443, "users": [{ "id": UUID, "encryption": "none", "flow": "xtls-rprx-vision" }] }] },
                "streamSettings": {
                    "network": "tcp",
                    "security": "reality",
                    "realitySettings": { "serverName": "www.microsoft.com", "fingerprint": "chrome", "publicKey": PBK, "shortId": "6ba85179e30d4fc2" },
                },
            },
            {
                "tag": "fallback",
                "protocol": "trojan",
                "settings": { "servers": [{ "address": "tr.example.com", "port": 443, "password": "p" }] },
                "streamSettings": { "network": "ws", "security": "tls", "tlsSettings": { "serverName": "tr.example.com", "allowInsecure": true }, "wsSettings": { "path": "/" } },
            },
            { "tag": "direct", "protocol": "freedom" },
            { "tag": "block", "protocol": "blackhole" },
        ],
        "routing": { "domainStrategy": "IPIfNonMatch", "rules": [{ "ip": ["geoip:private"], "outboundTag": "direct" }] },
    }, {
        // A balancer group as panels send it: several outbounds, an observatory
        // feeding the leastPing strategy, and a rule on the provider's inbound.
        "remarks": "balancer",
        "inbounds": [{ "tag": "socks", "port": 10808, "protocol": "socks" }],
        "outbounds": [
            { "tag": "proxy-1", "protocol": "vless", "settings": { "address": "a.example.com", "port": 443, "id": UUID, "encryption": "none", "flow": "xtls-rprx-vision" },
              "streamSettings": { "network": "tcp", "security": "reality", "realitySettings": { "serverName": "www.microsoft.com", "fingerprint": "chrome", "publicKey": PBK, "shortId": "6ba85179e30d4fc2" } } },
            { "tag": "proxy-2", "protocol": "vless", "settings": { "address": "b.example.com", "port": 443, "id": UUID, "encryption": "none" },
              "streamSettings": { "network": "xhttp", "security": "tls", "tlsSettings": { "serverName": "b.example.com" }, "xhttpSettings": { "path": "/x" } } },
            { "tag": "direct", "protocol": "freedom" },
        ],
        "observatory": { "subjectSelector": ["proxy-"], "probeUrl": "https://www.gstatic.com/generate_204", "probeInterval": "1m", "enableConcurrency": true },
        "routing": {
            "balancers": [{ "tag": "auto", "selector": ["proxy-"], "strategy": { "type": "leastPing" }, "fallbackTag": "proxy-1" }],
            "rules": [{ "inboundTag": ["socks"], "balancerTag": "auto" }],
        },
    }])
    .to_string();
    parse_response(200, &Default::default(), &body, true).unwrap().servers
}

fn settings_variants() -> Vec<Settings> {
    let rule = |kind, value: &str, action| Rule { id: new_id(), kind, value: value.into(), action, enabled: true, target: None };
    vec![
        Settings::default(),
        Settings {
            routing_preset: RoutingPreset::Global,
            ipv6: true,
            allow_lan: true,
            proxy_auth: true,
            proxy_user: "user".into(),
            proxy_password: "pass".into(),
            ..Default::default()
        },
        // The network's own DNS as the direct one (provider's DNS).
        Settings { direct_dns: "192.168.1.1".into(), direct_dns_from_network: true, ..Default::default() },
        // Every service of the catalog, so that Xray checks each geosite/geoip tag exists.
        Settings {
            routing_preset: RoutingPreset::Custom,
            custom_routes: Routes { local: RouteAction::Direct, ru: RouteAction::Direct, global: RouteAction::Proxy },
            block_ads: true,
            service_routes: uniray_core::services::CATALOG
                .iter()
                .enumerate()
                .map(|(index, service)| {
                    let action = [ServiceAction::Direct, ServiceAction::Proxy, ServiceAction::Block][index % 3];
                    (service.id.to_owned(), action)
                })
                .collect(),
            ..Default::default()
        },
        Settings {
            routing_preset: RoutingPreset::BypassRu,
            remote_dns: "https://dns.google/dns-query".into(),
            direct_dns: "tcp://77.88.8.8:53".into(),
            log_level: "debug".into(),
            custom_rules: vec![
                rule(RuleKind::Domain, "ads.example.com", RuleAction::Block),
                rule(RuleKind::Domain, "geosite:google", RuleAction::Proxy),
                rule(RuleKind::Domain, "regexp:.*\\.bank\\.example$", RuleAction::Direct),
                rule(RuleKind::Ip, "10.10.0.0/16", RuleAction::Direct),
                rule(RuleKind::Ip, "geoip:cn", RuleAction::Block),
                rule(RuleKind::Process, "chrome.exe", RuleAction::Proxy),
                rule(RuleKind::Process, "C:/Program Files/App/app.exe", RuleAction::Direct),
                rule(RuleKind::Process, "C:/Games/", RuleAction::Block),
            ],
            ..Default::default()
        },
        // Global blocked, RU direct; and global direct with RU through the VPN.
        Settings {
            routing_preset: RoutingPreset::Custom,
            custom_routes: Routes { local: RouteAction::Direct, ru: RouteAction::Direct, global: RouteAction::Block },
            custom_rules: vec![rule(RuleKind::Domain, "x.example", RuleAction::Proxy)],
            ..Default::default()
        },
        Settings {
            routing_preset: RoutingPreset::Custom,
            custom_routes: Routes { local: RouteAction::Block, ru: RouteAction::Proxy, global: RouteAction::Direct },
            custom_rules: vec![rule(RuleKind::Domain, "x.example", RuleAction::Proxy)],
            ..Default::default()
        },
    ]
}

fn runtimes(dir: &Path) -> Vec<Runtime> {
    let log = |name: &str| dir.join(name).to_string_lossy().into_owned();
    let files = LogSink::Files { error: log("error.log"), access: log("access.log") };
    vec![
        Runtime { tun: None, mixed_port: Some(28080), metrics_port: Some(28081), metrics_socket: None, log: LogSink::Stdout, engine: None, corps: Vec::new() },
        Runtime { tun: Some(Tun::Managed { name: "uniraytest0".into(), ipv6: true }), mixed_port: Some(28080), metrics_port: Some(28081), metrics_socket: None, log: LogSink::Stdout, engine: None, corps: Vec::new() },
        Runtime { tun: Some(Tun::External { name: "rmnet3".into() }), mixed_port: None, metrics_port: None, metrics_socket: Some("@uniray-validate-metrics".into()), log: files, engine: None, corps: Vec::new() },
        Runtime { tun: Some(Tun::Transparent { port: 28082 }), mixed_port: None, metrics_port: None, metrics_socket: Some("@uniray-validate-tproxy".into()), log: LogSink::Stdout, engine: None, corps: Vec::new() },
        Runtime {
            tun: Some(Tun::Gateway { name: "uniray0".into(), routes: vec!["8.0.0.0/7".into(), "11.0.0.0/8".into(), "12.0.0.0/6".into()] }),
            mixed_port: Some(28080),
            metrics_port: Some(28081), metrics_socket: None,
            log: LogSink::Stdout,
            engine: None,
            corps: Vec::new(),
        },
    ]
}

fn xray_accepts(xray: &str, dir: &Path, what: &str, config: &Value) {
    let path = dir.join("config.json");
    std::fs::write(&path, serde_json::to_vec_pretty(config).unwrap()).unwrap();
    let output = Command::new(xray).arg("run").arg("-test").arg("-c").arg(&path).output().expect("run xray");
    assert!(
        output.status.success(),
        "xray rejected the config for {what}:\n{}\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
        serde_json::to_string_pretty(config).unwrap(),
    );
}

#[test]
fn xray_accepts_generated_configs() {
    let Ok(xray) = std::env::var("UNIRAY_XRAY_BIN") else {
        eprintln!("UNIRAY_XRAY_BIN is not set, skipping");
        return;
    };
    let dir = std::env::temp_dir().join(format!("uniray-xray-validate-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();

    let mut servers: Vec<Server> = links().iter().map(|link| parse_link(link).unwrap()).collect();
    servers.extend(json_subscription_servers());
    assert_eq!(servers.len(), 14);

    let (settings, runtimes) = (settings_variants(), runtimes(&dir));
    let mut checked = 0;
    for server in &servers {
        for (settings_index, settings) in settings.iter().enumerate() {
            for (runtime_index, runtime) in runtimes.iter().enumerate() {
                let built = build(server, settings, runtime).unwrap();
                let what = format!("{} (settings #{settings_index}, runtime #{runtime_index})", server.name);
                xray_accepts(&xray, &dir, &what, &built.config);
                checked += 1;
            }
        }
    }

    // WireGuard/AmneziaWG: the proxy is a socks outbound to the engine.
    let conf = "[Interface]\nPrivateKey = yAnz5TF+lXXJte14tji3zlMNq+hd2rYUIgJBgB3fBmk=\nAddress = 10.8.0.2/32\nJc = 4\nH1 = 100-200\n\
                [Peer]\nPublicKey = xTIBA5rboUvnH4htodjb6e697QjLERt1NAB4mZqp8Dg=\nEndpoint = 203.0.113.9:51820\n";
    let wireguard = uniray_core::wireguard::server_from_conf(conf).unwrap();
    for block_udp in [false, true] {
        let engine = config::Engine {
            port: 28090,
            user: "uniray".into(),
            pass: "secret".into(),
            bypass: vec![
                Bypass { addr: "203.0.113.9:51820".parse().unwrap(), network: "udp" },
                Bypass { addr: "[2001:db8::9]:443".parse().unwrap(), network: "tcp,udp" },
            ],
            block_udp,
            sniff_excluded: Vec::new(),
        };
        for (runtime_index, runtime) in runtimes.iter().enumerate() {
            let runtime = Runtime { engine: Some(engine.clone()), ..runtime.clone() };
            let built = build(&wireguard, &settings[1], &runtime).unwrap();
            xray_accepts(&xray, &dir, &format!("engine (udp blocked: {block_udp}, runtime #{runtime_index})"), &built.config);
            checked += 1;
        }
    }

    // Naive: no UDP through the engine, plain remote DNS over TCP.
    let naive = parse_link("naive+https://me:pw@203.0.113.9:443#N").unwrap();
    let engine = config::Engine {
        port: 28091,
        user: "uniray".into(),
        pass: "secret".into(),
        bypass: vec![Bypass { addr: "203.0.113.9:443".parse().unwrap(), network: "tcp,udp" }],
        block_udp: true,
        sniff_excluded: vec!["naive.example.com".into()],
    };
    let plain_dns = Settings { remote_dns: "8.8.8.8".into(), ..Default::default() };
    for (runtime_index, runtime) in runtimes.iter().enumerate() {
        let runtime = Runtime { engine: Some(engine.clone()), ..runtime.clone() };
        let built = build(&naive, &plain_dns, &runtime).unwrap();
        // Our DNS servers carry a tag, so routing can pick them out by it (7ef6df8).
        assert_eq!(built.config["dns"]["servers"][0]["address"], "tcp://8.8.8.8");
        assert_eq!(built.config["dns"]["servers"][0]["tag"], "dns-remote");
        xray_accepts(&xray, &dir, &format!("naive (runtime #{runtime_index})"), &built.config);
        checked += 1;
    }

    // The corporate network next to a server: straight, and through a front
    // (the main server, another one).
    let corp_engine = config::Engine {
        port: 28092,
        user: "uniray".into(),
        pass: "secret".into(),
        bypass: vec![Bypass { addr: "198.51.100.5:1195".parse().unwrap(), network: "udp" }],
        block_udp: false,
        sniff_excluded: Vec::new(),
    };
    let other = parse_link("trojan://pw@203.0.113.20:443?security=tls#O").unwrap();
    let fronts = [
        None,
        Some(config::CorpFront { port: 28093, host: "vpn.corp.example".into(), remote_port: 1195, network: "udp", outbound: None }),
        Some(config::CorpFront {
            port: 28093,
            host: "vpn.corp.example".into(),
            remote_port: 443,
            network: "tcp",
            outbound: Some(config::probe_outbound(&other, "x", &settings[1]).unwrap()),
        }),
    ];
    for (front_index, front) in fronts.into_iter().enumerate() {
        let corp = config::Corp {
            engine: config::Engine { bypass: if front.is_some() { Vec::new() } else { corp_engine.bypass.clone() }, ..corp_engine.clone() },
            routes: vec!["192.168.254.0/24".into(), "10.99.0.0/24".into()],
            domains: vec!["domain:corp.test".into()],
            dns: vec!["10.8.0.1".parse().unwrap()],
            front,
            host: None,
        };
        for (server_index, server) in [&servers[0], &wireguard].into_iter().enumerate() {
            for (runtime_index, runtime) in runtimes.iter().enumerate() {
                let engine = (server_index == 1).then(|| config::Engine { port: 28094, ..corp_engine.clone() });
                let runtime = Runtime { engine, corps: vec![corp.clone()], ..runtime.clone() };
                let built = build(server, &settings[1], &runtime).unwrap();
                xray_accepts(&xray, &dir, &format!("corp (front #{front_index}, server #{server_index}, runtime #{runtime_index})"), &built.config);
                checked += 1;
            }
        }
    }

    // Several corporate networks at once, two of them with fronts: every
    // tag and port of theirs must be unique.
    let several: Vec<config::Corp> = (0..3u16)
        .map(|index| config::Corp {
            engine: config::Engine { port: 28100 + index, bypass: if index == 0 { corp_engine.bypass.clone() } else { Vec::new() }, ..corp_engine.clone() },
            routes: vec![format!("10.{index}.0.0/16")],
            domains: vec![format!("domain:corp{index}.test")],
            dns: vec![format!("10.{index}.0.53").parse().unwrap()],
            front: (index > 0).then(|| config::CorpFront {
                port: 28110 + index,
                host: format!("vpn{index}.corp.example"),
                remote_port: 1194,
                network: "udp",
                outbound: (index == 2).then(|| config::probe_outbound(&other, "x", &settings[1]).unwrap()),
            }),
            host: (index == 0).then(|| "vpn0.corp.example".to_owned()),
        })
        .collect();
    for (runtime_index, runtime) in runtimes.iter().enumerate() {
        let runtime = Runtime { corps: several.clone(), ..runtime.clone() };
        let built = build(&servers[0], &settings[1], &runtime).unwrap();
        xray_accepts(&xray, &dir, &format!("three corporate networks (runtime #{runtime_index})"), &built.config);
        let alone = config::build_direct(&settings[1], &runtime);
        xray_accepts(&xray, &dir, &format!("corporate networks without the VPN (runtime #{runtime_index})"), &alone.config);
        checked += 2;
    }

    // Two networks that share address space and domains: their rules are
    // ordered by specificity (one rule and one DNS server per route/domain).
    let nested: Vec<config::Corp> = [("10.0.0.0/8", "domain:corp.test", "10.0.0.53"), ("10.5.0.0/16", "full:vpn.corp.test", "10.5.0.53")]
        .into_iter()
        .enumerate()
        .map(|(index, (route, domain, dns))| config::Corp {
            engine: config::Engine { port: 28120 + index as u16, bypass: Vec::new(), ..corp_engine.clone() },
            routes: vec![route.into()],
            domains: vec![domain.into()],
            dns: vec![dns.parse().unwrap()],
            front: None,
            host: None,
        })
        .collect();
    for (runtime_index, runtime) in runtimes.iter().enumerate() {
        let runtime = Runtime { corps: nested.clone(), ..runtime.clone() };
        let built = build(&servers[0], &settings[1], &runtime).unwrap();
        xray_accepts(&xray, &dir, &format!("nested corporate networks (runtime #{runtime_index})"), &built.config);
        checked += 1;
    }

    let refs: Vec<&Server> = servers.iter().collect();
    let ports: Vec<u16> = (0..refs.len() as u16).map(|index| 29000 + index).collect();
    xray_accepts(&xray, &dir, "delay probe", &build_probe(&refs, &ports, &Settings::default()).unwrap());

    let mut fragment_settings = Settings::default();
    fragment_settings.tls_fragment = true;
    xray_accepts(&xray, &dir, "delay probe with fragment", &build_probe(&refs, &ports, &fragment_settings).unwrap());

    // A provider's config probed as a whole, with and without the fragment.
    for server in servers.iter().filter(|server| matches!(server.source, uniray_core::model::ServerSource::Config(_))) {
        for (index, settings) in [Settings::default(), fragment_settings.clone()].iter().enumerate() {
            let probe = config::build_probe_config(server, 29500 + index as u16, settings).unwrap();
            xray_accepts(&xray, &dir, "delay probe of a provider config", &probe);
        }
    }

    std::fs::remove_dir_all(&dir).ok();
    eprintln!("xray accepted {checked} configs and the probe configs");
}

/// Proxy chains and rule/category targets ("Advanced node settings"), in every
/// mode, with and without the TLS fragmenter.
#[test]
fn xray_accepts_chains_and_targets() {
    let Ok(xray) = std::env::var("UNIRAY_XRAY_BIN") else {
        eprintln!("UNIRAY_XRAY_BIN is not set, skipping");
        return;
    };
    use uniray_core::config::build_with_nodes;
    use uniray_core::model::RouteTargets;

    let dir = std::env::temp_dir().join(format!("uniray-xray-validate-nodes-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let all_links: Vec<Server> = links().iter().map(|link| parse_link(link).unwrap()).collect();
    // reality, ws, grpc, xhttp and httpupgrade, chained one through the next,.
    let mut servers = all_links[..5].to_vec();
    for index in 1..servers.len() {
        servers[index].detour = Some(servers[index - 1].id.clone());
    }
    let (first, last) = (servers[0].clone(), servers[servers.len() - 1].clone());
    for tls_fragment in [false, true] {
        let settings = Settings {
            advanced_nodes: true,
            tls_fragment,
            routing_preset: RoutingPreset::Custom,
            custom_routes: Routes { local: RouteAction::Direct, ru: RouteAction::Proxy, global: RouteAction::Proxy },
            route_targets: RouteTargets { ru: Some(first.id.clone()), global: Some(last.id.clone()), ..Default::default() },
            custom_rules: vec![
                Rule { target: Some(servers[3].id.clone()), ..rule_of(RuleKind::Domain, "geosite:google") },
                Rule { target: Some("removed".into()), ..rule_of(RuleKind::Domain, "x.example") },
            ],
            ..Default::default()
        };
        for runtime in &runtimes(&dir) {
            for main in [&last, &servers[4], &first] {
                let built = build_with_nodes(main, &servers, &settings, runtime).unwrap();
                xray_accepts(&xray, &dir, &format!("chain to {} (fragment {tls_fragment})", main.name), &built.config);
            }
        }
        let refs: Vec<&Server> = servers.iter().collect();
        let ports: Vec<u16> = (0..servers.len() as u16).map(|index| 29000 + index).collect();
        let probe = uniray_core::config::build_probe_in(&refs, &servers, &ports, &settings).unwrap();
        xray_accepts(&xray, &dir, "probe of chained servers", &probe);
    }
}

fn rule_of(kind: RuleKind, value: &str) -> Rule {
    Rule { id: new_id(), kind, value: value.into(), action: RuleAction::Proxy, enabled: true, target: None }
}
