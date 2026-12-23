//! Privileged supervisor for TUN mode.
//!
//! Creating a TUN interface and installing routes needs root, and the GUI must
//! not run as root. The GUI starts this helper elevated (`pkexec` on Linux)
//! and keeps a pipe to its stdin:
//!
//! ```text
//! uniray-helper <xray> <config.json> <asset dir>
//! ```
//!
//! The helper runs Xray and stops it when the pipe closes - whether the GUI
//! asked for it or died - or on SIGTERM/SIGINT. Xray's output is inherited,
//! so the GUI reads the core's log from the helper's stdout.
//!
//! On Windows the GUI starts the worker through UAC. On macOS a launchd
//! service starts and supervises the worker for an authenticated GUI:
//!
//! ```text
//! uniray-helper <xray> <config.json> <asset dir> <GUI pid> <stop file> <log file>
//! ```
//!
//! The worker logs to the supplied file, or inherits the service's log
//! descriptor when the argument is "-". It stops on service disconnect,
//! GUI exit, or the stop file.
//!
//! For a server Xray cannot run (WireGuard, AmneziaWG) the arguments end with
//! `--engine <uniray-engine> <mode> <engine config>`, once more for the
//! corporate network. The helper then starts the engines before Xray, as root
//! too - an engine only serves the process it is told is Xray, and checking
//! another root process needs root - tells them Xray's pid over their stdin,
//! and stops them after Xray. An engine exiting ends the run like Xray exiting
//! does.

// Started hidden through UAC on Windows: no console window.
#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(target_os = "macos")]
mod kill_switch;
#[cfg(any(windows, test))]
mod kill_switch_windows;

#[cfg(target_os = "macos")]
mod macos_broker;
#[cfg(target_os = "macos")]
mod macos_identity;
#[cfg(target_os = "macos")]
mod macos_payload;
#[cfg(target_os = "macos")]
mod macos_protocol;

#[cfg(any(target_os = "macos", windows, test))]
mod dns_probe;
#[cfg(any(target_os = "macos", windows))]
mod tcp_rtt;
#[cfg(any(target_os = "macos", windows, test))]
#[cfg_attr(not(test), allow(dead_code))] // The app reads the lines, the helper writes them.
mod tun_failure;

#[cfg(unix)]
fn main() -> std::process::ExitCode {
    unix::run()
}

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    windows::run()
}

#[cfg(not(any(unix, windows)))]
fn main() -> std::process::ExitCode {
    eprintln!("uniray-helper: this platform is not supported");
    std::process::ExitCode::FAILURE
}

/// Splits off the trailing `--engine <binary> <mode> <config>` groups.
#[cfg(any(unix, windows))]
fn split_engines(args: &[std::ffi::OsString]) -> (&[std::ffi::OsString], Vec<&[std::ffi::OsString]>) {
    let mut end = args.len();
    let mut engines = Vec::new();
    while let Some(at) = end.checked_sub(4).filter(|at| args[*at] == "--engine") {
        engines.insert(0, &args[at + 1..end]);
        end = at;
    }
    (&args[..end], engines)
}

/// Starts the engine, its stdin a pipe that the helper holds: the engine
/// exits when it closes.
#[cfg(any(unix, windows))]
fn engine_command(engine: &[std::ffi::OsString]) -> std::process::Command {
    let mut command = std::process::Command::new(&engine[0]);
    command.arg(&engine[1]).arg("--config").arg(&engine[2]).stdin(std::process::Stdio::piped());
    command
}

/// The engines, all started or, should one fail, none: those started are
/// killed.
#[cfg(any(unix, windows))]
fn spawn_all(spawns: impl Iterator<Item = std::io::Result<std::process::Child>>) -> std::io::Result<Vec<std::process::Child>> {
    let mut started = Vec::new();
    for spawned in spawns {
        match spawned {
            Ok(child) => started.push(child),
            Err(err) => {
                for mut child in started {
                    let _ = child.kill();
                    let _ = child.wait();
                }
                return Err(err);
            }
        }
    }
    Ok(started)
}

/// Tells the engine which process is Xray.
#[cfg(any(unix, windows))]
fn register_peer(engine: &mut std::process::Child, xray: &std::process::Child) {
    use std::io::Write;
    if let Some(stdin) = engine.stdin.as_mut() {
        let _ = writeln!(stdin, "peer {}", xray.id());
    }
}

#[cfg(unix)]
mod unix {
    use std::ffi::OsString;
    use std::io::Read;
    use std::path::PathBuf;
    use std::process::{Child, Command, ExitCode, Stdio};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread;
    use std::time::{Duration, Instant};

    static STOP: AtomicBool = AtomicBool::new(false);

    /// How long Xray gets to remove its interface and routes before SIGKILL.
    const GRACE: Duration = Duration::from_secs(5);
    const POLL: Duration = Duration::from_millis(100);

    extern "C" fn on_signal(_: libc::c_int) {
        STOP.store(true, Ordering::SeqCst);
    }

