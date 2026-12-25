//! A whole desktop call while other programs use every processor: virtual device
//! callbacks, the audio worker (processing, Opus, jitter buffer, mixing) and the
//! call's threads with two real encrypted peers, together with what regularly shares
//! state with them: connection statistics, the UI asking for status, roster changes.
//! Windows only: the other systems offer no way to confine a process to busy
//! processors here.
#![cfg(all(target_os = "windows", feature = "voice-bot"))]

use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use thiscord_frontend::audio::{
    AudioEngine, Command, connection::Connection, media_runtime, outgoing, transport,
    virtual_devices, volumes,
};
use thiscord_shared::{audio::QualityMetrics, voice::Participant, voice_bots};
use tokio::sync::mpsc;

/// Confines this test process to two processors and fills them with eight
/// spinning threads, so the rest of the machine is unaffected.
struct Load(Arc<AtomicBool>);
impl Load {
    fn confine() {
        use windows::Win32::System::Threading::{GetCurrentProcess, SetProcessAffinityMask};
        // SAFETY: only restricts this process to processors every machine has.
        unsafe { SetProcessAffinityMask(GetCurrentProcess(), 0b11) }.unwrap();
    }
    fn start() -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        for _ in 0..8 {
            let stop = stop.clone();
            std::thread::spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    std::hint::spin_loop();
                }
            });
        }
        Self(stop)
    }
}
impl Drop for Load {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// Carries the engine's microphone through two encrypted peers and back into it as
/// another participant. Records how long each packet took.
async fn carry(
    engine: AudioEngine,
    connection: Connection,
    mut encoded: mpsc::Receiver<outgoing::EncodedFrame>,
    connected: tokio::sync::oneshot::Sender<()>,
    delays: Arc<Mutex<Vec<Duration>>>,
) {
    let mut link = transport::loopback(1).await.unwrap();
    connected.send(()).unwrap();
    for mut statistics in link.statistics(&connection) {
        // The desktop shows them from an ordinary thread.
        std::thread::spawn(move || {
            while let Some(report) = statistics.reports.blocking_recv() {
                std::hint::black_box(format!("{report:?}"));
            }
        });
    }
    let mut clock = outgoing::RtpClock::default();
    let mut sent = HashMap::new();
    loop {
        tokio::select! { biased;
            frame = encoded.recv() => {
                let Some(mut frame) = frame else { break };
                let (sequence, timestamp) = clock.pending(frame.media_position);
                sent.insert(sequence, Instant::now());
                link.send(sequence, timestamp, frame.payload.clone()).await.unwrap();
                clock.next(frame.media_position);
                frame.finish(thiscord_frontend::audio::quality::Count::OutgoingSentPackets);
            }
            Some(packet) = link.received.recv() => {
                if let Some(at) = sent.remove(&packet.header.sequence_number) {
                    delays.lock().unwrap().push(at.elapsed());
                }
                engine.notify(Command::Packet {
                    payload_type: packet.header.payload_type,
                    source_epoch: None,
                    privacy_epoch: None,
                    marker: packet.header.marker,
                    connection: connection.id(),
                    slot: 1,
                    sequence: packet.header.sequence_number,
                    timestamp: packet.header.timestamp,
                    received_at: Instant::now(),
                    payload: packet.payload,
                });
            }
        }
    }
}

fn metrics(engine: &AudioEngine) -> QualityMetrics {
    let status = engine.command(Command::Status).unwrap();
    assert!(status.running, "{}", status.message);
    status.quality.unwrap().metrics
}

#[test]
fn a_call_loses_nothing_while_other_programs_use_every_processor() {
    Load::confine();
    virtual_devices::initialize(&voice_bots::Settings {
        profile: Default::default(),
        microphone_loop: Default::default(),
        audio: Default::default(),
        scenario: Default::default(),
        talking: false,
    });
    let engine = AudioEngine::new();
    let connection = Connection::default();
    let call = connection.clone();
    let control = engine.outgoing_control();
    control.disable_receive_protection();
    control.server_restrictions(false, false, true);
    let (frames, encoded) = mpsc::channel(outgoing::QUEUE_CAPACITY);
    let (connected, ready) = tokio::sync::oneshot::channel();
    let delays = Arc::new(Mutex::new(vec![]));
    media_runtime::calls().spawn(carry(
        engine.clone(),
        connection.clone(),
        encoded,
        connected,
        delays.clone(),
    ));
    ready.blocking_recv().unwrap();
    let guild = "00000000-0000-4000-8000-000000000001".parse().unwrap();
    engine
        .command(Command::VoiceStart {
            volumes: volumes::Store::default().profile(guild),
            connection: connection.clone(),
            settings: Default::default(),
            outgoing: frames,
            microphone: true,
        })
        .unwrap();
    let other: Participant = serde_json::from_value(serde_json::json!({
        "account_id":"00000000-0000-4000-8000-000000000002","username":"other","slot":1,
        "muted":false,"deafened":false,"can_speak":true
    }))
    .unwrap();
    let roster = move |muted| Command::Roster {
        connection: connection.clone(),
        members: vec![Participant {
            muted,
            ..other.clone()
        }],
    };
    engine.notify_control(roster(false)).unwrap();

    std::thread::sleep(Duration::from_secs(3));
    let before = metrics(&engine);
    delays.lock().unwrap().clear();
    let load = Load::start();
    let started = Instant::now();
    for asked in 0.. {
        if started.elapsed() >= Duration::from_secs(8) {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
        engine.command(Command::Peek).unwrap();
        if asked % 10 == 0 {
            engine.notify_control(roster(asked % 20 == 0)).unwrap();
        }
    }
    let during = metrics(&engine);
    drop(load);
    let mut delays = std::mem::take(&mut *delays.lock().unwrap());
    call.close();
    engine.notify(Command::Stop);

    delays.sort();
    let (sent, worst) = (delays.len(), delays.last().copied().unwrap_or_default());
    let lost = |count: fn(&thiscord_shared::audio::QualityCounts) -> u64| {
        count(&during.total) - count(&before.total)
    };
    let counts = [
        ("capture overflow", lost(|c| c.capture_overflow_samples)),
        ("queue full", lost(|c| c.outgoing_full_packets)),
        ("expired", lost(|c| c.outgoing_expired_packets)),
        (
            "receive queue drops",
            lost(|c| c.incoming_queue_dropped_packets),
        ),
        ("late packets", lost(|c| c.late_packets)),
        ("missing packets", lost(|c| c.sequence_gap_packets)),
        ("starved playback samples", lost(|c| c.starvation_samples)),
        ("concealed samples", lost(|c| c.plc_samples)),
    ];
    eprintln!("8 s under load: {sent} packets, worst delay {worst:?}, {counts:?}");
    assert!(sent > 200, "speech was sent: {sent} packets");
    assert!(worst < Duration::from_millis(20), "worst delay {worst:?}");
    for (name, count) in counts {
        assert_eq!(count, 0, "{name}");
    }
}
