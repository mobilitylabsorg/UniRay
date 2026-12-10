use std::collections::HashMap;

use serde_json::{json, Value};

use super::*;
use crate::config::{build, build_probe_in, build_with_nodes, LogSink, Runtime};
use crate::links::parse_link;
use crate::model::{new_id, RouteAction, RouteTargets, Routes, RoutingPreset, Rule, RuleAction, RuleKind};

const UUID: &str = "5783a3e7-e373-51cd-8642-c83782b807c5";

fn runtime() -> Runtime {
    Runtime {
        tun: None,
        mixed_port: Some(10808),
        metrics_port: Some(10809),
        metrics_socket: None,
        log: LogSink::Files { error: "/tmp/error.log".into(), access: "/tmp/access.log".into() },
        engine: None,
        corps: Vec::new(),
    }
}

/// A VLESS server named `name` at `host`.
fn node(name: &str, host: &str) -> Server {
    parse_link(&format!("vless://{UUID}@{host}:443?security=tls&sni={host}#{name}")).unwrap()
}

fn chained(mut server: Server, through: &Server) -> Server {
    server.detour = Some(through.id.clone());
    server
}

fn advanced() -> Settings {
    Settings { advanced_nodes: true, ..Default::default() }
}

fn tags(config: &Value, section: &str) -> Vec<String> {
    config[section].as_array().unwrap().iter().map(|item| item["tag"].as_str().unwrap().to_owned()).collect()
}

fn outbound<'a>(config: &'a Value, tag: &str) -> &'a Value {
    config["outbounds"].as_array().unwrap().iter().find(|outbound| outbound["tag"] == tag).unwrap()
}

fn rule_for<'a>(config: &'a Value, tag: &str) -> Vec<&'a Value> {
    config["routing"]["rules"].as_array().unwrap().iter().filter(|rule| rule["outboundTag"] == tag).collect()
}

fn proxy_rule(value: &str, target: Option<&Server>) -> Rule {
    Rule {
        id: new_id(),
        kind: RuleKind::Domain,
        value: value.into(),
        action: RuleAction::Proxy,
        enabled: true,
        target: target.map(|server| server.id.clone()),
    }
}

#[test]
fn off_by_default_chains_and_targets_are_ignored() {
    let hop = node("hop", "hop.example.com");
    let server = chained(node("exit", "exit.example.com"), &hop);
    let all = vec![hop.clone(), server.clone()];
    let settings = Settings {
        custom_rules: vec![proxy_rule("a.example", Some(&hop))],
        route_targets: RouteTargets { global: Some(hop.id.clone()), ..Default::default() },
        ..Default::default()
    };
    assert!(!settings.advanced_nodes);
    let plain = build(&server, &settings, &runtime()).unwrap();
    let with_nodes = build_with_nodes(&server, &all, &settings, &runtime()).unwrap();
    assert_eq!(plain.config, with_nodes.config);
    assert_eq!(with_nodes.proxy_tags, ["proxy"]);
    assert_eq!(tags(&with_nodes.config, "outbounds"), ["proxy", "direct", "block"]);
    assert!(outbound(&with_nodes.config, "proxy")["streamSettings"]["sockopt"].get("dialerProxy").is_none());
}

