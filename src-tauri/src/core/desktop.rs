//! Desktop: Xray runs as a child process.
//!
//! In proxy mode it is a plain child of the app. TUN mode needs root, so the
//! app starts `uniray-helper` elevated and the helper runs Xray. On Linux
//! (pkexec) the helper stops Xray when the pipe to its stdin closes; on
//! Windows (UAC) and macOS (the administrator prompt) there is no pipe, and a
//! stop file and the helper's watch on this process take its place.
//!
//! A server Xray cannot run (WireGuard, AmneziaWG) also gets `uniray-engine`,
//! which Xray reaches as a SOCKS proxy (see `uniray_core::engine`): our child
//! next to Xray in proxy mode, the helper's in TUN mode. The corporate
//! network (`uniray_core::corp`) is another engine, run the same way.

use std::net::{Ipv4Addr, SocketAddr, TcpListener};
use std::path::Path;
#[cfg(not(any(windows, target_os = "macos")))]
use std::path::PathBuf;
use std::process::Stdio;
use std::time::{Duration, Instant};

use futures_util::future::join_all;
use tauri::async_runtime::JoinHandle;
use tauri::{AppHandle, Manager};
use tokio::io::{AsyncBufReadExt, AsyncRead, BufReader};
use tokio::net::TcpStream;
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{oneshot, watch};
use uniray_core::config::{self, LogSink, Runtime, Tun};
use uniray_core::engine::{EngineRun, Peers};
use uniray_core::model::{Mode, Server, Settings};

use super::{free_port, prepare_corps, prepare_engine, PROBE_TIMEOUT};
use crate::app::App;
use crate::error::{CmdError, CmdResult};
use crate::state::write_private;
use crate::{logs, stats, sysproxy};

#[path = "../../../crates/uniray-helper/src/tun_failure.rs"]
#[allow(dead_code)] // The helper writes the lines, the app only reads them.
mod tun_failure;
use tun_failure::TunFailure;

/// The TUN interface name to pass to Xray, honouring platform rules.
fn interface_name(configured: &str) -> String {
    let name = configured.trim();
    let name = if name.is_empty() { uniray_core::config::DEFAULT_INTERFACE_NAME } else { name };
    // macOS requires utunN; any other name makes the interface fail to come up.
    // A utunN another VPN holds, or one a run that did not stop still holds,
    // fails Xray's start with "resource busy": take the first free one from
    // the configured number (9 by default) up.
    #[cfg(target_os = "macos")]
    {
        // Any case: Xray takes the lower-case name only.
        let lower = name.to_ascii_lowercase();
        let first: u32 = lower.strip_prefix("utun").and_then(|unit| unit.parse().ok()).unwrap_or(9);
        let free = (first..first + 64).map(|unit| format!("utun{unit}")).find(|candidate| !interface_exists(candidate));
        return free.unwrap_or_else(|| format!("utun{first}"));
    }
    #[cfg(not(target_os = "macos"))]
    name.chars().take(15).collect()
}

/// An interface of this name exists already.
#[cfg(target_os = "macos")]
fn interface_exists(name: &str) -> bool {
    let Ok(name) = std::ffi::CString::new(name) else { return false };
    // SAFETY: a valid C string; if_nametoindex only reads it.
    unsafe { libc::if_nametoindex(name.as_ptr()) != 0 }
}
const READY_TIMEOUT: Duration = Duration::from_secs(15);
/// TUN start includes the user typing a password into the polkit prompt.
const READY_TIMEOUT_TUN: Duration = Duration::from_secs(120);
/// How long the helper gets to stop Xray before it is given up on.
const HELPER_STOP_TIMEOUT: Duration = Duration::from_secs(10);

/// Servers measured by one probe process.
const PROBE_BATCH: usize = 32;

pub struct Running {
    /// First log line of this run, see [`logs::mark`].
    pub log_mark: u64,
    stop: Option<oneshot::Sender<()>>,
    supervisor: JoinHandle<()>,
    /// Follows the core's log file when the core is not our child (Windows TUN).
    tailer: Option<JoinHandle<()>>,
    stats: JoinHandle<()>,
    system_proxy: bool,
    mixed_port: u16,
    /// The engines, when they are our children (proxy mode).
    engines: Vec<Supervised>,
}

/// A child's stop trigger and supervising task, see [`spawn_supervised`].
type Supervised = (oneshot::Sender<()>, JoinHandle<()>);
/// [`Supervised`], the flag that turns true once the child is gone and its pid.
type Spawned = (oneshot::Sender<()>, JoinHandle<()>, watch::Receiver<bool>, Option<u32>);

impl Running {
    pub fn mixed_port(&self) -> Option<u16> {
        Some(self.mixed_port)
    }