    /// The GUI could not keep a pipe to us (macOS): it is watched instead.
    struct Detached {
        gui: libc::pid_t,
        stop_file: PathBuf,
    }

    impl Detached {
        fn should_stop(&self) -> bool {
            // SAFETY: kill with signal 0 only checks for the process. A GUI
            // running as another user answers EPERM, which means it is there.
            let gui_alive = unsafe { libc::kill(self.gui, 0) } == 0
                || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM);
            !gui_alive || self.stop_file.exists()
        }
    }

    pub fn run() -> ExitCode {
        let args: Vec<OsString> = std::env::args_os().skip(1).collect();
        #[cfg(target_os = "macos")]
        if let [mode, uid, anchor] = args.as_slice() {
            if mode == "--service" {
                return match uid.to_string_lossy().parse() {
                    Ok(uid) => match crate::macos_broker::run(uid, &anchor.to_string_lossy()) {
                        Ok(()) => ExitCode::SUCCESS,
                        Err(err) => { eprintln!("uniray-helper: daemon: {err}"); ExitCode::FAILURE }
                    },
                    Err(_) => ExitCode::from(2),
                };
            }
        }
        #[cfg(target_os = "macos")]
        if args.len() == 1 && args[0] == "--tcp-rtt" {
            return crate::tcp_rtt::main();
        }
        #[cfg(target_os = "macos")]
        if args.len() == 1 && args[0] == "--release-kill-switch" {
            return match crate::kill_switch::release() {
                Ok(()) => ExitCode::SUCCESS,
                Err(err) => { eprintln!("uniray-helper: releasing Kill Switch: {err}"); ExitCode::FAILURE }
            };
        }
        let (args, engines) = super::split_engines(&args);
        #[cfg(target_os = "macos")]
        let (args, policy) = match args {
            [base @ .., flag, path] if flag == "--kill-switch" => (base, Some(PathBuf::from(path))),
            base => (base, None),
        };
        let (xray, config, assets, detached) = match args {
            [xray, config, assets] => (xray, config, assets, None),
            [xray, config, assets, gui, stop_file, log_file] => {
                let Ok(gui) = gui.to_string_lossy().parse::<libc::pid_t>() else {
                    eprintln!("uniray-helper: bad GUI pid");
                    return ExitCode::from(2);
                };
                if *log_file != "-" {
                    if let Err(err) = log_to(log_file) {
                        eprintln!("uniray-helper: cannot open the log file: {err}");
                        return ExitCode::FAILURE;
                    }
                }
                (xray, config, assets, Some(Detached { gui, stop_file: PathBuf::from(stop_file) }))
            }
            _ => {
                eprintln!(
                    "usage: uniray-helper <xray> <config.json> <asset dir> [<GUI pid> <stop file> <log file>] \
                     [--kill-switch <policy.json>] [--engine <engine> <mode> <config>]..."
                );
                return ExitCode::from(2);
            }
        };

        // SAFETY: the handler only stores to an atomic, which is async-signal-safe.
        unsafe {
            libc::signal(libc::SIGTERM, on_signal as *const () as libc::sighandler_t);
            libc::signal(libc::SIGINT, on_signal as *const () as libc::sighandler_t);
        }
        if detached.is_none() {
            thread::spawn(|| {
                let mut sink = [0u8; 64];
                let mut stdin = std::io::stdin();
                // Anything but more data - EOF or an error - means the GUI is gone.
                while matches!(stdin.read(&mut sink), Ok(read) if read > 0) {}
                STOP.store(true, Ordering::SeqCst);
            });
        }

        #[cfg(target_os = "macos")]
        let _kill_switch = match policy.as_deref().map(crate::kill_switch::arm).transpose() {
            Ok(session) => session,
            Err(err) => {
                eprintln!("uniray-helper: cannot arm Kill Switch: {err}");
                return ExitCode::FAILURE;
            }
        };
        let mut engines = match super::spawn_all(engines.iter().map(|engine| spawn(super::engine_command(engine)))) {
            Ok(engines) => engines,
            Err(err) => {
                eprintln!("uniray-helper: cannot start the engine: {err}");
                return ExitCode::FAILURE;
            }
        };
        #[cfg(target_os = "macos")]
        let dns_state = detached.as_ref().map(|detached| {
            let state = detached.stop_file.with_extension("dns");
            system_dns::restore(&state);
            (state, system_dns::services())
        });
        let mut command = Command::new(xray);
        command
            .arg("run")
            .arg("-c")
            .arg(config)
            .env("XRAY_LOCATION_ASSET", assets)
            .stdin(Stdio::null());
        // The Kill Switch lets this group's direct connections out.
        #[cfg(target_os = "macos")]
        std::os::unix::process::CommandExt::gid(&mut command, crate::kill_switch::CORE_GID);
        let mut child = match spawn(command) {
            Ok(child) => child,
            Err(err) => {
                eprintln!("uniray-helper: cannot start {}: {err}", xray.to_string_lossy());
                stop_engines(&mut engines);
                return ExitCode::FAILURE;
            }
        };
        for engine in &mut engines {
            super::register_peer(engine, &child);
        }
        #[cfg(target_os = "linux")]
        {
            let config = PathBuf::from(config);
            thread::spawn(move || system_dns::point_at_tunnel(&config));
        }
        #[cfg(target_os = "macos")]
        if let (Some(detached), Some((state, services))) = (&detached, &dns_state) {
            // Xray or an engine dying is not a DNS failure: the loop below reports it, and its own
            // message must not be buried under "TUN DNS startup failed".
            match system_dns::point_at_tunnel(&PathBuf::from(config), state, services, || {
                detached.should_stop()
                    || STOP.load(Ordering::SeqCst)
                    || !matches!(child.try_wait(), Ok(None))
                    || engines.iter_mut().any(|engine| !matches!(engine.try_wait(), Ok(None)))
            }) {
                Ok(true) => eprintln!("uniray-helper: TUN DNS ready"),
                Ok(false) => {}
                Err(err) => {
                    eprintln!("{}", err.line());
                    if _kill_switch.is_some() {
                        // Stopping now drops the session into its idle block. The way out is
                        // the Kill Switch toggle in Settings, or `uniray-helper --release-kill-switch` as root.
                        eprintln!("uniray-helper: the Kill Switch stays armed and blocks the network: turn it off in Settings");
                    }
                    stop(&mut child);
                    stop_engines(&mut engines);
                    system_dns::restore(state);
                    let _ = std::fs::remove_file(&detached.stop_file);
                    return ExitCode::FAILURE;
                }
            }
        }

        let code = loop {
            match child.try_wait() {
                Ok(Some(status)) => break exit_code(status.code()),
                Ok(None) => {}
                Err(err) => {
                    eprintln!("uniray-helper: waiting for xray failed: {err}");
                    break ExitCode::FAILURE;
                }
            }
            if engines.iter_mut().any(|engine| !matches!(engine.try_wait(), Ok(None))) {
                eprintln!("uniray-helper: the engine exited");
                stop(&mut child);
                break ExitCode::FAILURE;
            }
            if STOP.load(Ordering::SeqCst) || detached.as_ref().is_some_and(Detached::should_stop) {
                stop(&mut child);
                break ExitCode::SUCCESS;
            }
            thread::sleep(POLL);
        };
        stop_engines(&mut engines);
        #[cfg(target_os = "macos")]
        if let Some((state, _)) = &dns_state {
            system_dns::restore(state);
        }
        if let Some(detached) = &detached {
            let _ = std::fs::remove_file(&detached.stop_file);
        }
        code
    }

    /// Linux: the system's DNS into the tunnel. Xray's TUN routes cover every
    /// address but the local network's, whose more specific route wins, so a
    /// resolver there (the router, as systemd-resolved is told by DHCP) is asked
    /// past the tunnel: lookups leak, and names only a corporate network's DNS
    /// knows are not found. Xray sets the interface's DNS on Windows only; here
    /// systemd-resolved gets it - an address routed into the tunnel, where the
    /// DNS hijack answers - as the default route for every name. It forgets it
    /// with the interface.
    #[cfg(target_os = "linux")]
    mod system_dns {
        use std::path::Path;
        use std::process::{Command, Stdio};
        use std::thread;
        use std::time::{Duration, Instant};

        pub fn point_at_tunnel(config: &Path) {
            let Some((name, server)) = tun_dns(config) else { return };
            let deadline = Instant::now() + Duration::from_secs(15);
            let link = Path::new("/sys/class/net").join(&name);
            while !link.exists() {
                if Instant::now() > deadline {
                    eprintln!("uniray-helper: {name} did not appear; the system's DNS is left as it is");
                    return;
                }
                thread::sleep(Duration::from_millis(200));
            }
            let steps: [&[&str]; 3] = [&["dns", &name, &server], &["domain", &name, "~."], &["default-route", &name, "yes"]];
            for step in steps {
                match Command::new("resolvectl").args(step).stdin(Stdio::null()).output() {
                    Ok(output) if output.status.success() => {}
                    Ok(output) => {
                        eprintln!(
                            "uniray-helper: resolvectl {}: {}",
                            step.join(" "),
                            String::from_utf8_lossy(&output.stderr).trim()
                        );
                        return;
                    }
                    Err(err) => {
                        eprintln!("uniray-helper: no systemd-resolved to send the system's DNS into the tunnel ({err})");
                        return;
                    }
                }
            }
            eprintln!("uniray-helper: the system's DNS goes into {name}");
        }

        /// The TUN inbound's interface and its DNS address in Xray's config.
        fn tun_dns(config: &Path) -> Option<(String, String)> {
            let config: serde_json::Value = serde_json::from_slice(&std::fs::read(config).ok()?).ok()?;
            let tun = config["inbounds"].as_array()?.iter().find(|inbound| inbound["protocol"] == "tun")?;
            let name = tun["settings"]["name"].as_str()?.to_owned();
            let server = tun["settings"]["dns"].as_array()?.first()?.as_str()?.to_owned();
            Some((name, server))
        }
    }

    /// macOS: the system's DNS into the tunnel, for the same reason as on
    /// Linux (a resolver in the local network is asked past the tunnel). The
    /// enabled network services get the TUN interface's DNS address from
    /// Xray's config (routed into the tunnel, answered by the DNS hijack) with
    /// networksetup; what they had is written to `state` first and put back
    /// when the run ends. The address is a public resolver too, so should the
    /// putting back never happen, the network still resolves.
    #[cfg(target_os = "macos")]
    pub(crate) mod system_dns {
        use std::{io, net::{IpAddr, UdpSocket}, path::Path, thread};
        use std::process::{Command, Stdio};
        use std::time::{Duration, Instant};

        use crate::dns_probe;
        use crate::tun_failure::TunFailure;

        /// The same wait the Windows probe gives the tunnel.
        const CHECK_TIMEOUT: Duration = Duration::from_secs(12);

        /// Why the tunnel cannot be used, as the log line reports it.
        pub struct Failure(TunFailure, String);

        impl Failure {
            pub fn line(&self) -> String {
                self.0.line(&self.1)
            }
        }

        impl From<io::Error> for Failure {
            fn from(err: io::Error) -> Self {
                Self(TunFailure::Other, err.to_string())
            }
        }

        #[derive(Debug, PartialEq, Eq)]
        enum Wait {
            Ready,
            Halted,
            TimedOut,
        }

        /// Polls `ready` until it holds, `halted` says the run is over, or the
        /// time is up. A success that lands after the deadline still counts: a
        /// probe may block for most of a second, and failing on it would leave
        /// the Kill Switch holding the network shut for a tunnel that works.
        fn wait_ready(timeout: Duration, mut halted: impl FnMut() -> bool, mut ready: impl FnMut() -> bool) -> Wait {
            let deadline = Instant::now() + timeout;
            loop {
                if halted() {
                    return Wait::Halted;
                }
                if ready() {
                    return Wait::Ready;
                }
                if Instant::now() >= deadline {
                    return Wait::TimedOut;
                }
                thread::sleep(Duration::from_millis(125));
            }
        }

        #[cfg(test)]
        #[test]
        fn wait_ready_counts_a_late_answer_and_a_halt() {
            let slow = || {
                thread::sleep(Duration::from_millis(40));
                true
            };
            assert_eq!(wait_ready(Duration::from_millis(10), || false, slow), Wait::Ready);
            assert_eq!(wait_ready(Duration::ZERO, || false, || true), Wait::Ready);
            assert_eq!(wait_ready(Duration::ZERO, || false, || false), Wait::TimedOut);
            assert_eq!(wait_ready(Duration::from_secs(5), || true, || true), Wait::Halted);
        }

        /// Waits for the tunnel to answer DNS, then points the active services at
        /// it. `Ok(false)`: the run ended first (stopped, or Xray or an engine
        /// exited), nothing was changed, and the caller's loop reports why.
        pub fn point_at_tunnel(
            config: &Path, state: &Path, services: &[String], halted: impl FnMut() -> bool,
        ) -> Result<bool, Failure> {
            let (name, server) = tun_dns(config).ok_or_else(|| io::Error::other("missing TUN DNS configuration"))?;
            let server_ip: IpAddr = server.parse().map_err(io::Error::other)?;
            match wait_ready(CHECK_TIMEOUT, halted, || {
                interface_exists(&name) && ask(&name, server_ip, dns_probe::A, dns_probe::resolves)
            }) {
                Wait::Ready => {}
                Wait::Halted => return Ok(false),
                Wait::TimedOut => {
                    let answered = (0..2).any(|_| ask(&name, server_ip, dns_probe::TXT, dns_probe::answers));
                    return Err(Failure(TunFailure::of(answered, interface_exists(&name)), format!("no DNS answer through {name}")));
                }
            }
            if services.is_empty() {
                return Err(io::Error::other("cannot find active network service for TUN DNS").into());
            }
            let saved: Vec<_> = services.iter().map(|service| dns_servers(service).map(|servers| (service.clone(), servers)))
                .collect::<io::Result<_>>()?;
            let text = serde_json::to_vec(&saved).map_err(io::Error::from)?;
            use std::os::unix::fs::OpenOptionsExt;
            use std::io::Write;
            let mut backup = std::fs::OpenOptions::new().write(true).create_new(true)
                .mode(0o600).custom_flags(libc::O_NOFOLLOW).open(state)
                .map_err(|err| if err.kind() == io::ErrorKind::AlreadyExists {
                    io::Error::new(io::ErrorKind::AlreadyExists, format!(
                        "the saved DNS servers in {} could not be put back; check `networksetup -getdnsservers <service>`, then delete the file",
                        state.display()))
                } else {
                    err
                })?;
            backup.write_all(&text)?;
            backup.sync_all()?;
            for service in services {
                networksetup(&["-setdnsservers", service, &server])?;
            }
            eprintln!("uniray-helper: the system's DNS goes into {name} ({})", services.join(", "));
            Ok(true)
        }

        fn ask(name: &str, server: IpAddr, kind: u16, accept: fn(&[u8], &[u8]) -> bool) -> bool {
            use std::os::fd::AsRawFd;

            let probe = || -> io::Result<bool> {
                let name = std::ffi::CString::new(name)?;
                // SAFETY: the C string is valid across the call.
                let interface = unsafe { libc::if_nametoindex(name.as_ptr()) };
                if interface == 0 {
                    return Ok(false);
                }
                let (local, level, option) = if server.is_ipv4() {
                    ("0.0.0.0:0", libc::IPPROTO_IP, libc::IP_BOUND_IF)
                } else {
                    ("[::]:0", libc::IPPROTO_IPV6, libc::IPV6_BOUND_IF)
                };
                let socket = UdpSocket::bind(local)?;
                // SAFETY: the interface index lives through setsockopt.
                if unsafe {
                    libc::setsockopt(socket.as_raw_fd(), level, option, (&interface as *const u32).cast(),
                        size_of::<u32>() as libc::socklen_t)
                } != 0 {
                    return Err(io::Error::last_os_error());
                }
                socket.set_read_timeout(Some(Duration::from_millis(750)))?;
                socket.connect((server, 53))?;
                let query = dns_probe::query([0x52, 0x19], kind);
                socket.send(&query)?;
                let mut answer = [0; 512];
                let received = socket.recv(&mut answer)?;
                Ok(accept(&query, &answer[..received]))
            };
            probe().unwrap_or(false)
        }

        /// Puts back the DNS servers `state` kept, if any, and removes it.
        pub fn restore(state: &Path) {
            use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
            let file = match std::fs::OpenOptions::new().read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(state) {
                Ok(file) => file,
                Err(err) if err.kind() == io::ErrorKind::NotFound => return,
                // A link or something unreadable is not a backup this helper wrote.
                // Left in place it would fail every later start with "File exists".
                Err(err) => return discard(state, &format!("unreadable: {err}")),
            };
            if !file.metadata().is_ok_and(|meta| meta.is_file() && meta.uid() == 0) {
                return discard(state, "not a regular file owned by root");
            }
            let saved = match serde_json::from_reader::<_, Vec<(String, Vec<IpAddr>)>>(file) {
                Ok(saved) => saved,
                // The servers are changed only after the file is written and synced, so
                // a file cut short means nothing was changed and there is nothing to put back.
                Err(err) => return discard(state, &format!("incomplete: {err}")),
            };
            let mut restored = true;
            for (service, servers) in &saved {
                let servers: Vec<_> = servers.iter().map(ToString::to_string).collect();
                let mut args = vec!["-setdnsservers", service.as_str()];
                if servers.is_empty() {
                    // From DHCP, as before.
                    args.push("Empty");
                } else {
                    args.extend(servers.iter().map(String::as_str));
                }
                if let Err(err) = networksetup(&args) {
                    // An adapter that is gone (an unplugged dongle) cannot be put back and must not
                    // keep the backup, and with it every later start, stuck.
                    if !service_exists(service) {
                        eprintln!("uniray-helper: network service {service} is gone, its DNS is not restored");
                        continue;
                    }
                    eprintln!("uniray-helper: cannot restore DNS on {service}: {err}");
                    restored = false;
                }
            }
            if restored {
                let _ = std::fs::remove_file(state);
            }
        }

        fn discard(state: &Path, why: &str) {
            eprintln!("uniray-helper: dropping the saved DNS servers {}: {why}", state.display());
            let _ = std::fs::remove_file(state);
        }

        /// Unknown counts as present, so a failed listing keeps the backup for the next try.
        fn service_exists(service: &str) -> bool {
            networksetup(&["-listallnetworkservices"]).map_or(true, |list| {
                list.lines().skip(1).any(|line| line.trim_start_matches('*').trim() == service)
            })
        }

        #[cfg(test)]
        #[test]
        fn restore_drops_a_backup_it_cannot_use() {
            // Root would own the file and try networksetup for real.
            if unsafe { libc::geteuid() } == 0 {
                return;
            }
            let dir = std::env::temp_dir().join(format!("uniray-dns-test-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let owned_by_the_test = dir.join("a.dns");
            std::fs::write(&owned_by_the_test, br#"[["Wi-Fi",["1.1.1.1"]]]"#).unwrap();
            restore(&owned_by_the_test);
            assert!(!owned_by_the_test.exists());
            let link = dir.join("b.dns");
            std::os::unix::fs::symlink(&owned_by_the_test, &link).unwrap();
            restore(&link);
            assert!(std::fs::symlink_metadata(&link).is_err());
            restore(&dir.join("missing.dns"));
            let _ = std::fs::remove_dir_all(&dir);
        }

        /// Select only the services carrying the active default IPv4/IPv6 paths.
        pub fn services() -> Vec<String> {
            let output = Command::new("/usr/sbin/networksetup").arg("-listnetworkserviceorder").output();
            let Ok(output) = output else { return Vec::new() };
            if !output.status.success() {
                return Vec::new();
            }
            let devices: Vec<String> = ["-inet", "-inet6"].into_iter().filter_map(|family| {
                let result = Command::new("/sbin/route").args(["-n", "get", family, "default"]).output().ok()?;
                if !result.status.success() {
                    return None;
                }
                String::from_utf8_lossy(&result.stdout).lines().find_map(|line| {
                    line.trim().strip_prefix("interface:").map(str::trim).map(str::to_owned)
                })
            }).collect();
            active_services(&String::from_utf8_lossy(&output.stdout), &devices)
        }

        fn active_services(order: &str, devices: &[String]) -> Vec<String> {
            let mut results = Vec::new();
            let mut matched = std::collections::BTreeSet::new();
            let mut service: Option<&str> = None;
            for line in order.lines().map(str::trim) {
                if let Some(device) = line.split_once("Device: ").and_then(|(_, device)| device.strip_suffix(')')) {
                    if let Some(name) = service.take() {
                        if devices.iter().any(|active| active == device) && matched.insert(device) {
                            results.push(name.to_owned());
                        }
                    }
                } else if let Some((index, name)) = line.strip_prefix('(').and_then(|line| line.split_once(") ")) {
                    service = index.parse::<usize>().ok().map(|_| name);
                }
            }
            results
        }

        #[cfg(test)]
        #[test]
        fn network_services_follow_active_interfaces() {
            let list = "(1) Wi-Fi\n(Hardware Port: Wi-Fi, Device: en0)\n(*) Disabled\n(Hardware Port: Ethernet, Device: en1)\n(2) VPN\n(Hardware Port: VPN, Device: utun7)";
            assert_eq!(active_services(list, &["en0".into(), "en1".into()]), ["Wi-Fi"]);
        }

        fn dns_servers(service: &str) -> io::Result<Vec<String>> {
            Ok(networksetup(&["-getdnsservers", service])?
                .lines().map(str::trim)
                .filter(|line| line.parse::<IpAddr>().is_ok())
                .map(str::to_owned).collect())
        }

        fn networksetup(args: &[&str]) -> io::Result<String> {
            let output = Command::new("/usr/sbin/networksetup").args(args).stdin(Stdio::null()).output()?;
            if output.status.success() {
                Ok(String::from_utf8_lossy(&output.stdout).into_owned())
            } else {
                Err(io::Error::other(String::from_utf8_lossy(&output.stderr).trim().to_owned()))
            }
        }

        fn interface_exists(name: &str) -> bool {
            let Ok(name) = std::ffi::CString::new(name) else { return false };
            // SAFETY: a valid C string; if_nametoindex only reads it.
            unsafe { libc::if_nametoindex(name.as_ptr()) != 0 }
        }

        /// The TUN inbound's interface and its DNS address in Xray's config.
        fn tun_dns(config: &Path) -> Option<(String, String)> {
            let config: serde_json::Value = serde_json::from_slice(&std::fs::read(config).ok()?).ok()?;
            let tun = config["inbounds"].as_array()?.iter().find(|inbound| inbound["protocol"] == "tun")?;
            let name = tun["settings"]["name"].as_str()?.to_owned();
            let server = tun["settings"]["dns"].as_array()?.first()?.as_str()?.to_owned();
            Some((name, server))
        }
    }

    /// Sends our output, and so Xray's and the engine's, to `path`.
    fn log_to(path: &OsString) -> std::io::Result<()> {
        use std::os::fd::AsRawFd;
        #[cfg(target_os = "macos")]
        let log = {
            use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
            let file = std::fs::OpenOptions::new().append(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(path)?;
            let info = file.metadata()?;
            if !info.is_file() || info.uid() == 0 || info.nlink() != 1 {
                return Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "unsafe tunnel log"));
            }
            file
        };
        #[cfg(not(target_os = "macos"))]
        let log = std::fs::OpenOptions::new().create(true).append(true).open(path)?;
        for fd in [libc::STDOUT_FILENO, libc::STDERR_FILENO] {
            // SAFETY: dup2 onto the standard descriptors, from a file we hold open.
            if unsafe { libc::dup2(log.as_raw_fd(), fd) } < 0 {
                return Err(std::io::Error::last_os_error());
            }
        }
        Ok(())
    }

    fn spawn(mut command: Command) -> std::io::Result<Child> {
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::process::CommandExt;
            // SAFETY: prctl is async-signal-safe and touches no shared state.
            unsafe {
                command.pre_exec(|| {
                    // Do not let it outlive a helper that was killed outright.
                    libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
                    Ok(())
                });
            }
        }
        command.spawn()
    }

    /// Closes every engine's stdin, which makes it exit, and waits for them
    /// together: one that hangs costs the others nothing.
    fn stop_engines(engines: &mut [Child]) {
        for engine in engines.iter_mut() {
            drop(engine.stdin.take());
        }
        let deadline = Instant::now() + GRACE;
        for engine in engines.iter_mut() {
            while Instant::now() < deadline && matches!(engine.try_wait(), Ok(None)) {
                thread::sleep(POLL);
            }
            let _ = engine.kill();
            let _ = engine.wait();
        }
    }

    fn stop(child: &mut Child) {
        // SAFETY: the pid belongs to our child, which has not been reaped yet.
        unsafe {
            libc::kill(child.id() as libc::pid_t, libc::SIGTERM);
        }
        let deadline = Instant::now() + GRACE;
        while Instant::now() < deadline {
            if !matches!(child.try_wait(), Ok(None)) {
                return;
            }
            thread::sleep(POLL);
        }
        let _ = child.kill();
        let _ = child.wait();
    }

    fn exit_code(code: Option<i32>) -> ExitCode {
        match code {
            Some(0) => ExitCode::SUCCESS,
            Some(code) => ExitCode::from(u8::try_from(code).unwrap_or(1)),
            None => ExitCode::FAILURE,
        }
    }
}

