//! The corporate networks next to the VPN (see `uniray_core::corp`): the
//! OpenVPN profiles the user imported and the Check Point gateways they gave,
//! their settings, and the state of their tunnels in a live connection, which
//! the engines report in the log. Any number of them can be on at once, each
//! with an engine of its own.

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager};
use uniray_core::corp::{self, CorpKind, CorpNetwork, OtpMode, ProfileInfo, Pushed, Via};

use crate::app::{emit_state, App};
use crate::core;
use crate::error::{CmdError, CmdResult};
use crate::logs;

/// What the UI shows of the corporate network: no password, only whether
/// there is one.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CorpView {
    pub id: String,
    pub kind: CorpKind,
    pub enabled: bool,
    pub name: String,
    pub info: Option<ProfileInfo>,
    /// Check Point: the gateway as the user gave it, the certificate's file.
    pub gateway: String,
    pub cert_name: String,
    pub has_cert: bool,
    pub has_cert_password: bool,
    pub username: String,
    pub has_password: bool,
    /// OpenVPN: how the one-time code is used, and whether a key is saved.
    pub otp_mode: OtpMode,
    pub has_otp_secret: bool,
    /// OpenVPN: the user's switch for a certificate on a hardware key (the
    /// profile's own `pkcs11-*` lines are `info.hardware_key`).
    pub hardware_key: bool,
    pub use_pushed: bool,
    pub routes: Vec<String>,
    pub domains: Vec<String>,
    pub dns: Vec<String>,
    pub via: Via,
    pub learned: Pushed,
}

impl CorpView {
    pub fn of(corp: &CorpNetwork) -> Self {
        Self {
            id: corp.id.clone(),
            kind: corp.kind,
            enabled: corp.enabled,
            name: corp.name.clone(),
            info: corp.info().ok(),
            gateway: corp.gateway.clone(),
            cert_name: corp.cert_name.clone(),
            has_cert: !corp.cert.is_empty(),
            has_cert_password: !corp.cert_password.is_empty(),
            username: corp.username.clone(),
            has_password: !corp.password.is_empty(),
            otp_mode: corp.otp_mode,
            has_otp_secret: !corp.otp_secret.is_empty(),
            hardware_key: corp.hardware_key,
            use_pushed: corp.use_pushed,
            routes: corp.routes.clone(),
            domains: corp.domains.clone(),
            dns: corp.dns.clone(),
            via: corp.via.clone(),
            learned: corp.learned.clone(),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum CorpState {
    #[default]
    Connecting,
    Up,
    Down,
}

/// The corporate tunnel in a live connection.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CorpStatus {
    pub state: CorpState,
    /// The tunnel's own address, once up.
    pub address: Option<String>,
    /// Why it is down.
    pub error: Option<String>,
}

/// Whether this build can run the corporate network: it needs uniray-ovpn
/// or uniray-cp next to the app (desktop for now).
pub fn available(app: &AppHandle) -> bool {
    !kinds(app).is_empty()
}

/// What this build can run the corporate network with.
pub fn kinds(app: &AppHandle) -> Vec<CorpKind> {
    [CorpKind::OpenVpn, CorpKind::CheckPoint, CorpKind::WireGuard].into_iter().filter(|kind| binary(app, *kind).is_some()).collect()
}

/// The program the engine runs for `kind`, when this build has it. WireGuard
/// runs in the engine itself, which every build has: its "program" is the
/// engine.
pub fn binary(app: &AppHandle, kind: CorpKind) -> Option<std::path::PathBuf> {
    #[cfg(desktop)]
    {
        let paths = &app.state::<App>().paths;
        let path = match kind {
            CorpKind::OpenVpn => &paths.ovpn,
            CorpKind::CheckPoint => &paths.cp,
            CorpKind::WireGuard => &paths.engine,
        };
        path.is_file().then(|| path.clone())
    }
    // Android: the APK carries them as native libraries, whose directory only
    // the service knows; it puts the path in place of the bare name.
    #[cfg(mobile)]
    {
        let _ = app;
        let name = match kind {
            CorpKind::OpenVpn => "libuniray_ovpn.so",
            CorpKind::CheckPoint => "libuniray_cp.so",
            CorpKind::WireGuard => "libuniray_engine.so",
        };
        MOBILE_KINDS.lock().unwrap().contains(&kind).then(|| std::path::PathBuf::from(name))
    }
}

/// What the APK carries, as the service reported at start (`deviceInfo`).
#[cfg(mobile)]
static MOBILE_KINDS: std::sync::Mutex<Vec<CorpKind>> = std::sync::Mutex::new(Vec::new());

#[cfg(mobile)]
pub fn set_mobile_kinds(kinds: Vec<CorpKind>) {
    *MOBILE_KINDS.lock().unwrap() = kinds;
}

/// The network `id` in the list, or an error for the UI.
fn find<'a>(corps: &'a mut [CorpNetwork], id: &str) -> CmdResult<&'a mut CorpNetwork> {
    corps.iter_mut().find(|corp| corp.id == id).ok_or_else(|| CmdError::new("notFound", "no such corporate network"))
}

