//! The alpha's own PF anchor. It stays installed if the core, helper or GUI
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

const ANCHOR: &str = "com.apple/000.UniRayAlpha";
const STATE: &str = "/var/run/dev.uniray.fork.pf-token";
const LOCK: &str = "/var/run/dev.uniray.fork.pf-lock";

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

fn lock() -> io::Result<File> {
    let file = OpenOptions::new()
        .create(true)
        .read(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(LOCK)?;
    // SAFETY: the owned descriptor stays open for the lifetime of this lock.
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(file)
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

fn rules(
    interface: &str,
    sources: &BTreeSet<String>,
    peers: &BTreeSet<SocketAddr>,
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
    policy.push_str(IDLE_POLICY);
    Ok(policy)
}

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
            close_session(self.0, &owner, Path::new(STATE), &pf)
        };
        if let Err(error) = close() {
            eprintln!("uniray-helper: closing Kill Switch tunnel exceptions: {error}");
        }
    }
}

pub fn arm(path: &Path) -> io::Result<Session> {
    let (interface, sources, peers): (String, BTreeSet<String>, BTreeSet<SocketAddr>) =
        serde_json::from_reader(File::open(path)?)?;
    let policy = rules(&interface, &sources, &peers)?;
    let mut lock = lock()?;
    let session = std::process::id();
    lock.set_len(0)?;
    lock.rewind()?;
    write!(lock, "{session}")?;
    install(&policy, Path::new(STATE), &pf)?;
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
    let root = pf(&["-sr"], None)?;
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

fn install(policy: &str, state: &Path, pf: &Pf<'_>) -> io::Result<()> {
    check_order(pf)?;
    pf(&["-n", "-a", ANCHOR, "-f", "-"], Some(policy))?;
    let already_armed = state.try_exists()?;
    if !already_armed {
        let enabled = token(&pf(&["-E"], None)?)?;
        let saved = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(state)
            .and_then(|mut file| file.write_all(enabled.as_bytes()));
        if let Err(err) = saved {
            pf(&["-X", &enabled], None)?;
            return Err(err);
        }
    }
    if let Err(error) = pf(&["-a", ANCHOR, "-f", "-"], Some(policy)) {
        if !already_armed {
            release_locked(state, pf)?;
        }
        return Err(error);
    }
    // Existing floating states take precedence over new filter rules. On
    // arm or tunnel replacement they must not keep a pre-VPN flow alive.
    // Flushing them is best effort: the rules are already loaded, and a
    // failure here must not leave PF enabled with a block rule and no tunnel.
    if let Err(error) = pf(&["-F", "states"], None) {
        eprintln!("uniray-helper: cannot flush PF states: {error}");
    }
    Ok(())
}

fn release_locked(state: &Path, pf: &Pf<'_>) -> io::Result<()> {
    let enabled = match std::fs::read_to_string(state) {
        Ok(text) => text.trim().parse::<u64>().map(|value| value.to_string()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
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
    Ok(())
}

pub fn release() -> io::Result<()> {
    let _lock = lock()?;
    release_locked(Path::new(STATE), &pf)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fail_closed_across_core_exit_and_reconnect_until_explicit_release() {
        use std::cell::{Cell, RefCell};
        let state = std::env::temp_dir().join(format!("uniray-pf-test-{}", std::process::id()));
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
        let first = rules("utun90", &sources, &BTreeSet::new()).unwrap();
        install(&first, &state, &fake_pf).unwrap();
        assert_eq!(loaded.borrow().as_str(), first);
        // A helper belonging to a previous connection cannot close this run.
        close_session(1, "2", &state, &fake_pf).unwrap();
        assert_eq!(loaded.borrow().as_str(), first);
        // A failed replacement leaves both these rules and the token intact.
        fail_load.set(true);
        let second = rules("utun91", &sources, &BTreeSet::new()).unwrap();
        assert!(install(&second, &state, &fake_pf).is_err());
        assert_eq!(loaded.borrow().as_str(), first);
        assert!(state.exists());
        fail_load.set(false);
        install(&second, &state, &fake_pf).unwrap();
        assert_eq!(loaded.borrow().as_str(), second);
        assert_eq!((enables.get(), flushes.get(), releases.get()), (1, 2, 0));
        close_session(2, "2", &state, &fake_pf).unwrap();
        assert_eq!(loaded.borrow().as_str(), IDLE_POLICY);
        assert!(state.exists());
        assert!(!loaded.borrow().contains("utun"));
        release_locked(&state, &fake_pf).unwrap();
        close_session(2, "2", &state, &fake_pf).unwrap();
        release_locked(&state, &fake_pf).unwrap();
        assert_eq!(releases.get(), 1);
        assert!(loaded.borrow().is_empty() && !state.exists());
    }

    #[test]
    fn a_failed_state_flush_keeps_the_rules_loaded() {
        let dir = std::env::temp_dir().join(format!("uniray-pf-states-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let state = dir.join("pf-token");
        let pf = |args: &[&str], _: Option<&str>| -> io::Result<String> {
            match args {
                ["-sr"] => Ok("anchor \"com.apple/*\" all".into()),
                ["-n", "-a", ANCHOR, "-f", "-"] => Ok(String::new()),
                ["-E"] => Ok("Token : 77".into()),
                ["-a", ANCHOR, "-f", "-"] => Ok(String::new()),
                ["-F", "states"] => Err(io::Error::other("flush failed")),
                _ => panic!("unexpected PF command {args:?}"),
            }
        };
        install(IDLE_POLICY, &state, &pf).unwrap();
        assert!(state.exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn release_clears_the_token_even_when_pf_rejects_it() {
        let dir = std::env::temp_dir().join(format!("uniray-pf-release-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let state = dir.join("pf-token");
        std::fs::write(&state, "4215").unwrap();
        let pf = |args: &[&str], _: Option<&str>| -> io::Result<String> {
            match args {
                ["-a", ANCHOR, "-F", "rules"] => Ok(String::new()),
                ["-X", "4215"] => Err(io::Error::other("pfctl: token invalid")),
                _ => panic!("unexpected PF command {args:?}"),
            }
        };
        let err = release_locked(&state, &pf).unwrap_err().to_string();
        assert!(err.contains("token invalid"), "{err}");
        // The switch reads as off only when the token is gone: keeping it
        // would refuse every later connect.
        assert!(!state.exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn release_drops_a_corrupt_token_instead_of_staying_armed() {
        let dir = std::env::temp_dir().join(format!("uniray-pf-corrupt-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let state = dir.join("pf-token");
        std::fs::write(&state, "not-a-token").unwrap();
        let flushed = std::cell::Cell::new(false);
        let pf = |args: &[&str], _: Option<&str>| -> io::Result<String> {
            match args {
                // The anchor's block rules go even without a usable token:
                // otherwise they would cut the network with nothing left
                // to release them.
                ["-a", ANCHOR, "-F", "rules"] => {
                    flushed.set(true);
                    Ok(String::new())
                }
                _ => panic!("unexpected PF command {args:?}"),
            }
        };
        let err = release_locked(&state, &pf).unwrap_err().to_string();
        assert!(err.contains("invalid Kill Switch token"), "{err}");
        assert!(flushed.get());
        assert!(!state.exists());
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
        assert!(rules("utun93", &["172.19.0.1".to_owned()].into(), &BTreeSet::new()).is_err());
    }

    #[test]
    fn macos_parser_accepts_dual_stack_policy_and_rejects_foreign_interfaces() {
        let peers = [
            "192.0.2.4:443".parse().unwrap(),
            "[2001:db8::1]:1194".parse().unwrap(),
        ]
        .into();
        let sources = ["172.19.0.1/30".to_owned(), "fdfe:dcba:9876::1/126".to_owned()].into();
        let text = rules("utun92", &sources, &peers).unwrap();
        assert!(text.contains("pass out quick on utun92 from 172.19.0.0/30 to any no state"));
        assert!(text.contains("pass out quick on utun92 from fdfe:dcba:9876::/126 to any no state"));
        assert!(text.contains("to 192.0.2.4 port 443 user root"));
        assert!(text.contains("inet6 proto { tcp udp } to 2001:db8::1 port 1194 user root"));
        assert!(text.ends_with("block drop out quick all\n"));
        for invalid in ["en0", "utun", "utun1\npass out all"] {
            assert!(rules(invalid, &sources, &peers).is_err());
        }
        pf(&["-n", "-a", ANCHOR, "-f", "-"], Some(&text)).unwrap();
    }
}
