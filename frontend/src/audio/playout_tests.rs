//! Production Opus -> scheduling -> rate correction -> ring -> mix -> AEC path.
use super::jitter::legacy;
use super::*;

fn remote() -> Remote {
    Remote {
        source_epoch: 0,
        privacy_epoch: 0,
        since: Instant::now(),
        deafened: false,
        decode_stats: Default::default(),
        activity: Default::default(),
        id: "00000000-0000-0000-0000-000000000001".parse().unwrap(),
        label: "fixture".into(),
        jitter: Default::default(),
        decoder: opus::Decoder::new(RATE, opus::Channels::Mono).unwrap(),
        rate: Default::default(),
        catch_up: Default::default(),
        blank: Default::default(),
        adaptation: false,
        receive: Default::default(),
    }
}

fn packets() -> (Vec<bytes::Bytes>, Vec<f32>) {
    let mut encoder =
        opus::Encoder::new(RATE, opus::Channels::Mono, opus::Application::Audio).unwrap();
    let mut decoder = opus::Decoder::new(RATE, opus::Channels::Mono).unwrap();
    let mut rate = playout_rate::Rate::default();
    let mut packets = Vec::new();
    let mut expected = Vec::new();
    for seq in 0..60 {
        let pcm = std::array::from_fn::<_, FRAME, _>(|i| {
            ((seq * FRAME + i) as f32 * std::f32::consts::TAU * 440.0 / RATE as f32).sin() * 0.1
        });
        let mut encoded = [0; 1500];
        let n = encoder.encode_float(&pcm, &mut encoded).unwrap();
        packets.push(bytes::Bytes::copy_from_slice(&encoded[..n]));
        let mut decoded = [0.0; FRAME];
        assert_eq!(
            decoder
                .decode_float(&encoded[..n], &mut decoded, false)
                .unwrap(),
            FRAME
        );
        let mut corrected = [0.0; playout_rate::MAX_OUTPUT];
        let n = rate.process(&decoded, 0.0, &mut corrected);
        expected.extend_from_slice(&corrected[..n]);
    }
    (packets, expected)
}

#[test]
fn opus_continuity_through_irregular_worker_wakes_and_final_aec_reference() {
    let at = Instant::now();
    let (packets, expected) = packets();
    let controls = Arc::new(Controls::default());
    let (mut writers, mixer) = mixer::mixer(controls.clone());
    let (reference_writer, mut reference) = frames::queue();
    let mut mixer = mixer.with_reference(reference_writer);
    let writer = &mut writers[0];
    writer.control.active.store(true, Ordering::Release);
    writer.volume(1.5).unwrap();
    controls.master.store(0.5_f32.to_bits(), Ordering::Relaxed);
    let mut remote = remote();
    let mut actual = Vec::new();
    let mut next_worker = 40;
    let mut wake = 0;
    for ms in 0..1040 {
        let now = at + Duration::from_millis(ms as u64);
        for (seq, packet) in packets.iter().enumerate() {
            if ms == seq * 20 {
                remote.jitter.push_packet(
                    jitter::Packet {
                        marker: false,
                        no_data: false,
                        sequence: seq as u16,
                        timestamp: seq as u32 * 960,
                        arrived: now,
                        payload: packet.clone(),
                    },
                    now,
                );
            }
        }
        if ms >= next_worker {
            remote.refill(writer, now);
            next_worker += [5, 7, 12, 4, 8, 5][wake % 6];
            wake += 1;
        }
        if ms == 40 {
            controls.underruns.store(0, Ordering::Relaxed);
        }
        let mut output = [0.0; 48];
        mixer.reference_time(now);
        mixer.render(&mut output, 1);
        actual.extend_from_slice(&output);
        if ms % 10 == 9 {
            let (frame, gap) = reference.pop().unwrap();
            assert!(!gap);
            assert_eq!(frame.samples, actual[actual.len() - 480..]);
            assert_eq!(frame.at, at + Duration::from_millis((ms - 9) as u64));
        }
    }
    assert_eq!(remote.jitter.metrics().concealments, 0);
    assert_eq!(controls.underruns.load(Ordering::Relaxed), 0);
    assert!(actual[..40 * 48].iter().all(|v| *v == 0.0));
    // No drift on this trace: even with irregular worker wakes the production
    // path equals an independently decoded, continuously filtered stream.
    let wanted: Vec<_> = expected[..48000].iter().map(|v| v * 1.5 * 0.5).collect();
    assert_eq!(&actual[40 * 48..], wanted);
}