/// Imports an OpenVPN profile with the files it names (see
/// `corp::assemble`): a new network, or in place of the profile of network
/// `id`, whose credentials and own routes stay when it is the same server
/// again.
#[tauri::command]
pub async fn corp_import(app: AppHandle, files: Vec<(String, String)>, id: Option<String>) -> CmdResult<()> {
    if let Some((name, profile)) = corp::wireguard_profile(&files) {
        return import_wireguard(&app, name, profile, id).await;
    }
    let (name, profile) = corp::assemble(&files)?;
    let state = app.state::<App>();
    state
        .update(|store| -> CmdResult<()> {
            let fresh = || CorpNetwork { id: uniray_core::model::new_id(), use_pushed: true, ..Default::default() };
            let previous = match &id {
                Some(id) => find(&mut store.data.corps, id)?.clone(),
                None => fresh(),
            };
            let same_server = previous.kind == CorpKind::OpenVpn
                && corp::profile_info(&previous.profile).ok().map(|info| (info.host, info.port))
                    == corp::profile_info(&profile).ok().map(|info| (info.host, info.port));
            let kept = if same_server { previous.clone() } else { CorpNetwork { id: previous.id.clone(), ..fresh() } };
            let next = CorpNetwork { name, profile, enabled: true, learned: Pushed::default(), ..kept };
            match &id {
                Some(id) => *find(&mut store.data.corps, id)? = next,
                None => store.data.corps.push(next),
            }
            Ok(())
        })
        .map_err(CmdError::io)??;
    emit_state(&app);
    match &id {
        Some(id) if is_live(&app, id) => core::reconnect_if_connected(&app).await,
        _ => Ok(()),
    }
}

/// A WireGuard `.conf` as a new network, or in place of network `id`'s
/// profile: the user's own routes and settings stay when it is the same
/// server again.
async fn import_wireguard(app: &AppHandle, name: String, profile: String, id: Option<String>) -> CmdResult<()> {
    let info = corp::wireguard_info(&profile)?;
    let learned = corp::wireguard_pushed(&profile)?;
    let state = app.state::<App>();
    state
        .update(|store| -> CmdResult<()> {
            let fresh = || CorpNetwork { id: uniray_core::model::new_id(), kind: CorpKind::WireGuard, use_pushed: true, ..Default::default() };
            let previous = match &id {
                Some(id) => find(&mut store.data.corps, id)?.clone(),
                None => fresh(),
            };
            let same_server = previous.kind == CorpKind::WireGuard
                && previous.info().ok().map(|known| (known.host, known.port)) == Some((info.host.clone(), info.port));
            let kept = if same_server { previous.clone() } else { CorpNetwork { id: previous.id.clone(), ..fresh() } };
            let next = CorpNetwork { name, profile, enabled: true, learned, ..kept };
            match &id {
                Some(id) => *find(&mut store.data.corps, id)? = next,
                None => store.data.corps.push(next),
            }
            Ok(())
        })
        .map_err(CmdError::io)??;
    emit_state(app);
    match &id {
        Some(id) if is_live(app, id) => core::reconnect_if_connected(app).await,
        _ => Ok(()),
    }
}

