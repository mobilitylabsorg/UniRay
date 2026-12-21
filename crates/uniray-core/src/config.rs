//! Server + settings -> Xray JSON config.
//!
//! The emitted format targets Xray-core 26.9: `streamSettings.method`, flat
//! outbound `settings`, the built-in `tun` inbound and `metrics.listen`.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use serde_json::{json, Map, Value};

use crate::error::{Error, Result};
use crate::model::{RuleAction, Server, ServerSource, Settings};
use crate::nodes::{self, Plan};
use crate::{routes, routing};

pub const TAG_PROXY: &str = "proxy";
pub const TAG_DIRECT: &str = "direct";
pub const TAG_BLOCK: &str = "block";
pub const TAG_DNS_OUT: &str = "dns-out";
pub const TAG_MIXED: &str = "mixed";
pub const TAG_TUN: &str = "tun";
/// Tag of the traffic produced by the built-in DNS client.
pub const TAG_DNS: &str = "dns";
/// Tags of our own DNS servers' queries, by the way they must go. Routing
/// picks the outbound by these, not by the server's address: the direct and
/// the remote DNS (or a provider's) may well be the same `1.1.1.1`.
pub const TAG_DNS_DIRECT: &str = "dns-direct";
pub const TAG_DNS_REMOTE: &str = "dns-remote";
pub const TAG_FRAGMENT: &str = "fragment";
pub const TAG_METRICS: &str = "metrics";
/// Inbound feeding the metrics service from `Runtime::metrics_socket`; its
/// connections show up in the access log under this tag.
pub const TAG_METRICS_IN: &str = "uniray-metrics";
/// The corporate network's tunnel, see [`Corp`].
pub const TAG_CORP: &str = "corp";
/// Xray's loopback port that forwards to the corporate server, see [`CorpFront`].
pub const TAG_CORP_FRONT: &str = "corp-front";
/// The server in front of the corporate one, when it is not the main one.
pub const TAG_CORP_VIA: &str = "corp-via";

pub const TUN_MTU: u32 = 1500;
/// TUN MTU for mobile interfaces: 1360 prevents packet fragmentation across
/// cellular networks (LTE/5G) where carrier MTU is usually 1420-1440.
pub const MOBILE_TUN_MTU: u32 = 1360;
/// Default TUN interface name. A neutral, non-VPN-looking name so that, on the
/// desktop where Xray creates the interface, it does not stand out among the
/// system interfaces. Overridable in [`Settings::interface_name`].
pub const DEFAULT_INTERFACE_NAME: &str = "rmnet3";
pub const TUN_ADDRESS_V4: &str = "172.19.0.1/30";
pub const TUN_ADDRESS_V6: &str = "fdfe:dcba:9876::1/126";

/// How system-wide traffic reaches the core's capture inbound.
#[derive(Clone, Debug, PartialEq)]
pub enum Tun {
    /// Xray creates the interface, assigns addresses and installs routes
    /// itself (desktop, needs elevated privileges). `ipv6`: whether the
    /// system has IPv6; where it is turned off, the kernel refuses an IPv6
    /// address on the interface ("permission denied"), and there is no IPv6
    /// traffic to capture anyway.
    Managed { name: String, ipv6: bool },
    /// The OS VPN service owns the interface and hands its file descriptor to
    /// the core (Android, iOS). `name` is only a cosmetic hint in the config:
    /// the kernel names the interface itself and apps cannot rename it.
    External { name: String },
    /// Like `Managed`, but for a router-side gateway (e.g. a MikroTik
    /// container): only `routes` go into the tunnel, so that replies to the
    /// LAN clients whose traffic is forwarded through it leave by the normal
    /// interface instead of looping back in. IPv4 only.
    Gateway { name: String, routes: Vec<String> },
    /// Xray creates the interface and gives it its addresses; the caller
    /// routes traffic into it (Android stealth mode's root TUN). Android picks
    /// routes through per-network policy rules that Xray's own route setup
    /// does not know, and the caller keeps the core's own connections out of
    /// the tunnel by their uid rather than by binding them to an interface.
    Routed { name: String },
    /// No interface at all: a transparent-proxy (TPROXY) inbound on `port`,
    /// fed by the iptables rules the caller installs. Capturing traffic this
    /// way needs CAP_NET_ADMIN, so the core runs as a privileged standalone
    /// process (Android stealth mode). With no TUN device and no VpnService,
    /// the structural signals an on-device VPN scanner keys on are gone.
    Transparent { port: u16 },
}

/// Where the core writes its logs.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum LogSink {
    /// Standard output, read through a pipe (desktop, where the core is a
    /// child process).
    #[default]
    Stdout,
    /// Files tailed by the app (mobile, where the core runs in-process).
    Files { error: String, access: String },
}

/// Everything about a run that is not a user setting.
#[derive(Clone, Debug, Default)]
pub struct Runtime {
    /// `None` runs the local mixed inbound only.
    pub tun: Option<Tun>,
    /// Port of the mixed inbound; `None` omits it.
    pub mixed_port: Option<u16>,
    /// Loopback port serving `/debug/vars` with traffic counters.
    pub metrics_port: Option<u16>,
    /// Serve the counters on this Unix socket instead of a port: nothing
    /// listens on the network, and the socket's directory decides who may
    /// connect. Takes precedence over `metrics_port`.
    pub metrics_socket: Option<String>,
    pub log: LogSink,
    /// The engine running the server when Xray cannot (WireGuard, AmneziaWG).
    pub engine: Option<Engine>,
    /// The corporate networks next to the VPN, see `crate::corp`; the first
    /// one's tags are [`TAG_CORP`] and the like, the others' carry their place
    /// in the list ([`corp_tags`]).
    pub corps: Vec<Corp>,
}

impl Runtime {
    /// The engines Xray reaches: the server's and the corporate networks'.
    pub fn engines(&self) -> impl Iterator<Item = &Engine> {
        self.engine.iter().chain(self.corps.iter().map(|corp| &corp.engine))
    }
}

/// The corporate network: its engine, and what goes there through the
/// [`TAG_CORP`] outbound - ahead of the user's rules and the preset, so that
/// a corporate network among the private ones is not sent `direct`.
#[derive(Clone, Debug, PartialEq)]
pub struct Corp {
    /// Its `bypass` is the corporate server when the engine reaches it
    /// straight; with a front there is none, the engine connects to Xray.
    pub engine: Engine,
    /// CIDRs.
    pub routes: Vec<String>,
    /// Domain matchers (`domain:corp.example`).
    pub domains: Vec<String>,
    /// DNS servers inside the tunnel, which resolve `domains`.
    pub dns: Vec<IpAddr>,
    pub front: Option<CorpFront>,
    /// The corporate server's name, when the engine reaches it by name: it
    /// resolves through the direct DNS, even where its domain is among
    /// `domains` (a gateway inside its own company's domain), as the tunnel
    /// is not up yet when its server is looked up.
    pub host: Option<String>,
}

/// A loopback port of Xray ([`TAG_CORP_FRONT`]) where the engine connects in
/// place of the corporate server, forwarded to it through another server.
#[derive(Clone, Debug, PartialEq)]
pub struct CorpFront {
    pub port: u16,
    /// The corporate server, resolved at the far end.
    pub host: String,
    pub remote_port: u16,
    /// `"udp"` or `"tcp"`.
    pub network: &'static str,
    /// The server in front, as an outbound; `None` for the main server's.
    pub outbound: Option<Value>,
}

