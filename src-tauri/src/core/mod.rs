//! Connection lifecycle. The platform module knows how to run the core
//! (a child process on desktop, the VPN service on mobile); this one keeps the
//! status the UI shows consistent with it.

#[cfg(any(target_os = "macos", windows))]
pub(crate) mod kill_switch;

#[cfg(desktop)]
mod desktop;
#[cfg(desktop)]
mod elevated;
#[cfg(all(desktop, unix))]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
mod root_stage;
#[cfg(mobile)]
mod mobile;

#[cfg(desktop)]
pub use desktop::{measure_delays, system_dns, Running};
#[cfg(all(desktop, unix))]
pub(crate) use desktop::reap_stale_core;
#[cfg(mobile)]
pub use mobile::{
    init_device, lan_address, list_apps, measure_delays, network_info, plugin, privilege_state, request_shizuku, set_keep_awake, system_colors,
    update_notification, InstalledApp, Running,
};

use std::net::{Ipv4Addr, SocketAddr, TcpListener};
use std::sync::atomic::Ordering;

use serde::Serialize;
use tauri::{AppHandle, Manager};
use uniray_core::corp::{CorpNetwork, CorpRun, Via, Way};
use uniray_core::engine::{self, EngineRun};
use uniray_core::model::{Mode, Server, Settings};

use crate::app::{emit_state, App};
use crate::error::{CmdError, CmdResult};
use crate::logs;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Status {
    #[default]
    Disconnected,
    Connecting,
    Connected,
    Disconnecting,
}

#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectionInfo {
    pub status: Status,
    pub server_id: Option<String>,
    pub mode: Mode,
    /// Unix seconds when the connection was established.
    pub since: Option<i64>,
    /// Why the last connection attempt failed or the connection dropped.
    pub error: Option<CmdError>,
    /// Port of the local SOCKS/HTTP inbound while connected.
    pub mixed_port: Option<u16>,
    /// The last reachability check of this connection.
    pub check: Option<crate::monitor::CheckResult>,
    /// The corporate networks' tunnels in this connection, by network id.
    pub corps: std::collections::BTreeMap<String, crate::corp::CorpStatus>,
}

/// Delay tests fetch this through each server. Shared by every platform so that
/// the same server reads the same everywhere.
#[allow(dead_code)]
pub(crate) const PROBE_URL: &str = "https://www.gstatic.com/generate_204";
/// How long one server gets before its delay test counts as a timeout.
pub(crate) const PROBE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(8);

/// Measures true TCP handshake round-trip time (RTT) to `host:port`.
/// Completing the TCP 3-way handshake (SYN -> SYN/ACK -> ACK) gives the exact network latency
/// to the server port and proves that the port is not blocked by censorship/firewall.
///
/// On desktop the socket is bound to the physical interface, past the TUN:
/// the TUN's userspace stack answers a handshake itself, which would read 1-7 ms
/// to a server that is 650 ms away. Without an uplink (no TUN, nothing found) it
/// is a plain connect. With the Kill Switch armed a bound socket of the app is
/// dropped by PF (and the firewall); `desktop::measure_delays` then has the
/// helper make the connects instead (`uniray-helper --tcp-rtt`).
pub async fn tcp_rtt(host: &str, port: u16, timeout: std::time::Duration) -> i64 {
    let target = format!("{host}:{port}");
    #[cfg(desktop)]
    let uplink = crate::uplink::detect();
    let started = std::time::Instant::now();
    let connect = async {
        let addrs = tokio::net::lookup_host(&target).await.ok()?;
        for addr in addrs {
            #[cfg(desktop)]
            let connected = match &uplink {
                Some(uplink) => connect_bound(addr, uplink).await.is_ok(),
                None => tokio::net::TcpStream::connect(addr).await.is_ok(),
            };
            #[cfg(not(desktop))]
            let connected = tokio::net::TcpStream::connect(addr).await.is_ok();
            if connected {
                return Some(started.elapsed().as_millis() as i64);
            }
        }
        None
    };
    tokio::time::timeout(timeout, connect)
        .await
        .ok()
        .flatten()
        .unwrap_or(-1)
}

