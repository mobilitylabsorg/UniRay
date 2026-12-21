//! Routing presets and user rules -> Xray routing rules.

use std::collections::HashMap;

use serde_json::{json, Value};

use crate::config::{TAG_BLOCK, TAG_DIRECT, TAG_PROXY};
use crate::model::{new_id, RouteAction, Rule, RuleAction, RuleKind, ServiceAction, Settings};

const RU_DOMAINS: [&str; 4] = ["geosite:category-ru", "domain:ru", "domain:su", "domain:xn--p1ai"];

fn outbound(action: RouteAction) -> &'static str {
    match action {
        RouteAction::Direct => TAG_DIRECT,
        RouteAction::Proxy => TAG_PROXY,
        RouteAction::Block => TAG_BLOCK,
    }
}

/// User rules first (they win), then the ready services of the custom
/// profile, then the three categories of the routes:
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
    // A service sent to the VPN goes through the server the rest of the
    // internet's VPN goes through (the main one, unless a target is set).
    let service_proxy = proxy_tag(&settings.route_targets.global);
    for (service, action) in settings.services() {
        let tag = match action {
            ServiceAction::Direct => TAG_DIRECT,
            ServiceAction::Block => TAG_BLOCK,
            // `Default` never gets here (`services::chosen` skips it).
            ServiceAction::Proxy | ServiceAction::Default => service_proxy.as_str(),
        };
        if !service.domains.is_empty() {
            rules.push(json!({ "domain": service.domains, "outboundTag": tag }));
        }
        if !service.ips.is_empty() {
            rules.push(json!({ "ip": service.ips, "outboundTag": tag }));
        }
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
    for (service, action) in settings.services() {
        let domains = service.domains.iter().map(|domain| domain.to_string());
        match action {
            ServiceAction::Direct => split.direct.extend(domains),
            ServiceAction::Proxy => split.proxy.extend(domains),
            ServiceAction::Block | ServiceAction::Default => {}
        }
    }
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

/// Where the user's rules go in a provider's JSON config, which has its own
/// tags: its direct and block outbounds, and the route of its catch-all
/// (`("outboundTag", tag)` or `("balancerTag", tag)`) for `Proxy`.
pub struct ProviderTags<'a> {
    pub direct: &'a str,
    pub block: &'a str,
    pub proxy: Option<(&'a str, &'a str)>,
}

/// The user's own rules for a provider's JSON config. Its routing stays, but
/// these come first, as they do on top of the routes everywhere else: a
/// "this app directly" rule would otherwise do nothing with most servers of
/// a subscription. Services and the routes' categories are left to the
/// provider. A `Proxy` rule with no known proxy route is left out.
pub fn provider_rules(settings: &Settings, tags: &ProviderTags) -> Vec<Value> {
    settings
        .custom_rules
        .iter()
        .filter(|rule| rule.enabled && !rule.value.trim().is_empty())
        .filter(|rule| rule.kind != RuleKind::Process || !cfg!(target_os = "android"))
        .filter_map(|rule| {
            let (key, tag) = match rule.action {
                RuleAction::Direct => ("outboundTag", tags.direct),
                RuleAction::Block => ("outboundTag", tags.block),
                RuleAction::Proxy => tags.proxy?,
            };
            // `custom_rule` names our own direct and block tags: the
            // provider's are put in their place.
            let mut value = custom_rule(rule, tag);
            let object = value.as_object_mut()?;
            object.remove("outboundTag");
            object.insert(key.to_owned(), tag.into());
            Some(value)
        })
        .collect()
}

/// Private ranges, for when `geoip.dat` (and its `geoip:private`) is absent.
const PRIVATE_NETS: [&str; 8] =
    ["10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16", "127.0.0.0/8", "169.254.0.0/16", "100.64.0.0/10", "fc00::/7", "fe80::/10"];

