use super::*;
use serde_json::json;

fn s(secs: u64) -> Duration {
    Duration::from_secs(secs)
}

/// Three failed probes at `t`, 30 s apart; the answer of the last.
fn fail_three(f: &mut Failover, t: u64) -> Probe {
    f.on_probe(s(t), false);
    f.on_probe(s(t + 30), false);
    f.on_probe(s(t + 60), false)
}

#[test]
fn two_failures_then_success_reset() {
    let mut f = Failover::new();
    assert_eq!(f.on_probe(s(0), false), Probe::Idle);
    assert_eq!(f.on_probe(s(30), false), Probe::Idle);
    assert_eq!(f.on_probe(s(60), true), Probe::Idle);
    assert_eq!(f.on_probe(s(90), false), Probe::Idle);
    assert_eq!(f.on_probe(s(120), false), Probe::Idle);
    assert_eq!(f.on_probe(s(150), false), Probe::FindReplacement);
}

#[test]
fn three_failures_switch_and_remember_original() {
    let mut f = Failover::new();
    assert_eq!(fail_three(&mut f, 0), Probe::FindReplacement);
    assert_eq!(f.switch_to(s(60), "a", Some("b".into())), Action::Switch("b".into()));
    assert_eq!(f.original(), Some("a"));
}

#[test]
fn cooldown_blocks_an_immediate_second_switch() {
    let mut f = Failover::new();
    fail_three(&mut f, 0);
    f.switch_to(s(60), "a", Some("b".into()));
    // Failures right after the switch: counted, but no switch inside 60 s.
    assert_eq!(f.on_probe(s(70), false), Probe::Idle);
    assert_eq!(f.on_probe(s(80), false), Probe::Idle);
    assert_eq!(f.on_probe(s(90), false), Probe::Idle);
    assert_eq!(f.on_probe(s(121), false), Probe::FindReplacement);
}

#[test]
fn breaker_after_three_switches_in_ten_minutes() {
    let mut f = Failover::new();
    for (i, from) in ["a", "b", "c"].iter().enumerate() {
        let t = i as u64 * 100;
        assert_eq!(fail_three(&mut f, t), Probe::FindReplacement);
        assert!(matches!(f.switch_to(s(t + 60), from, Some("x".into())), Action::Switch(_)));
    }
    assert_eq!(fail_three(&mut f, 300), Probe::BreakerTripped);
    assert!(f.tripped());
    assert_eq!(f.on_probe(s(400), false), Probe::Idle);
    // The user acting lifts it.
    f.on_user_select();
    assert!(!f.tripped());
}

#[test]
fn old_switches_leave_the_breaker_window() {
    let mut f = Failover::new();
    for i in 0..3u64 {
        fail_three(&mut f, i * 100);
        f.switch_to(s(i * 100 + 60), "a", Some("b".into()));
    }
    assert_eq!(fail_three(&mut f, 1000), Probe::FindReplacement);
}

#[test]
fn recovery_after_two_healthy_checks() {
    let mut f = Failover::new();
    fail_three(&mut f, 0);
    f.switch_to(s(60), "a", Some("b".into()));
    assert!(!f.recover_due(s(100)));
    assert!(f.recover_due(s(120)));
    assert_eq!(f.on_recover_test(s(120), true), Action::None);
    assert_eq!(f.on_recover_test(s(180), false), Action::None); // streak broken
    assert_eq!(f.on_recover_test(s(240), true), Action::None);
    assert_eq!(f.on_recover_test(s(300), true), Action::Switch("a".into()));
    assert_eq!(f.original(), None);
    assert!(!f.recover_due(s(400)));
}

#[test]
fn recovery_respects_the_cooldown() {
    let mut f = Failover::new();
    fail_three(&mut f, 0);
    f.switch_to(s(60), "a", Some("b".into()));
    f.on_recover_test(s(70), true);
    // Second healthy check, but 59 s after the switch.
    assert_eq!(f.on_recover_test(s(119), true), Action::None);
    assert_eq!(f.on_recover_test(s(130), true), Action::Switch("a".into()));
}

