use super::*;
use serde_json::json;

fn report(events: Vec<(i64, &str, Value)>) -> Report {
    Report {
        version: REPORT_VERSION,
        client_version: "0.1.70".into(),
        platform: "windows".into(),
        started_at: "2026-12-09T20:15:00Z".parse().unwrap(),
        duration_ms: 200_000,
        end: End::Observed,
        events: events
            .into_iter()
            .map(|(at_ms, name, details)| Event {
                at_ms,
                name: name.into(),
                details,
            })
            .collect(),
        dropped_events: 0,
        network: vec![],
        machine: vec![],
        activity: vec![],
        environment: Environment::default(),
    }
}

/// One attempt starting at `at`: the answer leaves after `answer` ms, media
/// connects 900 ms later, and `finish` ends it `(held, reason)` after that.
fn attempt(
    at: i64,
    answer: Option<i64>,
    finish: Option<(i64, &str)>,
) -> Vec<(i64, &'static str, Value)> {
    let mut events = vec![
        (at, "voice_attempt_started", json!({})),
        (
            at + 80,
            "voice_signaling_connected",
            json!({"elapsed_ms":80}),
        ),
        (at + 120, "voice_offer_received", json!({"elapsed_ms":120})),
        (at + 150, "voice_answer_created", json!({"elapsed_ms":150})),
        (at + 152, "voice_candidate", json!({"kind":"host"})),
    ];
    let mut end = at + 150;
    if let Some(answer) = answer {
        events.push((at + answer - 5, "voice_candidate", json!({"kind":"srflx"})));
        events.push((
            at + answer,
            "voice_answer_sent",
            json!({"elapsed_ms":answer,"gathering_wait_ms":answer - 150}),
        ));
        events.push((at + answer + 900, "voice_media_connected", json!({})));
        end = at + answer + 900;
    }
    if let Some((held, reason)) = finish {
        events.push((
            end + held,
            "voice_attempt_finished",
            json!({"reason":reason,"retryable":true,"failed":reason != "cancelled","stage":"media"}),
        ));
    }
    events
}

fn codes(assessment: &Assessment) -> Vec<Code> {
    assessment.findings.iter().map(|f| f.code).collect()
}

fn samples(sent: u32, lost: u32, max_ms: f64) -> Option<Samples> {
    Some(Samples {
        sent,
        lost,
        min_ms: Some(1.0),
        median_ms: Some(max_ms.min(20.0)),
        max_ms: Some(max_ms),
    })
}

#[test]
fn a_quick_join_that_stays_connected_is_clean() {
    let mut events = attempt(0, Some(400), None);
    events.push((
        20_000,
        "voice_quality",
        json!({"sfu_hop_rtt_ms":24.0,"network":{"uplink_jitter_ms":4.0,"uplink_loss_percent":0.0}}),
    ));
    // The hourly relay credential refresh is planned, not a fault.
    events.push((
        30_000,
        "voice_ice_restart_requested",
        json!({"reason":"RelayRefresh"}),
    ));
    let report = report(events);
    let summary = summarize(&report);
    assert_eq!(summary.attempts.len(), 1);
    let first = &summary.attempts[0];
    assert_eq!(first.outcome, Outcome::Connected);
    assert_eq!(
        (first.signaling_ms, first.offer_ms, first.answer_ms),
        (Some(80), Some(120), Some(400))
    );
    assert_eq!((first.gathering_ms, first.host_ms), (Some(250), Some(2)));
    assert_eq!(first.reflexive_ms, Some(245));
    assert_eq!(summary.time_to_voice_ms, Some(1300));
    assert_eq!(summary.ping_ms.unwrap().max, 24.0);
    assert_eq!(summary.ice_restarts, 0);
    let assessment = classify(&report);
    assert_eq!(assessment.severity, Severity::Clean);
    assert!(assessment.findings.is_empty());
}

#[test]
fn leaving_or_cancelling_is_not_a_fault() {
    let mut events = attempt(0, None, Some((2_000, "cancelled")));
    events.extend(attempt(10_000, Some(300), Some((60_000, "cancelled"))));
    let report = report(events);
    let summary = summarize(&report);
    assert_eq!(
        summary
            .attempts
            .iter()
            .map(|a| a.outcome)
            .collect::<Vec<_>>(),
        [Outcome::Abandoned, Outcome::Left]
    );
    assert_eq!((summary.failures, summary.drops), (0, 0));
    // Counted from the first attempt of the episode.
    assert_eq!(summary.time_to_voice_ms, Some(11_200));
    assert_eq!(codes(&classify(&report)), [Code::SlowJoin]);
}