#[test]
fn independent_sources_correction_deafen_and_generation_replacement() {
    let controls = Arc::new(Controls::default());
    let (mut writers, mixer) = mixer::mixer(controls.clone());
    let (reference_writer, mut reference) = frames::queue();
    let mut mixer = mixer.with_reference(reference_writer);
    let mut rates = [playout_rate::Rate::default(), playout_rate::Rate::default()];
    let mut outputs = [[0.0; playout_rate::MAX_OUTPUT]; 2];
    for (i, ppm) in [-400.0, 400.0].into_iter().enumerate() {
        writers[i].control.active.store(true, Ordering::Release);
        let input: [f32; FRAME] = std::array::from_fn(|sample| (sample as f32 * 0.02).sin() * 0.1);
        let count = rates[i].process(&input, ppm, &mut outputs[i]);
        writers[i].write(&outputs[i][..count]);
    }
    let mut out = [0.0; 480];
    mixer.render(&mut out, 1);
    for (i, sample) in out.iter().enumerate() {
        assert_eq!(*sample, outputs[0][i] + outputs[1][i]);
    }
    assert_eq!(reference.pop().unwrap().0.samples, out);
    controls.deafen.store(true, Ordering::Release);
    mixer.render(&mut out, 1);
    assert_eq!(out, [0.0; 480]);
    assert_eq!(reference.pop().unwrap().0.samples, out);
    controls.deafen.store(false, Ordering::Release);
    writers[0].write(&[0.5; 480]);
    writers[0].control.generation.fetch_add(1, Ordering::AcqRel);
    mixer.render(&mut out, 1);
    assert_eq!(out, [0.0; 480]);
    let mut replacement = remote();
    let at = Instant::now();
    replacement.refill(&mut writers[0], at);
    assert_eq!(writers[0].queue.occupied_len(), 0);
    assert_eq!(replacement.jitter.metrics().packets, 0);
}

#[test]
fn simultaneous_speakers_keep_network_estimates_and_decoders_independent() {
    let at = Instant::now();
    let (packets, _) = packets();
    let controls = Arc::new(Controls::default());
    let (mut writers, mut mixer) = mixer::mixer(controls.clone());
    let mut remotes = [remote(), remote()];
    for writer in writers.iter().take(2) {
        writer.control.active.store(true, Ordering::Release);
    }
    for ms in 0..1040 {
        let now = at + Duration::from_millis(ms as u64);
        for (source, remote) in remotes.iter_mut().enumerate() {
            for (seq, payload) in packets.iter().enumerate() {
                let jitter = if source == 0 { 0 } else { (seq * 7) % 24 };
                if ms == seq * 20 + jitter {
                    remote.jitter.push_packet(
                        jitter::Packet {
                            marker: false,
                            no_data: false,
                            sequence: seq as u16,
                            timestamp: seq as u32 * 960,
                            arrived: now,
                            payload: payload.clone(),
                        },
                        now,
                    );
                }
            }
            if ms % 5 == 0 {
                remote.refill(&mut writers[source], now);
            }
        }
        if ms == 45 {
            controls.underruns.store(0, Ordering::Relaxed);
        }
        mixer.render(&mut [0.0_f32; 48], 1);
    }
    assert_eq!(remotes[0].jitter.metrics().target_ms, 40.0);
    assert!(remotes[1].jitter.metrics().target_ms > 45.0);
    assert_eq!(controls.underruns.load(Ordering::Relaxed), 0);
    for remote in remotes {
        assert_eq!(remote.jitter.metrics().concealments, 0);
        assert_eq!(remote.jitter.metrics().decode_errors, 0);
    }
}

#[test]
fn unsupported_opus_duration_keeps_one_bounded_timeline_slot() {
    let at = Instant::now();
    let mut encoder =
        opus::Encoder::new(RATE, opus::Channels::Mono, opus::Application::Audio).unwrap();
    let mut packet = [0; 1500];
    let size = encoder.encode_float(&[0.0; 480], &mut packet).unwrap();
    let mut remote = remote();
    let (mut writers, _) = mixer::mixer(Arc::new(Controls::default()));
    remote.jitter.push_packet(
        jitter::Packet {
            marker: false,
            no_data: false,
            sequence: 0,
            timestamp: 0,
            arrived: at,
            payload: bytes::Bytes::copy_from_slice(&packet[..size]),
        },
        at,
    );
    remote.refill(&mut writers[0], at + Duration::from_millis(40));
    assert_eq!(writers[0].queue.occupied_len(), FRAME);
    assert_eq!(remote.jitter.metrics().decode_errors, 1);
}

