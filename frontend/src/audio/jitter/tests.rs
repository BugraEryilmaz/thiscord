use super::*;

/// Packets held by default.
const HELD: usize = 25;

fn packet(sequence: u16, timestamp: u32, arrived: Instant) -> Packet {
    Packet {
        marker: false,
        no_data: false,
        sequence,
        timestamp,
        arrived,
        payload: bytes::Bytes::from_static(b"packet"),
    }
}

#[test]
fn idle_epoch_expiry_requires_fresh_valid_media_and_keeps_a_receive_time_fence() {
    let at = Instant::now();
    let mut j = Jitter::default();
    for seq in 0..3 {
        push(&mut j, seq, u32::from(seq) * 960, at);
    }
    for _ in 0..3 {
        assert!(j.pop(false, at).is_some());
    }
    j.discard();
    let floor = j.floor;
    let payload = bytes::Bytes::from_static(b"packet");
    let before_expiry = at + EPOCH_IDLE - Duration::from_secs(1);
    assert!(!j.push(0, 0, payload.clone(), before_expiry, before_expiry));
    assert_eq!(j.floor, floor);
    let later = at + Duration::from_secs(13 * 3600);
    assert!(!j.push(0, 0, bytes::Bytes::new(), later, later));
    assert!(!j.push(0, 0, payload.clone(), at, later));
    assert_eq!(
        j.floor, floor,
        "invalid/stale packets cannot reset replay protection"
    );
    let timestamp = (13u64 * 3600 * 48000) as u32;
    assert!(j.push(500, timestamp, payload.clone(), later, later));
    assert!(!j.push(
        501,
        timestamp.wrapping_add(960),
        payload.clone(),
        later - Duration::from_millis(1),
        later
    ));
    assert!(j.prepare(later));
    assert!(j.poll(later + Duration::from_millis(40), 0).is_some());
    assert!(!j.push(500, timestamp, payload, later, later));
    assert_eq!(j.metrics().rebufferings, 1);
}

fn push(j: &mut Jitter, sequence: u16, timestamp: u32, at: Instant) {
    j.push_packet(packet(sequence, timestamp, at), at);
}

#[test]
fn deadlines_reordering_fec_duplicates_and_both_wraps() {
    let at = Instant::now();
    let ts = u32::MAX - 959;
    let mut j = Jitter::default();
    push(&mut j, 65534, ts, at);
    push(
        &mut j,
        0,
        ts.wrapping_add(1920),
        at + Duration::from_millis(39),
    );
    push(
        &mut j,
        0,
        ts.wrapping_add(1920),
        at + Duration::from_millis(39),
    );
    assert!(j.tick(at + Duration::from_millis(39), 0).is_none());
    assert!(matches!(
        j.tick(at + Duration::from_millis(40), 0).unwrap().decode,
        Decode::Packet(_)
    ));
    for ms in 40..55 {
        assert!(
            j.tick(
                at + Duration::from_millis(ms),
                960 - (ms as usize - 40) * 48
            )
            .is_none()
        );
    }
    // 5 ms from playback: FEC may now resolve the missing frame, but its
    // carrier remains queued and is normally decoded exactly once afterward.
    assert!(matches!(
        j.tick(at + Duration::from_millis(55), 240).unwrap().decode,
        Decode::Fec(_)
    ));
    assert!(matches!(
        j.tick(at + Duration::from_millis(75), 240).unwrap().decode,
        Decode::Packet(_)
    ));
    push(
        &mut j,
        65535,
        ts.wrapping_add(960),
        at + Duration::from_millis(76),
    );
    assert_eq!(j.metrics().late_discards, 1);
    assert_eq!(j.metrics().duplicates, 1);
    assert_eq!(j.metrics().fec_attempts, 1);
}

#[test]
fn late_but_before_pcm_deadline_avoids_concealment() {
    let at = Instant::now();
    let mut j = Jitter::default();
    for seq in [0, 2, 3] {
        push(&mut j, seq, u32::from(seq) * 960, at);
    }
    assert!(j.tick(at + Duration::from_millis(40), 0).is_some());
    assert!(j.tick(at + Duration::from_millis(50), 480).is_none());
    push(&mut j, 1, 960, at + Duration::from_millis(54));
    assert!(matches!(
        j.tick(at + Duration::from_millis(54), 288).unwrap().decode,
        Decode::Packet(_)
    ));
    assert_eq!(j.metrics().concealments, 0);
}