    /// Starts the core for `server`, or for the corporate networks alone.
    pub async fn start(app: &AppHandle, server: Option<&Server>, settings: &Settings, generation: u64) -> CmdResult<Self> {
        let settings = &super::with_provider_dns(app, settings).await;
        let state = app.state::<App>();
        let tun = settings.mode == Mode::Tun;
        // TUN needs the elevated helper: pkexec on Linux, UAC on Windows, the
        // administrator prompt on macOS.
        if tun && !cfg!(any(target_os = "linux", windows, target_os = "macos")) {
            return Err(CmdError::new("unsupported", "TUN mode is not available on this platform yet"));
        }
        let mixed_port = settings.mixed_port;
        // A core left by a run that never stopped it (the app was killed)
        // still holds the port; it is ours to stop, not "another program".
        #[cfg(unix)]
        reap_stale_core(&state.paths.run_dir).await;
        if !port_is_free(mixed_port) {
            return Err(CmdError::new("portBusy", format!("port {mixed_port} is already in use")));
        }
        let metrics_port = free_port()?;
        let engine_run = match server {
            Some(server) => prepare_engine(app, server, settings).await?,
            None => None,
        };
        let corp_runs = prepare_corps(app, server, settings).await?;
        let engines: Vec<&EngineRun> = engine_run.iter().chain(corp_runs.iter().map(|run| &run.engine)).collect();

        let runtime = Runtime {
            tun: tun.then(|| Tun::Managed { name: interface_name(&settings.interface_name), ipv6: system_has_ipv6() }),
            mixed_port: Some(mixed_port),
            metrics_port: Some(metrics_port), metrics_socket: None,
            log: LogSink::Stdout,
            engine: engine_run.as_ref().map(|run| run.runtime.clone()),
            corps: corp_runs.iter().map(|run| run.runtime.clone()).collect(),
        };
        let all_servers = state.store.lock().unwrap().data.servers.clone();
        let mut built = match server {
            Some(server) => config::build_with_nodes(server, &all_servers, settings, &runtime)?,
            None => config::build_direct(settings, &runtime),
        };
        logs::sniff_domains(&mut built.config, tun, &settings.log_level);
        let config_path = state.paths.run_dir.join("config.json");
        let config_bytes = serde_json::to_vec(&built.config).map_err(|err| CmdError::core(err.to_string()))?;
        write_private(&config_path, &config_bytes).map_err(CmdError::io)?;

        #[cfg(any(target_os = "macos", windows))]
        let policy = if settings.kill_switch {
            if !tun { return Err(CmdError::new("killSwitchNeedsTun", "Kill Switch requires TUN mode")); }
            let peers = runtime.engines().flat_map(|engine| engine.bypass.iter().map(|bypass| bypass.addr)).collect();
            let hosts: Vec<_> = runtime.corps.iter().filter_map(|corp| {
                Some((corp.host.clone()?, corp.engine.bypass.first()?.addr.ip()))
            }).collect();
            let lan = if settings.kill_switch_lan {
                tauri::async_runtime::spawn_blocking(crate::uplink::detect).await.ok().flatten().as_ref().map(super::kill_switch::lan_of)
            } else {
                None
            };
            let path = super::kill_switch::prepare(&built.config, peers, &hosts, lan, &state.paths.run_dir).await?;
            // The list's endpoints for the helper's delay test (see the function).
            super::kill_switch::write_probe_scope(&all_servers, &state.paths.run_dir).map_err(CmdError::io)?;
            Some(path)
        } else {
            if super::kill_switch::armed() { return Err(CmdError::core("Disable the active Kill Switch in Settings first")); }
            None
        };
        #[cfg(not(any(target_os = "macos", windows)))]
        let policy: Option<std::path::PathBuf> = None;
        let log_mark = logs::mark();
        let (stop, supervisor, mut exited, tailer, engine_children) =
            launch(app, tun, &config_path, &engines, generation, policy.as_deref()).await?;

        let timeout = if tun { READY_TIMEOUT_TUN } else { READY_TIMEOUT };
        let mut ports = vec![metrics_port, mixed_port];
        ports.extend(engines.iter().map(|run| run.runtime.port));
        let ready_log = (cfg!(any(target_os = "macos", windows)) && tun).then(|| state.paths.run_dir.join("core.log"));
        if let Err(err) = wait_ready(&ports, &mut exited, timeout, ready_log.as_deref()).await {
            let _ = stop.send(());
            let _ = supervisor.await;
            stop_engines(engine_children).await;
            if let Some(tailer) = tailer {
                tailer.abort();
            }
            let dns_failure = match ready_log.as_deref() {
                Some(path) => tokio::fs::read(path).await.ok().and_then(|bytes| {
                    String::from_utf8_lossy(&bytes).lines().rev()
                        .find_map(|line| Some((TunFailure::parse(line)?, line.to_owned())))
                }),
                None => None,
            };
            // The tailer may be stopped before it reads the core's last words
            // ("Failed to start: ... failed to add system route"): the file has
            // them.
            let log_failure = match ready_log.as_deref() {
                Some(path) => tokio::fs::read(path).await.ok().and_then(|bytes| logs::last_error_line(&String::from_utf8_lossy(&bytes))),
                None => None,
            };
            // The technical line stays in the log (the helper wrote it there);
            // the user gets a dedicated, localized code instead of the OS text.
            let tun_failure = dns_failure.as_ref().map(|(failure, _)| *failure);
            if let Some((_, line)) = &dns_failure {
                logs::push(app, &format!("[Error] {line}"));
            }
            let reason = dns_failure
                .map(|(_, line)| line)
                .or(log_failure)
                .or_else(|| logs::last_problem(&state.logs.lock().unwrap(), log_mark));
            let reason = reason.unwrap_or(err);
            // A chain whose hop does not answer fails the same way as a dead
            // resolver: say which chain to look at.
            let chains = match server {
                Some(server) => {
                    let store = state.store.lock().unwrap();
                    uniray_core::nodes::chain_labels(server, &store.data.servers, settings)
                }
                None => Vec::new(),
            };
            return Err(start_error(tun_failure, &chains.join(", "), reason));
        }

        let mut system_proxy = false;
        if settings.proxy_auth {
            // System proxy settings carry no password, so apps would only
            // get "authentication required" from the proxy.
            if !tun {
                logs::push(app, "[Info] the local proxy requires a password, so the system proxy is left unset");
            }
        } else if !tun {
            match sysproxy::set(mixed_port).await {
                Ok(()) => system_proxy = true,
                Err(err) => logs::push(app, &format!("[Warning] cannot set the system proxy: {err}")),
            }
        }

        Ok(Self {
            log_mark,
            stop: Some(stop),
            supervisor,
            tailer,
            stats: stats::spawn(app.clone(), stats::MetricsSource::Port(metrics_port), built.proxy_tags),
            system_proxy,
            mixed_port,
            engines: engine_children,
        })
    }

    /// Stops the core. Returns what went wrong tearing it down, if anything
    /// the user needs to know about; on desktop there is nothing of the kind.
    pub async fn stop(mut self, app: &AppHandle) -> Option<CmdError> {
        self.stats.abort();
        if self.system_proxy {
            if let Err(err) = sysproxy::reset().await {
                logs::push(app, &format!("[Warning] cannot reset the system proxy: {err}"));
            }
        }
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        let _ = self.supervisor.await;
        // After Xray, which has nothing to send them any more.
        stop_engines(std::mem::take(&mut self.engines)).await;
        if let Some(tailer) = self.tailer.take() {
            // Let it pick up the core's last words first.
            tokio::time::sleep(Duration::from_millis(500)).await;
            tailer.abort();
        }
        let run_dir = &app.state::<App>().paths.run_dir;
        let _ = std::fs::remove_file(run_dir.join("config.json"));
        let _ = std::fs::remove_file(run_dir.join(XRAY_PID_FILE));
        // An engine removes its config once read; not if it never started.
        for entry in std::fs::read_dir(run_dir).into_iter().flatten().flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if (name.starts_with("engine-") && name.ends_with(".json")) || (name.starts_with("corp-") && name.ends_with(".reconnect")) {
                let _ = std::fs::remove_file(entry.path());
            }
        }
        None
    }
}

/// What the user is told about a failed start. The chains are worth a look
/// only when it is the way through the server that does not answer.
fn start_error(tun: Option<TunFailure>, chains: &str, reason: String) -> CmdError {
    match tun {
        Some(TunFailure::Server) if chains.is_empty() => CmdError::new("tunDns", ""),
        Some(TunFailure::Server) => CmdError::new("tunDnsChain", chains),
        Some(TunFailure::Tunnel) => CmdError::new("tunSilent", ""),
        Some(TunFailure::Adapter) => CmdError::new("tunAdapter", ""),
        Some(TunFailure::Other) => CmdError::core(reason),
        None if chains.is_empty() => CmdError::core(reason),
        None => CmdError::new("coreChain", format!("{chains}\n{reason}")),
    }
}

