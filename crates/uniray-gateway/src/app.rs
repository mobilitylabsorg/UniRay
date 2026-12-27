//! The gateway's state: servers, subscriptions, the running core.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::io::{BufRead, BufReader, Read};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use uniray_core::config::{self, LogSink, Runtime, Tun};
use uniray_core::sniffed::{Line as SniffedLine, Sniffed};
use uniray_core::engine as core_engine;
use uniray_core::hwid::{self, Device};
use uniray_core::model::{new_id, Mode, RoutingPreset, Rule, RuleAction, RuleKind, Server, ServerSource, ServiceAction, Settings, Subscription};
use uniray_core::failover::Failover;
use uniray_core::{links, subscription};

use crate::auth::{self, Auth};
use crate::catalog::{self, Geo};
use crate::connections;
use crate::engine::{self, Engine};
use crate::net;
use crate::options::Options;
use crate::probe;

const LOG_LINES: usize = 300;
const READY_TIMEOUT: Duration = Duration::from_secs(15);
const STOP_GRACE: Duration = Duration::from_secs(5);
const PING_TIMEOUT: Duration = Duration::from_secs(3);
const DEFAULT_UPDATE_HOURS: u32 = 12;
/// The user's own rules: a router's page is not a place for thousands.
const MAX_RULES: usize = 500;
/// Subscriptions and pasted servers the user may add on the page (`usub-*`).
const MAX_SUBS: usize = 20;
/// A change of the rules is applied (pushed to the core, or the core is
/// restarted) once the changes stop coming: those made within this time of
/// each other (a row of clicks) share one.
const APPLY_DELAY: Duration = Duration::from_secs(3);

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Status {
    #[default]
    Stopped,
    Starting,
    Running,
    Failed,
}

#[derive(Default)]
pub struct State {
    pub servers: Vec<Server>,
    pub subscriptions: Vec<Subscription>,
    pub selected: Option<String>,
    pub status: Status,
    pub error: Option<String>,
    /// Unix seconds when the core came up.
    pub since: Option<u64>,
    pub updating: bool,
    pub pinging: bool,
    /// Rules made from the Connections page, newest first.
    pub rules: Vec<Rule>,
    /// What the Services page chose; a missing id is `Default`.
    pub services: BTreeMap<String, ServiceAction>,
    /// Local networks and Russian sites go directly (see
    /// `uniray_core::routing::local_and_ru_direct_rules`).
    pub ru_direct: bool,
    pub auto_switch: bool,
    pub auto_recover: bool,
    /// These two were chosen on the page; until then the options decide, also
    /// after a restart with other ones.
    pub auto_chosen: bool,
}

/// What it takes to build the core's config again with other rules, so that
/// the new routing can be pushed to the running core (see `apply_rules`).
struct Hot {
    server: Server,
    settings: Settings,
    runtime: Runtime,
    probe_port: u16,
    api_port: u16,
    /// The config the core runs, API included.
    config: Value,
}

struct Core {
    child: Child,
    hot: Option<Hot>,
    /// For a server Xray cannot run itself.
    engine: Option<Engine>,
    metrics_port: u16,
    /// See `probe::add_inbound`.
    probe_port: u16,
    proxy_tags: Vec<String>,
}

impl Core {
    /// What ended, once Xray or the engine has.
    fn exited(&mut self) -> Option<String> {
        if let Ok(Some(status)) = self.child.try_wait() {
            return Some(format!("xray stopped ({status})"));
        }
        let status = self.engine.as_mut()?.exited()?;
        Some(format!("the engine stopped ({status})"))
    }
}

/// What survives a restart when `DATA_DIR` is mounted.
#[derive(Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Saved {
    /// Name of the selected server; ids change with every fetch.
    selected_name: Option<String>,
    device_seed: Option<String>,
    servers: Vec<Server>,
    subscriptions: Vec<Subscription>,
    rules: Vec<Rule>,
    #[serde(deserialize_with = "lenient_services")]
    services: BTreeMap<String, ServiceAction>,
    /// The page's choice for "local and RU directly"; absent until it is made,
    /// then `RU_DIRECT` no longer counts.
    ru_direct: Option<bool>,
    /// The same for `AUTO_SWITCH` and `AUTO_RECOVER`.
    auto_switch: Option<bool>,
    auto_recover: Option<bool>,
}

/// The service map without the entries whose action this build does not know.
fn lenient_services<'de, D>(deserializer: D) -> Result<BTreeMap<String, ServiceAction>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = BTreeMap::<String, Value>::deserialize(deserializer).unwrap_or_default();
    Ok(raw.into_iter().filter_map(|(id, value)| ServiceAction::deserialize(value).ok().map(|action| (id, action))).collect())
}

pub struct App {
    pub options: Options,
    pub device: Device,
    pub state: Mutex<State>,
    core: Mutex<Option<Core>>,
    pub logs: Mutex<VecDeque<String>>,
    /// Recent connections from Xray's access log: `(unix ms, line)`. Kept in
    /// memory only and bounded, so a busy router neither fills its flash nor
    /// its RAM; the oldest lines fall off.
    access: Mutex<VecDeque<(u64, String)>>,
    /// Which geo databases Xray has; services made of them need them.
    pub geo: Geo,
    /// The page's password.
    pub auth: Auth,
    /// Counts the changes of the rules, to restart the core once after a row of them.
    apply_gen: AtomicU64,
    /// One application of the rules at a time.
    apply_lock: Mutex<()>,
    /// False from a change of the rules until the restart that applies it.
    applied: AtomicBool,
    /// The physical interface, for probes that must not take the tunnel.
    uplink: Option<String>,
    run_dir: PathBuf,
    /// The decisions of the automatic switching (see `failover.rs`). Locked
    /// before `state` where both are needed.
    pub failover: Mutex<Failover>,
    /// One restart at a time: the user, the supervisor, the rules, an update
    /// and the automatic switching all ask for them.
    restart_lock: Mutex<()>,
}

impl App {
    pub fn new(options: Options) -> Self {
        let uplink = net::default_interface();
        let mut saved = load_saved(&options);
        let device = device(&options, uplink.as_deref(), &mut saved);
        let mut state = State {
            servers: saved.servers.clone(),
            subscriptions: saved.subscriptions.clone(),
            rules: saved.rules.clone(),
            services: saved.services.clone(),
            ru_direct: saved.ru_direct.unwrap_or(options.ru_direct),
            auto_switch: saved.auto_switch.unwrap_or(options.auto_switch),
            auto_recover: saved.auto_recover.unwrap_or(options.auto_recover),
            auto_chosen: saved.auto_switch.is_some(),
            ..State::default()
        };
        state.selected = saved
            .selected_name
            .as_ref()
            .and_then(|name| state.servers.iter().find(|server| &server.name == name))
            .map(|server| server.id.clone());
        let geo = Geo::detect(&options.xray, options.asset_dir.as_deref());
        let auth = Auth::new(options.web_password.clone(), &options.data_dir);
        let app = Self {
            options,
            device,
            state: Mutex::new(state),
            core: Mutex::new(None),
            logs: Mutex::new(VecDeque::new()),
            access: Mutex::new(VecDeque::new()),
            geo,
            auth,
            apply_gen: AtomicU64::new(0),
            apply_lock: Mutex::new(()),
            applied: AtomicBool::new(true),
            uplink,
            run_dir: std::env::temp_dir().join("uniray"),
            failover: Mutex::new(Failover::new()),
            restart_lock: Mutex::new(()),
        };
        app.load_links();
        app
    }

    pub fn log(&self, line: impl Into<String>) {
        let line = line.into();
        println!("{line}");
        let mut logs = self.logs.lock().unwrap();
        if logs.len() == LOG_LINES {
            logs.pop_front();
        }
        logs.push_back(line);
    }

