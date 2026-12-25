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
            let mut link = loopback(7).await.unwrap();
            let load = cpu_load::Load::start();
            tokio::time::sleep(Duration::from_millis(200)).await;
            const FIRST: u16 = 1_000;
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
                            let payload = bytes::Bytes::from_static(&[0xf8; 80]);
                            link.send(FIRST + n as u16, (n + 1) * 960, payload).await.unwrap();
                        }
                        None => open = false,
                    },
                    packet = tokio::time::timeout(Duration::from_secs(1), link.received.recv()) => {
                        let Ok(Some(packet)) = packet else { break };
                        let n = usize::from(packet.header.sequence_number.wrapping_sub(FIRST));
                        if let Some(Some(at)) = sent.get(n) {
                            delays.push(at.elapsed());
                        }
                    }
                }
            }
            drop(load);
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