/// A local engine (`engine/` in the repository) that runs a server Xray does
/// not speak. Xray stays in front - capture, routing, DNS, counters - and its
/// `proxy` outbound is SOCKS5 to the engine on loopback, with a password made
/// for this run. The engine also accepts only Xray's own process.
#[derive(Clone, Debug, PartialEq)]
pub struct Engine {
    pub port: u16,
    pub user: String,
    pub pass: String,
    /// Where the engine itself connects: the server. Sent `direct`, so that
    /// its packets, when the TUN captures them, do not loop back into it.
    pub bypass: Vec<Bypass>,
    /// The engine carries no UDP (NaiveProxy): refuse it up front rather than
    /// let every datagram fail inside the engine.
    pub block_udp: bool,
    /// The server's name, when the engine connects by one (NaiveProxy's TLS
    /// carries it). Sniffing must not put it in place of the address: the
    /// `bypass` rule matches the address, and a connection routed by the name
    /// would go to `proxy`, back into the engine, in a loop.
    pub sniff_excluded: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Bypass {
    pub addr: SocketAddr,
    /// `"udp"`, `"tcp"` or `"tcp,udp"`.
    pub network: &'static str,
}

impl Engine {
    fn outbound(&self) -> Value {
        json!({
            "protocol": "socks",
            // In TUN mode Xray binds its sockets to the physical interface,
            // except those whose source is loopback. A UDP socket's source is
            // the wildcard unless given, and bound so, its datagrams to the
            // engine on 127.0.0.1 would never arrive.
            "sendThrough": "127.0.0.1",
            "settings": { "address": "127.0.0.1", "port": self.port, "user": self.user, "pass": self.pass },
        })
    }
}

#[derive(Clone, Debug)]
pub struct Built {
    pub config: Value,
    /// Outbounds whose counters make up the proxied traffic.
    pub proxy_tags: Vec<String>,
}

/// The config without a VPN server: only the corporate networks
/// (`runtime.corps`) go anywhere but straight out. The main outbound is
/// `freedom` under the proxy's tag, so the routing stays as with a server.
///
/// All names not of a corporate network resolve through the direct DNS (the
/// network's own when [`Settings::direct_dns_from_network`]), not the remote
/// one: there is no VPN for the remote DNS to stay behind, and a router that
/// picks traffic by the names it resolved (an address list filled by its DNS)
/// has to see the queries.
pub fn build_direct(settings: &Settings, runtime: &Runtime) -> Built {
    let ip_strategy = if settings.ipv6 { "UseIP" } else { "UseIPv4" };
    // Fragmenting would apply to all the direct traffic, not to one server's.
    let settings = Settings { tls_fragment: false, remote_dns: settings.direct_dns.clone(), ..settings.clone() };
    let direct = json!({ "protocol": "freedom", "streamSettings": { "sockopt": { "domainStrategy": ip_strategy } } });
    from_outbound(&direct, &settings, runtime, None, &Plan::default())
}

pub fn build(server: &Server, settings: &Settings, runtime: &Runtime) -> Result<Built> {
    build_with_nodes(server, &[], settings, runtime)
}

/// [`build`] knowing the other servers, which "Advanced node settings"
/// (`settings.advanced_nodes`) needs for proxy chains and the servers that
/// rules go through. With the setting off `servers` is not looked at.
///
/// A provider's JSON config keeps its own routing, so it has no rule targets;
/// and it cannot be chained. A chain on it is an error, see [`crate::nodes`].
pub fn build_with_nodes(server: &Server, servers: &[Server], settings: &Settings, runtime: &Runtime) -> Result<Built> {
    let advanced = settings.advanced_nodes;
    let plan = |server: &Server| if advanced { nodes::plan(server, servers, settings) } else { Ok(Plan::default()) };
    match &server.source {
        ServerSource::Outbound(outbound) => Ok(from_outbound(outbound, settings, runtime, None, &plan(server)?)),
        ServerSource::Config(config) => {
            if advanced {
                // Refuses a chain it cannot make.
                nodes::chain(server, servers)?;
            }
            from_config(config, settings, runtime)
        }
        ServerSource::WireGuard(_) | ServerSource::Naive(_) => {
            let engine = runtime.engine.as_ref().ok_or_else(no_engine)?;
            Ok(from_outbound(&engine.outbound(), settings, runtime, Some(engine), &plan(server)?))
        }
    }
}

pub fn fragment_outbound(settings: &Settings) -> Value {
    let ip_strategy = if settings.ipv6 { "UseIP" } else { "UseIPv4" };
    json!({
        "tag": TAG_FRAGMENT,
        "protocol": "freedom",
        "settings": {
            "domainStrategy": ip_strategy,
            "fragment": {
                "packets": settings.tls_fragment_packets,
                "length": settings.tls_fragment_length,
                "interval": settings.tls_fragment_interval,
            }
        },
        "streamSettings": {
            "sockopt": {
                "tcpNoDelay": true,
                "domainStrategy": ip_strategy,
            }
        }
    })
}

/// Overrides the TLS/Reality uTLS fingerprint when configured and not "auto".
fn apply_tls_fingerprint(outbound: &mut Value, fingerprint: &str) {
    if fingerprint.is_empty() || fingerprint == "auto" {
        return;
    }
    let Some(stream) = outbound.get_mut("streamSettings").and_then(Value::as_object_mut) else {
        return;
    };
    let security = stream.get("security").and_then(Value::as_str).unwrap_or_default();
    match security {
        "reality" => {
            if let Some(reality) = stream.entry("realitySettings").or_insert_with(|| json!({})).as_object_mut() {
                reality.insert("fingerprint".into(), json!(fingerprint));
            }
        }
        "tls" => {
            if let Some(tls) = stream.entry("tlsSettings").or_insert_with(|| json!({})).as_object_mut() {
                tls.insert("fingerprint".into(), json!(fingerprint));
            }
        }
        _ => {
            if let Some(reality) = stream.get_mut("realitySettings").and_then(Value::as_object_mut) {
                reality.insert("fingerprint".into(), json!(fingerprint));
            }
            if let Some(tls) = stream.get_mut("tlsSettings").and_then(Value::as_object_mut) {
                tls.insert("fingerprint".into(), json!(fingerprint));
            }
        }
    }
}

/// Applies outbound DPI tweaks: uTLS fingerprint, TCP Fast Open, Allow Insecure.
pub(crate) fn apply_outbound_dpi_tweaks(outbound: &mut Value, settings: &Settings) {
    apply_tls_fingerprint(outbound, &settings.tls_fingerprint);

    if settings.tcp_fast_open {
        outbound["streamSettings"]["sockopt"]["tcpFastOpen"] = json!(true);
    }

    if settings.allow_insecure {
        if let Some(stream) = outbound.get_mut("streamSettings").and_then(Value::as_object_mut) {
            let security = stream.get("security").and_then(Value::as_str).unwrap_or_default();
            if security != "reality" {
                if let Some(tls) = stream.entry("tlsSettings").or_insert_with(|| json!({})).as_object_mut() {
                    tls.insert("allowInsecure".into(), json!(true));
                }
            }
        }
    }
}

fn from_outbound(outbound: &Value, settings: &Settings, runtime: &Runtime, engine: Option<&Engine>, plan: &Plan) -> Built {
    let ip_strategy = if settings.ipv6 { "UseIP" } else { "UseIPv4" };
    // Without UDP through the proxy, plain DNS to the remote server goes over
    // TCP instead (Xray's `tcp://`); DoH and the like are TCP already.
    let remote_dns = match settings.remote_dns.strip_prefix("udp://") {
        _ if !engine.is_some_and(|engine| engine.block_udp) => settings.remote_dns.clone(),
        Some(address) => format!("tcp://{address}"),
        None if !settings.remote_dns.contains("://") => format!("tcp://{}", settings.remote_dns),
        None => settings.remote_dns.clone(),
    };

    let mut proxy = outbound.clone();
    proxy["tag"] = TAG_PROXY.into();
    // Resolve the server through the built-in DNS (see `dns` below) instead of
    // the system resolver, whose queries may be routed back into the tunnel.
    // Chained, the server is reached through the last hop, and the hop's
    // address is what this machine resolves (the plan has it).
    let server_domain = proxy["settings"]["address"]
        .as_str()
        .filter(|address| address.parse::<IpAddr>().is_err() && plan.main_dialer.is_none())
        .map(str::to_owned);
    if server_domain.is_some() {
        proxy["streamSettings"]["sockopt"]["domainStrategy"] = ip_strategy.into();
    }
    if let Some(dialer) = &plan.main_dialer {
        proxy["streamSettings"]["sockopt"]["dialerProxy"] = dialer.as_str().into();
    } else if settings.tls_fragment && engine.is_none() {
        proxy["streamSettings"]["sockopt"]["dialerProxy"] = TAG_FRAGMENT.into();
    }
    apply_outbound_dpi_tweaks(&mut proxy, settings);

    let mut outbounds = vec![
        proxy,
        json!({
            "tag": TAG_DIRECT,
            "protocol": "freedom",
            "streamSettings": { "sockopt": { "domainStrategy": ip_strategy } },
        }),
        json!({ "tag": TAG_BLOCK, "protocol": "blackhole" }),
    ];
    outbounds.extend(plan.outbounds.iter().cloned());
    if (settings.tls_fragment && engine.is_none()) || plan.uses_fragment {
        outbounds.push(fragment_outbound(settings));
    }

    let mut rules = Vec::new();
    if runtime.tun.is_some() {
        outbounds.push(json!({ "tag": TAG_DNS_OUT, "protocol": "dns" }));
        rules.push(dns_hijack_rule(TAG_DNS_OUT));
    }
    if let Some(engine) = engine {
        rules.extend(engine.bypass.iter().map(|bypass| bypass_rule(bypass, TAG_DIRECT)));
    }
    if runtime.tun.is_some() {
        rules.extend(local_discovery_rules(TAG_BLOCK));
    }
    rules.push(dns_server_rule(TAG_DNS_DIRECT, TAG_DIRECT));
    rules.push(dns_server_rule(TAG_DNS_REMOTE, TAG_PROXY));
    rules.extend(routing::rules_to(settings, &plan.targets));
    if engine.is_some_and(|engine| engine.block_udp) {
        // Last, so that UDP the user routes `direct` still goes there.
        rules.push(json!({ "network": "udp", "outboundTag": TAG_BLOCK }));
    }

    let split = routing::dns_split(settings);
    let mut direct_domains = split.direct;
    direct_domains.extend(server_domain.map(|domain| format!("full:{domain}")));
    direct_domains.extend(plan.server_domains.iter().cloned());
    let mut dns_servers = Vec::new();
    if split.direct_by_default {
        // Direct is the rule: the remote DNS only serves what goes through the proxy.
        if !split.proxy.is_empty() {
            dns_servers.push(json!({ "address": remote_dns, "domains": split.proxy, "skipFallback": true, "tag": TAG_DNS_REMOTE }));
        }
        dns_servers.push(json!({ "address": settings.direct_dns, "tag": TAG_DNS_DIRECT }));
    } else {
        if !direct_domains.is_empty() {
            dns_servers.push(json!({ "address": settings.direct_dns, "domains": direct_domains, "skipFallback": true, "tag": TAG_DNS_DIRECT }));
        }
        dns_servers.push(json!({ "address": remote_dns, "tag": TAG_DNS_REMOTE }));
    }

    let mut config = json!({
        "dns": { "tag": TAG_DNS, "servers": dns_servers, "queryStrategy": ip_strategy },
        "inbounds": inbounds(settings, runtime),
        "outbounds": outbounds,
        "routing": { "domainStrategy": "IPIfNonMatch", "rules": rules },
    });
    apply_corps(&mut config, settings, &runtime.corps, Some(TAG_PROXY), TAG_DIRECT);
    dedupe_rules(&mut config);
    apply_observability(&mut config, settings, runtime);
    let mut proxy_tags = vec![TAG_PROXY.to_owned()];
    proxy_tags.extend(plan.proxy_tags.iter().cloned());
    Built { config, proxy_tags }
}

/// A complete config from a JSON subscription: its outbounds, routing and DNS
/// are the provider's business, we only plug our inbounds and observability in.
fn from_config(source: &Value, settings: &Settings, runtime: &Runtime) -> Result<Built> {
    let mut config = source.clone();
    let outbounds = config
        .get_mut("outbounds")
        .and_then(Value::as_array_mut)
        .filter(|outbounds| !outbounds.is_empty())
        .ok_or_else(|| Error::InvalidConfig("no outbounds".into()))?;

    // Stats are keyed by tag, so every proxying outbound needs one.
    let mut proxy_tags = Vec::new();
    let mut dns_tag = None;
    for (index, outbound) in outbounds.iter_mut().enumerate() {
        let protocol = outbound["protocol"].as_str().unwrap_or_default().to_owned();
        if outbound["tag"].as_str().is_none_or(str::is_empty) {
            outbound["tag"] = format!("out-{index}").into();
        }
        let tag = outbound["tag"].as_str().unwrap_or_default().to_owned();
        match protocol.as_str() {
            "freedom" | "direct" | "blackhole" | "block" | "loopback" => {}
            "dns" => dns_tag = Some(tag),
            _ => {
                proxy_tags.push(tag);
                if settings.tls_fragment {
                    outbound["streamSettings"]["sockopt"]["dialerProxy"] = TAG_FRAGMENT.into();
                }
                apply_outbound_dpi_tweaks(outbound, settings);
            }
        }
    }
    if settings.tls_fragment && !outbounds.iter().any(|o| o["tag"] == TAG_FRAGMENT) {
        outbounds.push(fragment_outbound(settings));
    }

    let server_domains = bootstrap_server_domains(outbounds, &proxy_tags, settings);
    let needs_bypass = runtime.corps.iter().any(|corp| !corp.engine.bypass.is_empty() || corp.host.is_some());
    let direct = if !server_domains.is_empty() || needs_bypass {
        outbounds.iter()
            .find(|outbound| matches!(outbound["protocol"].as_str(), Some("freedom" | "direct")))
            .and_then(|outbound| outbound["tag"].as_str().map(str::to_owned))
            .unwrap_or_else(|| {
                let tag = free_outbound_tag(outbounds, TAG_DIRECT);
                outbounds.push(json!({ "tag": tag, "protocol": "freedom" }));
                tag
            })
    } else {
        TAG_DIRECT.to_owned()
    };

    let dns_out = if runtime.tun.is_some() {
        Some(dns_tag.unwrap_or_else(|| {
            let tag = free_outbound_tag(outbounds, TAG_DNS_OUT);
            outbounds.push(json!({ "tag": tag, "protocol": "dns" }));
            tag
        }))
    } else {
        None
    };

    let mut leading_rules = Vec::new();
    if let Some(dns_out) = &dns_out {
        leading_rules.push(dns_hijack_rule(dns_out));
        let block = outbounds
            .iter()
            .find(|outbound| outbound["protocol"] == "blackhole")
            .and_then(|outbound| outbound["tag"].as_str().map(str::to_owned))
            .unwrap_or_else(|| {
                let tag = free_outbound_tag(outbounds, TAG_BLOCK);
                outbounds.push(json!({ "tag": tag, "protocol": "blackhole" }));
                tag
            });
        leading_rules.extend(local_discovery_rules(&block));
    }
    if !server_domains.is_empty() {
        let dns = object_entry(&mut config, "dns");
        let servers = dns.entry("servers").or_insert_with(|| json!([]));
        if let Some(servers) = servers.as_array_mut() {
            servers.insert(
                0,
                json!({ "address": settings.direct_dns, "domains": server_domains, "skipFallback": true, "tag": TAG_DNS_DIRECT }),
            );
        }
        leading_rules.push(dns_server_rule(TAG_DNS_DIRECT, &direct));
    }
    // Our inbounds replace the provider's. Rules that select traffic by the
    // provider's inbound tags (e.g. "socks" -> balancer) are pointed at ours,
    // otherwise that traffic would miss them and fall to the first outbound.
    let ours = inbounds(settings, runtime);
    let our_tags: Vec<Value> = ours.iter().map(|inbound| inbound["tag"].clone()).collect();
    let provider_tags: Vec<String> = config["inbounds"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|inbound| inbound["tag"].as_str().map(str::to_owned))
        .collect();
    let api_tag = config["api"]["tag"].as_str().map(str::to_owned);
    if let Some(rules) = config.pointer_mut("/routing/rules").and_then(Value::as_array_mut) {
        // The provider's API is removed along with its listener. Retargeting
        // its rule to our mixed/TUN inbounds would swallow all user traffic.
        if let Some(api_tag) = api_tag {
            rules.retain(|rule| rule["outboundTag"] != api_tag);
        }
        for rule in rules.iter_mut() {
            retarget_inbound_tags(rule, &provider_tags, &our_tags);
        }
    }
    let tags_of = |protocols: &[&str]| -> Vec<String> {
        config["outbounds"].as_array().into_iter().flatten()
            .filter(|outbound| outbound["protocol"].as_str().is_some_and(|protocol| protocols.contains(&protocol)))
            .filter_map(|outbound| outbound["tag"].as_str().map(str::to_owned))
            .collect()
    };
    let (freedom_tags, block_tags) = (tags_of(&["freedom"]), tags_of(&["blackhole"]));
    if let Some(rules) = config.pointer_mut("/routing/rules").and_then(Value::as_array_mut) {
        let quic_direct = direct_quic_before_block(rules, &freedom_tags, &block_tags);
        *rules = quic_direct;
    }
    let mut ours = ours;
    if uses_fakedns(&config) {
        for inbound in &mut ours {
            sniff_fakedns(inbound);
        }
    }
    config["inbounds"] = ours.into();

    if let Some(user_rules) = provider_user_rules(&mut config, settings) {
        leading_rules.extend(user_rules);
    }
    if !leading_rules.is_empty() {
        let routing = object_entry(&mut config, "routing");
        let rules = routing.entry("rules").or_insert_with(|| json!([]));
        if let Some(rules) = rules.as_array_mut() {
            rules.splice(0..0, leading_rules);
        }
    }

    // `observatory` and `burstObservatory` stay: balancers with the leastPing
    // and leastLoad strategies choose servers from their measurements. Only the
    // API goes, its inbound is gone with the provider's inbounds.
    if let Some(object) = config.as_object_mut() {
        object.remove("api");
    }
    // The provider's routing picks the main server for the front's traffic.
    apply_corps(&mut config, settings, &runtime.corps, None, &direct);
    dedupe_rules(&mut config);
    apply_observability(&mut config, settings, runtime);
    Ok(Built { config, proxy_tags })
}

/// Providers often block QUIC with a bare `udp:443 -> block` rule ahead of
/// their direct rules, meant to push browsers to TCP through the proxy. It
/// also catches UDP 443 to the sites they send direct, such as the TURN
/// servers of a video call (Yandex Telemost relays media over UDP 443), which
/// then falls back to TCP and takes long to connect. The direct rules that
/// come after such a block are copied in front of it for UDP 443 only, so the
/// block still applies to everything the provider proxies.
fn direct_quic_before_block(rules: &[Value], freedom_tags: &[String], block_tags: &[String]) -> Vec<Value> {
    const SELECTORS: [&str; 7] = ["domain", "ip", "source", "sourcePort", "inboundTag", "protocol", "user"];
    let tag_in = |rule: &Value, tags: &[String]| rule["outboundTag"].as_str().is_some_and(|tag| tags.iter().any(|t| t == tag));
    let is_udp = |rule: &Value| rule["network"].as_str().is_some_and(|network| network.split(',').any(|n| n.trim() == "udp"));
    let is_quic_block = |rule: &Value| {
        tag_in(rule, block_tags)
            && is_udp(rule)
            && rule["port"].as_str().map(str::trim) == Some("443")
            && SELECTORS.iter().all(|key| rule.get(*key).is_none())
    };
    let mut out = Vec::with_capacity(rules.len());
    for (index, rule) in rules.iter().enumerate() {
        if is_quic_block(rule) {
            for later in &rules[index + 1..] {
                let by_target = later.get("domain").is_some() || later.get("ip").is_some();
                let unrestricted = later.get("port").is_none() && later.get("protocol").is_none()
                    && later["network"].as_str().is_none_or(|_| is_udp(later));
                if tag_in(later, freedom_tags) && by_target && unrestricted {
                    let mut copy = later.clone();
                    copy["network"] = json!("udp");
                    copy["port"] = json!("443");
                    out.push(copy);
                }
            }
        }
        out.push(rule.clone());
    }
    out
}

/// The user's rules for a provider's config ([`routing::provider_rules`]),
/// adding a direct or block outbound if one is needed and missing; `None`
/// when there are none.
fn provider_user_rules(config: &mut Value, settings: &Settings) -> Option<Vec<Value>> {
    let wanted = settings.custom_rules.iter().filter(|rule| rule.enabled && !rule.value.trim().is_empty());
    let needs = |action: RuleAction| wanted.clone().any(|rule| rule.action == action);
    if wanted.clone().next().is_none() {
        return None;
    }
    let outbounds = config.get_mut("outbounds").and_then(Value::as_array_mut)?;
    let mut tag_of = |protocols: &[&str], preferred: &str, protocol: &str, needed: bool| -> String {
        let found = outbounds
            .iter()
            .find(|outbound| outbound["protocol"].as_str().is_some_and(|p| protocols.contains(&p)))
            .and_then(|outbound| outbound["tag"].as_str().map(str::to_owned));
        match found {
            Some(tag) => tag,
            None if needed => {
                let tag = free_outbound_tag(outbounds, preferred);
                outbounds.push(json!({ "tag": tag, "protocol": protocol }));
                tag
            }
            None => preferred.to_owned(),
        }
    };
    let direct = tag_of(&["freedom", "direct"], TAG_DIRECT, "freedom", needs(RuleAction::Direct));
    let block = tag_of(&["blackhole", "block"], TAG_BLOCK, "blackhole", needs(RuleAction::Block));
    let proxy = provider_proxy_route(config, &direct, &block);
    let tags = routing::ProviderTags {
        direct: &direct,
        block: &block,
        proxy: proxy.as_ref().map(|(key, tag)| (*key, tag.as_str())),
    };
    Some(routing::provider_rules(settings, &tags))
}

/// Where a provider's config sends the traffic no rule of its own picks: its
/// last rule if that matches everything (`network` at most) and proxies, else
/// the first outbound, which Xray uses when nothing matches, if it proxies.
fn provider_proxy_route(config: &Value, direct: &str, block: &str) -> Option<(&'static str, String)> {
    const NOT_MATCHERS: [&str; 5] = ["type", "network", "ruleTag", "outboundTag", "balancerTag"];
    let last = config.pointer("/routing/rules").and_then(Value::as_array).and_then(|rules| rules.last());
    if let Some(rule) = last.and_then(Value::as_object) {
        if rule.keys().all(|key| NOT_MATCHERS.contains(&key.as_str())) {
            if let Some(tag) = rule.get("balancerTag").and_then(Value::as_str) {
                return Some(("balancerTag", tag.to_owned()));
            }
            if let Some(tag) = rule.get("outboundTag").and_then(Value::as_str) {
                if tag != direct && tag != block {
                    return Some(("outboundTag", tag.to_owned()));
                }
            }
        }
    }
    let first = config["outbounds"].as_array()?.first()?;
    let proxies = !matches!(
        first["protocol"].as_str(),
        Some("freedom" | "direct" | "blackhole" | "block" | "dns" | "loopback")
    );
    proxies.then(|| first["tag"].as_str().map(|tag| ("outboundTag", tag.to_owned()))).flatten()
}

fn free_outbound_tag(outbounds: &[Value], preferred: &str) -> String {
    let mut tag = preferred.to_owned();
    while outbounds.iter().any(|outbound| outbound["tag"] == tag) {
        tag.push_str("-uniray");
    }
    tag
}

/// Makes the core resolve the proxy servers' domains itself, through
/// `settings.direct_dns`, instead of the system resolver: on a phone that
/// resolver may have to be the mobile operator's, behind a router it may be
/// hijacked (fake-IP), and inside a tunnel it may depend on the tunnel it is
/// supposed to bring up. Returns the domains as DNS matchers.
fn bootstrap_server_domains(outbounds: &mut [Value], proxy_tags: &[String], settings: &Settings) -> Vec<String> {
    let strategy = if settings.ipv6 { "UseIP" } else { "UseIPv4" };
    let mut domains = Vec::new();
    for outbound in outbounds.iter_mut() {
        let is_proxy = outbound["tag"].as_str().is_some_and(|tag| proxy_tags.iter().any(|proxy| proxy == tag));
        if !is_proxy {
            continue;
        }
        let settings_of = &outbound["settings"];
        let address = [&settings_of["address"], &settings_of["vnext"][0]["address"], &settings_of["servers"][0]["address"]]
            .into_iter()
            .find_map(Value::as_str)
            .filter(|address| address.parse::<IpAddr>().is_err())
            .map(str::to_owned);
        let Some(address) = address else { continue };
        let matcher = format!("full:{address}");
        if !domains.contains(&matcher) {
            domains.push(matcher);
        }
        let sockopt = &mut outbound["streamSettings"]["sockopt"];
        if sockopt.get("domainStrategy").is_none() {
            sockopt["domainStrategy"] = strategy.into();
        }
    }
    domains
}

/// Replaces the provider's inbound tags in a routing rule with ours.
fn retarget_inbound_tags(rule: &mut Value, provider_tags: &[String], our_tags: &[Value]) {
    let Some(tags) = rule["inboundTag"].as_array() else { return };
    if !tags.iter().any(|tag| tag.as_str().is_some_and(|tag| provider_tags.iter().any(|p| p == tag))) {
        return;
    }
    let mut retargeted: Vec<Value> = Vec::new();
    for tag in tags {
        let replacement: Vec<Value> = match tag.as_str() {
            Some(tag) if provider_tags.iter().any(|p| p == tag) => our_tags.to_vec(),
            _ => vec![tag.clone()],
        };
        for tag in replacement {
            if !retargeted.contains(&tag) {
                retargeted.push(tag);
            }
        }
    }
    rule["inboundTag"] = retargeted.into();
}

/// Whether a provider's config answers names with fake addresses: a
/// `fakedns` pool, or `fakedns` among its DNS servers.
fn uses_fakedns(config: &Value) -> bool {
    let is_fake = |server: &Value| server == "fakedns" || server["address"] == "fakedns";
    config.get("fakedns").is_some()
        || config["dns"]["servers"].as_array().is_some_and(|servers| servers.iter().any(is_fake))
}

/// Our inbounds replace the provider's, which sniffed `fakedns`: without it
/// a connection to a fake address (198.18.0.0/15) goes to the server as that
/// address, which leads nowhere, and nothing loads through the TUN. Xray
/// puts the real name back for `fakedns` even with `routeOnly`.
fn sniff_fakedns(inbound: &mut Value) {
    if let Some(overrides) = inbound["sniffing"]["destOverride"].as_array_mut() {
        if !overrides.iter().any(|value| value == "fakedns") {
            overrides.insert(0, "fakedns".into());
        }
    }
}

fn inbounds(settings: &Settings, runtime: &Runtime) -> Vec<Value> {
    // The sniffed name only picks the route; the connection keeps its address.
    // Without `routeOnly` Xray would connect to whatever the first bytes name:
    // a `Host` header or SNI that does not resolve to the address the app
    // dialed (Moonlight's RTSP sends `OPTIONS rtsp://…` with the host's
    // advertised, unrelated IP as `Host`) sends the connection elsewhere.
    let mut sniffing = json!({ "enabled": true, "destOverride": ["http", "tls", "quic"], "routeOnly": true });
    if let Some(engine) = runtime.engine.as_ref().filter(|engine| !engine.sniff_excluded.is_empty()) {
        sniffing["domainsExcluded"] = engine.sniff_excluded.clone().into();
    }
    let mut inbounds = Vec::new();
    if let Some(port) = runtime.mixed_port {
        inbounds.push(json!({
            "tag": TAG_MIXED,
            "listen": if settings.allow_lan { "0.0.0.0" } else { "127.0.0.1" },
            "port": port,
            "protocol": "mixed",
            "settings": mixed_settings(settings),
            "sniffing": sniffing,
        }));
    }
    match &runtime.tun {
        Some(Tun::Managed { name, ipv6 }) => inbounds.push(json!({
            "tag": TAG_TUN,
            "protocol": "tun",
            "settings": {
                "name": name,
                "mtu": TUN_MTU,
                "gateway": if *ipv6 { vec![TUN_ADDRESS_V4, TUN_ADDRESS_V6] } else { vec![TUN_ADDRESS_V4] },
                // Windows only: DNS servers of the interface. Any routed
                // address works, queries are answered by the built-in DNS.
                "dns": ["1.1.1.1"],
                // Both families are captured even with IPv6 lookups off, so
                // that IPv6 traffic cannot bypass the tunnel.
                "autoSystemRoutingTable": tunnel_routes(runtime.engines())
                    .into_iter()
                    .filter(|route| *ipv6 || !route.contains(':'))
                    .collect::<Vec<_>>(),
                "autoOutboundsInterface": "auto",
            },
            "sniffing": sniffing,
        })),
        Some(Tun::Gateway { name, routes }) => inbounds.push(json!({
            "tag": TAG_TUN,
            "protocol": "tun",
            "settings": {
                "name": name,
                "mtu": TUN_MTU,
                "gateway": [TUN_ADDRESS_V4],
                "autoSystemRoutingTable": routes,
                "autoOutboundsInterface": "auto",
            },
            "sniffing": sniffing,
        })),
        Some(Tun::Routed { name }) => inbounds.push(json!({
            "tag": TAG_TUN,
            "protocol": "tun",
            "settings": {
                "name": name,
                "mtu": TUN_MTU,
                // Without IPv6 the caller blocks it rather than routing it
                // here, and an IPv6 address would fail where the system has
                // IPv6 turned off.
                "gateway": if settings.ipv6 { vec![TUN_ADDRESS_V4, TUN_ADDRESS_V6] } else { vec![TUN_ADDRESS_V4] },
            },
            "sniffing": sniffing,
        })),
        Some(Tun::External { name }) => inbounds.push(json!({
            "tag": TAG_TUN,
            "protocol": "tun",
            // A name is required so Xray does not list the system interfaces to
            // pick a free one, which Android forbids to apps (netlink:
            // permission denied). It stays cosmetic: the fd is already open.
            "settings": { "name": name, "mtu": TUN_MTU },
            "sniffing": sniffing,
        })),
        Some(Tun::Transparent { port }) => inbounds.push(json!({
            // Tagged like the TUN so the shared routing - the DNS hijack and
            // the retargeted provider rules - applies to it unchanged.
            "tag": TAG_TUN,
            // Loopback only, so the network cannot reach it; the TPROXY rules
            // deliver to it with `--on-ip 127.0.0.1`. It takes no password -
            // the kernel hands it connections, there is no handshake - so the
            // caller also refuses direct connections to it.
            "listen": "127.0.0.1",
            "port": port,
            "protocol": "dokodemo-door",
            // `followRedirect` recovers each packet's original destination from
            // the TPROXY mark; tproxy captures both TCP and UDP, DNS included.
            "settings": { "network": "tcp,udp", "followRedirect": true },
            "streamSettings": { "sockopt": { "tproxy": "tproxy" } },
            "sniffing": sniffing,
        })),
        None => {}
    }
    inbounds
}

/// SOCKS5/HTTP inbound settings, with a password when the user asked for one.
fn mixed_settings(settings: &Settings) -> Value {
    if settings.proxy_auth {
        json!({
            "auth": "password",
            "accounts": [{ "user": settings.proxy_user, "pass": settings.proxy_password }],
            "udp": true,
        })
    } else {
        json!({ "udp": true })
    }
}

fn apply_observability(config: &mut Value, settings: &Settings, runtime: &Runtime) {
    config["log"] = match &runtime.log {
        LogSink::Stdout => json!({ "loglevel": settings.log_level }),
        LogSink::Files { error, access } => {
            json!({ "loglevel": settings.log_level, "error": error, "access": access })
        }
    };

    if let Some(path) = &runtime.metrics_socket {
        // Xray's metrics listener only does TCP; a tunnel inbound on the
        // socket hands connections to the metrics service by its tag.
        config["metrics"] = json!({ "tag": TAG_METRICS });
        if let Some(inbounds) = config["inbounds"].as_array_mut() {
            inbounds.push(json!({
                "tag": TAG_METRICS_IN,
                "listen": path,
                "protocol": "tunnel",
                "settings": { "address": "127.0.0.1", "port": 80, "network": "tcp" },
            }));
        }
        let routing = object_entry(config, "routing");
        let rules = routing.entry("rules").or_insert_with(|| json!([]));
        if let Some(rules) = rules.as_array_mut() {
            rules.insert(0, json!({ "inboundTag": [TAG_METRICS_IN], "outboundTag": TAG_METRICS }));
        }
    } else if let Some(port) = runtime.metrics_port {
        config["metrics"] = json!({ "tag": TAG_METRICS, "listen": format!("127.0.0.1:{port}") });
    } else {
        return;
    }
    config["stats"] = json!({});
    let system = object_entry(object_entry_value(config, "policy"), "system");
    system.insert("statsOutboundUplink".into(), true.into());
    system.insert("statsOutboundDownlink".into(), true.into());
}

/// `config[key]` as an object, created or replaced when it is not one.
fn object_entry<'a>(config: &'a mut Value, key: &str) -> &'a mut Map<String, Value> {
    object_entry_value(config, key)
        .as_object_mut()
        .expect("just ensured to be an object")
}