#[test]
fn a_chain_dials_the_server_through_the_hop() {
    let hop = node("hop", "hop.example.com");
    let server = chained(node("exit", "exit.example.com"), &hop);
    let all = vec![server.clone(), hop.clone()];
    let built = build_with_nodes(&server, &all, &advanced(), &runtime()).unwrap();
    let config = &built.config;

    assert_eq!(tags(config, "outbounds"), ["proxy", "direct", "block", "node-1"]);
    // The server dials through the hop; the hop goes out directly.
    assert_eq!(outbound(config, "proxy")["streamSettings"]["sockopt"]["dialerProxy"], "node-1");
    assert!(outbound(config, "node-1")["streamSettings"]["sockopt"].get("dialerProxy").is_none());
    assert_eq!(outbound(config, "node-1")["settings"]["address"], "hop.example.com");
    // This machine resolves the hop's name, not the server's: that one is
    // resolved at the far end.
    assert_eq!(outbound(config, "node-1")["streamSettings"]["sockopt"]["domainStrategy"], "UseIPv4");
    assert!(outbound(config, "proxy")["streamSettings"]["sockopt"].get("domainStrategy").is_none());
    assert_eq!(config["dns"]["servers"][0]["domains"], json!(["full:hop.example.com"]));
    // Only the server's own counter is the proxied traffic.
    assert_eq!(built.proxy_tags, ["proxy"]);
}

#[test]
fn a_chain_of_three_runs_from_the_first_hop() {
    let first = node("first", "203.0.113.1");
    let second = chained(node("second", "203.0.113.2"), &first);
    let exit = chained(node("exit", "203.0.113.3"), &second);
    let all = vec![exit.clone(), second.clone(), first.clone()];

    let links = chain(&exit, &all).unwrap();
    assert_eq!(links.iter().map(|link| link.name.as_str()).collect::<Vec<_>>(), ["first", "second", "exit"]);

    let config = build_with_nodes(&exit, &all, &advanced(), &runtime()).unwrap().config;
    assert_eq!(tags(&config, "outbounds"), ["proxy", "direct", "block", "node-1", "node-2"]);
    assert_eq!(outbound(&config, "node-1")["settings"]["address"], "203.0.113.1");
    assert!(outbound(&config, "node-1")["streamSettings"]["sockopt"].get("dialerProxy").is_none());
    assert_eq!(outbound(&config, "node-2")["streamSettings"]["sockopt"]["dialerProxy"], "node-1");
    assert_eq!(outbound(&config, "proxy")["streamSettings"]["sockopt"]["dialerProxy"], "node-2");
}

#[test]
fn tls_fragment_goes_on_the_first_hop_only() {
    let hop = node("hop", "203.0.113.1");
    let server = chained(node("exit", "203.0.113.2"), &hop);
    let settings = Settings { tls_fragment: true, ..advanced() };
    let config = build_with_nodes(&server, &[server.clone(), hop], &settings, &runtime()).unwrap().config;
    assert_eq!(outbound(&config, "node-1")["streamSettings"]["sockopt"]["dialerProxy"], "fragment");
    assert_eq!(outbound(&config, "proxy")["streamSettings"]["sockopt"]["dialerProxy"], "node-1");
    assert_eq!(tags(&config, "outbounds").iter().filter(|tag| *tag == "fragment").count(), 1);
}

#[test]
fn a_loop_is_rejected() {
    let mut a = node("a", "a.example.com");
    let mut b = node("b", "b.example.com");
    a.detour = Some(b.id.clone());
    b.detour = Some(a.id.clone());
    let all = vec![a.clone(), b.clone()];

    let err = chain(&a, &all).unwrap_err().to_string();
    assert!(err.contains("loop") && err.contains("a -> b -> a"), "{err}");
    assert!(build_with_nodes(&a, &all, &advanced(), &runtime()).is_err());

    // Saving a loop is refused before it gets there.
    let (a, b) = (node("a", "a.example.com"), node("b", "b.example.com"));
    let c = chained(node("c", "c.example.com"), &b);
    let b = chained(b, &a);
    let all = vec![a.clone(), b.clone(), c.clone()];
    assert!(validate_detour(&all, &a.id, Some(&c.id)).is_err(), "a -> c -> b -> a");
    assert!(validate_detour(&all, &a.id, Some(&a.id)).is_err(), "a -> a");
    assert!(validate_detour(&all, &c.id, Some(&a.id)).is_ok());
    assert!(validate_detour(&all, &c.id, None).is_ok());
}

