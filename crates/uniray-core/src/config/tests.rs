use serde_json::json;

use super::*;
use crate::links::parse_link;
use crate::model::{new_id, RoutingPreset, Rule, RuleAction, RuleKind};

const VLESS: &str = "vless://5783a3e7-e373-51cd-8642-c83782b807c5@vpn.example.com:443?security=tls&sni=vpn.example.com#S";
const VLESS_IP: &str = "vless://5783a3e7-e373-51cd-8642-c83782b807c5@203.0.113.7:443?security=tls&sni=vpn.example.com#S";

fn proxy_runtime() -> Runtime {
    Runtime {
        tun: None,
        mixed_port: Some(10808),
        metrics_port: Some(10809), metrics_socket: None,
        log: LogSink::Files { error: "/tmp/error.log".into(), access: "/tmp/access.log".into() },
        engine: None,
        corps: Vec::new(),
    }
}

fn tags(config: &Value, section: &str) -> Vec<String> {
    config[section]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["tag"].as_str().unwrap().to_owned())
        .collect()
}

#[test]
fn proxy_mode_config() {
    let server = parse_link(VLESS).unwrap();
    let built = build(&server, &Settings::default(), &proxy_runtime()).unwrap();
    let config = &built.config;

    assert_eq!(built.proxy_tags, ["proxy"]);
    assert_eq!(tags(config, "inbounds"), ["mixed"]);
    assert_eq!(tags(config, "outbounds"), ["proxy", "direct", "block"]);
    assert_eq!(config["inbounds"][0]["listen"], "127.0.0.1");
    assert_eq!(config["inbounds"][0]["port"], 10808);

    // The server's own domain is resolved by the direct DNS (DoH), through
    // `direct`: encrypted and off the path, so it cannot be hijacked.
    assert_eq!(config["outbounds"][0]["streamSettings"]["sockopt"]["domainStrategy"], "UseIPv4");
    assert_eq!(
        config["dns"]["servers"],
        json!([
            { "address": "https://8.8.8.8/dns-query", "domains": ["full:vpn.example.com"], "skipFallback": true, "tag": "dns-direct" },
            { "address": "https://1.1.1.1/dns-query", "tag": "dns-remote" },
        ])
    );
    assert_eq!(
        config["routing"]["rules"],
        json!([
            { "inboundTag": ["dns-direct"], "outboundTag": "direct" },
            { "inboundTag": ["dns-remote"], "outboundTag": "proxy" },
            { "domain": ["geosite:private"], "outboundTag": "direct" },
            { "ip": ["geoip:private"], "outboundTag": "direct" },
        ])
    );

    assert_eq!(
        config["log"],
        json!({ "loglevel": "warning", "error": "/tmp/error.log", "access": "/tmp/access.log" })
    );
    assert_eq!(config["metrics"]["listen"], "127.0.0.1:10809");
    assert_eq!(config["policy"]["system"]["statsOutboundDownlink"], true);
}

#[test]
fn ip_server_needs_no_dns_bootstrap() {
    let server = parse_link(VLESS_IP).unwrap();
    let settings = Settings { routing_preset: RoutingPreset::Global, ..Default::default() };
    let config = build(&server, &settings, &proxy_runtime()).unwrap().config;
    assert!(config["outbounds"][0]["streamSettings"].get("sockopt").is_none());
    assert_eq!(config["dns"]["servers"], json!([{ "address": "https://1.1.1.1/dns-query", "tag": "dns-remote" }]));
}

#[test]
fn lan_and_ipv6_settings() {
    let server = parse_link(VLESS_IP).unwrap();
    let settings = Settings { allow_lan: true, ipv6: true, ..Default::default() };
    let config = build(&server, &settings, &proxy_runtime()).unwrap().config;
    assert_eq!(config["inbounds"][0]["listen"], "0.0.0.0");
    assert_eq!(config["dns"]["queryStrategy"], "UseIP");
    assert_eq!(config["outbounds"][1]["streamSettings"]["sockopt"]["domainStrategy"], "UseIP");
}

#[test]
fn bypass_ru_resolves_ru_domains_directly() {
    let server = parse_link(VLESS_IP).unwrap();
    let settings = Settings {
        routing_preset: RoutingPreset::BypassRu,
        custom_rules: vec![Rule {
            id: new_id(),
            kind: RuleKind::Domain,
            value: "bank.example".into(),
            action: RuleAction::Direct,
            enabled: true,
            target: None,
        }],
        ..Default::default()
    };
    let config = build(&server, &settings, &proxy_runtime()).unwrap().config;
    assert_eq!(
        config["dns"]["servers"][0]["domains"],
        json!(["domain:bank.example", "geosite:category-ru", "domain:ru", "domain:su", "domain:xn--p1ai"])
    );
    let rules = config["routing"]["rules"].as_array().unwrap();
    assert_eq!(rules[2], json!({ "domain": ["domain:bank.example"], "outboundTag": "direct" }));
    assert_eq!(rules.last().unwrap(), &json!({ "ip": ["geoip:ru"], "outboundTag": "direct" }));
}

#[test]
fn managed_tun_hijacks_dns_and_routes_everything() {
    let server = parse_link(VLESS).unwrap();
    let runtime = Runtime { tun: Some(Tun::Managed { name: "uniray0".into(), ipv6: true }), ..proxy_runtime() };
    let config = build(&server, &Settings::default(), &runtime).unwrap().config;

    assert_eq!(tags(&config, "inbounds"), ["mixed", "tun"]);
    assert_eq!(tags(&config, "outbounds"), ["proxy", "direct", "block", "dns-out"]);
    let tun = &config["inbounds"][1]["settings"];
    assert_eq!(tun["name"], "uniray0");
    assert_eq!(tun["autoSystemRoutingTable"], json!(["0.0.0.0/0", "::/0"]));
    assert_eq!(tun["autoOutboundsInterface"], "auto");
    assert_eq!(
        config["routing"]["rules"][0],
        json!({ "inboundTag": ["tun"], "port": "53", "outboundTag": "dns-out" })
    );
}

#[test]
fn managed_tun_without_system_ipv6_has_no_ipv6_address_or_routes() {
    let server = parse_link(VLESS).unwrap();
    let runtime = Runtime { tun: Some(Tun::Managed { name: "uniray0".into(), ipv6: false }), ..proxy_runtime() };
    let config = build(&server, &Settings::default(), &runtime).unwrap().config;
    let tun = &config["inbounds"][1]["settings"];
    assert_eq!(tun["gateway"], json!([TUN_ADDRESS_V4]));
    assert_eq!(tun["autoSystemRoutingTable"], json!(["0.0.0.0/0"]));
}

#[test]
fn external_tun_leaves_the_interface_to_the_os() {
    let server = parse_link(VLESS).unwrap();
    let runtime = Runtime { tun: Some(Tun::External { name: "rmnet3".into() }), mixed_port: None, log: LogSink::Stdout, ..proxy_runtime() };
    let config = build(&server, &Settings::default(), &runtime).unwrap().config;
    assert_eq!(tags(&config, "inbounds"), ["tun"]);
    // Logging to stdout is Xray's default: no paths in the config.
    assert_eq!(config["log"], json!({ "loglevel": "warning" }));
    // An explicit name keeps Xray from enumerating interfaces to pick one.
    assert_eq!(config["inbounds"][0]["settings"], json!({ "name": "rmnet3", "mtu": 1500 }));
}

#[test]
fn transparent_inbound_captures_with_tproxy_and_shares_the_routing() {
    let server = parse_link(VLESS).unwrap();
    let runtime = Runtime { tun: Some(Tun::Transparent { port: 12345 }), mixed_port: None, log: LogSink::Stdout, ..proxy_runtime() };
    let config = build(&server, &Settings::default(), &runtime).unwrap().config;

    // No interface: a single dokodemo-door inbound, tagged like the TUN.
    assert_eq!(tags(&config, "inbounds"), ["tun"]);
    let inbound = &config["inbounds"][0];
    assert_eq!(inbound["protocol"], "dokodemo-door");
    // Not reachable from the network.
    assert_eq!(inbound["listen"], "127.0.0.1");
    assert_eq!(inbound["port"], 12345);
    assert_eq!(inbound["settings"], json!({ "network": "tcp,udp", "followRedirect": true }));
    assert_eq!(inbound["streamSettings"]["sockopt"]["tproxy"], "tproxy");
    // DNS arriving through the capture inbound is still answered by the core.
    assert_eq!(
        config["routing"]["rules"][0],
        json!({ "inboundTag": ["tun"], "port": "53", "outboundTag": "dns-out" })
    );
}

fn config_server(config: Value) -> Server {
    Server {
        id: new_id(),
        name: "custom".into(),
        protocol: "vless".into(),
        address: "vpn.example.com".into(),
        port: 443,
        transport: "raw".into(),
        security: "tls".into(),
        source: ServerSource::Config(config),
        link: None,
        subscription_id: None,
        delay_ms: None,
        detour: None,
        warnings: Vec::new(),
    }
}