/// The "local and RU directly" preset (`RoutingPreset::BypassRu`: the `local`
/// and `ru` categories of [`rules`]) as `Direct` user rules, for the places
/// that have no routes of their own to choose: the gateway, and provider JSON
/// configs, where only user rules are applied ([`provider_rules`]). Same
/// matchers as the categories; those that need a geo database are left out
/// when it is missing (`geo_site`: `geosite.dat`, `geo_ip`: `geoip.dat`), and
/// the private ranges are then spelled out. `.ru`, `.su` and `.рф` need none.
pub fn local_and_ru_direct_rules(geo_site: bool, geo_ip: bool) -> Vec<Rule> {
    let rule = |kind: RuleKind, value: &str| Rule {
        id: new_id(),
        kind,
        value: value.to_owned(),
        action: RuleAction::Direct,
        enabled: true,
        target: None,
    };
    let mut rules = Vec::new();
    if geo_site {
        rules.push(rule(RuleKind::Domain, "geosite:private"));
    }
    if geo_ip {
        rules.push(rule(RuleKind::Ip, "geoip:private"));
    } else {
        rules.extend(PRIVATE_NETS.iter().map(|net| rule(RuleKind::Ip, net)));
    }
    rules.extend(RU_DOMAINS.iter().filter(|matcher| geo_site || !matcher.starts_with("geosite:")).map(|matcher| rule(RuleKind::Domain, matcher)));
    if geo_ip {
        rules.push(rule(RuleKind::Ip, "geoip:ru"));
    }
    rules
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
    let value = value.trim();
    #[cfg(windows)]
    let value = &on_disk_case(value);
    value.replace('\\', "/")
}