#[test]
fn a_long_chain_is_refused() {
    let mut servers = vec![node("n0", "203.0.113.10")];
    for index in 1..=MAX_HOPS + 1 {
        let previous = servers.last().unwrap().clone();
        servers.push(chained(node(&format!("n{index}"), &format!("203.0.113.{}", 10 + index)), &previous));
    }
    let last = servers.last().unwrap();
    assert!(chain(last, &servers).unwrap_err().to_string().contains("longer"));
    assert!(chain(&servers[MAX_HOPS], &servers).is_ok());
}

#[test]
fn a_detour_to_a_removed_server_is_no_chain() {
    let mut server = node("exit", "203.0.113.2");
    server.detour = Some("gone".into());
    let built = build_with_nodes(&server, &[server.clone()], &advanced(), &runtime()).unwrap();
    assert_eq!(tags(&built.config, "outbounds"), ["proxy", "direct", "block"]);
    assert!(outbound(&built.config, "proxy")["streamSettings"]["sockopt"].get("dialerProxy").is_none());
}

fn wireguard() -> Server {
    let conf = "[Interface]\nPrivateKey = yAnz5TF+lXXJte14tji3zlMNq+hd2rYUIgJBgB3fBmk=\nAddress = 10.8.0.2/32\n\
                [Peer]\nPublicKey = xTIBA5rboUvnH4htodjb6e697QjLERt1NAB4mZqp8Dg=\nEndpoint = 203.0.113.9:51820\nAllowedIPs = 0.0.0.0/0\n";
    crate::wireguard::server_from_conf(conf).unwrap()
}

fn json_config_server() -> Server {
    crate::subscription::parse_body(
        &json!({
            "remarks": "json",
            "outbounds": [{ "tag": "p", "protocol": "vless", "settings": { "address": "203.0.113.5", "port": 443, "id": UUID, "encryption": "none" } }],
        })
        .to_string(),
    )
    .0
    .remove(0)
}

#[test]
fn only_plain_xray_servers_can_be_chained() {
    let plain = node("plain", "203.0.113.2");
    let wg = wireguard();
    let json_server = json_config_server();
    let all = vec![plain.clone(), wg.clone(), json_server.clone()];

    // Through an engine server or a provider's config: refused.
    assert!(validate_detour(&all, &plain.id, Some(&wg.id)).is_err());
    assert!(validate_detour(&all, &plain.id, Some(&json_server.id)).is_err());
    // From one: refused too.
    assert!(validate_detour(&all, &wg.id, Some(&plain.id)).is_err());
    assert!(validate_detour(&all, &json_server.id, Some(&plain.id)).is_err());
    assert!(validate_detour(&all, &plain.id, Some("missing")).is_err());

    // A chain that was saved before the other server changed kind is an error
    // when connecting, not a silently missing chain.
    let broken = chained(plain.clone(), &wg);
    let all = vec![broken.clone(), wg.clone()];
    assert!(build_with_nodes(&broken, &all, &advanced(), &runtime()).is_err());
    let chained_json = chained(json_server.clone(), &plain);
    let all = vec![chained_json.clone(), plain];
    assert!(build_with_nodes(&chained_json, &all, &advanced(), &runtime()).is_err());
}

#[test]
fn a_rule_can_go_through_another_server() {
    let main = node("main", "main.example.com");
    let other = node("other", "other.example.com");
    let settings = Settings {
        custom_rules: vec![proxy_rule("a.example", Some(&other)), proxy_rule("b.example", None)],
        ..advanced()
    };
    let built = build_with_nodes(&main, &[main.clone(), other.clone()], &settings, &runtime()).unwrap();
    let config = &built.config;

    assert_eq!(tags(config, "outbounds"), ["proxy", "direct", "block", "node-1"]);
    assert_eq!(outbound(config, "node-1")["settings"]["address"], "other.example.com");
    assert_eq!(rule_for(config, "node-1"), [&json!({ "domain": ["domain:a.example"], "outboundTag": "node-1" })]);
    // A rule without a target, and the target being the main server: `proxy`.
    assert!(rule_for(config, "proxy").iter().any(|rule| rule["domain"] == json!(["domain:b.example"])));
    assert_eq!(built.proxy_tags, ["proxy", "node-1"]);
    assert_eq!(config["dns"]["servers"][0]["domains"], json!(["full:main.example.com", "full:other.example.com"]));
}