#[cfg(any(windows, test))]
mod windows_tun_dns;

#[cfg(windows)]
mod windows {
    use std::ffi::OsString;
    use std::fs::File;
    use std::io::Write;
    use std::os::windows::io::AsRawHandle;
    use std::os::windows::process::CommandExt;
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command, ExitCode, Stdio};
    use std::thread;
    use std::time::{Duration, Instant};

    use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation, SetInformationJobObject,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };
    use windows_sys::Win32::System::Threading::{
        OpenProcess, WaitForSingleObject, CREATE_NO_WINDOW, PROCESS_SYNCHRONIZE,
    };

    use crate::tun_failure::TunFailure;

    const POLL: Duration = Duration::from_millis(200);
    const DNS_TIMEOUT: Duration = Duration::from_secs(12);

    pub fn run() -> ExitCode {
        let args: Vec<OsString> = std::env::args_os().skip(1).collect();
        if args.len() == 1 && args[0] == "--tcp-rtt" {
            return crate::tcp_rtt::main();
        }
        if args.len() == 1 && args[0] == "--release-kill-switch" {
            return match crate::kill_switch_windows::release() {
                Ok(()) => ExitCode::SUCCESS,
                Err(err) => {
                    crate::kill_switch_windows::log_error(&format!("release: {err}"));
                    ExitCode::FAILURE
                }
            };
        }
        let (args, engines) = super::split_engines(&args);
        let (args, policy) = match args {
            [base @ .., flag, path] if flag == "--kill-switch" => (base, Some(PathBuf::from(path))),
            base => (base, None),
        };
        let [xray, config, assets, gui_pid, stop_file, log_file] = args else {
            eprintln!(
                "usage: uniray-helper <xray> <config.json> <asset dir> <GUI pid> <stop file> <log file> \
                 [--kill-switch <policy.json>] [--engine <engine> <mode> <config>]..."
            );
            return ExitCode::from(2);
        };
        let stop_file = PathBuf::from(stop_file);
        let Ok(gui_pid) = gui_pid.to_string_lossy().parse::<u32>() else {
            eprintln!("uniray-helper: bad GUI pid");
            return ExitCode::from(2);
        };
        let output = match File::create(log_file) {
            Ok(file) => file,
            Err(err) => {
                eprintln!("uniray-helper: cannot create the log file: {err}");
                return ExitCode::FAILURE;
            }
        };
        // Parsed before Xray starts so a malformed policy fails fast; the
        // rules themselves wait for the Wintun adapter Xray creates.
        let mut kill_switch = match policy {
            Some(path) => match crate::kill_switch_windows::Pending::load(&path, Path::new(xray)) {
                Ok(pending) => Some(pending),
                Err(err) => {
                    let _ = writeln!(&output, "uniray-helper: cannot arm Kill Switch: {err}");
                    return ExitCode::FAILURE;
                }
            },
            None => None,
        };
        let probe = match super::windows_tun_dns::Probe::from_config(Path::new(config)) {
            Ok(probe) => probe,
            Err(err) => {
                let _ = writeln!(&output, "{}", TunFailure::Other.line(&err.to_string()));
                return ExitCode::FAILURE;
            }
        };
        let helper_log = match output.try_clone() {
            Ok(file) => file,
            Err(_) => return ExitCode::FAILURE,
        };
        let errors = match output.try_clone() {
            Ok(file) => file,
            Err(_) => return ExitCode::FAILURE,
        };
        let mut engines = match super::spawn_all(engines.iter().map(|engine| spawn_engine(engine, &output))) {
            Ok(engines) => engines,
            Err(err) => {
                let _ = writeln!(&output, "uniray-helper: cannot start the engine: {err}");
                return ExitCode::FAILURE;
            }
        };

        let mut child = match Command::new(xray)
            .arg("run")
            .arg("-c")
            .arg(config)
            .env("XRAY_LOCATION_ASSET", assets)
            .stdin(Stdio::null())
            .stdout(output)
            .stderr(errors)
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
        {
            Ok(child) => child,
            Err(err) => {
                eprintln!("uniray-helper: cannot start {}: {err}", xray.to_string_lossy());
                engines.iter_mut().for_each(stop_engine);
                return ExitCode::FAILURE;
            }
        };
        bind_to_self(&child);
        for engine in &mut engines {
            super::register_peer(engine, &child);
        }

        // SAFETY: OpenProcess with a plain pid; a null handle is handled below.
        let gui = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, gui_pid) };
        let gui_alive = || {
            // Without a handle only the stop file can end the run.
            // SAFETY: a valid process handle, polled without waiting.
            gui.is_null() || unsafe { WaitForSingleObject(gui, 0) } != WAIT_OBJECT_0
        };

        let mut dns_deadline = Instant::now() + DNS_TIMEOUT;
        let mut dns_ready = false;
        let code = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status.code().map_or(1, |code| code as u8),
                Ok(None) => {}
                Err(_) => break 1,
            }
            let engine_gone = engines.iter_mut().any(|engine| !matches!(engine.try_wait(), Ok(None)));
            if engine_gone || stop_file.exists() || !gui_alive() {
                // Xray has no console to receive Ctrl+Break; Windows removes
                // the Wintun adapter and its routes when the process ends.
                let _ = child.kill();
                let _ = child.wait();
                break u8::from(engine_gone);
            }
            if let Some(pending) = kill_switch.as_mut() {
                if !pending.is_armed() {
                    match pending.try_arm() {
                        // PowerShell may take a while on its first run; the
                        // DNS probe deserves a fresh window after the arming.
                        Ok(true) => dns_deadline = Instant::now() + DNS_TIMEOUT,
                        Ok(false) => {}
                        Err(err) => {
                            let _ = writeln!(&helper_log, "uniray-helper: cannot arm Kill Switch: {err}");
                            let _ = child.kill();
                            let _ = child.wait();
                            break 1;
                        }
                    }
                }
            }
            if !dns_ready {
                match probe.check() {
                    Ok(()) => {
                        let _ = writeln!(&helper_log, "uniray-helper: TUN DNS ready");
                        dns_ready = true;
                    }
                    Err(err) if Instant::now() >= dns_deadline => {
                        let _ = writeln!(&helper_log, "{}", probe.failure().line(&err.to_string()));
                        let _ = child.kill();
                        let _ = child.wait();
                        break 1;
                    }
                    Err(_) => {}
                }
            }
            thread::sleep(POLL);
        };
        engines.iter_mut().for_each(stop_engine);
        let _ = std::fs::remove_file(&stop_file);
        if !gui.is_null() {
            // SAFETY: the handle came from OpenProcess above.
            unsafe { CloseHandle(gui) };
        }
        ExitCode::from(code)
    }

    fn spawn_engine(engine: &[OsString], log: &File) -> std::io::Result<Child> {
        let mut command = super::engine_command(engine);
        command.stdout(log.try_clone()?).stderr(log.try_clone()?).creation_flags(CREATE_NO_WINDOW);
        let child = command.spawn()?;
        bind_to_self(&child);
        Ok(child)
    }

    /// Closes the engine's stdin, which makes it exit, and waits for that.
    fn stop_engine(engine: &mut Child) {
        drop(engine.stdin.take());
        for _ in 0..25 {
            if !matches!(engine.try_wait(), Ok(None)) {
                return;
            }
            thread::sleep(POLL);
        }
        let _ = engine.kill();
        let _ = engine.wait();
    }

    /// Takes a child down with the helper, should the helper itself be killed.
    fn bind_to_self(child: &Child) {
        // SAFETY: plain Win32 calls; the job handle stays open for the life of
        // the helper and closes with it, which kills the job's processes.
        unsafe {
            let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if job.is_null() {
                return;
            }
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                (&info as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            );
            AssignProcessToJobObject(job, child.as_raw_handle() as _);
        }
    }
}

#[cfg(all(test, any(unix, windows)))]
mod tests {
    use std::ffi::OsString;

    #[test]
    fn engine_groups_are_split_off() {
        let args: Vec<OsString> = ["x", "c", "a", "--engine", "e", "awg", "1.json", "--engine", "e", "ovpn", "2.json"]
            .iter()
            .map(OsString::from)
            .collect();
        let (rest, engines) = super::split_engines(&args);
        assert_eq!(rest, &args[..3]);
        assert_eq!(engines, [&args[4..7], &args[8..11]]);
        let (rest, engines) = super::split_engines(&args[..3]);
        assert_eq!((rest.len(), engines.len()), (3, 0));
    }
}