    /// The servers this image can run: WireGuard, AmneziaWG and Naive need
    /// the engine, Naive `naive` as well; without them such servers are left
    /// out with a note.
    fn supported(&self, servers: Vec<Server>) -> Vec<Server> {
        let (supported, other): (Vec<Server>, Vec<Server>) =
            servers.into_iter().partition(|server| runnable(&server.source, &self.options.engine, &self.options.naive));
        for server in &other {
            let missing = if self.options.engine.is_file() { &self.options.naive } else { &self.options.engine };
            self.log(format!("uniray: skipped {} ({}): no {}", server.name, server.protocol, missing.display()));
        }
        supported
    }

    /// Share links from `SRV*`, kept apart from the subscriptions.
    fn load_links(&self) {
        let text = self.options.links.join("\n");
        let imported = links::parse_many(&text);
        for error in &imported.errors {
            self.log(format!("uniray: skipped a link: {error}"));
        }
        let servers = self.supported(imported.servers);
        let mut state = self.state.lock().unwrap();
        state.servers.retain(|server| server.subscription_id.is_some());
        let position = 0;
        state.servers.splice(position..position, servers);
    }

    // ---- subscriptions -------------------------------------------------

    /// Fetches every subscription, keeping the old servers of one that fails.
    /// While the core runs, requests go through the tunnel; when that fails
    /// the core is stopped for a moment and the request is made directly, so
    /// a dead server never locks the gateway out of its subscription.
    pub fn update_subscriptions(&'static self) {
        {
            let mut state = self.state.lock().unwrap();
            if state.updating {
                return;
            }
            state.updating = true;
        }
        let sources = self.sources();
        let mut failed_while_running = Vec::new();
        for (id, url, label) in &sources {
            if let Err(err) = self.update_one(id, url, label) {
                let running = self.state.lock().unwrap().status == Status::Running;
                if running && err.network {
                    failed_while_running.push((id.clone(), url.clone(), label.clone()));
                } else {
                    self.log(format!("uniray: subscription {label}: {}", err.message));
                }
            }
        }
        if !failed_while_running.is_empty() {
            self.log("uniray: subscription unreachable through the tunnel, retrying directly");
            self.stop_core();
            for (id, url, label) in &failed_while_running {
                if let Err(err) = self.update_one(id, url, label) {
                    self.log(format!("uniray: subscription {label}: {}", err.message));
                }
            }
            self.restart_core();
        }
        self.ensure_selection();
        self.state.lock().unwrap().updating = false;
        self.save();
    }

    /// Every subscription to fetch, as `(id, url, label)`: those set in the
    /// environment (`sub-1`...), then the ones added on the page that have a
    /// URL (`usub-*`; a pasted server has none and is not fetched).
    fn sources(&self) -> Vec<(String, String, String)> {
        let mut sources: Vec<(String, String, String)> = self
            .options
            .subscriptions
            .iter()
            .enumerate()
            .map(|(index, url)| (format!("sub-{}", index + 1), url.clone(), (index + 1).to_string()))
            .collect();
        let state = self.state.lock().unwrap();
        for sub in &state.subscriptions {
            if sub.id.starts_with("usub-") && !sub.url.is_empty() {
                sources.push((sub.id.clone(), sub.url.clone(), sub.name.clone()));
            }
        }
        sources
    }

    fn update_one(&self, id: &str, url: &str, label: &str) -> Result<(), FetchError> {
        let id = id.to_owned();
        let result = self.fetch(url);
        let mut state = self.state.lock().unwrap();
        if !state.subscriptions.iter().any(|sub| sub.id == id) {
            state.subscriptions.push(Subscription { id: id.clone(), name: host_of(url), url: url.into(), ..Default::default() });
        }
        let parsed = match result {
            Ok(parsed) => parsed,
            Err(err) => {
                if let Some(sub) = state.subscriptions.iter_mut().find(|sub| sub.id == id) {
                    sub.last_error = Some(err.message.clone());
                }
                return Err(err);
            }
        };
        for error in &parsed.errors {
            self.log(format!("uniray: skipped an entry of subscription {label}: {error}"));
        }
        let sub = state.subscriptions.iter_mut().find(|sub| sub.id == id).expect("inserted above");
        parsed.meta.apply(sub, now_secs() as i64);

        let old: Vec<Server> = state.servers.iter().filter(|server| server.subscription_id.as_deref() == Some(&id)).cloned().collect();
        let position = state
            .servers
            .iter()
            .position(|server| server.subscription_id.as_deref() == Some(&id))
            .unwrap_or(state.servers.len());
        state.servers.retain(|server| server.subscription_id.as_deref() != Some(&id));
        let position = position.min(state.servers.len());
        let new = subscription::reconcile(&old, self.supported(parsed.servers), &id);
        let count = new.len();
        state.servers.splice(position..position, new);
        drop(state);
        self.log(format!("uniray: subscription {label} updated, {count} servers"));
        Ok(())
    }

    /// Adds a subscription (an `http(s)` URL) or one or more servers (share
    /// links or a JSON config) from the page, under a new `usub-*` id. A URL
    /// is fetched at once; a bad one is not kept.
    pub fn add_source(&'static self, text: &str) -> Result<(), String> {
        let text = text.trim();
        if text.is_empty() {
            return Err("nothing to add".into());
        }
        if self.state.lock().unwrap().subscriptions.iter().filter(|sub| sub.id.starts_with("usub-")).count() >= MAX_SUBS {
            return Err(format!("at most {MAX_SUBS} added sources"));
        }
        let id = format!("usub-{}", new_id());
        let as_url = (text.starts_with("http://") || text.starts_with("https://")) && !links::is_link(text);
        if as_url {
            let label = host_of(text);
            self.state.lock().unwrap().subscriptions.push(Subscription { id: id.clone(), name: label.clone(), url: text.to_owned(), ..Default::default() });
            let running = self.state.lock().unwrap().status == Status::Running;
            let mut result = self.update_one(&id, text, &label).map_err(|err| (err.message, err.network));
            // Through a dead tunnel the fetch cannot get out: retry past it.
            if matches!(&result, Err((_, true))) && running {
                self.stop_core();
                result = self.update_one(&id, text, &label).map_err(|err| (err.message, err.network));
                self.restart_core();
            }
            if let Err((message, _)) = result {
                self.state.lock().unwrap().subscriptions.retain(|sub| sub.id != id);
                return Err(message);
            }
        } else {
            let (servers, errors) = subscription::parse_body(text);
            for error in &errors {
                self.log(format!("uniray: skipped an entry: {error}"));
            }
            let mut servers = self.supported(servers);
            if servers.is_empty() {
                return Err("no server, subscription or config in the text".into());
            }
            let name = servers.iter().find(|server| !server.name.is_empty()).map_or_else(|| "Added".into(), |server| server.name.clone());
            for server in &mut servers {
                server.subscription_id = Some(id.clone());
            }
            let mut state = self.state.lock().unwrap();
            state.subscriptions.push(Subscription { id: id.clone(), name, url: String::new(), ..Default::default() });
            state.servers.extend(servers);
        }
        self.ensure_selection();
        self.save();
        // Nothing ran before the first source: bring the core up now.
        if self.state.lock().unwrap().status != Status::Running {
            self.restart_core();
        }
        Ok(())
    }