#[test]
fn a_target_that_is_gone_or_unusable_falls_back_to_the_main_server() {
    let main = node("main", "main.example.com");
    let wg = wireguard();
    let json_server = json_config_server();
    let mut broken = node("broken", "broken.example.com");
    broken.detour = Some(broken.id.clone());
    let mut gone = node("gone", "gone.example.com");
    gone.id = "removed".into();
    let all = vec![main.clone(), wg.clone(), json_server.clone(), broken.clone()];
    for target in [&gone, &wg, &json_server, &broken] {
        let settings = Settings { custom_rules: vec![proxy_rule("a.example", Some(target))], ..advanced() };
        let built = build_with_nodes(&main, &all, &settings, &runtime()).unwrap();
        assert_eq!(tags(&built.config, "outbounds"), ["proxy", "direct", "block"], "{}", target.name);
        assert!(rule_for(&built.config, "proxy").iter().any(|rule| rule["domain"] == json!(["domain:a.example"])), "{}", target.name);
        assert_eq!(built.proxy_tags, ["proxy"]);
    }
}

#[test]
fn a_target_may_be_chained_through_the_main_server() {
    let main = node("main", "main.example.com");
    let inner = chained(node("inner", "inner.example.com"), &main);
    let settings = Settings { custom_rules: vec![proxy_rule("a.example", Some(&inner))], ..advanced() };
    let config = build_with_nodes(&main, &[main.clone(), inner], &settings, &runtime()).unwrap().config;
    assert_eq!(outbound(&config, "node-1")["streamSettings"]["sockopt"]["dialerProxy"], "proxy");
    // Dialing through the main server needs no name resolved here for it.
    assert!(outbound(&config, "node-1")["streamSettings"]["sockopt"].get("domainStrategy").is_none());
}

#[test]
fn a_hop_shared_by_the_chain_and_a_target_is_emitted_once() {
    let hop = node("hop", "hop.example.com");
    let main = chained(node("main", "main.example.com"), &hop);
    let other = chained(node("other", "other.example.com"), &hop);
    let settings = Settings { custom_rules: vec![proxy_rule("a.example", Some(&other))], ..advanced() };
    let built = build_with_nodes(&main, &[main.clone(), hop, other], &settings, &runtime()).unwrap();
    assert_eq!(tags(&built.config, "outbounds"), ["proxy", "direct", "block", "node-1", "node-2"]);
    assert_eq!(outbound(&built.config, "node-2")["streamSettings"]["sockopt"]["dialerProxy"], "node-1");
    assert_eq!(built.proxy_tags, ["proxy", "node-2"]);
}