fn object_entry_value<'a>(config: &'a mut Value, key: &str) -> &'a mut Value {
    if !config[key].is_object() {
        config[key] = json!({});
    }
    &mut config[key]
}

/// Answers DNS queries arriving through the TUN with the built-in DNS.
fn dns_hijack_rule(dns_outbound: &str) -> Value {
    json!({ "inboundTag": [TAG_TUN], "port": "53", "outboundTag": dns_outbound })
}

/// Name resolution and device discovery on the local link: multicast and
/// broadcast (mDNS 224.0.0.251, LLMNR 224.0.0.252, SSDP 239.255.255.250,
/// NetBIOS' directed broadcasts, IPv6 `ff00::/8`) and the well-known ports of
/// those protocols. The system sends them out of every interface, the TUN
/// included, and the engine would hand them to the proxy (the VPN server then
/// learns the machine's hostnames and devices) or, with local traffic
/// direct, copy them to the LAN a second time. They belong to the physical
/// interface and the system's own routes, which keep doing it; what arrives
/// from the TUN is dropped.
fn local_discovery_rules(block: &str) -> [Value; 2] {
    [
        json!({ "inboundTag": [TAG_TUN], "ip": ["224.0.0.0/4", "255.255.255.255/32", "ff00::/8"], "outboundTag": block }),
        // A subnet's directed broadcast (192.168.1.255) is no address to match.
        json!({ "inboundTag": [TAG_TUN], "network": "udp", "port": "137,138,1900,5353,5355", "outboundTag": block }),
    ]
}

