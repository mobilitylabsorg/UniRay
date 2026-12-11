//! Windows Kill Switch: Windows Firewall's default outbound action becomes
//! Block, and the tunnel adapter, the VPN endpoints, DHCP and loopback stay
//! allowed. The rules sit in a named group, so the release action removes
//! exactly ours, and the profile actions changed by the first arm are saved
//! next to the state file and restored on release.
//!
//! The default action alone is not enough: it applies only to traffic no
//! allow rule matches, and Windows ships dozens of enabled outbound allow
//! rules (DNS client, Teredo, IP-HTTPS, SMB, every Store app). So one block
//! rule, which beats any allow rule, covers whatever leaves from outside the
//! tunnel's own subnets to anywhere but the exceptions above.
//!
//! Unlike PF on macOS, Windows Firewall cannot name an interface that does
//! not exist yet, so the helper arms right after Xray creates the Wintun
//! adapter and before it reports the tunnel ready.

#![cfg_attr(not(windows), allow(dead_code))]

use std::collections::BTreeSet;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::{Path, PathBuf};

/// This build's rule group and the directory of its state file (under
/// ProgramData). The alpha builds use "UniRay Alpha Kill Switch" and
/// "UniRay Alpha".
const GROUP: &str = "UniRay Kill Switch";
const DIR: &str = "UniRay";

/// Every build variant that can be installed next to this one, as (rule
/// group, state directory). The firewall's rules and default actions are
/// machine-wide, so a group left armed by another variant keeps blocking
/// after this one disarms; arm and release clean up all of them.
const VARIANTS: [(&str, &str); 2] = [("UniRay Kill Switch", "UniRay"), ("UniRay Alpha Kill Switch", "UniRay Alpha")];

fn state_in(dir: &str) -> PathBuf {
    let base = std::env::var_os("ProgramData")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"));
    base.join(dir).join("kill-switch.json")
}

/// The other variants' (rule group, state file).
fn others() -> Vec<(&'static str, PathBuf)> {
    VARIANTS.iter().filter(|(group, _)| *group != GROUP).map(|(group, dir)| (*group, state_in(dir))).collect()
}

/// PowerShell that removes the other variants' rule groups, and (`adopt`)
/// takes over the profile actions the first of them saved, when this build has
/// none of its own: the machine's defaults are what that variant found, not
/// the Block it left.
fn other_variants_script(others: &[(&str, PathBuf)], adopt: bool) -> String {
    let groups = others.iter().map(|(group, _)| ps_literal(group)).collect::<Vec<_>>().join(",");
    let states = others.iter().map(|(_, state)| ps_literal(&state.to_string_lossy())).collect::<Vec<_>>().join(",");
    let adopt = if adopt {
        "    if ($fresh) { New-Item -ItemType Directory -Force -Path (Split-Path -Parent $state) | Out-Null; Copy-Item -LiteralPath $other -Destination $state -Force; $fresh = $false }\n"
    } else {
        ""
    };
    format!(
        "foreach ($other in @({groups})) {{ Get-NetFirewallRule -Group $other -ErrorAction SilentlyContinue | Remove-NetFirewallRule }}\n\
         foreach ($other in @({states})) {{\n  if (Test-Path -LiteralPath $other) {{\n{adopt}    Remove-Item -LiteralPath $other -Force\n  }}\n}}\n"
    )
}

/// The file the GUI checks to show the "protection is active" state. Keep in
/// sync with `src-tauri/src/core/kill_switch.rs`.
pub fn state_path() -> PathBuf {
    state_in(DIR)
}

pub fn armed() -> bool {
    state_path().exists()
}

/// Quotes one PowerShell string literal.
fn ps_literal(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}

/// UTF-16LE, as `-EncodedCommand` expects it.
fn encoded_command(script: &str) -> String {
    let bytes: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
    base64(&bytes)
}