/// Xray compares a path with the one Windows reports for the process
/// (`C:\Windows\System32\curl.exe`, the case of the file on disk), and
/// case-sensitively, while the rule's path may come from anywhere
/// (`C:\WINDOWS\system32\curl.exe` from WMI, or typed by hand). A path that
/// exists is rewritten as the disk spells it; any other value stays as it is.
#[cfg(windows)]
fn on_disk_case(value: &str) -> String {
    let folder = value.ends_with(['\\', '/']);
    if !folder && !value.contains(['\\', '/']) {
        return value.to_owned();
    }
    match std::fs::canonicalize(value) {
        Ok(path) => {
            let path = path.to_string_lossy();
            if path.starts_with(r"\\?\UNC\") {
                return value.to_owned();
            }
            let path = path.strip_prefix(r"\\?\").unwrap_or(&path);
            if folder && !path.ends_with('\\') { format!("{path}\\") } else { path.to_owned() }
        }
        Err(_) => value.to_owned(),
    }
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
    use crate::model::{RoutingPreset, Routes};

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

    fn with_services(routes: &[(&str, ServiceAction)]) -> Settings {
        Settings {
            routing_preset: RoutingPreset::Custom,
            custom_routes: Routes { local: RouteAction::Direct, ru: RouteAction::Direct, global: RouteAction::Proxy },
            service_routes: routes.iter().map(|(id, action)| (id.to_string(), *action)).collect(),
            ..Default::default()
        }
    }

    #[test]
    fn services_without_a_choice_add_nothing() {
        let custom = rules(&with_services(&[("steam", ServiceAction::Default)]));
        let plain = rules(&Settings { routing_preset: RoutingPreset::BypassRu, ..Default::default() });
        assert_eq!(custom, plain);
    }

    #[test]
    fn chosen_services_go_after_user_rules_and_before_the_categories() {
        let mut settings = with_services(&[("telegram", ServiceAction::Proxy), ("steam", ServiceAction::Direct)]);
        settings.custom_rules = vec![rule(RuleKind::Domain, "ads.example.com", RuleAction::Block)];
        settings.block_ads = true;
        let built = rules(&settings);
        assert_eq!(built[0], json!({ "domain": ["domain:ads.example.com"], "outboundTag": "block" }));
        assert_eq!(built[1], json!({ "domain": ["geosite:category-ads-all"], "outboundTag": "block" }));
        // Catalog order: telegram before steam; telegram has domains and ips.
        assert_eq!(built[2], json!({ "domain": ["geosite:telegram"], "outboundTag": "proxy" }));
        assert_eq!(built[3], json!({ "ip": ["geoip:telegram"], "outboundTag": "proxy" }));
        assert_eq!(built[4], json!({ "domain": ["geosite:steam"], "outboundTag": "direct" }));
        assert_eq!(built[5], json!({ "domain": ["geosite:private"], "outboundTag": "direct" }));
        assert_eq!(built.last().unwrap(), &json!({ "ip": ["geoip:ru"], "outboundTag": "direct" }));
    }

    #[test]
    fn google_blocked_keeps_youtube_and_gemini_on_the_proxy() {
        let built = rules(&with_services(&[("google", ServiceAction::Block)]));
        let youtube = built.iter().position(|rule| rule["domain"] == json!(["geosite:youtube"])).unwrap();
        let google = built.iter().position(|rule| rule["domain"] == json!(["geosite:google"])).unwrap();
        assert_eq!(built[youtube]["outboundTag"], "proxy");
        assert!(youtube < google, "the narrow rule must come first");
        assert_eq!(built[google]["outboundTag"], "block");
    }

    #[test]
    fn a_template_ignores_the_services() {
        let mut settings = with_services(&[("steam", ServiceAction::Direct)]);
        settings.routing_preset = RoutingPreset::BypassRu;
        assert_eq!(rules(&settings), rules(&Settings { routing_preset: RoutingPreset::BypassRu, ..Default::default() }));
        assert!(!dns_split(&settings).direct.contains(&"geosite:steam".to_owned()));
    }

    #[test]
    fn services_are_resolved_the_way_they_are_routed() {
        let split = dns_split(&with_services(&[("steam", ServiceAction::Direct), ("discord", ServiceAction::Proxy)]));
        assert!(split.direct.contains(&"geosite:steam".to_owned()));
        assert!(!split.direct.contains(&"geosite:discord".to_owned()));
        assert!(split.proxy.contains(&"geosite:discord".to_owned()));
        assert!(split.direct.contains(&"geosite:category-ru".to_owned()));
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

    #[test]
    fn local_and_ru_direct_follow_the_categories_and_the_geo_files() {
        let direct = |rules: &[Rule]| rules.iter().map(|r| (r.kind, r.value.clone())).collect::<Vec<_>>();
        let full = local_and_ru_direct_rules(true, true);
        assert!(full.iter().all(|rule| rule.action == RuleAction::Direct && rule.enabled));
        assert_eq!(
            direct(&full),
            vec![
                (RuleKind::Domain, "geosite:private".to_owned()),
                (RuleKind::Ip, "geoip:private".to_owned()),
                (RuleKind::Domain, "geosite:category-ru".to_owned()),
                (RuleKind::Domain, "domain:ru".to_owned()),
                (RuleKind::Domain, "domain:su".to_owned()),
                (RuleKind::Domain, "domain:xn--p1ai".to_owned()),
                (RuleKind::Ip, "geoip:ru".to_owned()),
            ]
        );
        // The same matchers the BypassRu preset itself emits.
        let preset = rules(&Settings { routing_preset: RoutingPreset::BypassRu, ..Default::default() });
        assert_eq!(preset[1], json!({ "ip": ["geoip:private"], "outboundTag": "direct" }));
        assert_eq!(preset[2]["domain"], json!(RU_DOMAINS));

        let bare = direct(&local_and_ru_direct_rules(false, false));
        assert!(bare.iter().all(|(_, value)| !value.starts_with("geo")), "{bare:?}");
        assert!(bare.contains(&(RuleKind::Ip, "192.168.0.0/16".to_owned())));
        assert!(bare.contains(&(RuleKind::Domain, "domain:ru".to_owned())));
    }
}