/// What a TUN that takes all traffic routes into itself: both address
/// families but the addresses the engines connect to. An engine (and the
/// naive or uniray-ovpn it runs) is a process of its own, its sockets bound to
/// no interface: its packets to the server then leave by the system's routes
/// instead of passing through Xray a second time on their way out.
pub fn tunnel_routes<'a>(engines: impl IntoIterator<Item = &'a Engine>) -> Vec<String> {
    let mut holes: Vec<(IpAddr, u8)> = engines
        .into_iter()
        .flat_map(|engine| &engine.bypass)
        .map(|bypass| (bypass.addr.ip(), if bypass.addr.is_ipv4() { 32 } else { 128 }))
        .collect();
    if holes.is_empty() {
        return vec!["0.0.0.0/0".to_owned(), "::/0".to_owned()];
    }
    // `0.0.0.0/8` and `::/8` are "this network": no destination lives there.
    // Left in, a table that takes everything leaves a `0.0.0.0/1` prefix,
    // which macOS takes for the default route; a socket bound to another
    // interface (Xray's dialer binds to the physical one) then fails with
    // ENETUNREACH.
    holes.push((IpAddr::V4(Ipv4Addr::UNSPECIFIED), 8));
    holes.push((IpAddr::V6(Ipv6Addr::UNSPECIFIED), 8));
    // Multicast (`224.0.0.0/4`, `ff00::/8`) and the broadcast address (the
    // reserved `240.0.0.0/4`) are the local link's: macOS keeps its own routes
    // for them on the physical interface (`224.0.0.0/4 link#N` on en0), and
    // Xray's `route add` of the same prefix fails with "file exists", which
    // stops the whole tunnel. Left out, mDNS and the like go where they went
    // before the tunnel, and a table that takes the rest keeps nothing to clash.
    holes.push((IpAddr::V4(Ipv4Addr::new(224, 0, 0, 0)), 3));
    holes.push((IpAddr::V6(Ipv6Addr::new(0xff00, 0, 0, 0, 0, 0, 0, 0)), 8));
    let mut routes = routes::all_but(false, &holes);
    routes.extend(routes::all_but(true, &holes));
    // `all_but` gives the usual split, `1.0.0.0/8, 2.0.0.0/7, ...`, and
    // another VPN on the machine may hold exactly those: a duplicate route is
    // an error on macOS and Windows, and the tunnel would not start.
    routes::split_short(routes)
}

