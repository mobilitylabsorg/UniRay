//! System proxy settings (desktop).
//!
//! Turning the proxy mode on takes a snapshot of what the user had (their
//! proxy, mode and bypass list), keeps it on disk so a killed run can still
//! put it back, and turning it off restores that snapshot instead of blanking
//! the settings. While on, the bypass list is ours plus the user's own.
//!
//! * macOS: `networksetup` on the primary network service only (what the
//!   `sysproxy` crate also did): web, secure web and SOCKS proxies, bypass.
//! * Linux: GNOME `gsettings` (GTK apps and Chromium follow it). Desktops
//!   without it are not an error: the local proxy still works for anything
//!   pointed at it, and TUN mode needs no proxy settings at all.
//! * Windows: the WinINet values of `HKCU\...\Internet Settings`.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

const BYPASS: &[&str] = &["localhost", "127.0.0.0/8", "::1", "10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16"];
const HOST: &str = "127.0.0.1";
const BACKUP_NAME: &str = "sysproxy-backup.json";

static BACKUP_DIR: OnceLock<PathBuf> = OnceLock::new();
/// Used only when the data directory was not given (or cannot be written).
static BACKUP_MEMORY: Mutex<Option<Snapshot>> = Mutex::new(None);

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
struct Proxy {
    /// `http`, `https`, `socks` (macOS, Linux) or `server` (Windows).
    kind: String,
    enable: bool,
    /// On Windows the raw `ProxyServer` value (`host:port` or `http=..;https=..`).
    host: String,
    port: u16,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
struct Snapshot {
    /// macOS network service the settings belong to.
    #[serde(default)]
    service: Option<String>,
    #[serde(default)]
    proxies: Vec<Proxy>,
    #[serde(default)]
    bypass: Vec<String>,
    /// Linux: the raw gsettings `mode` (`'none'`, `'manual'`, `'auto'`).
    #[serde(default)]
    mode: Option<String>,
}

/// Where the snapshot of the user's settings is kept across restarts.
pub fn init(dir: &Path) {
    let _ = BACKUP_DIR.set(dir.to_path_buf());
}

pub async fn set(port: u16) -> Result<(), String> {
    blocking(move || {
        let current = plat::read()?;
        let stored = load_backup();
        let (backup, save) = plan(&current, stored, port);
        if save {
            if let Some(snapshot) = &backup {
                save_backup(snapshot);
            }
        }
        let user_bypass = backup.as_ref().map(|b| b.bypass.clone()).unwrap_or_default();
        let ours: Vec<String> = BYPASS.iter().map(|s| s.to_string()).collect();
        plat::write(&Snapshot {
            service: current.service.clone(),
            proxies: plat::ours_proxies(port),
            bypass: merge_bypass(&ours, &user_bypass),
            mode: Some("'manual'".into()),
        })
    })
    .await
}

pub async fn reset() -> Result<(), String> {
    blocking(|| {
        let current = plat::read()?;
        match load_backup() {
            Some(snapshot) => {
                // The interface may have changed since (macOS): follow the
                // service the settings were taken from, not the current one.
                plat::write(&snapshot)?;
                drop_backup();
                Ok(())
            }
            // No snapshot (set earlier by a version without one): switch the
            // proxy off and take our own bypass entries out, keep the rest.
            None => plat::write(&disabled(&current)),
        }
    })
    .await
}

/// Clears a system proxy left behind by a run that was killed before it could
/// clean up: it points at our local port, where nothing listens any more.
pub async fn reset_if_stale(port: u16) {
    let current = blocking(plat::read).await;
    if let Ok(current) = current {
        if is_ours(&current, port) {
            let _ = reset().await;
        } else {
            // Somebody already changed the settings: the snapshot is outdated.
            drop_backup();
        }
    }
}

// --- pure logic ---------------------------------------------------------

/// Do these settings point at our local proxy?
fn is_ours(snapshot: &Snapshot, port: u16) -> bool {
    let server = format!("{HOST}:{port}");
    snapshot
        .proxies
        .iter()
        .any(|p| p.enable && ((p.host == HOST && p.port == port) || p.host == server))
}

/// Which snapshot to restore later, and whether it is fresh (to be saved).
/// Settings that are already ours are a leftover of a killed run: the user's
/// are then whatever was saved back then, never what we find now.
fn plan(current: &Snapshot, stored: Option<Snapshot>, port: u16) -> (Option<Snapshot>, bool) {
    if is_ours(current, port) {
        (stored, false)
    } else {
        (Some(current.clone()), true)
    }
}

/// Our entries first, then the user's that are not already there.
fn merge_bypass(ours: &[String], user: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for entry in ours.iter().chain(user) {
        let entry = entry.trim();
        if !entry.is_empty() && !out.iter().any(|e| e.eq_ignore_ascii_case(entry)) {
            out.push(entry.to_string());
        }
    }
    out
}

/// The same settings with the proxies off and our bypass entries removed.
fn disabled(current: &Snapshot) -> Snapshot {
    let mut snapshot = current.clone();
    for proxy in &mut snapshot.proxies {
        proxy.enable = false;
    }
    snapshot.bypass.retain(|e| !BYPASS.iter().any(|o| o.eq_ignore_ascii_case(e)));
    snapshot.mode = Some("'none'".into());
    snapshot
}

fn backup_path() -> Option<PathBuf> {
    BACKUP_DIR.get().map(|dir| dir.join(BACKUP_NAME))
}

fn load_backup() -> Option<Snapshot> {
    if let Some(snapshot) = backup_path()
        .and_then(|path| std::fs::read(path).ok())
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
    {
        return Some(snapshot);
    }
    BACKUP_MEMORY.lock().ok().and_then(|m| m.clone())
}

fn save_backup(snapshot: &Snapshot) {
    if let Some(path) = backup_path() {
        if let Ok(bytes) = serde_json::to_vec_pretty(snapshot) {
            if std::fs::write(path, bytes).is_ok() {
                return;
            }
        }
    }
    if let Ok(mut memory) = BACKUP_MEMORY.lock() {
        *memory = Some(snapshot.clone());
    }
}

fn drop_backup() {
    if let Some(path) = backup_path() {
        let _ = std::fs::remove_file(path);
    }
    if let Ok(mut memory) = BACKUP_MEMORY.lock() {
        *memory = None;
    }
}

async fn blocking<T: Send + 'static>(
    call: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    tauri::async_runtime::spawn_blocking(call)
        .await
        .map_err(|err| err.to_string())?
}