#[cfg(test)]
#[test]
fn a_failed_start_blames_the_server_only_when_the_tunnel_works() {
    let told = |tun, chains| {
        let error = start_error(tun, chains, "why".into());
        (error.code, error.message)
    };
    assert_eq!(told(Some(TunFailure::Server), ""), ("tunDns", String::new()));
    assert_eq!(told(Some(TunFailure::Server), "A → B"), ("tunDnsChain", "A → B".into()));
    for chains in ["", "A → B"] {
        assert_eq!(told(Some(TunFailure::Tunnel), chains), ("tunSilent", String::new()));
        assert_eq!(told(Some(TunFailure::Adapter), chains), ("tunAdapter", String::new()));
        assert_eq!(told(Some(TunFailure::Other), chains), ("core", "why".into()));
    }
    assert_eq!(told(None, ""), ("core", "why".into()));
    assert_eq!(told(None, "A → B"), ("coreChain", "A → B\nwhy".into()));
}

/// The DNS servers the system uses now: the network's, as it gave them.
pub async fn system_dns() -> Vec<String> {
    tauri::async_runtime::spawn_blocking(read_system_dns).await.unwrap_or_default()
}

#[cfg(unix)]
fn read_system_dns() -> Vec<String> {
    use crate::network::{provider_dns, resolv_conf_servers};
    // While a TUN run is up (and after one that could not put the DNS back)
    // the services' DNS is the tunnel's address, and /etc/resolv.conf with
    // it: reconnecting would take that for the network's. What DHCP gave the
    // physical interface stays the network's own.
    #[cfg(target_os = "macos")]
    if let Some(server) = dhcp_dns() {
        return vec![server];
    }
    // With systemd-resolved /etc/resolv.conf names only its local stub; the
    // network's servers are in the other file. macOS keeps /etc/resolv.conf
    // current itself.
    for path in ["/run/systemd/resolve/resolv.conf", "/etc/resolv.conf"] {
        if let Ok(text) = std::fs::read_to_string(path) {
            let servers = resolv_conf_servers(&text);
            if provider_dns(&servers).is_some() {
                return servers;
            }
        }
    }
    Vec::new()
}

/// The DNS server DHCP gave the physical interface (`ipconfig getoption`
/// names the first), whatever the network service is set to now.
#[cfg(target_os = "macos")]
fn dhcp_dns() -> Option<String> {
    let uplink = crate::uplink::detect()?;
    let output = std::process::Command::new("/usr/sbin/ipconfig")
        .args(["getoption", &uplink.name, "domain_name_server"])
        .output()
        .ok()?;
    let servers = String::from_utf8_lossy(&output.stdout).split_whitespace().map(str::to_owned).collect::<Vec<_>>();
    crate::network::provider_dns(&servers).map(|ip| ip.to_string())
}

/// Whether a new interface may have an IPv6 address: on Linux not where
/// IPv6 is turned off (`net.ipv6.conf.default.disable_ipv6`, or no IPv6 at
/// all), which Xray's TUN would fail on.
#[cfg(target_os = "linux")]
fn system_has_ipv6() -> bool {
    std::fs::read_to_string("/proc/sys/net/ipv6/conf/default/disable_ipv6").is_ok_and(|value| value.trim() == "0")
}

#[cfg(not(target_os = "linux"))]
fn system_has_ipv6() -> bool {
    true
}

#[cfg(windows)]
fn read_system_dns() -> Vec<String> {
    use windows_sys::Win32::NetworkManagement::IpHelper::{GetNetworkParams, FIXED_INFO_W2KSP1, IP_ADDR_STRING};

    let mut size = 0u32;
    // SAFETY: a size query with no buffer.
    unsafe { GetNetworkParams(std::ptr::null_mut(), &mut size) };
    if size == 0 {
        return Vec::new();
    }
    // u64s, so that the structure (it holds pointers) is aligned.
    let mut buffer = vec![0u64; (size as usize).div_ceil(8)];
    // SAFETY: the buffer holds `size` bytes.
    if unsafe { GetNetworkParams(buffer.as_mut_ptr().cast(), &mut size) } != 0 {
        return Vec::new();
    }
    // SAFETY: GetNetworkParams filled the buffer with a FIXED_INFO, whose
    // list of servers points into the same buffer.
    let info = unsafe { &*buffer.as_ptr().cast::<FIXED_INFO_W2KSP1>() };
    let mut servers = Vec::new();
    let mut node: *const IP_ADDR_STRING = &info.DnsServerList;
    while !node.is_null() {
        // SAFETY: a node of the list GetNetworkParams wrote.
        let entry = unsafe { &*node };
        let text: Vec<u8> = entry.IpAddress.String.iter().map(|c| *c as u8).take_while(|c| *c != 0).collect();
        servers.push(String::from_utf8_lossy(&text).into_owned());
        node = entry.Next;
    }
    servers
}

/// An engine's config in the run directory, see `uniray_core::engine`.
fn engine_config_name(index: usize) -> String {
    format!("engine-{index}.json")
}

async fn stop_engines(engines: Vec<Supervised>) {
    for (stop, supervisor) in engines {
        let _ = stop.send(());
        let _ = supervisor.await;
    }
}

type Launched = (
    oneshot::Sender<()>,
    JoinHandle<()>,
    watch::Receiver<bool>,
    Option<JoinHandle<()>>,
    Vec<Supervised>,
);

/// Starts the core: directly in proxy mode, through the elevated helper in
/// TUN mode (pkexec on Linux, UAC on Windows), and the engines with it.
async fn launch(
    app: &AppHandle,
    tun: bool,
    config_path: &Path,
    engines: &[&EngineRun],
    generation: u64,
    _policy: Option<&Path>,
) -> CmdResult<Launched> {
    let state = app.state::<App>();
    let engine_configs: Vec<std::path::PathBuf> =
        (0..engines.len()).map(|index| state.paths.run_dir.join(engine_config_name(index))).collect();
    if tun {
        // The helper tells the engines Xray's pid once it has started it.
        #[cfg(any(windows, target_os = "macos"))]
        for (run, path) in engines.iter().zip(&engine_configs) {
            write_private(path, &run.config_for(&Peers::Pids(Vec::new()), false)).map_err(CmdError::io)?;
        }
        #[cfg(any(windows, target_os = "macos"))]
        {
            let engines: Vec<(&str, &Path)> =
                engines.iter().zip(&engine_configs).map(|(run, path)| (run.mode, path.as_path())).collect();
            return spawn_elevated(app, config_path, &engines, generation, _policy).await;
        }
        #[cfg(not(any(windows, target_os = "macos")))]
        {
            let launch = root_launch(app, config_path, engines, &engine_configs)?;
            let mut command = Command::new("pkexec");
            command
                .args(&launch.args)
                // An AppImage points the loader at its own, older glib; the
                // system's polkit does not load with it when pkexec is not
                // setuid-cleaned (started as root).
                .env_remove("LD_LIBRARY_PATH")
                .env_remove("LD_PRELOAD")
                .stdin(Stdio::piped());
            let (stop, supervisor, exited, _) = spawn_supervised(app, command, Some(generation))?;
            return Ok((stop, supervisor, exited, None, Vec::new()));
        }
    }

    let command = xray_command(&state.paths.xray, config_path, &state.paths.assets);
    let (stop, supervisor, exited, xray_pid) = spawn_supervised(app, command, Some(generation))?;
    // Remembered so that the next start can stop it if this run never does:
    // on macOS nothing takes the core down with a killed app.
    #[cfg(unix)]
    if let Some(pid) = xray_pid {
        let _ = write_private(&state.paths.run_dir.join(XRAY_PID_FILE), pid.to_string().as_bytes());
    }
    // Started after Xray, so that their configs name Xray's process. Xray
    // only connects to them for traffic, which waits for `wait_ready`.
    let mut children = Vec::new();
    for (run, path) in engines.iter().zip(&engine_configs) {
        let spawned = write_private(path, &run.config_for(&Peers::Pids(xray_pid.into_iter().collect()), false))
            .map_err(CmdError::io)
            .and_then(|()| {
                let mut command = Command::new(&state.paths.engine);
                command.arg(run.mode).arg("--config").arg(path).stdin(Stdio::piped());
                #[cfg(windows)]
                command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
                spawn_supervised(app, command, Some(generation))
            });
        match spawned {
            Ok((engine_stop, engine_supervisor, _, _)) => children.push((engine_stop, engine_supervisor)),
            Err(err) => {
                let _ = stop.send(());
                let _ = supervisor.await;
                stop_engines(children).await;
                return Err(err);
            }
        }
    }
    Ok((stop, supervisor, exited, None, children))
}