    /// Removes a source added on the page (`usub-*`) and its servers. The
    /// environment's own (`sub-*`, `SRV`) cannot be removed here.
    pub fn remove_source(&'static self, id: &str) -> Result<(), String> {
        if !id.starts_with("usub-") {
            return Err("only sources added on the page can be removed".into());
        }
        let on_it = {
            let mut state = self.state.lock().unwrap();
            if !state.subscriptions.iter().any(|sub| sub.id == id) {
                return Err("no such source".into());
            }
            let selected_group = state
                .selected
                .as_ref()
                .and_then(|sel| state.servers.iter().find(|server| &server.id == sel))
                .and_then(|server| server.subscription_id.clone());
            state.subscriptions.retain(|sub| sub.id != id);
            state.servers.retain(|server| server.subscription_id.as_deref() != Some(id));
            selected_group.as_deref() == Some(id)
        };
        self.ensure_selection();
        self.save();
        if on_it {
            self.failover.lock().unwrap().on_user_select();
            self.restart_core();
        }
        Ok(())
    }

    fn fetch(&self, url: &str) -> Result<subscription::Parsed, FetchError> {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .timeout_global(Some(Duration::from_secs(25)))
            .build()
            .into();
        let headers = hwid::request_headers(&self.device, self.options.send_hwid);
        let hwid_sent = headers.iter().any(|(name, _)| *name == "x-hwid");
        let mut request = agent.get(url);
        for (name, value) in &headers {
            request = request.header(*name, value);
        }
        let mut response = request
            .call()
            .map_err(|err| FetchError { network: true, message: err.to_string() })?;
        let status = response.status().as_u16();
        let response_headers: HashMap<String, String> = response
            .headers()
            .iter()
            .map(|(name, value)| (name.as_str().to_ascii_lowercase(), String::from_utf8_lossy(value.as_bytes()).into_owned()))
            .collect();
        let body = response
            .body_mut()
            .with_config()
            .limit(16 * 1024 * 1024)
            .read_to_string()
            .map_err(|err| FetchError { network: true, message: err.to_string() })?;
        subscription::parse_response(status, &response_headers, &body, hwid_sent)
            .map_err(|err| FetchError { network: false, message: err.to_string() })
    }

    /// Keeps a valid selection: the saved one, else `SERVER`, else the first.
    fn ensure_selection(&self) {
        let mut state = self.state.lock().unwrap();
        let valid = state.selected.as_ref().is_some_and(|id| state.servers.iter().any(|server| &server.id == id));
        if valid {
            return;
        }
        let preferred = self.options.preferred_server.as_ref().and_then(|wanted| {
            let wanted = wanted.to_lowercase();
            state.servers.iter().find(|server| server.name.to_lowercase().contains(&wanted))
        });
        state.selected = preferred.or_else(|| state.servers.first()).map(|server| server.id.clone());
    }

    pub fn select(&'static self, id: &str) -> Result<(), String> {
        {
            let mut state = self.state.lock().unwrap();
            if !state.servers.iter().any(|server| server.id == id) {
                return Err("no such server".into());
            }
            state.selected = Some(id.to_owned());
        }
        // The user's own choice: forget what a failover remembered and lift a
        // tripped breaker, so the automation starts fresh from here.
        self.failover.lock().unwrap().on_user_select();
        self.save();
        self.restart_core();
        Ok(())
    }

    /// Spawns the auto-update loop.
    pub fn spawn_updater(&'static self) {
        thread::spawn(move || {
            // (some subscription was never fetched, some is due): a never
            // fetched one (the router's uplink came up after the container,
            // or the provider was down) is retried soon, with a growing
            // pause; the rest is checked every 15 minutes.
            let check = || {
                let state = self.state.lock().unwrap();
                let now = now_secs() as i64;
                let fetchable = || state.subscriptions.iter().filter(|sub| !sub.url.is_empty());
                let never = fetchable().any(|sub| sub.updated_at.is_none());
                let due = fetchable().any(|sub| {
                    let hours = self.options.update_hours.or(sub.update_interval_hours).unwrap_or(DEFAULT_UPDATE_HOURS);
                    sub.updated_at.is_none_or(|at| now - at >= i64::from(hours) * 3600)
                });
                (never, due)
            };
            let regular = Duration::from_secs(15 * 60);
            let first = Duration::from_secs(20);
            let mut retry = first;
            loop {
                thread::sleep(if check().0 { retry } else { regular });
                if check().1 {
                    self.update_subscriptions();
                }
                retry = if check().0 { (retry * 2).min(regular) } else { first };
            }
        });
    }

    // ---- the core ------------------------------------------------------

    pub fn restart_core(&'static self) {
        let _one_at_a_time = self.restart_lock.lock().unwrap();
        self.stop_core();
        if let Err(err) = self.start_core() {
            self.log(format!("uniray: {err}"));
            let mut state = self.state.lock().unwrap();
            state.status = Status::Failed;
            state.error = Some(err);
        }
    }

    fn start_core(&'static self) -> Result<(), String> {
        // A failover's choice (if one is in effect and still exists) runs in
        // place of the user's saved selection, which stays untouched.
        let server = {
            let failover = self.failover.lock().unwrap();
            let mut state = self.state.lock().unwrap();
            let id = running(&failover, &state);
            let server = id.and_then(|id| state.servers.iter().find(|server| server.id == id).cloned());
            state.status = Status::Starting;
            state.error = None;
            server
        };
        let Some(mut server) = server else {
            self.state.lock().unwrap().status = Status::Stopped;
            return Err("no servers yet: set SUB or SRV".into());
        };
        // A provider's own config: no split routing here, and no geo data in
        // the image. Done before the build, which then adds its own rules
        // (such as answering DNS that arrives through the tunnel).
        if let ServerSource::Config(provider) = &mut server.source {
            config::proxy_everything(provider, &self.options.remote_dns);
        }

        // Resolves the server's name, which the bypass rule needs as an
        // address. The gateway's tunnel is IPv4 only.
        let engine_run = core_engine::prepare(&server, free_port()?, false, &self.options.naive).map_err(|err| err.to_string())?;
        for warning in engine_run.iter().flat_map(|run| &run.warnings) {
            self.log(warning.clone());
        }

        let metrics_port = free_port()?;
        // The engine's own connections to its server leave by the normal
        // interface, not through Xray: less work for a small router, and no
        // chance of them looping back into the engine.
        let mut excluded = net::system_nameservers();
        excluded.extend(engine_run.iter().flat_map(|run| &run.runtime.bypass).filter_map(|bypass| match bypass.addr.ip() {
            IpAddr::V4(ip) => Some(ip),
            IpAddr::V6(_) => None,
        }));
        // With `TUN_CLIENTS` Xray installs no routes: only those devices are
        // sent into the tunnel, by policy routing (see `net`).
        let routes = if self.options.tun_clients.is_empty() { net::tunnel_routes(&excluded) } else { Vec::new() };
        let settings = Settings {
            custom_rules: self.custom_rules(),
            mode: Mode::Tun,
            mixed_port: self.options.mixed_port,
            allow_lan: true,
            routing_preset: RoutingPreset::Global,
            remote_dns: self.options.remote_dns.clone(),
            direct_dns: self.options.direct_dns.clone(),
            log_level: self.options.log_level.clone(),
            ..Settings::default()
        };
        let runtime = Runtime {
            tun: self.options.tun.then(|| Tun::Gateway { name: self.options.tun_name.clone(), routes }),
            mixed_port: Some(self.options.mixed_port),
            metrics_port: Some(metrics_port), metrics_socket: None,
            log: LogSink::Stdout,
            engine: engine_run.as_ref().map(|run| run.runtime.clone()),
            corps: Vec::new(),
        };
        let mut built = config::build(&server, &settings, &runtime).map_err(|err| err.to_string())?;
        if !self.options.access_log {
            built.config["log"]["access"] = json!("none");
        } else if self.options.tun && !self.shows_info() {
            // Through the TUN the access log names IPs; the domain Xray sniffed
            // is only in its info lines, which `forward_output` reads and
            // drops (see uniray_core::sniffed).
            built.config["log"]["loglevel"] = json!("info");
        }
        let probe_port = free_port()?;
        probe::add_inbound(&mut built.config, probe_port, &built.proxy_tags);
        let api_port = if self.options.hot_rules { Some(free_port()?) } else { None };
        if let Some(port) = api_port {
            add_api(&mut built.config, port);
        }

        std::fs::create_dir_all(&self.run_dir).map_err(|err| err.to_string())?;
        let path = self.run_dir.join("config.json");
        // The config holds the server's keys: readable by us alone.
        engine::write_private(&path, &serde_json::to_vec(&built.config).map_err(|err| err.to_string())?)?;

        let mut child = Command::new(&self.options.xray)
            .arg("run")
            .arg("-c")
            .arg(&path)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|err| format!("cannot start {}: {err}", self.options.xray.display()))?;
        self.forward_output(child.stdout.take());
        self.forward_output(child.stderr.take());