/// Connects to `addr` from the physical interface (IP_BOUND_IF on macOS,
/// SO_BINDTODEVICE on Linux, a source address on that interface on Windows),
/// as `direct_client` in commands.rs does for the speed test.
#[cfg(desktop)]
async fn connect_bound(addr: SocketAddr, uplink: &crate::uplink::Uplink) -> std::io::Result<()> {
    let socket = if addr.is_ipv4() { tokio::net::TcpSocket::new_v4()? } else { tokio::net::TcpSocket::new_v6()? };
    let sock = socket2::SockRef::from(&socket);
    #[cfg(target_os = "macos")]
    {
        let name = std::ffi::CString::new(uplink.name.as_str()).map_err(std::io::Error::other)?;
        // SAFETY: `name` is a NUL-terminated string.
        let index = std::num::NonZeroU32::new(unsafe { libc::if_nametoindex(name.as_ptr()) })
            .ok_or_else(std::io::Error::last_os_error)?;
        if addr.is_ipv4() { sock.bind_device_by_index_v4(Some(index))? } else { sock.bind_device_by_index_v6(Some(index))? }
    }
    #[cfg(target_os = "linux")]
    sock.bind_device(Some(uplink.name.as_bytes()))?;
    #[cfg(windows)]
    {
        // Only an IPv4 source address is known.
        let Some(source) = uplink.address.filter(|_| addr.is_ipv4()) else {
            return Err(std::io::Error::other("no IPv4 source address on the uplink"));
        };
        // The source address alone does not keep the connect out of the TUN
        // (its routes win for a public destination); IP_UNICAST_IF does.
        windows_unicast_if(&socket, &uplink.name)?;
        socket.bind(SocketAddr::from((source, 0)))?;
    }
    socket.connect(addr).await.map(drop)
}

/// Sends the socket's IPv4 traffic out of the adapter named `alias`.
#[cfg(all(desktop, windows))]
fn windows_unicast_if(socket: &tokio::net::TcpSocket, alias: &str) -> std::io::Result<()> {
    use std::os::windows::io::AsRawSocket;
    use windows_sys::Win32::NetworkManagement::IpHelper::{ConvertInterfaceAliasToLuid, ConvertInterfaceLuidToIndex};
    use windows_sys::Win32::NetworkManagement::Ndis::NET_LUID_LH;
    use windows_sys::Win32::Networking::WinSock::{setsockopt, IPPROTO_IP, IP_UNICAST_IF};

    let wide: Vec<u16> = alias.encode_utf16().chain([0]).collect();
    // SAFETY: plain data, filled in below.
    let mut luid: NET_LUID_LH = unsafe { std::mem::zeroed() };
    let mut index = 0u32;
    // SAFETY: `wide` is NUL-terminated; the output values are live.
    let found = unsafe {
        ConvertInterfaceAliasToLuid(wide.as_ptr(), &mut luid) == 0 && ConvertInterfaceLuidToIndex(&luid, &mut index) == 0
    };
    if !found {
        return Err(std::io::Error::other("unknown interface"));
    }
    let option = index.to_be();
    // SAFETY: a live socket and a 4-byte option value.
    let result = unsafe { setsockopt(socket.as_raw_socket() as usize, IPPROTO_IP, IP_UNICAST_IF, (&raw const option).cast(), 4) };
    if result != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// The middle of `samples` (the mean of the two middle ones for an even count).
pub(crate) fn median(samples: &mut [i64]) -> Option<i64> {
    samples.sort_unstable();
    let n = samples.len();
    match n {
        0 => None,
        _ if n % 2 == 1 => Some(samples[n / 2]),
        _ => Some((samples[n / 2 - 1] + samples[n / 2]) / 2),
    }
}

/// An HTTP delay: one warm-up request (it pays for the connection, the proxy
/// chain's handshakes and DNS, and is not counted), then up to `measured`
/// timed ones whose median is the delay. All of it within `budget`; `request`
/// gives one request's milliseconds, `None` when it failed. A warm-up that
/// fails is a failure (-1); when the budget ends mid-measurement the samples
/// so far count, or the warm-up's own time when there are none.
pub(crate) async fn warm_median<F, Fut>(budget: std::time::Duration, measured: usize, mut request: F) -> i64
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Option<i64>>,
{
    let deadline = tokio::time::Instant::now() + budget;
    let Ok(Some(warm_up)) = tokio::time::timeout_at(deadline, request()).await else {
        return -1;
    };
    let mut samples = Vec::with_capacity(measured);
    for _ in 0..measured {
        match tokio::time::timeout_at(deadline, request()).await {
            Ok(Some(ms)) => samples.push(ms),
            Ok(None) => {}
            Err(_) => break,
        }
    }
    median(&mut samples).unwrap_or(warm_up)
}

/// The `measureTcp` argument of the Android plugin: the servers' `host:port`
/// targets, in order.
#[cfg_attr(not(mobile), allow(dead_code))]
pub(crate) fn tcp_targets<'a>(servers: impl IntoIterator<Item = (&'a str, u16)>) -> serde_json::Value {
    serde_json::json!(servers.into_iter().map(|(host, port)| serde_json::json!({ "host": host, "port": port })).collect::<Vec<_>>())
}

