//! launchd service. All executable paths and worker files are owned by root.
use crate::macos_identity;
use crate::macos_protocol::{self as protocol, Engine, Request, Response};
use serde_json::{json, Value};
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufReader, Read, Write};
use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, OnceLock, TryLockError};
use std::thread;
use std::time::{Duration, Instant};

struct Service {
    uid: libc::uid_t,
    /// What the administrator approved: a pinned code hash or a build path.
    anchor: String,
    /// The privileged part of this installed copy, digested on the first ask.
    payload: OnceLock<String>,
    helper: PathBuf,
    bin: PathBuf,
    assets: PathBuf,
    run: PathBuf,
    tunnel: Mutex<()>,
}

pub fn run(uid: libc::uid_t, anchor: &str) -> io::Result<()> {
    // SAFETY: geteuid has no preconditions.
    if unsafe { libc::geteuid() } != 0 || uid == 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "expected a system daemon and an approved user",
        ));
    }
    // A Kill Switch that was armed when the machine went down comes back
    // now, before any user is logged in; first thing, since every
    // millisecond until then the network is open.
    // Early in the boot the machine is starved: a new process waits seconds
    // for its turn (measured: `/usr/bin/true` took up to 7 s), and the Kill
    // Switch restore runs pfctl. The plist asks for this too; the children
    // (pfctl) inherit it.
    // SAFETY: setpriority has no memory effects; failure only means no boost.
    unsafe { libc::setpriority(libc::PRIO_PROCESS, 0, -20) };
    crate::kill_switch::restore_after_boot();
    let helper = std::env::current_exe()?;
    // Orphans first: a copy is only removed once nothing of it is running.
    let current = helper.clone();
    thread::spawn(move || {
        sweep_orphans();
        prune_old_copies(&current);
    });
    let bin = helper
        .parent()
        .ok_or_else(|| io::Error::other("missing helper directory"))?
        .to_path_buf();
    let assets = bin.join("../Resources/resources");
    let run = Path::new(protocol::SUPPORT).join("run");
    fs::create_dir_all(&run)?;
    let metadata = fs::symlink_metadata(&run)?;
    if !metadata.is_dir() || metadata.uid() != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "invalid helper runtime directory",
        ));
    }
    fs::set_permissions(&run, fs::Permissions::from_mode(0o700))?;

    let path = Path::new(protocol::SOCKET);
    match fs::symlink_metadata(path) {
        Ok(info) if info.file_type().is_socket() && info.uid() == 0 => fs::remove_file(path)?,
        Ok(_) => {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "unexpected helper socket path",
            ))
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => return Err(err),
    }
    let listener = UnixListener::bind(path)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o666))?;

    let service = Arc::new(Service {
        uid,
        anchor: anchor.to_owned(),
        payload: OnceLock::new(),
        helper,
        bin,
        assets,
        run,
        tunnel: Mutex::new(()),
    });
    for peer in listener.incoming() {
        let peer = peer?;
        let service = service.clone();
        let token = match macos_identity::peer(&peer) {
            Ok(token)
                if token[1] == uid
                    && token[3] == uid
                    && (2..=i32::MAX as u32).contains(&token[5]) =>
            {
                token
            }
            _ => continue,
        };
        thread::spawn(move || {
            if let Err(err) = service.serve(peer, token) {
                eprintln!("uniray-helper: {err}");
            }
        });
    }
    Ok(())
}

impl Service {
    /// The app bundle this installed copy lives in: `bin` is its `Contents/MacOS`.
    fn bundle(&self) -> Option<PathBuf> {
        self.bin.parent()?.parent().map(Path::to_path_buf)
    }