#[test]
fn manual_switch_clears_the_memory() {
    let mut f = Failover::new();
    fail_three(&mut f, 0);
    f.switch_to(s(60), "a", Some("b".into()));
    f.on_user_select();
    assert_eq!(f.original(), None);
    assert!(!f.recover_due(s(1000)));
}

#[test]
fn no_candidates_is_said_once() {
    let mut f = Failover::new();
    assert_eq!(fail_three(&mut f, 0), Probe::FindReplacement);
    assert_eq!(f.switch_to(s(60), "a", None), Action::NoCandidates);
    // Backing off: 40 s before the next search.
    assert_eq!(f.on_probe(s(90), false), Probe::Idle);
    assert_eq!(f.on_probe(s(100), false), Probe::FindReplacement);
    assert_eq!(f.switch_to(s(100), "a", None), Action::None);
    // A success ends the outage; the next one is told again.
    f.on_probe(s(120), true);
    fail_three(&mut f, 150);
    assert_eq!(f.switch_to(s(210), "a", None), Action::NoCandidates);
    assert_eq!(f.original(), None);
}

fn server(id: &str, sub: Option<&str>, delay: Option<i64>, config: bool) -> Server {
    let source = if config {
        ServerSource::Config(json!({"routing": {"balancers": [{"tag": "b"}]}}))
    } else {
        ServerSource::Outbound(json!({}))
    };
    Server {
        id: id.into(),
        name: id.into(),
        protocol: "vless".into(),
        address: "h".into(),
        port: 1,
        transport: String::new(),
        security: String::new(),
        source,
        link: None,
        subscription_id: sub.map(Into::into),
        delay_ms: delay,
        detour: None,
        warnings: Vec::new(),
    }
}

#[test]
fn candidates_prefer_the_group_and_skip_balancers() {
    let servers = vec![
        server("cur", Some("s1"), None, false),
        server("g-slow", Some("s1"), Some(300), false),
        server("g-fast", Some("s1"), Some(50), false),
        server("g-bal", Some("s1"), Some(10), true),
        server("other", Some("s2"), Some(20), false),
        server("g-dead", Some("s1"), Some(-1), false),
    ];
    let (same, rest) = candidates(&servers, "cur", &[]);
    assert_eq!(same, ["g-fast", "g-slow", "g-dead"]);
    assert_eq!(rest, ["other"]);
}

#[test]
fn best_takes_the_lowest_live_delay() {
    let measured = vec![("a".to_owned(), -1), ("b".to_owned(), 90), ("c".to_owned(), 40)];
    assert_eq!(best(&measured), Some("c".into()));
    assert_eq!(best(&[("a".to_owned(), -1)]), None);
}

#[test]
fn search_backs_off_40s_2min_5min() {
    let mut f = Failover::new();
    assert_eq!(fail_three(&mut f, 0), Probe::FindReplacement);
    f.switch_to(s(60), "a", None);
    assert_eq!(f.on_probe(s(99), false), Probe::Idle);
    assert_eq!(f.on_probe(s(100), false), Probe::FindReplacement);
    f.switch_to(s(100), "a", None);
    assert_eq!(f.on_probe(s(219), false), Probe::Idle);
    assert_eq!(f.on_probe(s(220), false), Probe::FindReplacement);
    f.switch_to(s(220), "a", None);
    assert_eq!(f.on_probe(s(519), false), Probe::Idle);
    assert_eq!(f.on_probe(s(520), false), Probe::FindReplacement);
    f.switch_to(s(520), "a", None);
    assert_eq!(f.on_probe(s(819), false), Probe::Idle); // stays at 5 min
    assert_eq!(f.on_probe(s(820), false), Probe::FindReplacement);
}

