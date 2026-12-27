use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// What a server is built from.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(tag = "kind", content = "value", rename_all = "camelCase")]
pub enum ServerSource {
    /// A single Xray outbound object (without `tag`), produced from a share link.
    Outbound(Value),
    /// A complete Xray config from a JSON subscription. Its outbounds, routing
    /// and DNS are used as is; inbounds are replaced with ours.
    Config(Value),
    /// A WireGuard or AmneziaWG server. Not Xray: it runs on the engine, see
    /// [`crate::wireguard`] and [`crate::engine`].
    WireGuard(crate::wireguard::WgConfig),
    /// A NaiveProxy server. Not Xray: `naive` runs it behind the engine, see
    /// [`crate::naive`].
    Naive(crate::naive::NaiveConfig),
}

impl ServerSource {
    /// Whether this server runs on Xray (else on the engine).
    pub fn is_xray(&self) -> bool {
        matches!(self, ServerSource::Outbound(_) | ServerSource::Config(_))
    }

    /// Whether this is a single Xray outbound: the only kind that can be a
    /// hop of a proxy chain or a rule's target server.
    pub fn is_outbound(&self) -> bool {
        matches!(self, ServerSource::Outbound(_))
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Server {
    pub id: String,
    pub name: String,
    /// `vless`, `vmess`, `trojan`, `shadowsocks`, `hysteria`, `amneziawg`,
    /// `wireguard`, `naive` or `custom`.
    pub protocol: String,
    pub address: String,
    pub port: u16,
    /// Transport method, for display (`raw`, `websocket`, `xhttp`, ...).
    pub transport: String,
    /// Transport security, for display (`none`, `tls`, `reality`).
    pub security: String,
    pub source: ServerSource,
    /// The share link the server was imported from, if any.
    #[serde(default)]
    pub link: Option<String>,
    #[serde(default)]
    pub subscription_id: Option<String>,
    /// Last measured delay in milliseconds, `-1` when the test failed.
    #[serde(default)]
    pub delay_ms: Option<i64>,
    /// "Advanced node settings": the id of the server this one is reached
    /// through (a proxy chain, `me -> detour -> this`). Only Xray outbound
    /// servers can be chained, see [`crate::nodes`]. Ignored while
    /// `Settings::advanced_nodes` is off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detour: Option<String>,
    /// Problems found while importing that do not prevent using the server.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

/// Traffic quota reported by the panel in `subscription-userinfo`.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct UserInfo {
    pub upload: u64,
    pub download: u64,
    /// Total quota in bytes, `0` means unlimited.
    pub total: u64,
    /// Expiration as unix seconds, `None` means never.
    pub expire: Option<i64>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Subscription {
    pub id: String,
    pub name: String,
    pub url: String,
    /// Unix seconds of the last successful update.
    #[serde(default)]
    pub updated_at: Option<i64>,
    /// Update interval advertised by the panel, in hours.
    #[serde(default)]
    pub update_interval_hours: Option<u32>,
    #[serde(default)]
    pub user_info: Option<UserInfo>,
    /// The panel reported that HWID device limit is enabled.
    #[serde(default)]
    pub hwid_active: bool,
    #[serde(default)]
    pub support_url: Option<String>,
    #[serde(default)]
    pub web_page_url: Option<String>,
    #[serde(default)]
    pub announce: Option<String>,
    #[serde(default)]
    pub last_error: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum Mode {
    /// Local mixed (SOCKS/HTTP) inbound + system proxy.
    #[default]
    Proxy,
    /// TUN interface capturing all traffic.
    Tun,
}

/// What happens to one category of traffic.
#[derive(Serialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum RouteAction {
    /// Out the physical interface, around the VPN.
    Direct,
    /// Through the VPN server.
    #[default]
    Proxy,
    Block,
}

/// Unknown values fall back, see `RoutingPreset`.
impl<'de> Deserialize<'de> for RouteAction {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = serde_json::Value::deserialize(deserializer)?;
        Ok(match value.as_str() {
            Some("direct") => Self::Direct,
            Some("block") => Self::Block,
            _ => Self::Proxy,
        })
    }
}

/// The three categories of traffic and what to do with each.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct Routes {
    /// Private and local addresses (LAN, `.local`, localhost).
    pub local: RouteAction,
    /// Russian addresses and domains (geoip:ru, geosite ru, .ru/.su/.рф).
    pub ru: RouteAction,
    /// Everything else.
    pub global: RouteAction,
}

impl Default for Routes {
    fn default() -> Self {
        Self { local: RouteAction::Direct, ru: RouteAction::Proxy, global: RouteAction::Proxy }
    }
}

/// The profile of the routes: a template that fills the three choices, or
/// `Custom`, which uses `Settings::custom_routes`.
#[derive(Serialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum RoutingPreset {
    /// Everything through the proxy.
    Global,
    /// Private networks directly.
    #[default]
    BypassLan,
    /// Private networks and Russian sites directly.
    BypassRu,
    /// Any other combination: the choices are in `Settings::custom_routes`.
    Custom,
}