    fn serve(&self, mut peer: UnixStream, token: [u32; 8]) -> io::Result<()> {
        peer.set_write_timeout(Some(Duration::from_secs(5)))?;
        peer.set_read_timeout(Some(Duration::from_secs(5)))?;
        if macos_identity::verify(&token, &self.anchor).is_err() {
            return protocol::send(&mut peer, &Response::NeedsApproval);
        }
        protocol::send(&mut peer, &Response::Ready)?;
        let request: Request =
            protocol::receive(&mut BufReader::new(&mut peer), protocol::MAX_MESSAGE)?;
        match request {
            Request::Status => {
                let payload = self.payload.get_or_init(|| {
                    self.bundle()
                        .ok_or_else(|| io::Error::other("missing app bundle"))
                        .and_then(|bundle| crate::macos_payload::digest(&bundle))
                        .map(|digest| crate::macos_payload::hex(&digest))
                        .unwrap_or_default()
                });
                protocol::send(&mut peer, &Response::Payload(payload.clone()))
            }
            Request::ReleaseKillSwitch => {
                let response = match crate::kill_switch::release() {
                    Ok(()) => Response::Ready,
                    Err(err) => Response::Error(err.to_string()),
                };
                protocol::send(&mut peer, &response)
            }
            Request::TcpRtt { interface, targets, timeout_ms } => {
                let response = match self.tcp_rtt(&interface, &targets, timeout_ms) {
                    Ok(delays) => Response::TcpRtt(delays),
                    Err(err) => Response::Error(err.to_string()),
                };
                protocol::send(&mut peer, &response)
            }
            Request::Probe { config } => match self.probe(config) {
                Ok(child) => supervise_probe(child, &mut peer),
                Err(err) => protocol::send(&mut peer, &Response::Error(err.to_string())),
            },
            Request::Start {
                config,
                log_path,
                policy,
                engines,
            } => {
                let _lease = match self.tunnel.try_lock() {
                    Ok(guard) => guard,
                    Err(TryLockError::WouldBlock) => {
                        return protocol::send(&mut peer, &Response::Busy);
                    }
                    Err(err) => return Err(io::Error::other(err.to_string())),
                };
                let mut files = ConfigFiles::default();
                let child = self.start(token[5], config, &log_path, policy, engines, &mut files);
                match child {
                    Ok(child) => supervise(child, &mut peer),
                    Err(err) => protocol::send(&mut peer, &Response::Error(err.to_string())),
                }
            }
        }
    }

    /// The TCP delay test: a child of this service (`--tcp-rtt`) that runs as
    /// the approved user in the Kill Switch's core group and connects, bound
    /// to the physical interface, to the given addresses.
    ///
    /// A child process because a group is the whole process's: PF's rule for
    /// `user root` lets root reach only the enumerated endpoints of the
    /// selected server, while `group CORE_GID` passes to anywhere, so a delay
    /// to every server of the list is honest only from that group. The service
    /// itself must not change its own group, and a thread cannot.
    fn tcp_rtt(&self, interface: &str, targets: &[(std::net::IpAddr, u16)], timeout_ms: u64) -> io::Result<Vec<Option<u32>>> {
        let request = json!({ "interface": interface, "timeout_ms": timeout_ms, "targets": targets });
        // The child's own validation is the one that counts; this refuses early.
        let job = crate::tcp_rtt::parse(request.to_string().as_bytes())?;
        let mut child = Command::new(&self.helper)
            .arg("--tcp-rtt")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .gid(crate::kill_switch::CORE_GID)
            .uid(self.uid)
            .process_group(0)
            .spawn()?;
        let written = child.stdin.take().ok_or_else(|| io::Error::other("no stdin")).and_then(|mut stdin| stdin.write_all(request.to_string().as_bytes()));
        // Every target is bounded by its timeout and they run in parallel: the
        // child is done well within this.
        let watchdog = job.timeout * (job.targets.len().div_ceil(16) as u32 + 1) + Duration::from_secs(3);
        let pid = child.id() as libc::pid_t;
        let finished = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let guard = finished.clone();
        thread::spawn(move || {
            thread::sleep(watchdog);
            if !guard.load(std::sync::atomic::Ordering::SeqCst) {
                // SAFETY: killpg to the group made for the child; ESRCH is fine.
                unsafe { libc::killpg(pid, libc::SIGKILL) };
            }
        });
        let output = child.wait_with_output();
        finished.store(true, std::sync::atomic::Ordering::SeqCst);
        written?;
        let output = output?;
        if !output.status.success() {
            return Err(io::Error::other("the delay test process failed"));
        }
        let delays: Vec<Option<u32>> = serde_json::from_slice(&output.stdout).map_err(io::Error::other)?;
        if delays.len() != targets.len() {
            return Err(io::Error::other("the delay test process answered wrongly"));
        }
        Ok(delays)
    }

