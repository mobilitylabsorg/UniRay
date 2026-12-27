//! Automatic server switching: the decisions of "auto-failover" and
//! "auto-recover", as a state machine that touches neither the network nor
//! the clock. The app feeds it probe results and the time and does what it
//! answers; see `src-tauri/src/failover.rs`.
//!
//! Failover: after [`FAILURES_TO_SWITCH`] failed probes in a row the app
//! measures the other servers (same subscription first) and switches to the
//! best live one, with a [`COOLDOWN`] after each switch and a circuit breaker
//! of [`BREAKER_SWITCHES`] switches per [`BREAKER_WINDOW`]: the next one stops
//! the automation until the user acts. Recovery: after a failover, the server
//! the user had chosen is tested every [`RECOVER_INTERVAL`] and the connection
//! goes back to it after [`HEALTHY_TO_RECOVER`] good tests in a row.

use std::time::Duration;

use crate::model::{Server, ServerSource};

/// How often the live connection is probed.
pub const PROBE_INTERVAL: Duration = Duration::from_secs(30);
/// Failed probes in a row that make a switch.
pub const FAILURES_TO_SWITCH: u32 = 3;
/// No second switch this soon after one.
pub const COOLDOWN: Duration = Duration::from_secs(60);
/// Switches within [`BREAKER_WINDOW`] after which the automation stops.
pub const BREAKER_SWITCHES: usize = 3;
pub const BREAKER_WINDOW: Duration = Duration::from_secs(10 * 60);
/// How often the original server is tested after a failover.
pub const RECOVER_INTERVAL: Duration = Duration::from_secs(60);
/// Good tests of the original server in a row that bring the connection back.
pub const HEALTHY_TO_RECOVER: u32 = 2;
/// Waits before looking for a replacement again after "nobody answers":
/// the first, the second, every later one.
pub const SEARCH_BACKOFF: [Duration; 3] = [Duration::from_secs(40), Duration::from_secs(120), Duration::from_secs(300)];
/// Servers measured at once per stage when looking for a replacement.
pub const MAX_CANDIDATES: usize = 24;

/// What the user told us to do.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Switches {
    pub failover: bool,
    pub recover: bool,
}

/// What the app should do after a probe.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Probe {
    /// Nothing (healthy, or too few failures, or in cooldown).
    Idle,
    /// Measure the candidates and call [`Failover::switch_to`] with the best.
    FindReplacement,
    /// The breaker tripped just now: tell the user; no more automation.
    BreakerTripped,
}

/// What the app should do after a recovery test or a pick.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    None,
    /// Switch to this server id.
    Switch(String),
    /// Nothing to switch to: tell the user (said once per outage).
    NoCandidates,
}

#[derive(Debug, Default)]
pub struct Failover {
    failures: u32,
    last_switch: Option<Duration>,
    switches: Vec<Duration>,
    tripped: bool,
    said_no_candidates: bool,
    /// The server the user chose, while a failover has replaced it.
    original: Option<String>,
    healthy: u32,
    last_recover_test: Option<Duration>,
    /// Servers that failed in this outage: not tried again until a probe
    /// succeeds or the user acts.
    tried: Vec<String>,
    /// The server the connection runs on in place of the user's choice.
    active: Option<String>,
    /// Consecutive searches that found nobody, and when to search again.
    empty_searches: usize,
    retry_after: Option<Duration>,
}

impl Failover {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn original(&self) -> Option<&str> {
        self.original.as_deref()
    }

    /// The failover target the connection runs on instead of the user's
    /// saved choice (which stays untouched), if any.
    pub fn active(&self) -> Option<&str> {
        self.active.as_deref()
    }

    pub fn tried(&self) -> &[String] {
        &self.tried
    }

    /// Without a measurement (the tunnel carries the measuring too, or the
    /// Kill Switch lets nothing else out): the next server to try, "switch
    /// and verify". Known-good delays first, unknown next, known-dead last;
    /// the same subscription before the rest; the failed ones of this outage
    /// not at all.
    pub fn next_blind(&self, servers: &[Server], current: &str) -> Option<String> {
        let (same, rest) = candidates(servers, current, &self.tried);
        same.into_iter().chain(rest).next()
    }

    pub fn tripped(&self) -> bool {
        self.tripped
    }

    /// The connection was ended or started by the user: all is forgotten.
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// The pause after a tripped breaker is over (the gateway, which nobody
    /// watches): start counting again, on the server in use now.
    pub fn lift_breaker(&mut self) {
        self.tripped = false;
        self.failures = 0;
        self.switches.clear();
    }

    /// The user picked a server: the "original" is no longer ours to restore
    /// and a tripped breaker is lifted.
    pub fn on_user_select(&mut self) {
        self.reset();
    }

    fn in_cooldown(&self, now: Duration) -> bool {
        self.last_switch.is_some_and(|at| now.saturating_sub(at) < COOLDOWN)
    }