        let deadline = Instant::now() + READY_TIMEOUT;
        loop {
            if let Ok(Some(status)) = child.try_wait() {
                return Err(format!("xray exited during startup ({status}), see the log"));
            }
            let ready = [Some(metrics_port), Some(self.options.mixed_port), api_port]
                .iter()
                .flatten()
                .all(|port| TcpStream::connect_timeout(&SocketAddr::from((Ipv4Addr::LOCALHOST, *port)), Duration::from_millis(200)).is_ok());
            if ready {
                break;
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                return Err("xray did not become ready in time".into());
            }
            thread::sleep(Duration::from_millis(100));
        }

        // Started after Xray, so that its config names Xray's process. Xray
        // connects to it only for traffic.
        let engine = match &engine_run {
            Some(run) => match Engine::start(self, &self.options.engine, run, child.id(), &self.run_dir) {
                Ok(engine) => Some(engine),
                Err(err) => {
                    terminate(&mut child);
                    return Err(err);
                }
            },
            None => None,
        };

        if self.options.tun && !self.options.tun_clients.is_empty() {
            match net::apply_client_routing(&self.options.tun_name, &self.options.tun_clients) {
                Ok(()) => self.log(format!("uniray: tunnel for {} only", self.options.tun_clients.join(", "))),
                Err(err) => self.log(format!("uniray: client routing: {err}")),
            }
        }
        self.log(format!("uniray: connected to {}", server.name));
        let hot = api_port.map(|api_port| Hot { server: server.clone(), settings, runtime, probe_port, api_port, config: built.config });
        *self.core.lock().unwrap() = Some(Core { child, hot, engine, metrics_port, probe_port, proxy_tags: built.proxy_tags });
        let mut state = self.state.lock().unwrap();
        state.status = Status::Running;
        state.since = Some(now_secs());
        Ok(())
    }

    pub fn stop_core(&self) {
        let Some(mut core) = self.core.lock().unwrap().take() else { return };
        if self.options.tun && !self.options.tun_clients.is_empty() {
            net::clear_client_routing();
        }
        terminate(&mut core.child);
        if let Some(engine) = core.engine.as_mut() {
            engine.stop();
        }
        // Xray has read it; nothing else needs the server's keys on disk.
        let _ = std::fs::remove_file(self.run_dir.join("config.json"));
        let mut state = self.state.lock().unwrap();
        state.status = Status::Stopped;
        state.since = None;
    }

    /// Restarts the core when it dies on its own.
    pub fn spawn_supervisor(&'static self) {
        thread::spawn(move || {
            let mut backoff = Duration::from_secs(2);
            loop {
                thread::sleep(Duration::from_secs(2));
                // The rest of the core is stopped by the restart.
                let exited = self.core.lock().unwrap().as_mut().and_then(Core::exited);
                let failed = self.state.lock().unwrap().status == Status::Failed;
                if let Some(what) = exited {
                    self.log(format!("uniray: {what}, restarting in {}s", backoff.as_secs()));
                } else if !failed {
                    backoff = Duration::from_secs(2);
                    continue;
                }
                thread::sleep(backoff);
                backoff = (backoff * 2).min(Duration::from_secs(60));
                self.restart_core();
            }
        });
    }

    pub fn forward_output(&'static self, stream: Option<impl Read + Send + 'static>) {
        let Some(stream) = stream else { return };
        thread::spawn(move || {
            let mut sniffed = Sniffed::default();
            let shows_info = self.shows_info();
            for line in BufReader::new(stream).lines().map_while(Result::ok) {
                let line = match sniffed.feed(&line) {
                    SniffedLine::Detail => {
                        if shows_info {
                            self.log(line);
                        }
                        continue;
                    }
                    SniffedLine::Access(rewritten) => rewritten,
                    SniffedLine::Late(source, target, domain) => {
                        self.rename_access(&source, &target, &domain);
                        continue;
                    }
                    SniffedLine::Other(_) => line,
                };
                match access_line(&line) {
                    // Not the log: a router sees thousands of these.
                    Some(access) => self.record_access(access),
                    None => self.log(line),
                }
            }
        });
    }

    /// Whether the user asked for Xray's info lines in the log.
    fn shows_info(&self) -> bool {
        matches!(self.options.log_level.as_str(), "info" | "debug")
    }

    /// The domain of a connection came after its access line (the two logs
    /// are written by separate threads): put it into the line already kept.
    fn rename_access(&self, source: &str, target: &str, domain: &str) {
        let mut access = self.access.lock().unwrap();
        for (_, line) in access.iter_mut().rev().take(256) {
            if let Some(renamed) = uniray_core::sniffed::rename(line, source, target, domain) {
                *line = renamed;
                return;
            }
        }
    }

    fn record_access(&self, line: &str) {
        if !self.options.access_log {
            return;
        }
        let mut access = self.access.lock().unwrap();
        if access.len() >= self.options.access_lines {
            access.pop_front();
        }
        access.push_back((now_millis(), line.to_owned()));
    }

    // ---- connections, rules, services ----------------------------------

    /// One row per address from the recent access log, with the rule of its own if it has one.
    pub fn connections(&self) -> Value {
        let rows = {
            let access = self.access.lock().unwrap();
            let mut rows = connections::summarize(access.iter().map(|(time, line)| (*time, line.as_str())));
            rows.truncate(connections::ROWS);
            rows
        };
        // The router has no processes to name: the device is the label.
        let devices = std::fs::read_to_string(connections::LEASES).map(|text| connections::devices_of(&rows, &connections::parse_leases(&text))).unwrap_or_default();
        let state = self.state.lock().unwrap();
        let rows: Vec<Value> = rows
            .into_iter()
            .map(|row| {
                let rule = state.rules.iter().find(|rule| rule.kind == rule_kind(row.kind) && rule.value.eq_ignore_ascii_case(&row.host));
                let mut value = json!(row);
                value["rule"] = rule.map_or(Value::Null, |rule| json!(rule.action));
                value
            })
            .collect();
        json!({
            "enabled": self.options.access_log,
            "running": state.status == Status::Running,
            "connections": rows,
            "devices": devices,
            "rules": state.rules.len(),
            "ruleList": state.rules.iter().map(|rule| json!({ "host": rule.value, "kind": rule.kind, "action": rule.action })).collect::<Vec<_>>(),
            "ruDirect": { "enabled": state.ru_direct, "geoSite": self.geo.site, "geoIp": self.geo.ip },
            "applying": self.applying(),
        })
    }

    /// The Services page: the catalog with the choice made for each.
    pub fn services(&self) -> Value {
        let state = self.state.lock().unwrap();
        json!({
            "services": catalog::view(&state.services, self.geo),
            "geo": {
                "site": self.geo.site,
                "ip": self.geo.ip,
                "dir": Geo::dir(&self.options.xray, self.options.asset_dir.as_deref()),
            },
            "applying": self.applying(),
        })
    }

    /// Sends one address to `action` from now on; `None` takes its rule away.
    pub fn set_rule(&'static self, host: &str, action: Option<RuleAction>) -> Result<(), String> {
        let host = host.trim().to_ascii_lowercase();
        let kind = valid_host(&host, self.geo)?;
        {
            let mut state = self.state.lock().unwrap();
            let known = state.rules.iter().position(|rule| rule.kind == kind && rule.value.eq_ignore_ascii_case(&host));
            match (known, action) {
                (Some(at), Some(action)) => {
                    state.rules[at].action = action;
                    state.rules[at].enabled = true;
                }
                (Some(at), None) => {
                    state.rules.remove(at);
                }
                (None, Some(action)) => {
                    if state.rules.len() >= MAX_RULES {
                        return Err(format!("at most {MAX_RULES} rules"));
                    }
                    // First, where it wins over the others.
                    state.rules.insert(0, Rule { id: new_id(), kind, value: host, action, enabled: true, target: None });
                }
                (None, None) => return Ok(()),
            }
        }
        self.changed();
        Ok(())
    }

    pub fn set_service(&'static self, id: &str, action: ServiceAction) -> Result<(), String> {
        if !catalog::known(id) {
            return Err("unknown service".into());
        }
        {
            let mut state = self.state.lock().unwrap();
            if action == ServiceAction::Default {
                state.services.remove(id);
            } else {
                state.services.insert(id.to_owned(), action);
            }
        }
        self.changed();
        Ok(())
    }

    /// Turns "local and RU directly" on or off.
    pub fn set_ru_direct(&'static self, on: bool) {
        {
            let mut state = self.state.lock().unwrap();
            if state.ru_direct == on {
                return;
            }
            state.ru_direct = on;
        }
        self.changed();
    }

    /// Saves the rules and applies them once the changes stop coming.
    fn changed(&'static self) {
        self.save();
        let generation = self.apply_gen.fetch_add(1, Ordering::SeqCst) + 1;
        self.applied.store(false, Ordering::SeqCst);
        thread::spawn(move || {
            thread::sleep(APPLY_DELAY);
            if self.apply_gen.load(Ordering::SeqCst) == generation {
                self.apply_rules();
                self.applied.store(true, Ordering::SeqCst);
            }
        });
    }

    /// The user's rules first, then the services they chose (see catalog.rs),
    /// then, if it is on, the "local and RU directly" preset: the services are
    /// the more specific choice, and the preset still comes before everything
    /// a provider's own config says (the core puts these rules in front of
    /// its routing), so it works for config servers too.
    fn custom_rules(&self) -> Vec<Rule> {
        let state = self.state.lock().unwrap();
        let mut rules = state.rules.clone();
        rules.extend(catalog::rules(&state.services, self.geo));
        if state.ru_direct {
            rules.extend(uniray_core::routing::local_and_ru_direct_rules(self.geo.site, self.geo.ip));
        }
        rules
    }

    /// Puts the current rules into effect. Xray reads its rules at start, but
    /// its routing API replaces them in a running core: new connections follow
    /// them at once, and the LAN is not interrupted. That is not possible when
    /// the change reaches beyond the routing (a domain sent `direct` is also
    /// resolved by the direct DNS server, which only a start sets up), or when
    /// the API fails: then the core restarts, which interrupts the LAN for 2-3 s.
    fn apply_rules(&'static self) {
        let _one_at_a_time = self.apply_lock.lock().unwrap();
        if self.options.hot_rules {
            match self.push_rules() {
                Ok(()) => {
                    self.log("uniray: rules applied without a restart");
                    return;
                }
                Err(why) => self.log(format!("uniray: restarting to apply the rules ({why})")),
            }
        }
        self.restart_core();
    }

    fn push_rules(&self) -> Result<(), String> {
        let (server, mut settings, runtime, probe_port, port, running) = {
            let core = self.core.lock().unwrap();
            let hot = core.as_ref().and_then(|core| core.hot.as_ref()).ok_or("the core is not running")?;
            (hot.server.clone(), hot.settings.clone(), hot.runtime.clone(), hot.probe_port, hot.api_port, hot.config.clone())
        };
        settings.custom_rules = self.custom_rules();
        let mut built = config::build(&server, &settings, &runtime).map_err(|err| err.to_string())?;
        probe::add_inbound(&mut built.config, probe_port, &built.proxy_tags);
        add_api(&mut built.config, port);
        if let Some(part) = beyond_routing(&running, &built.config) {
            return Err(format!("{part} changes"));
        }
        std::fs::create_dir_all(&self.run_dir).map_err(|err| err.to_string())?;
        let path = self.run_dir.join("routing.json");
        let body = serde_json::to_vec(&json!({ "routing": built.config["routing"] })).map_err(|err| err.to_string())?;
        engine::write_private(&path, &body)?;
        let result = api_replace_rules(&self.options.xray, port, &path);
        let _ = std::fs::remove_file(&path);
        result?;
        let mut core = self.core.lock().unwrap();
        if let Some(hot) = core.as_mut().and_then(|core| core.hot.as_mut()).filter(|hot| hot.api_port == port) {
            hot.settings = settings;
            hot.config = built.config;
        }
        Ok(())
    }

    /// A restart for the latest change is still to come.
    fn applying(&self) -> bool {
        !self.applied.load(Ordering::SeqCst)
    }

    /// Bytes sent and received through the proxy since the core started.
    pub fn traffic(&self) -> Option<(u64, u64)> {
        let (port, tags) = {
            let core = self.core.lock().unwrap();
            let core = core.as_ref()?;
            (core.metrics_port, core.proxy_tags.clone())
        };
        let agent: ureq::Agent = ureq::Agent::config_builder().timeout_global(Some(Duration::from_secs(1))).build().into();
        let vars: Value = serde_json::from_str(
            &agent.get(&format!("http://127.0.0.1:{port}/debug/vars")).call().ok()?.body_mut().read_to_string().ok()?,
        )
        .ok()?;
        let outbound = &vars["stats"]["outbound"];
        Some(tags.iter().fold((0, 0), |(up, down), tag| {
            (
                up + outbound[tag.as_str()]["uplink"].as_u64().unwrap_or(0),
                down + outbound[tag.as_str()]["downlink"].as_u64().unwrap_or(0),
            )
        }))
    }

    // ---- delay -----------------------------------------------------------

    /// TCP handshake time to every server, measured past the tunnel. A
    /// WireGuard server has no TCP to time: the engine brings its tunnel up
    /// and times a request through it.
    pub fn ping_all(&'static self) {
        let (targets, tunnels): (Vec<(String, String, u16)>, Vec<Server>) = {
            let mut state = self.state.lock().unwrap();
            if state.pinging {
                return;
            }
            state.pinging = true;
            let (tunnels, others): (Vec<&Server>, Vec<&Server>) =
                state.servers.iter().partition(|server| matches!(server.source, ServerSource::WireGuard(_)));
            (
                others.iter().map(|server| (server.id.clone(), server.address.clone(), server.port)).collect(),
                tunnels.into_iter().cloned().collect(),
            )
        };
        thread::spawn(move || {
            for chunk in targets.chunks(8) {
                let handles: Vec<_> = chunk
                    .iter()
                    .cloned()
                    .map(|(id, address, port)| {
                        let uplink = self.uplink.clone();
                        thread::spawn(move || {
                            let delay = if port == 0 || address.is_empty() {
                                None
                            } else {
                                net::tcp_ping(&address, port, uplink.as_deref(), PING_TIMEOUT)
                            };
                            (id, delay)
                        })
                    })
                    .collect();
                for handle in handles {
                    if let Ok((id, delay)) = handle.join() {
                        self.set_delay(&id, delay);
                    }
                }
            }
            // One at a time: each is a whole tunnel, in a container of 64 MB.
            for server in &tunnels {
                let delay = core_engine::prepare(server, 0, false, &self.options.naive)
                    .ok()
                    .flatten()
                    .and_then(|run| engine::probe(&self.options.engine, &run, &self.run_dir, &server.id));
                self.set_delay(&server.id, delay);
            }
            self.state.lock().unwrap().pinging = false;
        });
    }

    fn set_delay(&self, id: &str, delay: Option<u64>) {
        let mut state = self.state.lock().unwrap();
        if let Some(server) = state.servers.iter_mut().find(|server| server.id == id) {
            server.delay_ms = Some(delay.map_or(-1, |ms| ms as i64));
        }
    }

    // ---- automatic switching (see failover.rs) --------------------------

    /// Whether it is on, and whether it goes back to the chosen server.
    pub fn auto_switch(&self) -> (bool, bool) {
        let state = self.state.lock().unwrap();
        (state.auto_switch, state.auto_recover)
    }

    pub fn set_auto_switch(&self, on: bool, back: bool) {
        {
            let mut failover = self.failover.lock().unwrap();
            let mut state = self.state.lock().unwrap();
            if state.auto_switch && !on {
                // The replacement in use becomes the choice: turning the
                // automation off must not interrupt a working connection.
                if let Some(id) = running(&failover, &state) {
                    state.selected = Some(id);
                }
                failover.reset();
            }
            state.auto_switch = on;
            state.auto_recover = back;
            state.auto_chosen = true;
        }
        self.save();
    }

    /// The server to judge: the one in use, also when the core could not
    /// start with it. `None` while the core is stopped or starting.
    pub fn probed_server(&self) -> Option<String> {
        let failover = self.failover.lock().unwrap();
        let state = self.state.lock().unwrap();
        matches!(state.status, Status::Running | Status::Failed).then(|| running(&failover, &state)).flatten()
    }

    /// Takes a decision, unless the server is no longer `current`: the user
    /// may have chosen another one while the probes ran.
    pub fn decide<T>(&self, current: &str, decision: impl FnOnce(&mut Failover) -> T) -> Option<T> {
        let mut failover = self.failover.lock().unwrap();
        let same = {
            let state = self.state.lock().unwrap();
            state.auto_switch && running(&failover, &state).as_deref() == Some(current)
        };
        same.then(|| decision(&mut failover))
    }

    pub fn servers(&self) -> Vec<Server> {
        self.state.lock().unwrap().servers.clone()
    }

    pub fn server_name(&self, id: &str) -> String {
        let state = self.state.lock().unwrap();
        state.servers.iter().find(|server| server.id == id).map_or_else(|| id.to_owned(), |server| server.name.clone())
    }

    /// Whether the running core gets an answer through its server.
    pub fn probe_live(&self) -> bool {
        let port = self.core.lock().unwrap().as_ref().map(|core| core.probe_port);
        port.is_some_and(|port| probe::request(port).is_some())
    }

    /// Whether the uplink itself works, asked past the tunnel.
    pub fn online(&self) -> bool {
        let uplink = self.probe_uplink();
        [("77.88.8.8", 443), ("1.1.1.1", 443), ("8.8.8.8", 443)]
            .iter()
            .any(|(host, port)| net::tcp_ping(host, *port, uplink.as_deref(), PING_TIMEOUT).is_some())
    }

    /// The interface for probes past the tunnel. Read again when the routing
    /// table still names it: the uplink may have come up after the gateway.
    fn probe_uplink(&self) -> Option<String> {
        if self.options.tun && self.options.tun_clients.is_empty() {
            return self.uplink.clone();
        }
        net::default_interface().or_else(|| self.uplink.clone())
    }

    /// Those of `servers` worth a real test, the quickest to accept a
    /// connection first; UDP servers, which cannot be timed so, come last.
    /// `None` while the page's own test runs.
    pub fn reachable(&self, servers: &[Server]) -> Option<Vec<Server>> {
        if std::mem::replace(&mut self.state.lock().unwrap().pinging, true) {
            return None;
        }
        let uplink = self.probe_uplink();
        let mut timed = Vec::new();
        for chunk in servers.chunks(8) {
            timed.extend(thread::scope(|scope| {
                let probes: Vec<_> = chunk
                    .iter()
                    .map(|server| {
                        let uplink = uplink.as_deref();
                        scope.spawn(move || if probe::is_udp(server) { None } else { net::tcp_ping(&server.address, server.port, uplink, PING_TIMEOUT) })
                    })
                    .collect();
                probes.into_iter().map(|probe| probe.join().ok().flatten()).collect::<Vec<_>>()
            }));
        }
        let mut found = Vec::new();
        for (server, delay) in servers.iter().zip(timed) {
            let udp = probe::is_udp(server);
            if !udp {
                self.set_delay(&server.id, delay);
            }
            if delay.is_some() || udp {
                found.push((delay.unwrap_or(u64::MAX), server.clone()));
            }
        }
        self.state.lock().unwrap().pinging = false;
        found.sort_by_key(|(delay, _)| *delay);
        Some(found.into_iter().map(|(_, server)| server).collect())
    }

    /// Whether `server` carries traffic, by a real request past the tunnel;
    /// without the memory for one, an open port has to do (see `reachable`).
    pub fn works(&self, server: &Server) -> bool {
        if !probe::can_verify(&self.options, server) {
            return true;
        }
        match probe::through(&self.options, server, self.probe_uplink().as_deref(), &self.run_dir) {
            Ok(_) => true,
            Err(why) => {
                self.log(format!("uniray: auto-switch: {}: {why}", server.name));
                self.set_delay(&server.id, None);
                false
            }
        }
    }

    // ---- views and persistence ------------------------------------------

    pub fn view(&self) -> Value {
        let failover = self.failover.lock().unwrap();
        let state = self.state.lock().unwrap();
        let servers: Vec<Value> = state
            .servers
            .iter()
            .map(|server| {
                json!({
                    "id": server.id,
                    "name": server.name,
                    "protocol": server.protocol,
                    "transport": server.transport,
                    "security": server.security,
                    "group": server.subscription_id,
                    "delay": server.delay_ms,
                })
            })
            .collect();
        let subscriptions: Vec<Value> = state
            .subscriptions
            .iter()
            .map(|sub| {
                json!({
                    "id": sub.id,
                    "name": sub.name,
                    "updatedAt": sub.updated_at,
                    "userInfo": sub.user_info,
                    "lastError": sub.last_error,
                    "supportUrl": sub.support_url,
                    "removable": sub.id.starts_with("usub-"),
                })
            })
            .collect();
        // `selected` stays the user's choice; `active` is the server that
        // stands in for it, if one does.
        let auto_switch = json!({
            "enabled": state.auto_switch,
            "recover": state.auto_recover,
            "active": running(&failover, &state).filter(|id| state.selected.as_ref() != Some(id)),
            "tripped": failover.tripped(),
        });
        json!({
            "status": state.status,
            "error": state.error,
            "since": state.since,
            "selected": state.selected,
            "autoSwitch": auto_switch,
            "updating": state.updating,
            "pinging": state.pinging,
            "servers": servers,
            "subscriptions": subscriptions,
            "hwid": self.device.hwid,
            "tun": self.options.tun,
            "rules": state.rules.len(),
            "accessLog": self.options.access_log,
            "hotRules": self.options.hot_rules,
            "auth": {
                "mode": match self.auth.mode() {
                    auth::Mode::Env => "env",
                    auth::Mode::Stored => "stored",
                    auth::Mode::Open => "open",
                },
                "banner": self.auth.banner(),
                "persistent": self.auth.persistent(),
            },
            "mixedPort": self.options.mixed_port,
            "version": env!("CARGO_PKG_VERSION"),
        })
    }

    fn save(&self) {
        if !self.options.data_dir.is_dir() {
            return;
        }
        let saved = {
            let state = self.state.lock().unwrap();
            Saved {
                selected_name: state
                    .selected
                    .as_ref()
                    .and_then(|id| state.servers.iter().find(|server| &server.id == id))
                    .map(|server| server.name.clone()),
                device_seed: load_saved(&self.options).device_seed,
                // Static links come from the environment every start.
                servers: state.servers.iter().filter(|server| server.subscription_id.is_some()).cloned().collect(),
                subscriptions: state.subscriptions.clone(),
                rules: state.rules.clone(),
                services: state.services.clone(),
                ru_direct: Some(state.ru_direct),
                auto_switch: state.auto_chosen.then_some(state.auto_switch),
                auto_recover: state.auto_chosen.then_some(state.auto_recover),
            }
        };
        write_saved(&self.options, &saved);
    }
}