/// Each server's id with its delay from a plugin's answer; -1 for those the
/// answer does not cover (a shorter list than asked for must not shift them).
#[cfg_attr(not(mobile), allow(dead_code))]
pub(crate) fn paired_delays<'a>(ids: impl IntoIterator<Item = &'a str>, delays: &[i64]) -> Vec<(&'a str, i64)> {
    ids.into_iter().enumerate().map(|(index, id)| (id, delays.get(index).copied().unwrap_or(-1))).collect()
}

/// A loopback port that is free right now.
pub(crate) fn free_port() -> CmdResult<u16> {
    TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .and_then(|listener| listener.local_addr())
        .map(|addr| addr.port())
        .map_err(CmdError::io)
}

/// A free loopback port that is not in `taken`. A port is only free until
/// something binds it, and the engines bind theirs a moment after all are
/// chosen: two chosen in a row must not be one port.
pub(crate) fn free_port_except(taken: &mut Vec<u16>) -> CmdResult<u16> {
    for _ in 0..32 {
        let port = free_port()?;
        if !taken.contains(&port) {
            taken.push(port);
            return Ok(port);
        }
    }
    Err(CmdError::core("no free port for the engine"))
}

/// `settings` with the network's own DNS server as the direct DNS, when the
/// user asked for it ([`Settings::direct_dns_from_network`]) and the network
/// names one; as they are otherwise.
pub(crate) async fn with_provider_dns(app: &AppHandle, settings: &Settings) -> Settings {
    let mut settings = settings.clone();
    if !settings.direct_dns_from_network {
        return settings;
    }
    #[cfg(desktop)]
    let servers = desktop::system_dns().await;
    #[cfg(mobile)]
    let servers = mobile::system_dns(app).await;
    match crate::network::provider_dns(&servers) {
        // One routing rule per DNS host sends its queries direct or through
        // the proxy; the same host for both would send the VPN's queries
        // around it.
        Some(ip) if settings.remote_dns.contains(&ip.to_string()) => logs::push(
            app,
            &format!("[Warning] direct DNS: the network's ({ip}) is also the DNS through the VPN; using {}", settings.direct_dns),
        ),
        Some(ip) => {
            logs::push(app, &format!("[Info] direct DNS: the network's own, {ip}"));
            settings.direct_dns = ip.to_string();
        }
        None => logs::push(
            app,
            &format!("[Warning] direct DNS: the network names no DNS server; using {}", settings.direct_dns),
        ),
    }
    settings
}

/// Engine servers probed at once: each is a process with a tunnel of its own.
const ENGINE_PROBES_AT_ONCE: usize = 4;

/// The delays of servers Xray does not run (WireGuard, AmneziaWG, Naive):
/// for each, the engine fetches [`PROBE_URL`] through the server itself and
/// reports the time, serving nothing meanwhile.
pub(crate) async fn probe_engines(app: &AppHandle, servers: &[Server], on_result: &(impl Fn(&str, i64) + Sync)) {
    let settings = app.state::<App>().store.lock().unwrap().data.settings.clone();
    for batch in servers.chunks(ENGINE_PROBES_AT_ONCE) {
        if crate::app::test_cancelled(app) {
            return;
        }
        futures_util::future::join_all(batch.iter().map(|server| async {
            let delay = match prepare_engine(app, server, &settings).await {
                Ok(Some(run)) => run_engine_probe(app, &run, &settings.probe_url).await,
                Ok(None) => -1,
                Err(err) => {
                    logs::push(app, &format!("[Warning] delay test of {}: {}", server.name, err.message));
                    -1
                }
            };
            on_result(&server.id, delay);
        }))
        .await;
    }
}