    /// The result of one probe through the tunnel.
    pub fn on_probe(&mut self, now: Duration, ok: bool) -> Probe {
        if self.tripped {
            return Probe::Idle;
        }
        if ok {
            self.failures = 0;
            self.said_no_candidates = false;
            self.tried.clear();
            self.empty_searches = 0;
            self.retry_after = None;
            return Probe::Idle;
        }
        self.failures += 1;
        if self.failures < FAILURES_TO_SWITCH || self.in_cooldown(now) || self.retry_after.is_some_and(|at| now < at) {
            return Probe::Idle;
        }
        self.switches.retain(|at| now.saturating_sub(*at) < BREAKER_WINDOW);
        if self.switches.len() >= BREAKER_SWITCHES {
            self.tripped = true;
            return Probe::BreakerTripped;
        }
        Probe::FindReplacement
    }

    /// The best live replacement the app found (`None`: no server answers).
    /// `current` is the server that failed. A switch is recorded for the
    /// cooldown and the breaker, and `current` is remembered as the original
    /// unless an earlier failover already did.
    pub fn switch_to(&mut self, now: Duration, current: &str, best: Option<String>) -> Action {
        let Some(best) = best else {
            self.retry_after = Some(now + SEARCH_BACKOFF[self.empty_searches.min(SEARCH_BACKOFF.len() - 1)]);
            self.empty_searches += 1;
            // Nobody left to try: the servers that failed earlier may be back
            // by the next search, so they are candidates again (the breaker
            // still bounds the switching).
            self.tried.clear();
            if self.said_no_candidates {
                return Action::None;
            }
            self.said_no_candidates = true;
            return Action::NoCandidates;
        };
        self.after_switch(now);
        self.empty_searches = 0;
        self.retry_after = None;
        self.tried.push(current.to_owned());
        self.active = Some(best.clone());
        self.switches.push(now);
        if self.original.is_none() {
            self.original = Some(current.to_owned());
        }
        self.healthy = 0;
        self.last_recover_test = Some(now);
        // Landed on the chosen server itself: nothing is left to go back to.
        if self.original.as_deref() == Some(best.as_str()) {
            self.original = None;
            self.active = None;
            self.tried.clear();
        }
        Action::Switch(best)
    }

    fn after_switch(&mut self, now: Duration) {
        self.failures = 0;
        self.said_no_candidates = false;
        self.last_switch = Some(now);
    }

    /// Whether the original server should be tested now.
    pub fn recover_due(&self, now: Duration) -> bool {
        !self.tripped
            && self.original.is_some()
            && self.last_recover_test.is_none_or(|at| now.saturating_sub(at) >= RECOVER_INTERVAL)
    }

    /// The result of testing the original server.
    pub fn on_recover_test(&mut self, now: Duration, alive: bool) -> Action {
        self.last_recover_test = Some(now);
        let Some(original) = self.original.clone() else {
            return Action::None;
        };
        if !alive {
            self.healthy = 0;
            return Action::None;
        }
        self.healthy += 1;
        if self.healthy < HEALTHY_TO_RECOVER || self.in_cooldown(now) {
            return Action::None;
        }
        // Going back is not a failure of a server: it is no breaker's count.
        self.after_switch(now);
        self.original = None;
        self.active = None;
        self.tried.clear();
        self.healthy = 0;
        Action::Switch(original)
    }
}

/// A balancer group (a provider's config with its own balancers): it picks
/// servers itself, so it is never a replacement.
pub fn is_balancer(server: &Server) -> bool {
    match &server.source {
        ServerSource::Config(config) => config["routing"]["balancers"].as_array().is_some_and(|list| !list.is_empty()),
        _ => false,
    }
}

/// The replacement candidates for `current`, in the order they are tried:
/// the same subscription's servers, then the rest; the failed one, the ones
/// that failed earlier in this outage (`tried`) and the balancers left out; each stage best known delay first (unknown last) and
/// at most [`MAX_CANDIDATES`] long.
pub fn candidates(servers: &[Server], current: &str, tried: &[String]) -> (Vec<String>, Vec<String>) {
    let group = servers.iter().find(|server| server.id == current).and_then(|server| server.subscription_id.clone());
    let (mut same, mut rest): (Vec<&Server>, Vec<&Server>) = servers
        .iter()
        .filter(|server| server.id != current && !tried.contains(&server.id) && !is_balancer(server))
        .partition(|server| group.is_some() && server.subscription_id == group);
    let key = |server: &&Server| match server.delay_ms {
        Some(delay) if delay >= 0 => (0, delay),
        None => (1, 0),
        Some(_) => (2, 0),
    };
    same.sort_by_key(key);
    rest.sort_by_key(key);
    let ids = |list: Vec<&Server>| list.into_iter().take(MAX_CANDIDATES).map(|server| server.id.clone()).collect();
    (ids(same), ids(rest))
}

/// The id with the lowest delay among the measured ones; a delay below zero
/// is a failure.
pub fn best(measured: &[(String, i64)]) -> Option<String> {
    measured.iter().filter(|(_, delay)| *delay >= 0).min_by_key(|(_, delay)| *delay).map(|(id, _)| id.clone())
}

#[cfg(test)]
mod tests;