/// The tags of the `index`th corporate network: its outbound, the front's
/// inbound and the outbound of the server in front.
pub fn corp_tags(index: usize) -> (String, String, String) {
    if index == 0 {
        (TAG_CORP.into(), TAG_CORP_FRONT.into(), TAG_CORP_VIA.into())
    } else {
        let n = index + 1;
        (format!("{TAG_CORP}-{n}"), format!("{TAG_CORP_FRONT}-{n}"), format!("{TAG_CORP_VIA}-{n}"))
    }
}

/// Wires the corporate networks in: their outbounds, the fronts' inbounds and
/// outbounds, the rules sending their networks, domains and DNS servers to
/// them (after the TUN's DNS hijack, ahead of everything else), and their DNS
/// servers for their domains. Every network's way to its own server comes
/// first, so that one's server inside another's networks still goes past it;
/// where networks overlap, the earlier one in the list wins. A network's
/// domains are for its own DNS servers alone, whose last one is `finalQuery`:
/// Xray would otherwise go on to the default server when they do not answer
/// (the tunnel is still connecting) or do not know the name, and take the
/// public answer for an internal name. `main` is the
/// main server's outbound for a front through it; `None` leaves that to the
/// provider's routing.
fn apply_corps(config: &mut Value, settings: &Settings, corps: &[Corp], main: Option<&str>, direct: &str) {
    if corps.is_empty() {
        return;
    }
    let mut new_outbounds = Vec::new();
    // Networks that share addresses or domains: the more specific route or
    // domain must win whichever network is first in the list, so their rules
    // are put in that order after the loop instead of network by network.
    let contended = corps.iter().enumerate().any(|(at, a)| corps[at + 1..].iter().any(|b| !crate::corp::conflicts(a, b).is_empty()));
    let mut by_route: Vec<(u8, Value)> = Vec::new();
    let mut by_domain: Vec<(usize, Value)> = Vec::new();
    let mut dns_by_domain: Vec<(usize, Value)> = Vec::new();
    let mut rules: Vec<Value> = corps.iter().flat_map(|corp| &corp.engine.bypass)
        .map(|bypass| bypass_rule(bypass, direct)).collect();
    let mut dns_servers = Vec::new();
    let hosts: Vec<String> = corps.iter().filter_map(|corp| corp.host.as_ref()).map(|host| format!("full:{host}")).collect();
    let dns_tag = if !hosts.is_empty() || corps.iter().any(|corp| !corp.dns.is_empty()) {
        let dns = object_entry(config, "dns");
        dns.entry("tag").or_insert_with(|| TAG_DNS.into()).as_str().unwrap_or(TAG_DNS).to_owned()
    } else {
        TAG_DNS.to_owned()
    };
    if !hosts.is_empty() {
        rules.push(dns_server_rule(TAG_DNS_DIRECT, direct));
        dns_servers.push(json!({ "address": settings.direct_dns, "domains": hosts, "skipFallback": true, "tag": TAG_DNS_DIRECT }));
    }
    for (index, corp) in corps.iter().enumerate() {
        let (tag, front_tag, via_tag) = corp_tags(index);
        let mut outbound = corp.engine.outbound();
        outbound["tag"] = tag.clone().into();
        new_outbounds.push(outbound);
        if let Some(front) = &corp.front {
            if let Some(inbounds) = config["inbounds"].as_array_mut() {
                inbounds.push(json!({
                    "tag": front_tag,
                    "listen": "127.0.0.1",
                    "port": front.port,
                    "protocol": "tunnel",
                    "settings": { "address": front.host, "port": front.remote_port, "network": front.network },
                }));
            }
            let via = match &front.outbound {
                // Made by `probe_outbound`, with the user's DPI settings.
                Some(via) => {
                    let mut via = via.clone();
                    via["tag"] = via_tag.clone().into();
                    new_outbounds.push(via);
                    Some(via_tag.as_str())
                }
                None => main,
            };
            if let Some(via) = via {
                rules.push(json!({ "inboundTag": [front_tag], "outboundTag": via }));
            }
        }
        if !corp.dns.is_empty() {
            let servers: Vec<String> = corp.dns.iter().map(|ip| format!("{ip}/{}", if ip.is_ipv4() { 32 } else { 128 })).collect();
            rules.push(json!({ "inboundTag": [dns_tag], "ip": servers, "outboundTag": tag }));
        }
        if contended {
            for route in &corp.routes {
                let len = crate::routes::parse_cidr(route).map_or(0, |(_, len)| len);
                by_route.push((len, json!({ "ip": [route], "outboundTag": tag })));
            }
            for domain in &corp.domains {
                let rank = domain_rank(domain);
                by_domain.push((rank, json!({ "domain": [domain], "outboundTag": tag })));
                for ip in &corp.dns {
                    dns_by_domain.push((rank, json!({ "address": ip.to_string(), "domains": [domain], "skipFallback": true })));
                }
            }
            continue;
        }
        if !corp.routes.is_empty() {
            rules.push(json!({ "ip": corp.routes, "outboundTag": tag }));
        }
        if !corp.domains.is_empty() {
            rules.push(json!({ "domain": corp.domains, "outboundTag": tag }));
        }
        if !corp.domains.is_empty() {
            for (at, ip) in corp.dns.iter().enumerate() {
                let mut server = json!({ "address": ip.to_string(), "domains": corp.domains, "skipFallback": true });
                if at + 1 == corp.dns.len() {
                    server["finalQuery"] = true.into();
                }
                dns_servers.push(server);
            }
        }
    }

    // Stable: of equally specific ones the first network keeps what it had.
    by_route.sort_by_key(|(len, _)| std::cmp::Reverse(*len));
    by_domain.sort_by_key(|(rank, _)| std::cmp::Reverse(*rank));
    dns_by_domain.sort_by_key(|(rank, _)| std::cmp::Reverse(*rank));
    // Two networks may have the same domain: both are asked, the last one ends it.
    for at in 0..dns_by_domain.len() {
        let domains = dns_by_domain[at].1["domains"].clone();
        if dns_by_domain[at + 1..].iter().all(|(_, later)| later["domains"] != domains) {
            dns_by_domain[at].1["finalQuery"] = true.into();
        }
    }
    rules.extend(by_route.into_iter().map(|(_, rule)| rule));
    rules.extend(by_domain.into_iter().map(|(_, rule)| rule));
    dns_servers.extend(dns_by_domain.into_iter().map(|(_, server)| server));

    if let Some(outbounds) = config["outbounds"].as_array_mut() {
        let fragment_missing = new_outbounds.iter().any(|outbound| outbound["streamSettings"]["sockopt"]["dialerProxy"] == TAG_FRAGMENT)
            && !outbounds.iter().any(|outbound| outbound["tag"] == TAG_FRAGMENT);
        outbounds.extend(new_outbounds);
        if fragment_missing {
            outbounds.push(fragment_outbound(settings));
        }
    }
    let routing = object_entry(config, "routing");
    let existing = routing.entry("rules").or_insert_with(|| json!([]));
    if let Some(existing) = existing.as_array_mut() {
        let hijack = |rule: &Value| rule["port"] == "53" && rule["inboundTag"] == json!([TAG_TUN]);
        let at = existing.iter().take_while(|rule| hijack(rule)).count();
        existing.splice(at..at, rules);
    }
    if !dns_servers.is_empty() {
        let dns = object_entry(config, "dns");
        let servers = dns.entry("servers").or_insert_with(|| json!([]));
        if let Some(servers) = servers.as_array_mut() {
            servers.splice(0..0, dns_servers);
        }
    }
}