/// The delay an engine probe printed (`delay <ms>`), -1 without one.
#[cfg(desktop)]
pub(crate) fn parse_probe(stdout: &str) -> i64 {
    stdout.lines().find_map(|line| line.strip_prefix("delay ")?.trim().parse().ok()).unwrap_or(-1)
}

#[cfg(desktop)]
use desktop::run_engine_probe;
#[cfg(mobile)]
use mobile::run_engine_probe;

/// The engine runs of the corporate networks that are on (see
/// `uniray_core::corp`), next to `server`, in the list's order. Resolving
/// their servers' names blocks, so it happens off the async runtime.
pub(crate) async fn prepare_corps(app: &AppHandle, server: Option<&Server>, settings: &Settings) -> CmdResult<Vec<CorpRun>> {
    if !crate::corp::available(app) {
        return Ok(Vec::new());
    }
    let state = app.state::<App>();
    // The networks this run is for, which `start` set out before the run.
    let wanted: Vec<String> = state.connection.lock().unwrap().corps.keys().cloned().collect();
    let corps: Vec<(CorpNetwork, Option<Option<Server>>)> = {
        let store = state.store.lock().unwrap();
        store
            .data
            .corps
            .iter()
            .filter(|corp| wanted.contains(&corp.id))
            .map(|corp| {
                let front = match &corp.via {
                    Via::Server(id) if server.is_none_or(|server| *id != server.id) => {
                        Some(store.data.servers.iter().find(|server| &server.id == id).cloned())
                    }
                    _ => None,
                };
                (corp.clone(), front)
            })
            .collect()
    };
    let mut runs: Vec<CorpRun> = Vec::new();
    let mut names: Vec<String> = Vec::new();
    let mut taken = vec![settings.mixed_port];
    for (mut corp, front) in corps {
        if corp.asks_otp() {
            corp.otp_code = crate::corp::ask_otp(app, &corp).await?;
        }
        if corp.asks_pin() {
            // Asked once while the network stays in the connection: this
            // run may be a restart (what the server pushed, another server).
            let pin = crate::pins::PINS.or_ask(&corp.id, || crate::corp::ask_pin(app, &corp)).await?;
            corp.pin = pin;
        }
        let named = |message: String| CmdError::new("corpVia", format!("{}: {message}", corp.name));
        let Some(binary) = crate::corp::binary(app, corp.kind) else {
            return Err(named("this build cannot run this corporate network".into()));
        };
        let way = match (&corp.via, front) {
            // Check Point goes straight only (see `uniray_core::corp::prepare`).
            _ if corp.kind == uniray_core::corp::CorpKind::CheckPoint => Way::Direct,
            (Via::Direct, _) => Way::Direct,
            // Without the VPN there is no main server to go through.
            (Via::Main, _) if server.is_none() => Way::Direct,
            (_, None) => Way::Front { port: free_port_except(&mut taken)?, outbound: None },
            (_, Some(None)) => {
                return Err(named("the server in front of the corporate network is no longer in the list".into()));
            }
            (_, Some(Some(front))) => {
                if !front.source.is_xray() {
                    return Err(named(format!(
                        "{} cannot stand in front of the corporate network: only servers Xray runs can (not WireGuard or Naive)",
                        front.name
                    )));
                }
                let outbound = uniray_core::config::probe_outbound(&front, uniray_core::config::TAG_CORP_VIA, settings)?;
                Way::Front { port: free_port_except(&mut taken)?, outbound: Some(outbound) }
            }
        };
        let (ipv6, port) = (settings.ipv6, free_port_except(&mut taken)?);
        let name = corp.name.clone();
        #[cfg(any(target_os = "macos", windows))]
        let cached_ip = if settings.kill_switch && kill_switch::armed() && matches!(way, Way::Direct) {
            let allow_v6 = ipv6 && corp.kind != uniray_core::corp::CorpKind::CheckPoint;
            corp.info().ok().and_then(|info| kill_switch::cached_ip(&state.paths.run_dir, &info.host, allow_v6))
        } else {
            None
        };
        #[cfg(not(any(target_os = "macos", windows)))]
        let cached_ip = None;
        let reconnect_file = crate::corp::reconnect_file(app, &corp.id);
        let mut run = blocking_within(PREPARE_TIMEOUT, move || uniray_core::corp::prepare_at(&corp, port, ipv6, &binary, way, cached_ip))
            .await?
            .map_err(|err| CmdError::new("corpVia", format!("{name}: {err}")))?;
        run.engine.set_reconnect_file(&reconnect_file);
        // Two networks on the same addresses cannot both be right: say so,
        // rather than leave "the second one does not work" to be guessed.
        for (earlier, earlier_name) in runs.iter().zip(&names) {
            for conflict in uniray_core::corp::conflicts(&earlier.runtime, &run.runtime) {
                logs::push(app, &format!("[Warning] corp: {earlier_name} and {name}: {conflict} (the more specific goes to its own network, the same to {earlier_name})"));
            }
        }
        names.push(name);
        runs.push(run);
    }
    Ok(runs)
}