impl RoutingPreset {
    /// The templates, in the order the UI lists them.
    pub const TEMPLATES: [RoutingPreset; 3] = [Self::Global, Self::BypassLan, Self::BypassRu];

    /// The choices a template stands for; `None` for `Custom`.
    pub fn routes(self) -> Option<Routes> {
        let (local, ru, global) = match self {
            Self::Global => (RouteAction::Proxy, RouteAction::Proxy, RouteAction::Proxy),
            Self::BypassLan => (RouteAction::Direct, RouteAction::Proxy, RouteAction::Proxy),
            Self::BypassRu => (RouteAction::Direct, RouteAction::Direct, RouteAction::Proxy),
            Self::Custom => return None,
        };
        Some(Routes { local, ru, global })
    }

    /// The template whose choices these are, `Custom` if none.
    pub fn of(routes: Routes) -> Self {
        Self::TEMPLATES.into_iter().find(|preset| preset.routes() == Some(routes)).unwrap_or(Self::Custom)
    }
}

/// An unknown value (a newer version's template, a hand edit) must not make
/// the whole state unreadable: it falls back to the default.
impl<'de> Deserialize<'de> for RoutingPreset {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = serde_json::Value::deserialize(deserializer)?;
        Ok(match value.as_str() {
            Some("global") => Self::Global,
            Some("bypassLan") => Self::BypassLan,
            Some("bypassRu") => Self::BypassRu,
            Some("custom") => Self::Custom,
            _ => Self::default(),
        })
    }
}

/// What to do with a service from the catalog (`crate::services`).
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum ServiceAction {
    /// Whatever the three choices of the routes decide for its addresses.
    #[default]
    Default,
    Proxy,
    Direct,
    Block,
}

/// The service map without the entries whose action this build does not know.
fn lenient_services<'de, D>(deserializer: D) -> Result<BTreeMap<String, ServiceAction>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = BTreeMap::<String, Value>::deserialize(deserializer).unwrap_or_default();
    Ok(raw
        .into_iter()
        .filter_map(|(id, value)| ServiceAction::deserialize(value).ok().map(|action| (id, action)))
        .collect())
}

/// The look of the UI: one of three colour sets (each with a day and a night
/// variant), with its own corner radius and power-button shape.
#[derive(Serialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum Theme {
    #[default]
    Classic,
    Gamer,
    Anime,
    /// Not in the list until it is found.
    Zebra,
    /// The user's own, see [`CustomStyle`].
    Custom,
}

/// The user's own theme: the colour as `#rrggbb`, how much of it the
/// backgrounds take (`none`, `soft`, `strong`) and the corners (`sharp`,
/// `medium`, `round`). Only the frontend reads it (src/lib/customStyle.ts),
/// which puts its defaults in place of an unknown or an empty value.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct CustomStyle {
    pub accent: String,
    pub tint: String,
    pub shape: String,
}

/// A hand edit must not make the whole state unreadable.
fn lenient_style<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<CustomStyle, D::Error> {
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(serde_json::from_value(value).unwrap_or_default())
}

/// Day, night, or whatever the system is set to.
#[derive(Serialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum ColorMode {
    #[default]
    System,
    Light,
    Dark,
}

/// The small illustration on the connection screen. `Auto` (the default) is
/// the one that goes with the theme: the cyber girl for the anime theme,
/// none for the others; the other values are the user's choice.
#[derive(Serialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum Mascot {
    #[default]
    Auto,
    None,
    Cyber,
    Chibi,
    Zebra,
    /// The user's own pictures, kept apart from the settings.
    Custom,
}