/// A Check Point gateway as the user gives it. `cert` is the certificate's
/// file name and its content in base64; `None` keeps the one there is, as
/// `None` keeps a password.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckPointSetup {
    /// The network to change; `None` adds one.
    #[serde(default)]
    pub id: Option<String>,
    pub name: String,
    pub gateway: String,
    pub cert: Option<(String, String)>,
    pub cert_password: Option<String>,
    pub username: String,
    pub password: Option<String>,
}

/// Whether `cert` (base64) is a PKCS#12 file at all; its password is checked
/// when the tunnel starts.
fn check_cert(cert: &str) -> CmdResult<()> {
    use base64::Engine;
    let der = base64::engine::general_purpose::STANDARD
        .decode(cert.trim())
        .map_err(|_| CmdError::new("invalidSettings", "the certificate file could not be read"))?;
    // PKCS#12 is a DER SEQUENCE; a PEM file or anything else is not one.
    if der.first() != Some(&0x30) {
        return Err(CmdError::new("invalidSettings", "the certificate is not a PKCS#12 file (.p12, .pfx)"));
    }
    Ok(())
}

/// Adds a Check Point gateway as a corporate network, or changes network
/// `id`; the user's own routes stay when it is the same gateway again.
#[tauri::command]
pub async fn corp_checkpoint(app: AppHandle, setup: CheckPointSetup) -> CmdResult<()> {
    let info = corp::gateway_info(&setup.gateway)?;
    if let Some((_, cert)) = &setup.cert {
        check_cert(cert)?;
    }
    let state = app.state::<App>();
    let changed = state
        .update(|store| -> CmdResult<bool> {
            let previous = match &setup.id {
                Some(id) => find(&mut store.data.corps, id)?.clone(),
                None => CorpNetwork { id: uniray_core::model::new_id(), ..Default::default() },
            };
            let same_gateway = previous.kind == CorpKind::CheckPoint
                && corp::gateway_info(&previous.gateway).ok().map(|known| (known.host, known.port))
                    == Some((info.host.clone(), info.port));
            let mut next = if same_gateway {
                previous.clone()
            } else {
                CorpNetwork { id: previous.id.clone(), kind: CorpKind::CheckPoint, use_pushed: true, ..Default::default() }
            };
            next.enabled = true;
            next.name = match setup.name.trim() {
                "" => info.host.clone(),
                name => name.to_owned(),
            };
            next.gateway = setup.gateway.trim().to_owned();
            if let Some((name, cert)) = setup.cert {
                next.cert_name = name;
                next.cert = cert.trim().to_owned();
            }
            if let Some(password) = setup.cert_password {
                next.cert_password = password;
            }
            next.username = setup.username.trim().to_owned();
            if let Some(password) = setup.password {
                next.password = password;
            }
            let changed = next != previous;
            match &setup.id {
                Some(id) => *find(&mut store.data.corps, id)? = next,
                None => store.data.corps.push(next),
            }
            Ok(changed)
        })
        .map_err(CmdError::io)??;
    emit_state(&app);
    if changed && setup.id.as_deref().is_some_and(|id| is_live(&app, id)) {
        core::reconnect_if_connected(&app).await?;
    }
    Ok(())
}

/// The settings the UI changes; `password` is kept when `None`.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CorpUpdate {
    pub id: String,
    pub enabled: bool,
    /// A new name; kept when `None` or blank.
    #[serde(default)]
    pub name: Option<String>,
    pub username: String,
    pub password: Option<String>,
    pub use_pushed: bool,
    pub routes: Vec<String>,
    pub domains: Vec<String>,
    pub dns: Vec<String>,
    pub via: Via,
    /// Check Point: the gateway, the certificate (file name, base64) and its
    /// password; each kept when `None`.
    #[serde(default)]
    pub gateway: Option<String>,
    #[serde(default)]
    pub cert: Option<(String, String)>,
    #[serde(default)]
    pub cert_password: Option<String>,
    /// OpenVPN: the one-time code's use, and its key (kept when `None`,
    /// removed when empty).
    #[serde(default)]
    pub otp_mode: Option<OtpMode>,
    #[serde(default)]
    pub otp_secret: Option<String>,
    /// OpenVPN: the certificate is on a hardware key; kept when `None`.
    #[serde(default)]
    pub hardware_key: Option<bool>,
}