#[test]
fn full_config_keeps_provider_routing() {
    let source = json!({
        "remarks": "custom",
        "api": { "tag": "api" },
        "inbounds": [{ "tag": "socks", "port": 1080, "protocol": "socks" }],
        "outbounds": [
            { "tag": "main", "protocol": "vless", "settings": { "address": "vpn.example.com", "port": 443, "id": "x", "encryption": "none" } },
            { "protocol": "trojan", "settings": { "address": "b.example.com", "port": 443, "password": "p" } },
            { "tag": "direct", "protocol": "freedom" },
        ],
        "routing": { "rules": [{ "domain": ["geosite:google"], "outboundTag": "main" }] },
        "policy": { "levels": { "0": { "handshake": 4 } } },
    });
    let runtime = Runtime { tun: Some(Tun::External { name: "rmnet3".into() }), ..proxy_runtime() };
    let built = build(&config_server(source), &Settings::default(), &runtime).unwrap();
    let config = &built.config;

    assert_eq!(built.proxy_tags, ["main", "out-1"]);
    assert_eq!(tags(config, "inbounds"), ["mixed", "tun"]);
    assert_eq!(tags(config, "outbounds"), ["main", "out-1", "direct", "dns-out", "block"]);
    assert!(config.get("api").is_none());
    assert_eq!(
        config["routing"]["rules"],
        json!([
            { "inboundTag": ["tun"], "port": "53", "outboundTag": "dns-out" },
            { "inboundTag": ["tun"], "ip": ["224.0.0.0/4", "255.255.255.255/32", "ff00::/8"], "outboundTag": "block" },
            { "inboundTag": ["tun"], "network": "udp", "port": "137,138,1900,5353,5355", "outboundTag": "block" },
            // The core resolves the servers through the direct DNS (DoH), directly.
            { "inboundTag": ["dns-direct"], "outboundTag": "direct" },
            { "domain": ["geosite:google"], "outboundTag": "main" },
        ])
    );
    assert_eq!(
        config["dns"]["servers"][0],
        json!({ "address": "https://8.8.8.8/dns-query", "domains": ["full:vpn.example.com", "full:b.example.com"], "skipFallback": true, "tag": "dns-direct" })
    );
    assert_eq!(config["outbounds"][0]["streamSettings"]["sockopt"]["domainStrategy"], "UseIPv4");
    assert_eq!(config["outbounds"][1]["streamSettings"]["sockopt"]["domainStrategy"], "UseIPv4");
    // Not a proxy, not touched.
    assert!(config["outbounds"][2].get("streamSettings").is_none());
    // Existing policy is extended, not replaced.
    assert_eq!(config["policy"]["levels"]["0"]["handshake"], 4);
    assert_eq!(config["policy"]["system"]["statsOutboundUplink"], true);
}

#[test]
fn full_config_without_outbounds_is_rejected() {
    let err = build(&config_server(json!({ "outbounds": [] })), &Settings::default(), &proxy_runtime()).unwrap_err();
    assert_eq!(err, Error::InvalidConfig("no outbounds".into()));
}

#[test]
fn probe_config_wires_each_server_to_its_port() {
    let (a, b) = (parse_link(VLESS).unwrap(), parse_link(VLESS_IP).unwrap());
    let config = build_probe(&[&a, &b], &[20001, 20002], &Settings::default()).unwrap();
    assert_eq!(tags(&config, "inbounds"), ["in-0", "in-1"]);
    assert_eq!(tags(&config, "outbounds"), ["out-0", "out-1"]);
    assert_eq!(config["inbounds"][1]["port"], 20002);
    assert_eq!(config["outbounds"][1]["settings"]["address"], "203.0.113.7");
    assert_eq!(config["routing"]["rules"][1], json!({ "inboundTag": ["in-1"], "outboundTag": "out-1" }));
}

#[test]
fn tls_fragment_emits_fragment_outbound_and_wires_dialer_proxy() {
    let server = parse_link(VLESS).unwrap();
    let mut settings = Settings::default();
    settings.tls_fragment = true;
    let built = build(&server, &settings, &proxy_runtime()).unwrap();
    let config = &built.config;

    assert_eq!(tags(config, "outbounds"), ["proxy", "direct", "block", "fragment"]);
    assert_eq!(config["outbounds"][0]["streamSettings"]["sockopt"]["dialerProxy"], "fragment");
    assert_eq!(config["outbounds"][3]["protocol"], "freedom");
    assert_eq!(config["outbounds"][3]["settings"]["fragment"]["packets"], "tlshello");
    assert_eq!(config["outbounds"][3]["settings"]["fragment"]["length"], "100-200");
    assert_eq!(config["outbounds"][3]["settings"]["fragment"]["interval"], "10-20");

    // Also verify probe config attaches fragment
    let probe = build_probe(&[&server], &[20001], &settings).unwrap();
    assert_eq!(tags(&probe, "outbounds"), ["out-0", "fragment"]);
    assert_eq!(probe["outbounds"][0]["streamSettings"]["sockopt"]["dialerProxy"], "fragment");
}

#[test]
fn tls_fingerprint_overrides_client_hello_fingerprint() {
    let server = parse_link(VLESS).unwrap();

    // Default "auto" leaves it untouched
    let default_built = build(&server, &Settings::default(), &proxy_runtime()).unwrap();
    let default_stream = &default_built.config["outbounds"][0]["streamSettings"];
    assert_eq!(default_stream.get("tlsSettings").and_then(|s| s.get("fingerprint")), None);

    // Explicit fingerprint applies to tlsSettings
    let mut settings = Settings::default();
    settings.tls_fingerprint = "randomized".into();
    let built = build(&server, &settings, &proxy_runtime()).unwrap();
    let stream = &built.config["outbounds"][0]["streamSettings"];
    assert_eq!(stream["tlsSettings"]["fingerprint"], "randomized");

    // Also applies to probe configs
    let probe = build_probe(&[&server], &[20001], &settings).unwrap();
    assert_eq!(probe["outbounds"][0]["streamSettings"]["tlsSettings"]["fingerprint"], "randomized");
}

#[test]
fn dpi_tweaks_apply_tcp_fast_open_and_allow_insecure() {
    let server = parse_link(VLESS).unwrap();
    let mut settings = Settings::default();
    settings.tcp_fast_open = true;
    settings.allow_insecure = true;

    let built = build(&server, &settings, &proxy_runtime()).unwrap();
    let stream = &built.config["outbounds"][0]["streamSettings"];
    assert_eq!(stream["sockopt"]["tcpFastOpen"], true);
    assert_eq!(stream["tlsSettings"]["allowInsecure"], true);
}

/// The shape Remnawave and similar panels use for balancer groups.
fn balancer_config() -> Value {
    json!({
        "remarks": "🌐 Balanced",
        "inbounds": [
            { "tag": "socks", "port": 10808, "protocol": "socks" },
            { "tag": "http", "port": 10809, "protocol": "http" },
            { "tag": "api", "port": 10085, "protocol": "dokodemo-door" },
        ],
        "outbounds": [
            { "tag": "proxy-1", "protocol": "vless", "settings": { "address": "a.example.com", "port": 443, "id": "x", "encryption": "none" } },
            { "tag": "proxy-2", "protocol": "vless", "settings": { "address": "b.example.com", "port": 443, "id": "x", "encryption": "none" } },
            { "tag": "direct", "protocol": "freedom" },
        ],
        "observatory": { "subjectSelector": ["proxy-"], "probeUrl": "https://www.gstatic.com/generate_204", "probeInterval": "1m" },
        "routing": {
            "balancers": [{ "tag": "auto", "selector": ["proxy-"], "strategy": { "type": "leastPing" }, "fallbackTag": "proxy-1" }],
            "rules": [
                { "inboundTag": ["api"], "outboundTag": "api" },
                { "inboundTag": ["socks", "http"], "balancerTag": "auto" },
            ],
        },
        "api": { "tag": "api", "services": ["StatsService"] },
    })
}

#[test]
fn balancer_config_keeps_observatory_and_follows_our_inbounds() {
    let server = Server { protocol: "balancer".into(), ..config_server(balancer_config()) };
    let runtime = Runtime { tun: Some(Tun::Managed { name: "rmnet3".into(), ipv6: true }), ..proxy_runtime() };
    let config = build(&server, &Settings::default(), &runtime).unwrap().config;

    // The balancer needs the observatory's measurements to pick a server.
    assert_eq!(config["observatory"]["subjectSelector"], json!(["proxy-"]));
    assert_eq!(config["routing"]["balancers"][0]["tag"], "auto");
    assert!(config.get("api").is_none());

    let rules = config["routing"]["rules"].as_array().unwrap();
    // [0] answers DNS from the tunnel, [1], [2] drop local discovery, [3]
    // resolves the servers directly.
    assert_eq!(rules[3]["outboundTag"], "direct");
    // The provider's inbounds are gone; the rule now takes traffic from ours.
    assert_eq!(rules[4], json!({ "inboundTag": ["mixed", "tun"], "balancerTag": "auto" }));
    assert!(rules.iter().all(|rule| rule["outboundTag"] != "api"));
}