#[test]
fn silence_and_timestamp_gaps_do_not_become_unbounded_loss() {
    let at = Instant::now();
    let mut j = Jitter::default();
    push(&mut j, 0, 0, at);
    j.tick(at + Duration::from_millis(40), 0).unwrap();
    // Consecutive sequence with a short timestamp gap is explicit DTX evidence.
    push(&mut j, 1, 4800, at + Duration::from_millis(100));
    assert!(j.tick(at + Duration::from_millis(100), 0).is_none());
    assert!(j.tick(at + Duration::from_millis(140), 0).unwrap().reset);
    assert_eq!(j.metrics().concealments, 0);
    for ms in [160, 180, 200, 220, 240, 260] {
        j.tick(at + Duration::from_millis(ms), 0);
    }
    assert_eq!(j.metrics().concealments, 3);
    assert!(j.metrics().inactive);
    push(&mut j, 2, 48000, at + Duration::from_secs(1));
    assert!(j.tick(at + Duration::from_secs(1), 0).is_none());
    assert!(j.tick(at + Duration::from_millis(1040), 0).unwrap().reset);
}

#[test]
fn worker_queue_delay_is_not_network_jitter_and_stalls_keep_what_waits() {
    let at = Instant::now();
    let mut a = Jitter::default();
    let mut b = Jitter::default();
    for seq in 0..6 {
        let arrival = at + Duration::from_millis(u64::from(seq) * 20);
        a.push_packet(packet(seq, u32::from(seq) * 960, arrival), arrival);
        b.push_packet(
            packet(seq, u32::from(seq) * 960, arrival),
            arrival + Duration::from_millis(80),
        );
    }
    assert_eq!(a.metrics().variation_ms, b.metrics().variation_ms);
    assert_eq!(a.metrics().target_ms, b.metrics().target_ms);
    b.tick(at + Duration::from_millis(180), 0).unwrap();
    for _ in 0..5 {
        assert!(matches!(
            b.tick(at + Duration::from_millis(400), 0).unwrap().decode,
            Decode::Packet(_)
        ));
    }
    assert_eq!(b.metrics().worker_stalls, 1);
    assert_eq!(b.metrics().rebufferings, 0);
    b.push_packet(packet(10, 9600, at), at + Duration::from_secs(1));
    assert_eq!(b.metrics().worker_queue_discards, 1);
    assert_eq!(b.metrics().variation_ms, 0.0);
}

#[test]
fn stalled_output_discards_stale_packets_without_inflating_network_variation() {
    let at = Instant::now();
    let mut j = Jitter::default();
    for seq in 0..4 {
        push(
            &mut j,
            seq,
            u32::from(seq) * 960,
            at + Duration::from_millis(u64::from(seq) * 20),
        );
    }
    j.tick(at + Duration::from_millis(60), 0).unwrap();
    // Worker remains responsive but output stops consuming. Decoded speech is
    // flushed first; packets wait as long as a full buffer could need them, then
    // the scheduler refuses old speech once the device resumes.
    for ms in (65..=1060).step_by(5) {
        assert!(j.tick(at + Duration::from_millis(ms), 960).is_none());
        assert_eq!(
            j.counters.resets,
            u64::from(ms >= 260)
                + u64::from(ms >= 1020)
                + u64::from(ms >= 1040)
                + u64::from(ms >= 1060),
            "{ms}"
        );
    }
    assert!(j.tick(at + Duration::from_millis(1065), 0).is_none());
    assert_eq!(j.metrics().stale_discards, 3);
    assert_eq!(j.metrics().worker_stalls, 0);
    assert_eq!(j.metrics().variation_ms, 0.0);
}

#[test]
fn bounded_capacity_payloads_and_forward_discontinuity() {
    let at = Instant::now();
    let mut j = Jitter::default();
    for seq in 0..64 {
        push(&mut j, seq, u32::from(seq) * 960, at);
    }
    assert_eq!(j.metrics().packets, HELD);
    assert_eq!(j.metrics().capacity_discards, 64 - HELD as u64);
    push(&mut j, 1000, 960000, at);
    // Admission stays bounded. What is held plays first, then playback moves to
    // the new timestamp epoch.
    assert_eq!(j.metrics().packets, HELD);
    assert!(!j.prepare(at));
    for _ in 1..HELD {
        assert!(matches!(j.poll(at, 0).unwrap().decode, Decode::Packet(_)));
    }
    assert_eq!(j.metrics().discontinuities, 0);
    assert!(!j.prepare(at));
    assert_eq!(j.metrics().packets, 1);
    assert_eq!(j.metrics().discontinuities, 1);
    let mut invalid = packet(1001, 960960, at);
    invalid.payload = bytes::Bytes::from(vec![0; 1501]);
    j.push_packet(invalid, at);
    assert_eq!(j.metrics().packets, 1);
    assert!(j.tick(at + Duration::from_millis(120), 0).unwrap().reset);
}

