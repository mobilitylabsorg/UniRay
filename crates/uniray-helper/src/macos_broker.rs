//! launchd service. All executable paths and worker files are owned by root.
use crate::macos_identity;
use crate::macos_protocol::{self as protocol, Engine, Request, Response};
use serde_json::{json, Value};
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufReader, Read, Write};
use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt};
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
    crate::kill_switch::restore_after_boot();
    let helper = std::env::current_exe()?;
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
            .stderr(log);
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

fn supervise(mut child: Child, peer: &mut UnixStream) -> io::Result<()> {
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
        let deadline = Instant::now() + Duration::from_secs(25);
        while matches!(child.try_wait(), Ok(None)) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(50));
        }
        if matches!(child.try_wait(), Ok(None)) {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
    result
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