/// What the elevated helper is started with on Linux: everything root runs or
/// reads is first copied by root into its own directory and checked against
/// digests taken here (see `root_stage`), so none of it is trusted from where
/// the user can write. Also covers an AppImage's FUSE mount, which root cannot
/// read.
#[cfg(not(any(windows, target_os = "macos")))]
struct RootLaunch {
    /// The `pkexec` arguments: the script and everything it needs.
    args: Vec<std::ffi::OsString>,
}

#[cfg(not(any(windows, target_os = "macos")))]
fn root_launch(
    app: &AppHandle,
    config_path: &Path,
    engines: &[&EngineRun],
    engine_configs: &[PathBuf],
) -> CmdResult<RootLaunch> {
    use std::ffi::OsString;
    use std::os::unix::fs::MetadataExt;

    use super::root_stage::{root_dir, stage, Item, Source, SCRIPT};

    let paths = &app.state::<App>().paths;
    let uid = std::fs::metadata(&paths.run_dir).map_err(CmdError::io)?.uid();
    let root = root_dir(uid);
    let name_of = |path: &Path| -> CmdResult<String> {
        path.file_name().map(|name| name.to_string_lossy().into_owned()).ok_or_else(|| CmdError::core("a binary path has no file name"))
    };
    let (has_ovpn, has_cp) = (paths.ovpn.is_file(), paths.cp.is_file());
    let mut binaries = vec![paths.helper.as_path(), &paths.xray, &paths.engine, &paths.naive];
    if has_ovpn {
        binaries.push(&paths.ovpn);
    }
    if has_cp {
        binaries.push(&paths.cp);
    }
    // The engines' configs name their binaries by the root-owned copies.
    let in_root = |path: &Path, present: bool| if present { root.join(path.file_name().unwrap_or_default()) } else { path.to_path_buf() };
    let mut config_bytes = Vec::new();
    for (run, path) in engines.iter().zip(engine_configs) {
        let mut run = (*run).clone();
        run.set_naive_binary(&in_root(&paths.naive, true));
        run.set_ovpn_binary(&in_root(&paths.ovpn, has_ovpn));
        run.set_cp_binary(&in_root(&paths.cp, has_cp));
        let bytes = run.config_for(&Peers::Pids(Vec::new()), false);
        write_private(path, &bytes).map_err(CmdError::io)?;
        config_bytes.push((name_of(path)?, bytes));
    }
    let xray_config = std::fs::read(config_path).map_err(CmdError::io)?;

    let mut items: Vec<Item> = Vec::new();
    for binary in &binaries {
        items.push(Item { rel: name_of(binary)?, source: Source::Path(binary), mode: 0o755 });
    }
    items.push(Item { rel: name_of(config_path)?, source: Source::Bytes(&xray_config), mode: 0o600 });
    for (rel, bytes) in &config_bytes {
        items.push(Item { rel: rel.clone(), source: Source::Bytes(bytes), mode: 0o600 });
    }
    let asset_files: Vec<(String, PathBuf)> = std::fs::read_dir(&paths.assets)
        .map_err(CmdError::io)?
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
        .map(|entry| (format!("assets/{}", entry.file_name().to_string_lossy()), entry.path()))
        .collect();
    for (rel, path) in &asset_files {
        items.push(Item { rel: rel.clone(), source: Source::Path(path), mode: 0o644 });
    }
    let stage_dir = paths.run_dir.join("elevated");
    let staged = stage(&stage_dir, &items).map_err(CmdError::io)?;

    let mut args: Vec<OsString> = vec![
        "/bin/sh".into(), "-c".into(), SCRIPT.into(), "sh".into(),
        root.clone().into_os_string(), stage_dir.into_os_string(), staged.manifest.into(),
        name_of(&paths.helper)?.into(),
        root.join(name_of(&paths.xray)?).into_os_string(),
        root.join(name_of(config_path)?).into_os_string(),
        root.join("assets").into_os_string(),
    ];
    for ((run, _), (rel, _)) in engines.iter().zip(engine_configs).zip(&config_bytes) {
        args.push("--engine".into());
        args.push(root.join(name_of(&paths.engine)?).into_os_string());
        args.push(run.mode.into());
        args.push(root.join(rel).into_os_string());
    }
    Ok(RootLaunch { args })
}