fn base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        out.push(TABLE[(n >> 18) as usize & 63] as char);
        out.push(TABLE[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 { TABLE[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if chunk.len() > 2 { TABLE[n as usize & 63] as char } else { '=' });
    }
    out
}

/// An inclusive address range of one family, as integers.
type Range = (u128, u128);

const V4_MAX: u128 = u32::MAX as u128;

/// The addresses of a CIDR such as `172.19.0.1/30`, or of one address.
fn cidr_range(text: &str) -> Option<(bool, Range)> {
    let (ip, prefix) = match text.split_once('/') {
        Some((ip, prefix)) => (ip.trim().parse::<IpAddr>().ok()?, Some(prefix.trim().parse::<u32>().ok()?)),
        None => (text.trim().parse::<IpAddr>().ok()?, None),
    };
    let (v4, value, bits) = match ip {
        IpAddr::V4(ip) => (true, u128::from(u32::from(ip)), 32),
        IpAddr::V6(ip) => (false, u128::from(ip), 128),
    };
    let prefix = prefix.unwrap_or(bits);
    if prefix > bits {
        return None;
    }
    let host_bits = bits - prefix;
    let mask = if host_bits == 128 { u128::MAX } else { (1u128 << host_bits) - 1 };
    Some((v4, (value & !mask, value | mask)))
}

/// Every address of the family outside `excluded`, as Windows Firewall
/// ranges (`a-b`).
fn complement(v4: bool, mut excluded: Vec<Range>) -> Vec<String> {
    let max = if v4 { V4_MAX } else { u128::MAX };
    let show = |value: u128| -> String {
        if v4 {
            Ipv4Addr::from(value as u32).to_string()
        } else {
            Ipv6Addr::from(value).to_string()
        }
    };
    excluded.sort_unstable();
    let mut ranges = Vec::new();
    let mut next = Some(0u128);
    for (start, end) in excluded {
        let Some(from) = next else { break };
        if start > from {
            ranges.push(format!("{}-{}", show(from), show(start - 1)));
        }
        if end >= from {
            next = end.checked_add(1).filter(|value| *value <= max);
        }
    }
    if let Some(from) = next {
        ranges.push(format!("{}-{}", show(from), show(max)));
    }
    ranges
}

/// The local and remote address lists of the block rule: traffic is blocked
/// unless it leaves from the tunnel's subnets or goes to an exception (the
/// VPN endpoints, the DHCP broadcast, IPv6 link-local and link-scope
/// multicast for neighbour discovery and DHCPv6, loopback).
fn block_scope(sources: &BTreeSet<String>, peers: &BTreeSet<SocketAddr>, lan: Option<&BTreeSet<String>>) -> (Vec<String>, Vec<String>) {
    let (mut local4, mut local6) = (Vec::new(), Vec::new());
    for (v4, range) in sources.iter().filter_map(|source| cidr_range(source)) {
        if v4 { local4.push(range) } else { local6.push(range) }
    }
    let (mut remote4, mut remote6) = (Vec::new(), Vec::new());
    let fixed = ["127.0.0.0/8", "255.255.255.255", "::1", "fe80::/10", "ff02::/16"];
    let peer_ips = peers.iter().map(|peer| peer.ip().to_string());
    let local = lan_remote(lan).into_iter();
    for (v4, range) in fixed.iter().map(|text| text.to_string()).chain(peer_ips).chain(local).filter_map(|text| cidr_range(&text)) {
        if v4 { remote4.push(range) } else { remote6.push(range) }
    }
    let mut local = complement(true, local4);
    local.extend(complement(false, local6));
    let mut remote = complement(true, remote4);
    remote.extend(complement(false, remote6));
    (local, remote)
}

/// What the "Allow local network" option opens: the uplink's directly
/// connected subnets (never wider than /16, so the corporate 10.x ranges
/// cannot ride on a `/8` LAN) and the discovery ranges. IPv6 link-local and
/// link-scope multicast are already exceptions of the block rule.
fn lan_remote(lan: Option<&BTreeSet<String>>) -> Vec<String> {
    let Some(subnets) = lan else { return Vec::new() };
    let mut out: Vec<String> = ["169.254.0.0/16", "224.0.0.0/24", "239.255.255.250"].map(str::to_owned).into();
    out.extend(subnets.iter().cloned());
    out
}

/// The subnets of a policy's local-network part, or `None` for a subnet that
/// is not a plain IPv4 `/16`..`/30` network.
fn lan_subnets_valid(subnets: &BTreeSet<String>) -> bool {
    subnets.iter().all(|cidr| {
        cidr.split_once('/').is_some_and(|(addr, prefix)| {
            addr.parse::<Ipv4Addr>().is_ok() && prefix.parse::<u32>().is_ok_and(|prefix| (16..=30).contains(&prefix))
        }) && cidr_range(cidr).is_some()
    })
}

/// Allow rule and DNS guard for the local network. The firewall's default is
/// Block, so the addresses the block rules spare need an Allow of their own.
/// The system resolver (the DNS Client service) is kept off the LAN's port 53:
/// the router would forward every query to the provider outside the tunnel.
fn lan_rules(lan: Option<&BTreeSet<String>>) -> String {
    let Some(subnets) = lan else { return String::new() };
    let v4_ranges = |texts: Vec<String>| -> Vec<String> {
        texts
            .iter()
            .filter_map(|text| cidr_range(text))
            .map(|(_, (start, end))| format!("{}-{}", Ipv4Addr::from(start as u32), Ipv4Addr::from(end as u32)))
            .collect()
    };
    let mut script = format!(
        "  New-NetFirewallRule -Group $group -DisplayName 'UniRay: local network' -Direction Outbound -Action Allow -Profile Any -RemoteAddress {} | Out-Null\n",
        ps_list(&v4_ranges(lan_remote(lan)))
    );
    // Only the subnets themselves, not link-local or multicast.
    let subnets = v4_ranges(subnets.iter().cloned().collect());
    if !subnets.is_empty() {
        for protocol in ["UDP", "TCP"] {
            script.push_str(&format!(
                "  New-NetFirewallRule -Group $group -DisplayName 'UniRay: no system DNS on the local network ({protocol})' -Direction Outbound -Action Block -Profile Any -Service Dnscache -Protocol {protocol} -RemotePort 53 -RemoteAddress {list} | Out-Null\n",
                list = ps_list(&subnets)
            ));
        }
    }
    script
}

fn ps_list(items: &[String]) -> String {
    items.iter().map(|item| ps_literal(item)).collect::<Vec<_>>().join(",")
}

/// Windows ships dozens of enabled outbound Allow rules tied to an application,
/// a service or a Store package (svchost, System, Microsoft account, Shell
/// Experience, ...), and they allow any remote address. The profile default
/// does not stop them, so each distinct application of such a rule gets a Block
/// rule of its own, with the same scope as the exceptions above. Xray is the
/// one application skipped: its Allow rule has to win. Rules without an
/// application (DHCP, DNS on port 53, ICMP) cannot be blocked without blocking
/// Xray, they stay as they are.
const BLOCK_BUILT_IN_ALLOWS: &str = r#"  $apps = @{}
  foreach ($filter in Get-NetFirewallApplicationFilter -PolicyStore ActiveStore) {
    $apps[$filter.InstanceID] = @{ Program = [string]$filter.Program; Package = [string]$filter.Package; Service = '' }
  }
  foreach ($filter in Get-NetFirewallServiceFilter -PolicyStore ActiveStore) {
    if ($apps.ContainsKey($filter.InstanceID)) { $apps[$filter.InstanceID].Service = [string]$filter.Service }
  }
  $seen = @{}
  foreach ($rule in Get-NetFirewallRule -Direction Outbound -Enabled True -Action Allow -PolicyStore ActiveStore) {
    if ($rule.Group -eq $group -or -not $apps.ContainsKey($rule.InstanceID)) { continue }
    $app = $apps[$rule.InstanceID]
    $program = if ($app.Program -and $app.Program -ne 'Any') { $app.Program } else { $null }
    $package = if ($app.Package -and $app.Package -ne 'Any') { $app.Package } else { $null }
    $service = if ($app.Service -and $app.Service -ne 'Any') { $app.Service } else { $null }
    if (-not ($program -or $package -or $service)) { continue }
    if ($program -and ([Environment]::ExpandEnvironmentVariables($program) -ieq $xray)) { continue }
    if ($program -and ([Environment]::ExpandEnvironmentVariables($program) -ieq $helper)) { continue }
    # `|` separates fields in the firewall's own rule strings: not for names.
    $key = "$program;$package;$service"
    if ($seen.ContainsKey($key)) { continue }
    $seen[$key] = $true
    $block = @{ Group = $group; DisplayName = 'UniRay: block ' + (($program, $package, $service | Where-Object { $_ }) -join ' '); Direction = 'Outbound'; Action = 'Block'; Profile = 'Any'; LocalAddress = $local; RemoteAddress = $remote }
    if ($program) { $block.Program = $program }
    if ($package) { $block.Package = $package }
    if ($service) { $block.Service = $service }
    New-NetFirewallRule @block | Out-Null
  }
"#;

/// The helper's program may be run by any local process (`--tcp-rtt` needs no
/// rights), so its Allow rule is as narrow as the delay test itself: TCP to the
/// addresses and ports of the user's servers, nothing else. The firewall
/// enforces it, whatever the process does with the program. No servers known
/// at arm time, no rule: the program stays blocked like any other.
fn probe_rule(helper: &str, probes: &BTreeSet<SocketAddr>) -> String {
    if probes.is_empty() {
        return String::new();
    }
    let ips: BTreeSet<String> = probes.iter().map(|probe| probe.ip().to_string()).collect();
    let ports: BTreeSet<u16> = probes.iter().map(SocketAddr::port).collect();
    format!(
        "  New-NetFirewallRule -Group $group -DisplayName 'UniRay: helper delay test' -Direction Outbound -Action Allow -Profile Any -Program {helper} -Protocol TCP -RemoteAddress {ips} -RemotePort {ports} | Out-Null\n",
        ips = ps_list(&ips.into_iter().collect::<Vec<_>>()),
        ports = ports.iter().map(u16::to_string).collect::<Vec<_>>().join(","),
    )
}

/// The arm script. It saves the current profile actions once, replaces our
/// rule group, and only then blocks outbound traffic: a failure after that
/// point rolls the profiles back only when this run saved them.
fn arm_script(
    interface: &str,
    sources: &BTreeSet<String>,
    peers: &BTreeSet<SocketAddr>,
    probes: &BTreeSet<SocketAddr>,
    lan: Option<&BTreeSet<String>>,
    xray: &Path,
    helper: &Path,
    state: &Path,
) -> String {
    let helper = ps_literal(&helper.to_string_lossy());
    let state = ps_literal(&state.to_string_lossy());
    let xray = ps_literal(&xray.to_string_lossy());
    let interface = ps_literal(interface);
    let (local, remote) = block_scope(sources, peers, lan);
    let mut script = format!(
        r#"$ErrorActionPreference = 'Stop'
$group = {group}
$state = {state}
$fresh = -not (Test-Path -LiteralPath $state)
{others}try {{
  if ($fresh) {{
    New-Item -ItemType Directory -Force -Path (Split-Path -Parent $state) | Out-Null
    @(Get-NetFirewallProfile | Select-Object Name, @{{n='Action';e={{[string]$_.DefaultOutboundAction}}}}) |
      ConvertTo-Json -Compress | Set-Content -LiteralPath $state -Encoding UTF8
  }}
  Get-NetFirewallRule -Group $group -ErrorAction SilentlyContinue | Remove-NetFirewallRule
  New-NetFirewallRule -Group $group -DisplayName 'UniRay: tunnel' -Direction Outbound -Action Allow -Profile Any -InterfaceAlias {interface} | Out-Null
  # Windows refuses loopback IPv6 addresses in a rule; loopback is exempt from
  # the firewall anyway. The IPv4 rule is kept for parity with the PF anchor.
  New-NetFirewallRule -Group $group -DisplayName 'UniRay: loopback' -Direction Outbound -Action Allow -Profile Any -RemoteAddress '127.0.0.1' | Out-Null
  New-NetFirewallRule -Group $group -DisplayName 'UniRay: DHCP' -Direction Outbound -Action Allow -Profile Any -Protocol UDP -LocalPort 68 -RemotePort 67 | Out-Null
  New-NetFirewallRule -Group $group -DisplayName 'UniRay: ICMPv6 discovery' -Direction Outbound -Action Allow -Profile Any -Protocol ICMPv6 -IcmpType 133,134,135,136 | Out-Null
"#,
        group = ps_literal(GROUP),
        state = state,
        interface = interface,
        others = other_variants_script(&others(), true),
    );
    for peer in peers {
        for protocol in ["TCP", "UDP"] {
            script.push_str(&format!(
                "  New-NetFirewallRule -Group $group -DisplayName {name} -Direction Outbound -Action Allow -Profile Any -Protocol {protocol} -RemoteAddress {ip} -RemotePort {port} | Out-Null\n",
                name = ps_literal(&format!("UniRay: {peer}/{protocol}")),
                protocol = protocol,
                ip = ps_literal(&peer.ip().to_string()),
                port = peer.port(),
            ));
        }
    }
    // Xray's own traffic leaves outside the tunnel when the routing says
    // `direct` (RU domains, geoip, direct DNS). A Block rule beats every Allow
    // rule, so Xray must not match any Block rule: the broad one is replaced by
    // per-application Block rules (see `BLOCK_BUILT_IN_ALLOWS`), and the profile
    // default (Block) stops everything else.
    script.push_str(&format!(
        "  New-NetFirewallRule -Group $group -DisplayName 'UniRay: Xray direct' -Direction Outbound -Action Allow -Profile Any -Program {xray} | Out-Null\n{probe}  $local = @({local})\n  $remote = @({remote})\n  $xray = {xray}\n  $helper = {helper}\n",
        xray = xray,
        helper = helper,
        probe = probe_rule(&helper, probes),
        local = ps_list(&local),
        remote = ps_list(&remote),
    ));
    script.push_str(&lan_rules(lan));
    script.push_str(BLOCK_BUILT_IN_ALLOWS);
    script.push_str(&format!(
        r#"  Set-NetFirewallProfile -Profile Domain,Private,Public -DefaultOutboundAction Block
}} catch {{
  $problem = $_
  Get-NetFirewallRule -Group $group -ErrorAction SilentlyContinue | Remove-NetFirewallRule
  if ($fresh -and (Test-Path -LiteralPath $state)) {{
    $saved = Get-Content -Raw -LiteralPath $state | ConvertFrom-Json
    foreach ($entry in @($saved)) {{
      try {{ Set-NetFirewallProfile -Profile $entry.Name -DefaultOutboundAction $entry.Action }}
      catch {{ Set-NetFirewallProfile -Profile $entry.Name -DefaultOutboundAction Allow }}
    }}
    Remove-Item -LiteralPath $state -Force
  }}
  throw $problem
}}
"#
    ));
    script
}

/// The release script: our rules go away and the actions saved on the first
/// arm come back. A missing state file (deleted by hand) resets outbound to
/// Allow, the Windows default, rather than leaving the machine cut off.
fn release_script(state: &Path) -> String {
    format!(
        r#"$ErrorActionPreference = 'Stop'
$group = {group}
$state = {state}
Get-NetFirewallRule -Group $group -ErrorAction SilentlyContinue | Remove-NetFirewallRule
$fresh = -not (Test-Path -LiteralPath $state)
{others}if (Test-Path -LiteralPath $state) {{
  $saved = Get-Content -Raw -LiteralPath $state | ConvertFrom-Json
  foreach ($entry in @($saved)) {{
    try {{ Set-NetFirewallProfile -Profile $entry.Name -DefaultOutboundAction $entry.Action }}
    catch {{ Set-NetFirewallProfile -Profile $entry.Name -DefaultOutboundAction Allow }}
  }}
  Remove-Item -LiteralPath $state -Force
}} else {{
  Set-NetFirewallProfile -Profile Domain,Private,Public -DefaultOutboundAction Allow
}}
"#,
        group = ps_literal(GROUP),
        state = ps_literal(&state.to_string_lossy()),
        others = other_variants_script(&others(), true),
    )
}

#[cfg(windows)]
mod run {
    use std::collections::BTreeSet;
    use std::io;
    use std::net::SocketAddr;
    use std::os::windows::process::CommandExt;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    /// A parsed policy, waiting for the Wintun adapter to come up.
    pub struct Pending {
        interface: String,
        sources: BTreeSet<String>,
        peers: BTreeSet<SocketAddr>,
        probes: BTreeSet<SocketAddr>,
        lan: Option<BTreeSet<String>>,
        xray: PathBuf,
        /// The helper's own program: the app runs `--tcp-rtt` from it for the
        /// delay test, and that connect has to leave past the tunnel.
        helper: PathBuf,
        armed: bool,
    }

    impl Pending {
        /// `xray` is the executable the helper starts: the only program allowed
        /// to send direct traffic outside the tunnel.
        pub fn load(path: &Path, xray: &Path) -> io::Result<Self> {
            // The servers the delay test may reach, written beside the policy.
            // Missing or unreadable: none, and the helper gets no rule.
            let probes = std::fs::File::open(path.with_file_name("kill-switch-probe.json"))
                .ok()
                .and_then(|file| serde_json::from_reader(file).ok())
                .unwrap_or_default();
            // The local-network part: the app's uplink interface (macOS only)
            // and the directly-connected subnets.
            let (interface, sources, peers, lan): (String, BTreeSet<String>, BTreeSet<SocketAddr>, Option<(Option<String>, BTreeSet<String>)>) =
                serde_json::from_reader(std::fs::File::open(path)?)?;
            let lan = lan.map(|(_, subnets)| subnets);
            let bad = || io::Error::other("invalid Kill Switch tunnel interface or source");
            if interface.is_empty()
                || interface.chars().any(|c| c.is_control() || c == '\0')
                || sources.is_empty()
                || sources.iter().any(|source| super::cidr_range(source).is_none())
                || lan.as_ref().is_some_and(|subnets| !super::lan_subnets_valid(subnets))
            {
                return Err(bad());
            }
            let xray = std::path::absolute(xray)?;
            let helper = std::env::current_exe()?;
            Ok(Self { interface, sources, peers, probes, lan, xray, helper, armed: false })
        }

        pub fn is_armed(&self) -> bool {
            self.armed
        }

        /// Arms once the interface exists. `Ok(false)` means "not yet".
        pub fn try_arm(&mut self) -> io::Result<bool> {
            if self.armed {
                return Ok(true);
            }
            if !crate::windows_tun_dns::adapter_exists(&self.interface) {
                return Ok(false);
            }
            let state = super::state_path();
            run(&super::arm_script(&self.interface, &self.sources, &self.peers, &self.probes, self.lan.as_ref(), &self.xray, &self.helper, &state))?;
            self.armed = true;
            Ok(true)
        }
    }

    pub fn release() -> io::Result<()> {
        if !super::armed() {
            return Ok(());
        }
        run(&super::release_script(&super::state_path()))
    }

    /// Errors from the one-shot release mode have no console: keep them in
    /// the state directory for the user and for support.
    pub fn log_error(message: &str) {
        use std::io::Write;
        let path = super::state_path().with_file_name("kill-switch.log");
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
            let _ = writeln!(file, "{message}");
        }
    }

    fn powershell() -> std::path::PathBuf {
        let root = std::env::var_os("SystemRoot")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::path::PathBuf::from(r"C:\Windows"));
        root.join("System32").join("WindowsPowerShell").join("v1.0").join("powershell.exe")
    }

    fn run(script: &str) -> io::Result<()> {
        let encoded = super::encoded_command(script);
        let output = Command::new(powershell())
            .args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-EncodedCommand", &encoded])
            .creation_flags(CREATE_NO_WINDOW)
            .output()?;
        if output.status.success() {
            return Ok(());
        }
        let message = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        Err(io::Error::other(message.trim().to_owned()))
    }
}