/// The current one-time code of network `id` and the seconds it stays valid,
/// to compare with the authenticator; `None` without a key.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OtpCode {
    pub code: String,
    pub remaining: u64,
}

#[tauri::command]
pub fn corp_otp_code(app: AppHandle, id: String) -> CmdResult<Option<OtpCode>> {
    let secret = {
        let state = app.state::<App>();
        let store = state.store.lock().unwrap();
        let corp = store.data.corps.iter().find(|corp| corp.id == id).ok_or_else(|| CmdError::new("notFound", "no such corporate network"))?;
        corp.otp_secret.clone()
    };
    if secret.is_empty() {
        return Ok(None);
    }
    let totp = uniray_core::otp::Totp::parse(&secret)?;
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|time| time.as_secs()).unwrap_or_default();
    let (code, remaining) = totp.code(now);
    Ok(Some(OtpCode { code, remaining }))
}

/// How long a connection waits for the user to type a one-time code or a
/// PIN.
const OTP_WAIT: std::time::Duration = std::time::Duration::from_secs(180);

/// The connections waiting for a typed code or PIN, by network id.
static OTP_ASKED: std::sync::Mutex<Vec<(String, tokio::sync::oneshot::Sender<Option<String>>)>> = std::sync::Mutex::new(Vec::new());

/// What the user is asked to type for a connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Asked {
    /// The one-time code of an OpenVPN login without a TOTP key.
    Otp,
    /// The PIN of the hardware key with the client certificate.
    Pin,
}

/// What the window is told to ask for (`corp-otp`).
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct OtpRequest {
    id: String,
    name: String,
    kind: Asked,
}

/// The one-time code for network `corp`, typed by the user: the window is
/// brought forward and asked (`corp-otp`), and the connection waits for
/// [`corp_otp_answer`].
pub(crate) async fn ask_otp(app: &AppHandle, corp: &CorpNetwork) -> CmdResult<String> {
    ask(app, corp, Asked::Otp).await
}

/// The hardware key's PIN for network `corp`, asked when it connects as
/// the one-time code is; kept in memory while it stays connected
/// (`crate::pins`), never stored.
pub(crate) async fn ask_pin(app: &AppHandle, corp: &CorpNetwork) -> CmdResult<String> {
    ask(app, corp, Asked::Pin).await
}

async fn ask(app: &AppHandle, corp: &CorpNetwork, kind: Asked) -> CmdResult<String> {
    let (answer, answered) = tokio::sync::oneshot::channel();
    {
        let mut asked = OTP_ASKED.lock().unwrap();
        // A newer question replaces one still open for the same network.
        asked.retain(|(id, _)| *id != corp.id);
        asked.push((corp.id.clone(), answer));
    }
    #[cfg(desktop)]
    crate::tray::show_main_window(app);
    let _ = app.emit("corp-otp", OtpRequest { id: corp.id.clone(), name: corp.name.clone(), kind });
    let what = match kind {
        Asked::Otp => "the one-time code",
        Asked::Pin => "the hardware key's PIN",
    };
    logs::push(app, &format!("[Info] corp: {}: waiting for {what}", corp.name));
    let code = tokio::time::timeout(OTP_WAIT, answered).await;
    OTP_ASKED.lock().unwrap().retain(|(id, answer)| *id != corp.id || !answer.is_closed());
    let cancelled = match kind {
        Asked::Otp => "otpCancelled",
        Asked::Pin => "pinCancelled",
    };
    match code {
        Ok(Ok(Some(code))) => Ok(code),
        Ok(_) => Err(CmdError::new(cancelled, format!("{}: {what} was not entered", corp.name))),
        Err(_) => Err(CmdError::new(cancelled, format!("{}: {what} was not entered in time", corp.name))),
    }
}

/// The user's answer to `corp-otp` for network `id`: the code or PIN, or
/// `None` to give up connecting.
#[tauri::command]
pub fn corp_otp_answer(id: String, code: Option<String>) -> CmdResult<()> {
    let code = code.map(|code| code.split_whitespace().collect::<String>());
    if code.as_deref().is_some_and(|code| code.is_empty() || code.len() > 64) {
        return Err(CmdError::new("invalidSettings", "enter the one-time code"));
    }
    let answer = {
        let mut asked = OTP_ASKED.lock().unwrap();
        let at = asked.iter().position(|(asked_id, _)| *asked_id == id);
        at.map(|at| asked.remove(at).1)
    };
    let Some(answer) = answer else {
        return Err(CmdError::new("notFound", "the connection no longer waits for this code"));
    };
    let _ = answer.send(code);
    Ok(())
}

