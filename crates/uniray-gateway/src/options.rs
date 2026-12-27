//! Settings from the environment, in the style of the MikroTik container
//! images: `/container envs add list=UNIRAY key=SUB value="https://..."`.

use std::env;
use std::path::PathBuf;

pub struct Options {
    /// Subscription URLs: `SUB`, `SUB1`, `SUB_WORK`, ... (each may hold several,
    /// separated by spaces or commas).
    pub subscriptions: Vec<String>,
    /// Share links: `SRV`, `SRV1`, `SRV_TEST`, ...
    pub links: Vec<String>,
    pub web_listen: String,
    /// Protects the web UI with HTTP basic auth (any user name).
    pub web_password: Option<String>,
    /// SOCKS/HTTP proxy port for clients that are pointed at the container.
    pub mixed_port: u16,
    /// Capture forwarded LAN traffic with a TUN interface.
    pub tun: bool,
    pub tun_name: String,
    /// `TUN_CLIENTS`: only these LAN devices (addresses or IPv4 prefixes,
    /// separated by spaces or commas) go through the TUN, by policy routing;
    /// the router and every other device keep the normal routes. Empty: the
    /// whole LAN, as before.
    pub tun_clients: Vec<String>,
    pub send_hwid: bool,
    pub hwid: Option<String>,
    pub device_model: String,
    /// Overrides the subscription's own update interval.
    pub update_hours: Option<u32>,
    pub log_level: String,
    /// Server to pick on first start: a part of its name.
    pub preferred_server: Option<String>,
    /// Optional mount that keeps the selection and the last subscription
    /// across restarts.
    pub data_dir: PathBuf,
    pub xray: PathBuf,
    /// `uniray-engine`, for WireGuard, AmneziaWG and Naive servers; such
    /// servers are left out when it is missing.
    pub engine: PathBuf,
    /// NaiveProxy's `naive`, which the engine runs for a Naive server.
    pub naive: PathBuf,
    pub remote_dns: String,
    pub direct_dns: String,
    /// Keep Xray's access log for the Connections page. It stays in memory
    /// (never written to flash); `false` also tells Xray not to produce it.
    pub access_log: bool,
    /// How many access lines are kept; the oldest fall off.
    pub access_lines: usize,
    /// Where Xray finds `geosite.dat` and `geoip.dat` (`XRAY_LOCATION_ASSET`);
    /// next to the binary if not set.
    pub asset_dir: Option<PathBuf>,
    /// Apply changes of the rules through Xray's routing API, without
    /// restarting it (`HOT_RULES`); a change it cannot make that way still
    /// restarts. Off: every change restarts, and needs no spare memory for
    /// the helper process that talks to the API.
    pub hot_rules: bool,
    /// `RU_DIRECT`: the initial state of the "local and RU directly" switch
    /// (the page's choice, once made, is kept in `DATA_DIR` and wins).
    pub ru_direct: bool,
    /// `AUTO_SWITCH`: move to a working server when the connection stops
    /// answering. Off by default, so that an update changes nothing by itself.
    /// The page's choice, once made, wins, as for `ru_direct`.
    pub auto_switch: bool,
    /// `AUTO_RECOVER`: after an automatic switch, go back to the chosen server
    /// once it works again.
    pub auto_recover: bool,
}

impl Options {
    pub fn from_env() -> Self {
        let mut subscriptions = Vec::new();
        let mut links = Vec::new();
        let mut vars: Vec<(String, String)> = env::vars().collect();
        // SUB, SUB1, SUB2 ... in a predictable order.
        vars.sort();
        for (key, value) in vars {
            let list = if key == "SUB" || key.starts_with("SUB_") || key.strip_prefix("SUB").is_some_and(starts_with_digit) {
                &mut subscriptions
            } else if key == "SRV" || key.starts_with("SRV_") || key.strip_prefix("SRV").is_some_and(starts_with_digit) {
                &mut links
            } else {
                continue;
            };
            list.extend(
                value
                    .split(|c: char| c.is_whitespace() || c == ',')
                    .filter(|item| !item.is_empty())
                    .map(str::to_owned),
            );
        }

        Self {
            subscriptions,
            links,
            web_listen: format!("0.0.0.0:{}", var("WEB_PORT").unwrap_or_else(|| "9090".into())),
            web_password: var("WEB_PASSWORD"),
            mixed_port: var("MIXED_PORT").and_then(|port| port.parse().ok()).unwrap_or(1080),
            tun: flag("TUN", true),
            tun_name: var("TUN_NAME").unwrap_or_else(|| "uniray0".into()),
            tun_clients: var("TUN_CLIENTS")
                .map(|value| value.split([' ', ',']).filter(|item| !item.is_empty()).map(str::to_owned).collect())
                .unwrap_or_default(),
            send_hwid: flag("SEND_HWID", true),
            hwid: var("HWID"),
            device_model: var("DEVICE_MODEL").unwrap_or_else(|| "MikroTik".into()),
            update_hours: var("UPDATE_INTERVAL").and_then(|hours| hours.parse().ok()).filter(|hours| *hours > 0),
            log_level: var("LOG_LEVEL").unwrap_or_else(|| "warning".into()),
            preferred_server: var("SERVER"),
            data_dir: PathBuf::from(var("DATA_DIR").unwrap_or_else(|| "/data".into())),
            xray: PathBuf::from(var("XRAY_BIN").unwrap_or_else(|| "/usr/bin/xray".into())),
            engine: PathBuf::from(var("ENGINE_BIN").unwrap_or_else(|| "/usr/bin/uniray-engine".into())),
            naive: PathBuf::from(var("NAIVE_BIN").unwrap_or_else(|| "/usr/bin/naive".into())),
            remote_dns: var("REMOTE_DNS").unwrap_or_else(|| "https://1.1.1.1/dns-query".into()),
            // The container's own resolvers (`dns=` of the RouterOS container):
            // on a mobile uplink those are the operator's, the only ones that
            // may answer. They are kept out of the tunnel (see net.rs).
            access_log: flag("ACCESS_LOG", true),
            access_lines: var("ACCESS_LINES").and_then(|n| n.parse().ok()).map_or(1000, |n: usize| n.clamp(50, 10_000)),
            asset_dir: var("XRAY_LOCATION_ASSET").map(PathBuf::from),
            hot_rules: flag("HOT_RULES", true),
            ru_direct: flag("RU_DIRECT", false),
            auto_switch: flag("AUTO_SWITCH", false),
            auto_recover: flag("AUTO_RECOVER", true),
            direct_dns: var("DIRECT_DNS").unwrap_or_else(|| "localhost".into()),
        }
    }
}

fn starts_with_digit(rest: &str) -> bool {
    rest.starts_with(|c: char| c.is_ascii_digit())
}

fn var(key: &str) -> Option<String> {
    env::var(key).ok().map(|value| value.trim().to_owned()).filter(|value| !value.is_empty())
}

fn flag(key: &str, default: bool) -> bool {
    match var(key).as_deref().map(str::to_ascii_lowercase).as_deref() {
        Some("1" | "true" | "yes" | "on") => true,
        Some("0" | "false" | "no" | "off") => false,
        _ => default,
    }
}