/// The engine run for `server`, if Xray cannot run it (see
/// `uniray_core::engine`), on a free port. Resolving the server's name
/// blocks, so it happens off the async runtime.
pub(crate) async fn prepare_engine(app: &AppHandle, server: &Server, settings: &Settings) -> CmdResult<Option<EngineRun>> {
    if server.source.is_xray() {
        return Ok(None);
    }
    let (server, ipv6, port) = (server.clone(), settings.ipv6, free_port()?);
    // On Android the service fills it in: only it knows where the system
    // extracted the native libraries.
    #[cfg(desktop)]
    let naive = app.state::<App>().paths.naive.clone();
    #[cfg(mobile)]
    let naive = std::path::PathBuf::new();
    let run = blocking_within(PREPARE_TIMEOUT, move || engine::prepare(&server, port, ipv6, &naive)).await??;
    for warning in run.iter().flat_map(|run| &run.warnings) {
        logs::push(app, warning);
    }
    Ok(run)
}

/// How long resolving a server's name for an engine or a corporate gateway may
/// take. It runs with the connection lock held and, after a switch with the
/// Kill Switch armed, with ordinary DNS blocked: the system resolver alone
/// would take as long as it likes.
const PREPARE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(20);

/// Runs a blocking `job` off the async runtime, giving up after `limit` with an
/// error instead of waiting for it (its thread ends when the lookup does).
async fn blocking_within<T: Send + 'static>(
    limit: std::time::Duration,
    job: impl FnOnce() -> T + Send + 'static,
) -> CmdResult<T> {
    match tokio::time::timeout(limit, tauri::async_runtime::spawn_blocking(job)).await {
        Ok(done) => done.map_err(|err| CmdError::core(err.to_string())),
        Err(_) => Err(CmdError::core(format!(
            "preparing the connection took more than {} s (a server name that does not resolve?)",
            limit.as_secs()
        ))),
    }
}

fn set_connection(app: &AppHandle, update: impl FnOnce(&mut ConnectionInfo)) {
    update(&mut app.state::<App>().connection.lock().unwrap());
    emit_state(app);
}

/// The corporate networks of the live connection (none when disconnected).
pub fn live_corps(app: &AppHandle) -> Vec<String> {
    let state = app.state::<App>();
    let connection = state.connection.lock().unwrap();
    if connection.status == Status::Disconnected {
        return Vec::new();
    }
    connection.corps.keys().cloned().collect()
}

/// The main switch: the selected server with the corporate networks set to
/// come with the VPN and those up already, replacing any running connection.
pub async fn connect(app: &AppHandle) -> CmdResult<()> {
    crate::failover::reset();
    let mut corps = live_corps(app);
    {
        let state = app.state::<App>();
        let store = state.store.lock().unwrap();
        for corp in store.data.corps.iter().filter(|corp| corp.enabled) {
            if !corps.contains(&corp.id) {
                corps.push(corp.id.clone());
            }
        }
    }
    start(app, true, corps).await
}