/// 2026-12-09: two failed negotiations, then an answer after ten seconds.
#[test]
fn repeated_join_failures_before_a_slow_join_are_critical() {
    let mut events = attempt(0, None, Some((8_300, "signaling_close")));
    events.extend(attempt(9_500, None, Some((2_400, "signaling_close"))));
    events.extend(attempt(13_000, Some(10_223), None));
    let report = report(events);
    let summary = summarize(&report);
    assert_eq!((summary.failures, summary.drops), (2, 0));
    // A gathering that never completed is measured up to the failure.
    assert_eq!(summary.attempts[0].gathering_ms, Some(8_300));
    assert_eq!(summary.attempts[0].outcome, Outcome::Failed);
    assert_eq!(summary.time_to_voice_ms, Some(24_123));
    let assessment = classify(&report);
    assert_eq!(assessment.severity, Severity::Critical);
    assert_eq!(
        codes(&assessment),
        [
            Code::RepeatedJoinFailures,
            Code::VerySlowJoin,
            Code::SlowGathering
        ]
    );
    assert_eq!(assessment.findings[0].detail, "2/3 · signaling_close");
    assert_eq!(assessment.findings[2].detail, "10.1 s");
}

/// 2026-12-07: joins that connect and die within seconds or minutes.
#[test]
fn drops_and_never_connecting_are_judged_by_count() {
    let one = report(attempt(0, Some(400), Some((17_000, "peer_failed"))));
    let assessment = classify(&one);
    assert_eq!(assessment.severity, Severity::Degraded);
    assert_eq!(codes(&assessment), [Code::CallDropped]);
    assert_eq!(assessment.findings[0].detail, "17.0 s · peer_failed");

    let mut events = attempt(0, Some(400), Some((17_000, "peer_failed")));
    events.extend(attempt(
        20_000,
        Some(400),
        Some((60_000, "signaling_timeout")),
    ));
    events.extend(attempt(90_000, Some(400), None));
    let twice = classify(&report(events));
    assert_eq!(twice.severity, Severity::Critical);
    assert_eq!(codes(&twice), [Code::RepeatedDrops]);

    let never = classify(&report(attempt(0, None, Some((1_000, "offer_timeout")))));
    assert_eq!(never.severity, Severity::Critical);
    assert_eq!(codes(&never), [Code::NeverConnected]);

    let once = classify(&report(
        attempt(0, None, Some((1_000, "transport")))
            .into_iter()
            .chain(attempt(2_000, Some(300), None))
            .collect(),
    ));
    assert_eq!(once.severity, Severity::Degraded);
    assert_eq!(codes(&once), [Code::JoinFailed]);
}

#[test]
fn call_quality_and_recovery_findings() {
    let mut events = attempt(0, Some(300), None);
    for (at, rtt) in [(10_000, 30.0), (20_000, 700.0), (30_000, 35.0)] {
        events.push((
            at,
            "voice_quality",
            json!({"sfu_hop_rtt_ms":rtt,"network":{"uplink_jitter_ms":32.0,"uplink_loss_percent":9.0}}),
        ));
    }
    events.push((
        40_000,
        "voice_ice_restart_requested",
        json!({"reason":"PathLost"}),
    ));
    events.push((41_000, "voice_signaling_recovery_started", json!({})));
    events.push((42_000, "voice_network_changed", json!({})));
    let mut report = report(events);
    report.dropped_events = 3;
    let assessment = classify(&report);
    assert_eq!(assessment.severity, Severity::Degraded);
    assert_eq!(
        codes(&assessment),
        [
            Code::PingSpikes,
            Code::HighJitter,
            Code::PacketLoss,
            Code::IceRestarts,
            Code::SignalingRecoveries,
            Code::NetworkChanged,
            Code::Incomplete
        ]
    );
    assert_eq!(assessment.findings[0].detail, "700 ms");
    // Information never raises the tab.
    assert_eq!(assessment.findings[5].severity, Severity::Clean);
}

