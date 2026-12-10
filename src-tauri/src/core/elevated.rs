//! Running the TUN helper as administrator on Windows and macOS.
//!
//! Windows starts it through UAC (`ShellExecuteExW` with the `runas` verb),
//! macOS installs a launchd service on first use. Windows signals its worker
//! through a stop file, while macOS supervises it over an authenticated local
//! socket. See `crates/uniray-helper`.

use std::ffi::OsStr;

/// Quotes one argument for a Windows command line so that the C runtime's
/// parser (which Rust's `args_os` follows) gets it back unchanged.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn quote_arg(arg: &OsStr) -> String {
    let arg = arg.to_string_lossy();
    if !arg.is_empty() && !arg.contains([' ', '\t', '\n', '"']) {
        return arg.into_owned();
    }
    let mut quoted = String::from('"');
    let mut backslashes = 0;
    for c in arg.chars() {
        match c {
            '\\' => backslashes += 1,
            '"' => {
                // Backslashes before a quote are escaped, then the quote.
                quoted.extend(std::iter::repeat_n('\\', backslashes * 2 + 1));
                quoted.push('"');
                backslashes = 0;
            }
            _ => {
                quoted.extend(std::iter::repeat_n('\\', backslashes));
                quoted.push(c);
                backslashes = 0;
            }
        }
    }
    // Trailing backslashes would escape the closing quote.
    quoted.extend(std::iter::repeat_n('\\', backslashes * 2));
    quoted.push('"');
    quoted
}

#[cfg(windows)]
pub use process::Process;

#[cfg(windows)]
mod process {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;

    use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, ERROR_CANCELLED, WAIT_OBJECT_0};
    use windows_sys::Win32::System::Threading::{GetExitCodeProcess, TerminateProcess, WaitForSingleObject, INFINITE};
    use windows_sys::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW};
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_HIDE;

    use super::quote_arg;

    /// An elevated process; the handle is kept as an integer to be `Send`.
    pub struct Process(usize);

    /// Why an elevated start did not happen.
    pub enum LaunchError {
        /// The user declined the UAC prompt.
        Cancelled,
        Failed(String),
    }

    fn wide(text: &OsStr) -> Vec<u16> {
        text.encode_wide().chain(std::iter::once(0)).collect()
    }

    impl Process {
        /// Starts `program` as administrator. Blocks while the UAC prompt is
        /// shown, so call it off the async runtime.
        pub fn launch(program: &Path, args: &[&OsStr]) -> Result<Self, LaunchError> {
            let parameters: Vec<String> = args.iter().map(|arg| quote_arg(arg)).collect();
            let verb = wide(OsStr::new("runas"));
            let file = wide(program.as_os_str());
            let parameters = wide(OsStr::new(&parameters.join(" ")));
            // SAFETY: the structure is zeroed, then filled with pointers to
            // buffers that outlive the call.
            unsafe {
                let mut info: SHELLEXECUTEINFOW = std::mem::zeroed();
                info.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
                info.fMask = SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC;
                info.lpVerb = verb.as_ptr();
                info.lpFile = file.as_ptr();
                info.lpParameters = parameters.as_ptr();
                info.nShow = SW_HIDE;
                if ShellExecuteExW(&mut info) == 0 {
                    let code = GetLastError();
                    return Err(if code == ERROR_CANCELLED {
                        LaunchError::Cancelled
                    } else {
                        LaunchError::Failed(std::io::Error::from_raw_os_error(code as i32).to_string())
                    });
                }
                if info.hProcess.is_null() {
                    return Err(LaunchError::Failed("no process handle".into()));
                }
                Ok(Self(info.hProcess as usize))
            }
        }

        /// Waits for the process to end, at most `timeout_ms` (`None`: no
        /// limit). Returns whether it has ended.
        pub fn wait(&self, timeout_ms: Option<u32>) -> bool {
            // SAFETY: a process handle owned by `self`.
            unsafe { WaitForSingleObject(self.0 as _, timeout_ms.unwrap_or(INFINITE)) == WAIT_OBJECT_0 }
        }

        pub fn terminate(&self) {
            // SAFETY: a process handle owned by `self`; failure is harmless.
            unsafe {
                TerminateProcess(self.0 as _, 1);
            }
        }

        /// The exit code, once `wait` has reported the end.
        pub fn exit_code(&self) -> Option<u32> {
            let mut code = 0u32;
            // SAFETY: a process handle owned by `self`.
            (unsafe { GetExitCodeProcess(self.0 as _, &mut code) } != 0).then_some(code)
        }
    }

    impl Drop for Process {
        fn drop(&mut self) {
            // SAFETY: the handle came from ShellExecuteExW and is closed once.
            unsafe {
                CloseHandle(self.0 as _);
            }
        }
    }
}