    /// The delay test's Xray: the installed binary, the approved user's own
    /// account (no root), the core's group for the Kill Switch's sake and
    /// nothing else: the config comes in over its stdin, no file, no log.
    fn probe(&self, mut config: Value) -> io::Result<Child> {
        if !config.is_object() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid probe configuration"));
        }
        config["log"] = json!({ "loglevel": "none" });
        let mut probe = Command::new(self.bin.join("uniray-xray"));
        probe
            .args(["run", "-c", "stdin:"])
            .env("XRAY_LOCATION_ASSET", &self.assets)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .gid(crate::kill_switch::CORE_GID)
            .uid(self.uid)
            .process_group(0);
        let mut child = probe.spawn()?;
        let written = child
            .stdin
            .take()
            .ok_or_else(|| io::Error::other("no stdin"))
            .and_then(|mut stdin| serde_json::to_writer(&mut stdin, &config).map_err(io::Error::other));
        if let Err(err) = written {
            let _ = child.kill();
            let _ = child.wait();
            return Err(err);
        }
        Ok(child)
    }

    fn start(
        &self,
        gui: u32,
        mut config: Value,
        log_path: &str,
        policy: Option<Value>,
        engines: Vec<Engine>,
        files: &mut ConfigFiles,
    ) -> io::Result<Child> {
        if !config.is_object() || engines.len() > 64 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid tunnel configuration",
            ));
        }
        let log_level = config["log"]["loglevel"].as_str().unwrap_or("warning");
        config["log"] = json!({ "loglevel": log_level });
        let core_config = files.write(self.run.join("config.json"), &config)?;
        let stop = self.run.join("worker.stop");
        let log = open_log(Path::new(log_path), self.uid)?;
        let mut worker = Command::new(&self.helper);
        worker
            .args([
                self.bin.join("uniray-xray"),
                core_config,
                self.assets.clone(),
            ])
            .arg(gui.to_string())
            .arg(&stop)
            .arg("-")
            .stdin(Stdio::null())
            .stdout(log.try_clone()?)
            .stderr(log)
            // Its own process group, led by the worker: the engines and their
            // children (uniray-ovpn) stay in it, and the group is swept when
            // the run ends, however it ends. See `supervise`.
            .process_group(0);
        if let Some(policy) = policy {
            worker
                .arg("--kill-switch")
                .arg(files.write(self.run.join("policy.json"), &policy)?);
        }
        for (index, mut engine) in engines.into_iter().enumerate() {
            pin_engine(&mut engine, &self.bin)?;
            let path = files.write(
                self.run.join(format!("engine-{index}.json")),
                &engine.config,
            )?;
            worker
                .arg("--engine")
                .arg(self.bin.join("uniray-engine"))
                .arg(engine.mode)
                .arg(path);
        }
        worker.spawn()
    }
}

fn pin_engine(engine: &mut Engine, bin: &Path) -> io::Result<()> {
    let binary = match engine.mode.as_str() {
        "awg" if engine.config["awg"].is_object() => return Ok(()),
        "naive" => "uniray-naive",
        "ovpn" => "uniray-ovpn",
        "cp" => "uniray-cp",
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "unknown tunnel engine mode",
            ))
        }
    };
    let section = engine
        .config
        .get_mut(&engine.mode)
        .and_then(Value::as_object_mut)
        .ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "missing engine configuration")
        })?;
    section.insert("binary".into(), json!(bin.join(binary)));
    Ok(())
}