#[test]
fn gateway_tun_routes_only_the_given_prefixes() {
    let server = parse_link(VLESS).unwrap();
    let routes = vec!["8.0.0.0/7".to_owned(), "11.0.0.0/8".to_owned()];
    let runtime = Runtime { tun: Some(Tun::Gateway { name: "uniray0".into(), routes: routes.clone() }), ..proxy_runtime() };
    let config = build(&server, &Settings::default(), &runtime).unwrap().config;
    let tun = &config["inbounds"][1]["settings"];
    assert_eq!(tun["autoSystemRoutingTable"], json!(routes));
    assert_eq!(tun["gateway"], json!([TUN_ADDRESS_V4]));
    assert_eq!(tun["autoOutboundsInterface"], "auto");
    // DNS arriving through the tunnel is still answered by the core.
    assert_eq!(config["routing"]["rules"][0]["outboundTag"], "dns-out");
}

#[test]
fn routed_tun_leaves_routing_to_the_caller() {
    let server = parse_link(VLESS).unwrap();
    let runtime = Runtime { tun: Some(Tun::Routed { name: "uniray0".into() }), mixed_port: None, ..proxy_runtime() };
    let config = build(&server, &Settings::default(), &runtime).unwrap().config;
    let tun = &config["inbounds"][0];
    assert_eq!(tun["tag"], "tun");
    assert_eq!(tun["settings"]["name"], "uniray0");
    // IPv6 off by default: only the v4 address, so systems without IPv6 work.
    assert_eq!(tun["settings"]["gateway"], json!([TUN_ADDRESS_V4]));
    // No routes and no interface binding: Android's policy routing is the
    // caller's to set up, and Xray's automatic setup would get it wrong.
    assert!(tun["settings"].get("autoSystemRoutingTable").is_none());
    assert!(tun["settings"].get("autoOutboundsInterface").is_none());
    // DNS arriving through the tunnel is still answered by the core.
    assert_eq!(config["routing"]["rules"][0]["outboundTag"], "dns-out");

    let settings = Settings { ipv6: true, ..Default::default() };
    let config = build(&server, &settings, &runtime).unwrap().config;
    assert_eq!(config["inbounds"][0]["settings"]["gateway"], json!([TUN_ADDRESS_V4, TUN_ADDRESS_V6]));
}

#[test]
fn proxy_everything_drops_split_routing_and_geodata() {
    let mut config = json!({
        "outbounds": [
            { "tag": "proxy-1", "protocol": "vless" },
            { "tag": "direct", "protocol": "freedom" },
            { "tag": "block", "protocol": "blackhole" },
        ],
        "dns": {
            "hosts": { "dns.example": "1.1.1.1" },
            "servers": [
                { "address": "https://ai-dns.example/dns-query", "domains": ["geosite:category-ai-!cn"], "skipFallback": true },
                { "address": "77.88.8.8", "domains": ["domain:ya.ru"], "expectIPs": ["geoip:ru"] },
                { "address": "https://1.1.1.1/dns-query", "expectIPs": ["geoip:!private"] },
                "8.8.8.8",
            ],
        },
        "routing": { "rules": [
            { "protocol": ["bittorrent"], "outboundTag": "block" },
            { "domain": ["geosite:category-ads-all"], "outboundTag": "block" },
            { "ip": ["geoip:private"], "outboundTag": "direct" },
            { "domain": ["domain:vk.com", "domain:ya.ru"], "outboundTag": "direct" },
            { "domain": ["domain:netflix.com"], "outboundTag": "proxy-1" },
            { "network": "tcp,udp", "balancerTag": "auto" },
            { "network": "tcp", "outboundTag": "proxy-1" },
        ] },
    });
    proxy_everything(&mut config, "https://1.1.1.1/dns-query");
    assert_eq!(
        config["routing"]["rules"],
        json!([
            // The provider's policy stays; a geo-based block cannot.
            { "protocol": ["bittorrent"], "outboundTag": "block" },
            { "network": "tcp,udp", "balancerTag": "auto" },
            { "network": "tcp", "outboundTag": "proxy-1" },
        ])
    );
    assert_eq!(config["dns"]["servers"], json!([{ "address": "https://1.1.1.1/dns-query" }, "8.8.8.8"]));
    assert_eq!(config["dns"]["hosts"], json!({ "dns.example": "1.1.1.1" }));
    assert!(!config.to_string().contains("geoip:") && !config.to_string().contains("geosite:"));
}

#[test]
fn proxy_everything_falls_back_to_a_dns_server() {
    let mut config = json!({
        "outbounds": [{ "tag": "proxy", "protocol": "vless" }],
        "dns": { "servers": [{ "address": "77.88.8.8", "domains": ["geosite:category-ru"] }] },
    });
    proxy_everything(&mut config, "https://1.1.1.1/dns-query");
    assert_eq!(config["dns"]["servers"], json!(["https://1.1.1.1/dns-query"]));
}

#[test]
fn provider_servers_by_ip_need_no_bootstrap() {
    let source = json!({
        "outbounds": [{ "tag": "proxy", "protocol": "vless", "settings": { "address": "203.0.113.7", "port": 443, "id": "x", "encryption": "none" } }],
    });
    let built = build(&config_server(source), &Settings::default(), &proxy_runtime()).unwrap();
    assert!(built.config.get("dns").is_none());
    assert!(built.config["outbounds"][0].get("streamSettings").is_none());
}

#[test]
fn proxy_everything_never_falls_back_to_direct() {
    let mut config = json!({
        "outbounds": [
            { "tag": "direct", "protocol": "freedom" },
            { "tag": "proxy-de", "protocol": "vless" },
            { "tag": "proxy-fi", "protocol": "vless" },
        ],
        "routing": {
            "balancers": [
                { "tag": "auto", "selector": ["proxy"], "strategy": { "type": "leastLoad" }, "fallbackTag": "direct" },
                { "tag": "pinned", "selector": ["proxy-fi"], "fallbackTag": "proxy-fi" },
            ],
            "rules": [{ "network": "tcp,udp", "balancerTag": "auto" }],
        },
    });
    proxy_everything(&mut config, "https://1.1.1.1/dns-query");
    assert_eq!(config["routing"]["balancers"][0]["fallbackTag"], "proxy-de");
    // A fallback that already is a server stays.
    assert_eq!(config["routing"]["balancers"][1]["fallbackTag"], "proxy-fi");
}

#[test]
fn local_proxy_can_require_a_password() {
    let server = parse_link(VLESS_IP).unwrap();
    let open = build(&server, &Settings::default(), &proxy_runtime()).unwrap().config;
    assert_eq!(open["inbounds"][0]["settings"], json!({ "udp": true }));

    let settings = Settings {
        proxy_auth: true,
        proxy_user: "me".into(),
        proxy_password: "secret".into(),
        ..Default::default()
    };
    let locked = build(&server, &settings, &proxy_runtime()).unwrap().config;
    assert_eq!(
        locked["inbounds"][0]["settings"],
        json!({ "auth": "password", "accounts": [{ "user": "me", "pass": "secret" }], "udp": true })
    );
}

#[test]
fn every_install_gets_its_own_proxy_password() {
    let (a, b) = (Settings::default(), Settings::default());
    assert_eq!(a.proxy_password.len(), 16);
    assert_ne!(a.proxy_password, b.proxy_password);
    assert!(!a.proxy_auth);
}

#[test]
fn balancer_exit_is_named_after_the_matching_server() {
    let balancer = Server { protocol: "balancer".into(), ..config_server(json!({
        "outbounds": [
            { "tag": "proxy", "protocol": "vless", "settings": { "vnext": [{ "address": "nl.example.com", "port": 443, "users": [] }] } },
            { "tag": "proxy-2", "protocol": "vless", "settings": { "address": "ee.example.com", "port": 8443, "id": "x" } },
            { "tag": "direct", "protocol": "freedom" },
        ],
    })) };
    let named = |name: &str, address: &str, port: u16| Server {
        name: name.into(),
        address: address.into(),
        port,
        ..parse_link(VLESS).unwrap()
    };
    let servers = vec![
        balancer.clone(),
        named("🇳🇱 Shoggoth", "nl.example.com", 443),
        named("🇪🇪 Ctulhu (other port)", "ee.example.com", 443),
        named("🇪🇪 Ctulhu", "ee.example.com", 8443),
    ];
    let name = |tag: &str| exit_server(&servers, &balancer, tag).map(|server| server.name.as_str());
    assert_eq!(name("proxy"), Some("🇳🇱 Shoggoth"));
    assert_eq!(name("proxy-2"), Some("🇪🇪 Ctulhu"));
    assert_eq!(name("direct"), None);
    assert_eq!(name("missing"), None);
    // A plain server is its own exit.
    assert_eq!(exit_server(&servers, &servers[1], "proxy"), None);
}