fn run(program: &str, args: &[&str]) -> Result<String, String> {
    let out = std::process::Command::new(program)
        .args(args)
        .output()
        .map_err(|err| format!("{program}: {err}"))?;
    if !out.status.success() {
        return Err(format!("{program} {}: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim()));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn parse_networksetup_proxy(text: &str, kind: &str) -> Proxy {
    let mut proxy = Proxy { kind: kind.into(), ..Proxy::default() };
    for line in text.lines() {
        if let Some(v) = line.strip_prefix("Enabled:") {
            proxy.enable = v.trim() == "Yes";
        } else if let Some(v) = line.strip_prefix("Server:") {
            proxy.host = v.trim().into();
        } else if let Some(v) = line.strip_prefix("Port:") {
            proxy.port = v.trim().parse().unwrap_or(0);
        }
    }
    proxy
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn parse_networksetup_bypass(text: &str) -> Vec<String> {
    if text.trim_start().starts_with("There aren't any") {
        return Vec::new();
    }
    text.lines().map(str::trim).filter(|l| !l.is_empty()).map(String::from).collect()
}

/// `['a', 'b']` / `@as []` as printed by `gsettings get`.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn parse_gvariant_strings(text: &str) -> Vec<String> {
    let text = text.trim().trim_start_matches("@as").trim();
    let inner = text.strip_prefix('[').unwrap_or(text);
    let inner = inner.strip_suffix(']').unwrap_or(inner);
    inner
        .split(',')
        .map(|s| s.trim().trim_matches(|c| c == '\'' || c == '"'))
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect()
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn gvariant_string(value: &str) -> String {
    format!("'{}'", value.replace('\\', "\\\\").replace('\'', "\\'"))
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn gvariant_strings(values: &[String]) -> String {
    if values.is_empty() {
        return "[]".into();
    }
    format!("[{}]", values.iter().map(|v| gvariant_string(v)).collect::<Vec<_>>().join(", "))
}

/// One value out of `reg query ... /v Name`: `    Name    REG_SZ    data`.
#[cfg_attr(not(windows), allow(dead_code))]
fn parse_reg_value(text: &str, name: &str) -> Option<String> {
    for line in text.lines() {
        let mut parts = line.trim().splitn(3, char::is_whitespace);
        if parts.next() != Some(name) {
            continue;
        }
        let rest = line.trim()[name.len()..].trim_start();
        let (_kind, data) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
        return Some(data.trim().to_string());
    }
    None
}

// --- macOS --------------------------------------------------------------

#[cfg(target_os = "macos")]
mod plat {
    use super::*;

    const KINDS: [(&str, &str); 3] = [("http", "webproxy"), ("https", "securewebproxy"), ("socks", "socksfirewallproxy")];

    pub fn ours_proxies(port: u16) -> Vec<Proxy> {
        KINDS.iter().map(|(k, _)| Proxy { kind: (*k).into(), enable: true, host: HOST.into(), port }).collect()
    }

    fn service() -> Result<String, String> {
        // The device behind the default route, mapped to its service name.
        let device = run("route", &["-n", "get", "default"]).ok().and_then(|out| {
            out.lines()
                .find_map(|l| l.trim().strip_prefix("interface:").map(|v| v.trim().to_string()))
        });
        if let Some(device) = device {
            let ports = run("networksetup", &["-listallhardwareports"])?;
            let mut name = None;
            for line in ports.lines() {
                if let Some(v) = line.strip_prefix("Hardware Port:") {
                    name = Some(v.trim().to_string());
                } else if let Some(v) = line.strip_prefix("Device:") {
                    if v.trim() == device {
                        if let Some(name) = name.take() {
                            return Ok(name);
                        }
                    }
                }
            }
        }
        let all = run("networksetup", &["-listallnetworkservices"])?;
        all.lines()
            .skip(1)
            .find(|l| !l.is_empty() && !l.starts_with('*'))
            .map(String::from)
            .ok_or_else(|| "no network service".to_string())
    }

    pub fn read() -> Result<Snapshot, String> {
        let service = service()?;
        let mut proxies = Vec::new();
        for (kind, target) in KINDS {
            let text = run("networksetup", &[&format!("-get{target}"), &service])?;
            proxies.push(parse_networksetup_proxy(&text, kind));
        }
        let bypass = parse_networksetup_bypass(&run("networksetup", &["-getproxybypassdomains", &service])?);
        Ok(Snapshot { service: Some(service), proxies, bypass, mode: None })
    }

    pub fn write(snapshot: &Snapshot) -> Result<(), String> {
        let service = snapshot.service.clone().map_or_else(service, Ok)?;
        for proxy in &snapshot.proxies {
            let Some((_, target)) = KINDS.iter().find(|(k, _)| *k == proxy.kind) else { continue };
            if !proxy.host.is_empty() {
                run("networksetup", &[&format!("-set{target}"), &service, &proxy.host, &proxy.port.to_string()])?;
            }
            let state = if proxy.enable { "on" } else { "off" };
            run("networksetup", &[&format!("-set{target}state"), &service, state])?;
        }
        let mut args = vec!["-setproxybypassdomains", service.as_str()];
        if snapshot.bypass.is_empty() {
            args.push("Empty");
        } else {
            args.extend(snapshot.bypass.iter().map(String::as_str));
        }
        run("networksetup", &args)?;
        Ok(())
    }
}

// --- Linux --------------------------------------------------------------

#[cfg(target_os = "linux")]
mod plat {
    use super::*;

    const SCHEMA: &str = "org.gnome.system.proxy";
    const KINDS: [&str; 3] = ["http", "https", "socks"];

    pub fn ours_proxies(port: u16) -> Vec<Proxy> {
        KINDS.iter().map(|k| Proxy { kind: (*k).into(), enable: true, host: HOST.into(), port }).collect()
    }

    fn get(schema: &str, key: &str) -> Result<String, String> {
        Ok(run("gsettings", &["get", schema, key])?.trim().to_string())
    }

    pub fn read() -> Result<Snapshot, String> {
        let mode = get(SCHEMA, "mode")?;
        let manual = mode == "'manual'";
        let mut proxies = Vec::new();
        for kind in KINDS {
            let schema = format!("{SCHEMA}.{kind}");
            let host = get(&schema, "host")?.trim_matches('\'').replace("\\'", "'").replace("\\\\", "\\");
            let port = get(&schema, "port")?.split_whitespace().last().and_then(|p| p.parse().ok()).unwrap_or(0);
            proxies.push(Proxy { kind: kind.into(), enable: manual, host, port });
        }
        let bypass = parse_gvariant_strings(&get(SCHEMA, "ignore-hosts")?);
        Ok(Snapshot { service: None, proxies, bypass, mode: Some(mode) })
    }

    pub fn write(snapshot: &Snapshot) -> Result<(), String> {
        for proxy in &snapshot.proxies {
            let schema = format!("{SCHEMA}.{}", proxy.kind);
            run("gsettings", &["set", &schema, "host", &gvariant_string(&proxy.host)])?;
            run("gsettings", &["set", &schema, "port", &proxy.port.to_string()])?;
        }
        run("gsettings", &["set", SCHEMA, "ignore-hosts", &gvariant_strings(&snapshot.bypass)])?;
        if let Some(mode) = &snapshot.mode {
            run("gsettings", &["set", SCHEMA, "mode", mode])?;
        }
        Ok(())
    }
}

// --- Windows ------------------------------------------------------------

#[cfg(windows)]
mod plat {
    use super::*;

    const KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Internet Settings";

    pub fn ours_proxies(port: u16) -> Vec<Proxy> {
        vec![Proxy { kind: "server".into(), enable: true, host: format!("{HOST}:{port}"), port: 0 }]
    }

    fn query(name: &str) -> Option<String> {
        let out = std::process::Command::new("reg").args(["query", KEY, "/v", name]).output().ok()?;
        if !out.status.success() {
            return None;
        }
        parse_reg_value(&String::from_utf8_lossy(&out.stdout), name)
    }

    pub fn read() -> Result<Snapshot, String> {
        let enable = query("ProxyEnable").map(|v| v == "0x1").unwrap_or(false);
        let host = query("ProxyServer").unwrap_or_default();
        let bypass = query("ProxyOverride")
            .map(|v| v.split(';').map(str::trim).filter(|s| !s.is_empty()).map(String::from).collect())
            .unwrap_or_default();
        Ok(Snapshot {
            service: None,
            proxies: vec![Proxy { kind: "server".into(), enable, host, port: 0 }],
            bypass,
            mode: None,
        })
    }

    fn put(name: &str, kind: &str, data: &str) -> Result<(), String> {
        run("reg", &["add", KEY, "/v", name, "/t", kind, "/d", data, "/f"]).map(|_| ())
    }

    pub fn write(snapshot: &Snapshot) -> Result<(), String> {
        let proxy = snapshot.proxies.first().cloned().unwrap_or_default();
        put("ProxyEnable", "REG_DWORD", if proxy.enable { "1" } else { "0" })?;
        if proxy.host.is_empty() {
            let _ = run("reg", &["delete", KEY, "/v", "ProxyServer", "/f"]);
        } else {
            put("ProxyServer", "REG_SZ", &proxy.host)?;
        }
        if snapshot.bypass.is_empty() {
            let _ = run("reg", &["delete", KEY, "/v", "ProxyOverride", "/f"]);
        } else {
            put("ProxyOverride", "REG_SZ", &snapshot.bypass.join(";"))?;
        }
        // Tell running apps: writing the same values through the crate also
        // sends the WinINet change notifications (it can only read a plain
        // `host:port` server, which is all we need to flush for ours).
        if let Ok(current) = sysproxy::Sysproxy::get_system_proxy() {
            let _ = current.set_system_proxy();
        }
        Ok(())
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
mod plat {
    use super::*;

    pub fn ours_proxies(_port: u16) -> Vec<Proxy> {
        Vec::new()
    }
    pub fn read() -> Result<Snapshot, String> {
        Ok(Snapshot::default())
    }
    pub fn write(_snapshot: &Snapshot) -> Result<(), String> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(items: &[&str]) -> Vec<String> {
        items.iter().map(|i| i.to_string()).collect()
    }

    fn proxy(kind: &str, enable: bool, host: &str, port: u16) -> Proxy {
        Proxy { kind: kind.into(), enable, host: host.into(), port }
    }

    fn snap(proxies: Vec<Proxy>, bypass: &[&str]) -> Snapshot {
        Snapshot { service: Some("Wi-Fi".into()), proxies, bypass: s(bypass), mode: None }
    }

    #[test]
    fn merge_puts_ours_first_and_dedups_case_insensitively() {
        let merged = merge_bypass(&s(&["localhost", "10.0.0.0/8"]), &s(&["*.local", "LocalHost", "169.254/16", " ", "10.0.0.0/8"]));
        assert_eq!(merged, s(&["localhost", "10.0.0.0/8", "*.local", "169.254/16"]));
    }

    #[test]
    fn merge_with_no_user_entries_is_ours() {
        assert_eq!(merge_bypass(&s(&["a"]), &[]), s(&["a"]));
    }

    #[test]
    fn foreign_settings_are_snapshotted() {
        let current = snap(vec![proxy("http", true, "proxy.corp", 3128)], &["*.local", "169.254/16"]);
        let (backup, save) = plan(&current, None, 7890);
        assert!(save);
        assert_eq!(backup, Some(current));
    }

    #[test]
    fn our_own_leftover_is_not_taken_for_the_users() {
        let ours = snap(vec![proxy("http", true, HOST, 7890), proxy("socks", true, HOST, 7890)], &["localhost"]);
        let saved = snap(vec![proxy("http", true, "proxy.corp", 3128)], &["*.local"]);
        assert_eq!(plan(&ours, Some(saved.clone()), 7890), (Some(saved), false));
        assert_eq!(plan(&ours, None, 7890), (None, false));
    }

    #[test]
    fn same_host_on_another_port_is_the_users() {
        let current = snap(vec![proxy("http", true, HOST, 8080)], &[]);
        assert!(!is_ours(&current, 7890));
        assert!(!is_ours(&snap(vec![proxy("http", false, HOST, 7890)], &[]), 7890));
        // Windows keeps the raw server string.
        assert!(is_ours(&snap(vec![proxy("server", true, "127.0.0.1:7890", 0)], &[]), 7890));
    }

    #[test]
    fn disabled_keeps_user_bypass_and_proxy_but_drops_ours() {
        let mut ours: Vec<String> = BYPASS.iter().map(|s| s.to_string()).collect();
        ours.push("*.local".into());
        let current = Snapshot { bypass: ours, ..snap(vec![proxy("http", true, HOST, 7890)], &[]) };
        let off = disabled(&current);
        assert_eq!(off.bypass, s(&["*.local"]));
        assert!(!off.proxies[0].enable);
        assert_eq!(off.proxies[0].port, 7890);
    }

    #[test]
    fn snapshot_survives_json() {
        let original = Snapshot {
            mode: Some("'auto'".into()),
            ..snap(vec![proxy("https", true, "p", 1)], &["*.local", "169.254/16"])
        };
        let back: Snapshot = serde_json::from_slice(&serde_json::to_vec(&original).unwrap()).unwrap();
        assert_eq!(back, original);
    }

    #[test]
    fn parses_networksetup_output() {
        let p = parse_networksetup_proxy("Enabled: Yes\nServer: proxy.corp\nPort: 3128\nAuthenticated Proxy Enabled: 0\n", "http");
        assert_eq!(p, proxy("http", true, "proxy.corp", 3128));
        let off = parse_networksetup_proxy("Enabled: No\nServer: \nPort: 0\n", "socks");
        assert_eq!(off, proxy("socks", false, "", 0));
        assert_eq!(parse_networksetup_bypass("*.local\n169.254/16\n"), s(&["*.local", "169.254/16"]));
        assert!(parse_networksetup_bypass("There aren't any bypass domains set on Wi-Fi.\n").is_empty());
    }

    #[test]
    fn parses_and_builds_gvariants() {
        assert_eq!(parse_gvariant_strings("['localhost', '::1', '*.local']"), s(&["localhost", "::1", "*.local"]));
        assert!(parse_gvariant_strings("@as []").is_empty());
        assert_eq!(gvariant_strings(&s(&["a", "it's"])), "['a', 'it\\'s']");
        assert_eq!(gvariant_strings(&[]), "[]");
    }

    #[test]
    fn parses_reg_query_output() {
        let out = "\r\nHKEY_CURRENT_USER\\Software\\X\r\n    ProxyOverride    REG_SZ    <local>;*.corp.example\r\n\r\n";
        assert_eq!(parse_reg_value(out, "ProxyOverride").as_deref(), Some("<local>;*.corp.example"));
        assert_eq!(parse_reg_value("    ProxyEnable    REG_DWORD    0x1\n", "ProxyEnable").as_deref(), Some("0x1"));
        assert_eq!(parse_reg_value(out, "ProxyServer"), None);
    }
}
