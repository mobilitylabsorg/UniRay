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
//! On Windows the GUI starts the helper through UAC, and on macOS through
//! osascript's administrator prompt; neither allows a pipe between the two,
//! nor signals to a process of another user:
//!
//! ```text
//! uniray-helper <xray> <config.json> <asset dir> <GUI pid> <stop file> <log file>
//! ```
//!
//! There the helper writes Xray's output to the log file and stops Xray when
//! the stop file appears or the GUI process is gone.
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
                if let Err(err) = log_to(log_file) {
                    eprintln!("uniray-helper: cannot open the log file: {err}");
                    return ExitCode::FAILURE;
                }
                (xray, config, assets, Some(Detached { gui, stop_file: PathBuf::from(stop_file) }))
            }
            _ => {
                eprintln!(
                    "usage: uniray-helper <xray> <config.json> <asset dir> [<GUI pid> <stop file> <log file>] \
                     [--engine <engine> <mode> <config>]..."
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
        let mut command = Command::new(xray);
        command
            .arg("run")
            .arg("-c")
            .arg(config)
            .env("XRAY_LOCATION_ASSET", assets)
            .stdin(Stdio::null());
        let mut child = match spawn(command) {
            Ok(child) => child,
            Err(err) => {
                eprintln!("uniray-helper: cannot start {}: {err}", xray.to_string_lossy());
                engines.iter_mut().for_each(stop_engine);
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
        // macOS: what the network services had is kept next to the stop file,
        // so a helper that died without putting it back has the next one do it.
        #[cfg(target_os = "macos")]
        let dns_state = detached.as_ref().map(|detached| detached.stop_file.with_extension("dns"));
        #[cfg(target_os = "macos")]
        let dns_thread = dns_state.clone().map(|state| {
            system_dns::restore(&state);
            let config = PathBuf::from(config);
            thread::spawn(move || system_dns::point_at_tunnel(&config, &state))
        });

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
        engines.iter_mut().for_each(stop_engine);
        #[cfg(target_os = "macos")]
        if let (Some(thread), Some(state)) = (dns_thread, &dns_state) {
            let _ = thread.join();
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
    mod system_dns {
        use std::path::Path;
        use std::process::{Command, Stdio};
        use std::thread;
        use std::time::{Duration, Instant};

        use super::{Ordering, STOP};

        pub fn point_at_tunnel(config: &Path, state: &Path) {
            let Some((name, server)) = tun_dns(config) else { return };
            let deadline = Instant::now() + Duration::from_secs(15);
            while !interface_exists(&name) {
                if Instant::now() > deadline || STOP.load(Ordering::SeqCst) {
                    eprintln!("uniray-helper: {name} did not appear; the system's DNS is left as it is");
                    return;
                }
                thread::sleep(Duration::from_millis(200));
            }
            let services = services();
            let saved: Vec<(String, Vec<String>)> =
                services.iter().map(|service| (service.clone(), dns_servers(service))).collect();
            let Ok(text) = serde_json::to_vec(&saved) else { return };
            if let Err(err) = std::fs::write(state, text) {
                eprintln!("uniray-helper: cannot keep the network's DNS ({err}); the system's DNS is left as it is");
                return;
            }
            for service in &services {
                networksetup(&["-setdnsservers", service, &server]);
            }
            eprintln!("uniray-helper: the system's DNS goes into {name} ({})", services.join(", "));
        }

        /// Puts back the DNS servers `state` kept, if any, and removes it.
        pub fn restore(state: &Path) {
            let Ok(text) = std::fs::read(state) else { return };
            let saved: Vec<(String, Vec<String>)> = serde_json::from_slice(&text).unwrap_or_default();
            for (service, servers) in &saved {
                let mut args = vec!["-setdnsservers", service.as_str()];
                if servers.is_empty() {
                    // From DHCP, as before.
                    args.push("Empty");
                } else {
                    args.extend(servers.iter().map(String::as_str));
                }
                networksetup(&args);
            }
            let _ = std::fs::remove_file(state);
        }

        /// The enabled network services (Wi-Fi, Ethernet, …).
        fn services() -> Vec<String> {
            let Some(text) = output(&["-listallnetworkservices"]) else { return Vec::new() };
            text.lines()
                .skip(1) // "An asterisk (*) denotes that a network service is disabled."
                .filter(|line| !line.trim().is_empty() && !line.starts_with('*'))
                .map(str::to_owned)
                .collect()
        }

        /// A service's own DNS servers; none when it takes them from DHCP.
        fn dns_servers(service: &str) -> Vec<String> {
            output(&["-getdnsservers", service])
                .unwrap_or_default()
                .lines()
                .map(str::trim)
                .filter(|line| line.parse::<std::net::IpAddr>().is_ok())
                .map(str::to_owned)
                .collect()
        }

        fn output(args: &[&str]) -> Option<String> {
            let output = Command::new("/usr/sbin/networksetup").args(args).stdin(Stdio::null()).output().ok()?;
            output.status.success().then(|| String::from_utf8_lossy(&output.stdout).into_owned())
        }

        fn networksetup(args: &[&str]) {
            match Command::new("/usr/sbin/networksetup").args(args).stdin(Stdio::null()).output() {
                Ok(output) if output.status.success() => {}
                Ok(output) => eprintln!(
                    "uniray-helper: networksetup {}: {}",
                    args.join(" "),
                    String::from_utf8_lossy(&output.stderr).trim()
                ),
                Err(err) => eprintln!("uniray-helper: networksetup: {err}"),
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

    /// Closes the engine's stdin, which makes it exit, and waits for that.
    fn stop_engine(engine: &mut Child) {
        drop(engine.stdin.take());
        let deadline = Instant::now() + GRACE;
        while Instant::now() < deadline {
            if !matches!(engine.try_wait(), Ok(None)) {
                return;
            }
            thread::sleep(POLL);
        }
        let _ = engine.kill();
        let _ = engine.wait();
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

#[cfg(windows)]
mod windows {
    use std::ffi::OsString;
    use std::fs::File;
    use std::io::Write;
    use std::os::windows::io::AsRawHandle;
    use std::os::windows::process::CommandExt;
    use std::path::PathBuf;
    use std::process::{Child, Command, ExitCode, Stdio};
    use std::thread;
    use std::time::Duration;

    use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation, SetInformationJobObject,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };
    use windows_sys::Win32::System::Threading::{OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE};

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const POLL: Duration = Duration::from_millis(200);

    pub fn run() -> ExitCode {
        let args: Vec<OsString> = std::env::args_os().skip(1).collect();
        let (args, engines) = super::split_engines(&args);
        let [xray, config, assets, gui_pid, stop_file, log_file] = args else {
            eprintln!(
                "usage: uniray-helper <xray> <config.json> <asset dir> <GUI pid> <stop file> <log file> \
                 [--engine <engine> <mode> <config>]..."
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