#[test]
fn metrics_can_live_on_a_unix_socket() {
    let server = parse_link(VLESS).unwrap();
    let runtime = Runtime {
        tun: Some(Tun::External { name: "rmnet3".into() }),
        mixed_port: None,
        metrics_port: Some(10809),
        metrics_socket: Some("/data/user/0/app/files/run/m.sock".into()),
        log: LogSink::Stdout,
        engine: None,
        corps: Vec::new(),
    };
    let config = build(&server, &Settings::default(), &runtime).unwrap().config;
    // No port anywhere: the metrics service is reached through the socket.
    assert_eq!(config["metrics"], json!({ "tag": "metrics" }));
    assert_eq!(tags(&config, "inbounds"), ["tun", "uniray-metrics"]);
    assert_eq!(config["inbounds"][1]["listen"], "/data/user/0/app/files/run/m.sock");
    assert_eq!(config["routing"]["rules"][0], json!({ "inboundTag": ["uniray-metrics"], "outboundTag": "metrics" }));
    assert_eq!(config["policy"]["system"]["statsOutboundUplink"], true);
}

fn engine_server() -> Server {
    let conf = "[Interface]\nPrivateKey = yAnz5TF+lXXJte14tji3zlMNq+hd2rYUIgJBgB3fBmk=\nAddress = 10.8.0.2/32\nJc = 4\n\
                [Peer]\nPublicKey = xTIBA5rboUvnH4htodjb6e697QjLERt1NAB4mZqp8Dg=\nEndpoint = 203.0.113.9:51820\nAllowedIPs = 0.0.0.0/0\n";
    crate::wireguard::server_from_conf(conf).unwrap()
}

fn engine(block_udp: bool) -> Engine {
    Engine {
        port: 40123,
        user: "u".into(),
        pass: "p".into(),
        bypass: vec![Bypass { addr: "203.0.113.9:51820".parse().unwrap(), network: "udp" }],
        block_udp,
        sniff_excluded: Vec::new(),
    }
}

#[test]
fn engine_servers_go_through_a_socks_outbound() {
    let server = engine_server();
    // Without its engine there is nothing to build.
    assert!(build(&server, &Settings::default(), &proxy_runtime()).is_err());

    let runtime = Runtime { tun: Some(Tun::Managed { name: "rmnet3".into(), ipv6: true }), engine: Some(engine(false)), ..proxy_runtime() };
    let built = build(&server, &Settings::default(), &runtime).unwrap();
    let config = built.config;
    assert_eq!(built.proxy_tags, ["proxy"]);
    assert_eq!(
        config["outbounds"][0],
        json!({ "tag": "proxy", "protocol": "socks", "sendThrough": "127.0.0.1",
                "settings": { "address": "127.0.0.1", "port": 40123, "user": "u", "pass": "p" } })
    );
    let rules = config["routing"]["rules"].as_array().unwrap();
    // The engine's own packets to the server leave directly, right after the
    // DNS hijack, ahead of every user rule.
    assert_eq!(rules[0]["port"], "53");
    assert_eq!(
        rules[1],
        json!({ "ip": ["203.0.113.9/32"], "port": "51820", "network": "udp", "outboundTag": "direct" })
    );
    assert!(!rules.iter().any(|rule| rule["outboundTag"] == "block" && rule["network"] == "udp" && rule.get("inboundTag").is_none()));
    // Nothing to keep from sniffing.
    assert!(config["inbounds"].as_array().unwrap().iter().all(|inbound| inbound["sniffing"].get("domainsExcluded").is_none()));
}

#[test]
fn the_tun_leaves_the_engine_servers_address_out() {
    let tun_routes = |engine: Engine| {
        let runtime = Runtime { tun: Some(Tun::Managed { name: "utun9".into(), ipv6: true }), engine: Some(engine), ..proxy_runtime() };
        let config = build(&engine_server(), &Settings::default(), &runtime).unwrap().config;
        let tun = config["inbounds"].as_array().unwrap().iter().find(|inbound| inbound["tag"] == "tun").unwrap().clone();
        serde_json::from_value::<Vec<String>>(tun["settings"]["autoSystemRoutingTable"].clone()).unwrap()
    };
    let routes = tun_routes(engine(false));
    let covered = |ip: &str| routes.iter().any(|route| crate::routes::covers(route, ip.parse().unwrap()));
    assert!(!covered("203.0.113.9"), "the engine's server goes the system's way");
    assert!(covered("203.0.113.8") && covered("1.1.1.1") && covered("2606:4700::1111"));
    // The local link's multicast and broadcast stay with the system's own
    // routes: Xray cannot add `224.0.0.0/4` where the OS has it already.
    assert!(!covered("224.0.0.251") && !covered("239.255.255.250") && !covered("255.255.255.255") && !covered("ff02::fb"));
    assert!(covered("223.255.255.255") && covered("fe80::1"));
    assert!(!routes.iter().any(|route| matches!(route.as_str(), "224.0.0.0/4" | "255.255.255.255/32" | "ff00::/8")));
    assert_eq!(tunnel_routes(None), ["0.0.0.0/0", "::/0"]);
}

#[test]
fn the_tun_routes_do_not_clash_with_another_vpn() {
    // Another VPN on the machine usually takes this set, and a duplicate
    // route is an error on macOS and Windows: the tunnel would not start.
    const USUAL: [&str; 9] = [
        "0.0.0.0/1",
        "1.0.0.0/8",
        "2.0.0.0/7",
        "4.0.0.0/6",
        "8.0.0.0/5",
        "16.0.0.0/4",
        "32.0.0.0/3",
        "64.0.0.0/2",
        "128.0.0.0/1",
    ];
    let runtime =
        Runtime { tun: Some(Tun::Managed { name: "utun9".into(), ipv6: true }), engine: Some(engine(false)), ..proxy_runtime() };
    let config = build(&engine_server(), &Settings::default(), &runtime).unwrap().config;
    let tun = config["inbounds"].as_array().unwrap().iter().find(|inbound| inbound["tag"] == "tun").unwrap();
    let routes: Vec<String> = serde_json::from_value(tun["settings"]["autoSystemRoutingTable"].clone()).unwrap();
    assert!(routes.iter().all(|route| !USUAL.contains(&route.as_str())), "{routes:?}");
    assert_eq!(routes.iter().filter(|route| crate::routes::covers(route, "1.1.1.1".parse().unwrap())).count(), 1);
}

#[test]
fn sniffing_keeps_the_engine_servers_address() {
    // naive's own TLS to the server carries its name; sniffed, the name would
    // replace the address the bypass rule matches, and the connection would go
    // to the proxy: back into the engine.
    let engine = Engine { sniff_excluded: vec!["naive.example.com".into()], ..engine(true) };
    let runtime = Runtime { tun: Some(Tun::Managed { name: "rmnet3".into(), ipv6: true }), engine: Some(engine), ..proxy_runtime() };
    let config = build(&engine_server(), &Settings::default(), &runtime).unwrap().config;
    let inbounds = config["inbounds"].as_array().unwrap();
    assert!(inbounds.iter().any(|inbound| inbound["tag"] == "tun"));
    for inbound in inbounds.iter().filter(|inbound| inbound.get("sniffing").is_some()) {
        assert_eq!(inbound["sniffing"]["domainsExcluded"], json!(["naive.example.com"]), "{}", inbound["tag"]);
    }
}

#[test]
fn sniffing_only_picks_the_route() {
    // A sniffed name must not replace the address the app connected to: an
    // RTSP `OPTIONS` (an HTTP method to the sniffer) carries an unrelated
    // `Host`, and the connection would go there instead of the LAN host.
    let server = parse_link(VLESS).unwrap();
    let runtime = Runtime { tun: Some(Tun::Managed { name: "utun9".into(), ipv6: false }), ..proxy_runtime() };
    let config = build(&server, &Settings::default(), &runtime).unwrap().config;
    let inbounds = config["inbounds"].as_array().unwrap();
    assert!(inbounds.iter().any(|inbound| inbound["tag"] == "tun"));
    for inbound in inbounds.iter().filter(|inbound| inbound.get("sniffing").is_some()) {
        assert_eq!(inbound["sniffing"]["routeOnly"], json!(true), "{}", inbound["tag"]);
    }
}

#[test]
fn engine_without_udp_blocks_it_last() {
    let runtime = Runtime { engine: Some(engine(true)), ..proxy_runtime() };
    let config = build(&engine_server(), &Settings::default(), &runtime).unwrap().config;
    let rules = config["routing"]["rules"].as_array().unwrap();
    assert_eq!(rules.last().unwrap(), &json!({ "network": "udp", "outboundTag": "block" }));
    // The default remote DNS (DoH) needs no UDP.
    assert_eq!(config["dns"]["servers"].as_array().unwrap().last().unwrap()["address"], "https://1.1.1.1/dns-query");

    // Plain DNS through the proxy goes over TCP then.
    for (remote, expected) in [("8.8.8.8", "tcp://8.8.8.8"), ("udp://9.9.9.9:53", "tcp://9.9.9.9:53"), ("tcp://1.0.0.1", "tcp://1.0.0.1")] {
        let settings = Settings { remote_dns: remote.into(), ..Settings::default() };
        let config = build(&engine_server(), &settings, &runtime).unwrap().config;
        assert_eq!(config["dns"]["servers"].as_array().unwrap().last().unwrap()["address"], expected);
    }
    // Not when UDP goes through.
    let settings = Settings { remote_dns: "8.8.8.8".into(), ..Settings::default() };
    let runtime = Runtime { engine: Some(engine(false)), ..proxy_runtime() };
    let config = build(&engine_server(), &settings, &runtime).unwrap().config;
    assert_eq!(config["dns"]["servers"].as_array().unwrap().last().unwrap()["address"], "8.8.8.8");
}

