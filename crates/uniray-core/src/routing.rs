//! Routing presets and user rules -> Xray routing rules.

use std::collections::HashMap;

use serde_json::{json, Value};

use crate::config::{TAG_BLOCK, TAG_DIRECT, TAG_PROXY};
use crate::model::{RouteAction, Rule, RuleAction, RuleKind, Settings};

const RU_DOMAINS: [&str; 4] = ["geosite:category-ru", "domain:ru", "domain:su", "domain:xn--p1ai"];

fn outbound(action: RouteAction) -> &'static str {
    match action {
        RouteAction::Direct => TAG_DIRECT,
        RouteAction::Proxy => TAG_PROXY,
        RouteAction::Block => TAG_BLOCK,
    }
}

/// User rules first (they win), then the three categories of the routes:
/// local, RU, and everything else as the last, catch-all rule. A category
/// that goes where the rest of the internet goes needs no rule of its own.
pub fn rules(settings: &Settings) -> Vec<Value> {
    rules_to(settings, &HashMap::new())
}

/// [`rules`] with the servers `Proxy` rules and categories may go through
/// ("Advanced node settings"): `nodes` maps a server id to its outbound tag.
/// A target missing from it is the main server.
pub fn rules_to(settings: &Settings, nodes: &HashMap<String, String>) -> Vec<Value> {
    let proxy_tag = |target: &Option<String>| -> String {
        target.as_ref().and_then(|id| nodes.get(id)).map_or(TAG_PROXY, String::as_str).to_owned()
    };
    let category_tag = |action: RouteAction, target: &Option<String>| -> String {
        match action {
            RouteAction::Proxy => proxy_tag(target),
            other => outbound(other).to_owned(),
        }
    };
    let mut rules: Vec<Value> = settings
        .custom_rules
        .iter()
        .filter(|rule| rule.enabled && !rule.value.trim().is_empty())
        // Android picks its apps in the VPN service (per-app), not by process.
        .filter(|rule| rule.kind != RuleKind::Process || !cfg!(target_os = "android"))
        .map(|rule| custom_rule(rule, &proxy_tag(&rule.target)))
        .collect();

    if settings.block_ads {
        rules.push(json!({ "domain": ["geosite:category-ads-all"], "outboundTag": TAG_BLOCK }));
    }
    let routes = settings.routes();
    let targets = &settings.route_targets;
    let (local, ru, global) = (
        category_tag(routes.local, &targets.local),
        category_tag(routes.ru, &targets.ru),
        category_tag(routes.global, &targets.global),
    );
    if local != global {
        rules.push(json!({ "domain": ["geosite:private"], "outboundTag": local }));
        rules.push(json!({ "ip": ["geoip:private"], "outboundTag": local }));
    }
    if ru != global {
        rules.push(json!({ "domain": RU_DOMAINS, "outboundTag": ru }));
        rules.push(json!({ "ip": ["geoip:ru"], "outboundTag": ru }));
    }
    // Xray sends what matches nothing to the first outbound, the proxy.
    if global != TAG_PROXY {
        rules.push(json!({ "network": "tcp,udp", "outboundTag": global }));
    }
    rules
}

/// Which DNS server resolves which domains. A domain must be resolved the
/// way it will be connected to: a direct connection needs the answer of the
/// direct DNS (a CDN's nearest node, not the VPN exit's).
#[derive(Debug, Default, PartialEq, Eq)]
pub struct DnsSplit {
    /// Resolved by the direct DNS.
    pub direct: Vec<String>,
    /// Resolved by the remote DNS, through the proxy.
    pub proxy: Vec<String>,
    /// The direct DNS resolves everything not listed in `proxy`: the rest of
    /// the internet is routed directly.
    pub direct_by_default: bool,
}

pub fn dns_split(settings: &Settings) -> DnsSplit {
    let rules = settings.custom_rules.iter().filter(|rule| {
        rule.enabled && rule.kind == RuleKind::Domain && !rule.value.trim().is_empty()
    });
    let by = |action: RuleAction| -> Vec<String> {
        rules.clone().filter(|rule| rule.action == action).map(|rule| domain_matcher(&rule.value)).collect()
    };
    let mut split = DnsSplit { direct: by(RuleAction::Direct), proxy: by(RuleAction::Proxy), ..Default::default() };
    let routes = settings.routes();
    split.direct_by_default = routes.global == RouteAction::Direct;
    let ru = || RU_DOMAINS.iter().map(|domain| domain.to_string());
    if split.direct_by_default {
        if routes.ru == RouteAction::Proxy {
            split.proxy.extend(ru());
        }
        // Everything is direct anyway.
        split.direct.clear();
    } else if routes.ru == RouteAction::Direct {
        split.direct.extend(ru());
    }
    split
}

