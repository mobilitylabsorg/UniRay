//! UniRay's own PF anchor. It stays installed if the core, helper or GUI
//! exits. Only the explicit release action removes it. PF enable references
//! and states are kernel-wide, so acquire one reference and release only ours.

use std::collections::BTreeSet;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::process::{Command, Stdio};

const ANCHOR: &str = "com.apple/000.UniRay";
const STATE: &str = "/var/run/dev.uniray.app.pf-token";
const LOCK: &str = "/var/run/dev.uniray.app.pf-lock";
/// Survives a reboot, unlike everything under /var/run: the daemon that finds it
/// on start puts the idle block back before anyone logs in. The file's content
/// is never read, so a damaged one still means "armed" (fail closed).
/// Keep in sync with `armed()` in `src-tauri/src/core/kill_switch.rs`.
const MARKER: &str = "/Library/Application Support/UniRay/kill-switch.armed";

fn pf(args: &[&str], rules: Option<&str>) -> io::Result<String> {
    let mut child = Command::new("/sbin/pfctl")
        .args(args)
        .stdin(if rules.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    if let Some(rules) = rules {
        child.stdin.take().unwrap().write_all(rules.as_bytes())?;
    }
    let output = child.wait_with_output()?;
    let message = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    if output.status.success() {
        Ok(message)
    } else {
        Err(io::Error::other(message.trim().to_owned()))
    }
}

/// The lock file is a mutex between helper processes (`flock`) and holds the
/// pid of the session allowed to put the idle block back (see `Session`). It
/// carries no firewall state: the anchor, the token and the boot marker are
/// what keep the Kill Switch armed, so removing or emptying it never lets
/// traffic out, even after a crash.
fn lock() -> io::Result<File> {
    lock_at(Path::new(LOCK))
}

fn lock_at(path: &Path) -> io::Result<File> {
    use std::os::unix::fs::MetadataExt;
    loop {
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .truncate(false)
            .write(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(path)?;
        // SAFETY: the owned descriptor stays open for the lifetime of this lock.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } != 0 {
            return Err(io::Error::last_os_error());
        }
        // Whoever held the lock before may have removed the file: a lock on a
        // deleted inode excludes nobody, so take the new file instead.
        match std::fs::metadata(path) {
            Ok(meta) if meta.ino() == file.metadata()?.ino() => return Ok(file),
            _ => continue,
        }
    }
}

fn pid_alive(pid: u32) -> bool {
    // SAFETY: signal 0 only checks that the process exists.
    let rc = unsafe { libc::kill(pid as libc::pid_t, 0) };
    rc == 0 || io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

/// What the lock file's content says about its owner: a session that is gone
/// (or a damaged or empty file) owns nothing.
fn owner_is_stale(owner: &str, alive: &dyn Fn(u32) -> bool) -> bool {
    owner.trim().parse::<u32>().map_or(true, |pid| !alive(pid))
}

/// Removes the lock file under the lock, if nothing live is recorded in it.
/// The caller holds `file`, the lock on `path`.
fn drop_stale_lock(file: &mut File, path: &Path, alive: &dyn Fn(u32) -> bool) -> io::Result<bool> {
    let mut owner = String::new();
    file.read_to_string(&mut owner)?;
    if !owner_is_stale(&owner, alive) {
        return Ok(false);
    }
    std::fs::remove_file(path)?;
    Ok(true)
}

/// At the daemon's start: a lock left by a helper that crashed or was killed.
/// The anchor and the marker are not touched.
pub fn clean_stale_lock() {
    let result = lock().and_then(|mut file| drop_stale_lock(&mut file, Path::new(LOCK), &pid_alive));
    if let Err(error) = result {
        eprintln!("uniray-helper: cannot tidy the Kill Switch lock: {error}");
    }
}

/// The tunnel's own subnet, from a `gateway` entry such as `172.19.0.1/30`.
///
/// Xray's gateway is one host of that subnet; macOS puts the interface itself
/// on another (`172.19.0.2`), and that address is the source of everything that
/// enters the tunnel. A pass rule for the gateway alone matches nothing, and
/// the final `block drop` then cuts off the tunnel's own traffic. The prefix
/// is kept narrow: a different VPN that reuses the utun unit has other
/// addresses.
fn subnet(cidr: &str) -> io::Result<String> {
    let bad = || io::Error::other(format!("invalid Kill Switch tunnel subnet {cidr:?}"));
    let (addr, prefix) = cidr.split_once('/').ok_or_else(bad)?;
    let prefix: u32 = prefix.parse().map_err(|_| bad())?;
    match addr.parse::<IpAddr>().map_err(|_| bad())? {
        IpAddr::V4(addr) if (24..=32).contains(&prefix) => {
            let net = Ipv4Addr::from(u32::from(addr) & (u32::MAX << (32 - prefix)));
            Ok(format!("{net}/{prefix}"))
        }
        IpAddr::V6(addr) if (64..=128).contains(&prefix) => {
            let net = Ipv6Addr::from(u128::from(addr) & (u128::MAX << (128 - prefix)));
            Ok(format!("{net}/{prefix}"))
        }
        _ => Err(bad()),
    }
}

/// The local network the policy leaves open: the uplink interface and its
/// directly-connected IPv4 subnets (`Lan` in `src-tauri/src/core/kill_switch.rs`).
type Lan = (Option<String>, BTreeSet<String>);

/// An IPv4 subnet to open as it is, no wider than `/16`: a wide prefix would
/// let the corporate ranges (10.x) around the tunnel.
fn lan_subnet(cidr: &str) -> io::Result<String> {
    let bad = || io::Error::other(format!("invalid Kill Switch local subnet {cidr:?}"));
    let (addr, prefix) = cidr.split_once('/').ok_or_else(bad)?;
    let prefix: u32 = prefix.parse().map_err(|_| bad())?;
    match addr.parse::<IpAddr>().map_err(|_| bad())? {
        IpAddr::V4(addr) if (16..=30).contains(&prefix) => {
            let net = Ipv4Addr::from(u32::from(addr) & (u32::MAX << (32 - prefix)));
            Ok(format!("{net}/{prefix}"))
        }
        _ => Err(bad()),
    }
}

/// Rules for the local network. The names and subnets come from the app, so
/// they are checked as strictly as the tunnel's. PF's `(if:network)` follows
/// the interface's addresses when the network changes. Discovery traffic
/// (mDNS, SSDP, DHCP-less link-local) is allowed on the interface; ordinary
/// DNS to the LAN is not, or the router's resolver would see every query.
fn lan_rules(lan: &Lan) -> io::Result<String> {
    let (interface, subnets) = lan;
    let mut out = String::new();
    let Some(interface) = interface.as_deref() else {
        // No interface known: only the subnets themselves.
        let subnets = subnets.iter().map(|cidr| lan_subnet(cidr)).collect::<io::Result<BTreeSet<_>>>()?;
        if !subnets.is_empty() {
            let list = subnets.iter().cloned().collect::<Vec<_>>().join(", ");
            out.push_str(&format!("block drop out quick inet proto {{ tcp udp }} to {{ {list} }} port 53 no state\n"));
            out.push_str(&format!("pass out quick inet from any to {{ {list} }} no state\n"));
        }
        out.push_str(LAN_DISCOVERY_ANY);
        return Ok(out);
    };
    let valid = !interface.is_empty()
        && interface.len() <= 16
        && interface.starts_with(|c: char| c.is_ascii_lowercase())
        && interface.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        && interface.ends_with(|c: char| c.is_ascii_digit())
        && !interface.starts_with("utun")
        && !interface.starts_with("lo");
    if !valid {
        return Err(io::Error::other(format!("invalid Kill Switch uplink interface {interface:?}")));
    }
    out.push_str(&format!(
        "block drop out quick on {interface} proto {{ tcp udp }} to ({interface}:network) port 53 no state\n"
    ));
    out.push_str(&format!("pass out quick on {interface} from any to ({interface}:network) no state\n"));
    out.push_str(&format!("pass out quick on {interface} inet from any to ({interface}:broadcast) no state\n"));
    out.push_str(&format!(
        "pass out quick on {interface} inet from any to {{ 169.254.0.0/16, 224.0.0.0/24, 239.255.255.250, 255.255.255.255 }} no state\n"
    ));
    out.push_str(&format!("pass out quick on {interface} inet6 from any to {{ fe80::/10, ff02::/16 }} no state\n"));
    out.push_str(&vm_bridge_rules(interface));
    Ok(out)
}

/// Host-side interfaces of local virtual machines and the Thunderbolt bridge:
/// tart, UTM, Docker Desktop and other Virtualization.framework VMs
/// (bridge100+), VMware Fusion (vmnet), Parallels (vnic). PF takes rules for
/// an interface that does not exist yet, and `(if:network)` follows it once
/// it appears, so a VM started after the Kill Switch is reachable too.
const VM_BRIDGES: [&str; 13] = [
    "bridge0", "bridge100", "bridge101", "bridge102", "bridge103",
    "vmnet1", "vmnet2", "vmnet3", "vmnet8", "vnic0", "vnic1", "vnic2", "vnic3",
];

/// Only the bridge's own subnet, as for the uplink; DNS to it stays closed.
fn vm_bridge_rules(uplink: &str) -> String {
    let mut out = String::new();
    for bridge in VM_BRIDGES.iter().filter(|bridge| **bridge != uplink) {
        out.push_str(&format!(
            "block drop out quick on {bridge} proto {{ tcp udp }} to ({bridge}:network) port 53 no state\n\
             pass out quick on {bridge} from any to ({bridge}:network) no state\n"
        ));
    }
    out
}

const LAN_DISCOVERY_ANY: &str = concat!(
    "pass out quick inet from any to { 169.254.0.0/16, 224.0.0.0/24, 239.255.255.250, 255.255.255.255 } no state\n",
    "pass out quick inet6 from any to { fe80::/10, ff02::/16 } no state\n",
);

fn rules(
    interface: &str,
    sources: &BTreeSet<String>,
    peers: &BTreeSet<SocketAddr>,
    lan: Option<&Lan>,
) -> io::Result<String> {
    if interface
        .strip_prefix("utun")
        .and_then(|n| n.parse::<u32>().ok())
        .is_none_or(|unit| format!("utun{unit}") != interface)
        || sources.is_empty()
    {
        return Err(io::Error::other(
            "invalid Kill Switch tunnel interface or source",
        ));
    }
    let mut policy = String::new();
    // A different VPN can reuse a utun unit after Xray exits.
    let subnets = sources.iter().map(|cidr| subnet(cidr)).collect::<io::Result<BTreeSet<_>>>()?;
    for net in &subnets {
        policy.push_str(&format!(
            "pass out quick on {interface} from {net} to any no state\n"
        ));
    }
    // Only root-owned transport sockets (the elevated core and its engines)
    // may reach the enumerated endpoints on physical interfaces.
    for peer in peers {
        let family = if peer.is_ipv4() { "inet" } else { "inet6" };
        policy.push_str(&format!(
            "pass out quick {family} proto {{ tcp udp }} to {} port {} user root no state\n",
            peer.ip(),
            peer.port()
        ));
    }
    // The core's own direct traffic (the RU category, rules sent direct, a
    // provider's direct routing, its direct DNS) goes anywhere: the helper
    // starts Xray with this group, and nothing else on the machine has it.
    policy.push_str(&format!(
        "pass out quick proto {{ tcp udp }} group {CORE_GID} no state\n"
    ));
    if let Some(lan) = lan {
        policy.push_str(&lan_rules(lan)?);
    }
    policy.push_str(IDLE_POLICY);
    Ok(policy)
}

/// The group Xray runs with (its user stays root, which the TUN needs). A
/// number no account or group of macOS uses: the Kill Switch lets this
/// group's sockets out, and only Xray must match it.
pub const CORE_GID: u32 = 34552;

const IDLE_POLICY: &str = concat!(
    "pass out quick on lo0 all no state\n",
    "pass out quick inet proto udp from port 68 to port 67 no state\n",
    "pass out quick inet6 proto udp from port 546 to port 547 no state\n",
    "pass out quick inet6 proto icmp6 icmp6-type { routersol neighbrsol neighbradv } no state\n",
    "block drop out quick all\n",
);

fn token(output: &str) -> io::Result<String> {
    output
        .lines()
        .filter_map(|line| line.split_once(':'))
        .find(|(name, _)| name.trim() == "Token")
        .and_then(|(_, value)| value.trim().parse::<u64>().ok())
        .map(|value| value.to_string())
        .ok_or_else(|| io::Error::other("PF did not return an enable token"))
}

/// An older helper may finish after a newer run, or after an explicit release.
pub struct Session(u32);

impl Drop for Session {
    fn drop(&mut self) {
        let close = || -> io::Result<()> {
            let mut lock = lock()?;
            let mut owner = String::new();
            lock.read_to_string(&mut owner)?;
            close_session(self.0, &owner, Path::new(STATE), &pf)?;
            // This session is over: its pid must not stay behind as the owner.
            if owner == self.0.to_string() {
                lock.set_len(0)?;
                if !Path::new(STATE).exists() {
                    let _ = std::fs::remove_file(LOCK);
                }
            }
            Ok(())
        };
        if let Err(error) = close() {
            eprintln!("uniray-helper: closing Kill Switch tunnel exceptions: {error}");
        }
    }
}

pub fn arm(path: &Path) -> io::Result<Session> {
    let (interface, sources, peers, lan): (String, BTreeSet<String>, BTreeSet<SocketAddr>, Option<Lan>) =
        serde_json::from_reader(File::open(path)?)?;
    let policy = rules(&interface, &sources, &peers, lan.as_ref())?;
    let mut lock = lock()?;
    let session = std::process::id();
    lock.set_len(0)?;
    lock.rewind()?;
    write!(lock, "{session}")?;
    install(&policy, Path::new(STATE), Path::new(MARKER), &pf)?;
    Ok(Session(session))
}

// Separating the kernel calls from the state transition also lets tests run
// a complete arm, replacement and release without touching the host firewall.
type Pf<'a> = dyn Fn(&[&str], Option<&str>) -> io::Result<String> + 'a;

fn close_session(session: u32, owner: &str, state: &Path, pf: &Pf<'_>) -> io::Result<()> {
    if owner == session.to_string() && state.try_exists()? {
        pf(&["-a", ANCHOR, "-f", "-"], Some(IDLE_POLICY))?;
    }
    Ok(())
}

/// An empty ruleset prints nothing, or only the notices older kernels add.
fn is_empty_ruleset(text: &str) -> bool {
    text.lines()
        .map(str::trim)
        .all(|line| line.is_empty() || line.starts_with("No ALTQ") || line.starts_with("ALTQ"))
}

/// The name of a plain `anchor "name" ...` line; wildcards are not plain.
fn plain_anchor(line: &str) -> Option<&str> {
    let name = line.strip_prefix("anchor \"")?.split('"').next()?;
    (!name.is_empty() && !name.contains('*')).then_some(name)
}

/// Our rules live under com.apple/*, so an earlier quick pass rule or anchor
/// with rules in it could let traffic around the Kill Switch. Tools such as
/// zapret leave an anchor behind that holds nothing: that cannot, and refusing
/// it would leave the user with a Kill Switch that never arms.
fn check_order(pf: &Pf<'_>) -> io::Result<()> {
    check_order_in(&pf(&["-sr"], None)?, pf)
}

fn check_order_in(root: &str, pf: &Pf<'_>) -> io::Result<()> {
    let decides = |line: &&str| {
        line.starts_with("anchor ")
            || (line.starts_with("pass ") && line.split_whitespace().any(|s| s == "quick"))
    };
    let first = root.lines().map(str::trim).find(decides);
    for line in root.lines().map(str::trim).filter(decides) {
        if line == "anchor \"com.apple/*\" all" || line == "anchor \"com.apple/*\"" {
            return Ok(());
        }
        let empty = plain_anchor(line).is_some_and(|name| {
            ["-sr", "-sn"]
                .iter()
                .all(|kind| matches!(pf(&["-a", name, kind], None), Ok(text) if is_empty_ruleset(&text)))
        });
        if !empty {
            return Err(io::Error::other(format!(
                "the active PF ruleset has `{line}` before the unqualified com.apple/* anchor, \
                 so it could let traffic around the Kill Switch; unload it \
                 (`sudo pfctl -f /etc/pf.conf` restores the system ruleset) or turn the Kill Switch off"
            )));
        }
    }
    Err(io::Error::other(format!(
        "the active PF ruleset does not evaluate the unqualified com.apple/* anchor (first rule: {})",
        first.unwrap_or("none")
    )))
}

fn install(policy: &str, state: &Path, marker: &Path, pf: &Pf<'_>) -> io::Result<()> {
    check_order(pf)?;
    pf(&["-n", "-a", ANCHOR, "-f", "-"], Some(policy))?;
    install_checked(policy, state, marker, pf, true)
}

/// The part of `install` after the ruleset has been checked. At boot there
/// are no states to flush and the policy is the constant, already validated
/// IDLE_POLICY, so every pfctl run saved is time the network is open.
fn install_checked(policy: &str, state: &Path, marker: &Path, pf: &Pf<'_>, flush: bool) -> io::Result<()> {
    let already_armed = state.try_exists()?;
    // Written before the rules go in, so a crash in between cannot leave
    // blocking rules that a reboot would forget.
    mark_armed(marker)?;
    if !already_armed {
        let enabled = token(&pf(&["-E"], None)?)?;
        let saved = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(state)
            .and_then(|mut file| file.write_all(enabled.as_bytes()));
        if let Err(err) = saved {
            let _ = std::fs::remove_file(marker);
            pf(&["-X", &enabled], None)?;
            return Err(err);
        }
    }
    if let Err(error) = pf(&["-a", ANCHOR, "-f", "-"], Some(policy)) {
        if !already_armed {
            release_locked(state, marker, pf)?;
        }
        return Err(error);
    }
    // Existing floating states take precedence over new filter rules. On
    // arm or tunnel replacement they must not keep a pre-VPN flow alive.
    // Flushing them is best effort: the rules are already loaded, and a
    // failure here must not leave PF enabled with a block rule and no tunnel.
    if flush {
        if let Err(error) = pf(&["-F", "states"], None) {
            eprintln!("uniray-helper: cannot flush PF states: {error}");
        }
    }
    Ok(())
}

fn mark_armed(marker: &Path) -> io::Result<()> {
    OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o644)
        .custom_flags(libc::O_NOFOLLOW)
        .open(marker)?
        .write_all(b"armed\n")
}

fn remove_marker(marker: &Path) -> io::Result<()> {
    match std::fs::remove_file(marker) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

fn release_locked(state: &Path, marker: &Path, pf: &Pf<'_>) -> io::Result<()> {
    // First, so that a release which fails halfway cannot come back at boot.
    let unmarked = remove_marker(marker);
    let enabled = match std::fs::read_to_string(state) {
        Ok(text) => text.trim().parse::<u64>().map(|value| value.to_string()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return unmarked,
        Err(e) => return Err(e),
    };
    // Every step runs even if an earlier one fails: a token left on disk
    // after the switch reads as off refuses every later connect with
    // "Disable the active Kill Switch in Settings first", and rules left in
    // the anchor keep blocking with nothing left to release them.
    let rules = pf(&["-a", ANCHOR, "-F", "rules"], None);
    // A truncated or edited token cannot be handed back to PF; PF then
    // stays enabled for it, harmlessly, with our anchor empty.
    let disable = match &enabled {
        Ok(token) => pf(&["-X", token], None).map(drop),
        Err(error) => Err(io::Error::other(format!("invalid Kill Switch token: {error}"))),
    };
    match std::fs::remove_file(state) {
        Ok(()) => (),
        Err(error) if error.kind() == io::ErrorKind::NotFound => (),
        Err(error) => return Err(error),
    }
    rules?;
    disable?;
    unmarked
}

pub fn release() -> io::Result<()> {
    let _lock = lock()?;
    release_locked(Path::new(STATE), Path::new(MARKER), &pf)?;
    // Disarmed: nobody is left whose exit the lock's owner would decide.
    // Removed under the lock; `lock_at` makes a waiter reopen the file.
    let _ = std::fs::remove_file(LOCK);
    Ok(())
}

/// The system ruleset, which com.apple.pfctl loads at boot.
const SYSTEM_RULESET: &str = "/etc/pf.conf";
const BLOCK: &str = "block drop out quick all";

/// What the daemon does on start: the token lives in /var/run and a reboot
/// clears it together with PF, so "armed marker but no token" means the
/// machine went down while the Kill Switch was on. Put the idle block back.
/// The same goes for a token that is there while our anchor has lost its
/// block (something flushed it). With the token and the block both present
/// PF still holds this boot's rules (the daemon only restarted) and they are
/// left alone. Returns whether anything was done.
///
/// If PF has no ruleset at all yet, com.apple.pfctl has not run: load the
/// system one ourselves (it is what the system is about to do, and loading
/// it does not touch what is inside our anchor) so the first attempt
/// succeeds instead of waiting for it. Any other ruleset that does not
/// evaluate com.apple/* is still refused by `install`, and the caller retries.
fn restore_locked(state: &Path, marker: &Path, pf: &Pf<'_>) -> io::Result<bool> {
    if !marker.try_exists()? {
        return Ok(false);
    }
    let blocking = state.try_exists()?
        && pf(&["-a", ANCHOR, "-sr"], None).is_ok_and(|rules| rules.lines().any(|line| line.trim() == BLOCK));
    if blocking {
        return Ok(false);
    }
    let mut root = pf(&["-sr"], None)?;
    if is_empty_ruleset(&root) {
        pf(&["-f", SYSTEM_RULESET], None)?;
        root = pf(&["-sr"], None)?;
    }
    check_order_in(&root, pf)?;
    // A token that is already there means PF holds states of this boot.
    let flush = state.try_exists()?;
    install_checked(IDLE_POLICY, state, marker, pf, flush)?;
    Ok(true)
}

pub fn stamp() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis())
}

/// Re-arms after a reboot. Runs in the background so the daemon answers the
/// app at once; every attempt takes the same lock as arm and release, and
/// looks at the marker again under it, so an explicit release always wins.
/// Retries come every 100 ms for the first seconds, since each one is only a
/// few pfctl calls. For a minute after the block is in, a watchdog checks
/// that the system's own start-up has not flushed it.
pub fn restore_after_boot() {
    clean_stale_lock();
    if !Path::new(MARKER).exists() {
        return;
    }
    std::thread::spawn(|| {
        use std::time::{Duration, Instant};
        let (start, mut restored, mut last) = (Instant::now(), None::<Instant>, String::new());
        eprintln!("uniray-helper: {} restoring the Kill Switch after boot", stamp());
        loop {
            let waited = start.elapsed();
            let watching = restored.is_some_and(|at| at.elapsed() < Duration::from_secs(60));
            if waited > Duration::from_secs(300) || (restored.is_some() && !watching) {
                break;
            }
            let attempt = lock().and_then(|_lock| restore_locked(Path::new(STATE), Path::new(MARKER), &pf));
            match attempt {
                Ok(true) => {
                    eprintln!("uniray-helper: {} the Kill Switch block is in (after {} ms)", stamp(), waited.as_millis());
                    restored.get_or_insert_with(Instant::now);
                }
                Ok(false) if !Path::new(MARKER).exists() => return,
                Ok(false) => {
                    restored.get_or_insert_with(Instant::now);
                }
                Err(error) if error.to_string() != last => {
                    eprintln!("uniray-helper: {} restoring the Kill Switch: {error}", stamp());
                    last = error.to_string();
                }
                Err(_) => {}
            }
            let pause = if waited < Duration::from_secs(10) || watching { 100 } else { 1000 };
            std::thread::sleep(Duration::from_millis(pause));
        }
        if restored.is_none() {
            eprintln!("uniray-helper: the Kill Switch could not be restored; the network is NOT blocked");
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lock_of_a_dead_session_is_stale() {
        let dead = |_: u32| false;
        let live = |_: u32| true;
        assert!(owner_is_stale("1521", &dead));
        assert!(!owner_is_stale("1521", &live));
        assert!(owner_is_stale("", &live), "an empty lock owns nothing");
        assert!(owner_is_stale("garbage", &live));
        assert!(!owner_is_stale(&std::process::id().to_string(), &pid_alive));
    }

    #[test]
    fn only_a_stale_lock_file_is_removed() {
        let path = std::env::temp_dir().join(format!("uniray-pf-lock-test-{}", std::process::id()));
        std::fs::write(&path, "1521").unwrap();
        let mut file = lock_at(&path).unwrap();
        assert!(!drop_stale_lock(&mut file, &path, &|_| true).unwrap());
        assert!(path.exists());
        file.rewind().unwrap();
        assert!(drop_stale_lock(&mut file, &path, &|_| false).unwrap());
        assert!(!path.exists());
        // The next lock makes a fresh file instead of using the removed one.
        drop(file);
        let again = lock_at(&path).unwrap();
        assert!(path.exists());
        drop(again);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn fail_closed_across_core_exit_and_reconnect_until_explicit_release() {
        use std::cell::{Cell, RefCell};
        let state = std::env::temp_dir().join(format!("uniray-pf-test-{}", std::process::id()));
        let marker = state.with_extension("armed");
        let loaded = RefCell::new(String::new());
        let enables = Cell::new(0);
        let flushes = Cell::new(0);
        let releases = Cell::new(0);
        let fail_load = Cell::new(false);
        let fake_pf = |args: &[&str], input: Option<&str>| -> io::Result<String> {
            match args {
                ["-sr"] => return Ok("anchor \"com.apple/*\" all".into()),
                ["-n", "-a", ANCHOR, "-f", "-"] => (),
                ["-E"] => {
                    enables.set(enables.get() + 1);
                    return Ok("Token : 4215".into());
                }
                ["-a", ANCHOR, "-f", "-"] if fail_load.get() => {
                    return Err(io::Error::other("load failed"))
                }
                ["-a", ANCHOR, "-f", "-"] => *loaded.borrow_mut() = input.unwrap().into(),
                ["-F", "states"] => flushes.set(flushes.get() + 1),
                ["-a", ANCHOR, "-F", "rules"] => loaded.borrow_mut().clear(),
                ["-X", "4215"] => releases.set(releases.get() + 1),
                _ => panic!("unexpected PF command {args:?}"),
            }
            Ok(String::new())
        };
        let sources = ["172.19.0.1/30".to_owned()].into();
        let first = rules("utun90", &sources, &BTreeSet::new(), None).unwrap();
        install(&first, &state, &marker, &fake_pf).unwrap();
        assert_eq!(loaded.borrow().as_str(), first);
        // A helper belonging to a previous connection cannot close this run.
        close_session(1, "2", &state, &fake_pf).unwrap();
        assert_eq!(loaded.borrow().as_str(), first);
        // A failed replacement leaves both these rules and the token intact.
        fail_load.set(true);
        let second = rules("utun91", &sources, &BTreeSet::new(), None).unwrap();
        assert!(install(&second, &state, &marker, &fake_pf).is_err());
        assert_eq!(loaded.borrow().as_str(), first);
        assert!(state.exists());
        fail_load.set(false);
        install(&second, &state, &marker, &fake_pf).unwrap();
        assert_eq!(loaded.borrow().as_str(), second);
        assert_eq!((enables.get(), flushes.get(), releases.get()), (1, 2, 0));
        close_session(2, "2", &state, &fake_pf).unwrap();
        assert_eq!(loaded.borrow().as_str(), IDLE_POLICY);
        assert!(state.exists());
        assert!(!loaded.borrow().contains("utun"));
        release_locked(&state, &marker, &fake_pf).unwrap();
        close_session(2, "2", &state, &fake_pf).unwrap();
        release_locked(&state, &marker, &fake_pf).unwrap();
        assert_eq!(releases.get(), 1);
        assert!(loaded.borrow().is_empty() && !state.exists());
        assert!(!marker.exists());
    }

    // A pfctl that records what is loaded into the anchor and hands out tokens.
    fn recording_pf<'a>(
        loaded: &'a std::cell::RefCell<String>,
        enables: &'a std::cell::Cell<u32>,
    ) -> impl Fn(&[&str], Option<&str>) -> io::Result<String> + 'a {
        move |args, input| {
            match args {
                ["-sr"] => return Ok("anchor \"com.apple/*\" all".into()),
                ["-a", ANCHOR, "-sr"] => return Ok(loaded.borrow().clone()),
                ["-n", "-a", ANCHOR, "-f", "-"] | ["-F", "states"] => (),
                ["-E"] => {
                    enables.set(enables.get() + 1);
                    return Ok("Token : 9001".into());
                }
                ["-a", ANCHOR, "-f", "-"] => *loaded.borrow_mut() = input.unwrap().into(),
                ["-a", ANCHOR, "-F", "rules"] => loaded.borrow_mut().clear(),
                ["-X", "9001"] => (),
                _ => panic!("unexpected PF command {args:?}"),
            }
            Ok(String::new())
        }
    }

    #[test]
    fn arming_leaves_a_marker_and_a_reboot_brings_the_idle_block_back() {
        use std::cell::{Cell, RefCell};
        let dir = std::env::temp_dir().join(format!("uniray-pf-boot-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (state, marker) = (dir.join("pf-token"), dir.join("armed"));
        let (loaded, enables) = (RefCell::new(String::new()), Cell::new(0));
        let pf = recording_pf(&loaded, &enables);
        let sources = ["172.19.0.1/30".to_owned()].into();
        let tunnel = rules("utun90", &sources, &BTreeSet::new(), None).unwrap();
        install(&tunnel, &state, &marker, &pf).unwrap();
        assert!(marker.exists() && state.exists());
        // The daemon restarting alone (token still there) leaves the tunnel rules.
        assert!(!restore_locked(&state, &marker, &pf).unwrap());
        assert_eq!(loaded.borrow().as_str(), tunnel);
        // A reboot clears /var/run and PF, but not the marker.
        std::fs::remove_file(&state).unwrap();
        loaded.borrow_mut().clear();
        assert!(restore_locked(&state, &marker, &pf).unwrap());
        assert_eq!(loaded.borrow().as_str(), IDLE_POLICY);
        assert!(state.exists() && marker.exists());
        // Another reboot after the idle block: still blocked.
        std::fs::remove_file(&state).unwrap();
        loaded.borrow_mut().clear();
        assert!(restore_locked(&state, &marker, &pf).unwrap());
        assert_eq!(loaded.borrow().as_str(), IDLE_POLICY);
        // An explicit release forgets the marker, so the next boot is open.
        release_locked(&state, &marker, &pf).unwrap();
        assert!(!marker.exists() && !state.exists() && loaded.borrow().is_empty());
        assert!(!restore_locked(&state, &marker, &pf).unwrap());
        assert!(loaded.borrow().is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_boot_without_a_marker_blocks_nothing() {
        use std::cell::{Cell, RefCell};
        let dir = std::env::temp_dir().join(format!("uniray-pf-open-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (loaded, enables) = (RefCell::new(String::new()), Cell::new(0));
        let pf = recording_pf(&loaded, &enables);
        assert!(!restore_locked(&dir.join("pf-token"), &dir.join("armed"), &pf).unwrap());
        assert_eq!(enables.get(), 0);
        assert!(loaded.borrow().is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_damaged_marker_still_means_armed_and_release_still_clears_it() {
        use std::cell::{Cell, RefCell};
        let dir = std::env::temp_dir().join(format!("uniray-pf-damaged-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (state, marker) = (dir.join("pf-token"), dir.join("armed"));
        std::fs::write(&marker, [0xff, 0x00, 0xfe]).unwrap();
        let (loaded, enables) = (RefCell::new(String::new()), Cell::new(0));
        let pf = recording_pf(&loaded, &enables);
        assert!(restore_locked(&state, &marker, &pf).unwrap());
        assert_eq!(loaded.borrow().as_str(), IDLE_POLICY);
        // The way out is the same as ever.
        release_locked(&state, &marker, &pf).unwrap();
        assert!(!marker.exists() && !state.exists() && loaded.borrow().is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_failed_restore_reports_and_keeps_the_marker_for_the_retry() {
        let dir = std::env::temp_dir().join(format!("uniray-pf-retry-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (state, marker) = (dir.join("pf-token"), dir.join("armed"));
        std::fs::write(&marker, "armed\n").unwrap();
        // PF stays without a ruleset even after loading the system one.
        let early = |args: &[&str], _: Option<&str>| match args {
            ["-sr"] => Ok(String::new()),
            ["-f", SYSTEM_RULESET] => Ok(String::new()),
            _ => panic!("unexpected PF command {args:?}"),
        };
        assert!(restore_locked(&state, &marker, &early).is_err());
        assert!(marker.exists() && !state.exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn an_empty_pf_gets_the_system_ruleset_first_so_the_first_attempt_succeeds() {
        use std::cell::{Cell, RefCell};
        let dir = std::env::temp_dir().join(format!("uniray-pf-early-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (state, marker) = (dir.join("pf-token"), dir.join("armed"));
        std::fs::write(&marker, "armed\n").unwrap();
        let (system, loaded) = (Cell::new(false), RefCell::new(String::new()));
        let pf = |args: &[&str], input: Option<&str>| -> io::Result<String> {
            match args {
                ["-sr"] if system.get() => return Ok("anchor \"com.apple/*\" all".into()),
                ["-sr"] => return Ok("No ALTQ support in kernel\n".into()),
                ["-f", SYSTEM_RULESET] => system.set(true),
                ["-a", ANCHOR, "-sr"] => return Ok(loaded.borrow().clone()),
                ["-n", "-a", ANCHOR, "-f", "-"] | ["-F", "states"] => (),
                ["-E"] => return Ok("Token : 5".into()),
                ["-a", ANCHOR, "-f", "-"] => *loaded.borrow_mut() = input.unwrap().into(),
                _ => panic!("unexpected PF command {args:?}"),
            }
            Ok(String::new())
        };
        assert!(restore_locked(&state, &marker, &pf).unwrap());
        assert!(system.get());
        assert_eq!(loaded.borrow().as_str(), IDLE_POLICY);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_foreign_ruleset_is_not_replaced_by_the_system_one() {
        let dir = std::env::temp_dir().join(format!("uniray-pf-foreign-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (state, marker) = (dir.join("pf-token"), dir.join("armed"));
        std::fs::write(&marker, "armed\n").unwrap();
        let pf = |args: &[&str], _: Option<&str>| match args {
            ["-sr"] => Ok("pass out quick on lo0 all\n".into()),
            ["-a", _, "-sr" | "-sn"] => Ok(String::new()),
            _ => panic!("unexpected PF command {args:?}"),
        };
        assert!(restore_locked(&state, &marker, &pf).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_watchdog_puts_back_a_block_the_system_flushed() {
        use std::cell::{Cell, RefCell};
        let dir = std::env::temp_dir().join(format!("uniray-pf-watch-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (state, marker) = (dir.join("pf-token"), dir.join("armed"));
        let (loaded, enables) = (RefCell::new(String::new()), Cell::new(0));
        let pf = recording_pf(&loaded, &enables);
        assert!(restore_locked(&state, &marker, &pf).is_ok());
        std::fs::write(&marker, "armed\n").unwrap();
        assert!(restore_locked(&state, &marker, &pf).unwrap());
        // Nothing to do while the block holds.
        assert!(!restore_locked(&state, &marker, &pf).unwrap());
        // com.apple.pfctl flushes the anchor while the token stays.
        loaded.borrow_mut().clear();
        assert!(restore_locked(&state, &marker, &pf).unwrap());
        assert_eq!(loaded.borrow().as_str(), IDLE_POLICY);
        assert_eq!(enables.get(), 1);
        // Released meanwhile: the watchdog does nothing.
        release_locked(&state, &marker, &pf).unwrap();
        assert!(!restore_locked(&state, &marker, &pf).unwrap());
        assert!(loaded.borrow().is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }

    // A fake `pfctl` that answers `-sr` for the main ruleset and `-a NAME -sr/-sn`
    // for anchors, from a table of (name, rules).
    fn order(root: &str, anchors: &[(&str, &str)]) -> io::Result<()> {
        let fake = |args: &[&str], _: Option<&str>| -> io::Result<String> {
            match args {
                ["-sr"] => Ok(root.into()),
                ["-a", name, "-sr" | "-sn"] => match anchors.iter().find(|(n, _)| n == name) {
                    Some((_, rules)) => Ok((*rules).into()),
                    None => Err(io::Error::other("no such anchor")),
                },
                _ => panic!("unexpected PF command {args:?}"),
            }
        };
        check_order(&fake)
    }

    #[test]
    fn empty_foreign_anchor_does_not_block_the_kill_switch() {
        // What a Mac showed after zapret had stopped: its anchor holds nothing.
        let root = "No ALTQ support in kernel\nALTQ related functions disabled\n\
                    scrub-anchor \"com.apple/*\" all fragment reassemble\n\
                    anchor \"zapret\" all\nanchor \"com.apple/*\" all";
        let empty = "No ALTQ support in kernel\nALTQ related functions disabled\n";
        order(root, &[("zapret", empty)]).unwrap();
        order(root, &[("zapret", "")]).unwrap();
        order("anchor \"com.apple/*\" all", &[]).unwrap();
        order("anchor \"com.apple/*\"", &[]).unwrap();
    }

    #[test]
    fn foreign_rules_before_com_apple_refuse_and_name_the_rule() {
        let root = "anchor \"zapret\" all\nanchor \"com.apple/*\" all";
        // A rule inside the anchor, or a nested anchor, makes it unsafe.
        for inside in ["pass out quick all", "anchor \"deeper\" all"] {
            let err = order(root, &[("zapret", inside)]).unwrap_err().to_string();
            assert!(err.contains("anchor \"zapret\" all") && err.contains("Kill Switch"), "{err}");
        }
        // The anchor cannot be read: not proven empty.
        assert!(order(root, &[]).is_err());
        // The translation ruleset is checked too.
        let fake = |args: &[&str], _: Option<&str>| -> io::Result<String> {
            Ok(match args {
                ["-sr"] => root.into(),
                ["-a", _, "-sr"] => String::new(),
                ["-a", _, "-sn"] => "rdr pass on lo0 all -> 127.0.0.1".into(),
                _ => panic!("unexpected PF command {args:?}"),
            })
        };
        assert!(check_order(&fake).is_err());
        // A quick pass rule ahead of com.apple/* always refuses.
        let err = order("pass out quick on lo0 all\nanchor \"com.apple/*\" all", &[])
            .unwrap_err()
            .to_string();
        assert!(err.contains("pass out quick on lo0 all"), "{err}");
        // Wildcards cannot be inspected by name, and a ruleset without our anchor refuses.
        assert!(order("anchor \"foo/*\" all\nanchor \"com.apple/*\" all", &[("foo/*", "")]).is_err());
        assert!(order("anchor \"zapret\" all", &[("zapret", "")]).is_err());
        assert!(order("", &[]).is_err());
    }

    #[test]
    fn tunnel_subnet_covers_the_interface_address_not_just_the_gateway() {
        // What a Mac showed: Xray's gateway is 172.19.0.1/30, the interface
        // itself is 172.19.0.2, and that is the source of all tunnel traffic.
        assert_eq!(subnet("172.19.0.1/30").unwrap(), "172.19.0.0/30");
        assert_eq!(subnet("fdfe:dcba:9876::1/126").unwrap(), "fdfe:dcba:9876::/126");
        let net: Ipv4Addr = "172.19.0.0".parse().unwrap();
        let own: Ipv4Addr = "172.19.0.2".parse().unwrap();
        assert_eq!(u32::from(own) & (u32::MAX << 2), u32::from(net));
        // Nothing else reaches PF: no bare address, no wide prefix, no syntax.
        for bad in [
            "172.19.0.1", "172.19.0.1/0", "172.19.0.1/8", "172.19.0.1/33", "fdfe::1/32",
            "x/30", "172.19.0.1/ 30", "172.19.0.1/30\npass out all", "172.19.0.1 any/30",
        ] {
            assert!(subnet(bad).is_err(), "{bad:?}");
        }
        assert!(rules("utun93", &["172.19.0.1".to_owned()].into(), &BTreeSet::new(), None).is_err());
    }

    #[test]
    fn macos_parser_accepts_dual_stack_policy_and_rejects_foreign_interfaces() {
        let peers = [
            "192.0.2.4:443".parse().unwrap(),
            "[2001:db8::1]:1194".parse().unwrap(),
        ]
        .into();
        let sources = ["172.19.0.1/30".to_owned(), "fdfe:dcba:9876::1/126".to_owned()].into();
        let text = rules("utun92", &sources, &peers, None).unwrap();
        assert!(text.contains("pass out quick on utun92 from 172.19.0.0/30 to any no state"));
        assert!(text.contains("pass out quick on utun92 from fdfe:dcba:9876::/126 to any no state"));
        assert!(text.contains("to 192.0.2.4 port 443 user root"));
        assert!(text.contains("inet6 proto { tcp udp } to 2001:db8::1 port 1194 user root"));
        // The core's direct traffic passes before the final block.
        let core = text.find(&format!("pass out quick proto {{ tcp udp }} group {CORE_GID} no state\n")).unwrap();
        assert!(core < text.find("block drop out quick all").unwrap());
        assert!(text.ends_with("block drop out quick all\n"));
        for invalid in ["en0", "utun", "utun1\npass out all"] {
            assert!(rules(invalid, &sources, &peers, None).is_err());
        }
        pf(&["-n", "-a", ANCHOR, "-f", "-"], Some(&text)).unwrap();
    }

    #[test]
    fn local_network_rules_follow_the_interface_and_open_nothing_wholesale() {
        let sources = ["172.19.0.1/30".to_owned()].into();
        let lan: Lan = (Some("en0".into()), ["192.168.119.0/24".to_owned()].into());
        let text = rules("utun92", &sources, &BTreeSet::new(), Some(&lan)).unwrap();
        for line in [
            "pass out quick on en0 from any to (en0:network) no state\n",
            "pass out quick on en0 inet from any to (en0:broadcast) no state\n",
            "block drop out quick on en0 proto { tcp udp } to (en0:network) port 53 no state\n",
        ] {
            assert!(text.contains(line), "{line}");
        }
        assert!(text.contains("169.254.0.0/16") && text.contains("239.255.255.250") && text.contains("ff02::/16"));
        // Before the final block, after the core's rule, DNS block before the pass.
        let block = text.find("block drop out quick all").unwrap();
        let pass = text.find("pass out quick on en0 from any to (en0:network)").unwrap();
        assert!(text.find("block drop out quick on en0").unwrap() < pass && pass < block);
        // No RFC1918 range is opened as such; the physical subnet is not listed either.
        for wide in ["10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16"] {
            assert!(!text.contains(wide), "{wide}");
        }
        assert!(rules("utun92", &sources, &BTreeSet::new(), None).unwrap().find("en0").is_none());
        // Local VMs' bridges are open to their own subnet only.
        assert!(text.contains("pass out quick on bridge100 from any to (bridge100:network) no state\n"));
        assert!(text.contains("pass out quick on vmnet8 from any to (vmnet8:network) no state\n"));
        assert!(text.find("block drop out quick on bridge100").unwrap() < text.find("pass out quick on bridge100").unwrap());
        assert!(!rules("utun92", &sources, &BTreeSet::new(), None).unwrap().contains("bridge100"));
        // Subnets alone (no interface), and strict validation of both.
        let fixed: Lan = (None, ["192.168.119.0/24".to_owned()].into());
        let text = rules("utun92", &sources, &BTreeSet::new(), Some(&fixed)).unwrap();
        assert!(text.contains("pass out quick inet from any to { 192.168.119.0/24 } no state"));
        for bad in ["utun5", "lo0", "en0 any", "en0\npass out all", "", "EN0", "en"] {
            let lan: Lan = (Some(bad.into()), BTreeSet::new());
            assert!(rules("utun92", &sources, &BTreeSet::new(), Some(&lan)).is_err(), "{bad:?}");
        }
        for bad in ["10.0.0.0/8", "0.0.0.0/0", "192.168.1.1", "192.168.1.0/31", "fd00::/8", "x/24"] {
            let lan: Lan = (None, [bad.to_owned()].into());
            assert!(rules("utun92", &sources, &BTreeSet::new(), Some(&lan)).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn local_network_rules_parse_in_pf() {
        let sources = ["172.19.0.1/30".to_owned()].into();
        for lan in [
            (Some("lo0".to_owned()), BTreeSet::new()),
            (Some("en0".to_owned()), BTreeSet::new()),
            (None, ["192.168.119.0/24".to_owned()].into()),
        ] {
            let Ok(text) = rules("utun92", &sources, &BTreeSet::new(), Some(&lan)) else { continue };
            pf(&["-n", "-a", ANCHOR, "-f", "-"], Some(&text)).unwrap();
        }
    }
}