fn corp(front: Option<CorpFront>) -> Corp {
    let bypass = if front.is_some() { Vec::new() } else { vec![Bypass { addr: "198.51.100.5:1195".parse().unwrap(), network: "udp" }] };
    Corp {
        engine: Engine { port: 40200, user: "c".into(), pass: "cp".into(), bypass, block_udp: false, sniff_excluded: Vec::new() },
        routes: vec!["192.168.254.0/24".into(), "10.99.0.0/24".into()],
        domains: vec!["domain:corp.test".into()],
        dns: vec!["10.8.0.1".parse().unwrap()],
        front,
        host: None,
    }
}

#[test]
fn corp_network_goes_ahead_of_the_preset() {
    let server = parse_link(VLESS_IP).unwrap();
    let runtime = Runtime { tun: Some(Tun::Managed { name: "rmnet3".into(), ipv6: true }), corps: vec![corp(None)], ..proxy_runtime() };
    let config = build(&server, &Settings::default(), &runtime).unwrap().config;
    let outbound = config["outbounds"].as_array().unwrap().iter().find(|outbound| outbound["tag"] == "corp").unwrap();
    assert_eq!(outbound["settings"], json!({ "address": "127.0.0.1", "port": 40200, "user": "c", "pass": "cp" }));
    let rules = config["routing"]["rules"].as_array().unwrap();
    // The DNS hijack first, then the corporate network.
    assert_eq!(rules[0]["outboundTag"], "dns-out");
    assert_eq!(rules[1], json!({ "ip": ["198.51.100.5/32"], "port": "1195", "network": "udp", "outboundTag": "direct" }));
    assert_eq!(rules[2], json!({ "inboundTag": ["dns"], "ip": ["10.8.0.1/32"], "outboundTag": "corp" }));
    assert_eq!(rules[3], json!({ "ip": ["192.168.254.0/24", "10.99.0.0/24"], "outboundTag": "corp" }));
    assert_eq!(rules[4], json!({ "domain": ["domain:corp.test"], "outboundTag": "corp" }));
    let private = rules.iter().position(|rule| rule["ip"] == json!(["geoip:private"])).unwrap();
    assert!(private > 4);
    assert_eq!(config["dns"]["servers"][0], json!({ "address": "10.8.0.1", "domains": ["domain:corp.test"], "skipFallback": true, "finalQuery": true }));
    // The engine's packets to the corporate server stay out of the TUN.
    let routes = config["inbounds"].as_array().unwrap().iter().find(|inbound| inbound["tag"] == "tun").unwrap()
        ["settings"]["autoSystemRoutingTable"].as_array().unwrap().clone();
    assert!(!routes.iter().any(|route| crate::routes::covers(route.as_str().unwrap(), "198.51.100.5".parse().unwrap())));
    assert!(routes.iter().any(|route| crate::routes::covers(route.as_str().unwrap(), "192.168.254.10".parse().unwrap())));
}

#[test]
fn direct_dns_rule_is_emitted_once_with_a_corp_host() {
    let server = parse_link(VLESS).unwrap();
    let mut with_host = corp(None);
    with_host.host = Some("vpn.corp.test".into());
    let runtime = Runtime { tun: Some(Tun::Managed { name: "rmnet3".into(), ipv6: true }), corps: vec![with_host], ..proxy_runtime() };
    let config = build(&server, &Settings::default(), &runtime).unwrap().config;
    let rules = config["routing"]["rules"].as_array().unwrap();
    let dns_direct = json!({ "inboundTag": ["dns-direct"], "outboundTag": "direct" });
    assert_eq!(rules.iter().filter(|rule| **rule == dns_direct).count(), 1);
    // The earliest one stays, ahead of the corporate DNS rule.
    let at = rules.iter().position(|rule| *rule == dns_direct).unwrap();
    let corp_dns = rules.iter().position(|rule| rule["outboundTag"] == "corp" && rule["ip"] == json!(["10.8.0.1/32"])).unwrap();
    assert!(at < corp_dns);
}

#[test]
fn one_dns_address_both_ways_keeps_each_servers_way() {
    // The direct and the remote DNS both `1.1.1.1` (or ours and the
    // provider's): a rule by address sent every query the first rule's way,
    // all the DNS straight out past the VPN. The servers' tags tell them apart.
    let same = "https://1.1.1.1/dns-query";
    let settings = Settings { direct_dns: same.into(), remote_dns: same.into(), ..Settings::default() };
    let mut with_host = corp(None);
    with_host.host = Some("vpn.corp.test".into());
    let runtime = Runtime { corps: vec![with_host], ..proxy_runtime() };
    let config = build(&parse_link(VLESS).unwrap(), &settings, &runtime).unwrap().config;
    let rules = config["routing"]["rules"].as_array().unwrap();
    assert!(rules.contains(&json!({ "inboundTag": ["dns-direct"], "outboundTag": "direct" })));
    assert!(rules.contains(&json!({ "inboundTag": ["dns-remote"], "outboundTag": "proxy" })));
    assert!(!rules.iter().any(|rule| rule.get("ip") == Some(&json!(["1.1.1.1"]))), "{rules:?}");

    // A provider's own catch-all on that address keeps the provider's way.
    let source = json!({
        "dns": { "tag": "provider-dns", "servers": [same] },
        "outbounds": [{ "protocol": "freedom", "tag": "out" }],
    });
    let config = build(&config_server(source), &settings, &runtime).unwrap().config;
    let rules = config["routing"]["rules"].as_array().unwrap();
    assert!(!rules.iter().any(|rule| rule["inboundTag"] == json!(["provider-dns"]) && rule["outboundTag"] == "direct-uniray"), "{rules:?}");
    let servers = config["dns"]["servers"].as_array().unwrap();
    assert_eq!(servers.last().unwrap(), &json!(same));
    assert!(servers.iter().any(|server| server["tag"] == "dns-direct" && server["domains"] == json!(["full:vpn.corp.test"])));
}

#[test]
fn dedupe_rules_keeps_the_first_of_identical_ones() {
    let mut config = json!({ "routing": { "rules": [
        { "port": "53", "outboundTag": "a" }, { "port": "80", "outboundTag": "a" }, { "port": "53", "outboundTag": "a" },
    ] } });
    dedupe_rules(&mut config);
    assert_eq!(config["routing"]["rules"].as_array().unwrap().len(), 2);
}

#[test]
fn corporate_networks_without_the_vpn() {
    let settings = Settings { tls_fragment: true, ..Settings::default() };
    let runtime = Runtime { corps: vec![corp(None)], ..proxy_runtime() };
    let config = build_direct(&settings, &runtime).config;
    let outbounds = config["outbounds"].as_array().unwrap();
    // The proxy's place goes straight out, unfragmented.
    let main = outbounds.iter().find(|outbound| outbound["tag"] == "proxy").unwrap();
    assert_eq!(main["protocol"], "freedom");
    assert!(main["streamSettings"]["sockopt"]["dialerProxy"].is_null());
    assert!(outbounds.iter().any(|outbound| outbound["tag"] == "corp"));
    let rules = config["routing"]["rules"].as_array().unwrap();
    assert!(rules.iter().any(|rule| rule["outboundTag"] == "corp" && rule["ip"] == json!(["192.168.254.0/24", "10.99.0.0/24"])));
}

#[test]
fn without_the_vpn_names_resolve_through_the_direct_dns() {
    // A router filling an address list from its DNS has to see the queries.
    let settings = Settings { direct_dns: "192.168.10.1".into(), remote_dns: "https://1.1.1.1/dns-query".into(), ..Settings::default() };
    let runtime = Runtime { corps: vec![corp(None)], ..proxy_runtime() };
    let config = build_direct(&settings, &runtime).config;
    let servers = config["dns"]["servers"].as_array().unwrap();
    assert!(servers.iter().all(|server| !server.to_string().contains("1.1.1.1")), "{servers:?}");
    assert_eq!(servers.last().unwrap()["address"], "192.168.10.1");
    // The catch-all is the remote server's place: its tag goes the proxy's
    // way, which is `freedom` here.
    assert_eq!(servers.last().unwrap()["tag"], "dns-remote");
    let rules = config["routing"]["rules"].as_array().unwrap();
    let proxy = config["outbounds"].as_array().unwrap().iter().find(|outbound| outbound["tag"] == "proxy").unwrap();
    assert_eq!(proxy["protocol"], "freedom");
    assert!(rules.contains(&json!({ "inboundTag": ["dns-remote"], "outboundTag": "proxy" })));
    // With a server the remote DNS stays the default.
    let server = parse_link(VLESS_IP).unwrap();
    let config = build(&server, &settings, &runtime).unwrap().config;
    assert_eq!(config["dns"]["servers"].as_array().unwrap().last().unwrap()["address"], "https://1.1.1.1/dns-query");
}