#[derive(Debug)]
struct FetchError {
    /// The request did not get an answer (as opposed to a bad answer).
    network: bool,
    message: String,
}

/// Adds Xray's gRPC API, the routing service only, on a loopback port, with
/// the rule that sends its inbound there (first, so that no user rule can
/// shadow it).
fn add_api(config: &mut Value, port: u16) {
    config["api"] = json!({ "tag": "api", "services": ["RoutingService"] });
    if let Some(inbounds) = config["inbounds"].as_array_mut() {
        inbounds.push(json!({
            "tag": "api-in",
            "listen": "127.0.0.1",
            "port": port,
            "protocol": "dokodemo-door",
            "settings": { "address": "127.0.0.1" },
        }));
    }
    if let Some(rules) = config["routing"]["rules"].as_array_mut() {
        rules.insert(0, json!({ "inboundTag": ["api-in"], "outboundTag": "api" }));
    }
}

/// The part of the config, other than the routing, that differs between the
/// running core's and the new one; the routing API cannot change it.
fn beyond_routing(running: &Value, new: &Value) -> Option<&'static str> {
    ["dns", "inbounds", "outbounds"].into_iter().find(|part| running[*part] != new[*part])
}

/// `xray api adrules` without `-append`: the rules in the file replace all
/// of the running core's, in one step. Xray is the only client of its API
/// that ships; the helper is a short-lived process of the same binary.
fn api_replace_rules(xray: &Path, port: u16, rules: &Path) -> Result<(), String> {
    let mut child = Command::new(xray)
        .args(["api", "adrules", "-t", "5", "-s", &format!("127.0.0.1:{port}")])
        .arg(rules)
        .env("GOMEMLIMIT", "24MiB")
        .env("GOGC", "50")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| format!("cannot start {}: {err}", xray.display()))?;
    let deadline = Instant::now() + Duration::from_secs(10);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(20)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("the routing API did not answer".into());
            }
        }
    };
    if status.success() {
        return Ok(());
    }
    let mut message = String::new();
    if let Some(stderr) = child.stderr.take() {
        let _ = stderr.take(512).read_to_string(&mut message);
    }
    Err(format!("the routing API refused ({status}): {}", message.trim()))
}

