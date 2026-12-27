//! Automatic server switching: the driver of `uniray_core::failover`, which
//! makes the decisions (the desktop app uses the same ones).
//!
//! Every [`PROBE_INTERVAL`](decide::PROBE_INTERVAL) the live connection is
//! probed through an inbound of its own (see `probe::add_inbound`). After a few
//! failures in a row the other servers are tested past the tunnel, with a real
//! request where memory allows, and the connection moves to the first that
//! works: the same subscription first, the quickest first. The user's choice
//! stays saved; the replacement is layered on top of it (`App::running_server`),
//! and with "go back" on, the choice is tested meanwhile and returned to.
//!
//! Nobody watches a router, so two things differ from the desktop: an outage
//! of the uplink itself is not blamed on the server, and a tripped breaker is
//! lifted after [`BREAKER_PAUSE`].

use std::sync::OnceLock;
use std::thread;
use std::time::{Duration, Instant};

use uniray_core::failover::{self as decide, Action, Probe};
use uniray_core::model::Server;

use crate::app::App;
use crate::probe;

/// How long the automation rests after too many switches in a row.
const BREAKER_PAUSE: Duration = Duration::from_secs(30 * 60);
/// One search for a replacement takes no longer than this (and one test).
const SEARCH_TIME: Duration = Duration::from_secs(120);

/// The monotonic clock of the decisions.
fn now() -> Duration {
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    EPOCH.get_or_init(Instant::now).elapsed()
}

pub fn spawn(app: &'static App) {
    now();
    thread::spawn(move || {
        let mut driver = Driver { offline: false, tripped_at: None };
        loop {
            thread::sleep(decide::PROBE_INTERVAL);
            driver.round(app);
        }
    });
}

struct Driver {
    /// The uplink was down at the last look (said once per outage).
    offline: bool,
    tripped_at: Option<Duration>,
}

impl Driver {
    fn round(&mut self, app: &'static App) {
        let (enabled, back) = app.auto_switch();
        if !enabled {
            self.tripped_at = None;
            return;
        }
        if !app.failover.lock().unwrap().tripped() {
            self.tripped_at = None;
        } else if now().saturating_sub(*self.tripped_at.get_or_insert_with(now)) >= BREAKER_PAUSE {
            app.failover.lock().unwrap().lift_breaker();
            self.tripped_at = None;
            app.log("uniray: auto-switch: on again after a pause");
        } else {
            return;
        }
        let Some(current) = app.probed_server() else { return };
        let ok = app.probe_live();
        if !ok && !app.online() {
            if !std::mem::replace(&mut self.offline, true) {
                app.log("uniray: auto-switch: no internet connection, the server is not changed");
            }
            return;
        }
        self.offline = false;
        match app.decide(&current, |failover| failover.on_probe(now(), ok)) {
            Some(Probe::FindReplacement) => replace(app, &current),
            Some(Probe::BreakerTripped) => app.log(format!(
                "uniray: auto-switch: {} switches in {} min did not help, pausing for {} min",
                decide::BREAKER_SWITCHES,
                decide::BREAKER_WINDOW.as_secs() / 60,
                BREAKER_PAUSE.as_secs() / 60
            )),
            Some(Probe::Idle) if ok && back => go_back(app, &current),
            _ => {}
        }
    }
}

fn replace(app: &'static App, current: &str) {
    app.log(format!("uniray: auto-switch: {} does not answer, looking for another server", app.server_name(current)));
    let servers = app.servers();
    let tried = app.failover.lock().unwrap().tried().to_vec();
    let started = Instant::now();
    let mut found = None;
    for stage in stages(&servers, current, &tried) {
        let Some(stage) = app.reachable(&stage) else { return };
        found = stage.into_iter().take_while(|_| started.elapsed() < SEARCH_TIME).find(|server| app.works(server)).map(|server| server.id);
        if found.is_some() {
            break;
        }
    }
    // Nothing is locked while the core restarts: it reads the choice itself.
    match app.decide(current, |failover| failover.switch_to(now(), current, found)) {
        Some(Action::Switch(to)) => {
            app.log(format!("uniray: auto-switch: {} -> {}", app.server_name(current), app.server_name(&to)));
            app.restart_core();
        }
        Some(Action::NoCandidates) => app.log("uniray: auto-switch: no other server answers either, trying again later"),
        _ => {}
    }
}

fn go_back(app: &'static App, current: &str) {
    let original = {
        let failover = app.failover.lock().unwrap();
        if !failover.recover_due(now()) {
            return;
        }
        failover.original().map(str::to_owned)
    };
    let Some(server) = app.servers().into_iter().find(|server| Some(&server.id) == original.as_ref()) else { return };
    // Only a real request tells that a server works: an open port alone would
    // take the network back to a blocked server again and again.
    if !probe::can_verify(&app.options, &server) {
        return;
    }
    let alive = app.works(&server);
    if let Some(Action::Switch(to)) = app.decide(current, |failover| failover.on_recover_test(now(), alive)) {
        app.log(format!("uniray: auto-switch: {} answers again, going back to it", app.server_name(&to)));
        app.restart_core();
    }
}

/// The candidates in the order they are tested: the subscription of the
/// failed server, then the rest. The core leaves balancer groups out, as the
/// desktop cannot always measure them; here they are tested like any other,
/// after the plain servers of their stage (some subscriptions have only them).
fn stages(servers: &[Server], current: &str, tried: &[String]) -> [Vec<Server>; 2] {
    let group = servers.iter().find(|server| server.id == current).and_then(|server| server.subscription_id.clone());
    let (same, rest) = decide::candidates(servers, current, tried);
    let stage = |ids: Vec<String>, same: bool| {
        let plain = ids.iter().filter_map(|id| servers.iter().find(|server| &server.id == id));
        let balancers = servers.iter().filter(|server| {
            decide::is_balancer(server)
                && server.id != current
                && !tried.contains(&server.id)
                && (group.is_some() && server.subscription_id == group) == same
        });
        plain.chain(balancers).take(decide::MAX_CANDIDATES).cloned().collect()
    };
    [stage(same, true), stage(rest, false)]
}

#[cfg(test)]
mod tests {
    use super::*;
    use uniray_core::model::ServerSource;

    fn server(id: &str, group: &str, balancer: bool) -> Server {
        let mut server = uniray_core::links::parse_many("vless://11111111-2222-3333-4444-555555555555@203.0.113.1:443?security=none#v").servers.remove(0);
        server.id = id.into();
        server.subscription_id = Some(group.into());
        if balancer {
            server.source = ServerSource::Config(serde_json::json!({ "routing": { "balancers": [{ "tag": "b" }] } }));
        }
        server
    }

    #[test]
    fn balancers_are_candidates_after_the_plain_servers_of_their_stage() {
        let servers = [server("b1", "a", true), server("b2", "a", true), server("p", "a", false), server("x", "c", true), server("y", "c", false)];
        let ids = |stage: &[Server]| stage.iter().map(|server| server.id.clone()).collect::<Vec<_>>();
        let [same, rest] = stages(&servers, "b1", &[]);
        assert_eq!((ids(&same), ids(&rest)), (vec!["p".into(), "b2".into()], vec!["y".into(), "x".into()]));
        let [same, rest] = stages(&servers, "p", &["b1".into(), "y".into()]);
        assert_eq!((ids(&same), ids(&rest)), (vec!["b2".into()], vec!["x".into()]));
    }
}