/// Drops routing rules identical to an earlier one: the first always wins, so
/// the repeat can never match anything (the direct DNS server's rule is emitted
/// both for the proxy servers' domains and for a corporate network's host).
fn dedupe_rules(config: &mut Value) {
    if let Some(rules) = config.pointer_mut("/routing/rules").and_then(Value::as_array_mut) {
        let mut seen: Vec<Value> = Vec::with_capacity(rules.len());
        rules.retain(|rule| {
            if seen.contains(rule) {
                return false;
            }
            seen.push(rule.clone());
            true
        });
    }
}

/// How specific a domain matcher is: a `full:` name beats any `domain:`, and a
/// longer `domain:` is inside a shorter one.
fn domain_rank(matcher: &str) -> usize {
    match matcher.split_once(':') {
        Some(("full", _)) => usize::MAX,
        Some((_, value)) => value.len(),
        None => matcher.len(),
    }
}

/// Lets the engine's own connections to `bypass` out past the tunnel.
fn bypass_rule(bypass: &Bypass, direct: &str) -> Value {
    let ip = bypass.addr.ip();
    let prefix = if ip.is_ipv4() { 32 } else { 128 };
    json!({
        "ip": [format!("{ip}/{prefix}")],
        "port": bypass.addr.port().to_string(),
        "network": bypass.network,
        "outboundTag": direct,
    })
}

