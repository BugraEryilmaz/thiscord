//! What the server takes from one sender's track, the same in both transports:
//! limits on its rate, and only the live end of audio that waited on the way.
use super::refusal::{self, Reason};
use std::time::{Duration, Instant};
use thiscord_shared::voice::MediaKind;

/// Audio that arrives this much later than usual belongs to an interruption.
const WAITED: Duration = Duration::from_millis(300);
/// What still counts as live once an interruption's audio is being left out.
const LIVE: Duration = Duration::from_millis(80);
/// Packets in a row that arrive faster than they were spoken: a queue emptying.
const EMPTYING: u8 = 3;
/// Packets in a row that arrive as they were spoken: nothing is queued. Fewer also
/// come from a queue whose emptying falters.
const EVEN: u8 = 25;
/// Packets that waited, per second. A connection queues far less than this.
const MAX_WAITED_PACKETS: usize = 1_000;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Verdict {
    Forward,
    Discard,
    Refuse(Reason),
}

struct Clock {
    arrived: Instant,
    timestamp: u32,
    /// Microseconds on the way beyond what this track's audio usually takes.
    waited: i64,
    hurried: u8,
    even: u8,
    emptying: bool,
}

pub(super) struct Intake {
    kind: MediaKind,
    since: Instant,
    packets: usize,
    bytes: usize,
    waited: usize,
    clock: Option<Clock>,
}

impl Intake {
    pub fn new(kind: MediaKind, now: Instant) -> Self {
        Self {
            kind,
            since: now,
            packets: 0,
            bytes: 0,
            waited: 0,
            clock: None,
        }
    }

    /// Without this, everything said during an interruption would follow at
    /// once: listeners would hear the call late from then on, and the sender
    /// would seem to send faster than real time and be removed.
    pub fn admit(&mut self, now: Instant, timestamp: u32, payload: usize) -> Verdict {
        if now.saturating_duration_since(self.since) > Duration::from_secs(1) {
            (self.since, self.packets, self.bytes, self.waited) = (now, 0, 0, 0);
        }
        if payload <= refusal::MAX_PAYLOAD && !self.kind.is_video() && self.late(now, timestamp) {
            self.waited += 1;
            return if self.waited > MAX_WAITED_PACKETS {
                Verdict::Refuse(refusal::too_fast(self.kind))
            } else {
                Verdict::Discard
            };
        }
        self.packets += 1;
        self.bytes += payload;
        match refusal::ingress_limit(self.kind, self.packets, self.bytes, payload) {
            Some(reason) => Verdict::Refuse(reason),
            None => Verdict::Forward,
        }
    }