#[derive(Default, Debug)]
struct Report {
    underrun_ms: usize,
    max_pcm: f64,
    max_delay: f64,
    max_target: f64,
    max_correction: f64,
    final_delay: f64,
    final_correction: f64,
    concealments: u64,
    rebufferings: u64,
}

/// Deterministic receiver/worker/device clocks. Payload decoding is deliberately
/// abstract here; separate integration tests exercise Opus, sinc and the mixer.
fn trace(
    seconds: usize,
    sender_ppm: f64,
    output_ppm: f64,
    network: impl Fn(usize) -> Option<usize>,
) -> Report {
    run_trace(seconds, sender_ppm, output_ppm, network, false)
}

fn run_trace(
    seconds: usize,
    sender_ppm: f64,
    output_ppm: f64,
    network: impl Fn(usize) -> Option<usize>,
    old: bool,
) -> Report {
    let at = Instant::now();
    let mut events: Vec<_> = (0..seconds * 51)
        .filter_map(|i| {
            network(i).map(|jitter| {
                (
                    ((i as f64 * 20.0 / (1.0 + sender_ppm / 1e6)).round() as usize) + jitter,
                    i,
                )
            })
        })
        .collect();
    events.sort_unstable();
    let mut j = Jitter::default();
    let mut legacy = legacy::Legacy::default();
    let mut event = 0;
    let mut pcm = 0.0_f64;
    let mut started = false;
    let mut report = Report::default();
    for ms in 0..seconds * 1000 {
        let now = at + Duration::from_millis(ms as u64);
        while event < events.len() && events[event].0 <= ms {
            let i = events[event].1;
            push(
                &mut j,
                i as u16,
                (i as u32).wrapping_mul(960).wrapping_add(u32::MAX - 959),
                now,
            );
            if old {
                legacy.push(
                    i as u16,
                    bytes::Bytes::copy_from_slice(&(ms as u64).to_le_bytes()),
                    now,
                );
            }
            event += 1;
        }
        if ms % 5 == 0 {
            for _ in 0..2 {
                if old {
                    if pcm >= 1920.0 {
                        break;
                    }
                    let Some(packet) = legacy.pop(pcm <= 480.0, now) else {
                        break;
                    };
                    if let Some(packet) = packet {
                        let arrival = u64::from_le_bytes(packet[..].try_into().unwrap()) as f64;
                        report.final_delay = ms as f64 + pcm / 48.0 - arrival;
                        report.max_delay = report.max_delay.max(report.final_delay);
                    } else {
                        report.concealments += 1;
                    }
                    pcm += 960.0;
                    started = true;
                    continue;
                }
                let Some(p) = j.tick(now, pcm.round() as usize) else {
                    break;
                };
                pcm += 960.0 / (1.0 + p.correction_ppm / 1e6);
                started = true;
            }
        }
        report.max_pcm = report.max_pcm.max(pcm);
        if started && pcm < 47.0 {
            report.underrun_ms += 1;
        }
        pcm = (pcm - 48.0 * (1.0 + output_ppm / 1e6)).max(0.0);
        let m = j.metrics();
        assert!(m.packets <= HELD);
        assert!((40.0..=120.0).contains(&m.target_ms));
        assert!(m.correction_ppm.abs() <= 5000.0);
        if !old {
            report.max_delay = report.max_delay.max(m.current_ms);
        }
        report.max_target = if old {
            60.0
        } else {
            report.max_target.max(m.target_ms)
        };
        report.max_correction = report.max_correction.max(m.correction_ppm.abs());
    }
    let m = j.metrics();
    if !old {
        report.final_delay = m.current_ms;
    }
    report.final_correction = m.correction_ppm;
    if !old {
        report.concealments = m.concealments;
    }
    report.rebufferings = m.rebufferings;
    report
}

#[test]
fn deterministic_comparison_with_audited_sequence_only_playout() {
    fn bursts(i: usize) -> Option<usize> {
        if (500..506).contains(&i) || i == 900 {
            None
        } else if (200..400).contains(&i) && i % 10 < 3 {
            Some(80)
        } else {
            Some(0)
        }
    }
    for (name, seconds, drift, network) in [
        ("LAN", 60, 0.0, (|_| Some(0)) as fn(usize) -> Option<usize>),
        ("burst/loss", 180, 0.0, bursts),
        ("fast sender", 1800, 400.0, |_| Some(0)),
        ("slow sender", 1800, -400.0, |_| Some(0)),
    ] {
        let old = run_trace(seconds, drift, 0.0, network, true);
        let new = run_trace(seconds, drift, 0.0, network, false);
        println!("comparison {name}\nold {old:?}\nnew {new:?}");
        assert!(new.max_pcm < old.max_pcm);
        if name == "burst/loss" {
            assert!(new.concealments < old.concealments);
        }
        if drift > 0.0 {
            assert!(new.max_delay < old.max_delay / 2.0);
        }
        if drift < 0.0 {
            assert!(new.concealments < old.concealments);
        }
    }
}