#[test]
fn categories_can_go_through_a_server() {
    let main = node("main", "main.example.com");
    let other = node("other", "other.example.com");
    let all = vec![main.clone(), other.clone()];

    // Everything else through `other`: a catch-all rule, as for `direct`.
    let settings = Settings {
        routing_preset: RoutingPreset::Global,
        route_targets: RouteTargets { global: Some(other.id.clone()), ..Default::default() },
        ..advanced()
    };
    let config = build_with_nodes(&main, &all, &settings, &runtime()).unwrap().config;
    assert_eq!(config["routing"]["rules"].as_array().unwrap().last().unwrap(), &json!({ "network": "tcp,udp", "outboundTag": "node-1" }));

    // RU through `other`, the rest through the main server.
    let settings = Settings {
        routing_preset: RoutingPreset::Custom,
        custom_routes: Routes { local: RouteAction::Direct, ru: RouteAction::Proxy, global: RouteAction::Proxy },
        route_targets: RouteTargets { ru: Some(other.id.clone()), ..Default::default() },
        ..advanced()
    };
    let config = build_with_nodes(&main, &all, &settings, &runtime()).unwrap().config;
    assert_eq!(rule_for(&config, "node-1").len(), 2);
    assert_eq!(rule_for(&config, "node-1")[1], &json!({ "ip": ["geoip:ru"], "outboundTag": "node-1" }));
    assert!(config["routing"]["rules"].as_array().unwrap().iter().all(|rule| rule.get("network").is_none()));

    // A target on a category that is not `Proxy` does nothing.
    let settings = Settings {
        routing_preset: RoutingPreset::Custom,
        custom_routes: Routes { local: RouteAction::Direct, ru: RouteAction::Direct, global: RouteAction::Proxy },
        route_targets: RouteTargets { ru: Some(other.id.clone()), local: Some(other.id.clone()), ..Default::default() },
        ..advanced()
    };
    let built = build_with_nodes(&main, &all, &settings, &runtime()).unwrap();
    assert_eq!(tags(&built.config, "outbounds"), ["proxy", "direct", "block"]);

    // The target removed: the category follows the main server again.
    let settings = Settings {
        routing_preset: RoutingPreset::Global,
        route_targets: RouteTargets { global: Some("removed".into()), ..Default::default() },
        ..advanced()
    };
    let built = build_with_nodes(&main, &all, &settings, &runtime()).unwrap();
    assert!(built.config["routing"]["rules"].as_array().unwrap().iter().all(|rule| rule.get("network").is_none() && rule.get("domain").is_none()));
}

#[test]
fn targets_work_for_servers_on_the_engine() {
    let wg = wireguard();
    let other = node("other", "other.example.com");
    let settings = Settings { custom_rules: vec![proxy_rule("a.example", Some(&other))], ..advanced() };
    let mut runtime = runtime();
    runtime.engine = Some(crate::config::Engine {
        port: 10900,
        user: "u".into(),
        pass: "p".into(),
        bypass: Vec::new(),
        block_udp: false,
        sniff_excluded: Vec::new(),
    });
    let config = build_with_nodes(&wg, &[wg.clone(), other], &settings, &runtime).unwrap().config;
    assert_eq!(outbound(&config, "proxy")["protocol"], "socks");
    assert_eq!(outbound(&config, "node-1")["protocol"], "vless");
    assert_eq!(rule_for(&config, "node-1").len(), 1);
}

#[test]
fn only_what_the_connection_uses_is_a_dependency() {
    let hop = node("hop", "hop.example.com");
    let main = chained(node("main", "main.example.com"), &hop);
    let target = node("target", "target.example.com");
    let unrelated = node("unrelated", "unrelated.example.com");
    let all = vec![main.clone(), hop.clone(), target.clone(), unrelated.clone()];
    let settings = Settings { custom_rules: vec![proxy_rule("a.example", Some(&target))], ..advanced() };

    let deps = dependencies(&main, &all, &settings);
    for used in [&main, &hop, &target] {
        assert!(deps.contains(&used.id), "{}", used.name);
    }
    assert!(!deps.contains(&unrelated.id));
    // Off: the server alone.
    assert_eq!(dependencies(&main, &all, &Settings::default()), std::slice::from_ref(&main.id));
}

#[test]
fn a_probe_goes_through_the_chain() {
    let hop = node("hop", "203.0.113.1");
    let server = chained(node("exit", "203.0.113.2"), &hop);
    let all = vec![server.clone(), hop.clone()];
    let probe = build_probe_in(&[&server, &hop], &all, &[20001, 20002], &advanced()).unwrap();
    assert_eq!(tags(&probe, "outbounds"), ["out-0-hop-1", "out-0", "out-1"]);
    assert_eq!(outbound(&probe, "out-0")["streamSettings"]["sockopt"]["dialerProxy"], "out-0-hop-1");
    assert_eq!(probe["routing"]["rules"][0], json!({ "inboundTag": ["in-0"], "outboundTag": "out-0" }));
    // Off: each server alone, as before.
    let alone = build_probe_in(&[&server], &all, &[20001], &Settings::default()).unwrap();
    assert_eq!(tags(&alone, "outbounds"), ["out-0"]);
}