#[tauri::command]
pub async fn corp_save(app: AppHandle, update: CorpUpdate) -> CmdResult<()> {
    let clean = |items: Vec<String>| -> Vec<String> {
        items.into_iter().map(|item| item.trim().to_owned()).filter(|item| !item.is_empty()).collect()
    };
    for route in &update.routes {
        let route = route.trim();
        if !route.is_empty()
            && uniray_core::routes::parse_cidr(route).is_none()
            && route.parse::<std::net::IpAddr>().is_err()
        {
            return Err(CmdError::new("invalidSettings", format!("{route} is not a network (10.0.0.0/8) or an address")));
        }
    }
    if let Some(gateway) = &update.gateway {
        corp::gateway_info(gateway)?;
    }
    if let Some((_, cert)) = &update.cert {
        check_cert(cert)?;
    }
    if let Some(secret) = update.otp_secret.as_deref().filter(|secret| !secret.trim().is_empty()) {
        uniray_core::otp::Totp::parse(secret)?;
    }
    for dns in &update.dns {
        if !dns.trim().is_empty() && dns.trim().parse::<std::net::IpAddr>().is_err() {
            return Err(CmdError::new("invalidSettings", format!("{} is not an IP address", dns.trim())));
        }
    }
    let changed = app
        .state::<App>()
        .update(|store| {
            let corp = find(&mut store.data.corps, &update.id)?;
            let before = corp.clone();
            corp.enabled = update.enabled;
            if let Some(name) = update.name.as_deref().map(str::trim).filter(|name| !name.is_empty()) {
                corp.name = name.to_owned();
            }
            corp.username = update.username.trim().to_owned();
            if let Some(password) = update.password {
                corp.password = password;
            }
            corp.use_pushed = update.use_pushed;
            corp.routes = clean(update.routes);
            corp.domains = clean(update.domains);
            corp.dns = clean(update.dns);
            corp.via = update.via;
            if corp.kind == CorpKind::OpenVpn {
                if let Some(mode) = update.otp_mode {
                    corp.otp_mode = mode;
                }
                if let Some(secret) = update.otp_secret {
                    corp.otp_secret = secret.trim().to_owned();
                }
                if let Some(hardware_key) = update.hardware_key {
                    corp.hardware_key = hardware_key;
                }
            }
            if corp.kind == CorpKind::CheckPoint {
                if let Some(gateway) = update.gateway {
                    corp.gateway = gateway.trim().to_owned();
                }
                if let Some((name, cert)) = update.cert {
                    corp.cert_name = name;
                    corp.cert = cert.trim().to_owned();
                }
                if let Some(password) = update.cert_password {
                    corp.cert_password = password;
                }
            }
            // Coming with the VPN or not changes nothing in a live tunnel.
            Ok::<bool, CmdError>(CorpNetwork { enabled: before.enabled, ..corp.clone() } != before)
        })
        .map_err(CmdError::io)??;
    emit_state(&app);
    if changed && is_live(&app, &update.id) {
        core::reconnect_if_connected(&app).await?;
    }
    Ok(())
}

/// Connects or disconnects network `id` now, as its button under the main
/// switch does: it joins or leaves the live connection, with the VPN or
/// without it (then the rest goes straight out, and the last one off ends
/// the connection). Whether it comes with the VPN (`enabled`) stays as set.
#[tauri::command]
pub async fn corp_switch(app: AppHandle, id: String, on: bool) -> CmdResult<()> {
    switch(&app, &id, on).await
}