#[test]
fn stable_lan_and_independent_seeded_jitter_paths() {
    let lan = trace(60, 0.0, 0.0, |_| Some(0));
    let jitter = trace(60, 0.0, 0.0, |i| {
        Some((i.wrapping_mul(1664525).wrapping_add(1013904223) >> 8) % 24)
    });
    println!("LAN {lan:?}\nseeded jitter {jitter:?}");
    assert_eq!(lan.concealments, 0);
    assert_eq!(lan.underrun_ms, 0);
    assert_eq!(lan.max_target, 40.0);
    assert!(jitter.max_target > lan.max_target + 5.0);
    assert_eq!(jitter.concealments, 0);
    assert_eq!(jitter.underrun_ms, 0);
    assert!(jitter.max_pcm <= 1690.0);
}

#[test]
fn long_calls_control_sender_and_output_clock_drift_without_frame_deletion() {
    for (sender, output) in [(400.0, 0.0), (-400.0, 0.0), (0.0, 400.0), (200.0, -200.0)] {
        let report = trace(1800, sender, output, |_| Some(0));
        println!("clock sender={sender} output={output}: {report:?}");
        assert_eq!(report.concealments, 0);
        assert_eq!(report.rebufferings, 0);
        assert_eq!(report.underrun_ms, 0);
        assert!((report.final_correction - (sender - output)).abs() < 100.0);
        assert!((report.final_delay - 40.0).abs() < 5.0);
        assert!(report.max_delay < 60.0);
        assert!(report.max_pcm <= 1690.0);
    }
}

#[test]
fn burst_jitter_and_loss_remain_bounded_and_stable_paths_recover() {
    let report = trace(180, 0.0, 0.0, |i| {
        if (500..506).contains(&i) || i == 900 {
            None
        } else if (200..400).contains(&i) && i % 10 < 3 {
            Some(80)
        } else {
            Some(0)
        }
    });
    println!("bursts/loss {report:?}");
    assert!(report.max_target > 60.0);
    assert!(report.concealments > 0);
    assert!(report.rebufferings > 0);
    assert!(report.final_delay < 55.0);
    assert!(report.max_delay < 250.0);
    assert!(report.max_pcm <= 1690.0);
}

/// Playback of steady speech whose packets due in `stalls` all wait until the end
/// of theirs, in 10 ms device callbacks. Returns the scheduler, how much was
/// silent from `from` on, and the delay and speed at every callback.
struct Interrupted {
    jitter: Jitter,
    silent_ms: f64,
    delays: Vec<f64>,
    fast: Vec<bool>,
}
fn interrupted(settings: PlayoutSettings, stalls: &[(u64, u64)]) -> Interrupted {
    let at = Instant::now();
    let mut j = Jitter::new(settings);
    let mut arrivals: Vec<_> = (0..500u64)
        .map(|i| {
            let due = i * 20;
            let late = stalls.iter().find(|s| (s.0..s.1).contains(&due));
            (late.map_or(due, |s| s.1), i)
        })
        .collect();
    arrivals.sort_unstable();
    let (mut next, mut pcm, mut silent) = (0, 0usize, 0usize);
    let (mut delays, mut fast) = (Vec::new(), Vec::new());
    for ms in (0..9000).step_by(10) {
        let now = at + Duration::from_millis(ms);
        if ms >= 1000 {
            silent += 480usize.saturating_sub(pcm);
        }
        pcm = pcm.saturating_sub(480);
        while next < arrivals.len() && arrivals[next].0 <= ms {
            let i = arrivals[next].1;
            let received = at + Duration::from_millis(arrivals[next].0);
            j.push_packet(packet(i as u16, i as u32 * 960, received), now);
            next += 1;
        }
        j.output_callback(480, true);
        if j.prepare(now) {
            pcm = 0;
        }
        for _ in 0..j.refill_budget() {
            let Some(scheduled) = j.poll(now, pcm) else {
                break;
            };
            // Continuous speech: only the speed can shorten it.
            pcm += match scheduled.decode {
                Decode::Packet(_) => (960.0 / scheduled.shorten.speed) as usize,
                Decode::Conceal(samples) => samples,
                _ => 960,
            };
        }
        delays.push(j.metrics().current_ms);
        fast.push(j.fast);
    }
    Interrupted {
        jitter: j,
        silent_ms: silent as f64 / 48.0,
        delays,
        fast,
    }
}