/// TUN on Windows and macOS. Follow the elevated worker's log and ask it
/// to stop through a stop file on Windows or the service connection on macOS.
#[cfg(any(windows, target_os = "macos"))]
async fn spawn_elevated(
    app: &AppHandle,
    config_path: &Path,
    engines: &[(&str, &Path)],
    generation: u64,
    policy: Option<&Path>,
) -> CmdResult<Launched> {
    use std::sync::Arc;
    use super::elevated::{LaunchError, Process};

    let state = app.state::<App>();
    let run_dir = state.paths.run_dir.clone();
    #[cfg(windows)]
    let stop_file = run_dir.join("helper.stop");
    let log_file = run_dir.join("core.log");
    #[cfg(windows)]
    let _ = std::fs::remove_file(&stop_file);
    // The previous run's log holds why it failed, and the UI reports only
    // that the core did not start. Keep one log back as `core.prev.log`.
    let previous_log = run_dir.join("core.prev.log");
    let _ = std::fs::remove_file(&previous_log);
    match std::fs::rename(&log_file, &previous_log) {
        Ok(()) => (),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => (),
        Err(err) => logs::push(app, &format!("[Warning] cannot keep the previous core log: {err}")),
    }
    write_private(&log_file, b"").map_err(CmdError::io)?;

    let helper = state.paths.helper.clone();
    #[cfg(windows)]
    let launched = {
        use std::ffi::{OsStr, OsString};
        let mut args: Vec<OsString> = vec![
            state.paths.xray.clone().into_os_string(),
            config_path.as_os_str().to_owned(),
            state.paths.assets.clone().into_os_string(),
            std::process::id().to_string().into(),
            stop_file.clone().into_os_string(),
            log_file.clone().into_os_string(),
        ];
        if let Some(path) = policy {
            args.extend(["--kill-switch".into(), path.as_os_str().into()]);
        }
        for (mode, config) in engines {
            args.extend(["--engine".into(), state.paths.engine.clone().into_os_string(), (*mode).into(), (*config).into()]);
        }
        tauri::async_runtime::spawn_blocking(move || {
            let args: Vec<&OsStr> = args.iter().map(OsString::as_os_str).collect();
            Process::launch(&helper, &args)
        })
    };
    #[cfg(target_os = "macos")]
    let launched = {
        let config = config_path.to_path_buf();
        let log = log_file.clone();
        let policy = policy.map(Path::to_path_buf);
        let engines: Vec<_> = engines.iter().map(|(mode, path)| ((*mode).to_owned(), path.to_path_buf())).collect();
        tauri::async_runtime::spawn_blocking(move || {
            let engines: Vec<_> = engines.iter().map(|(mode, path)| (mode.as_str(), path.as_path())).collect();
            Process::launch(&helper, &config, &log, policy.as_deref(), &engines)
        })
    };
    let launched = launched
    .await
    .map_err(|err| CmdError::core(err.to_string()))?;
    let process = Arc::new(launched.map_err(|err| match err {
        LaunchError::Cancelled => CmdError::new("elevationCancelled", "administrator rights were not granted"),
        LaunchError::Failed(message) => CmdError::core(format!("cannot start the helper: {message}")),
    })?);

    let tailer = logs::tail(app.clone(), vec![log_file]);
    let (stop_tx, stop_rx) = oneshot::channel::<()>();
    let (exited_tx, exited_rx) = watch::channel(false);
    let app = app.clone();
    let supervisor = tauri::async_runtime::spawn(async move {
        let waiter = {
            let process = process.clone();
            tauri::async_runtime::spawn_blocking(move || process.wait(None))
        };
        tokio::select! {
            _ = waiter => {
                let app = app.clone();
                tauri::async_runtime::spawn(async move { super::on_core_exit(&app, generation).await });
            }
            // Resolves on an explicit stop and when the trigger is dropped.
            _ = stop_rx => {
                #[cfg(windows)]
                let _ = std::fs::write(&stop_file, b"stop");
                #[cfg(target_os = "macos")]
                process.terminate();
                let timeout = HELPER_STOP_TIMEOUT.as_millis() as u32;
                let waiting = process.clone();
                let ended = tauri::async_runtime::spawn_blocking(move || waiting.wait(Some(timeout)))
                    .await
                    .unwrap_or(false);
                if !ended {
                    process.terminate();
                }
            }
        }
        let _ = exited_tx.send(true);
    });
    Ok((stop_tx, supervisor, exited_rx, Some(tailer), Vec::new()))
}

fn xray_command(xray: &std::path::Path, config: &std::path::Path, assets: &std::path::Path) -> Command {
    let mut command = Command::new(xray);
    command
        .arg("run")
        .arg("-c")
        .arg(config)
        .env("XRAY_LOCATION_ASSET", assets)
        .stdin(Stdio::null());
    // No console window for the core on Windows.
    #[cfg(windows)]
    command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    // If the app is killed or crashes, take Xray down with it: an orphaned
    // core would keep the proxy port busy for the next start. (On Windows a
    // job object does the same, see `bind_to_app`.) The signal comes when the
    // *thread* that spawned the child ends, so children are spawned from the
    // async runtime's long-lived workers only (see mcp.rs).
    #[cfg(target_os = "linux")]
    // SAFETY: prctl is async-signal-safe and touches no shared state.
    unsafe {
        command.pre_exec(|| {
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
            Ok(())
        });
    }
    command
}

/// Puts the child into a job object that kills its processes when the app's
/// handle to it closes, which Windows does when the app exits for any reason.
#[cfg(windows)]
fn bind_to_app(child: &Child) {
    use std::sync::OnceLock;
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation, SetInformationJobObject,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };

    static JOB: OnceLock<usize> = OnceLock::new();
    // SAFETY: plain Win32 calls on handles this process owns; the job handle
    // is deliberately kept open for the life of the process.
    let job = *JOB.get_or_init(|| unsafe {
        let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            (&info as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
            std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        );
        job as usize
    });
    if let Some(handle) = child.raw_handle() {
        // SAFETY: the handle belongs to our live child.
        unsafe {
            AssignProcessToJobObject(job as _, handle as _);
        }
    }
}

/// Spawns the core, forwards its output to the log and supervises it.
///
/// Returns the stop trigger, the supervising task, a flag that turns true
/// once the process is gone and its pid. With `generation` set, an exit that
/// nobody asked for is reported through [`super::on_core_exit`].
fn spawn_supervised(
    app: &AppHandle,
    mut command: Command,
    generation: Option<u64>,
) -> CmdResult<Spawned> {
    // Only a real run is logged; an unread pipe would eventually block a probe.
    let output = || if generation.is_some() { Stdio::piped() } else { Stdio::null() };
    command.stdout(output()).stderr(output()).kill_on_drop(true);
    let program = command.as_std().get_program().to_string_lossy().into_owned();
    let mut child = command
        .spawn()
        .map_err(|err| CmdError::core(format!("cannot start {program}: {err}")))?;
    #[cfg(windows)]
    bind_to_app(&child);
    let pid = child.id();

    forward_output(app, child.stdout.take());
    forward_output(app, child.stderr.take());
    let stdin = child.stdin.take();
    let (stop_tx, stop_rx) = oneshot::channel();
    let (exited_tx, exited_rx) = watch::channel(false);
    let app = app.clone();
    let supervisor = tauri::async_runtime::spawn(async move {
        supervise(&app, child, stdin, stop_rx, generation).await;
        let _ = exited_tx.send(true);
    });
    Ok((stop_tx, supervisor, exited_rx, pid))
}

async fn supervise(
    app: &AppHandle,
    mut child: Child,
    stdin: Option<ChildStdin>,
    stop: oneshot::Receiver<()>,
    generation: Option<u64>,
) {
    tokio::select! {
        _ = child.wait() => {
            if let Some(generation) = generation {
                // Not awaited: the handler stops this very task's `Running`.
                let app = app.clone();
                tauri::async_runtime::spawn(async move { super::on_core_exit(&app, generation).await });
            }
        }
        // Resolves on an explicit stop and when the trigger is dropped.
        _ = stop => match stdin {
            // The helper runs as root and cannot be signalled; closing its
            // stdin makes it stop Xray, which removes the interface and routes.
            // The engine, too, exits when its stdin closes.
            Some(stdin) => {
                drop(stdin);
                if tokio::time::timeout(HELPER_STOP_TIMEOUT, child.wait()).await.is_err() {
                    let _ = child.start_kill();
                }
            }
            None => {
                let _ = child.kill().await;
            }
        },
    }
}