fn open_log(path: &Path, uid: libc::uid_t) -> io::Result<File> {
    let file = OpenOptions::new()
        .append(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let info = file.metadata()?;
    if info.is_file() && info.uid() == uid && info.nlink() == 1 && info.mode() & 0o077 == 0 {
        Ok(file)
    } else {
        Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "unsafe tunnel log",
        ))
    }
}

#[derive(Default)]
struct ConfigFiles(Vec<PathBuf>);

impl ConfigFiles {
    fn write(&mut self, path: PathBuf, value: &Value) -> io::Result<PathBuf> {
        // These names are fixed in a root-owned directory and may be left after a crash.
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&path)?;
        self.0.push(path.clone());
        serde_json::to_writer(&mut file, value).map_err(io::Error::other)?;
        file.flush()?;
        Ok(path)
    }
}

impl Drop for ConfigFiles {
    fn drop(&mut self) {
        for path in &self.0 {
            let _ = fs::remove_file(path);
        }
    }
}

/// How long the worker gets to stop Xray and the engines and put the system's
/// DNS back, once asked. The app waits ten seconds for it.
const WORKER_GRACE: Duration = Duration::from_secs(9);

fn supervise(mut child: Child, peer: &mut UnixStream) -> io::Result<()> {
    let group = child.id() as libc::pid_t;
    let result = (|| {
        protocol::send(peer, &Response::Started(child.id()))?;
        peer.set_read_timeout(Some(Duration::from_millis(250)))?;
        loop {
            if child.try_wait()?.is_some() {
                return Ok(());
            }
            match peer.read(&mut [0u8; 1]) {
                Ok(_) => return Ok(()),
                Err(err)
                    if matches!(
                        err.kind(),
                        io::ErrorKind::TimedOut
                            | io::ErrorKind::WouldBlock
                            | io::ErrorKind::Interrupted
                    ) => {}
                Err(err) => return Err(err),
            }
        }
    })();
    if matches!(child.try_wait(), Ok(None)) {
        // SAFETY: this is our unreaped child and the worker handles SIGTERM.
        unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGTERM) };
        let deadline = Instant::now() + WORKER_GRACE;
        while matches!(child.try_wait(), Ok(None)) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(50));
        }
    }
    // Whether the worker ended by itself or had to be killed, nothing of its
    // run is left: a uniray-ovpn that ignored the stop, an engine, Xray. The
    // group outlives its leader, so this reaches the orphans too.
    reap(&mut child, group);
    result
}

/// A delay test's Xray runs until the app closes the connection (or it exits
/// by itself), then it is killed: it holds nothing to stop gracefully.
fn supervise_probe(mut child: Child, peer: &mut UnixStream) -> io::Result<()> {
    let result = (|| {
        protocol::send(peer, &Response::Started(child.id()))?;
        peer.set_read_timeout(Some(Duration::from_millis(250)))?;
        loop {
            if child.try_wait()?.is_some() {
                return Ok(());
            }
            match peer.read(&mut [0u8; 1]) {
                Ok(_) => return Ok(()),
                Err(err)
                    if matches!(
                        err.kind(),
                        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                    ) => {}
                Err(err) => return Err(err),
            }
        }
    })();
    // SAFETY: killpg to the group this daemon made for the child; ESRCH is fine.
    unsafe { libc::killpg(child.id() as libc::pid_t, libc::SIGKILL) };
    let _ = child.kill();
    let _ = child.wait();
    result
}

/// SIGKILL to the whole process group of a worker, then reaps the worker. The
/// system's DNS goes back to what it was if the worker could not do it: a
/// worker that is killed does not.
fn reap(child: &mut Child, group: libc::pid_t) {
    // SAFETY: killpg to a group this daemon created; ESRCH (nothing left) is the usual answer.
    unsafe { libc::killpg(group, libc::SIGKILL) };
    let _ = child.wait();
    restore_dns();
}