/// Connects corporate networks `corps` without the VPN: everything else
/// goes straight out. Replaces any running connection.
pub async fn connect_corps(app: &AppHandle, corps: Vec<String>) -> CmdResult<()> {
    start(app, false, corps).await
}

/// The same connection with corporate networks `corps` in place of its own:
/// with the VPN if it has it; without, it ends when none is left.
pub async fn connect_with_corps(app: &AppHandle, corps: Vec<String>) -> CmdResult<()> {
    let with_server = app.state::<App>().connection.lock().unwrap().server_id.is_some();
    if !with_server && corps.is_empty() {
        disconnect(app).await;
        return Ok(());
    }
    start(app, with_server, corps).await
}

async fn start(app: &AppHandle, with_server: bool, corps: Vec<String>) -> CmdResult<()> {
    let state = app.state::<App>();
    let mut running = state.running.lock().await;
    crate::monitor::stop(app);

    // The mode may disagree with the Kill Switch (an old state, autoConnect):
    // fix it before the connect, and say so.
    let normalized = state
        .update(|store| store.data.settings.enforce_kill_switch_mode(cfg!(any(target_os = "macos", windows))))
        .unwrap_or(false);
    if normalized {
        logs::push(app, "[Warning] the Kill Switch needs TUN mode: the mode is switched to TUN");
        let _ = tauri::Emitter::emit(app, "notice", "killSwitchTun");
        emit_state(app);
    }

    let (server, settings, corps) = {
        let store = state.store.lock().unwrap();
        // Networks deleted meanwhile are left out.
        let corps: Vec<String> = corps.into_iter().filter(|id| store.data.corps.iter().any(|corp| &corp.id == id)).collect();
        // Auto-failover runs the connection on another server than the saved
        // choice, which stays the user's (see `failover`).
        let server = crate::failover::active_override()
            .and_then(|id| store.data.servers.iter().find(|server| server.id == id).cloned())
            .or_else(|| store.selected_server().cloned());
        (server, store.data.settings.clone(), corps)
    };

    // The Kill Switch blocks ordinary DNS once it is armed, and the new
    // policy is prepared only after the old tunnel is gone. Resolve the
    // names the new run needs while the old tunnel still passes DNS, so a
    // reconnect does not depend on what an earlier run happened to save.
    #[cfg(any(target_os = "macos", windows))]
    if settings.kill_switch && running.is_some() {
        // The networks of this run (any number of them), not those set to
        // come with the VPN: one switched on by its own button is as much a
        // gateway the new policy has to let through.
        let in_run: Vec<_> = {
            let store = state.store.lock().unwrap();
            store.data.corps.iter().filter(|corp| corps.contains(&corp.id)).cloned().collect()
        };
        let server = if with_server { server.as_ref() } else { None };
        let hosts = kill_switch::hosts_to_remember(server, &in_run);
        kill_switch::remember(&hosts, &state.paths.run_dir, false).await;
    }

    if let Some(previous) = running.take() {
        if let Some(err) = previous.stop(app).await {
            logs::push(app, &format!("[Error] {}", err.message));
        }
    }
    // The hardware keys' PINs of the networks that leave the connection.
    crate::pins::PINS.keep(&corps);

    let server = if with_server {
        let Some(server) = server else {
            let err = CmdError::new("noServer", "no server selected");
            set_connection(app, |info| {
                *info = ConnectionInfo { error: Some(err.clone()), ..Default::default() }
            });
            return Err(err);
        };
        Some(server)
    } else if corps.is_empty() || !crate::corp::available(app) {
        let err = CmdError::new("noCorp", "no corporate network to connect");
        set_connection(app, |info| {
            *info = ConnectionInfo { error: Some(err.clone()), ..Default::default() }
        });
        return Err(err);
    } else {
        None
    };

    let generation = state.generation.fetch_add(1, Ordering::SeqCst) + 1;
    set_connection(app, |info| {
        *info = ConnectionInfo {
            status: Status::Connecting,
            server_id: server.as_ref().map(|server| server.id.clone()),
            mode: settings.mode,
            // Before the start: the engine may report the tunnel up during it.
            corps: if crate::corp::available(app) {
                corps.into_iter().map(|id| (id, Default::default())).collect()
            } else {
                Default::default()
            },
            ..Default::default()
        }
    });

    match Running::start(app, server.as_ref(), &settings, generation).await {
        Ok(started) => {
            let mixed_port = started.mixed_port();
            *running = Some(started);
            set_connection(app, |info| {
                info.status = Status::Connected;
                info.since = Some(logs::now_secs());
                info.mixed_port = mixed_port;
            });
            crate::monitor::start(app);
            // DNS works now (through the tunnel): remember every server's
            // address, so a run after a reboot with the Kill Switch's block
            // in place can reach whichever server it picks.
            #[cfg(any(target_os = "macos", windows))]
            if settings.kill_switch {
                let (servers, corps) = {
                    let store = state.store.lock().unwrap();
                    (store.data.servers.clone(), store.data.corps.clone())
                };
                let hosts = kill_switch::every_host(&servers, &corps);
                let dir = state.paths.run_dir.clone();
                tauri::async_runtime::spawn(async move { kill_switch::remember(&hosts, &dir, true).await });
            }
            Ok(())
        }
        Err(err) => {
            crate::pins::PINS.clear();
            set_connection(app, |info| {
                *info = ConnectionInfo { error: Some(err.clone()), ..Default::default() }
            });
            Err(err)
        }
    }
}