impl<'de> Deserialize<'de> for Mascot {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = serde_json::Value::deserialize(deserializer)?;
        Ok(match value.as_str() {
            Some("none") => Self::None,
            Some("cyber") => Self::Cyber,
            Some("chibi") => Self::Chibi,
            Some("zebra") => Self::Zebra,
            Some("custom") => Self::Custom,
            _ => Self::Auto,
        })
    }
}

/// An unknown value (a newer version's theme, a hand edit) falls back to the
/// default instead of making the whole state unreadable.
impl<'de> Deserialize<'de> for Theme {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = serde_json::Value::deserialize(deserializer)?;
        Ok(match value.as_str() {
            Some("gamer") => Self::Gamer,
            Some("anime") => Self::Anime,
            Some("zebra") => Self::Zebra,
            Some("custom") => Self::Custom,
            _ => Self::Classic,
        })
    }
}

impl<'de> Deserialize<'de> for ColorMode {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = serde_json::Value::deserialize(deserializer)?;
        Ok(match value.as_str() {
            Some("light") => Self::Light,
            Some("dark") => Self::Dark,
            _ => Self::System,
        })
    }
}

/// "Advanced node settings": the server each category of the routes goes
/// through when its action is `Proxy`; `None` is the main server.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct RouteTargets {
    pub local: Option<String>,
    pub ru: Option<String>,
    pub global: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum DelayTestMode {
    #[default]
    Http,
    Tcp,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum RuleKind {
    Domain,
    Ip,
    /// The app the traffic comes from (Xray's `process` matcher, desktop):
    /// a process name (`chrome`, `chrome.exe`), the full path of its
    /// executable, or a folder ending in a slash.
    Process,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum RuleAction {
    Proxy,
    Direct,
    Block,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Rule {
    pub id: String,
    pub kind: RuleKind,
    /// A domain (`example.com`, `full:`, `keyword:`, `regexp:`, `geosite:`),
    /// an IP/CIDR (`10.0.0.0/8`, `geoip:`) or an app (see [`RuleKind::Process`]).
    pub value: String,
    pub action: RuleAction,
    #[serde(default = "yes")]
    pub enabled: bool,
    /// "Advanced node settings": for a `Proxy` rule, the server the traffic
    /// goes through instead of the main one. A server that is gone or cannot
    /// be used falls back to the main one. Ignored while
    /// `Settings::advanced_nodes` is off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum PerAppMode {
    #[default]
    Off,
    /// Only the listed apps go through the VPN.
    Allow,
    /// Everything except the listed apps goes through the VPN.
    Disallow,
}

/// Android per-app proxy.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PerApp {
    #[serde(default)]
    pub mode: PerAppMode,
    #[serde(default)]
    pub packages: Vec<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
    pub mode: Mode,
    /// Keep macOS PF protection armed across TUN failures and reconnects.
    pub kill_switch: bool,
    /// With the Kill Switch on, keep the uplink's own subnet (router, printers,
    /// NAS, AirPlay) and link-local discovery reachable outside the tunnel.
    pub kill_switch_lan: bool,
    /// Port of the local SOCKS/HTTP inbound.
    pub mixed_port: u16,
    /// Listen on all interfaces instead of loopback.
    pub allow_lan: bool,
    /// Require a user name and password on the local SOCKS/HTTP proxy.
    pub proxy_auth: bool,
    pub proxy_user: String,
    pub proxy_password: String,
    pub routing_preset: RoutingPreset,
    /// The choices of the `Custom` profile (kept while a template is picked).
    pub custom_routes: Routes,
    /// "Advanced node settings", the one switch for proxy chains, per-rule and
    /// per-category target servers and node editing. Off: the servers' `detour`
    /// and the `target`s are ignored and the config is what it always was.
    pub advanced_nodes: bool,
    /// The servers the `Proxy` categories go through, see [`RouteTargets`].
    pub route_targets: RouteTargets,
    pub custom_rules: Vec<Rule>,
    /// Service id (`crate::services`) -> action: the ready services of the
    /// `Custom` profile (kept while a template is picked, which ignores them).
    /// A missing id means `ServiceAction::Default`.
    #[serde(deserialize_with = "lenient_services")]
    pub service_routes: BTreeMap<String, ServiceAction>,
    /// DNS server reached through the proxy.
    pub remote_dns: String,
    /// DNS server reached directly, out the physical interface. It resolves the
    /// proxy server's own address and the directly-routed domains. The default
    /// is encrypted (DoH) so that a resolver on the path - a mobile operator's,
    /// or RKN's DNS spoofing - cannot substitute a fake address for the server
    /// and break (or misdirect) the connection before the tunnel is even up.
    pub direct_dns: String,
    /// Use the current network's own DNS server (the provider's) as the
    /// direct DNS, found when connecting; `direct_dns` is kept for when there
    /// is none to be found.
    pub direct_dns_from_network: bool,
    pub ipv6: bool,
    /// Send `x-hwid` and device headers when fetching subscriptions.
    pub send_hwid: bool,
    /// Xray log level: `debug`, `info`, `warning`, `error`, `none`.
    pub log_level: String,
    /// Name of the TUN interface. On the desktop Xray creates the interface
    /// with this name, so a neutral name blends in among the system
    /// interfaces. On Android it is only the VPN session label (shown in
    /// system VPN settings) and a cosmetic config hint: the kernel names the
    /// actual interface `tunN` and apps cannot change that.
    pub interface_name: String,
    pub per_app: PerApp,
    /// Run the tunnel without a VpnService, as a privileged root process, so
    /// that on-device VPN scanners find no VpnService/`tun0`/`TRANSPORT_VPN`.
    /// Needs root (Magisk or a root-mode Shizuku); ignored, with a fall back to
    /// the VPN service, when the device has none. Android only.
    pub stealth: bool,
    /// In stealth, capture with a root-owned TUN interface instead of
    /// tproxy+iptables. The fallback for kernels/ROMs without TPROXY; the
    /// interface is then visible, under a neutral name.
    pub stealth_root_tun: bool,
    /// Keep the tunnel working with the screen off: the tunnel service holds
    /// a CPU wake lock (and a Wi-Fi lock) while connected, so the phone's
    /// sleep does not stall it and drop the connections. Costs battery, so
    /// off by default. Android only.
    pub keep_awake: bool,
    /// Block ads and trackers via geosite:category-ads-all routing rule to blackhole.
    #[serde(default)]
    pub block_ads: bool,
    /// How often to automatically update subscriptions in hours.
    /// `0` disables auto-update. Defaults to 12.
    #[serde(default = "default_auto_update_hours")]
    pub auto_update_hours: u32,
    pub selected_server: Option<String>,
    /// UI language, `None` follows the system.
    pub locale: Option<String>,
    /// The colour set of the UI.
    pub theme: Theme,
    /// What the `Custom` theme looks like (kept while another is picked).
    #[serde(deserialize_with = "lenient_style")]
    pub custom_style: CustomStyle,
    /// Day, night or the system's.
    pub color_mode: ColorMode,
    /// The illustration on the connection screen.
    pub mascot: Mascot,
    /// Server delay test method: `Http` (real HTTP 204 through proxy) or `Tcp` (TCP handshake RTT).
    #[serde(default)]
    pub delay_test_mode: DelayTestMode,
    /// Target URL for HTTP delay probe tests.
    #[serde(default = "default_probe_url")]
    pub probe_url: String,
    /// Fragment TLS ClientHello packets to bypass ISP / TSPU DPI blocking.
    #[serde(default)]
    pub tls_fragment: bool,
    /// Fragment byte length range, e.g. "100-200".
    #[serde(default = "default_tls_fragment_length")]
    pub tls_fragment_length: String,
    /// Interval in milliseconds between fragments, e.g. "10-20".
    #[serde(default = "default_tls_fragment_interval")]
    pub tls_fragment_interval: String,
    /// Packets to fragment: "tlshello", "1-3", etc.
    #[serde(default = "default_tls_fragment_packets")]
    pub tls_fragment_packets: String,
    /// uTLS fingerprint for TLS/Reality handshakes: "auto", "chrome", "firefox", "safari", "ios", "edge", "random", "randomized".
    #[serde(default = "default_tls_fingerprint")]
    pub tls_fingerprint: String,
    /// User-Agent header for subscription requests (empty = default).
    #[serde(default)]
    pub user_agent: String,
    /// Enable TCP Fast Open on TCP outbounds.
    #[serde(default)]
    pub tcp_fast_open: bool,
    /// Allow insecure TLS certificates.
    #[serde(default)]
    pub allow_insecure: bool,
    /// WireGuard tunnel MTU (defaults to 1280 to prevent packet fragmentation on mobile).
    #[serde(default = "default_wg_mtu")]
    pub wg_mtu: u16,
    /// Automatically connect to the selected server on app start.
    #[serde(default)]
    pub auto_connect: bool,
    /// Auto-failover to next fastest server when tunnel stalls or disconnects.
    #[serde(default)]
    pub auto_failover: bool,
    /// Auto-recover connection when stalled or dropped in background.
    #[serde(default)]
    pub auto_recover: bool,
    /// Look for a new version in the GitHub releases (not in the Play edition).
    pub check_updates: bool,
    /// Serve MCP for AI agents on 127.0.0.1 (desktop): the corporate
    /// networks' state and switches. See the app's mcp module.
    pub mcp_enabled: bool,
    pub mcp_port: u16,
    /// What an agent sends as its bearer token; made when MCP is turned on.
    pub mcp_token: String,
}

fn default_auto_update_hours() -> u32 {
    12
}

fn default_probe_url() -> String {
    "http://cp.cloudflare.com/generate_204".into()
}

fn default_tls_fragment_length() -> String {
    "100-200".into()
}

fn default_tls_fragment_interval() -> String {
    "10-20".into()
}

fn default_tls_fragment_packets() -> String {
    "tlshello".into()
}

fn default_tls_fingerprint() -> String {
    "auto".into()
}

fn default_wg_mtu() -> u16 {
    1280
}

impl Settings {
    /// The Kill Switch works only on top of the TUN interface, and only where
    /// the platform has it (`supported`: macOS and Windows). The UI keeps the
    /// two apart, but an old state.json or a hand edit can hold proxy mode
    /// with the switch on. The protection is what the user asked for, so the
    /// mode gives way: returns whether it was changed.
    pub fn enforce_kill_switch_mode(&mut self, supported: bool) -> bool {
        if supported && self.kill_switch && self.mode != Mode::Tun {
            self.mode = Mode::Tun;
            return true;
        }
        false
    }

    /// What the routing does now: the template's choices, or the custom ones.
    pub fn routes(&self) -> Routes {
        self.routing_preset.routes().unwrap_or(self.custom_routes)
    }

    /// The services that get a rule of their own, in the order the rules go:
    /// none while a template is picked.
    pub fn services(&self) -> impl Iterator<Item = (&'static crate::services::Service, ServiceAction)> + '_ {
        let custom = self.routing_preset == RoutingPreset::Custom;
        crate::services::chosen(&self.service_routes).filter(move |_| custom)
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            mode: Mode::Proxy,
            mixed_port: 10808,
            allow_lan: false,
            proxy_auth: false,
            proxy_user: "uniray".into(),
            // Random per install; only used once the user turns auth on.
            proxy_password: new_id().replace('-', "")[..16].to_owned(),
            routing_preset: RoutingPreset::default(),
            custom_routes: Routes::default(),
            advanced_nodes: false,
            route_targets: RouteTargets::default(),
            custom_rules: Vec::new(),
            service_routes: BTreeMap::new(),
            remote_dns: "https://1.1.1.1/dns-query".into(),
            // A different host than remote_dns, so one routing rule can send
            // this resolver's queries out directly while remote_dns's go
            // through the proxy (both are the 53-less DoH port 443).
            direct_dns: "https://8.8.8.8/dns-query".into(),
            direct_dns_from_network: false,
            ipv6: false,
            send_hwid: true,
            log_level: "warning".into(),
            kill_switch: false,
            kill_switch_lan: true,
            interface_name: crate::config::DEFAULT_INTERFACE_NAME.into(),
            per_app: PerApp::default(),
            stealth: false,
            stealth_root_tun: false,
            keep_awake: false,
            block_ads: false,
            auto_update_hours: 12,
            selected_server: None,
            locale: None,
            theme: Theme::default(),
            custom_style: CustomStyle::default(),
            color_mode: ColorMode::default(),
            mascot: Mascot::default(),
            delay_test_mode: DelayTestMode::Http,
            probe_url: default_probe_url(),
            tls_fragment: false,
            tls_fragment_length: default_tls_fragment_length(),
            tls_fragment_interval: default_tls_fragment_interval(),
            tls_fragment_packets: default_tls_fragment_packets(),
            tls_fingerprint: default_tls_fingerprint(),
            user_agent: String::new(),
            tcp_fast_open: false,
            allow_insecure: false,
            wg_mtu: default_wg_mtu(),
            auto_connect: false,
            auto_failover: false,
            auto_recover: false,
            check_updates: true,
            mcp_enabled: false,
            mcp_port: 10819,
            mcp_token: String::new(),
        }
    }
}

fn yes() -> bool {
    true
}

pub fn new_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

#[cfg(test)]
mod theme_tests {
    use super::*;

    #[test]
    fn old_state_without_a_theme_gets_the_defaults() {
        let settings: Settings = serde_json::from_str("{}").unwrap();
        assert_eq!(settings.theme, Theme::Classic);
        assert_eq!(settings.color_mode, ColorMode::System);
        assert_eq!(settings.mascot, Mascot::Auto);
    }

    #[test]
    fn unknown_theme_values_fall_back() {
        let settings: Settings = serde_json::from_str(r#"{"theme":"retro","colorMode":7,"mascot":"dragon"}"#).unwrap();
        assert_eq!(settings.mascot, Mascot::Auto);
        assert_eq!(settings.theme, Theme::Classic);
        assert_eq!(settings.color_mode, ColorMode::System);
    }

    #[test]
    fn custom_style_round_trips_and_a_broken_one_is_dropped() {
        let style = CustomStyle { accent: "#1f6feb".into(), tint: "soft".into(), shape: "round".into() };
        let settings = Settings { theme: Theme::Custom, mascot: Mascot::Custom, custom_style: style, ..Settings::default() };
        let back: Settings = serde_json::from_value(serde_json::to_value(&settings).unwrap()).unwrap();
        assert_eq!((back.theme, back.mascot, back.custom_style), (Theme::Custom, Mascot::Custom, settings.custom_style));
        let broken: Settings = serde_json::from_str(r#"{"theme":"custom","customStyle":{"accent":7}}"#).unwrap();
        assert_eq!((broken.theme, broken.custom_style), (Theme::Custom, CustomStyle::default()));
    }

    #[test]
    fn theme_and_mode_round_trip() {
        let settings = Settings { theme: Theme::Anime, color_mode: ColorMode::Dark, mascot: Mascot::Chibi, ..Settings::default() };
        let json = serde_json::to_value(&settings).unwrap();
        assert_eq!(json["mascot"], "chibi");
        assert_eq!(json["theme"], "anime");
        assert_eq!(json["colorMode"], "dark");
        let back: Settings = serde_json::from_value(json).unwrap();
        assert_eq!((back.theme, back.color_mode), (Theme::Anime, ColorMode::Dark));
    }
}

#[cfg(test)]
mod kill_switch_mode_tests {
    use super::*;

    #[test]
    fn proxy_mode_with_the_kill_switch_becomes_tun() {
        let mut settings = Settings { mode: Mode::Proxy, kill_switch: true, ..Settings::default() };
        assert!(settings.enforce_kill_switch_mode(true));
        assert_eq!(settings.mode, Mode::Tun);
        assert!(settings.kill_switch, "the protection is kept");
        assert!(!settings.enforce_kill_switch_mode(true), "second pass changes nothing");
    }

    #[test]
    fn other_combinations_are_left_alone() {
        let mut off = Settings { mode: Mode::Proxy, kill_switch: false, ..Settings::default() };
        assert!(!off.enforce_kill_switch_mode(true));
        assert_eq!(off.mode, Mode::Proxy);
        let mut tun = Settings { mode: Mode::Tun, kill_switch: true, ..Settings::default() };
        assert!(!tun.enforce_kill_switch_mode(true));
        let mut linux = Settings { mode: Mode::Proxy, kill_switch: true, ..Settings::default() };
        assert!(!linux.enforce_kill_switch_mode(false), "no Kill Switch on this platform");
        assert_eq!(linux.mode, Mode::Proxy);
    }

    #[test]
    fn an_old_state_file_is_normalized() {
        let mut settings: Settings = serde_json::from_str(r#"{"mode":"proxy","killSwitch":true}"#).unwrap();
        assert!(settings.enforce_kill_switch_mode(true));
        assert_eq!(settings.mode, Mode::Tun);
    }
}