#[test]
fn two_corp_networks_at_once() {
    let server = parse_link(VLESS_IP).unwrap();
    let second = Corp {
        engine: Engine {
            port: 40210,
            user: "d".into(),
            pass: "dp".into(),
            bypass: vec![Bypass { addr: "203.0.113.9:443".parse().unwrap(), network: "tcp" }],
            block_udp: false,
            sniff_excluded: Vec::new(),
        },
        routes: vec!["10.11.0.0/16".into()],
        domains: vec!["domain:other.test".into()],
        dns: vec!["10.11.33.18".parse().unwrap()],
        front: None,
        host: Some("vpn.other.test".into()),
    };
    let runtime = Runtime { corps: vec![corp(None), second], ..proxy_runtime() };
    let config = build(&server, &Settings::default(), &runtime).unwrap().config;
    let outbounds = config["outbounds"].as_array().unwrap();
    let port_of = |tag: &str| outbounds.iter().find(|outbound| outbound["tag"] == tag).unwrap()["settings"]["port"].clone();
    assert_eq!((port_of("corp"), port_of("corp-2")), (json!(40200), json!(40210)));
    let rules = config["routing"]["rules"].as_array().unwrap();
    // Both servers' ways out first, then each network's rules in turn.
    assert_eq!(rules[0]["ip"], json!(["198.51.100.5/32"]));
    assert_eq!(rules[1]["ip"], json!(["203.0.113.9/32"]));
    // The direct DNS reached direct, for the servers' names.
    assert_eq!(rules[2]["outboundTag"], "direct");
    let tags: Vec<&str> = rules[3..9].iter().map(|rule| rule["outboundTag"].as_str().unwrap()).collect();
    assert_eq!(tags, ["corp", "corp", "corp", "corp-2", "corp-2", "corp-2"]);
    assert_eq!(rules[7], json!({ "ip": ["10.11.0.0/16"], "outboundTag": "corp-2" }));
    let servers = config["dns"]["servers"].as_array().unwrap();
    // The second network's own server by the direct DNS, ahead of its own
    // DNS servers that resolve its domain: the tunnel is not up when it is
    // looked up.
    assert_eq!(servers[0], json!({ "address": "https://8.8.8.8/dns-query", "domains": ["full:vpn.other.test"], "skipFallback": true, "tag": "dns-direct" }));
    assert_eq!(servers[1]["address"], "10.8.0.1");
    assert_eq!(servers[2], json!({ "address": "10.11.33.18", "domains": ["domain:other.test"], "skipFallback": true, "finalQuery": true }));
}

#[test]
fn nested_corp_networks_go_to_the_more_specific_one() {
    let server = parse_link(VLESS_IP).unwrap();
    let engine = |port| Engine { port, user: "c".into(), pass: "cp".into(), bypass: Vec::new(), block_udp: false, sniff_excluded: Vec::new() };
    // The first network is the wide one, the second sits inside it.
    let wide = Corp {
        engine: engine(40200),
        routes: vec!["10.0.0.0/8".into()],
        domains: vec!["domain:corp.test".into()],
        dns: vec!["10.0.0.53".parse().unwrap()],
        front: None,
        host: None,
    };
    let inner = Corp {
        engine: engine(40210),
        routes: vec!["10.5.0.0/16".into()],
        domains: vec!["domain:vpn.corp.test".into()],
        dns: vec!["10.5.0.53".parse().unwrap()],
        front: None,
        host: None,
    };
    let runtime = Runtime { corps: vec![wide, inner], ..proxy_runtime() };
    let config = build(&server, &Settings::default(), &runtime).unwrap().config;
    let rules = config["routing"]["rules"].as_array().unwrap();
    let at = |rule: Value| rules.iter().position(|known| *known == rule).unwrap_or_else(|| panic!("no rule {rule}"));
    let inner_net = at(json!({ "ip": ["10.5.0.0/16"], "outboundTag": "corp-2" }));
    let wide_net = at(json!({ "ip": ["10.0.0.0/8"], "outboundTag": "corp" }));
    assert!(inner_net < wide_net, "the /16 must be asked before the /8");
    let inner_domain = at(json!({ "domain": ["domain:vpn.corp.test"], "outboundTag": "corp-2" }));
    let wide_domain = at(json!({ "domain": ["domain:corp.test"], "outboundTag": "corp" }));
    assert!(inner_domain < wide_domain);
    // Each network's DNS stays with its own domains, the specific one first.
    let servers = config["dns"]["servers"].as_array().unwrap();
    assert_eq!(servers[0], json!({ "address": "10.5.0.53", "domains": ["domain:vpn.corp.test"], "skipFallback": true, "finalQuery": true }));
    assert_eq!(servers[1], json!({ "address": "10.0.0.53", "domains": ["domain:corp.test"], "skipFallback": true, "finalQuery": true }));
    // Both still reach their own DNS servers through their own tunnels.
    at(json!({ "inboundTag": ["dns"], "ip": ["10.5.0.53/32"], "outboundTag": "corp-2" }));
    at(json!({ "inboundTag": ["dns"], "ip": ["10.0.0.53/32"], "outboundTag": "corp" }));
}

#[test]
fn a_corp_domain_ends_at_the_last_of_its_dns_servers() {
    let finals = |corps: Vec<Corp>| {
        let config = build_direct(&Settings::default(), &Runtime { corps, ..proxy_runtime() }).config;
        let servers = config["dns"]["servers"].as_array().unwrap().clone();
        servers.iter().filter(|server| server["domains"] == json!(["domain:corp.test"]))
            .map(|server| (server["address"].as_str().unwrap().to_owned(), server["finalQuery"] == true)).collect::<Vec<_>>()
    };
    // The second server still backs up the first.
    let mut two_servers = corp(None);
    two_servers.dns = vec!["10.8.0.1".parse().unwrap(), "10.8.0.2".parse().unwrap()];
    assert_eq!(finals(vec![two_servers.clone()]), [("10.8.0.1".to_owned(), false), ("10.8.0.2".to_owned(), true)]);
    // And a second network with the same domain the first one.
    let mut other = corp(None);
    other.dns = vec!["10.9.0.1".parse().unwrap()];
    assert_eq!(
        finals(vec![two_servers, other]),
        [("10.8.0.1".to_owned(), false), ("10.8.0.2".to_owned(), false), ("10.9.0.1".to_owned(), true)]
    );
}

#[test]
fn corp_front_forwards_through_a_server() {
    let server = parse_link(VLESS_IP).unwrap();
    let front = |outbound| CorpFront { port: 40300, host: "vpn.corp.example".into(), remote_port: 1195, network: "udp", outbound };
    // Through the main server.
    let runtime = Runtime { corps: vec![corp(Some(front(None)))], ..proxy_runtime() };
    let config = build(&server, &Settings::default(), &runtime).unwrap().config;
    let inbound = config["inbounds"].as_array().unwrap().iter().find(|inbound| inbound["tag"] == "corp-front").unwrap().clone();
    assert_eq!(
        inbound,
        json!({ "tag": "corp-front", "listen": "127.0.0.1", "port": 40300, "protocol": "tunnel",
                "settings": { "address": "vpn.corp.example", "port": 1195, "network": "udp" } })
    );
    let rules = config["routing"]["rules"].as_array().unwrap();
    assert_eq!(rules[0], json!({ "inboundTag": ["corp-front"], "outboundTag": "proxy" }));

    // Through another server, with the user's fragmenting.
    let other = parse_link("trojan://pw@203.0.113.20:443?security=tls#O").unwrap();
    let settings = Settings { tls_fragment: true, ..Default::default() };
    let via = probe_outbound(&other, "x", &settings).unwrap();
    let runtime = Runtime { corps: vec![corp(Some(front(Some(via))))], ..proxy_runtime() };
    let config = build(&server, &settings, &runtime).unwrap().config;
    let outbounds = config["outbounds"].as_array().unwrap();
    let via = outbounds.iter().find(|outbound| outbound["tag"] == "corp-via").unwrap();
    assert_eq!(via["protocol"], "trojan");
    assert_eq!(via["streamSettings"]["sockopt"]["dialerProxy"], "fragment");
    assert_eq!(outbounds.iter().filter(|outbound| outbound["tag"] == "fragment").count(), 1);
    assert_eq!(config["routing"]["rules"][0], json!({ "inboundTag": ["corp-front"], "outboundTag": "corp-via" }));
}

#[test]
fn corp_network_joins_a_provider_config() {
    let mut server = parse_link(VLESS_IP).unwrap();
    let outbound = match &server.source { ServerSource::Outbound(outbound) => outbound.clone(), _ => unreachable!() };
    let mut provider_outbound = outbound;
    provider_outbound["tag"] = "p".into();
    server.source = ServerSource::Config(json!({
        "outbounds": [provider_outbound, { "tag": "d", "protocol": "freedom" }],
        "routing": { "rules": [{ "ip": ["geoip:private"], "outboundTag": "d" }] },
    }));
    let runtime = Runtime { corps: vec![corp(Some(CorpFront { port: 1, host: "h".into(), remote_port: 2, network: "tcp", outbound: None }))], ..proxy_runtime() };
    let config = build(&server, &Settings::default(), &runtime).unwrap().config;
    let rules = config["routing"]["rules"].as_array().unwrap();
    // No rule for the front: the provider's routing takes it to its server.
    assert!(!rules.iter().any(|rule| rule["inboundTag"] == json!(["corp-front"])));
    let corp_at = rules.iter().position(|rule| rule["outboundTag"] == "corp").unwrap();
    let private_at = rules.iter().position(|rule| rule["outboundTag"] == "d").unwrap();
    assert!(corp_at < private_at);
}

