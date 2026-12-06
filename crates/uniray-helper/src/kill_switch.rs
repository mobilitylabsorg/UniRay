//! The alpha's own PF anchor. It stays installed if the core, helper or GUI
//! exits. Only the explicit release action removes it. PF enable references
//! and states are kernel-wide, so acquire one reference and release only ours.

use std::collections::BTreeSet;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, Write};
use std::net::{IpAddr, SocketAddr};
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

fn rules(
    interface: &str,
    sources: &BTreeSet<IpAddr>,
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
    for ip in sources {
        policy.push_str(&format!(
            "pass out quick on {interface} from {ip} to any no state\n"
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
    let (interface, sources, peers): (String, BTreeSet<IpAddr>, BTreeSet<SocketAddr>) =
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

fn install(policy: &str, state: &Path, pf: &Pf<'_>) -> io::Result<()> {
    let root = pf(&["-sr"], None)?;
    let mut lines = root.lines().map(str::trim);
    let anchor = lines.find(|line| {
        line.starts_with("anchor ")
            || (line.starts_with("pass ") && line.split_whitespace().any(|s| s == "quick"))
    });
    if anchor != Some("anchor \"com.apple/*\" all") && anchor != Some("anchor \"com.apple/*\"") {
        return Err(io::Error::other("the active PF ruleset must evaluate the unqualified com.apple/* anchor before other anchors or quick pass rules"));
    }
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
    pf(&["-F", "states"], None)?;
    Ok(())
}

fn release_locked(state: &Path, pf: &Pf<'_>) -> io::Result<()> {
    let enabled = match std::fs::read_to_string(state) {
        Ok(text) => text
            .trim()
            .parse::<u64>()
            .map_err(io::Error::other)?
            .to_string(),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    pf(&["-a", ANCHOR, "-F", "rules"], None)?;
    pf(&["-X", &enabled], None)?;
    std::fs::remove_file(state)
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
        let sources = ["172.19.0.1".parse().unwrap()].into();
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
    fn macos_parser_accepts_dual_stack_policy_and_rejects_foreign_interfaces() {
        let peers = [
            "192.0.2.4:443".parse().unwrap(),
            "[2001:db8::1]:1194".parse().unwrap(),
        ]
        .into();
        let sources = [
            "172.19.0.1".parse().unwrap(),
            "fdfe:dcba:9876::1".parse().unwrap(),
        ]
        .into();
        let text = rules("utun92", &sources, &peers).unwrap();
        assert!(text.contains("to 192.0.2.4 port 443 user root"));
        assert!(text.contains("inet6 proto { tcp udp } to 2001:db8::1 port 1194 user root"));
        assert!(text.ends_with("block drop out quick all\n"));
        for invalid in ["en0", "utun", "utun1\npass out all"] {
            assert!(rules(invalid, &sources, &peers).is_err());
        }
        pf(&["-n", "-a", ANCHOR, "-f", "-"], Some(&text)).unwrap();
    }
}