#[test]
fn blind_order_and_tried_set() {
    let servers = vec![
        server("cur", Some("s1"), None, false),
        server("dead", Some("s1"), Some(-1), false),
        server("unknown", Some("s1"), None, false),
        server("good", Some("s1"), Some(80), false),
        server("other", Some("s2"), Some(5), false),
    ];
    let mut f = Failover::new();
    assert_eq!(f.next_blind(&servers, "cur").as_deref(), Some("good"));
    fail_three(&mut f, 0);
    assert_eq!(f.switch_to(s(60), "cur", Some("good".into())), Action::Switch("good".into()));
    assert_eq!(f.active(), Some("good"));
    // "good" fails too: neither it nor "cur" again.
    assert_eq!(fail_three(&mut f, 130), Probe::FindReplacement);
    assert_eq!(f.next_blind(&servers, "good").as_deref(), Some("unknown"));
    f.switch_to(s(190), "good", Some("unknown".into()));
    assert_eq!(f.tried(), ["cur", "good"]);
    // Next: the known-dead one of the group, then other subscriptions.
    assert_eq!(f.next_blind(&servers, "unknown").as_deref(), Some("dead"));
    // The breaker still bounds it: a fourth switch within 10 minutes trips.
    assert_eq!(fail_three(&mut f, 260), Probe::FindReplacement);
    f.switch_to(s(320), "unknown", Some("dead".into()));
    assert_eq!(fail_three(&mut f, 380), Probe::BreakerTripped);
}

#[test]
fn tried_set_resets_on_success_and_on_user_action() {
    let servers = vec![server("a", None, None, false), server("b", None, None, false)];
    let mut f = Failover::new();
    fail_three(&mut f, 0);
    f.switch_to(s(60), "a", Some("b".into()));
    assert_eq!(f.next_blind(&servers, "b"), None);
    f.on_probe(s(100), true);
    assert_eq!(f.next_blind(&servers, "b").as_deref(), Some("a"));
    fail_three(&mut f, 200);
    f.switch_to(s(260), "b", Some("a".into()));
    f.on_user_select();
    assert_eq!(f.active(), None);
    assert!(f.tried().is_empty());
}

#[test]
fn recovery_clears_the_active_override() {
    let mut f = Failover::new();
    fail_three(&mut f, 0);
    f.switch_to(s(60), "a", Some("b".into()));
    f.on_recover_test(s(120), true);
    assert_eq!(f.on_recover_test(s(180), true), Action::Switch("a".into()));
    assert_eq!(f.active(), None);
}

#[test]
fn servers_tried_earlier_are_candidates_again_when_nobody_is_left() {
    let servers = vec![server("a", None, None, false), server("b", None, None, false)];
    let mut f = Failover::new();
    fail_three(&mut f, 0);
    f.switch_to(s(60), "a", Some("b".into()));
    assert_eq!(f.next_blind(&servers, "b"), None);
    assert_eq!(f.switch_to(s(120), "b", None), Action::NoCandidates);
    assert_eq!(f.next_blind(&servers, "b").as_deref(), Some("a"));
}

#[test]
fn landing_on_the_chosen_server_forgets_the_original() {
    let mut f = Failover::new();
    fail_three(&mut f, 0);
    f.switch_to(s(60), "a", Some("b".into()));
    assert_eq!(f.original(), Some("a"));
    fail_three(&mut f, 130);
    assert_eq!(f.switch_to(s(190), "b", Some("a".into())), Action::Switch("a".into()));
    assert_eq!(f.original(), None);
    assert_eq!(f.active(), None);
    assert!(!f.recover_due(s(400)));
}

#[test]
fn a_lifted_breaker_keeps_the_original_and_counts_anew() {
    let mut f = Failover::new();
    f.switch_to(Duration::ZERO, "a", Some("b".into()));
    f.tripped = true;
    f.lift_breaker();
    assert!(!f.tripped());
    assert_eq!((f.original(), f.active()), (Some("a"), Some("b")));
    assert_eq!(fail_three(&mut f, 1000), Probe::FindReplacement);
}