fn restore_dns() {
    let state = Path::new(protocol::SUPPORT).join("run").join("worker.dns");
    crate::unix::system_dns::restore(&state);
}

/// The (pid, process group, is a worker) of every process in a `ps -axo
/// pid=,ppid=,pgid=,comm=` listing that belongs to an installed copy of the
/// app and has no parent but launchd, `ours` (the daemon itself) excepted.
fn orphans_in(listing: &str, ours: u32) -> Vec<(libc::pid_t, libc::pid_t, bool)> {
    let prefix = format!("{}/app-", protocol::SUPPORT);
    listing
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let (pid, ppid, pgid): (libc::pid_t, libc::pid_t, libc::pid_t) =
                (fields.next()?.parse().ok()?, fields.next()?.parse().ok()?, fields.next()?.parse().ok()?);
            let mut path = line;
            for _ in 0..3 {
                path = path.trim_start();
                path = &path[path.find(char::is_whitespace)?..];
            }
            let path = path.trim();
            let name = Path::new(path).file_name()?.to_str()?;
            let installed = path.starts_with(&prefix)
                && matches!(name, "uniray-helper" | "uniray-xray" | "uniray-engine" | "uniray-ovpn" | "uniray-naive" | "uniray-cp");
            (installed && ppid == 1 && pid as u32 != ours).then_some((pid, pgid, name == "uniray-helper"))
        })
        .collect()
}

/// The executable path of a `ps -axo pid=,ppid=,pgid=,comm=` line.
fn listed_path(line: &str) -> Option<&str> {
    let mut path = line;
    for _ in 0..3 {
        path = path.trim_start();
        path = &path[path.find(char::is_whitespace)?..];
    }
    Some(path.trim())
}

/// The `app-<cdhash>` copies among `names` (the entries of the support
/// directory) that are not the one `current` runs from and that no process
/// in `listing` runs from.
fn stale_copies(names: &[String], current: &Path, listing: &str) -> Vec<String> {
    let support = Path::new(protocol::SUPPORT);
    names
        .iter()
        .filter(|name| {
            name.strip_prefix("app-")
                .is_some_and(|hash| !hash.is_empty() && hash.bytes().all(|byte| byte.is_ascii_hexdigit()))
        })
        .filter(|name| {
            let dir = support.join(name);
            !current.starts_with(&dir)
                && !listing.lines().filter_map(listed_path).any(|path| Path::new(path).starts_with(&dir))
        })
        .cloned()
        .collect()
}

/// Updates install a new `app-<cdhash>` next to the old ones and nothing
/// removed those: removes the copies that are not this daemon's and have no
/// running process. Only real directories owned by root are touched.
fn prune_old_copies(current: &Path) {
    let support = Path::new(protocol::SUPPORT);
    let Ok(entries) = fs::read_dir(support) else { return };
    let names: Vec<String> = entries.filter_map(Result::ok).filter_map(|entry| entry.file_name().into_string().ok()).collect();
    let Ok(listing) = Command::new("/bin/ps").args(["-axo", "pid=,ppid=,pgid=,comm="]).output() else { return };
    for name in stale_copies(&names, current, &String::from_utf8_lossy(&listing.stdout)) {
        let dir = support.join(&name);
        let Ok(metadata) = fs::symlink_metadata(&dir) else { continue };
        if !metadata.is_dir() || metadata.uid() != 0 {
            continue;
        }
        match fs::remove_dir_all(&dir) {
            Ok(()) => eprintln!("uniray-helper: {} removed the old copy {name}", crate::kill_switch::stamp()),
            Err(err) => eprintln!("uniray-helper: {} cannot remove {name}: {err}", crate::kill_switch::stamp()),
        }
    }
}