#[test]
fn interruptions_lose_no_speech_beyond_what_was_concealed_while_waiting() {
    for stall in (100..=520).step_by(20) {
        let run = interrupted(Default::default(), &[(5000, 5000 + stall)]);
        let m = run.jitter.metrics();
        let total = run.jitter.quality.snapshot().total;
        println!(
            "{stall} ms: {} late, {:.0} ms silent, {:.0} ms sped up, final delay {:.0} ms",
            m.late_discards,
            run.silent_ms,
            m.sped_up_samples as f64 / 48.0,
            run.delays.last().unwrap()
        );
        assert!(m.late_discards <= 3, "{stall}");
        assert_eq!(m.capacity_discards, 0, "{stall}");
        assert_eq!(m.stale_discards, 0, "{stall}");
        assert_eq!(total.resync_discarded_packets, 0, "{stall}");
        // The interruption itself is silent, less what was buffered and concealed.
        assert!(run.silent_ms <= stall as f64, "{stall}: {}", run.silent_ms);
        assert!(m.rebufferings <= 2, "{stall}");
    }
}

#[test]
fn only_a_deep_backlog_plays_faster_and_only_until_pauses_can_do_the_rest() {
    let after = |run: &Interrupted, ms: usize| run.fast[ms / 10..].iter().any(|f| *f);
    // 16 packets arrive at once, 13 of them in time.
    let short = interrupted(Default::default(), &[(5000, 5320)]);
    assert!(!after(&short, 0));
    // 25 arrive, 22 in time.
    let long = interrupted(Default::default(), &[(5000, 5500)]);
    assert!(after(&long, 5490));
    assert!(!after(&long, 7000), "it ends once twelve or fewer wait");
    let settled = *long.delays.last().unwrap();
    assert!((200.0..320.0).contains(&settled), "{settled}");
    let off = PlayoutSettings {
        speed_percent: 100,
        ..Default::default()
    };
    assert!(interrupted(off, &[(5000, 5500)]).delays.last().unwrap() > &400.0);
    let to_target = PlayoutSettings {
        speed_up_above: 5,
        speed_up_until: 0,
        ..Default::default()
    };
    assert!(
        interrupted(to_target, &[(5000, 5320)])
            .delays
            .last()
            .unwrap()
            < &130.0
    );
}

#[test]
fn a_second_interruption_does_not_cost_what_still_waits_from_the_first() {
    let slow = PlayoutSettings {
        speed_percent: 100,
        ..Default::default()
    };
    let run = interrupted(slow, &[(5000, 5460), (5500, 5800)]);
    let m = run.jitter.metrics();
    assert_eq!(m.late_discards, 3, "the buffer outlasts the second one");
    assert_eq!(m.stale_discards + m.capacity_discards, 0);
    assert_eq!(m.rebufferings, 1);
}

#[test]
fn playback_resumes_at_once_with_enough_media_and_otherwise_waits_for_the_rest() {
    let at = Instant::now();
    for packets in [1u16, 2, 3, 4, 10] {
        let mut j = Jitter::default();
        for seq in 0..packets {
            push(&mut j, seq, u32::from(seq) * 960, at);
        }
        // A burst also raises the target.
        let wait = j.metrics().target_ms - f64::from(packets - 1) * 20.0;
        assert_eq!(wait <= 0.0, packets >= 4, "{packets}: {wait}");
        let after = |ms: f64| at + Duration::from_secs_f64(ms.max(0.0) / 1000.0);
        if wait > 0.0 {
            assert!(j.tick(after(wait - 0.1), 0).is_none(), "{packets}");
        }
        assert!(j.tick(after(wait + 0.1), 0).is_some(), "{packets}");
    }
}

#[test]
fn a_full_buffer_drops_only_its_oldest_packet_without_starting_over() {
    let at = Instant::now();
    let mut j = Jitter::default();
    for seq in 0..HELD as u16 + 2 {
        push(&mut j, seq, u32::from(seq) * 960, at);
    }
    assert!(!j.prepare(at));
    assert_eq!(j.cursor, Some(1920));
    for _ in 0..HELD {
        assert!(matches!(j.poll(at, 0).unwrap().decode, Decode::Packet(_)));
    }
    let m = j.metrics();
    assert_eq!((m.capacity_discards, m.concealments), (2, 0));
    assert_eq!((m.discontinuities, m.sequence_gaps), (0, 0));
    // A smaller buffer applies to what is already waiting.
    for seq in 100..120 {
        push(&mut j, seq, u32::from(seq) * 960, at);
    }
    j.settings.max_packets = 12;
    push(&mut j, 120, 120 * 960, at);
    assert_eq!(j.metrics().packets, 12);
}

