//! Windows Kill Switch: Windows Firewall's default outbound action becomes
//! Block, and the tunnel adapter, the VPN endpoints, DHCP and loopback stay
//! allowed. The rules sit in a named group, so the release action removes
//! exactly ours, and the profile actions changed by the first arm are saved
//! next to the state file and restored on release.
//!
//! Unlike PF on macOS, Windows Firewall cannot name an interface that does
//! not exist yet, so the helper arms right after Xray creates the Wintun
//! adapter and before it reports the tunnel ready.

#![cfg_attr(not(windows), allow(dead_code))]

use std::collections::BTreeSet;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

const GROUP: &str = "UniRay Alpha Kill Switch";

/// The file the GUI checks to show the "protection is active" state. Keep in
/// sync with `src-tauri/src/core/kill_switch.rs`.
pub fn state_path() -> PathBuf {
    let base = std::env::var_os("ProgramData")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"));
    base.join("UniRay Alpha").join("kill-switch.json")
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

/// The arm script. It saves the current profile actions once, replaces our
/// rule group, and only then blocks outbound traffic: a failure after that
/// point rolls the profiles back only when this run saved them.
fn arm_script(interface: &str, peers: &BTreeSet<SocketAddr>, state: &Path) -> String {
    let state = ps_literal(&state.to_string_lossy());
    let interface = ps_literal(interface);
    let mut script = format!(
        r#"$ErrorActionPreference = 'Stop'
$group = {group}
$state = {state}
$fresh = -not (Test-Path -LiteralPath $state)
try {{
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
if (Test-Path -LiteralPath $state) {{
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
    )
}

#[cfg(windows)]
mod run {
    use std::collections::BTreeSet;
    use std::io;
    use std::net::SocketAddr;
    use std::os::windows::process::CommandExt;
    use std::path::Path;
    use std::process::Command;

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    /// A parsed policy, waiting for the Wintun adapter to come up.
    pub struct Pending {
        interface: String,
        peers: BTreeSet<SocketAddr>,
        armed: bool,
    }

    impl Pending {
        pub fn load(path: &Path) -> io::Result<Self> {
            let (interface, sources, peers): (String, BTreeSet<String>, BTreeSet<SocketAddr>) =
                serde_json::from_reader(std::fs::File::open(path)?)?;
            let bad = || io::Error::other("invalid Kill Switch tunnel interface or source");
            if interface.is_empty()
                || interface.chars().any(|c| c.is_control() || c == '\0')
                || sources.is_empty()
            {
                return Err(bad());
            }
            Ok(Self { interface, peers, armed: false })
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
            run(&super::arm_script(&self.interface, &self.peers, &state))?;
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
        let script = arm_script("rmnet3", &peers, Path::new(r"C:\ProgramData\UniRay Alpha\kill-switch.json"));
        assert!(script.contains("-InterfaceAlias 'rmnet3'"));
        assert_eq!(script.matches("-RemoteAddress '192.0.2.5' -RemotePort 443").count(), 2);
        assert!(script.contains("-RemoteAddress '2001:db8::3' -RemotePort 8443"));
        assert_eq!(script.matches("-Protocol TCP").count(), 2);
        assert_eq!(script.matches("-Protocol UDP").count(), 3);
        let block = script.find("-DefaultOutboundAction Block").unwrap();
        let endpoint = script.find("-RemoteAddress '192.0.2.5'").unwrap();
        assert!(endpoint < block, "rules must exist before the default block");
        assert!(script.contains("$fresh = -not (Test-Path -LiteralPath $state)"));
    }

    #[test]
    fn interface_names_are_escaped_for_powershell() {
        let script = arm_script("O'Brien", &BTreeSet::new(), Path::new(r"C:\state.json"));
        assert!(script.contains("-InterfaceAlias 'O''Brien'"));
    }

    #[test]
    fn release_restores_saved_actions() {
        let script = release_script(Path::new(r"C:\ProgramData\UniRay Alpha\kill-switch.json"));
        assert!(script.contains("$group = 'UniRay Alpha Kill Switch'"));
        assert!(script.contains("Get-NetFirewallRule -Group $group"));
        assert!(script.contains("Set-NetFirewallProfile -Profile $entry.Name -DefaultOutboundAction $entry.Action"));
        assert!(script.contains("Remove-Item -LiteralPath $state -Force"));
    }
}