#[cfg(windows)]
pub use run::{Pending, log_error, release};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_matches_rfc_4648() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn arm_script_allows_tunnel_endpoints_and_then_blocks() {
        let peers: BTreeSet<SocketAddr> =
            ["192.0.2.5:443".parse().unwrap(), "[2001:db8::3]:8443".parse().unwrap()].into();
        let sources = BTreeSet::from(["172.19.0.1/30".to_owned()]);
        let xray = Path::new(r"C:\Apps\uniray-xray.exe");
        let probes: BTreeSet<SocketAddr> = ["198.51.100.8:443".parse().unwrap(), "198.51.100.9:8443".parse().unwrap(), "198.51.100.8:8443".parse().unwrap()].into();
        let script = arm_script("rmnet3", &sources, &peers, &probes, None, xray, Path::new(r"C:\Apps\uniray-helper.exe"), Path::new(r"C:\ProgramData\UniRay\kill-switch.json"));
        assert!(script.contains("-InterfaceAlias 'rmnet3'"));
        assert_eq!(script.matches("-RemoteAddress '192.0.2.5' -RemotePort 443").count(), 2);
        assert!(script.contains("-RemoteAddress '2001:db8::3' -RemotePort 8443"));
        assert_eq!(script.matches("-Protocol TCP").count(), 3, "two peers and the helper");
        assert_eq!(script.matches("-Protocol UDP").count(), 3);
        let block = script.find("-DefaultOutboundAction Block").unwrap();
        let endpoint = script.find("-RemoteAddress '192.0.2.5'").unwrap();
        assert!(endpoint < block, "rules must exist before the default block");
        let rule = script.find("Action = 'Block'").unwrap();
        assert!(rule < block, "the block rules must exist before the default block");
        let allow = script.find("-Program 'C:\\Apps\\uniray-xray.exe'").unwrap();
        assert!(allow < block, "Xray's allow rule must exist before the default block");
        assert!(!script.contains("block outside the tunnel"), "a broad Block rule would beat Xray's Allow rule");
        assert!(script.contains("-ieq $xray"), "Xray must be skipped by the per-application Block rules");
        let helper_allow = script.find("-Program 'C:\\Apps\\uniray-helper.exe'").unwrap();
        assert!(helper_allow < block, "the helper's allow rule must exist before the default block");
        // Only TCP to the servers' addresses and ports, not "any remote".
        assert!(script.contains("-Program 'C:\\Apps\\uniray-helper.exe' -Protocol TCP -RemoteAddress '198.51.100.8','198.51.100.9' -RemotePort 443,8443"));
        assert!(!script.contains("-Program 'C:\\Apps\\uniray-helper.exe' | Out-Null"));
        assert!(script.contains("-ieq $helper"));
        assert!(script.contains("$fresh = -not (Test-Path -LiteralPath $state)"));
    }

    #[test]
    fn interface_names_are_escaped_for_powershell() {
        let sources = BTreeSet::from(["172.19.0.1/30".to_owned()]);
        let script = arm_script("O'Brien", &sources, &BTreeSet::new(), &BTreeSet::new(), None, Path::new(r"C:\x.exe"), Path::new(r"C:\h.exe"), Path::new(r"C:\state.json"));
        assert!(script.contains("-InterfaceAlias 'O''Brien'"));
    }

    #[test]
    fn without_known_servers_the_helper_gets_no_allow_rule() {
        let sources = BTreeSet::from(["172.19.0.1/30".to_owned()]);
        let script = arm_script("rmnet3", &sources, &BTreeSet::new(), &BTreeSet::new(), None, Path::new(r"C:\x.exe"), Path::new(r"C:\h.exe"), Path::new(r"C:\state.json"));
        assert!(!script.contains("helper delay test"));
        assert!(script.contains("-ieq $helper"));
    }

    #[test]
    fn cidrs_become_their_whole_subnet() {
        let range = |a: &str, b: &str| (u128::from(u32::from(a.parse::<Ipv4Addr>().unwrap())), u128::from(u32::from(b.parse::<Ipv4Addr>().unwrap())));
        assert_eq!(cidr_range("172.19.0.1/30"), Some((true, range("172.19.0.0", "172.19.0.3"))));
        assert_eq!(cidr_range("10.0.0.7"), Some((true, range("10.0.0.7", "10.0.0.7"))));
        assert_eq!(cidr_range("0.0.0.0/0"), Some((true, (0, V4_MAX))));
        assert_eq!(cidr_range("::/0"), Some((false, (0, u128::MAX))));
        assert_eq!(cidr_range("fe80::/10").unwrap().1 .0, u128::from("fe80::".parse::<Ipv6Addr>().unwrap()));
        assert_eq!(cidr_range("10.0.0.0/33"), None);
        assert_eq!(cidr_range("utun9"), None);
    }

    #[test]
    fn complement_leaves_out_exactly_the_exceptions() {
        let one = |text: &str| cidr_range(text).unwrap().1;
        assert_eq!(complement(true, vec![]), ["0.0.0.0-255.255.255.255"]);
        assert_eq!(
            complement(true, vec![one("255.255.255.255"), one("127.0.0.0/8"), one("192.0.2.5"), one("127.0.0.1")]),
            ["0.0.0.0-126.255.255.255", "128.0.0.0-192.0.2.4", "192.0.2.6-255.255.255.254"]
        );
        assert_eq!(complement(true, vec![one("0.0.0.0/0")]), Vec::<String>::new());
        assert_eq!(complement(false, vec![one("::/0")]), Vec::<String>::new());
        assert_eq!(
            complement(false, vec![one("fe80::/10"), one("ff02::/16")]),
            ["::-fe7f:ffff:ffff:ffff:ffff:ffff:ffff:ffff", "fec0::-ff01:ffff:ffff:ffff:ffff:ffff:ffff:ffff", "ff03::-ffff:ffff:ffff:ffff:ffff:ffff:ffff:ffff"]
        );
    }

    #[test]
    fn the_block_rule_spares_the_tunnel_and_the_endpoints() {
        let sources = BTreeSet::from(["172.19.0.1/30".to_owned()]);
        let peers: BTreeSet<SocketAddr> = ["192.0.2.5:443".parse().unwrap()].into();
        let (local, remote) = block_scope(&sources, &peers, None);
        assert_eq!(local[..2], ["0.0.0.0-172.18.255.255", "172.19.0.4-255.255.255.255"]);
        assert_eq!(local[2], "::-ffff:ffff:ffff:ffff:ffff:ffff:ffff:ffff");
        assert!(remote.contains(&"128.0.0.0-192.0.2.4".to_owned()));
        assert!(remote.contains(&"192.0.2.6-255.255.255.254".to_owned()));
        assert!(remote.iter().all(|range| !range.starts_with("127.")));
        assert!(remote.contains(&"::-::".to_owned()));
    }

    #[test]
    fn release_restores_saved_actions() {
        let script = release_script(Path::new(r"C:\ProgramData\UniRay\kill-switch.json"));
        assert!(script.contains("$group = 'UniRay Kill Switch'"));
        assert!(script.contains("Get-NetFirewallRule -Group $group"));
        assert!(script.contains("Set-NetFirewallProfile -Profile $entry.Name -DefaultOutboundAction $entry.Action"));
        assert!(script.contains("Remove-Item -LiteralPath $state -Force"));
    }

    #[test]
    fn arm_and_release_clean_up_the_other_variants_group() {
        let state = Path::new(r"C:\ProgramData\UniRay\kill-switch.json");
        let release = release_script(state);
        let sources = BTreeSet::from(["172.19.0.1/30".to_owned()]);
        let arm = arm_script("t", &sources, &BTreeSet::new(), &BTreeSet::new(), None, Path::new(r"C:\x.exe"), Path::new(r"C:\h.exe"), state);
        for script in [&release, &arm] {
            assert!(script.contains("foreach ($other in @('UniRay Alpha Kill Switch'))"), "{script}");
            // The separator is the host's in this test.
            assert!(script.contains("UniRay Alpha") && script.contains("kill-switch.json'"));
            // Never this build's own group among the others.
            assert!(!script.contains("foreach ($other in @('UniRay Kill Switch'"));
        }
        // The original profile actions are taken over before this run saves
        // the (blocking) current ones, and before any new rule.
        let adopt = arm.find("Copy-Item -LiteralPath $other").unwrap();
        assert!(adopt < arm.find("Get-NetFirewallProfile").unwrap());
        assert!(adopt < arm.find("New-NetFirewallRule").unwrap());
        // Release restores from the adopted state like from its own.
        assert!(release.find("Copy-Item").unwrap() < release.find("Test-Path -LiteralPath $state) {").unwrap());
    }

    #[test]
    fn variants_are_listed_once_and_this_build_is_one_of_them() {
        assert!(VARIANTS.contains(&(GROUP, DIR)));
        assert_eq!(others().len(), VARIANTS.len() - 1);
        assert!(others().iter().all(|(group, _)| *group != GROUP));
    }

    #[test]
    fn the_local_network_option_adds_an_allow_and_spares_the_ranges() {
        let sources = BTreeSet::from(["172.19.0.1/30".to_owned()]);
        let lan = BTreeSet::from(["192.168.119.0/24".to_owned()]);
        let args = |lan: Option<&BTreeSet<String>>| {
            arm_script("rmnet3", &sources, &BTreeSet::new(), &BTreeSet::new(), lan, Path::new(r"C:\x.exe"), Path::new(r"C:\h.exe"), Path::new(r"C:\state.json"))
        };
        let on = args(Some(&lan));
        assert!(on.contains("'UniRay: local network' -Direction Outbound -Action Allow -Profile Any -RemoteAddress '169.254.0.0-169.254.255.255','224.0.0.0-224.0.0.255','239.255.255.250-239.255.255.250','192.168.119.0-192.168.119.255'"));
        let block = on.find("-DefaultOutboundAction Block").unwrap();
        assert!(on.find("UniRay: local network").unwrap() < block);
        assert!(on.contains("-Service Dnscache -Protocol UDP -RemotePort 53 -RemoteAddress '192.168.119.0-192.168.119.255'"));
        // The per-application Block rules skip the LAN: the corporate 10.x stays blocked outside the tunnel.
        let (_, remote) = block_scope(&sources, &BTreeSet::new(), Some(&lan));
        assert!(!remote.iter().any(|r| r == "0.0.0.0-255.255.255.255"));
        let covers = |ip: &str| {
            let ip = u32::from(ip.parse::<Ipv4Addr>().unwrap());
            remote.iter().filter(|r| !r.contains(':')).any(|r| {
                let (a, b) = r.split_once('-').unwrap();
                u32::from(a.parse::<Ipv4Addr>().unwrap()) <= ip && ip <= u32::from(b.parse::<Ipv4Addr>().unwrap())
            })
        };
        assert!(!covers("192.168.119.1") && !covers("169.254.1.1") && !covers("224.0.0.251") && !covers("239.255.255.250"));
        assert!(covers("10.175.0.1") && covers("192.168.120.1") && covers("8.8.8.8"));
        let off = args(None);
        assert!(!off.contains("local network"));
        assert!(!block_scope(&sources, &BTreeSet::new(), None).1.is_empty());
    }

    #[test]
    fn only_narrow_ipv4_subnets_are_accepted_as_local() {
        let ok = |list: &[&str]| lan_subnets_valid(&list.iter().map(|s| s.to_string()).collect());
        assert!(ok(&["192.168.119.0/24", "10.1.2.0/23"]) && ok(&[]));
        for bad in ["10.0.0.0/8", "0.0.0.0/0", "192.168.1.1", "fd00::/64", "192.168.1.0/31", "x/24"] {
            assert!(!ok(&[bad]), "{bad}");
        }
    }
}