/// Silence sends two packets every 420 ms. An interruption can deliver the end of
/// a sentence, a whole pause and the next word at once: the word must neither
/// wait for the pause nor be rejected.
#[test]
fn queued_pauses_are_skipped_and_later_speech_is_still_on_time() {
    let at = Instant::now();
    for (skip_pauses, longest) in [(true, 260), (false, 620)] {
        let mut j = Jitter::new(PlayoutSettings {
            skip_pauses,
            ..Default::default()
        });
        let (mut sequence, mut heard, mut said) = (0, None, None);
        let mut pcm = 0usize;
        let mut waiting = Vec::new();
        for ms in (0..6000u64).step_by(10) {
            let now = at + Duration::from_millis(ms);
            pcm = pcm.saturating_sub(480);
            let frame = ms / 20;
            let speech = !(90..150).contains(&frame);
            let silence = (frame.max(90) - 90) % 21;
            if ms % 20 == 0 && (speech || silence < 2) {
                let mut p = packet(sequence, frame as u32 * 960, now);
                p.marker = frame == 150;
                p.no_data = !speech && silence == 1;
                sequence += 1;
                waiting.push(p);
            }
            // Everything from 1.7 s to the first word waits until 3.1 s.
            if !(1700..3100).contains(&ms) {
                for mut p in waiting.drain(..) {
                    p.arrived = now;
                    if p.marker {
                        said = Some(ms);
                    }
                    j.push_packet(p, now);
                }
            }
            if j.prepare(now) {
                pcm = 0;
            }
            while let Some(scheduled) = j.poll(now, pcm) {
                pcm += match scheduled.decode {
                    Decode::Conceal(samples) => samples,
                    _ => 960,
                };
                if j.cursor.unwrap() > 150 * 960 {
                    heard.get_or_insert(ms);
                }
            }
        }
        let wait = heard.unwrap() - said.unwrap();
        println!("skip {skip_pauses}: first word after {wait} ms");
        assert!(wait <= longest, "{skip_pauses}: {wait}");
        assert_eq!(j.metrics().late_discards, 3, "only what was concealed");
        assert_eq!(j.metrics().stale_discards, 0);
        assert_eq!(j.metrics().capacity_discards, 0);
        assert!(skip_pauses || wait >= 300, "{wait}");
    }
}

#[test]
fn staying_behind_is_remembered_for_its_time_and_within_its_limits() {
    let stay = PlayoutSettings {
        stay_behind: true,
        stay_behind_minutes: 1,
        ..Default::default()
    };
    let stalls = [(1000, 1280), (3000, 3240), (6000, 6300)];
    // At most as far as set, and never so far that the buffer has no room left.
    for (stay_behind_packets, max_packets, kept) in
        [(20, 25, 330.0), (10, 25, 200.0), (20, 15, 200.0)]
    {
        let settings = PlayoutSettings {
            stay_behind_packets,
            max_packets,
            ..stay
        };
        let m = interrupted(settings, &stalls[..1]).jitter.metrics();
        assert!(
            (m.stay_behind_ms - kept).abs() < 25.0,
            "{}",
            m.stay_behind_ms
        );
    }
    let mut j = interrupted(stay, &stalls).jitter;
    let last = j.latest.unwrap().1;
    for (after, remembered) in [(50, true), (65, false)] {
        j.last_accepted = Some(last + Duration::from_secs(after));
        assert_eq!(j.metrics().stay_behind_ms > 0.0, remembered, "{after}");
    }
}

#[test]
fn a_minimum_buffer_applies_to_a_running_call_and_can_be_taken_back() {
    let settings = PlayoutSettings {
        min_packets: 15,
        ..Default::default()
    };
    let run = interrupted(settings, &[(5000, 5240)]);
    assert_eq!(run.jitter.metrics().concealments, 0);
    assert_eq!(run.silent_ms, 0.0);
    let mut j = Jitter::default();
    for (settings, target) in [(settings, 300.0), (Default::default(), 40.0)] {
        j.set_settings(settings);
        assert_eq!(j.metrics().target_ms, target);
        // Uneven arrivals may raise it, but never above both limits.
        for seq in 0..50u16 {
            let at = Instant::now()
                + Duration::from_millis(u64::from(seq) * 20 + u64::from(seq % 2) * 15);
            j.observe(seq, u32::from(seq) * 960, at);
        }
        assert!((target..=target.max(120.0)).contains(&j.metrics().target_ms));
        j.discard();
    }
}