fn forward_output(app: &AppHandle, stream: Option<impl AsyncRead + Unpin + Send + 'static>) {
    let Some(stream) = stream else { return };
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let mut lines = BufReader::new(stream).lines();
        let mut sniffed = uniray_core::sniffed::Sniffed::default();
        while let Ok(Some(line)) = lines.next_line().await {
            logs::feed(&app, &mut sniffed, &line);
        }
    });
}

/// Waits until every port accepts connections, failing early when the process
/// exits first.
async fn wait_ready(
    ports: &[u16], exited: &mut watch::Receiver<bool>, timeout: Duration, ready_log: Option<&Path>,
) -> Result<(), String> {
    let deadline = Instant::now() + timeout;
    loop {
        if *exited.borrow() {
            return Err("the core exited during startup".into());
        }
        let mut ready = true;
        for port in ports {
            ready &= TcpStream::connect((Ipv4Addr::LOCALHOST, *port)).await.is_ok();
        }
        if ready {
            ready = match ready_log {
                None => true,
                Some(path) => tokio::fs::read(path).await.is_ok_and(|log| {
                    log.split(|byte| *byte == b'\n').any(|line| {
                        line.strip_suffix(b"\r").unwrap_or(line) == b"uniray-helper: TUN DNS ready"
                    })
                }),
            };
        }
        if ready {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err("the core did not become ready in time".into());
        }
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_millis(100)) => {}
            _ = exited.changed() => {}
        }
    }
}

#[cfg(test)]
#[tokio::test]
async fn tun_readiness_waits_for_dns_even_when_local_ports_are_open() {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let log = std::env::temp_dir().join(format!("uniray-tun-ready-{}.log", std::process::id()));
    let (_running, mut exited) = watch::channel(false);
    std::fs::write(&log, b"core started\n").unwrap();
    let without_dns = wait_ready(&[port], &mut exited, Duration::from_millis(120), Some(&log)).await;
    std::fs::write(&log, b"\xff\nuniray-helper: TUN DNS ready\r\n").unwrap();
    let with_dns = wait_ready(&[port], &mut exited, Duration::from_secs(1), Some(&log)).await;
    std::fs::remove_file(log).unwrap();
    assert!(without_dns.is_err());
    assert!(with_dns.is_ok());
}

/// The proxy-mode core's pid, in the run directory while it runs.
const XRAY_PID_FILE: &str = "xray.pid";

/// Stops the core a previous run left behind, if it is still there.
///
/// Only a process that is still our `uniray-xray` is signalled: the pid may
/// have been reused since.
#[cfg(unix)]
pub(crate) async fn reap_stale_core(run_dir: &Path) {
    let path = run_dir.join(XRAY_PID_FILE);
    let Ok(text) = std::fs::read_to_string(&path) else { return };
    let _ = std::fs::remove_file(&path);
    let Ok(pid) = text.trim().parse::<libc::pid_t>() else { return };
    if pid <= 1 || !is_our_core(pid).await {
        return;
    }
    // SAFETY: plain signals to a process checked to be our own core.
    unsafe { libc::kill(pid, libc::SIGTERM) };
    for _ in 0..30 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        // SAFETY: signal 0 only checks that the process exists.
        if unsafe { libc::kill(pid, 0) } != 0 {
            return;
        }
    }
    // SAFETY: as above.
    unsafe { libc::kill(pid, libc::SIGKILL) };
    tokio::time::sleep(Duration::from_millis(200)).await;
}

/// Whether `pid` runs a binary named `uniray-xray`.
#[cfg(unix)]
async fn is_our_core(pid: libc::pid_t) -> bool {
    let Ok(output) = Command::new("ps").args(["-p", &pid.to_string(), "-o", "comm="]).output().await else {
        return false;
    };
    let comm = String::from_utf8_lossy(&output.stdout);
    let comm = comm.trim();
    output.status.success() && Path::new(comm).file_name().is_some_and(|name| name == "uniray-xray")
}

fn port_is_free(port: u16) -> bool {
    TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, port))).is_ok()
}

/// Measures the delay of each server: the time of one HTTPS request through
/// it, in milliseconds, or `-1` when it fails. `on_result` is called as the
/// results arrive.
///
/// A throwaway Xray process exposes one local SOCKS port per server, so the
/// measurement does not disturb the live connection.
pub async fn measure_delays(
    app: &AppHandle,
    servers: Vec<Server>,
    on_result: impl Fn(&str, i64) + Sync,
) -> CmdResult<()> {
    let settings = app.state::<App>().store.lock().unwrap().data.settings.clone();
    if settings.delay_test_mode == uniray_core::model::DelayTestMode::Tcp {
        #[cfg(any(target_os = "macos", windows))]
        if super::kill_switch::armed() {
            tcp_delays_past_kill_switch(app, &servers, &on_result).await;
            return Ok(());
        }
        for batch in servers.chunks(PROBE_BATCH) {
            if crate::app::test_cancelled(app) {
                break;
            }
            join_all(batch.iter().map(|server| async {
                let delay = super::tcp_rtt(&server.address, server.port, super::PROBE_TIMEOUT).await;
                on_result(&server.id, delay);
            }))
            .await;
        }
        return Ok(());
    }

    let (servers, engine_servers): (Vec<Server>, Vec<Server>) =
        servers.into_iter().partition(|server| server.source.is_xray());
    super::probe_engines(app, &engine_servers, &on_result).await;
    // A provider's config runs as a whole, in a core of its own (see
    // `config::build_probe_config`); the rest share a core per batch.
    let all_servers = app.state::<App>().store.lock().unwrap().data.servers.clone();
    let (own_core, servers): (Vec<Server>, Vec<Server>) =
        servers.into_iter().partition(|server| config::probe_needs_own_core(server, &all_servers, &settings));
    for batch in own_core.chunks(OWN_CORE_PROBES_AT_ONCE) {
        if crate::app::test_cancelled(app) {
            return Ok(());
        }
        join_all(batch.iter().map(|server| async {
            if let Err(err) = probe_own_core(app, server, &settings, &on_result).await {
                logs::push(app, &format!("[Warning] delay test of {}: {}", server.name, err.message));
                on_result(&server.id, -1);
            }
        }))
        .await;
    }
    for batch in servers.chunks(PROBE_BATCH) {
        if crate::app::test_cancelled(app) {
            return Ok(());
        }
        if let Err(err) = probe_batch(app, batch, &settings, &on_result).await {
            logs::push(app, &format!("[Warning] delay test failed: {}", err.message));
            // One server whose config the core refuses (an unencrypted vless to a
            // public address, say) fails the whole batch. Try the servers one by
            // one so that the valid ones still get their delay.
            if batch.len() > 1 {
                for server in batch {
                    if probe_batch(app, std::slice::from_ref(server), &settings, &on_result).await.is_err() {
                        on_result(&server.id, -1);
                    }
                }
            } else {
                on_result(&batch[0].id, -1);
            }
        }
    }
    Ok(())
}