/// The server the core runs, or is to run: the automatic switching's
/// replacement while it exists, else the user's choice.
fn running(failover: &Failover, state: &State) -> Option<String> {
    let replacement = failover.active().filter(|id| state.servers.iter().any(|server| server.id == *id));
    replacement.map(str::to_owned).or_else(|| state.selected.clone())
}

fn saved_path(options: &Options) -> PathBuf {
    options.data_dir.join("uniray.json")
}

fn load_saved(options: &Options) -> Saved {
    std::fs::read(saved_path(options))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn write_saved(options: &Options, saved: &Saved) {
    let path = saved_path(options);
    let tmp = path.with_extension("tmp");
    if let Ok(bytes) = serde_json::to_vec(saved) {
        if std::fs::write(&tmp, bytes).is_ok() {
            let _ = std::fs::rename(&tmp, &path);
        }
    }
}

/// The HWID must stay the same across restarts or every restart takes another
/// device slot. Sources, best first: `HWID`, the seed kept in `DATA_DIR`, the
/// veth's MAC address (RouterOS keeps it in the container's settings).
fn device(options: &Options, uplink: Option<&str>, saved: &mut Saved) -> Device {
    let identity = if let Some(hwid) = options.hwid.clone() {
        hwid
    } else {
        let seed = saved.device_seed.clone().or_else(|| uplink.and_then(net::mac_address)).unwrap_or_else(|| {
            let seed = new_id();
            saved.device_seed = Some(seed.clone());
            if options.data_dir.is_dir() {
                write_saved(options, saved);
            }
            seed
        });
        hwid::derive_hwid(&seed)
    };
    Device {
        hwid: identity,
        os: "RouterOS".into(),
        os_version: std::fs::read_to_string("/proc/sys/kernel/osrelease").unwrap_or_default().trim().to_owned(),
        model: options.device_model.clone(),
        app_version: env!("CARGO_PKG_VERSION").into(),
    }
}

/// Whether the image has what `source` runs on.
fn runnable(source: &ServerSource, engine: &Path, naive: &Path) -> bool {
    match source {
        ServerSource::Outbound(_) | ServerSource::Config(_) => true,
        ServerSource::WireGuard(_) => engine.is_file(),
        ServerSource::Naive(_) => engine.is_file() && naive.is_file(),
    }
}

/// SIGTERM, which lets Xray remove its routes and interface, then a kill.
pub fn terminate(child: &mut Child) {
    if matches!(child.try_wait(), Ok(None)) {
        // SAFETY: the pid is our child, not yet reaped.
        unsafe {
            libc::kill(child.id() as libc::pid_t, libc::SIGTERM);
        }
        let deadline = Instant::now() + STOP_GRACE;
        while Instant::now() < deadline && matches!(child.try_wait(), Ok(None)) {
            thread::sleep(Duration::from_millis(50));
        }
    }
    let _ = child.kill();
    let _ = child.wait();
}

pub fn free_port() -> Result<u16, String> {
    TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .and_then(|listener| listener.local_addr())
        .map(|addr| addr.port())
        .map_err(|err| err.to_string())
}

fn host_of(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    rest.split(['/', '?', '#']).next().unwrap_or(rest).to_owned()
}

/// The access log line inside Xray's output, from `from` on, with the
/// timestamp and the core's own counter reads left out.
fn access_line(line: &str) -> Option<&str> {
    let at = line.find("from ")?;
    let (prefix, text) = line.split_at(at);
    // Only a timestamp may come before: `2026/10/07 00:59:53.168212 from ...`.
    if prefix.len() > 32 || prefix.contains('[') || !text.contains(" accepted ") || text.contains(config::TAG_METRICS_IN) || text.contains(probe::TAG_IN) {
        return None;
    }
    Some(text.trim_end())
}

fn rule_kind(kind: &str) -> RuleKind {
    if kind == "ip" { RuleKind::Ip } else { RuleKind::Domain }
}

/// What a rule from the page may name: a domain made of plain characters, an
/// IP address, an IPv4 or IPv6 subnet (`10.0.0.0/8`), or `geoip:xx` /
/// `geosite:name`, the last two only when Xray has the database. The other
/// matchers Xray reads (`regexp:`, `keyword:`, `ext:`, `full:`, `domain:`)
/// do not get through: a regular expression or a substring can catch far
/// more than its author means, and the page is not the place for them.
fn valid_host(host: &str, geo: Geo) -> Result<RuleKind, String> {
    if connections::is_ip(host) {
        return Ok(RuleKind::Ip);
    }
    if let Some((address, prefix)) = host.split_once('/') {
        let max = match address.parse::<IpAddr>() {
            Ok(IpAddr::V4(_)) => 32,
            Ok(IpAddr::V6(_)) => 128,
            Err(_) => return Err("not a subnet: expected 10.0.0.0/8 or 2001:db8::/32".into()),
        };
        // A prefix of 0 is "the whole internet", not what a rule for a subnet means.
        let in_range = prefix.bytes().all(|byte| byte.is_ascii_digit()) && prefix.parse::<u8>().is_ok_and(|bits| (1..=max).contains(&bits));
        return if in_range { Ok(RuleKind::Ip) } else { Err(format!("the prefix must be from 1 to {max}")) };
    }
    if let Some(code) = host.strip_prefix("geoip:") {
        let plain = !code.is_empty() && code.len() <= 32 && code.bytes().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-' || byte == b'_');
        return match (plain, geo.ip) {
            (false, _) => Err("geoip: takes a country code such as ru, or private".into()),
            (true, false) => Err("geoip.dat is not installed (see the README)".into()),
            (true, true) => Ok(RuleKind::Ip),
        };
    }
    if let Some(name) = host.strip_prefix("geosite:") {
        // `name`, or `name@attribute` (`geosite:google@cn`), as Xray spells them.
        let part = |text: &str| !text.is_empty() && text.len() <= 64 && text.bytes().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'-' | b'_' | b'!' | b'.'));
        let (list, attribute) = name.split_once('@').map_or((name, None), |(list, attribute)| (list, Some(attribute)));
        return match (part(list) && attribute.is_none_or(part), geo.site) {
            (false, _) => Err("geosite: takes a list name such as category-ru".into()),
            (true, false) => Err("geosite.dat is not installed (see the README)".into()),
            (true, true) => Ok(RuleKind::Domain),
        };
    }
    let plain = host.len() <= 253
        && host.contains('.')
        && !host.starts_with(['.', '-'])
        && !host.ends_with(['.', '-'])
        && host.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'.' || byte == b'-' || byte == b'_');
    if plain { Ok(RuleKind::Domain) } else { Err("not a domain name, IP address, subnet or geoip:/geosite: list".into()) }
}