#[test]
fn guessed_speech_is_replayed_only_while_it_is_still_next_and_recent() {
    let settings = PlayoutSettings {
        replay_guessed: true,
        ..Default::default()
    };
    // Speech ends, and one to three packets are guessed before the rest arrives.
    let guessed = |guesses: u64| {
        let at = Instant::now();
        let mut j = Jitter::new(settings);
        for seq in 0..3 {
            push(&mut j, seq, u32::from(seq) * 960, at);
        }
        let at = at + Duration::from_millis(60);
        for _ in 0..3 {
            assert!(matches!(j.tick(at, 0).unwrap().decode, Decode::Packet(_)));
        }
        for _ in 0..guesses {
            assert!(matches!(
                j.tick(at, 0).unwrap().decode,
                Decode::Conceal(960)
            ));
        }
        (j, at)
    };
    let played = |j: &mut Jitter, now: Instant| {
        std::iter::from_fn(|| j.poll(now, 0))
            .map(|s| matches!(s.decode, Decode::Packet(_)))
            .take(6)
            .collect::<Vec<_>>()
    };
    for guesses in 1..=3 {
        let (mut j, at) = guessed(guesses);
        let now = at + Duration::from_millis(150);
        for seq in 3..9 {
            push(&mut j, seq, u32::from(seq) * 960, now);
        }
        assert_eq!(played(&mut j, now), [true; 6], "{guesses}");
        assert_eq!(j.metrics().late_discards, 0);
        assert_eq!(j.metrics().replayed_samples, guesses * 960);
    }
    // Longer than 200 ms starts over, and still keeps what was only guessed.
    let (mut j, at) = guessed(3);
    let now = at + Duration::from_millis(400);
    assert!(j.prepare(now));
    for seq in 3..9 {
        push(&mut j, seq, u32::from(seq) * 960, now);
    }
    assert_eq!(played(&mut j, now), [true; 6]);
    // Some of it was lost: what arrives is played, without guessing the rest again.
    // The first to arrive need not be the first in order, also after starting over.
    for (wait, order) in [
        (150, [5, 6, 7, 8, 9, 10]),
        (150, [4, 3, 5, 6, 7, 8]),
        (400, [4, 3, 5, 6, 7, 8]),
    ] {
        let (mut j, at) = guessed(3);
        let now = at + Duration::from_millis(wait);
        j.prepare(now);
        for seq in order {
            push(&mut j, seq, u32::from(seq) * 960, now);
        }
        assert_eq!(played(&mut j, now), [true; 6], "{order:?}");
        let late = order.iter().filter(|seq| **seq < 6).count() as u64;
        assert_eq!(j.metrics().replayed_samples, late * 960, "{order:?}");
        assert_eq!(j.metrics().late_discards, 0);
    }
    // All of it was lost: what follows the guess is not delayed.
    let (mut j, at) = guessed(3);
    let now = at + Duration::from_millis(150);
    for seq in 6..12 {
        push(&mut j, seq, u32::from(seq) * 960, now);
    }
    assert_eq!(played(&mut j, now), [true; 6]);
    assert_eq!(j.metrics().replayed_samples, 0);
    // Then a guess is over: newer speech was played, or a second has passed.
    push(&mut j, 5, 5 * 960, now);
    assert_eq!(j.metrics().late_discards, 1);
    let (mut j, at) = guessed(3);
    let later = at + Duration::from_millis(1000);
    push(&mut j, 6, 6 * 960, later);
    push(&mut j, 3, 3 * 960, later);
    assert_eq!(j.metrics().late_discards, 1);
    // Or real sound followed it: here, the copy of packet 4 that 5 carries.
    for (carried, late) in [(0x40, 1), (0, 0)] {
        let (mut j, at) = guessed(1);
        let mut next = packet(5, 5 * 960, at);
        next.payload = bytes::Bytes::from(vec![0x08, carried, 0, 0]);
        j.push_packet(next, at);
        assert!(matches!(j.tick(at, 0).unwrap().decode, Decode::Fec(_)));
        push(&mut j, 4, 4 * 960, at);
        assert_eq!(j.metrics().late_discards, late, "{carried}");
    }
}