/// One switch at a time. Each reads which networks are live and starts the
/// connection with the change; two at once (two calls of an MCP client, two
/// buttons) would both read the old set, and the later start would drop the
/// network the earlier one brought up.
static SWITCHING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub async fn switch(app: &AppHandle, id: &str, on: bool) -> CmdResult<()> {
    let _turn = SWITCHING.lock().await;
    let known = app.state::<App>().store.lock().unwrap().data.corps.iter().any(|corp| corp.id == id);
    if !known {
        return Err(CmdError::new("notFound", "no such corporate network"));
    }
    let status = app.state::<App>().connection.lock().unwrap().status;
    let mut live = core::live_corps(app);
    if live.iter().any(|known| known == id) == on {
        return Ok(());
    }
    match status {
        core::Status::Disconnected => core::connect_corps(app, vec![id.to_owned()]).await,
        core::Status::Connected => {
            if on {
                live.push(id.to_owned());
            } else {
                live.retain(|known| known != id);
            }
            core::connect_with_corps(app, live).await
        }
        _ => Err(CmdError::new("busy", "the connection is changing; try again in a moment")),
    }
}

/// Where the engine of network `id` looks for a reconnect request.
pub(crate) fn reconnect_file(app: &AppHandle, id: &str) -> std::path::PathBuf {
    // Ids are the app's own (`new_id`), but a file name takes no path.
    let id: String = id.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-').collect();
    app.state::<App>().paths.run_dir.join(format!("corp-{id}.reconnect"))
}

/// Starts a new session of network `id`'s tunnel, the VPN and the other
/// networks untouched: the engine takes the request from a file (it may run
/// as root under the helper). A network that asks for a typed one-time code
/// gets one first, and one with a hardware key its PIN (on the file's
/// second line).
#[tauri::command]
pub async fn corp_reconnect(app: AppHandle, id: String) -> CmdResult<()> {
    let corp = {
        let state = app.state::<App>();
        let live = state.connection.lock().unwrap().corps.contains_key(&id);
        if !live || state.connection.lock().unwrap().status != core::Status::Connected {
            return Err(CmdError::new("notConnected", "this corporate network is not connected"));
        }
        let store = state.store.lock().unwrap();
        store.data.corps.iter().find(|corp| corp.id == id).cloned().ok_or_else(|| CmdError::new("notFound", "no such corporate network"))?
    };
    let mut request = if corp.asks_otp() { ask_otp(&app, &corp).await? } else { String::new() };
    if corp.asks_pin() {
        // The PIN kept for the network, unless the engine forgot it.
        let pin = crate::pins::PINS.or_ask(&id, || ask_pin(&app, &corp)).await?;
        request = format!("{request}\n{pin}");
    }
    crate::state::write_private(&reconnect_file(&app, &id), request.as_bytes()).map_err(CmdError::io)?;
    {
        let state = app.state::<App>();
        let mut connection = state.connection.lock().unwrap();
        if let Some(status) = connection.corps.get_mut(&id) {
            *status = CorpStatus { state: CorpState::Connecting, ..Default::default() };
        }
    }
    emit_state(&app);
    logs::push(&app, &format!("[Info] corp: {}: reconnecting", corp.name));
    Ok(())
}

/// Whether the main switch brings network `id` up with the VPN.
#[tauri::command]
pub fn corp_with_vpn(app: AppHandle, id: String, on: bool) -> CmdResult<()> {
    app.state::<App>()
        .update(|store| -> CmdResult<()> {
            find(&mut store.data.corps, &id)?.enabled = on;
            Ok(())
        })
        .map_err(CmdError::io)??;
    emit_state(&app);
    Ok(())
}

/// Network `id` is in the live connection: a change to it takes a reconnect.
fn is_live(app: &AppHandle, id: &str) -> bool {
    core::live_corps(app).iter().any(|live| live == id)
}

#[tauri::command]
pub async fn corp_delete(app: AppHandle, id: String) -> CmdResult<()> {
    let had = app
        .state::<App>()
        .update(|store| {
            let at = store.data.corps.iter().position(|corp| corp.id == id)?;
            Some(store.data.corps.remove(at))
        })
        .map_err(CmdError::io)?;
    emit_state(&app);
    if had.is_some_and(|corp| is_live(&app, &corp.id)) {
        core::reconnect_if_connected(&app).await?;
    }
    Ok(())
}

/// A reconnect for what the servers pushed is waiting (see `on_log`).
static RELEARNING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// How long it waits for the other tunnels' reports.
const RELEARN_WAIT: std::time::Duration = std::time::Duration::from_secs(2);
/// The longest it waits for tunnels still connecting.
const RELEARN_WAIT_MAX: std::time::Duration = std::time::Duration::from_secs(45);