/// TCP delays with the Kill Switch armed. A socket of the app, bound to the
/// physical interface, is dropped by PF and by the firewall, and an unbound one
/// is answered by the TUN's own stack in a few milliseconds. So the helper
/// connects (`uniray-helper --tcp-rtt`: bound to the uplink, a handshake and
/// nothing more) and times it: on macOS the service runs it in the core group,
/// on Windows the app runs the helper's program, which the firewall lets out.
/// Names are resolved here; the helper gets addresses. Without a helper that
/// can do it (an older installed one) the delay is `-1`, not a number from
/// somewhere else.
#[cfg(any(target_os = "macos", windows))]
async fn tcp_delays_past_kill_switch(app: &AppHandle, servers: &[Server], on_result: &(impl Fn(&str, i64) + Sync)) {
    let helper = app.state::<App>().paths.helper.clone();
    let Some(uplink) = crate::uplink::detect() else {
        logs::push(app, "[Warning] TCP delay under the Kill Switch: no physical network interface found");
        servers.iter().for_each(|server| on_result(&server.id, -1));
        return;
    };
    let mut warned = false;
    for batch in servers.chunks(PROBE_BATCH) {
        if crate::app::test_cancelled(app) {
            return;
        }
        // At most two addresses per server (the helper takes 64 per request).
        let resolved = join_all(batch.iter().map(|server| async {
            let found = tokio::time::timeout(PROBE_TIMEOUT, tokio::net::lookup_host((server.address.as_str(), server.port))).await;
            let mut addrs: Vec<SocketAddr> = match found {
                Ok(Ok(addrs)) => addrs.filter(helper_may_probe).collect(),
                _ => Vec::new(),
            };
            #[cfg(windows)]
            addrs.retain(SocketAddr::is_ipv4);
            addrs.sort_by_key(|addr| addr.is_ipv6());
            addrs.dedup();
            addrs.truncate(2);
            addrs
        }))
        .await;
        let targets: Vec<(std::net::IpAddr, u16)> =
            resolved.iter().flatten().map(|addr| (addr.ip(), addr.port())).collect();
        let (helper, uplink) = (helper.clone(), uplink.clone());
        let answer = if targets.is_empty() {
            Ok(Vec::new())
        } else {
            let targets = targets.clone();
            tokio::task::spawn_blocking(move || helper_tcp_rtt(&helper, &uplink, &targets, PROBE_TIMEOUT))
                .await
                .unwrap_or_else(|err| Err(err.to_string()))
        };
        let delays = match answer {
            Ok(delays) => delays,
            Err(err) => {
                if !warned {
                    logs::push(app, &format!("[Warning] TCP delay under the Kill Switch is unavailable ({err}); update the helper: reconnect once to install the current one"));
                    warned = true;
                }
                vec![None; targets.len()]
            }
        };
        let mut delays = delays.into_iter();
        for (server, addrs) in batch.iter().zip(&resolved) {
            let best = delays.by_ref().take(addrs.len()).flatten().min();
            on_result(&server.id, best.map_or(-1, i64::from));
        }
    }
}

/// What the helper agrees to connect to: the same rule as its own
/// (`tcp_rtt::allowed` there), so that one odd address does not fail a batch.
#[cfg(any(target_os = "macos", windows))]
fn helper_may_probe(addr: &SocketAddr) -> bool {
    use std::net::IpAddr;
    let ip = match addr.ip() {
        IpAddr::V6(ip) => ip.to_ipv4_mapped().map_or(IpAddr::V6(ip), IpAddr::V4),
        ip => ip,
    };
    let link_local = match ip {
        IpAddr::V4(ip) => ip.is_link_local() || ip.is_broadcast(),
        IpAddr::V6(ip) => ip.is_unicast_link_local(),
    };
    addr.port() != 0 && !(ip.is_loopback() || ip.is_multicast() || ip.is_unspecified() || link_local)
}

#[cfg(target_os = "macos")]
fn helper_tcp_rtt(
    helper: &Path, uplink: &crate::uplink::Uplink, targets: &[(std::net::IpAddr, u16)], timeout: Duration,
) -> Result<Vec<Option<u32>>, String> {
    super::elevated::tcp_rtt(helper, &uplink.name, targets, timeout).map_err(|err| match err {
        super::elevated::LaunchError::Cancelled => "cancelled".to_owned(),
        super::elevated::LaunchError::Failed(message) => message,
    })
}

#[cfg(windows)]
fn helper_tcp_rtt(
    helper: &Path, uplink: &crate::uplink::Uplink, targets: &[(std::net::IpAddr, u16)], timeout: Duration,
) -> Result<Vec<Option<u32>>, String> {
    use std::io::Write;
    use std::os::windows::process::CommandExt;

    let source = uplink.address.ok_or("no IPv4 address on the physical interface")?;
    let request = serde_json::json!({
        "interface": uplink.name,
        "source": source.to_string(),
        "timeout_ms": u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX),
        "targets": targets,
    });
    let mut child = std::process::Command::new(helper)
        .arg("--tcp-rtt")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(0x0800_0000)
        .spawn()
        .map_err(|err| err.to_string())?;
    child
        .stdin
        .take()
        .ok_or("no stdin")?
        .write_all(request.to_string().as_bytes())
        .map_err(|err| err.to_string())?;
    let output = child.wait_with_output().map_err(|err| err.to_string())?;
    if !output.status.success() {
        return Err("the helper refused the request".into());
    }
    let delays: Vec<Option<u32>> = serde_json::from_slice(&output.stdout).map_err(|err| err.to_string())?;
    (delays.len() == targets.len()).then_some(delays).ok_or_else(|| "unexpected helper answer".into())
}

/// Provider configs probed at once: each is a core with its own balancer.
const OWN_CORE_PROBES_AT_ONCE: usize = 12;

/// The delay of a provider-config server through a core running its whole
/// config, see [`config::build_probe_config`]. `-1` is reported when the core
/// starts but the request fails.
async fn probe_own_core(
    app: &AppHandle, server: &Server, settings: &Settings, on_result: &(impl Fn(&str, i64) + Sync),
) -> CmdResult<()> {
    let port = free_port()?;
    let probe = config::build_probe_config(server, port, settings)?;
    let (core, mut exited) = ProbeCore::start(app, probe, &format!("probe-{port}.json"), true).await?;
    let ready = wait_ready(&[port], &mut exited, READY_TIMEOUT, None).await;
    if ready.is_ok() {
        on_result(&server.id, probe_delay(port, &settings.probe_url).await);
    }
    core.stop().await;
    ready.map_err(CmdError::core)
}