#[cfg(windows)]
pub use process::LaunchError;

/// Quotes one word for `sh`.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn sh_quote(word: &OsStr) -> String {
    format!("'{}'", word.to_string_lossy().replace('\'', r"'\''"))
}

/// `script` as an AppleScript string literal.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn applescript_string(script: &str) -> String {
    format!("\"{}\"", script.replace('\\', r"\\").replace('"', r#"\""#))
}

#[cfg(target_os = "macos")]
pub use macos::{tcp_rtt, LaunchError, Probe, Process};

#[cfg(target_os = "macos")]
#[path = "../../../crates/uniray-helper/src/macos_protocol.rs"]
mod macos_protocol;

#[cfg(target_os = "macos")]
#[path = "../../../crates/uniray-helper/src/macos_payload.rs"]
mod macos_payload;

#[cfg(target_os = "macos")]
mod macos {
    use std::ffi::OsStr;
    use std::io::{self, BufReader};
    use std::net::Shutdown;
    use std::os::fd::AsRawFd;
    use std::os::unix::net::UnixStream;
    use std::path::Path;
    use std::process::Command;
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    use super::{applescript_string, sh_quote};
    use super::macos_payload;
    use super::macos_protocol::{self as protocol, Engine, Request, Response};

    static INSTALL: Mutex<()> = Mutex::new(());

    /// The worker runs while this connection remains open.
    pub struct Process {
        pid: libc::pid_t,
        link: UnixStream,
    }

    /// A delay-test Xray the service runs for the app (see [`Request::Probe`]);
    /// it ends when this value is dropped.
    pub struct Probe {
        _link: UnixStream,
    }

    impl Probe {
        /// Never installs or approves anything (no password prompt in the middle
        /// of a delay test): without a ready service it is an error.
        pub fn start(helper: &Path, config: &serde_json::Value) -> Result<Self, LaunchError> {
            let Some(mut link) = ready(helper)? else {
                return Err(LaunchError::Failed("the UniRay service is not ready".into()));
            };
            protocol::send(link.get_mut(), &Request::Probe { config: config.clone() })?;
            match protocol::receive(&mut link, 4096)? {
                Response::Started(_) => Ok(Self { _link: link.into_inner() }),
                Response::Error(err) => Err(LaunchError::Failed(err)),
                _ => Err(LaunchError::Failed("unexpected probe response".into())),
            }
        }
    }

    /// The TCP handshake time to each of `targets` through the service's
    /// core-group process (see [`Request::TcpRtt`]), bound to `interface`.
    /// Never installs or approves anything. A service without the request
    /// (an older installed copy) drops the connection: an error.
    pub fn tcp_rtt(
        helper: &Path, interface: &str, targets: &[(std::net::IpAddr, u16)], timeout: Duration,
    ) -> Result<Vec<Option<u32>>, LaunchError> {
        let Some(mut link) = ready(helper)? else {
            return Err(LaunchError::Failed("the UniRay service is not ready".into()));
        };
        let request = Request::TcpRtt {
            interface: interface.to_owned(),
            targets: targets.to_vec(),
            timeout_ms: u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX),
        };
        protocol::send(link.get_mut(), &request)?;
        // The service answers when every target has finished or timed out.
        link.get_ref().set_read_timeout(Some(timeout * 3 + Duration::from_secs(10)))?;
        match protocol::receive(&mut link, protocol::MAX_MESSAGE)? {
            Response::TcpRtt(delays) if delays.len() == targets.len() => Ok(delays),
            Response::Error(err) => Err(LaunchError::Failed(err)),
            _ => Err(LaunchError::Failed("unexpected delay test response".into())),
        }
    }

    #[derive(Debug)]
    pub enum LaunchError {
        Cancelled,
        Failed(String),
    }

    impl From<io::Error> for LaunchError {
        fn from(err: io::Error) -> Self {
            Self::Failed(err.to_string())
        }
    }

    fn connect() -> Result<Option<BufReader<UnixStream>>, LaunchError> {
        let stream = match UnixStream::connect(protocol::SOCKET) {
            Ok(stream) => stream,
            Err(err) if matches!(err.kind(), io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused) => return Ok(None),
            Err(err) => return Err(err.into()),
        };
        let (mut uid, mut gid) = (0, 0);
        // SAFETY: getpeereid writes to the live UID and GID output values.
        if unsafe { libc::getpeereid(stream.as_raw_fd(), &mut uid, &mut gid) } != 0 || uid != 0 {
            return Err(LaunchError::Failed("unexpected service identity".into()));
        }
        stream.set_read_timeout(Some(Duration::from_secs(5)))?;
        stream.set_write_timeout(Some(Duration::from_secs(5)))?;
        let mut link = BufReader::new(stream);
        match protocol::receive(&mut link, 4096)? {
            Response::Ready => Ok(Some(link)),
            Response::NeedsApproval => Ok(None),
            _ => Err(LaunchError::Failed("unexpected service handshake".into())),
        }
    }

    /// The app bundle the running helper belongs to.
    fn bundle(helper: &Path) -> Result<&Path, LaunchError> {
        helper
            .ancestors()
            .nth(3)
            .filter(|path| path.extension() == Some(OsStr::new("app")))
            .ok_or_else(|| LaunchError::Failed("install UniRay from the signed macOS app bundle".into()))
    }

    fn cdhash(app: &Path) -> Result<String, LaunchError> {
        let output = Command::new("/usr/bin/codesign").args(["-d", "--verbose=4"]).arg(app).output()?;
        let description = String::from_utf8_lossy(&output.stderr);
        description
            .lines()
            .find_map(|line| line.strip_prefix("CDHash="))
            .filter(|hash| output.status.success() && hash.len() == 40 && hash.bytes().all(|byte| byte.is_ascii_hexdigit()))
            .map(str::to_owned)
            .ok_or_else(|| LaunchError::Failed("cannot read the UniRay app signature".into()))
    }

    /// What the installed daemon checks a client against. A build in
    /// `/Applications` keeps its exact code pinned; a build elsewhere is the
    /// developer's own tree, rebuilt and re-signed on every change, so there
    /// the path is the authority: otherwise each rebuild would ask for the
    /// password again. The privileged part is compared separately, and a
    /// change to it does ask.
    ///
    /// The path is the bundle's, not the executable's: `SecCodeCopyPath`
    /// reports the bundle for a process started from one.
    fn anchor(app: &Path) -> Result<String, LaunchError> {
        if app.parent() == Some(Path::new("/Applications")) {
            return Ok(format!("cdhash:{}", cdhash(app)?));
        }
        Ok(format!("path:{}", std::fs::canonicalize(app)?.display()))
    }

    /// Whether the running service has the same privileged part as this build:
    /// the helper, the engines and the geo bases. A GUI-only change keeps it.
    fn payload_matches(link: &mut BufReader<UnixStream>, helper: &Path) -> bool {
        let Ok(bundle) = bundle(helper) else { return false };
        let Ok(ours) = macos_payload::digest(bundle) else { return false };
        if protocol::send(link.get_mut(), &Request::Status).is_err() {
            return false;
        }
        match protocol::receive(link, 4096) {
            Ok(Response::Payload(installed)) => installed == macos_payload::hex(&ours),
            _ => false,
        }
    }

    /// A connection to an installed service that runs this build's privileged
    /// part. The probe answers and closes, so the tunnel gets a connection of
    /// its own.
    fn ready(helper: &Path) -> Result<Option<BufReader<UnixStream>>, LaunchError> {
        let Some(mut probe) = connect()? else { return Ok(None) };
        if !payload_matches(&mut probe, helper) {
            return Ok(None);
        }
        drop(probe);
        connect()
    }

    fn install(helper: &Path) -> Result<(), LaunchError> {
        let app = bundle(helper)?;
        let hash = cdhash(app)?;
        let anchor = anchor(app)?;
        // SAFETY: geteuid has no preconditions.
        let uid = unsafe { libc::geteuid() }.to_string();
        let args = [app.as_os_str(), OsStr::new(&hash), OsStr::new(&uid), OsStr::new(protocol::SUPPORT), OsStr::new("dev.uniray.app.helper"), OsStr::new(&anchor)];
        let args = args.into_iter().map(sh_quote).collect::<Vec<_>>().join(" ");
        let shell = format!("/bin/sh -c {} uniray-install {args}",
            sh_quote(OsStr::new(include_str!("install_macos_service.sh"))));
        let script = format!("do shell script {} with administrator privileges", applescript_string(&shell));
        let output = Command::new("/usr/bin/osascript").args(["-e", &script]).output()?;
        if output.status.success() {
            Ok(())
        } else {
            let message = String::from_utf8_lossy(&output.stderr).trim().to_owned();
            Err(if message.contains("-128") { LaunchError::Cancelled } else { LaunchError::Failed(message) })
        }
    }

    fn approved(helper: &Path) -> Result<BufReader<UnixStream>, LaunchError> {
        let _install = INSTALL.lock().map_err(|err| LaunchError::Failed(err.to_string()))?;
        if let Some(link) = ready(helper)? {
            return Ok(link);
        }
        // launchd may still be restarting an already-installed service.
        if Path::new("/Library/LaunchDaemons/dev.uniray.app.helper.plist").exists()
            && !Path::new(protocol::SOCKET).exists()
        {
            let deadline = Instant::now() + Duration::from_secs(2);
            while Instant::now() < deadline {
                if let Some(link) = ready(helper)? {
                    return Ok(link);
                }
                std::thread::sleep(Duration::from_millis(150));
            }
        }
        install(helper)?;
        let deadline = Instant::now() + Duration::from_secs(6);
        while Instant::now() < deadline {
            if let Some(link) = ready(helper)? {
                return Ok(link);
            }
            std::thread::sleep(Duration::from_millis(150));
        }
        Err(LaunchError::Failed("the installed service did not authorize this copy of UniRay".into()))
    }

    fn load(path: &Path) -> io::Result<serde_json::Value> {
        let file = std::fs::File::open(path)?;
        serde_json::from_reader(file).map_err(io::Error::other)
    }

    impl Process {
        pub fn launch(
            helper: &Path, config: &Path, log: &Path, policy: Option<&Path>, engines: &[(&str, &Path)],
        ) -> Result<Self, LaunchError> {
            let request = Request::Start {
                config: load(config)?,
                log_path: log.to_str().ok_or_else(|| LaunchError::Failed("invalid log path".into()))?.to_owned(),
                policy: policy.map(load).transpose()?,
                engines: engines.iter().map(|(mode, path)| Ok(Engine {
                    mode: (*mode).into(),
                    config: load(path)?,
                })).collect::<io::Result<_>>()?,
            };
            let deadline = Instant::now() + Duration::from_secs(2);
            loop {
                let mut link = approved(helper)?;
                protocol::send(link.get_mut(), &request)?;
                match protocol::receive(&mut link, 4096)? {
                    Response::Started(pid) if (2..=i32::MAX as u32).contains(&pid) => {
                        return Ok(Self { pid: pid as libc::pid_t, link: link.into_inner() });
                    }
                    Response::Busy if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(100)),
                    Response::Busy => return Err(LaunchError::Failed("the previous tunnel is still stopping".into())),
                    Response::Error(err) => return Err(LaunchError::Failed(err)),
                    _ => return Err(LaunchError::Failed("unexpected tunnel start response".into())),
                }
            }
        }

        pub fn release_kill_switch(helper: &Path) -> Result<(), LaunchError> {
            let mut link = approved(helper)?;
            protocol::send(link.get_mut(), &Request::ReleaseKillSwitch)?;
            match protocol::receive(&mut link, 4096)? {
                Response::Ready => Ok(()),
                Response::Error(err) => Err(LaunchError::Failed(err)),
                _ => Err(LaunchError::Failed("unexpected Kill Switch response".into())),
            }
        }

        fn alive(&self) -> bool {
            // SAFETY: signal 0 only checks for the process. A root process
            // answers EPERM to us, which means it is there.
            let checked = unsafe { libc::kill(self.pid, 0) };
            checked == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
        }

        /// Waits for the process to end, at most `timeout_ms` (`None`: no
        /// limit). Returns whether it has ended.
        pub fn wait(&self, timeout_ms: Option<u32>) -> bool {
            let deadline = timeout_ms.map(|ms| Instant::now() + Duration::from_millis(ms.into()));
            loop {
                if !self.alive() {
                    return true;
                }
                if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                    return false;
                }
                std::thread::sleep(Duration::from_millis(200));
            }
        }

        pub fn terminate(&self) {
            let _ = self.link.shutdown(Shutdown::Both);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn macos_launch_quotes_for_sh_and_applescript() {
        assert_eq!(sh_quote(OsStr::new("/Applications/Uni Ray.app/x")), "'/Applications/Uni Ray.app/x'");
        assert_eq!(sh_quote(OsStr::new("it's")), r"'it'\''s'");
        assert_eq!(applescript_string(r#"echo "a\b""#), r#""echo \"a\\b\"""#);
    }

    #[test]
    fn arguments_survive_the_windows_command_line() {
        let quote = |arg: &str| quote_arg(OsStr::new(arg));
        assert_eq!(quote(r"C:\Program\xray.exe"), r"C:\Program\xray.exe");
        assert_eq!(quote(r"C:\Users\Ivan Petrov\AppData"), r#""C:\Users\Ivan Petrov\AppData""#);
        // A trailing backslash must not swallow the closing quote.
        assert_eq!(quote(r"C:\dir with space\"), r#""C:\dir with space\\""#);
        assert_eq!(quote(r#"say "hi""#), r#""say \"hi\"""#);
        assert_eq!(quote(r#"a\"b"#), r#""a\\\"b""#);
        assert_eq!(quote(""), r#""""#);
        assert_eq!(quote("12345"), "12345");
    }
}