/// What a worker of an earlier daemon left behind, when that daemon was
/// killed or restarted: workers and engines with no parent but launchd, from
/// the installed copies of the app. They get a chance to stop on SIGTERM (the
/// worker puts the DNS back), then SIGKILL, group and all.
fn sweep_orphans() {
    let Ok(listing) = Command::new("/bin/ps").args(["-axo", "pid=,ppid=,pgid=,comm="]).output() else { return };
    let orphans = orphans_in(&String::from_utf8_lossy(&listing.stdout), std::process::id());
    if orphans.is_empty() {
        return;
    }
    eprintln!("uniray-helper: {} stopping {} process(es) left by an earlier service", crate::kill_switch::stamp(), orphans.len());
    for (pid, _, worker) in &orphans {
        if *worker {
            // SAFETY: a signal to a process found a moment ago; at worst it has gone.
            unsafe { libc::kill(*pid, libc::SIGTERM) };
        }
    }
    let deadline = Instant::now() + WORKER_GRACE;
    while Instant::now() < deadline
        && orphans.iter().any(|(pid, _, worker)| *worker && unsafe { libc::kill(*pid, 0) } == 0)
    {
        thread::sleep(Duration::from_millis(100));
    }
    for (pid, pgid, _) in &orphans {
        // SAFETY: as above; the group of a worker holds its engines.
        unsafe {
            if *pgid == *pid {
                libc::killpg(*pgid, libc::SIGKILL);
            }
            libc::kill(*pid, libc::SIGKILL);
        }
    }
    restore_dns();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn installed_engine_path_overrides_the_clients_path() {
        let mut engine = Engine {
            mode: "ovpn".into(),
            config: json!({"ovpn": {"binary": "/tmp/fake", "port": 443}}),
        };
        pin_engine(&mut engine, Path::new("/approved/bin")).unwrap();
        assert_eq!(engine.config["ovpn"]["binary"], "/approved/bin/uniray-ovpn");
        assert_eq!(engine.config["ovpn"]["port"], 443);
        engine.mode = "shell".into();
        assert!(pin_engine(&mut engine, Path::new("/approved/bin")).is_err());
    }

    #[test]
    fn installed_service_authenticates_separate_connections() {
        let mut template = *b"/tmp/uniray-svc-test.XXXXXXXX\0";
        // SAFETY: mkdtemp updates the writable template in place.
        assert!(!unsafe { libc::mkdtemp(template.as_mut_ptr().cast()) }.is_null());
        let dir = PathBuf::from(std::str::from_utf8(&template[..template.len() - 1]).unwrap());
        let socket = dir.join("socket");
        let listener = UnixListener::bind(&socket).unwrap();
        let helper = std::env::current_exe().unwrap();
        let code = Command::new("/usr/bin/codesign")
            .args(["-d", "--verbose=4"])
            .arg(&helper)
            .output()
            .unwrap();
        let description = String::from_utf8_lossy(&code.stderr);
        let cdhash = description
            .lines()
            .find_map(|line| line.strip_prefix("CDHash="))
            .unwrap();
        // The daemon digests the privileged part of its bundle: lay one out.
        let bin = dir.join("Contents/MacOS");
        let resources = dir.join("Contents/Resources/resources");
        fs::create_dir_all(&bin).unwrap();
        fs::create_dir_all(&resources).unwrap();
        for name in ["uniray-helper", "uniray-xray", "uniray-engine", "uniray-ovpn", "uniray-naive", "uniray-cp"] {
            fs::write(bin.join(name), name).unwrap();
        }
        for name in ["geoip.dat", "geosite.dat"] {
            fs::write(resources.join(name), name).unwrap();
        }
        let digest = crate::macos_payload::hex(&crate::macos_payload::digest(&dir).unwrap());
        // SAFETY: geteuid has no preconditions.
        let uid = unsafe { libc::geteuid() };
        let service = Service {
            uid,
            anchor: format!("cdhash:{cdhash}"),
            payload: OnceLock::new(),
            helper,
            bin,
            assets: resources,
            run: dir.clone(),
            tunnel: Mutex::new(()),
        };
        let daemon = thread::spawn(move || {
            for _ in 0..2 {
                let (peer, _) = listener.accept().unwrap();
                let token = macos_identity::peer(&peer).unwrap();
                assert_eq!(token[1], uid);
                service.serve(peer, token).unwrap();
            }
        });
        for _ in 0..2 {
            let mut client = BufReader::new(UnixStream::connect(&socket).unwrap());
            let ready: Response = protocol::receive(&mut client, 1024).unwrap();
            assert!(matches!(ready, Response::Ready));
            protocol::send(client.get_mut(), &Request::Status).unwrap();
            let payload: Response = protocol::receive(&mut client, 1024).unwrap();
            assert!(matches!(payload, Response::Payload(value) if value == digest));
        }
        daemon.join().unwrap();
        fs::remove_file(&socket).unwrap();
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn probe_ends_with_the_connection() {
        let (mut service, client) = UnixStream::pair().unwrap();
        let mut command = Command::new("/bin/sleep");
        let child = command.arg("15").process_group(0).spawn().unwrap();
        let pid = child.id() as libc::pid_t;
        let supervisor = thread::spawn(move || supervise_probe(child, &mut service));
        let reply: Response = protocol::receive(&mut BufReader::new(&client), 1024).unwrap();
        assert!(matches!(reply, Response::Started(value) if value == pid as u32));
        drop(client);
        supervisor.join().unwrap().unwrap();
        // SAFETY: signal zero only checks for the reaped process.
        assert_ne!(unsafe { libc::kill(pid, 0) }, 0);
    }

    #[test]
    fn only_orphans_of_the_installed_app_are_swept() {
        let app = "/Library/Application Support/UniRay/app-0123";
        let listing = format!(
            "    1     0     1 /sbin/launchd\n  \
             100     1   100 {app}/Contents/MacOS/uniray-helper\n  \
             101   100   100 {app}/Contents/MacOS/uniray-xray\n\
             200     1   100 {app}/Contents/MacOS/uniray-ovpn\n\
             201     1   201 {app}/Contents/MacOS/uniray-helper\n\
             300     1   300 /usr/local/bin/uniray-ovpn\n\
             301     1   301 /Applications/UniRay.app/Contents/MacOS/uniray-xray\n"
        );
        // 100 is the daemon itself; 101 has a parent; 300 and 301 are not the installed copy.
        assert_eq!(orphans_in(&listing, 100), [(200, 100, false), (201, 201, true)]);
    }

    #[test]
    fn old_copies_without_processes_are_pruned() {
        let support = "/Library/Application Support/UniRay";
        let current = PathBuf::from(format!("{support}/app-aaaa/Contents/MacOS/uniray-helper"));
        let names: Vec<String> =
            ["app-aaaa", "app-bbbb", "app-cccc", "app-", "app-zz", "run", "helper.sock", ".install.X1", "kill-switch.armed"]
                .map(String::from)
                .to_vec();
        let listing = format!(
            "    1     0     1 /sbin/launchd\n  \
             100     1   100 {support}/app-aaaa/Contents/MacOS/uniray-helper\n  \
             101     5   100 {support}/app-cccc/Contents/MacOS/uniray-xray\n"
        );
        // aaaa is the daemon's own, cccc still has a process; zz is not a hash.
        assert_eq!(stale_copies(&names, &current, &listing), ["app-bbbb"]);
    }

    #[test]
    fn disconnect_reaps_the_worker_without_stopping_the_service() {
        for _ in 0..2 {
            let (mut service, client) = UnixStream::pair().unwrap();
            let child = Command::new("/bin/sleep").arg("15").spawn().unwrap();
            let pid = child.id() as libc::pid_t;
            let supervisor = thread::spawn(move || supervise(child, &mut service));
            let reply: Response = protocol::receive(&mut BufReader::new(&client), 1024).unwrap();
            assert!(matches!(reply, Response::Started(value) if value == pid as u32));
            drop(client);
            supervisor.join().unwrap().unwrap();
            // SAFETY: kill with signal zero only checks for the reaped process.
            assert_ne!(unsafe { libc::kill(pid, 0) }, 0);
        }
    }
}
