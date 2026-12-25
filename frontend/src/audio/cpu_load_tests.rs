use super::*;
use crate::audio::media_runtime::cpu_load;
use std::time::Instant;

/// Sends encrypted 20 ms packets between two real peers whose threads compete with
/// eight busy ones for two processors. Returns each packet's delay from the audio
/// worker to the receiving track, sorted.
fn delays(promoted: bool, count: u32) -> Vec<Duration> {
    let runtime = cpu_load::runtime(promoted);
    let result = runtime.block_on(async {
        // The test's own thread is not pinned or promoted: run on the call threads.
        tokio::spawn(async move {
            let (a, ag, _) = peer().await.unwrap();
            let (b, bg, mut received) = peer().await.unwrap();
            let microphone = track(7);
            a.add_track(microphone.clone() as Arc<dyn TrackLocal>)
                .await
                .unwrap();
            connect(&a, &ag, &b, &bg).await.unwrap();
            let packet = |n: u32| rtp::Packet {
                header: rtp::header::Header {
                    version: 2,
                    sequence_number: n as u16,
                    timestamp: n * 960,
                    ssrc: 7,
                    payload_type: 111,
                    ..Default::default()
                },
                payload: bytes::Bytes::from_static(&[0xf8; 80]),
            };
            // Connected once a packet arrives.
            let mut warmup = 0;
            while received.try_recv().is_err() {
                let _ = microphone.write_rtp(packet(warmup)).await;
                warmup += 1;
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
            while received.try_recv().is_ok() {}

            let load = cpu_load::Load::start();
            tokio::time::sleep(Duration::from_millis(200)).await;
            let first = warmup + 1;
            let (frames, mut encoded) = mpsc::channel(5);
            cpu_load::every_20_ms(count, move |n| {
                let _ = frames.try_send((n, Instant::now()));
            });
            let mut sent = vec![None; count as usize];
            let mut delays = vec![];
            let mut open = true;
            loop {
                tokio::select! { biased;
                    frame = encoded.recv(), if open => match frame {
                        Some((n, at)) => {
                            sent[n as usize] = Some(at);
                            microphone.write_rtp(packet(first + n)).await.unwrap();
                        }
                        None => open = false,
                    },
                    packet = tokio::time::timeout(Duration::from_secs(1), received.recv()) => {
                        let Ok(Some(packet)) = packet else { break };
                        let n = u32::from(packet.header.sequence_number).wrapping_sub(first);
                        if let Some(Some(at)) = sent.get(n as usize) {
                            delays.push(at.elapsed());
                        }
                    }
                }
            }
            drop(load);
            let _ = a.close().await;
            let _ = b.close().await;
            delays
        })
        .await
        .unwrap()
    });
    runtime.shutdown_timeout(Duration::from_secs(1));
    let mut delays = result;
    delays.sort();
    delays
}

/// Both hops together stay far below one 20 ms frame, and nothing is lost.
#[test]
fn call_audio_is_on_time_while_other_programs_use_every_processor() {
    const PACKETS: u32 = 150;
    let report = |name: &str, delays: &[Duration]| {
        let at = |share: f64| {
            delays
                .get(((delays.len() as f64 * share) as usize).min(delays.len().saturating_sub(1)))
                .map_or(f64::NAN, |d| d.as_secs_f64() * 1000.0)
        };
        eprintln!(
            "{name}: {} of {PACKETS} packets, p50 {:.2} ms, p95 {:.2} ms, worst {:.2} ms",
            delays.len(),
            at(0.5),
            at(0.95),
            at(1.0)
        );
        (at(0.95), at(1.0))
    };
    report("ordinary threads", &delays(false, PACKETS));
    let promoted = delays(true, PACKETS);
    let (p95, worst) = report("call threads", &promoted);
    assert_eq!(promoted.len(), PACKETS as usize);
    assert!(p95 < 5.0 && worst < 20.0, "p95 {p95} ms, worst {worst} ms");
}