#[test]
fn event_details_keep_technical_values_only() {
    let request = "7b0e6a52-3c1d-4f8a-9e2b-5d6c7f8a9b0c";
    let kept = json!({
        "reason": "offer_timeout",
        "elapsed_ms": 320,
        "failed": true,
        "connected_ms": null,
        "error_request_id": request,
        "error": {"kind": "io", "io_kind": "ConnectionReset", "os_code": 10054},
        "network": {"level": "degraded", "uplink": {"jitter_ms": 3.5}},
    });
    assert_eq!(technical(kept.clone()), kept);
    // Text stays only in the listed fields: a device or host name elsewhere goes.
    let mut mixed = kept.clone();
    for (key, value) in [
        ("host", json!("DESKTOP-ABC123")),
        ("device", json!("Headset")),
        ("empty", json!("")),
        ("bad key", json!(1)),
        ("deep", json!({"a": {"b": {"c": 1}}})),
        ("list", json!(["host", "reason", 2])),
    ] {
        mixed[key] = value;
    }
    let mut expected = kept.clone();
    expected["deep"] = json!({"a": {}});
    expected["list"] = json!([2]);
    assert_eq!(technical(mixed), expected);
    // In a listed field only a code stays: no address, host, URL, token or sentence.
    for value in [
        json!("192.168.1.20"),
        json!("fe80::1"),
        json!("turn.example.test"),
        json!("https://example.test/a"),
        json!("a".repeat(43)),
        json!("hello there"),
        json!({"reason": "nested"}),
    ] {
        let mut other = kept.clone();
        other["reason"] = value.clone();
        let reduced = technical(other);
        assert!(
            reduced.get("reason").is_none_or(Value::is_object),
            "{value}"
        );
    }
    assert_eq!(technical(json!("offer_timeout")), Value::Null);
    assert_eq!(technical(json!(7)), json!(7));
}

#[test]
fn probes_name_the_nearest_bad_hop() {
    let window = |gateway, server, stun, fresh| NetworkWindow {
        at_ms: 0,
        gateway,
        server,
        stun,
        fresh,
    };
    let judge = |windows: Vec<NetworkWindow>, late_ms: Option<f64>| {
        let mut report = report(attempt(0, Some(300), None));
        report.network = windows;
        report.machine = late_ms
            .map(|max_ms| MachineWindow {
                runtime: Some(Lateness {
                    median_ms: 1.0,
                    p99_ms: max_ms,
                    max_ms,
                }),
                ..Default::default()
            })
            .into_iter()
            .collect();
        codes(&classify(&report))
    };
    let fine = || samples(30, 0, 30.0);
    // A bad gateway explains the hops behind it.
    assert_eq!(
        judge(
            vec![window(
                samples(30, 3, 20.0),
                samples(30, 4, 400.0),
                fine(),
                None
            )],
            None
        ),
        [Code::LocalNetwork]
    );
    assert_eq!(
        judge(
            vec![window(fine(), samples(30, 0, 450.0), fine(), None)],
            None
        ),
        [Code::InternetPath]
    );
    // System-timed echoes fine, app-timed UDP not: UDP itself, unless the app was starved.
    assert_eq!(
        judge(
            vec![window(fine(), fine(), samples(30, 4, 30.0), None)],
            None
        ),
        [Code::UdpDelayed]
    );
    assert_eq!(
        judge(
            vec![window(fine(), fine(), samples(30, 4, 30.0), None)],
            Some(600.0)
        ),
        [Code::AppStarved]
    );
    // Without an echo that answered, the bad hop cannot be named: the columns
    // are empty off Windows, and all lost where a hop ignores echoes.
    assert_eq!(
        judge(vec![window(None, None, samples(30, 4, 30.0), None)], None),
        [Code::PathUnstable]
    );
    assert_eq!(
        judge(
            vec![window(
                samples(30, 30, 0.0),
                samples(30, 30, 0.0),
                samples(30, 4, 30.0),
                None
            )],
            None
        ),
        [Code::PathUnstable]
    );
    assert_eq!(
        judge(
            vec![window(
                samples(30, 30, 0.0),
                samples(30, 4, 30.0),
                fine(),
                None
            )],
            None
        ),
        [Code::PathUnstable]
    );
    assert!(
        judge(
            vec![window(samples(30, 30, 0.0), fine(), fine(), None)],
            None
        )
        .is_empty()
    );
    // An established flow is fine but new ones lose their first packet.
    assert_eq!(
        judge(
            vec![
                window(fine(), fine(), fine(), samples(3, 1, 30.0)),
                window(fine(), fine(), fine(), samples(3, 1, 30.0))
            ],
            None
        ),
        [Code::NewFlowsDelayed]
    );
    // Too few samples to call a lost packet a pattern.
    assert!(
        judge(
            vec![window(samples(5, 1, 20.0), None, None, samples(2, 1, 30.0))],
            None
        )
        .is_empty()
    );
}