/// Sends the queries of the DNS servers tagged `server_tag` through
/// `outbound`. By the server's tag, not its address: one address may serve
/// both ways (`1.1.1.1` as the direct and the remote DNS, or as ours and the
/// provider's), and an address rule would send all of them the first way.
fn dns_server_rule(server_tag: &str, outbound: &str) -> Value {
    json!({ "inboundTag": [server_tag], "outboundTag": outbound })
}

/// Turns a provider's config into "everything through the proxy", for the
/// router gateway where split routing is not wanted. This also removes every
/// `geoip:`/`geosite:` reference, so the core runs without the geo databases.
///
/// Kept routing rules: catch-alls that send traffic to a balancer or a proxy
/// outbound (they pick which server carries everything), and the provider's
/// blocks (e.g. no BitTorrent through the VPN) unless they need geo data.
/// Dropped: everything that sends traffic `direct`, and rules that pick a
/// proxy by domain or IP. DNS servers limited to certain domains are dropped
/// too; when no server is left, `fallback_dns` is used.
pub fn proxy_everything(config: &mut Value, fallback_dns: &str) {
    let tags_of = |protocols: &[&str]| -> Vec<String> {
        config["outbounds"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|outbound| outbound["protocol"].as_str().is_some_and(|protocol| protocols.contains(&protocol)))
            .filter_map(|outbound| outbound["tag"].as_str().map(str::to_owned))
            .collect()
    };
    let block_tags = tags_of(&["blackhole", "block"]);
    let local_tags = tags_of(&["freedom", "direct", "blackhole", "block", "dns", "loopback"]);
    let has_geo = |rule: &Value| {
        ["domain", "ip", "source"].iter().any(|key| {
            rule.get(*key).and_then(Value::as_array).is_some_and(|items| {
                items.iter().filter_map(Value::as_str).any(|item| {
                    item.starts_with("geoip:") || item.starts_with("geosite:") || item.starts_with("ext:")
                })
            })
        })
    };

    if let Some(rules) = config.get_mut("routing").and_then(|routing| routing.get_mut("rules")).and_then(Value::as_array_mut) {
        rules.retain(|rule| {
            let target = rule.get("outboundTag").and_then(Value::as_str);
            if target.is_some_and(|tag| block_tags.iter().any(|block| block == tag)) {
                return !has_geo(rule);
            }
            let narrows = ["domain", "ip", "source", "sourcePort", "port", "protocol", "inboundTag"]
                .iter()
                .any(|key| rule.get(*key).is_some());
            let to_balancer = rule.get("balancerTag").is_some();
            let to_proxy = target.is_some_and(|tag| !local_tags.iter().any(|local| local == tag));
            !narrows && (to_balancer || to_proxy)
        });
    }

    // A balancer with no measured server yet, or none alive, sends traffic to
    // its fallback; when that is `direct`, the traffic leaves outside the VPN.
    let first_proxy = config["outbounds"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|outbound| outbound["tag"].as_str())
        .find(|tag| !local_tags.iter().any(|local| local == tag))
        .map(str::to_owned);
    if let Some(balancers) = config.get_mut("routing").and_then(|routing| routing.get_mut("balancers")).and_then(Value::as_array_mut) {
        for balancer in balancers {
            let fallback = balancer.get("fallbackTag").and_then(Value::as_str);
            if fallback.is_some_and(|tag| local_tags.iter().any(|local| local == tag)) {
                match &first_proxy {
                    Some(proxy) => balancer["fallbackTag"] = proxy.clone().into(),
                    None => drop(balancer.as_object_mut().map(|object| object.remove("fallbackTag"))),
                }
            }
        }
    }

    if let Some(dns) = config.get_mut("dns").and_then(Value::as_object_mut) {
        if let Some(servers) = dns.get_mut("servers").and_then(Value::as_array_mut) {
            servers.retain(|server| server.get("domains").is_none());
            for server in servers.iter_mut() {
                if let Some(server) = server.as_object_mut() {
                    for key in ["expectIPs", "expectedIPs", "unexpectedIPs"] {
                        server.remove(key);
                    }
                }
            }
            if servers.is_empty() {
                servers.push(fallback_dns.into());
            }
        }
    }
}

/// Address and port an outbound connects to, in any of the layouts Xray
/// accepts (flat settings, `vnext`, `servers`).
pub fn outbound_endpoint(outbound: &Value) -> Option<(String, u16)> {
    let settings = &outbound["settings"];
    [settings, &settings["vnext"][0], &settings["servers"][0]]
        .into_iter()
        .find_map(|candidate| {
            let address = candidate["address"].as_str()?;
            let port = u16::try_from(candidate["port"].as_u64()?).ok()?;
            Some((address.to_owned(), port))
        })
}

/// The server that actually carries traffic when `connected` (typically a
/// provider's balancer group) sent it out through its outbound `tag`: another
/// server of the list with the same endpoint, which has a real name.
pub fn exit_server<'a>(servers: &'a [Server], connected: &Server, tag: &str) -> Option<&'a Server> {
    let ServerSource::Config(config) = &connected.source else {
        return None;
    };
    let outbound = config["outbounds"].as_array()?.iter().find(|outbound| outbound["tag"] == tag)?;
    let (address, port) = outbound_endpoint(outbound)?;
    servers
        .iter()
        .find(|server| server.id != connected.id && server.address == address && server.port == port)
}

/// A WireGuard/AmneziaWG or Naive server was built without its engine running.
fn no_engine() -> Error {
    Error::InvalidConfig("the engine for this server is not running".into())
}

/// WireGuard, AmneziaWG and Naive servers run on the engine; asking for an
/// Xray outbound of one is a mistake of the caller.
fn not_xray() -> Error {
    Error::InvalidConfig("this server does not run on Xray (WireGuard, AmneziaWG or Naive)".into())
}

/// The outbound a delay probe should go through, tagged `tag`.
pub fn probe_outbound(server: &Server, tag: &str, settings: &Settings) -> Result<Value> {
    let mut outbound = match &server.source {
        ServerSource::Outbound(outbound) => outbound.clone(),
        ServerSource::Config(config) => config["outbounds"]
            .as_array()
            .and_then(|outbounds| outbounds.first())
            .cloned()
            .ok_or_else(|| Error::InvalidConfig("no outbounds".into()))?,
        ServerSource::WireGuard(_) | ServerSource::Naive(_) => return Err(not_xray()),
    };
    outbound["tag"] = tag.into();
    if settings.tls_fragment {
        outbound["streamSettings"]["sockopt"]["dialerProxy"] = TAG_FRAGMENT.into();
    }
    apply_outbound_dpi_tweaks(&mut outbound, settings);
    Ok(outbound)
}

/// Whether a delay probe of `server` has to run the provider's whole config
/// (see [`build_probe_config`]) instead of one outbound of it: a provider's
/// config is a set of outbounds that depend on each other (dialer chains,
/// balancers), and its first outbound alone is often not a server at all.
/// A config that is one server on its own (its first outbound is a proxy that
/// names no other outbound, and nothing is balanced) still shares a batch
/// core: most providers' configs are like that, and a core per server makes
/// a check of hundreds of them several times slower.
pub fn probe_needs_own_core(server: &Server, all: &[Server], settings: &Settings) -> bool {
    let ServerSource::Config(config) = &server.source else {
        return false;
    };
    !(settings.advanced_nodes && nodes::chain(server, all).is_ok_and(|links| links.len() > 1))
        && !config_is_one_server(config)
}