#[test]
fn a_pause_shortens_only_beyond_the_delay_that_is_set() {
    let at = Instant::now();
    // Silence is heard 200 ms late when speech resumes on time.
    for (skip_pauses, skip_pauses_above, wait) in [
        (true, 2, 40),
        (true, 5, 140),
        (true, 9, 200),
        (false, 2, 200),
    ] {
        let mut j = Jitter::new(PlayoutSettings {
            skip_pauses,
            skip_pauses_above,
            ..Default::default()
        });
        let mut silence = packet(1, 0, at);
        silence.no_data = true;
        j.push_packet(silence, at);
        j.play_at = Some(at + Duration::from_millis(200));
        assert!(j.tick(at + Duration::from_millis(200), 0).is_some());
        let now = at + Duration::from_millis(400);
        push(&mut j, 2, 400 * 48, now);
        let due = j.play_at.unwrap() - now;
        assert_eq!(due.as_millis(), wait, "{skip_pauses} {skip_pauses_above}");
        // In sound that was decoded, the same delay decides.
        j.dtx = false;
        let behind = j.metrics.target_ms + 100.0;
        let pcm = ((behind - 40.0) * 48.0) as usize;
        let mut spoken = Jitter::new(j.settings);
        spoken.latest = Some((960, now));
        spoken.cursor = Some(0);
        let pause = spoken.allowance(now, pcm + 20 * 48).pause;
        assert_eq!(pause > 0, skip_pauses && skip_pauses_above < 5);
    }
}

/// An interruption can begin in silence and hide the start of the next sentence.
#[test]
fn speech_that_starts_during_an_interruption_is_played_from_its_first_packet() {
    let at = Instant::now();
    // After 700 ms 36 packets arrive at once, of which the newest 25 fit.
    for (late, lost) in [(0, 0), (80, 0), (300, 0), (480, 0), (700, 11)] {
        let mut j = Jitter::default();
        let mut silence = packet(1, 0, at);
        silence.no_data = true;
        j.push_packet(silence, at);
        // Speech starts after two seconds and arrives `late`, at first all at once.
        let (mut next, mut pcm, mut played) = (0u64, 0usize, 0);
        for ms in (0..4000).step_by(10) {
            let now = at + Duration::from_millis(ms);
            pcm = pcm.saturating_sub(480);
            while next < 60 && (2000 + next * 20).max(2000 + late) <= ms {
                let mut p = packet(2 + next as u16, (2000 + next as u32 * 20) * 48, now);
                p.marker = next == 0;
                j.push_packet(p, now);
                next += 1;
            }
            if j.prepare(now) {
                pcm = 0;
            }
            while let Some(scheduled) = j.poll(now, pcm) {
                played += u32::from(matches!(scheduled.decode, Decode::Packet(_)));
                pcm += 960;
            }
        }
        let m = j.metrics();
        assert_eq!(u64::from(played), 1 + 60 - lost, "{late}");
        assert_eq!(m.late_discards + m.capacity_discards, lost, "{late}");
    }
}

#[test]
fn reordered_packets_still_play_in_order_after_starting_over() {
    let at = Instant::now();
    let mut j = Jitter::default();
    for seq in 0..3 {
        push(&mut j, seq, u32::from(seq) * 960, at);
    }
    let later = at + Duration::from_millis(60);
    for _ in 0..6 {
        assert!(j.tick(later, 0).is_some());
    }
    let now = at + Duration::from_millis(400);
    assert!(j.prepare(now));
    for seq in [7, 6, 9, 8] {
        push(&mut j, seq, u32::from(seq) * 960, now);
    }
    let now = now + Duration::from_millis(60);
    for _ in 0..4 {
        assert!(matches!(j.tick(now, 0).unwrap().decode, Decode::Packet(_)));
    }
    assert_eq!(j.metrics().concealments, 3);
}

#[test]
fn reordered_speech_after_a_silence_that_was_waiting_is_still_played() {
    let at = Instant::now();
    let mut j = Jitter::default();
    push(&mut j, 1, 0, at);
    let mut silence = packet(2, 960, at);
    silence.no_data = true;
    j.push_packet(silence, at);
    push(&mut j, 4, 21 * 960, at);
    let now = at + Duration::from_millis(100);
    while j.tick(now, 0).is_some() {}
    push(&mut j, 3, 20 * 960, now);
    assert_eq!(j.metrics().late_discards, 0);
    let now = now + Duration::from_millis(400);
    let left = std::iter::from_fn(|| j.tick(now, 0)).take(2);
    assert!(
        left.into_iter()
            .all(|s| matches!(s.decode, Decode::Packet(_)))
    );
    assert_eq!(j.metrics().packets, 0);
}