#[test]
fn fec_carrier_is_decoded_again_normally_without_prefetch_plc() {
    let at = Instant::now();
    let (packets, _) = packets();
    let mut decoder = opus::Decoder::new(RATE, opus::Channels::Mono).unwrap();
    let mut rate = playout_rate::Rate::default();
    let mut expected = Vec::new();
    for (seq, fec) in [(0, false), (2, true), (2, false)] {
        let mut pcm = [0.0; FRAME];
        assert_eq!(
            decoder.decode_float(&packets[seq], &mut pcm, fec).unwrap(),
            FRAME
        );
        let mut corrected = [0.0; playout_rate::MAX_OUTPUT];
        let n = rate.process(&pcm, 0.0, &mut corrected);
        expected.extend_from_slice(&corrected[..n]);
    }
    let controls = Arc::new(Controls::default());
    let (mut writers, mut mixer) = mixer::mixer(controls);
    writers[0].control.active.store(true, Ordering::Release);
    let mut remote = remote();
    let mut actual = Vec::new();
    for ms in 0..100 {
        let now = at + Duration::from_millis(ms);
        if ms == 0 || ms == 40 {
            let seq = (ms / 20) as usize;
            remote.jitter.push_packet(
                jitter::Packet {
                    marker: false,
                    no_data: false,
                    sequence: seq as u16,
                    timestamp: seq as u32 * 960,
                    arrived: now,
                    payload: packets[seq].clone(),
                },
                now,
            );
        }
        if ms % 5 == 0 {
            remote.refill(&mut writers[0], now);
        }
        let mut out = [0.0_f32; 48];
        mixer.render(&mut out, 1);
        if ms >= 40 {
            actual.extend_from_slice(&out);
        }
    }
    assert_eq!(remote.jitter.metrics().fec_attempts, 1);
    assert_eq!(actual, expected);
}

/// Optional WAVs are generated only from the committed synthetic speech fixture.
/// No device/network access or recording of conversations takes place.
#[test]
fn speech_trace_comparison() {
    let speech = fixture::speech();
    let mut encoder =
        opus::Encoder::new(RATE, opus::Channels::Mono, opus::Application::Audio).unwrap();
    let mut packets = Vec::new();
    let mut events = Vec::new();
    for seq in 0..800 {
        let pcm = std::array::from_fn::<_, FRAME, _>(|i| speech[(seq * FRAME + i) % speech.len()]);
        let mut encoded = [0; 1500];
        let n = encoder.encode_float(&pcm, &mut encoded).unwrap();
        packets.push(bytes::Bytes::copy_from_slice(&encoded[..n]));
        if !(500..506).contains(&seq) {
            let delay = if (200..400).contains(&seq) && seq % 10 < 3 {
                80
            } else {
                0
            };
            events.push((seq * 20 + delay, seq));
        }
    }
    events.sort_unstable();
    let at = Instant::now();
    for old in [true, false] {
        let controls = Arc::new(Controls::default());
        let (mut writers, mut mixer) = mixer::mixer(controls.clone());
        writers[0].control.active.store(true, Ordering::Release);
        let mut remote = remote();
        let mut legacy = legacy::Legacy::default();
        let mut event = 0;
        let mut output = Vec::new();
        let mut concealments = 0;
        for ms in 0..16000 {
            let now = at + Duration::from_millis(ms as u64);
            while event < events.len() && events[event].0 <= ms {
                let seq = events[event].1;
                if old {
                    legacy.push(seq as u16, packets[seq].clone(), now);
                } else {
                    remote.jitter.push_packet(
                        jitter::Packet {
                            marker: false,
                            no_data: false,
                            sequence: seq as u16,
                            timestamp: seq as u32 * 960,
                            arrived: now,
                            payload: packets[seq].clone(),
                        },
                        now,
                    );
                }
                event += 1;
            }
            if ms % 5 == 0 {
                if old {
                    for _ in 0..(FRAME * 2)
                        .saturating_sub(writers[0].queue.occupied_len())
                        .div_ceil(FRAME)
                    {
                        let Some(packet) =
                            legacy.pop(writers[0].queue.occupied_len() <= FRAME / 2, now)
                        else {
                            break;
                        };
                        concealments += u64::from(packet.is_none());
                        let mut pcm = [0.0; FRAME];
                        if let Ok(FRAME) = remote.decoder.decode_float(
                            packet.as_deref().unwrap_or(&[]),
                            &mut pcm,
                            false,
                        ) {
                            writers[0].write(&pcm);
                        }
                    }
                } else {
                    remote.refill(&mut writers[0], now);
                }
            }
            if ms == 40 {
                controls.underruns.store(0, Ordering::Relaxed);
            }
            let mut rendered = [0.0_f32; 48];
            mixer.render(&mut rendered, 1);
            output.extend_from_slice(&rendered);
        }
        if !old {
            concealments = remote.jitter.metrics().concealments;
        }
        let peak_step = output
            .windows(2)
            .map(|p| (p[1] - p[0]).abs())
            .fold(0.0_f32, f32::max);
        let name = if old { "legacy" } else { "adaptive" };
        println!(
            "speech {name}: concealments={concealments}, underrun_samples={}, peak_adjacent_step={peak_step:.6}",
            controls.underruns.load(Ordering::Relaxed)
        );
        assert!(output.iter().all(|s| s.is_finite() && s.abs() <= 1.0));
        assert!(fixture::energy(&output) > 1.0);
        if let Some(directory) = std::env::var_os("THISCORD_PLAYOUT_FIXTURE_DIR") {
            std::fs::create_dir_all(&directory).unwrap();
            let path = std::path::PathBuf::from(directory).join(format!("playout-{name}.wav"));
            let mut wav = hound::WavWriter::create(
                path,
                hound::WavSpec {
                    channels: 1,
                    sample_rate: RATE,
                    bits_per_sample: 16,
                    sample_format: hound::SampleFormat::Int,
                },
            )
            .unwrap();
            for sample in output {
                wav.write_sample((sample * 32767.0) as i16).unwrap();
            }
            wav.finalize().unwrap();
        }
    }
}