#[test]
fn machine_load_needs_to_last() {
    let mut report = report(attempt(0, Some(300), None));
    let busy = |cpu, memory| MachineWindow {
        cpu_percent: Some(cpu),
        memory_percent: Some(memory),
        ..Default::default()
    };
    report.machine = vec![busy(99.0, 60.0), busy(20.0, 60.0)];
    assert!(classify(&report).findings.is_empty());
    report.machine = vec![busy(99.0, 97.0), busy(95.0, 60.0), busy(91.0, 60.0)];
    assert_eq!(codes(&classify(&report)), [Code::HighCpu, Code::HighMemory]);
    report.activity = vec![
        ActivityMark {
            at_ms: -60_000,
            label: Some("Riot Client".into()),
        },
        ActivityMark {
            at_ms: 5_000,
            label: None,
        },
        ActivityMark {
            at_ms: 9_000,
            label: Some("Riot Client".into()),
        },
    ];
    assert_eq!(summarize(&report).activity, ["Riot Client"]);
}

#[test]
fn reports_are_bounded_before_use() {
    let valid = report(attempt(0, Some(300), None));
    assert_eq!(valid.validate(), Ok(()));
    let mut wrong = valid.clone();
    wrong.version = 2;
    assert!(wrong.validate().is_err());
    let mut wrong = valid.clone();
    wrong.events[0].name = "Voice Started".into();
    assert!(wrong.validate().is_err());
    let mut wrong = valid.clone();
    wrong.events = vec![wrong.events[0].clone(); MAX_EVENTS + 1];
    assert!(wrong.validate().is_err());
    let mut wrong = valid.clone();
    wrong.network = vec![NetworkWindow::default(); MAX_WINDOWS + 1];
    assert!(wrong.validate().is_err());
    let mut wrong = valid.clone();
    wrong.activity = vec![ActivityMark {
        at_ms: 0,
        label: Some("line\nbreak".into()),
    }];
    assert!(wrong.validate().is_err());
    let mut wrong = valid;
    wrong.platform = "x".repeat(17);
    assert!(wrong.validate().is_err());
}

#[test]
fn wire_formats_are_stable_and_tolerant() {
    // The smallest report an old client could send.
    let minimal = json!({
        "version":1,"client_version":"0.1.70","platform":"windows",
        "started_at":"2026-12-09T20:15:00Z","duration_ms":1000,"end":"ended"
    });
    let report: Report = serde_json::from_value(minimal).unwrap();
    assert_eq!(report.end, End::Ended);
    assert!(report.events.is_empty() && report.environment.adapter.is_none());
    assert_eq!(classify(&report).severity, Severity::Clean);

    let directive: Directive = serde_json::from_value(json!({"enabled":false})).unwrap();
    assert_eq!(directive, Directive::default());
    assert_eq!(
        serde_json::to_value(Directive {
            enabled: true,
            observe_secs: 180,
            stun: Some("turn.example.test:3478".into()),
            account_id: None,
        })
        .unwrap(),
        json!({"enabled":true,"observe_secs":180,"stun":"turn.example.test:3478"})
    );
    let account: AccountId = "7b0e6a52-3c1d-4f8a-9e2b-5d6c7f8a9b0c".parse().unwrap();
    let bound = Directive {
        enabled: true,
        account_id: Some(account),
        ..Default::default()
    };
    assert_eq!(
        serde_json::to_value(&bound).unwrap(),
        json!({"enabled":true,"observe_secs":0,"account_id":account})
    );

    // A newer server's finding code does not break an older admin page.
    let finding: Finding =
        serde_json::from_value(json!({"code":"future_code","severity":"degraded","detail":"1"}))
            .unwrap();
    assert_eq!(finding.code, Code::Unknown);
    assert_eq!(
        serde_json::to_value(Code::NewFlowsDelayed).unwrap(),
        "new_flows_delayed"
    );
    for severity in Severity::ALL {
        assert_eq!(Severity::from_code(severity.code()), Some(severity));
        assert_eq!(serde_json::to_value(severity).unwrap(), severity.code());
    }
    assert!(Severity::Critical > Severity::Degraded && Severity::Degraded > Severity::Clean);
    assert!(serde_json::from_value::<WatchUpdate>(json!({"usernames":[],"extra":1})).is_err());

    let mut range = None;
    for value in [Some(20.0), None, Some(700.0), Some(f64::NAN), Some(25.0)] {
        Range::observe(&mut range, value);
    }
    assert_eq!(
        range,
        Some(Range {
            min: 20.0,
            max: 700.0,
            last: 25.0
        })
    );
}