/// Whether a network of run `generation` is still connecting.
fn still_connecting(app: &AppHandle, generation: u64) -> bool {
    let state = app.state::<App>();
    if state.generation.load(std::sync::atomic::Ordering::SeqCst) != generation {
        return false;
    }
    let connection = state.connection.lock().unwrap();
    connection.corps.values().any(|status| status.state == CorpState::Connecting)
}

/// What the window is told while a hardware key waits for a touch
/// (`corp-touch`).
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct TouchRequest {
    id: String,
    name: String,
    /// Waiting (`touch`), or done (`touched`).
    on: bool,
}

/// Follows the engines' reports on the tunnels (engine/ovpn.go):
/// `corp[<id>]: up {settings}`, `corp[<id>]: down <reason>`,
/// `corp[<id>]: reconnecting`, and `touch` / `touched` around a hardware
/// key's signature. When a server pushed other networks than the run was
/// built with, they are kept and the connection is made again with them.
pub fn on_log(app: &AppHandle, text: &str) {
    let Some((id, report)) = corp::report(text) else { return };
    let state = app.state::<App>();
    // The engine dropped the PIN (refused, the key gone): asked again next.
    if report.trim() == "pin forgotten" {
        crate::pins::PINS.forget(id);
        return;
    }
    if let on @ ("touch" | "touched") = report.trim() {
        let name = state.store.lock().unwrap().data.corps.iter().find(|corp| corp.id == id).map(|corp| corp.name.clone());
        if let Some(name) = name {
            let _ = app.emit("corp-touch", TouchRequest { id: id.to_owned(), name, on: on == "touch" });
        }
        return;
    }
    let status = if report.starts_with("up ") {
        let address = report
            .split_once("\"addresses\":[\"")
            .and_then(|(_, rest)| rest.split('"').next())
            .map(|address| address.split('/').next().unwrap_or(address).to_owned());
        CorpStatus { state: CorpState::Up, address, error: None }
    } else if let Some(reason) = report.strip_prefix("down ") {
        // "AUTH_FAILED; again in 2s" -> "AUTH_FAILED".
        let reason = reason.split("; again in").next().unwrap_or(reason).trim().to_owned();
        let state = if reason.contains("AUTH_FAILED") || !report.contains("; again in") { CorpState::Down } else { CorpState::Connecting };
        CorpStatus { state, address: None, error: Some(reason) }
    } else if report.starts_with("reconnecting") {
        CorpStatus { state: CorpState::Connecting, ..Default::default() }
    } else {
        return;
    };
    {
        let mut connection = state.connection.lock().unwrap();
        // Only networks of this run (a late line of an earlier one is not).
        let Some(known) = connection.corps.get_mut(id) else { return };
        *known = status;
    }
    emit_state(app);

    let Some(pushed) = Pushed::from_log(text) else { return };
    let relearned = state.update(|store| match store.data.corps.iter_mut().find(|corp| corp.id == id) {
        // A WireGuard network's are in its `.conf`, learned at import.
        Some(corp) if corp.kind == CorpKind::WireGuard => false,
        Some(corp) if corp.learned != pushed => {
            corp.learned = pushed;
            corp.use_pushed
        }
        _ => false,
    });
    if let Ok(true) = relearned {
        // Networks that come up together report together: one reconnect for
        // all of them, which reads what each has learned by then, not one
        // (and one more of each tunnel) per report.
        if RELEARNING.swap(true, std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        logs::push(app, "[Info] corp: the server pushed other networks; connecting again with them");
        let generation = state.generation.load(std::sync::atomic::Ordering::SeqCst);
        let app = app.clone();
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(RELEARN_WAIT).await;
            // One restart for all: the networks still coming up (a hardware
            // key waiting for its touch) report first, or each would take
            // one more restart, and one more touch, of its own.
            let deadline = std::time::Instant::now() + RELEARN_WAIT_MAX;
            while std::time::Instant::now() < deadline && still_connecting(&app, generation) {
                tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            }
            RELEARNING.store(false, std::sync::atomic::Ordering::SeqCst);
            core::reconnect_run(&app, generation).await
        });
    }
}