pub async fn disconnect(app: &AppHandle) {
    crate::failover::reset();
    let state = app.state::<App>();
    let mut running = state.running.lock().await;
    crate::monitor::stop(app);
    let mut error = None;
    if let Some(running) = running.take() {
        // The run is ended by the user: a late "the core exited" report of it
        // (the helper dies as it is told to) must not turn this into a crash
        // with an old reason.
        state.generation.fetch_add(1, Ordering::SeqCst);
        set_connection(app, |info| info.status = Status::Disconnecting);
        error = running.stop(app).await;
    }
    crate::pins::PINS.clear();
    // A teardown that left something behind is worth telling: on Android
    // stealth it can cut the device off the network.
    set_connection(app, |info| *info = ConnectionInfo { error, ..Default::default() });
}

/// Applies changed settings or a newly selected server to a live connection.
/// The same connection again, with the same corporate networks: settings or
/// a network changed.
pub async fn reconnect_if_connected(app: &AppHandle) -> CmdResult<()> {
    let connected = app.state::<App>().connection.lock().unwrap().status == Status::Connected;
    if !connected {
        return Ok(());
    }
    connect_with_corps(app, live_corps(app)).await
}

/// Connects again when run `generation` is still the live one.
pub(crate) async fn reconnect_run(app: &AppHandle, generation: u64) {
    let state = app.state::<App>();
    {
        let _running = state.running.lock().await;
        if state.generation.load(Ordering::SeqCst) != generation {
            return;
        }
    }
    if let Err(err) = reconnect_if_connected(app).await {
        logs::push(app, &format!("[Error] {}", err.message));
    }
}

/// How a run ended when the app did not end it.
#[cfg_attr(desktop, allow(dead_code))] // only the mobile service reports why
pub(crate) enum RunEnd {
    /// The core died; its log may say why.
    Crashed,
    /// The tunnel service was stopped from outside the app (the notification's
    /// disconnect): an ordinary disconnect.
    Stopped,
    /// The tunnel service stopped and said why.
    Failed(String),
}

/// Called when the core of run `generation` stopped without being asked to.
#[cfg(desktop)]
pub(crate) async fn on_core_exit(app: &AppHandle, generation: u64) {
    on_run_end(app, generation, RunEnd::Crashed).await
}