fn config_is_one_server(config: &Value) -> bool {
    let balanced = config["routing"]["balancers"].as_array().is_some_and(|balancers| !balancers.is_empty());
    let Some(first) = config["outbounds"].as_array().and_then(|outbounds| outbounds.first()) else {
        return false;
    };
    let proxy = !matches!(
        first["protocol"].as_str(),
        None | Some("freedom" | "direct" | "blackhole" | "block" | "dns" | "loopback")
    );
    let chained = first["streamSettings"]["sockopt"]["dialerProxy"].is_string() || first["proxySettings"]["tag"].is_string();
    !balanced && proxy && !chained
}

/// The delay probe of a provider-config server: the provider's own outbounds,
/// balancers, observatory and DNS, so that whatever the config chains or
/// balances works as it does on a connection, behind one loopback SOCKS
/// inbound on `port`. Everything goes to the proxy (as on the gateway, see
/// [`proxy_everything`]): the catch-all rule of the provider's routing if it
/// has one, else its first proxy outbound. A throwaway config has one server
/// each, as the tags of two providers' configs would clash.
pub fn build_probe_config(server: &Server, port: u16, settings: &Settings) -> Result<Value> {
    let ServerSource::Config(source) = &server.source else {
        return Err(Error::InvalidConfig("not a provider config".into()));
    };
    let mut config = source.clone();
    let outbounds = config
        .get_mut("outbounds")
        .and_then(Value::as_array_mut)
        .filter(|outbounds| !outbounds.is_empty())
        .ok_or_else(|| Error::InvalidConfig("no outbounds".into()))?;
    let mut has_proxy = false;
    for (index, outbound) in outbounds.iter_mut().enumerate() {
        if outbound["tag"].as_str().is_none_or(str::is_empty) {
            outbound["tag"] = format!("out-{index}").into();
        }
        let protocol = outbound["protocol"].as_str().unwrap_or_default();
        if !matches!(protocol, "freedom" | "direct" | "blackhole" | "block" | "loopback" | "dns") {
            has_proxy = true;
            if settings.tls_fragment && outbound["streamSettings"]["sockopt"]["dialerProxy"].is_null() {
                outbound["streamSettings"]["sockopt"]["dialerProxy"] = TAG_FRAGMENT.into();
            }
            apply_outbound_dpi_tweaks(outbound, settings);
        }
    }
    if !has_proxy {
        return Err(Error::InvalidConfig("no proxy outbound".into()));
    }
    if settings.tls_fragment && !outbounds.iter().any(|o| o["tag"] == TAG_FRAGMENT) {
        outbounds.push(fragment_outbound(settings));
    }
    // The provider picks its server by its own inbounds ("socks" -> balancer);
    // those inbounds are gone, so such rules apply to ours, that is, to all.
    let provider_tags: Vec<String> = config["inbounds"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|inbound| inbound["tag"].as_str().map(str::to_owned))
        .collect();
    let api_tag = config["api"]["tag"].as_str().map(str::to_owned);
    if let Some(rules) = config.pointer_mut("/routing/rules").and_then(Value::as_array_mut) {
        if let Some(api_tag) = api_tag {
            rules.retain(|rule| rule["outboundTag"] != api_tag);
        }
        for rule in rules.iter_mut() {
            let from_provider = rule["inboundTag"]
                .as_array()
                .is_some_and(|tags| !tags.is_empty() && tags.iter().all(|tag| tag.as_str().is_some_and(|tag| provider_tags.iter().any(|t| t == tag))));
            if from_provider {
                if let Some(rule) = rule.as_object_mut() {
                    rule.remove("inboundTag");
                }
            }
        }
    }
    proxy_everything(&mut config, &settings.direct_dns);
    // Xray refuses a rule with nothing to match (what a rule that had only an
    // inbound is now): "any network" says what it was.
    if let Some(rules) = config.pointer_mut("/routing/rules").and_then(Value::as_array_mut) {
        for rule in rules.iter_mut().filter_map(Value::as_object_mut) {
            if rule.keys().all(|key| matches!(key.as_str(), "type" | "ruleTag" | "outboundTag" | "balancerTag")) {
                rule.insert("network".into(), "tcp,udp".into());
            }
        }
    }

    // Where the provider sends everything: its unconditional rule, if one is left.
    let narrowing = ["domain", "ip", "source", "sourcePort", "port", "protocol", "inboundTag", "user", "attrs", "localIP", "localPort"];
    let catch_all = config["routing"]["rules"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|rule| !narrowing.iter().any(|key| rule.get(*key).is_some()))
        .filter(|rule| rule.get("balancerTag").is_some() || rule.get("outboundTag").is_some())
        .map(|rule| {
            let mut route = json!({ "inboundTag": ["probe-in"] });
            for key in ["balancerTag", "outboundTag"] {
                if let Some(tag) = rule.get(key) {
                    route[key] = tag.clone();
                }
            }
            route
        });
    let first_proxy = config["outbounds"].as_array().into_iter().flatten().find(|outbound| {
        let protocol = outbound["protocol"].as_str().unwrap_or_default();
        !matches!(protocol, "freedom" | "direct" | "blackhole" | "block" | "loopback" | "dns") && outbound["tag"] != TAG_FRAGMENT
    });
    let route = catch_all
        .or_else(|| first_proxy.map(|outbound| json!({ "inboundTag": ["probe-in"], "outboundTag": outbound["tag"] })))
        .ok_or_else(|| Error::InvalidConfig("no proxy outbound".into()))?;

    config["inbounds"] = json!([{ "tag": "probe-in", "listen": "127.0.0.1", "port": port, "protocol": "mixed" }]);
    config["log"] = json!({ "loglevel": "none" });
    if let Some(object) = config.as_object_mut() {
        object.remove("api");
    }
    let routing = object_entry(&mut config, "routing");
    let rules = routing.entry("rules").or_insert_with(|| json!([]));
    if let Some(rules) = rules.as_array_mut() {
        rules.insert(0, route);
    }
    Ok(config)
}

/// A config that only measures delays: one loopback SOCKS inbound per server,
/// each wired to that server's outbound. `ports[i]` belongs to `servers[i]`.
pub fn build_probe(servers: &[&Server], ports: &[u16], settings: &Settings) -> Result<Value> {
    build_probe_in(servers, &[], ports, settings)
}

/// [`build_probe`] where a server with a proxy chain ("Advanced node
/// settings") is measured through it: `all` is the whole list the chain is
/// looked up in. A chain that cannot be made is measured without it.
pub fn build_probe_in(servers: &[&Server], all: &[Server], ports: &[u16], settings: &Settings) -> Result<Value> {
    let mut inbounds = Vec::new();
    let mut outbounds = Vec::new();
    let mut rules = Vec::new();
    let mut fragment = settings.tls_fragment && !servers.is_empty();
    for (index, (server, port)) in servers.iter().zip(ports).enumerate() {
        let (inbound, outbound) = (format!("in-{index}"), format!("out-{index}"));
        inbounds.push(json!({
            "tag": inbound,
            "listen": "127.0.0.1",
            "port": port,
            "protocol": "mixed",
        }));
        let links = if settings.advanced_nodes { nodes::chain(server, all).ok() } else { None };
        match links.filter(|links| links.len() > 1) {
            Some(links) => {
                // `links` runs from the first hop to the server; the server's own outbound is `out-N`.
                let mut dialer: Option<String> = None;
                for (hop, link) in links.iter().enumerate() {
                    let last = hop + 1 == links.len();
                    let tag = if last { outbound.clone() } else { format!("{outbound}-hop-{}", hop + 1) };
                    let (value, _, uses_fragment) = nodes::hop_outbound(link, &tag, dialer.as_deref(), settings)
                        .ok_or_else(|| Error::InvalidConfig("a link of the chain is not a plain Xray server".into()))?;
                    fragment |= uses_fragment;
                    outbounds.push(value);
                    dialer = Some(tag);
                }
            }
            None => outbounds.push(probe_outbound(server, &outbound, settings)?),
        }
        rules.push(json!({ "inboundTag": [inbound], "outboundTag": outbound }));
    }
    if fragment {
        outbounds.push(fragment_outbound(settings));
    }
    Ok(json!({
        "log": { "loglevel": "none" },
        "inbounds": inbounds,
        "outbounds": outbounds,
        "routing": { "rules": rules },
    }))
}

#[cfg(test)]
mod tests;