/// Speech with pauses through the microphone encoder, interruptions like those of
/// a real call, and the production receive path. Returns what was heard, the
/// packets decoded and the packets sent.
fn interrupted_speech(
    stalls: &[std::ops::Range<usize>],
    settings: PlayoutSettings,
) -> (Vec<f32>, Remote, usize) {
    let speech = fixture::speech();
    let mut encoder = transmit::Encoder::new(true).unwrap();
    let mut events = Vec::new();
    let mut hold = 0;
    for frame in 0..1000 {
        let mut pcm: [f32; FRAME] =
            std::array::from_fn(|i| speech[(frame * FRAME + i) % speech.len()]);
        // The microphone gate: open for 200 ms after the last speech.
        if pcm.iter().any(|v| v.abs() > 0.015) {
            hold = 10;
        } else if hold > 0 {
            hold -= 1;
        } else {
            pcm.fill(0.0);
        }
        let mut wire = [0; 1500];
        let (n, omitted, marker) = encoder.encode(&pcm, hold > 0, &mut wire).unwrap();
        if !omitted {
            let due = frame * 20;
            let arrival = stalls
                .iter()
                .find(|s| s.contains(&due))
                .map_or(due, |s| s.end);
            let payload = bytes::Bytes::copy_from_slice(&wire[..n]);
            events.push((arrival, frame, marker, payload));
        }
    }
    let at = Instant::now();
    let (mut writers, mut mixer) = mixer::mixer(Arc::new(Controls::default()));
    writers[0].control.active.store(true, Ordering::Release);
    let mut remote = remote();
    remote.since = at;
    remote.jitter.set_settings(settings);
    let mut heard = Vec::new();
    let mut next = 0;
    for ms in (0..20_600).step_by(10) {
        let now = at + Duration::from_millis(ms as u64);
        while next < events.len() && events[next].0 <= ms {
            let (arrival, frame, marker, payload) = &events[next];
            let received = at + Duration::from_millis(*arrival as u64);
            let timestamp = *frame as u32 * 960;
            if remote.push(next as u16, timestamp, payload.clone(), received, now) {
                remote.jitter.packet_flags(timestamp, *marker, false);
            }
            next += 1;
        }
        remote.refill(&mut writers[0], now);
        let mut output = [0.0_f32; 480];
        mixer.render(&mut output, 1);
        heard.extend_from_slice(&output);
    }
    (heard, remote, events.len())
}

/// Every packet of speech that was not concealed meanwhile is heard, and playback
/// is on time again. Optional WAVs come from the committed synthetic fixture only.
#[test]
fn interrupted_speech_is_kept_and_catches_up() {
    let stalls = [
        1000..1240,
        4400..4680,
        8400..8720,
        11_600..12_000,
        15_400..15_900,
    ];
    for (name, stalls) in [("undisturbed", &stalls[..0]), ("interrupted", &stalls[..])] {
        let (heard, remote, sent) = interrupted_speech(stalls, Default::default());
        let m = remote.jitter.metrics();
        let decoded = remote.decode_stats.normal_frames;
        println!(
            "{name}: sent {sent}, decoded {decoded}, late {}, pauses cut {:.0} ms, sped up {:.0} ms",
            m.late_discards,
            m.skipped_pause_samples as f64 / 48.0,
            m.sped_up_samples as f64 / 48.0
        );
        assert_eq!(m.capacity_discards + m.stale_discards, 0);
        assert!(m.late_discards <= 3 * stalls.len() as u64);
        assert_eq!(decoded + m.late_discards, sent as u64);
        assert_eq!(remote.decode_stats.decode_errors, 0);
        for caught_up in [m.skipped_pause_samples, m.sped_up_samples] {
            assert_eq!(caught_up > 0, !stalls.is_empty());
        }
        assert!(heard.iter().all(|s| s.is_finite() && s.abs() <= 1.0));
        write_fixture(name, &heard);
    }
}