#[test]
fn provider_tags_route_openvpn_and_its_private_dns() {
    let mut corporate = corp(None);
    corporate.host = Some("vpn.corp.test".into());
    let runtime = Runtime { corps: vec![corporate], ..proxy_runtime() };
    for has_direct in [true, false] {
        let mut source = json!({
            "dns": { "tag": "provider-dns", "servers": ["1.1.1.1"] },
            "outbounds": [{ "protocol": "trojan", "tag": "direct", "settings": {
                "address": "192.0.2.1", "port": 443, "password": "test"
            } }]
        });
        if has_direct {
            source["outbounds"].as_array_mut().unwrap().push(json!({ "protocol": "freedom", "tag": "bypass" }));
        }
        let config = build(&config_server(source), &Settings::default(), &runtime).unwrap().config;
        let expected = if has_direct { "bypass" } else { "direct-uniray" };
        let rules = config["routing"]["rules"].as_array().unwrap();
        assert_eq!(rules[0]["outboundTag"], expected);
        assert_eq!(rules[1], json!({ "inboundTag": ["dns-direct"], "outboundTag": expected }));
        assert_eq!(rules[2], json!({ "inboundTag": ["provider-dns"], "ip": ["10.8.0.1/32"], "outboundTag": "corp" }));
        assert_eq!(config["outbounds"][0]["protocol"], "trojan");
    }
}

#[test]
fn the_tun_drops_local_discovery_for_every_profile() {
    let discovery = |rules: &[Value]| -> Vec<Value> {
        rules.iter().filter(|rule| rule["outboundTag"] == "block" && rule["inboundTag"] == json!(["tun"])).cloned().collect()
    };

    for preset in [RoutingPreset::Global, RoutingPreset::BypassLan, RoutingPreset::BypassRu] {
        let settings = Settings { routing_preset: preset, ..Settings::default() };
        let runtime = Runtime { tun: Some(Tun::Managed { name: "rmnet3".into(), ipv6: true }), ..proxy_runtime() };
        let config = build(&parse_link(VLESS).unwrap(), &settings, &runtime).unwrap().config;
        let rules = config["routing"]["rules"].as_array().unwrap();
        let dropped = discovery(rules);
        assert_eq!(dropped.len(), 2, "{preset:?}");
        assert_eq!(dropped[0]["ip"], json!(["224.0.0.0/4", "255.255.255.255/32", "ff00::/8"]));
        assert!(dropped[1]["port"].as_str().unwrap().split(',').all(|port| ["137", "138", "1900", "5353", "5355"].contains(&port)));
        // Ahead of the user's, local-direct and catch-all rules.
        let first = rules.iter().position(|rule| rule == &dropped[0]).unwrap();
        assert_eq!(rules[0]["port"], "53");
        // The first rule that matches by destination alone comes after them.
        let by_destination = rules.iter().position(|rule| rule.get("inboundTag").is_none()).unwrap_or(rules.len());
        assert!(first < by_destination, "{preset:?}");
    }
    // Without a TUN nothing is dropped: the proxy inbound carries no multicast.
    let config = build(&parse_link(VLESS).unwrap(), &Settings::default(), &proxy_runtime()).unwrap().config;
    assert!(discovery(config["routing"]["rules"].as_array().unwrap()).is_empty());
}

#[test]
fn a_provider_quic_block_spares_its_direct_destinations() {
    let rules = vec![
        json!({ "network": "udp", "port": "443", "outboundTag": "block", "type": "field" }),
        json!({ "domain": ["geosite:category-ru"], "outboundTag": "direct", "type": "field" }),
        json!({ "ip": ["geoip:ru"], "outboundTag": "direct", "type": "field" }),
        json!({ "ip": ["1.2.3.4"], "port": "80", "outboundTag": "direct" }),
        json!({ "domain": ["example.com"], "outboundTag": "proxy" }),
    ];
    let out = super::direct_quic_before_block(&rules, &["direct".into()], &["block".into()]);
    assert_eq!(out.len(), 7);
    assert_eq!(out[0], json!({ "domain": ["geosite:category-ru"], "network": "udp", "port": "443", "outboundTag": "direct", "type": "field" }));
    assert_eq!(out[1], json!({ "ip": ["geoip:ru"], "network": "udp", "port": "443", "outboundTag": "direct", "type": "field" }));
    assert_eq!(out[2], rules[0]);
    assert_eq!(&out[3..], &rules[1..]);
    // A block with its own targets is the provider's choice and stays alone.
    let targeted = vec![json!({ "ip": ["9.9.9.9"], "network": "udp", "port": "443", "outboundTag": "block" }), rules[2].clone()];
    assert_eq!(super::direct_quic_before_block(&targeted, &["direct".into()], &["block".into()]), targeted);
}

fn user_rule(kind: RuleKind, value: &str, action: RuleAction) -> Rule {
    Rule { id: new_id(), kind, value: value.into(), action, enabled: true, target: None }
}

fn rules_of(config: &Value) -> Vec<Value> {
    config["routing"]["rules"].as_array().cloned().unwrap_or_default()
}

#[test]
fn provider_config_gets_the_users_rules_first() {
    let source = json!({
        "outbounds": [
            { "tag": "main", "protocol": "vless", "settings": { "address": "vpn.example.com", "port": 443, "id": "x", "encryption": "none" } },
            { "tag": "free", "protocol": "freedom" },
        ],
        "routing": { "rules": [{ "domain": ["geosite:category-ru"], "outboundTag": "free" }] },
    });
    let settings = Settings {
        custom_rules: vec![
            user_rule(RuleKind::Process, "curl", RuleAction::Direct),
            user_rule(RuleKind::Domain, "example.ru", RuleAction::Proxy),
            user_rule(RuleKind::Ip, "203.0.113.9", RuleAction::Block),
        ],
        ..Settings::default()
    };
    let built = build(&config_server(source), &settings, &proxy_runtime()).unwrap();
    let rules = rules_of(&built.config);
    let at = |needle: &Value| rules.iter().position(|rule| rule == needle);
    let process = at(&json!({ "process": ["curl"], "outboundTag": "free" }));
    let proxy = at(&json!({ "domain": ["domain:example.ru"], "outboundTag": "main" }));
    let provider = at(&json!({ "domain": ["geosite:category-ru"], "outboundTag": "free" }));
    if cfg!(target_os = "android") {
        assert!(process.is_none());
    } else {
        assert!(process.unwrap() < provider.unwrap());
    }
    // `Proxy` goes where the provider sends the rest: its first outbound.
    assert!(proxy.unwrap() < provider.unwrap());
    // No blackhole in the provider's config: one is added for the rule.
    let block = built.config["outbounds"].as_array().unwrap().iter()
        .find(|outbound| outbound["protocol"] == "blackhole").unwrap()["tag"].as_str().unwrap().to_owned();
    assert!(at(&json!({ "ip": ["203.0.113.9"], "outboundTag": block })).unwrap() < provider.unwrap());
}

#[test]
fn provider_config_proxy_rule_follows_its_catch_all_balancer() {
    let source = json!({
        "outbounds": [
            { "tag": "direct", "protocol": "freedom" },
            { "tag": "a", "protocol": "vless", "settings": { "address": "a.example.com", "port": 443, "id": "x", "encryption": "none" } },
            { "tag": "b", "protocol": "vless", "settings": { "address": "b.example.com", "port": 443, "id": "x", "encryption": "none" } },
        ],
        "routing": {
            "balancers": [{ "tag": "fast", "selector": ["a", "b"] }],
            "rules": [
                { "ip": ["geoip:private"], "outboundTag": "direct" },
                { "network": "tcp,udp", "balancerTag": "fast" },
            ],
        },
    });
    let settings = Settings {
        custom_rules: vec![user_rule(RuleKind::Domain, "ya.ru", RuleAction::Proxy)],
        ..Settings::default()
    };
    let built = build(&config_server(source), &settings, &proxy_runtime()).unwrap();
    assert!(rules_of(&built.config).contains(&json!({ "domain": ["domain:ya.ru"], "balancerTag": "fast" })));
}

#[test]
fn provider_config_without_user_rules_is_unchanged_by_them() {
    let source = json!({
        "outbounds": [{ "tag": "main", "protocol": "vless", "settings": { "address": "vpn.example.com", "port": 443, "id": "x", "encryption": "none" } }],
        "routing": { "rules": [{ "domain": ["geosite:google"], "outboundTag": "main" }] },
    });
    let built = build(&config_server(source), &Settings::default(), &proxy_runtime()).unwrap();
    // Only the bootstrap DNS rule of the server's own domain comes first.
    let rules = rules_of(&built.config);
    assert_eq!(rules.last(), Some(&json!({ "domain": ["geosite:google"], "outboundTag": "main" })));
    assert!(!built.config["outbounds"].as_array().unwrap().iter().any(|outbound| outbound["protocol"] == "blackhole"));
}