fn custom_rule(rule: &Rule, proxy_tag: &str) -> Value {
    let outbound = match rule.action {
        RuleAction::Proxy => proxy_tag,
        RuleAction::Direct => TAG_DIRECT,
        RuleAction::Block => TAG_BLOCK,
    };
    match rule.kind {
        RuleKind::Domain => json!({ "domain": [domain_matcher(&rule.value)], "outboundTag": outbound }),
        RuleKind::Ip => json!({ "ip": [rule.value.trim()], "outboundTag": outbound }),
        RuleKind::Process => json!({ "process": [process_matcher(&rule.value)], "outboundTag": outbound }),
    }
}

/// What Xray's `process` matcher reads: a name, an absolute path or a folder
/// (a trailing `/`), with `/` as the separator, as Windows paths are written
/// by Xray itself (`C:/Program Files/App/app.exe`).
pub(crate) fn process_matcher(value: &str) -> String {
    value.trim().replace('\\', "/")
}

/// A bare `example.com` means the domain and its subdomains; Xray would read
/// it as a substring match, which is rarely what the user wants.
pub(crate) fn domain_matcher(value: &str) -> String {
    let value = value.trim();
    const PREFIXES: [&str; 7] = ["domain:", "full:", "keyword:", "regexp:", "geosite:", "ext:", "dotless:"];
    if PREFIXES.iter().any(|prefix| value.starts_with(prefix)) {
        value.to_owned()
    } else {
        format!("domain:{value}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{new_id, RoutingPreset, Routes};

    fn rule(kind: RuleKind, value: &str, action: RuleAction) -> Rule {
        Rule { id: new_id(), kind, value: value.into(), action, enabled: true, target: None }
    }

    #[test]
    #[cfg(not(target_os = "android"))]
    fn app_rules_use_the_process_matcher_and_win_over_the_profile() {
        let settings = Settings {
            routing_preset: RoutingPreset::BypassRu,
            custom_rules: vec![
                rule(RuleKind::Process, "chrome.exe", RuleAction::Proxy),
                rule(RuleKind::Process, r"C:\Program Files\Steam\steam.exe", RuleAction::Direct),
                rule(RuleKind::Process, r"C:\Games\", RuleAction::Block),
                rule(RuleKind::Process, "  ", RuleAction::Block),
            ],
            ..Default::default()
        };
        let built = rules(&settings);
        assert_eq!(built[0], json!({ "process": ["chrome.exe"], "outboundTag": "proxy" }));
        assert_eq!(built[1], json!({ "process": ["C:/Program Files/Steam/steam.exe"], "outboundTag": "direct" }));
        assert_eq!(built[2], json!({ "process": ["C:/Games/"], "outboundTag": "block" }));
        assert_ne!(built[3]["process"], json!([""]));
    }

    #[test]
    fn app_rules_do_not_touch_the_dns_split() {
        let settings = Settings {
            custom_rules: vec![rule(RuleKind::Process, "chrome", RuleAction::Direct)],
            ..Default::default()
        };
        assert_eq!(dns_split(&settings), dns_split(&Settings::default()));
    }

    #[test]
    fn global_preset_has_no_rules() {
        let settings = Settings { routing_preset: RoutingPreset::Global, ..Default::default() };
        assert!(rules(&settings).is_empty());
    }

    #[test]
    fn block_ads_rule_routes_ads_to_block() {
        let settings = Settings { block_ads: true, ..Default::default() };
        let built = rules(&settings);
        assert_eq!(built[0], json!({ "domain": ["geosite:category-ads-all"], "outboundTag": "block" }));
    }

    #[test]
    fn custom_rules_precede_preset() {
        let mut blocked = rule(RuleKind::Domain, "ads.example.com", RuleAction::Block);
        let mut settings = Settings {
            routing_preset: RoutingPreset::BypassRu,
            custom_rules: vec![blocked.clone(), rule(RuleKind::Ip, "10.1.0.0/16", RuleAction::Proxy)],
            ..Default::default()
        };
        let built = rules(&settings);
        assert_eq!(built[0], json!({ "domain": ["domain:ads.example.com"], "outboundTag": "block" }));
        assert_eq!(built[1], json!({ "ip": ["10.1.0.0/16"], "outboundTag": "proxy" }));
        assert_eq!(built.len(), 6);
        assert_eq!(built[5], json!({ "ip": ["geoip:ru"], "outboundTag": "direct" }));

        blocked.enabled = false;
        settings.custom_rules[0] = blocked;
        assert_eq!(rules(&settings).len(), 5);
    }

    #[test]
    fn prefixed_matchers_are_kept() {
        assert_eq!(domain_matcher("geosite:google"), "geosite:google");
        assert_eq!(domain_matcher(" full:a.b "), "full:a.b");
        assert_eq!(domain_matcher("a.b"), "domain:a.b");
    }

    #[test]
    fn direct_domains_feed_direct_dns() {
        let settings = Settings {
            routing_preset: RoutingPreset::BypassLan,
            custom_rules: vec![
                rule(RuleKind::Domain, "bank.example", RuleAction::Direct),
                rule(RuleKind::Domain, "x.example", RuleAction::Proxy),
            ],
            ..Default::default()
        };
        assert_eq!(dns_split(&settings).direct, ["domain:bank.example"]);
    }

    fn with_routes(local: RouteAction, ru: RouteAction, global: RouteAction) -> Settings {
        Settings { routing_preset: RoutingPreset::Custom, custom_routes: Routes { local, ru, global }, ..Default::default() }
    }

    #[test]
    fn templates_keep_the_old_presets_rules() {
        // What the three fixed presets produced before the routes existed.
        let old_lan = [
            json!({ "domain": ["geosite:private"], "outboundTag": "direct" }),
            json!({ "ip": ["geoip:private"], "outboundTag": "direct" }),
        ];
        let lan = Settings { routing_preset: RoutingPreset::BypassLan, ..Default::default() };
        assert_eq!(rules(&lan), old_lan);
        let ru = Settings { routing_preset: RoutingPreset::BypassRu, ..Default::default() };
        assert_eq!(
            rules(&ru),
            [
                old_lan[0].clone(),
                old_lan[1].clone(),
                json!({ "domain": RU_DOMAINS, "outboundTag": "direct" }),
                json!({ "ip": ["geoip:ru"], "outboundTag": "direct" }),
            ]
        );
    }

    #[test]
    fn global_block_with_ru_direct() {
        let settings = with_routes(RouteAction::Direct, RouteAction::Direct, RouteAction::Block);
        let built = rules(&settings);
        assert_eq!(built.len(), 5);
        assert_eq!(built[2], json!({ "domain": RU_DOMAINS, "outboundTag": "direct" }));
        assert_eq!(built[3], json!({ "ip": ["geoip:ru"], "outboundTag": "direct" }));
        assert_eq!(built[4], json!({ "network": "tcp,udp", "outboundTag": "block" }));
        // DNS for what is blocked is not split: only the RU domains go direct.
        let split = dns_split(&settings);
        assert!(!split.direct_by_default);
        assert_eq!(split.direct, RU_DOMAINS);
    }

    #[test]
    fn categories_equal_to_global_need_no_rule() {
        let settings = with_routes(RouteAction::Block, RouteAction::Block, RouteAction::Block);
        assert_eq!(rules(&settings), [json!({ "network": "tcp,udp", "outboundTag": "block" })]);
        let settings = with_routes(RouteAction::Proxy, RouteAction::Direct, RouteAction::Proxy);
        assert_eq!(rules(&settings).len(), 2);
    }

    #[test]
    fn global_direct_resolves_directly_except_the_proxied() {
        let mut settings = with_routes(RouteAction::Direct, RouteAction::Proxy, RouteAction::Direct);
        settings.custom_rules = vec![
            rule(RuleKind::Domain, "bank.example", RuleAction::Direct),
            rule(RuleKind::Domain, "x.example", RuleAction::Proxy),
        ];
        let split = dns_split(&settings);
        assert!(split.direct_by_default);
        assert!(split.direct.is_empty());
        assert_eq!(split.proxy[0], "domain:x.example");
        assert_eq!(&split.proxy[1..], RU_DOMAINS);
    }

    #[test]
    fn custom_matching_a_template_is_that_template() {
        for preset in RoutingPreset::TEMPLATES {
            assert_eq!(RoutingPreset::of(preset.routes().unwrap()), preset);
        }
        let routes = Routes { local: RouteAction::Block, ru: RouteAction::Direct, global: RouteAction::Block };
        assert_eq!(RoutingPreset::of(routes), RoutingPreset::Custom);
    }

    #[test]
    fn old_state_maps_to_the_same_behaviour() {
        let routes = |local, ru, global| Routes { local, ru, global };
        use RouteAction::{Direct, Proxy};
        for (old, expected) in [
            ("global", routes(Proxy, Proxy, Proxy)),
            ("bypassLan", routes(Direct, Proxy, Proxy)),
            ("bypassRu", routes(Direct, Direct, Proxy)),
        ] {
            // A state.json written before the routes: only `routingPreset`.
            let settings: Settings = serde_json::from_value(json!({ "routingPreset": old })).unwrap();
            assert_eq!(settings.routes(), expected, "{old}");
        }
    }

    #[test]
    fn unknown_values_fall_back_instead_of_failing() {
        for bad in [json!("bypassMars"), json!(7), json!(null), json!({ "x": 1 })] {
            let settings: Settings = serde_json::from_value(json!({ "routingPreset": bad, "mixedPort": 1234 })).unwrap();
            assert_eq!(settings.routing_preset, RoutingPreset::BypassLan);
            assert_eq!(settings.mixed_port, 1234);
        }
        let settings: Settings = serde_json::from_value(json!({
            "routingPreset": "custom",
            "customRoutes": { "global": "block", "ru": "teleport" },
        }))
        .unwrap();
        assert_eq!(settings.routes().global, RouteAction::Block);
        assert_eq!(settings.routes().ru, RouteAction::Proxy);
    }
}
