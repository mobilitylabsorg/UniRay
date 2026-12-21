//! Auto-failover and auto-recover (desktop): the driver of
//! `uniray_core::failover`, which makes the decisions. It probes the live
//! tunnel every 30 s, measures candidates with the ordinary delay test and
//! switches the way a manual choice does (select, then `reconnect_if_connected`),
//! so the Kill Switch, routing and corporate networks behave the same.
//! With both settings off it does nothing at all. Android: not enabled.

use tauri::AppHandle;

#[cfg(desktop)]
mod desktop {
    use std::sync::{LazyLock, Mutex};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    use serde::Serialize;
    use tauri::async_runtime::JoinHandle;
    use tauri::{AppHandle, Emitter, Manager};
    use uniray_core::failover::{self as decide, Action, Failover, Probe, Switches};

    use crate::app::{emit_state, App};
    use crate::core::{self, Status};
    use crate::logs;

    static STATE: LazyLock<Mutex<Failover>> = LazyLock::new(|| Mutex::new(Failover::new()));
    static DRIVER: Mutex<Option<JoinHandle<()>>> = Mutex::new(None);
    static EPOCH: LazyLock<Instant> = LazyLock::new(Instant::now);

    fn now() -> Duration {
        EPOCH.elapsed()
    }

    /// Shown to the user as a toast, see `events.failover` in the UI.
    #[derive(Clone, Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Notice {
        /// `switched`, `recovered`, `breaker` or `noCandidates`.
        kind: &'static str,
        from: String,
        to: String,
    }

    pub fn reset() {
        STATE.lock().unwrap().reset();
        SAID_NO_RECOVERY.store(false, Ordering::Relaxed);
    }

    /// The failover target the connection runs on in place of the saved choice.
    pub fn active_override() -> Option<String> {
        STATE.lock().unwrap().active().map(str::to_owned)
    }

    /// Said once per failover that going back needs a measurement.
    static SAID_NO_RECOVERY: AtomicBool = AtomicBool::new(false);

    /// Whether the candidates cannot be measured: a measurement is a separate
    /// Xray beside the live one, and in TUN mode (and under the Kill Switch)
    /// its traffic goes into the dead tunnel or is blocked. Then a replacement
    /// is chosen by "switch and verify": the regular probes judge it.
    fn blind(settings: &uniray_core::model::Settings) -> bool {
        settings.mode == uniray_core::model::Mode::Tun || settings.kill_switch
    }

    pub fn start(app: &AppHandle) {
        let app = app.clone();
        let task = tauri::async_runtime::spawn(async move {
            // Settle first: the connection was just made.
            loop {
                tokio::time::sleep(decide::PROBE_INTERVAL).await;
                round(&app).await;
            }
        });
        if let Some(previous) = DRIVER.lock().unwrap().replace(task) {
            previous.abort();
        }
    }

    pub fn stop() {
        if let Some(task) = DRIVER.lock().unwrap().take() {
            task.abort();
        }
    }

    /// The server the connection is on, when it is up with one.
    fn live_server(app: &AppHandle) -> Option<String> {
        let connection = app.state::<App>().connection.lock().unwrap().clone();
        (connection.status == Status::Connected).then_some(connection.server_id).flatten()
    }

    fn name_of(app: &AppHandle, id: &str) -> String {
        let state = app.state::<App>();
        let store = state.store.lock().unwrap();
        store.data.servers.iter().find(|server| server.id == id).map_or_else(|| id.to_owned(), |server| server.name.clone())
    }

    fn notify(app: &AppHandle, kind: &'static str, from: &str, to: &str) {
        let (from, to) = (name_of(app, from), name_of(app, to));
        let line = match kind {
            "switched" => format!("[Warning] failover: {from} does not answer, switching to {to}"),
            "recovered" => format!("[Info] failover: {from} answers again, going back to it from {to}"),
            "breaker" => format!("[Error] failover: {} switches in {} min did not help, automatic switching stopped until you act", decide::BREAKER_SWITCHES, decide::BREAKER_WINDOW.as_secs() / 60),
            _ => format!("[Warning] failover: {from} does not answer and no other server does either"),
        };
        logs::push(app, &line);
        let _ = app.emit("failover", Notice { kind, from, to });
    }

    async fn round(app: &AppHandle) {
        let state = app.state::<App>();
        let settings = state.store.lock().unwrap().data.settings.clone();
        let switches = Switches { failover: settings.auto_failover, recover: settings.auto_recover };
        if !switches.failover && !switches.recover {
            return;
        }
        // Not while a connect, a disconnect or a delay test is going on.
        let Some(current) = live_server(app) else { return };
        if state.testing.load(Ordering::Relaxed) || STATE.lock().unwrap().tripped() {
            return;
        }
        let ok = crate::monitor::probe(app).await;
        if live_server(app).as_deref() != Some(current.as_str()) {
            return;
        }
        if switches.failover {
            let probe = STATE.lock().unwrap().on_probe(now(), ok);
            match probe {
                Probe::Idle => {}
                Probe::BreakerTripped => return notify(app, "breaker", &current, &current),
                Probe::FindReplacement => return replace(app, &current, blind(&settings)).await,
            }
        }
        if switches.recover && ok {
            recover(app, &current, blind(&settings)).await;
        }
    }

    async fn replace(app: &AppHandle, current: &str, blind: bool) {
        let servers = app.state::<App>().store.lock().unwrap().data.servers.clone();
        let mut best = None;
        let stages = if blind {
            best = STATE.lock().unwrap().next_blind(&servers, current);
            Vec::new()
        } else {
            let tried = STATE.lock().unwrap().tried().to_vec();
            let (same, rest) = decide::candidates(&servers, current, &tried);
            vec![same, rest]
        };
        for stage in stages {
            if stage.is_empty() {
                continue;
            }
            let Some(measured) = measure(app, &stage).await else { return };
            best = decide::best(&measured);
            if best.is_some() {
                break;
            }
        }
        // The user may have acted while the measuring went on.
        if live_server(app).as_deref() != Some(current) {
            return;
        }
        let action = STATE.lock().unwrap().switch_to(now(), current, best);
        match action {
            Action::None => {}
            Action::NoCandidates => notify(app, "noCandidates", current, current),
            Action::Switch(to) => switch(app, "switched", current, &to),
        }
    }

    async fn recover(app: &AppHandle, current: &str, blind: bool) {
        if blind {
            // Going back blindly could land on a dead server: only when it can be measured.
            if STATE.lock().unwrap().original().is_some() && !SAID_NO_RECOVERY.swap(true, Ordering::Relaxed) {
                logs::push(app, "[Info] failover: going back to the chosen server is not checked in TUN mode or under the Kill Switch (it cannot be measured there); choose it yourself");
            }
            return;
        }
        let Some(original) = ({
            let state = STATE.lock().unwrap();
            state.recover_due(now()).then(|| state.original().map(str::to_owned)).flatten()
        }) else {
            return;
        };
        let Some(measured) = measure(app, std::slice::from_ref(&original)).await else { return };
        let alive = decide::best(&measured).is_some();
        if live_server(app).as_deref() != Some(current) {
            return;
        }
        let action = STATE.lock().unwrap().on_recover_test(now(), alive);
        if let Action::Switch(to) = action {
            switch(app, "recovered", &to, current);
        }
    }

    /// `from` is the server that failed (or, for a recovery, the original that
    /// answers again) and `to` the one the other is swapped for (for a recovery,
    /// the one being left). Runs on a task of its own: connecting stops the
    /// monitor, and with it this driver, which must not cut the switch in half.
    fn switch(app: &AppHandle, kind: &'static str, from: &str, to: &str) {
        notify(app, kind, from, to);
        let app = app.clone();
        tauri::async_runtime::spawn(async move {
            // The saved choice stays the user's: the connection takes the target
            // from `active_override` (the machine set it), see `core::start`.
            if let Err(err) = core::reconnect_if_connected(&app).await {
                logs::push(&app, &format!("[Error] failover: the switch failed: {}", err.message));
            }
        });
    }

    /// Delays of `ids` by the ordinary delay test, `None` when it cannot run
    /// now (the user's own test is going).
    async fn measure(app: &AppHandle, ids: &[String]) -> Option<Vec<(String, i64)>> {
        let state = app.state::<App>();
        if state.testing.compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst).is_err() {
            return None;
        }
        state.test_cancel.store(false, Ordering::SeqCst);
        let servers: Vec<_> = {
            let store = state.store.lock().unwrap();
            store.data.servers.iter().filter(|server| ids.contains(&server.id)).cloned().collect()
        };
        let results = Mutex::new(Vec::new());
        let done = core::measure_delays(app, servers, |id, delay| results.lock().unwrap().push((id.to_owned(), delay))).await;
        state.testing.store(false, Ordering::SeqCst);
        if let Err(err) = done {
            logs::push(app, &format!("[Warning] failover: measuring failed: {}", err.message));
        }
        let results = results.into_inner().unwrap();
        {
            let mut store = state.store.lock().unwrap();
            for (id, delay) in &results {
                if let Some(server) = store.data.servers.iter_mut().find(|server| &server.id == id) {
                    server.delay_ms = Some(*delay);
                }
            }
        }
        emit_state(app);
        Some(results)
    }
}

#[cfg(desktop)]
pub fn start(app: &AppHandle) {
    desktop::start(app);
}
#[cfg(desktop)]
pub fn active_override() -> Option<String> {
    desktop::active_override()
}
#[cfg(desktop)]
pub fn stop() {
    desktop::stop();
}
/// The user connected, disconnected or chose a server: forget what a failover
/// remembered and lift a tripped breaker.
#[cfg(desktop)]
pub fn reset() {
    desktop::reset();
}

#[cfg(mobile)]
pub fn start(_app: &AppHandle) {}
#[cfg(mobile)]
pub fn active_override() -> Option<String> {
    None
}
#[cfg(mobile)]
pub fn stop() {}
#[cfg(mobile)]
pub fn reset() {}