#[test]
fn old_state_files_load_unchanged() {
    // A server, a rule and settings as the versions before this one wrote them.
    let server: Server = serde_json::from_value(json!({
        "id": "s1", "name": "old", "protocol": "vless", "address": "a.example", "port": 443,
        "transport": "raw", "security": "tls",
        "source": { "kind": "outbound", "value": { "protocol": "vless" } },
    }))
    .unwrap();
    assert_eq!(server.detour, None);
    let rule: Rule = serde_json::from_value(json!({ "id": "r1", "kind": "domain", "value": "a.example", "action": "proxy" })).unwrap();
    assert_eq!((rule.target, rule.enabled), (None, true));
    let settings: Settings = serde_json::from_value(json!({
        "routingPreset": "bypassRu",
        "customRules": [{ "id": "r1", "kind": "ip", "value": "10.0.0.0/8", "action": "direct", "enabled": true }],
        "selectedServer": "s1",
    }))
    .unwrap();
    assert!(!settings.advanced_nodes);
    assert_eq!(settings.route_targets, RouteTargets::default());
    assert_eq!(settings.custom_rules[0].target, None);

    // And nothing new is written for what does not use it.
    let written = serde_json::to_value(&server).unwrap();
    assert!(written.get("detour").is_none());
    let written = serde_json::to_value(&settings.custom_rules[0]).unwrap();
    assert!(written.get("target").is_none());
    let written = serde_json::to_value(&settings).unwrap();
    assert_eq!(written["advancedNodes"], false);

    // The new fields round-trip.
    let mut chained = server;
    chained.detour = Some("s2".into());
    let back: Server = serde_json::from_value(serde_json::to_value(&chained).unwrap()).unwrap();
    assert_eq!(back.detour.as_deref(), Some("s2"));
}

#[test]
fn a_subscription_update_keeps_the_chain() {
    let mut old = node("exit", "exit.example.com");
    old.subscription_id = Some("sub".into());
    old.detour = Some("hop".into());
    let fresh = node("exit", "exit.example.com");
    let new = crate::subscription::reconcile(&[old.clone()], vec![fresh], "sub");
    assert_eq!(new[0].id, old.id);
    assert_eq!(new[0].detour.as_deref(), Some("hop"));
}

#[test]
fn targets_resolve_in_the_order_rules_are_read() {
    let a = node("a", "a.example.com");
    let b = node("b", "b.example.com");
    let main = node("main", "main.example.com");
    let settings = Settings {
        custom_rules: vec![proxy_rule("x.example", Some(&b)), proxy_rule("y.example", Some(&a))],
        ..advanced()
    };
    let plan = plan(&main, &[main.clone(), a.clone(), b.clone()], &settings).unwrap();
    let map: HashMap<_, _> = [(b.id.clone(), "node-1".to_owned()), (a.id.clone(), "node-2".to_owned())].into();
    assert_eq!(plan.targets, map);
}