/// Called when run `generation` ended without the app ending it.
pub(crate) async fn on_run_end(app: &AppHandle, generation: u64, end: RunEnd) {
    let state = app.state::<App>();
    // Waits out a connect or disconnect in progress; whichever it is, it has
    // dealt with this run by the time the lock is free, unless the run is
    // still the installed one.
    let mut running = state.running.lock().await;
    if state.generation.load(Ordering::SeqCst) != generation {
        return;
    }
    let Some(stopped) = running.take() else {
        return;
    };
    let log_mark = stopped.log_mark;
    crate::pins::PINS.clear();
    crate::failover::reset();
    crate::monitor::stop(app);
    let teardown = stopped.stop(app).await;
    let error = match end {
        RunEnd::Stopped => teardown,
        RunEnd::Failed(reason) => Some(CmdError::new("coreStopped", reason)),
        RunEnd::Crashed => {
            let reason = logs::last_problem(&state.logs.lock().unwrap(), log_mark)
                .unwrap_or_else(|| "the core stopped unexpectedly".into());
            Some(CmdError::new("coreStopped", reason))
        }
    };
    set_connection(app, |info| *info = ConnectionInfo { error, ..Default::default() });
}

#[cfg(all(test, desktop))]
mod probe_tests {
    #[test]
    fn engine_probe_output_is_read() {
        assert_eq!(super::parse_probe("delay 42\n"), 42);
        assert_eq!(super::parse_probe("delay -1\n"), -1);
        assert_eq!(super::parse_probe(""), -1);
        assert_eq!(super::parse_probe("garbage\ndelay 7"), 7);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plugin_targets_and_delays_line_up() {
        let targets = tcp_targets([("a.example", 443)]);
        assert_eq!(targets[0]["host"], "a.example");
        assert_eq!(targets[0]["port"], 443);
        assert_eq!(paired_delays(["x", "y", "z"], &[10, -1]), vec![("x", 10), ("y", -1), ("z", -1)]);
    }

    #[test]
    fn median_of_samples() {
        assert_eq!(median(&mut []), None);
        assert_eq!(median(&mut [9, 1, 5]), Some(5));
        assert_eq!(median(&mut [10, 2, 4, 100]), Some(7));
    }

    #[tokio::test]
    async fn warm_up_is_not_counted_and_median_of_the_rest_is() {
        // The first (cold) request is slow, the others 30, 10, 20.
        let mut times = vec![900, 30, 10, 20].into_iter();
        let delay = warm_median(std::time::Duration::from_secs(1), 3, || {
            let next = times.next();
            async move { next }
        })
        .await;
        assert_eq!(delay, 20);
    }

    #[tokio::test]
    async fn failed_warm_up_fails_and_failed_samples_are_skipped() {
        let delay = warm_median(std::time::Duration::from_secs(1), 3, || async { None }).await;
        assert_eq!(delay, -1);
        let mut results = vec![Some(500), None, Some(40), None].into_iter();
        let delay = warm_median(std::time::Duration::from_secs(1), 3, || {
            let next = results.next().flatten();
            async move { next }
        })
        .await;
        assert_eq!(delay, 40);
        // Only the warm-up worked: its time stands in.
        let mut results = vec![Some(500), None, None, None].into_iter();
        let delay = warm_median(std::time::Duration::from_secs(1), 3, || {
            let next = results.next().flatten();
            async move { next }
        })
        .await;
        assert_eq!(delay, 500);
    }

    #[tokio::test]
    async fn the_budget_bounds_the_whole_test() {
        let started = std::time::Instant::now();
        let delay = warm_median(std::time::Duration::from_millis(100), 3, || async {
            tokio::time::sleep(std::time::Duration::from_secs(5)).await;
            Some(1)
        })
        .await;
        assert_eq!(delay, -1);
        assert!(started.elapsed() < std::time::Duration::from_secs(2));
    }

    #[cfg(desktop)]
    #[tokio::test]
    async fn bound_probe_reaches_a_local_listener_or_falls_back() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let delay = tcp_rtt("127.0.0.1", port, std::time::Duration::from_secs(3)).await;
        // Bound to en0 a loopback target may be unreachable on some hosts; it
        // must never hang, and a closed port is -1.
        assert!(delay >= -1);
        drop(listener);
        assert_eq!(tcp_rtt("127.0.0.1", port, std::time::Duration::from_secs(3)).await, -1);
    }

    #[test]
    fn engine_ports_chosen_in_a_row_differ() {
        let mut taken = Vec::new();
        let ports: Vec<u16> = (0..8).map(|_| free_port_except(&mut taken).unwrap()).collect();
        let mut sorted = ports.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(sorted.len(), ports.len());
        assert_eq!(taken, ports);
    }
}