pub fn now_millis() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |elapsed| elapsed.as_millis() as u64)
}

pub fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|elapsed| elapsed.as_secs()).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_api_comes_first_and_only_the_routing_is_pushed() {
        let mut running = json!({
            "dns": { "servers": ["1.1.1.1"] },
            "inbounds": [{ "tag": "mixed" }],
            "outbounds": [{ "tag": "proxy" }],
            "routing": { "rules": [{ "outboundTag": "proxy" }] },
        });
        add_api(&mut running, 4321);
        assert_eq!(running["routing"]["rules"][0], json!({ "inboundTag": ["api-in"], "outboundTag": "api" }));
        assert_eq!(running["routing"]["rules"].as_array().unwrap().len(), 2);
        assert_eq!(running["inbounds"][1]["port"], 4321);
        assert_eq!(running["inbounds"][1]["listen"], "127.0.0.1");

        let mut new = running.clone();
        new["routing"]["rules"].as_array_mut().unwrap().push(json!({ "domain": ["domain:a.com"], "outboundTag": "block" }));
        assert_eq!(beyond_routing(&running, &new), None);
        new["dns"]["servers"] = json!([{ "address": "localhost", "domains": ["domain:a.com"] }, "1.1.1.1"]);
        assert_eq!(beyond_routing(&running, &new), Some("dns"));
    }

    use super::*;

    #[test]
    fn access_lines_are_told_from_the_rest() {
        let line = "2026/10/07 00:59:53.168212 from 192.168.1.7:51514 accepted tcp:example.com:443 [tun -> proxy]";
        assert_eq!(access_line(line), Some("from 192.168.1.7:51514 accepted tcp:example.com:443 [tun -> proxy]"));
        assert!(access_line("from 127.0.0.1:5 accepted tcp:127.0.0.1:80 [uniray-metrics -> metrics]").is_none());
        assert!(access_line("2026/10/07 00:59:53 [Warning] from here, something accepted").is_none());
        assert!(access_line("uniray: connected to a server").is_none());
    }

    #[test]
    fn rules_from_the_page_name_addresses_subnets_and_geo_lists() {
        let both = Geo { site: true, ip: true };
        assert_eq!(valid_host("example.com", both), Ok(RuleKind::Domain));
        assert_eq!(valid_host("10.0.0.1", both), Ok(RuleKind::Ip));
        assert_eq!(valid_host("2001:db8::1", both), Ok(RuleKind::Ip));
        for subnet in ["10.0.0.0/8", "213.180.192.0/19", "192.168.1.5/32", "2001:db8::/32", "fe80::/10"] {
            assert_eq!(valid_host(subnet, both), Ok(RuleKind::Ip), "{subnet}");
        }
        assert_eq!(valid_host("geoip:ru", both), Ok(RuleKind::Ip));
        assert_eq!(valid_host("geoip:private", both), Ok(RuleKind::Ip));
        assert_eq!(valid_host("geosite:category-ru", both), Ok(RuleKind::Domain));
        assert_eq!(valid_host("geosite:google@cn", both), Ok(RuleKind::Domain));
        assert_eq!(valid_host("geosite:geolocation-!cn", both), Ok(RuleKind::Domain));
        let bad = [
            "", "a b.com", "localhost", ".com", "domain:x.com", "x.com\n", "regexp:.*", "keyword:ads", "ext:file.dat:tag", "full:x.com",
            "10.0.0.0/33", "10.0.0.0/0", "10.0.0.0/", "10.0.0.0/-8", "10.0.0.0/+8", "10.0.0.0/8/8", "example.com/24", "2001:db8::/129", "/8",
            "geoip:", "geoip:RU", "geoip:r u", "geoip:ru,us", "geosite:", "geosite:a@", "geosite:@cn", "geosite:a b", "geosite:regexp:x", "geosite:a/b",
        ];
        for bad in bad {
            assert!(valid_host(bad, both).is_err(), "{bad}");
        }
    }

    #[test]
    fn geo_matchers_need_their_databases() {
        let none = Geo::default();
        assert!(valid_host("geoip:ru", none).unwrap_err().contains("geoip.dat"));
        assert!(valid_host("geosite:category-ru", none).unwrap_err().contains("geosite.dat"));
        assert!(valid_host("geoip:ru", Geo { site: true, ip: false }).is_err());
        assert!(valid_host("geosite:category-ru", Geo { site: false, ip: true }).is_err());
        // Nothing else needs a database.
        assert_eq!(valid_host("10.0.0.0/8", none), Ok(RuleKind::Ip));
        assert_eq!(valid_host("example.com", none), Ok(RuleKind::Domain));
    }

    #[test]
    fn engine_servers_need_their_binaries() {
        let dir = std::env::temp_dir().join(format!("uniray-gateway-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (engine, naive) = (dir.join("uniray-engine"), dir.join("naive"));
        let server = |link: &str| links::parse_many(link).servers.remove(0).source;
        let vless = server("vless://11111111-2222-3333-4444-555555555555@203.0.113.1:443?security=none#v");
        let wireguard = server(
            "wireguard://YNXtAzepDqRv9H52osJVDQnznT5AM11eCK3ESpwSt04=@203.0.113.1:51820\
             ?publickey=Z1XXLsKYkYxuiYjJIkRvtIKFepCYHTgON%2BGfPFp9rhs%3D&address=10.0.0.2%2F32#w",
        );
        let naive_server = server("naive+https://user:pass@example.com:443#n");

        // Neither binary: Xray's servers only.
        assert!(runnable(&vless, &engine, &naive));
        assert!(!runnable(&wireguard, &engine, &naive));
        assert!(!runnable(&naive_server, &engine, &naive));
        // The engine: WireGuard and AmneziaWG; Naive needs naive as well.
        std::fs::write(&engine, b"").unwrap();
        assert!(runnable(&wireguard, &engine, &naive));
        assert!(!runnable(&naive_server, &engine, &naive));
        std::fs::write(&naive, b"").unwrap();
        assert!(runnable(&naive_server, &engine, &naive));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