fn write_fixture(name: &str, heard: &[f32]) {
    let Some(directory) = std::env::var_os("THISCORD_PLAYOUT_FIXTURE_DIR") else {
        return;
    };
    std::fs::create_dir_all(&directory).unwrap();
    let path = std::path::PathBuf::from(directory).join(format!("{name}.wav"));
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: RATE,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut wav = hound::WavWriter::create(path, spec).unwrap();
    for sample in heard {
        wav.write_sample((sample * 32767.0) as i16).unwrap();
    }
    wav.finalize().unwrap();
}

/// What each option changes, on the same speech and interruptions of 240-300 ms.
#[test]
fn playout_options_change_what_an_interruption_costs() {
    let stalls = [
        1000..1280,
        4400..4640,
        8400..8700,
        11_600..11_860,
        15_400..15_700,
    ];
    let run = |name: &str, settings: PlayoutSettings| {
        let (heard, remote, sent) = interrupted_speech(&stalls, settings);
        let m = remote.jitter.metrics();
        println!(
            "{name}: sent {sent}, decoded {}, late {}, guessed {}, replayed {:.0} ms, pauses cut {:.0} ms, sped up {:.0} ms, stays {:.0} ms behind",
            remote.decode_stats.normal_frames,
            m.late_discards,
            m.concealments,
            m.replayed_samples as f64 / 48.0,
            m.skipped_pause_samples as f64 / 48.0,
            m.sped_up_samples as f64 / 48.0,
            m.stay_behind_ms,
        );
        assert_eq!(m.capacity_discards + m.stale_discards, 0, "{name}");
        assert_eq!(
            remote.decode_stats.normal_frames + m.late_discards,
            sent as u64,
            "{name}"
        );
        write_fixture(name, &heard);
        (heard, m)
    };
    // The end of the recording is guessed once more, like in an undisturbed call.
    const END: u64 = 3;
    let silent = |heard: &[f32]| heard.iter().filter(|v| **v == 0.0).count();
    let defaults = PlayoutSettings::default();
    let (usual, m) = run("defaults", defaults);
    assert_eq!((m.late_discards, m.concealments), (15, 15 + END));
    assert_eq!((m.replayed_samples, m.stay_behind_ms), (0, 0.0));

    // Nothing is lost when a guess does not use up the speech it stands in for.
    let replay = PlayoutSettings {
        replay_guessed: true,
        ..defaults
    };
    let (_, m) = run("replay", replay);
    assert_eq!((m.late_discards, m.replayed_samples), (0, 15 * 960));

    // Only the first interruption is heard, and nothing is cut to catch up.
    for (name, settings, late) in [
        ("stay-behind", defaults, 3),
        ("stay-behind-replay", replay, 0),
    ] {
        let stay = PlayoutSettings {
            stay_behind: true,
            ..settings
        };
        let (_, m) = run(name, stay);
        assert_eq!((m.late_discards, m.concealments), (late, 3 + END));
        assert_eq!((m.skipped_pause_samples, m.sped_up_samples), (0, 0));
        assert!((300.0..=400.0).contains(&m.stay_behind_ms));
    }

    // A buffer longer than the interruptions hides the first one as well.
    let buffer = PlayoutSettings {
        min_packets: 18,
        ..defaults
    };
    let (_, m) = run("minimum-buffer", buffer);
    assert_eq!((m.late_discards, m.concealments), (0, END));
    assert_eq!((m.skipped_pause_samples, m.sped_up_samples), (0, 0));

    // The same timing, with silence for the guesses.
    let no_guess = PlayoutSettings {
        guess_gaps: false,
        ..defaults
    };
    let (blank, m) = run("no-guess", no_guess);
    assert_eq!((m.late_discards, m.concealments), (15, 15 + END));
    let gained = silent(&blank) - silent(&usual);
    assert!((13 * 960..=18 * 960).contains(&gained), "{gained}");
}