async fn probe_batch(
    app: &AppHandle,
    servers: &[Server],
    settings: &Settings,
    on_result: &(impl Fn(&str, i64) + Sync),
) -> CmdResult<()> {
    let state = app.state::<App>();
    let ports = servers.iter().map(|_| free_port()).collect::<CmdResult<Vec<u16>>>()?;
    let all_servers = state.store.lock().unwrap().data.servers.clone();
    let probe = config::build_probe_in(&servers.iter().collect::<Vec<_>>(), &all_servers, &ports, settings)?;

    let core = ProbeCore::start(app, probe, &format!("probe-{}.json", ports[0]), true).await;
    let (core, mut exited) = core?;
    let ready = wait_ready(&ports, &mut exited, READY_TIMEOUT, None).await;
    if ready.is_ok() {
        let probe_url = &settings.probe_url;
        join_all(servers.iter().zip(&ports).map(|(server, port)| async move {
            on_result(&server.id, probe_delay(*port, probe_url).await);
        }))
        .await;
    }
    core.stop().await;
    ready.map_err(CmdError::core)
}

/// The throwaway Xray of a delay test, and how it ends.
enum ProbeCore {
    /// The app's own child.
    Own { stop: oneshot::Sender<()>, supervisor: JoinHandle<()>, config: std::path::PathBuf },
    /// Run by the macOS service while the Kill Switch is armed: PF lets only
    /// the core's group out, and a child of the app is not in it. It ends when
    /// the connection drops; `_alive` keeps the exit flag a never-ending one.
    #[cfg(target_os = "macos")]
    Service { _process: super::elevated::Probe, _alive: watch::Sender<bool> },
}

impl ProbeCore {
    /// Starts it with `config`. `bind` sends its outbounds out of the physical
    /// interface instead of whatever the routes say (see
    /// [`bind_outbounds_to_uplink`]).
    async fn start(
        app: &AppHandle, mut config: serde_json::Value, file: &str, bind: bool,
    ) -> CmdResult<(Self, watch::Receiver<bool>)> {
        let state = app.state::<App>();
        #[cfg(any(target_os = "macos", windows))]
        if bind {
            bind_outbounds_to_uplink(&mut config);
        }
        #[cfg(target_os = "macos")]
        if bind {
            if super::kill_switch::armed() {
                let helper = state.paths.helper.clone();
                let started = tokio::task::spawn_blocking(move || super::elevated::Probe::start(&helper, &config))
                    .await
                    .map_err(|err| CmdError::core(err.to_string()))?;
                let process = started.map_err(|err| match err {
                    super::elevated::LaunchError::Cancelled => CmdError::core("the delay test was cancelled"),
                    super::elevated::LaunchError::Failed(message) => CmdError::core(message),
                })?;
                let (alive, exited) = watch::channel(false);
                return Ok((Self::Service { _process: process, _alive: alive }, exited));
            }
        }
        #[cfg(not(any(target_os = "macos", windows)))]
        let _ = bind;
        let path = state.paths.run_dir.join(file);
        let bytes = serde_json::to_vec(&config).map_err(|err| CmdError::core(err.to_string()))?;
        write_private(&path, &bytes).map_err(CmdError::io)?;
        let command = xray_command(&state.paths.xray, &path, &state.paths.assets);
        match spawn_supervised(app, command, None) {
            Ok((stop, supervisor, exited, _)) => Ok((Self::Own { stop, supervisor, config: path }, exited)),
            Err(err) => {
                let _ = std::fs::remove_file(path);
                Err(err)
            }
        }
    }

    async fn stop(self) {
        if let Self::Own { stop, supervisor, config } = self {
            let _ = stop.send(());
            let _ = supervisor.await;
            let _ = std::fs::remove_file(config);
        }
    }
}

/// Binds every outbound of a probe config to the physical interface (Xray's
/// `sockopt.interface`), so that its connection to a server is the machine's
/// own, past a TUN that would otherwise carry it through the live connection:
/// the delay is that of the server, not of the server behind the one in use.
/// Without an uplink nothing changes.
#[cfg(any(target_os = "macos", windows))]
fn bind_outbounds_to_uplink(config: &mut serde_json::Value) {
    if let Some(uplink) = crate::uplink::detect() {
        bind_outbounds(config, &uplink.name);
    }
}

#[cfg(any(target_os = "macos", windows, test))]
fn bind_outbounds(config: &mut serde_json::Value, interface: &str) {
    for outbound in config["outbounds"].as_array_mut().into_iter().flatten() {
        outbound["streamSettings"]["sockopt"]["interface"] = interface.into();
    }
}

#[cfg(test)]
#[test]
fn probe_outbounds_are_bound_to_the_uplink() {
    let mut config = serde_json::json!({
        "outbounds": [
            { "tag": "o0", "protocol": "vless", "streamSettings": { "network": "tcp", "sockopt": { "dialerProxy": "frag" } } },
            { "tag": "frag", "protocol": "freedom" },
        ],
    });
    bind_outbounds(&mut config, "en0");
    for outbound in config["outbounds"].as_array().unwrap() {
        assert_eq!(outbound["streamSettings"]["sockopt"]["interface"], "en0");
    }
    assert_eq!(config["outbounds"][0]["streamSettings"]["sockopt"]["dialerProxy"], "frag");
    assert_eq!(config["outbounds"][0]["streamSettings"]["network"], "tcp");
}

/// One engine delay probe, see [`super::probe_engines`].
pub(super) async fn run_engine_probe(app: &AppHandle, run: &EngineRun, probe_url: &str) -> i64 {
    let state = app.state::<App>();
    let config = state.paths.run_dir.join(format!("probe-engine-{}.json", run.runtime.port));
    if write_private(&config, &run.config_for(&Peers::Pids(Vec::new()), false)).is_err() {
        return -1;
    }
    let mut command = Command::new(&state.paths.engine);
    command
        .arg(run.mode)
        .arg("--config")
        .arg(&config)
        .arg("--probe")
        .arg(probe_url)
        .arg("--timeout")
        .arg(format!("{}s", PROBE_TIMEOUT.as_secs()))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    #[cfg(windows)]
    command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    // The engine's own timeout covers the request; this, a tunnel that never
    // comes up.
    let output = tokio::time::timeout(PROBE_TIMEOUT + Duration::from_secs(10), command.output()).await;
    // The engine removes it once read; not if it failed to start.
    let _ = std::fs::remove_file(&config);
    match output {
        Ok(Ok(output)) => super::parse_probe(&String::from_utf8_lossy(&output.stdout)),
        _ => -1,
    }
}

/// How many timed requests follow the warm-up in an HTTP delay test.
const PROBE_SAMPLES: usize = 3;

async fn probe_delay(port: u16, probe_url: &str) -> i64 {
    let Some(client) = reqwest::Proxy::all(format!("socks5h://127.0.0.1:{port}"))
        .ok()
        .and_then(|proxy| reqwest::Client::builder().proxy(proxy).build().ok())
    else {
        return -1;
    };
    // One client: the warm-up opens the connection the timed requests reuse.
    super::warm_median(PROBE_TIMEOUT, PROBE_SAMPLES, || async {
        let started = Instant::now();
        let response = client.get(probe_url).send().await.ok()?;
        response.status().is_success().then(|| started.elapsed().as_millis() as i64)
    })
    .await
}