    fn late(&mut self, now: Instant, timestamp: u32) -> bool {
        let Some(clock) = &mut self.clock else {
            self.clock = Some(Clock {
                arrived: now,
                timestamp,
                waited: 0,
                hurried: 0,
                even: 0,
                emptying: false,
            });
            return false;
        };
        let spacing = now.saturating_duration_since(clock.arrived).as_micros() as i64;
        let ticks = timestamp.wrapping_sub(clock.timestamp) as i32;
        let spoken = i64::from(ticks) * 1_000_000 / i64::from(self.kind.clock_rate());
        (clock.arrived, clock.timestamp) = (now, timestamp);
        clock.waited = clock.waited.saturating_add(spacing - spoken).max(0);
        if spacing * 4 < spoken * 3 {
            clock.hurried = clock.hurried.saturating_add(1);
            clock.even = 0;
        } else {
            clock.hurried = 0;
            // Evenly arriving audio is live, however long its way has become or its
            // sender's clock stood still, as shared sound does while there is none.
            // This also absorbs clocks that run at slightly different speeds.
            if spacing < WAITED.as_micros() as i64 {
                // Slower while much waited: a faltering queue must not be forgotten.
                let share = if clock.waited > WAITED.as_micros() as i64 {
                    32
                } else {
                    16
                };
                clock.waited -= clock.waited / share;
            }
            clock.even = if spacing < spoken * 2 {
                clock.even.saturating_add(1)
            } else {
                0
            };
            if clock.even >= EVEN && !clock.emptying {
                clock.waited = 0;
            }
        }
        if clock.waited <= LIVE.as_micros() as i64 {
            clock.emptying = false;
        } else if clock.waited > WAITED.as_micros() as i64 && clock.hurried >= EMPTYING {
            clock.emptying = true;
        }
        clock.emptying && clock.hurried > 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FRAME: u32 = 960;

    struct Sender {
        intake: Intake,
        now: Instant,
        timestamp: u32,
    }
    impl Sender {
        fn new(kind: MediaKind) -> Self {
            let now = Instant::now();
            Self {
                intake: Intake::new(kind, now),
                now,
                timestamp: 0_u32.wrapping_sub(20 * FRAME),
            }
        }
        /// Packets spoken 20 ms apart that arrive `spacing` ms apart.
        fn send(&mut self, packets: usize, spacing: u64) -> Vec<Verdict> {
            (0..packets)
                .map(|_| {
                    self.now += Duration::from_millis(spacing);
                    self.timestamp = self.timestamp.wrapping_add(FRAME);
                    self.intake.admit(self.now, self.timestamp, 80)
                })
                .collect()
        }
    }
    fn forwarded(verdicts: &[Verdict]) -> usize {
        assert!(!verdicts.iter().any(|v| matches!(v, Verdict::Refuse(_))));
        verdicts.iter().filter(|v| **v == Verdict::Forward).count()
    }

    #[test]
    fn an_interruption_costs_its_own_audio_and_no_delay_afterwards() {
        for seconds in [1, 2, 8] {
            let mut sender = Sender::new(MediaKind::Microphone);
            assert_eq!(forwarded(&sender.send(200, 20)), 200);
            // Everything spoken meanwhile arrives together.
            sender.now += Duration::from_secs(seconds);
            let burst = sender.send(seconds as usize * 50, 0);
            // The first few reveal the queue; the last ones are live.
            assert!(
                (4..=9).contains(&forwarded(&burst)),
                "{}",
                forwarded(&burst)
            );
            assert_eq!(burst.last(), Some(&Verdict::Forward));
            assert_eq!(forwarded(&sender.send(500, 20)), 500);
        }
    }

    #[test]
    fn a_queue_that_empties_unevenly_is_still_left_out() {
        // The connection returns, falters for 100 ms and then delivers the rest.
        for (seconds, first, rest) in [(8, 50, 340), (8, 0, 390), (3, 0, 140)] {
            let mut sender = Sender::new(MediaKind::Microphone);
            sender.send(200, 20);
            sender.now += Duration::from_secs(seconds);
            forwarded(&sender.send(first, 0));
            forwarded(&sender.send(5, 20));
            let sent = forwarded(&sender.send(rest, 0));
            assert!(sent <= rest / 3, "{sent} of {rest} after {seconds} s");
            assert_eq!(forwarded(&sender.send(200, 20)), 200);
        }
    }

    #[test]
    fn ordinary_unevenness_loses_nothing() {
        let mut sender = Sender::new(MediaKind::Microphone);
        for round in 0..200 {
            // Up to a quarter of a second held back, then delivered together.
            let held = [2, 5, 1, 12, 3][round % 5];
            sender.now += Duration::from_millis(20 * held - 1);
            assert_eq!(forwarded(&sender.send(held as usize, 0)), held as usize);
            sender.now += Duration::from_millis(1);
        }
    }

    #[test]
    fn a_longer_way_or_a_paused_clock_is_not_a_queue() {
        let mut sender = Sender::new(MediaKind::Microphone);
        sender.send(100, 20);
        // Another network: every packet takes 400 ms longer from here on.
        sender.now += Duration::from_millis(400);
        assert_eq!(forwarded(&sender.send(100, 20)), 100);
        // A sender whose timestamps stood still while it was silent.
        sender.now += Duration::from_secs(30);
        assert_eq!(forwarded(&sender.send(30, 20)), 30);
        // Then a short stall: none of this waited for 30 seconds.
        sender.now += Duration::from_millis(100);
        assert_eq!(forwarded(&sender.send(5, 0)), 5);
        assert_eq!(forwarded(&sender.send(100, 20)), 100);
        // Clocks that differ by 200 ppm for an hour, then a small burst.
        for _ in 0..180_000 {
            sender.now += Duration::from_micros(20_004);
            sender.timestamp = sender.timestamp.wrapping_add(FRAME);
            assert_eq!(
                sender.intake.admit(sender.now, sender.timestamp, 80),
                Verdict::Forward
            );
        }
        sender.now += Duration::from_millis(100);
        assert_eq!(forwarded(&sender.send(5, 0)), 5);
    }

    #[test]
    fn a_sender_faster_than_real_time_is_still_refused() {
        // A stuck capture driver: 4.6 times real time.
        for (kind, reason) in [
            (MediaKind::Microphone, Reason::MicrophoneRate),
            (MediaKind::SystemAudio, Reason::MediaRate),
        ] {
            let mut sender = Sender::new(kind);
            sender.send(100, 20);
            assert!(sender.send(230, 4).contains(&Verdict::Refuse(reason)));
        }
        // An endless queue, whatever its timestamps claim.
        let mut sender = Sender::new(MediaKind::Microphone);
        sender.send(100, 20);
        sender.now += Duration::from_secs(3_600);
        assert!(
            sender
                .send(1_100, 0)
                .contains(&Verdict::Refuse(Reason::MicrophoneRate))
        );
        assert_eq!(
            sender.intake.admit(sender.now, sender.timestamp, 1_501),
            Verdict::Refuse(Reason::OversizedPacket)
        );
    }

    #[test]
    fn video_is_only_limited() {
        let mut sender = Sender::new(MediaKind::Camera);
        sender.send(100, 20);
        sender.now += Duration::from_secs(5);
        assert_eq!(forwarded(&sender.send(250, 0)), 250);
    }
}