#[test]
fn a_server_of_your_own_can_be_edited() {
    let mut server = node("mine", "old.example.com");
    let id = server.id.clone();
    apply_edit(&mut server, Edit { name: Some(" renamed ".into()), address: Some("new.example.com".into()), port: Some(8443), ..Default::default() }).unwrap();
    assert_eq!((server.id.as_str(), server.name.as_str(), server.address.as_str(), server.port), (id.as_str(), "renamed", "new.example.com", 8443));
    assert_eq!(server.link, None);
    let ServerSource::Outbound(outbound) = &server.source else { panic!() };
    assert_eq!(crate::config::outbound_endpoint(outbound), Some(("new.example.com".into(), 8443)));

    // The whole outbound: the display fields follow it.
    let mut replacement = outbound.clone();
    replacement["streamSettings"]["security"] = "none".into();
    replacement["tag"] = "ignored".into();
    apply_edit(&mut server, Edit { outbound: Some(replacement), ..Default::default() }).unwrap();
    assert_eq!(server.security, "none");
    let ServerSource::Outbound(outbound) = &server.source else { panic!() };
    assert!(outbound.get("tag").is_none());

    // Rejected edits change nothing.
    let before = server.clone();
    for edit in [
        Edit { name: Some("  ".into()), ..Default::default() },
        Edit { port: Some(0), ..Default::default() },
        Edit { address: Some(" ".into()), ..Default::default() },
        Edit { outbound: Some(json!("nope")), ..Default::default() },
        Edit { outbound: Some(json!({ "settings": {} })), ..Default::default() },
        Edit { outbound: Some(json!({ "protocol": "vless", "settings": {} })), ..Default::default() },
    ] {
        assert!(apply_edit(&mut server, edit).is_err());
    }
    assert_eq!(server, before);
}

#[test]
fn legacy_layouts_keep_their_shape_when_the_endpoint_is_edited() {
    let mut server = node("legacy", "old.example.com");
    server.source = ServerSource::Outbound(json!({
        "protocol": "vless",
        "settings": { "vnext": [{ "address": "old.example.com", "port": 443, "users": [] }] },
    }));
    apply_edit(&mut server, Edit { address: Some("new.example.com".into()), port: Some(444), ..Default::default() }).unwrap();
    let ServerSource::Outbound(outbound) = &server.source else { panic!() };
    assert_eq!(outbound["settings"]["vnext"][0]["address"], "new.example.com");
    assert_eq!(outbound["settings"]["vnext"][0]["port"], 444);
    assert!(outbound["settings"].get("address").is_none());
}

#[test]
fn a_subscription_server_is_cloned_not_edited() {
    let mut server = node("from sub", "sub.example.com");
    server.subscription_id = Some("sub".into());
    server.delay_ms = Some(40);
    let rename = Edit { name: Some("x".into()), ..Default::default() };
    assert!(apply_edit(&mut server, rename).unwrap_err().to_string().contains("clone"));

    let mut copy = clone_to_manual(&server, "from sub (copy)".into());
    assert_ne!(copy.id, server.id);
    assert_eq!((copy.subscription_id.clone(), copy.delay_ms), (None, None));
    assert_eq!(copy.source, server.source);
    apply_edit(&mut copy, Edit { port: Some(8443), ..Default::default() }).unwrap();
    assert_eq!(copy.port, 8443);
    assert_eq!(server.port, 443);

    // Engine servers: the name only.
    let mut wg = wireguard();
    apply_edit(&mut wg, Edit { name: Some("home".into()), ..Default::default() }).unwrap();
    assert_eq!(wg.name, "home");
    assert!(apply_edit(&mut wg, Edit { port: Some(1), ..Default::default() }).is_err());
}

#[test]
fn chain_labels_name_the_hops_in_order() {
    let hop = node("A", "hop.example.com");
    let exit = chained(node("B", "exit.example.com"), &hop);
    let all = vec![hop.clone(), exit.clone()];
    assert_eq!(chain_labels(&exit, &all, &advanced()), ["A → B"]);
    assert!(chain_labels(&exit, &all, &Settings::default()).is_empty());
    assert!(chain_labels(&hop, &all, &advanced()).is_empty());
    let settings = Settings {
        route_targets: RouteTargets { global: Some(exit.id.clone()), ..Default::default() },
        custom_rules: vec![proxy_rule("a.example", Some(&exit))],
        ..advanced()
    };
    assert_eq!(chain_labels(&hop, &all, &settings), ["A → B"]);
}