#[test]
fn provider_config_with_fakedns_keeps_sniffing_it() {
    let outbound = json!({ "tag": "main", "protocol": "vless", "settings": { "address": "vpn.example.com", "port": 443, "id": "x", "encryption": "none" } });
    let with_fake = json!({ "outbounds": [outbound.clone()], "dns": { "servers": ["fakedns", "1.1.1.1"] } });
    let plain = json!({ "outbounds": [outbound], "dns": { "servers": ["1.1.1.1"] } });
    let runtime = Runtime { tun: Some(Tun::External { name: "rmnet3".into() }), ..proxy_runtime() };
    let overrides = |source: Value| -> Vec<Value> {
        let built = build(&config_server(source), &Settings::default(), &runtime).unwrap();
        built.config["inbounds"].as_array().unwrap().iter()
            .map(|inbound| inbound["sniffing"]["destOverride"].clone()).collect()
    };
    for value in overrides(with_fake) {
        assert_eq!(value, json!(["fakedns", "http", "tls", "quic"]));
    }
    for value in overrides(plain) {
        assert_eq!(value, json!(["http", "tls", "quic"]));
    }
}

/// A synthetic provider config shaped like a balancer subscription: the first
/// outbound is `direct`, the proxies chain through a dialer, a leastLoad
/// balancer takes what the provider's "socks" inbound sends, DNS has FakeDNS.
fn provider_balancer_config() -> Value {
    json!({
        "inbounds": [
            { "tag": "socks", "port": 10808, "protocol": "socks" },
            { "tag": "api", "port": 10085, "protocol": "dokodemo-door" },
        ],
        "outbounds": [
            { "tag": "direct", "protocol": "freedom" },
            { "tag": "block", "protocol": "blackhole" },
            { "tag": "relay", "protocol": "vless", "settings": { "address": "r.example.com", "port": 443, "id": "x", "encryption": "none" } },
            { "tag": "proxy-1", "protocol": "vless", "settings": { "address": "a.example.com", "port": 443, "id": "x", "encryption": "none" },
              "streamSettings": { "network": "xhttp", "sockopt": { "dialerProxy": "relay" } } },
            { "tag": "proxy-2", "protocol": "vless", "settings": { "address": "b.example.com", "port": 443, "id": "x", "encryption": "none" },
              "streamSettings": { "network": "xhttp" } },
        ],
        "dns": { "servers": ["fakedns", { "address": "77.88.8.8", "domains": ["geosite:category-ru"] }, "1.1.1.1"] },
        "fakedns": [{ "ipPool": "198.18.0.0/15", "poolSize": 65535 }],
        "observatory": { "subjectSelector": ["proxy-"], "probeUrl": "https://www.gstatic.com/generate_204", "probeInterval": "1m" },
        "routing": {
            "domainStrategy": "IPIfNonMatch",
            "balancers": [{ "tag": "Balancer_Exp", "selector": ["proxy-"], "strategy": { "type": "leastLoad" }, "fallbackTag": "direct" }],
            "rules": [
                { "inboundTag": ["api"], "outboundTag": "api" },
                { "domain": ["geosite:category-ru"], "outboundTag": "direct" },
                { "ip": ["geoip:private"], "outboundTag": "direct" },
                { "inboundTag": ["socks"], "balancerTag": "Balancer_Exp" },
            ],
        },
        "api": { "tag": "api", "services": ["StatsService"] },
    })
}

#[test]
fn provider_config_probe_runs_the_whole_config_through_its_balancer() {
    let server = config_server(provider_balancer_config());
    assert!(probe_needs_own_core(&server, &[], &Settings::default()));
    let probe = build_probe_config(&server, 20001, &Settings::default()).unwrap();
    // All the outbounds stay, so the dialer chain and the balancer resolve.
    assert_eq!(tags(&probe, "outbounds"), ["direct", "block", "relay", "proxy-1", "proxy-2"]);
    assert_eq!(probe["inbounds"], json!([{ "tag": "probe-in", "listen": "127.0.0.1", "port": 20001, "protocol": "mixed" }]));
    assert_eq!(probe["routing"]["rules"][0], json!({ "inboundTag": ["probe-in"], "balancerTag": "Balancer_Exp" }));
    // The fallback does not leave through `direct`; the observatory stays.
    assert_eq!(probe["routing"]["balancers"][0]["fallbackTag"], "relay");
    assert!(probe.get("observatory").is_some());
    assert!(probe.get("api").is_none());
    // No geo data is needed to run it.
    assert!(!probe.to_string().contains("geosite:") && !probe.to_string().contains("geoip:"));
    // The old probe took `outbounds[0]`: the provider's `direct`.
    assert_eq!(probe_outbound(&server, "o", &Settings::default()).unwrap()["protocol"], "freedom");
}

#[test]
fn provider_config_probe_without_balancer_uses_the_first_proxy() {
    let mut config = provider_balancer_config();
    config["routing"] = json!({ "rules": [] });
    let probe = build_probe_config(&config_server(config), 20001, &Settings::default()).unwrap();
    assert_eq!(probe["routing"]["rules"][0], json!({ "inboundTag": ["probe-in"], "outboundTag": "relay" }));
}

#[test]
fn provider_config_probe_refuses_a_config_without_proxies() {
    let config = json!({ "outbounds": [{ "tag": "direct", "protocol": "freedom" }] });
    assert!(build_probe_config(&config_server(config), 20001, &Settings::default()).is_err());
}

#[test]
fn provider_config_probe_follows_a_network_catch_all_to_the_balancer() {
    let mut config = provider_balancer_config();
    config["routing"]["rules"] = json!([
        { "domain": ["geosite:category-ru"], "outboundTag": "direct" },
        { "type": "field", "network": "tcp,udp", "balancerTag": "Balancer_Exp" },
    ]);
    let probe = build_probe_config(&config_server(config), 20001, &Settings::default()).unwrap();
    assert_eq!(probe["routing"]["rules"][0], json!({ "inboundTag": ["probe-in"], "balancerTag": "Balancer_Exp" }));
}

#[test]
fn local_and_ru_direct_come_before_the_providers_own_rules() {
    // The provider's routing sends Russian sites to its proxy (or nowhere
    // useful): the preset's rules, which the gateway adds as user rules,
    // have to be ahead of it and name the provider's own freedom outbound.
    let source = json!({
        "outbounds": [
            { "tag": "main", "protocol": "vless", "settings": { "address": "vpn.example.com", "port": 443, "id": "x", "encryption": "none" } },
            { "tag": "free", "protocol": "freedom" },
        ],
        "routing": { "rules": [{ "domain": ["geosite:google"], "outboundTag": "main" }, { "network": "tcp,udp", "outboundTag": "main" }] },
    });
    let settings = Settings { custom_rules: crate::routing::local_and_ru_direct_rules(true, true), ..Settings::default() };
    let built = build(&config_server(source), &settings, &proxy_runtime()).unwrap();
    let rules = rules_of(&built.config);
    let at = |needle: &Value| rules.iter().position(|rule| rule == needle);
    let provider = at(&json!({ "domain": ["geosite:google"], "outboundTag": "main" })).unwrap();
    for matcher in [
        json!({ "ip": ["geoip:ru"], "outboundTag": "free" }),
        json!({ "ip": ["geoip:private"], "outboundTag": "free" }),
        json!({ "domain": ["geosite:category-ru"], "outboundTag": "free" }),
        json!({ "domain": ["domain:ru"], "outboundTag": "free" }),
    ] {
        assert!(at(&matcher).unwrap_or_else(|| panic!("{matcher} missing")) < provider);
    }
}

#[test]
fn only_a_provider_config_that_is_more_than_one_server_gets_a_core_of_its_own() {
    let settings = Settings::default();
    let simple = config_server(json!({
        "outbounds": [
            { "tag": "proxy", "protocol": "vless", "settings": {} },
            { "tag": "direct", "protocol": "freedom" },
        ],
    }));
    assert!(!probe_needs_own_core(&simple, &[], &settings), "one plain server shares a batch core");
    assert!(probe_needs_own_core(&config_server(provider_balancer_config()), &[], &settings), "a balancer needs the whole config");
    let direct_first = config_server(json!({
        "outbounds": [{ "tag": "direct", "protocol": "freedom" }, { "tag": "proxy", "protocol": "vless", "settings": {} }],
    }));
    assert!(probe_needs_own_core(&direct_first, &[], &settings));
    let chained = config_server(json!({
        "outbounds": [
            { "tag": "proxy", "protocol": "vless", "settings": {}, "streamSettings": { "sockopt": { "dialerProxy": "relay" } } },
            { "tag": "relay", "protocol": "vless", "settings": {} },
        ],
    }));
    assert!(probe_needs_own_core(&chained, &[], &settings));
}
