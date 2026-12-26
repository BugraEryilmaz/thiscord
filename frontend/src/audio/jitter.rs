//! Bounded 48 kHz/20 ms playout. Timestamps measure media; sequences reject
//! duplicates and packets behind already consumed audio. Clocks are injectable.
use super::{
    frames::sample_duration,
    mixer::FRAME,
    quality::{self, Count},
};
use std::time::{Duration, Instant};
use thiscord_shared::audio::PlayoutSettings;

/// How long a packet may wait, from its arrival. Twice the time a full buffer
/// lasts, so this only ends media that playback cannot reach any more: a full
/// buffer is always limited by its packet count first.
pub(super) fn max_age(settings: &PlayoutSettings) -> Duration {
    sample_duration(usize::from(settings.max_packets) * FRAME * 2)
}

fn milliseconds(ms: f64) -> Duration {
    Duration::from_secs_f64(ms / 1000.0)
}

/// Storage for the largest configurable buffer; `PlayoutSettings::max_packets`
/// decides how much of it is used.
const STORAGE: usize = PlayoutSettings::MAX_PACKETS as usize;
/// Without new media for this long, playback starts over.
const STARVED: Duration = Duration::from_millis(200);
/// One packet, the unit of the settings.
const PACKET_MS: f64 = 20.0;
/// Playback this close to its target is on time.
const BEHIND_MS: f64 = 40.0;
/// A packet this late ends an interruption worth preparing for...
const STALL_MS: f64 = 100.0;
/// ...with this much more than it took.
const STALL_MARGIN_MS: f64 = 50.0;
const PREBUFFER: Duration = Duration::from_millis(60);
const MAX_GAP: u32 = 3 * FRAME as u32;
// Signed RTP ordering is only unambiguous within half the 32-bit timestamp
// range (12.4 hours at 48 kHz). Forget an idle epoch well before that boundary.
const EPOCH_IDLE: Duration = Duration::from_secs(6 * 60 * 60);

pub struct Packet {
    pub sequence: u16,
    pub marker: bool,
    pub no_data: bool,
    pub timestamp: u32,
    pub arrived: Instant,
    pub payload: bytes::Bytes,
}
#[derive(PartialEq)]
pub enum Playout {
    Packet(bytes::Bytes),
    /// Borrow the following packet; its normal decode remains due.
    Fec(bytes::Bytes),
    /// DRED donor remains queued for its normal playout; offset is 48 kHz samples.
    Dred(bytes::Bytes, u32),
    /// Full packets use Opus PLC; fractional holes use exact-length silence.
    Conceal(usize),
}
impl std::fmt::Debug for Playout {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Packet(_) => f.write_str("Packet(<redacted>)"),
            Self::Fec(_) => f.write_str("Fec(<redacted>)"),
            Self::Dred(_, offset) => f.debug_tuple("Dred(<redacted>)").field(offset).finish(),
            Self::Conceal(samples) => f.debug_tuple("Conceal").field(samples).finish(),
        }
    }
}
#[derive(Default, Clone, serde::Serialize)]
pub struct Metrics {
    pub target_ms: f64,
    /// Arrival-to-render estimate, excluding the OS/device buffer.
    pub current_ms: f64,
    pub variation_ms: f64,
    pub packets: usize,
    pub pcm_samples: usize,
    pub late_discards: u64,
    pub duplicates: u64,
    pub capacity_discards: u64,
    pub rebufferings: u64,
    pub discontinuities: u64,
    pub worker_stalls: u64,
    pub worker_queue_discards: u64,
    pub stale_discards: u64,
    pub concealments: u64,
    pub fec_attempts: u64,
    pub red_recovered_frames: u64,
    pub decode_errors: u64,
    pub inactive: bool,
    pub dtx: bool,
    pub silence_gap_samples: u64,
    pub sequence_gaps: u64,
    pub drift_ppm: f64,
    pub correction_ppm: f64,
    /// Media left out to catch up: in pauses, and by playing faster.
    pub skipped_pause_samples: u64,
    pub sped_up_samples: u64,
    /// Guessed sound whose speech arrived later and was still played.
    pub replayed_samples: u64,
    /// Delay kept to bridge another interruption; 0 without one.
    pub stay_behind_ms: f64,
}

pub type Decode = Playout;
pub struct Scheduled {
    pub decode: Playout,
    pub reset: bool,
    pub correction_ppm: f64,
    /// What may be left out of this packet's sound to catch up.
    pub shorten: super::catch_up::Allowance,
}

#[cfg(test)]
#[path = "jitter/tests.rs"]
mod adaptive_tests;
#[cfg(test)]
pub(super) mod legacy;

#[derive(Default)]
struct Counters {
    rejected: u64,
    expired: u64,
    overflow: u64,
    resets: u64,
    concealed_samples: u64,
}
pub struct Jitter {
    /// Worker-local; merged into its window at most once per second.
    pub quality: quality::Batched,
    packets: Vec<Packet>,
    redundant: Vec<(u32, Instant, bytes::Bytes)>,
    cursor: Option<u32>,
    floor: Option<u32>,
    last_sequence: Option<u16>,
    last_accepted: Option<Instant>,
    receive_after: Option<Instant>,
    pub(super) settings: PlayoutSettings,
    /// Delay that bridges the recent interruptions, and how long to keep it.
    stay: Option<(f64, Instant)>,
    /// Where and when guessing started after everything held was played.
    guessed: Option<(u32, Instant)>,
    /// Where silence started that was not received, only passed by the clock.
    silent: Option<u32>,
    /// Playing faster, until few enough packets wait.
    fast: bool,
    /// When a packet was last taken for decoding.
    decoded: Option<Instant>,
    callback_samples: usize,
    callback_due: bool,
    first: Option<Instant>,
    play_at: Option<Instant>,
    playing: bool,
    missing: u32,
    reset_pending: bool,
    counters: Counters,
    adaptive: bool,
    pub(super) deep_redundancy: bool,
    dtx: bool,
    last_data: Option<u32>,
    latest: Option<(u32, Instant)>,
    last_tick: Option<Instant>,
    last_service: Option<Instant>,
    last_raise: Option<Instant>,
    last_rebuffer: Option<Instant>,
    late_at_rebuffer: u64,
    filtered_error: f64,
    reset_rate: bool,
    seen: [Option<(u16, u32)>; 32],
    seen_index: usize,
    metrics: Metrics,
}
impl Default for Jitter {
    fn default() -> Self {
        Self {
            quality: Default::default(),
            packets: Vec::with_capacity(STORAGE),
            redundant: Vec::with_capacity(STORAGE * 2),
            cursor: None,
            floor: None,
            last_sequence: None,
            last_accepted: None,
            receive_after: None,
            settings: Default::default(),
            stay: None,
            guessed: None,
            silent: None,
            fast: false,
            decoded: None,
            callback_samples: 0,
            callback_due: true,
            first: None,
            play_at: None,
            playing: false,
            missing: 0,
            reset_pending: false,
            counters: Default::default(),
            adaptive: false,
            deep_redundancy: false,
            dtx: false,
            last_data: None,
            latest: None,
            last_tick: None,
            last_service: None,
            last_raise: None,
            last_rebuffer: None,
            late_at_rebuffer: 0,
            filtered_error: 0.0,
            reset_rate: true,
            seen: [None; 32],
            seen_index: 0,
            metrics: Metrics {
                target_ms: 40.0,
                inactive: true,
                ..Default::default()
            },
        }
    }
}
impl Jitter {
    pub(super) fn new(settings: PlayoutSettings) -> Self {
        Self {
            settings,
            ..Default::default()
        }
    }
    pub(super) fn set_settings(&mut self, settings: PlayoutSettings) {
        let minimum = self.minimum_target_ms();
        self.settings = settings;
        if self.minimum_target_ms() != minimum {
            self.metrics.target_ms = self.minimum_target_ms();
        }
    }
    pub(super) fn set_deep_redundancy(&mut self, enabled: bool) {
        self.deep_redundancy = enabled;
        self.metrics.target_ms = self.minimum_target_ms();
    }
    pub fn push(
        &mut self,
        sequence: u16,
        timestamp: u32,
        payload: bytes::Bytes,
        received: Instant,
        now: Instant,
    ) -> bool {
        self.quality.add(Count::ReceivedPackets, 1);
        if now.saturating_duration_since(received) >= max_age(&self.settings)
            || self.receive_after.is_some_and(|after| received < after)
        {
            self.counters.expired += 1;
            self.metrics.worker_queue_discards += 1;
            self.quality.add(Count::ResyncDiscardedPackets, 1);
            return false;
        }
        if !payload.is_empty() && payload.len() <= 1500 {
            if self
                .last_accepted
                .is_some_and(|at| received.saturating_duration_since(at) >= EPOCH_IDLE)
            {
                self.quality
                    .add(Count::ResyncDiscardedPackets, self.packets.len() as u64);
                self.discard();
                self.floor = None;
                self.last_sequence = None;
                self.seen.fill(None);
                self.seen_index = 0;
                self.receive_after = Some(received);
                self.metrics.variation_ms = 0.0;
                self.metrics.target_ms = self.minimum_target_ms();
                self.last_raise = None;
                self.stay = None;
                self.reset_pending = true; // Decoder/ring flush still needs acknowledgement.
            }
            self.observe(sequence, timestamp, received);
        }
        let reopened = !payload.is_empty()
            && payload.len() <= 1500
            && self.reopen(sequence, timestamp, received);
        if payload.is_empty()
            || payload.len() > 1500
            || self
                .floor
                .is_some_and(|floor| (timestamp.wrapping_sub(floor) as i32) < 0)
            || self.last_sequence.is_some_and(|last| {
                sequence.wrapping_sub(last) as i16 <= 0
                    && !self
                        .floor
                        .is_some_and(|floor| timestamp.wrapping_sub(floor) as i32 > self.window())
            })
            || self.packets.iter().any(|p| {
                let seq = sequence.wrapping_sub(p.sequence) as i16;
                let time = timestamp.wrapping_sub(p.timestamp) as i32;
                seq == 0
                    || time.unsigned_abs() < FRAME as u32
                    || i32::from(seq.signum()) != time.signum()
            })
        {
            self.counters.rejected += 1;
            if payload.is_empty() || payload.len() > 1500 {
                self.quality.add(Count::InvalidPackets, 1);
            }
            if self
                .floor
                .is_some_and(|floor| (timestamp.wrapping_sub(floor) as i32) < 0)
            {
                self.metrics.late_discards += 1;
                self.quality.add(Count::LatePackets, 1);
            }
            return false;
        }
        if self.dtx && self.packets.is_empty() {
            // An explicit Opus no-data frame established intentional silence.
            // Sparse CN updates and resumed speech get the current adaptive
            // delay without PLC, rate integration, or a recovery/flush cycle.
            if let Some(cursor) = self.cursor
                && (timestamp.wrapping_sub(cursor) as i32) >= 0
            {
                let gap = timestamp.wrapping_sub(cursor);
                self.metrics.silence_gap_samples += u64::from(gap);
                self.cursor = Some(timestamp);
                self.first = Some(received);
                // On time it is due after the target delay, which also follows the
                // sender's clock. Further behind, the pause may have to last longer.
                let due = received + milliseconds(self.target_ms());
                self.play_at = self
                    .play_at
                    .map(|at| at + sample_duration(gap as usize))
                    .filter(|at| at.saturating_duration_since(due) > milliseconds(BEHIND_MS))
                    .map_or(due, |at| at.min(received + self.delay()))
                    .into();
                self.playing = false;
            }
        }
        if self.playing && !self.dtx && self.packets.is_empty() && self.missing >= MAX_GAP {
            // Playback ran dry. It resumes with enough media in hand, instead of
            // starting on the first packet and stopping again.
            self.playing = false;
            self.first = Some(received);
            self.play_at = Some(received + self.prebuffer());
            // A gap before this packet is counted when playback moves past it.
            self.metrics.rebufferings += u64::from(self.cursor == Some(timestamp));
        }
        if reopened {
            self.missing = 0;
        }
        if let Some(cursor) = self.cursor {
            let distance = timestamp.wrapping_sub(cursor) as i32;
            if distance < 0 {
                // Reordering can move the anchor only before playout. What was
                // played before is behind the floor and rejected above.
                if self.playing || distance < -self.window() {
                    self.counters.rejected += 1;
                    self.quality.add(Count::LatePackets, 1);
                    return false;
                }
                self.cursor = Some(timestamp);
                self.play_at = self
                    .play_at
                    .and_then(|at| at.checked_sub(sample_duration((-distance) as usize)));
            }
        } else {
            self.cursor = Some(timestamp);
            self.first = Some(received);
            self.play_at = Some(received + self.prebuffer());
        }
        let mut dropped = false;
        while self.packets.len() >= usize::from(self.settings.max_packets) {
            // Full: the oldest packet goes, and playback continues with the next.
            let cursor = self.cursor.unwrap();
            let oldest = self
                .packets
                .iter()
                .enumerate()
                .min_by_key(|(_, p)| p.timestamp.wrapping_sub(cursor) as i32)
                .unwrap()
                .0;
            if timestamp.wrapping_sub(self.packets[oldest].timestamp) as i32 <= 0 {
                self.counters.overflow += 1;
                self.quality.add(Count::JitterOverflowPackets, 1);
                return false;
            }
            self.packets.swap_remove(oldest);
            self.counters.overflow += 1;
            self.quality.add(Count::JitterOverflowPackets, 1);
            dropped = true;
        }
        self.packets.push(Packet {
            sequence,
            marker: false,
            no_data: false,
            timestamp,
            arrived: received,
            payload,
        });
        self.last_accepted = Some(self.last_accepted.map_or(received, |at| at.max(received)));
        if dropped {
            self.start_at_oldest();
        }
        self.credit();
        true
    }

    /// Media can pass without having been heard: while a silence lasted longer than
    /// it was, or while a guess stood in for it if that does not count as heard.
    /// What was late, not lost, is then still played. A packet may be as late as the
    /// buffer lasts, and nothing newer may have been played.
    fn reopen(&mut self, sequence: u16, timestamp: u32, received: Instant) -> bool {
        let Some(floor) = self.floor else {
            return false;
        };
        let late = floor.wrapping_sub(timestamp) as i32;
        let after = |from: Option<u32>| {
            late > 0 && from.is_some_and(|from| timestamp.wrapping_sub(from) as i32 >= 0)
        };
        let guess = self.settings.replay_guessed
            && self.guessed.is_some_and(|(from, at)| {
                after(Some(from))
                    && received.saturating_duration_since(at) < max_age(&self.settings)
            });
        let silence = after(self.silent) && late <= self.window();
        if !(guess || silence)
            || self
                .last_sequence
                .is_some_and(|last| sequence.wrapping_sub(last) as i16 <= 0)
        {
            return false;
        }
        if guess {
            self.metrics.replayed_samples += late as u64;
        }
        self.floor = Some(timestamp);
        self.cursor = self.cursor.and(self.floor);
        true
    }
    fn window(&self) -> i32 {
        i32::from(self.settings.max_packets) * FRAME as i32
    }
    /// Continue with the oldest packet still held.
    fn start_at_oldest(&mut self) {
        let Some(cursor) = self.cursor else { return };
        let Some(oldest) = self
            .packets
            .iter()
            .min_by_key(|p| p.timestamp.wrapping_sub(cursor) as i32)
        else {
            return;
        };
        self.last_sequence = Some(oldest.sequence.wrapping_sub(1));
        self.cursor = Some(oldest.timestamp);
        self.floor = self.cursor;
        self.missing = 0;
        self.guessed = None;
        self.silent = None;
        self.redundant
            .retain(|(ts, _, _)| ts.wrapping_sub(oldest.timestamp) as i32 >= 0);
    }
    /// Media already held counts towards the delay that playback waits for: with
    /// enough of it playback starts at once, otherwise it waits for the rest only.
    /// Gaps are not media, so held packets are counted as well as their timestamps.
    fn credit(&mut self) {
        if self.playing {
            return;
        }
        let Some(cursor) = self.cursor else { return };
        let Some(newest) = self
            .packets
            .iter()
            .max_by_key(|p| p.timestamp.wrapping_sub(cursor) as i32)
        else {
            return;
        };
        let held = (newest.timestamp.wrapping_sub(cursor) as i32)
            .clamp(0, (self.packets.len() as i32 - 1) * FRAME as i32);
        let due = (newest.arrived + self.delay()).checked_sub(sample_duration(held as usize));
        if let Some(due) = due {
            self.play_at = self.play_at.map(|at| at.min(due));
        }
    }

    /// Primary admission establishes the epoch/watermark. Recovery cannot move
    /// that anchor, revive expired speech, or manufacture RTP sequence numbers.
    pub fn redundant(&mut self, timestamp: u32, arrived: Instant, payload: bytes::Bytes) {
        if self.cursor.is_some_and(|cursor| {
            let distance = timestamp.wrapping_sub(cursor) as i32;
            (0..self.window()).contains(&distance)
        }) && !self.redundant.iter().any(|(ts, _, _)| *ts == timestamp)
            && self.redundant.len() < usize::from(self.settings.max_packets) * 2
            && thiscord_shared::rtp_red::repeatable(&payload)
        {
            self.redundant.push((timestamp, arrived, payload));
        }
    }

    /// Call even when PCM is full. True requires a decoder and callback-ring
    /// reset before pop: a stalled output must not retain old decoded speech.
    pub fn maintain(&mut self, now: Instant) -> bool {
        let max_age = max_age(&self.settings);
        self.redundant
            .retain(|(_, arrived, _)| now.saturating_duration_since(*arrived) < max_age);
        let before = self.packets.len();
        self.packets
            .retain(|p| now.saturating_duration_since(p.arrived) < max_age);
        self.counters.expired += (before - self.packets.len()) as u64;
        self.quality.add(
            Count::ResyncDiscardedPackets,
            (before - self.packets.len()) as u64,
        );
        // Rendered silence still consumes media time. Move the watermark in
        // whole 20 ms slots so a delayed pre-resumption packet cannot replay
        // after seconds of silence. Periodic updates reanchor clock drift.
        if self.dtx
            && self.playing
            && self.packets.is_empty()
            && self.metrics.pcm_samples == 0
            && let Some(at) = self.play_at
        {
            let slots = now.saturating_duration_since(at).as_millis() / 20;
            let samples = (slots * FRAME as u128).min(i32::MAX as u128) as usize;
            if samples > 0 {
                self.metrics.silence_gap_samples += samples as u64;
                self.silent = self.silent.or(self.cursor);
                self.advance(samples);
            }
        }
        let far = !self.dtx
            && self.cursor.is_some_and(|cursor| {
                self.packets
                    .iter()
                    .map(|p| p.timestamp.wrapping_sub(cursor) as i32)
                    .min()
                    .is_some_and(|gap| gap > MAX_GAP as i32 || (gap > 0 && self.missing >= MAX_GAP))
            });
        // The fixed anchor cannot detect lag during rate-corrected playback:
        // sender/output drift deliberately moves it relative to wall time.
        // Either everything held has been played and nothing follows, or the
        // output stopped taking PCM, which has become old. Packets that wait
        // behind a deep buffer are neither: they are still to be played.
        let since = |at: Instant| now.saturating_duration_since(at) >= STARVED;
        let lagging = (!self.dtx || self.metrics.pcm_samples > 0)
            && self.playing
            && self.decoded.is_some_and(since)
            && if self.packets.is_empty() {
                self.latest.is_some_and(|(_, at)| since(at))
            } else {
                self.metrics.pcm_samples > 0
            };
        // Decoded PCM is still good when only the media after it jumps ahead.
        let flush = self.reset_pending || before != self.packets.len() || lagging;
        if !flush && !far {
            return false;
        }
        self.counters.resets += 1;
        self.metrics.rebufferings += 1;
        self.metrics.discontinuities += 1;
        self.reset_rate = true;
        self.filtered_error = 0.0;
        self.metrics.correction_ppm = 0.0;
        self.metrics.drift_ppm = 0.0;
        self.reset_pending = false;
        self.playing = false;
        self.missing = 0;
        self.fast = false;
        if self.cursor.is_some() && !self.packets.is_empty() {
            // Everything held is still to be played.
            self.start_at_oldest();
            self.first = Some(now);
            self.play_at = Some(now + self.prebuffer());
            self.credit();
        } else {
            self.redundant.clear();
            self.cursor = None;
            self.first = None;
            self.play_at = None;
        }
        flush
    }
    pub fn pop(&mut self, conceal_missing: bool, now: Instant) -> Option<Playout> {
        let cursor = self.cursor?;
        if !self.playing {
            if (self.adaptive && now < self.play_at?)
                || (!self.adaptive
                    && self.packets.len() < 3
                    && now.saturating_duration_since(self.first?) < PREBUFFER)
            {
                return None;
            }
            self.playing = true;
            // Held media can be due earlier than it could play. The timeline of
            // later pauses starts from when it does.
            self.play_at = self.play_at.map(|at| at.max(now));
        }
        if let Some(index) = self.packets.iter().position(|p| p.timestamp == cursor) {
            let packet = self.packets.swap_remove(index);
            self.decoded = Some(now);
            if packet.no_data {
                self.dtx = true;
                self.last_data = None;
                self.filtered_error = 0.0;
                self.metrics.correction_ppm = 0.0;
            } else {
                // A lost talkspurt marker must not leave speech in silence mode.
                if packet.marker
                    || self
                        .last_data
                        .is_some_and(|ts| packet.timestamp.wrapping_sub(ts) == FRAME as u32)
                {
                    self.dtx = false;
                }
                self.last_data = Some(packet.timestamp);
            }
            if let Some(last) = self.last_sequence {
                let gaps = (packet.sequence.wrapping_sub(last) as i16)
                    .saturating_sub(1)
                    .max(0) as u64;
                self.metrics.sequence_gaps += gaps;
                self.quality.add(Count::SequenceGapPackets, gaps);
            }
            self.last_sequence = Some(packet.sequence);
            self.missing = 0;
            self.guessed = None;
            self.silent = None;
            self.advance(FRAME);
            return Some(Playout::Packet(packet.payload));
        }
        // RED has timestamp identity only. Never advance sequence/marker state
        // from a recovered block or count it as another received RTP packet.
        if let Some(index) = self.redundant.iter().position(|(ts, _, _)| *ts == cursor) {
            let (_, _, payload) = self.redundant.swap_remove(index);
            self.metrics.red_recovered_frames += 1;
            if self
                .last_data
                .is_some_and(|ts| cursor.wrapping_sub(ts) == FRAME as u32)
            {
                self.dtx = false;
            }
            self.last_data = Some(cursor);
            self.missing = 0;
            self.guessed = None;
            self.silent = None;
            self.advance(FRAME);
            return Some(Playout::Packet(payload));
        }
        if self.dtx {
            // The next CN/talkspurt may already be queued when the silence cue
            // is decoded (batched delivery). Keep its media gap on the render
            // clock instead of waiting for packet expiry or compressing time.
            if let Some(gap) = self
                .packets
                .iter()
                .map(|p| p.timestamp.wrapping_sub(cursor))
                .min()
            {
                self.metrics.silence_gap_samples += u64::from(gap);
                self.silent = self.silent.or(self.cursor);
                self.advance(gap as usize);
                self.playing = false;
                self.skip_pause(now);
            }
            return None;
        }
        if !conceal_missing || self.missing >= MAX_GAP {
            return None;
        }
        let gap = self
            .packets
            .iter()
            .map(|p| p.timestamp.wrapping_sub(cursor))
            .min()
            .unwrap_or(FRAME as u32)
            .min(FRAME as u32)
            .min(MAX_GAP - self.missing);
        // FEC describes the preceding encoded 20 ms interval. Require both an
        // exact media successor and a sequence hole: consecutive sequences with
        // a timestamp gap can be capture discontinuities, with no such interval.
        let fec = (gap == FRAME as u32)
            .then(|| {
                self.packets
                    .iter()
                    .find(|p| {
                        !p.marker
                            && !p.no_data
                            && p.timestamp == cursor.wrapping_add(FRAME as u32)
                            && self
                                .last_sequence
                                .is_some_and(|last| p.sequence.wrapping_sub(last) as i16 > 1)
                    })
                    .map(|p| p.payload.clone())
            })
            .flatten();
        let dred = (self.deep_redundancy && gap == FRAME as u32)
            .then(|| super::dred::donor(&self.packets, cursor, self.last_sequence, self.missing))
            .flatten();
        if dred.is_some() || fec.as_deref().is_some_and(super::codec::carries_fec) {
            // Real sound again: what was guessed before it is over.
            self.guessed = None;
        } else if self.missing == 0 {
            self.guessed = self.packets.is_empty().then_some((cursor, now));
        }
        self.missing += gap;
        self.counters.concealed_samples += u64::from(gap);
        self.advance(gap as usize);
        Some(if let Some((packet, offset)) = dred {
            Playout::Dred(packet, offset)
        } else {
            fec.map_or(Playout::Conceal(gap as usize), Playout::Fec)
        })
    }
    /// A known pause lasts until its media is due. Behind, it ends early; it may
    /// not hold media back for longer than the buffer lasts in any case.
    fn skip_pause(&mut self, now: Instant) {
        let (Some(cursor), Some(at)) = (self.cursor, self.play_at) else {
            return;
        };
        let Some(newest) = self
            .packets
            .iter()
            .max_by_key(|p| p.timestamp.wrapping_sub(cursor) as i32)
        else {
            return;
        };
        let ahead = sample_duration(newest.timestamp.wrapping_sub(cursor) as usize);
        let due = (newest.arrived + self.delay())
            .checked_sub(ahead)
            .map_or(now, |due| due.max(now));
        if due < at {
            self.metrics.skipped_pause_samples +=
                ((at - due.max(now)).as_secs_f64() * 48_000.0) as u64;
            self.play_at = Some(due);
        }
    }
    /// How far behind the newest packet playback may start: the target. A pause may
    /// leave it later by what does not have to be caught up with yet, or if pauses
    /// are not skipped, by all the buffer has room for.
    fn delay(&self) -> Duration {
        if !self.dtx {
            return self.prebuffer();
        }
        let target = self.target_ms();
        let above = self.skip_above_ms();
        milliseconds(if !self.settings.skip_pauses {
            target.max(f64::from(self.window() - 2 * FRAME as i32) / 48.0)
        } else if above > BEHIND_MS {
            target + above
        } else {
            target
        })
    }
    fn skip_above_ms(&self) -> f64 {
        f64::from(self.settings.skip_pauses_above) * PACKET_MS
    }
    /// Delay kept on purpose after an interruption, while it is remembered.
    fn stay_ms(&self) -> f64 {
        let room = self.settings.max_packets - PlayoutSettings::SPARE_PACKETS;
        let limit = f64::from(self.settings.stay_behind_packets.min(room)) * PACKET_MS;
        self.stay
            .filter(|(_, until)| {
                self.settings.stay_behind && self.last_accepted.is_some_and(|at| at < *until)
            })
            .map_or(0.0, |(ms, _)| ms.min(limit))
    }
    /// The adaptive target, or enough to bridge another interruption.
    fn target_ms(&self) -> f64 {
        self.metrics.target_ms.max(self.stay_ms())
    }
    /// Delay of the newest packet beyond the target, in milliseconds.
    fn behind_ms(&self, now: Instant, pcm_samples: usize) -> f64 {
        let (Some(cursor), Some((latest, arrived))) = (self.cursor, self.latest) else {
            return 0.0;
        };
        now.saturating_duration_since(arrived).as_secs_f64() * 1000.0
            + f64::from(latest.wrapping_sub(cursor) as i32) / 48.0
            + pcm_samples as f64 / 48.0
            - self.target_ms()
    }
    /// Pauses first; faster only while many packets wait.
    fn allowance(&mut self, now: Instant, pcm_samples: usize) -> super::catch_up::Allowance {
        let behind = self.behind_ms(now, pcm_samples);
        let waiting = self.packets.len();
        if waiting > usize::from(self.settings.speed_up_above) {
            self.fast = true;
        }
        if waiting <= usize::from(self.settings.speed_up_until) || behind <= BEHIND_MS / 2.0 {
            self.fast = false;
        }
        let above = self.skip_above_ms();
        super::catch_up::Allowance {
            pause: if self.settings.skip_pauses && behind > above {
                ((behind - above / 2.0) * 48.0) as usize
            } else {
                0
            },
            speed: if self.fast {
                f32::from(self.settings.speed_percent) / 100.0
            } else {
                1.0
            },
        }
    }
    /// The worker left this much out of a packet's sound.
    pub(super) fn shortened(&mut self, by: super::catch_up::Removed) {
        self.metrics.skipped_pause_samples += by.pause as u64;
        self.metrics.sped_up_samples += by.speed as u64;
        // The media after it is due earlier.
        self.play_at = self
            .play_at
            .and_then(|at| at.checked_sub(sample_duration(by.pause + by.speed)));
    }
    fn advance(&mut self, samples: usize) {
        self.cursor = self.cursor.map(|v| v.wrapping_add(samples as u32));
        self.floor = self.cursor;
        self.redundant
            .retain(|(ts, _, _)| ts.wrapping_sub(self.cursor.unwrap()) as i32 >= 0);
        self.play_at = self.play_at.map(|at| at + sample_duration(samples));
        self.packets
            .retain(|p| p.timestamp.wrapping_sub(self.cursor.unwrap()) as i32 >= 0);
    }
    /// Deafen/device changes keep sequence/media watermarks, unlike a new source.
    pub fn discard(&mut self) {
        if let Some(cursor) = self.cursor
            && let Some(latest) = self
                .packets
                .iter()
                .max_by_key(|p| p.timestamp.wrapping_sub(cursor) as i32)
        {
            self.floor = Some(latest.timestamp.wrapping_add(FRAME as u32));
            self.last_sequence = Some(latest.sequence);
        }
        self.packets.clear();
        self.redundant.clear();
        self.dtx = false;
        self.last_data = None;
        self.cursor = None;
        self.first = None;
        self.play_at = None;
        self.playing = false;
        self.missing = 0;
        self.guessed = None;
        self.silent = None;
        self.reset_pending = false;
        self.latest = None;
        self.fast = false;
        self.decoded = None;
        self.last_tick = None;
        self.last_service = None;
        self.reset_rate = true;
        self.filtered_error = 0.0;
        self.metrics.drift_ppm = 0.0;
        self.metrics.correction_ppm = 0.0;
    }
    pub fn diagnostics(&self) -> serde_json::Value {
        serde_json::json!({"rejected":self.counters.rejected,"expired":self.counters.expired,
            "overflow":self.counters.overflow,"resets":self.counters.resets,
            "concealed_samples":self.counters.concealed_samples})
    }

    fn prebuffer(&self) -> Duration {
        milliseconds(self.metrics.target_ms)
    }
    fn minimum_target_ms(&self) -> f64 {
        ((super::mixer::refill_limit(self.callback_samples) + 480) as f64 / 48.0)
            .max(if self.deep_redundancy {
                super::dred::TARGET_MS
            } else {
                40.0
            })
            .max(f64::from(self.settings.min_packets) * PACKET_MS)
    }
    pub(super) fn output_callback(&mut self, samples: usize, due: bool) {
        self.callback_samples = samples.min(super::mixer::CAPACITY);
        self.callback_due = due;
        let target = self.metrics.target_ms.max(self.minimum_target_ms());
        if target > self.metrics.target_ms && !self.playing {
            self.play_at = self
                .play_at
                .map(|at| at + Duration::from_secs_f64((target - self.metrics.target_ms) / 1000.0));
        }
        self.metrics.target_ms = target;
    }
    pub(super) fn refill_budget(&self) -> usize {
        // At most six normal frames for the largest supported callback; small
        // callbacks retain the original two-decision bound. A shortened pause
        // leaves less of each frame, so catching up may take more of them.
        let behind = self.skip_above_ms().min(BEHIND_MS);
        let frame = if self.metrics.current_ms > self.target_ms() + behind {
            super::catch_up::MIN_OUTPUT
        } else {
            955
        };
        (super::mixer::refill_limit(self.callback_samples) / frame + 1).clamp(2, 8)
    }
    pub fn packet_flags(&mut self, timestamp: u32, marker: bool, no_data: bool) {
        if let Some(packet) = self.packets.iter_mut().find(|p| p.timestamp == timestamp) {
            packet.marker |= marker;
            packet.no_data |= no_data;
        }
    }
    pub fn push_packet(&mut self, packet: Packet, now: Instant) {
        if self.push(
            packet.sequence,
            packet.timestamp,
            packet.payload,
            packet.arrived,
            now,
        ) {
            self.packet_flags(packet.timestamp, packet.marker, packet.no_data);
        }
    }
    fn observe(&mut self, sequence: u16, timestamp: u32, arrived: Instant) {
        let identity = (sequence, timestamp);
        if self.seen.contains(&Some(identity)) {
            self.metrics.duplicates += 1;
            self.quality.add(Count::DuplicatePackets, 1);
            return;
        }
        self.seen[self.seen_index] = Some(identity);
        self.seen_index = (self.seen_index + 1) % self.seen.len();
        if let Some((ts, at)) = self.latest {
            let media = timestamp.wrapping_sub(ts) as i32;
            if media < 0 {
                self.quality.add(Count::ReorderedPackets, 1);
            }
            let elapsed = arrived.saturating_duration_since(at).as_secs_f64();
            let late = elapsed * 1000.0 - f64::from(media) / 48.0;
            if media > 0 && media <= 48000 && (STALL_MS..1000.0).contains(&late) {
                let minutes = u64::from(self.settings.stay_behind_minutes);
                self.stay = Some((
                    self.stay_ms().max(late + STALL_MARGIN_MS),
                    arrived + Duration::from_secs(minutes * 60),
                ));
            }
            if arrived >= at && media.unsigned_abs() <= 48000 && elapsed <= 1.0 {
                let variation = late.abs().min(120.0);
                self.metrics.variation_ms += (variation - self.metrics.variation_ms) / 16.0;
                let minimum = self.minimum_target_ms();
                let wanted =
                    (minimum + 4.0 * self.metrics.variation_ms).clamp(minimum, minimum.max(120.0));
                if wanted > self.metrics.target_ms + 5.0 {
                    self.metrics.target_ms = wanted;
                    self.last_raise = Some(arrived);
                } else if media > 0
                    && wanted < self.metrics.target_ms - 5.0
                    && self
                        .last_raise
                        .is_none_or(|t| arrived.saturating_duration_since(t).as_secs() >= 5)
                {
                    self.metrics.target_ms = (self.metrics.target_ms - elapsed).max(minimum);
                }
            }
            if media > 0 {
                self.latest = Some((timestamp, arrived));
            }
        } else {
            self.latest = Some((timestamp, arrived));
        }
    }
    /// Maintenance runs even with a full ring. The caller must flush and await
    /// callback acknowledgement before scheduling PCM after a hard reset.
    pub fn prepare(&mut self, now: Instant) -> bool {
        self.adaptive = true;
        if self
            .last_service
            .replace(now)
            .is_some_and(|at| now.saturating_duration_since(at) > Duration::from_millis(100))
            && self.playing
        {
            // What arrived meanwhile keeps its arrival time and is played next.
            self.metrics.worker_stalls += 1;
        }
        self.maintain(now)
    }
    /// Buffered-media evidence only: empty tails and explicit DTX are not starvation.
    pub fn pending_media(&self) -> bool {
        self.playing && !self.dtx && !self.packets.is_empty()
    }
    fn inactive(&self) -> bool {
        self.cursor.is_none()
            || (self.packets.is_empty() && self.missing >= MAX_GAP)
            || (self.dtx
                && self
                    .latest
                    .zip(self.last_service)
                    .is_some_and(|((_, arrived), now)| {
                        now.saturating_duration_since(arrived) >= Duration::from_secs(1)
                    }))
    }
    /// `metrics().dtx || metrics().inactive`, without building the report;
    /// read on every playback refill.
    pub fn quiet(&self) -> bool {
        self.dtx || self.inactive()
    }
    pub fn sequence_gaps(&self) -> u64 {
        self.metrics.sequence_gaps
    }
    pub fn metrics(&self) -> Metrics {
        Metrics {
            packets: self.packets.len(),
            capacity_discards: self.counters.overflow,
            stale_discards: self
                .counters
                .expired
                .saturating_sub(self.metrics.worker_queue_discards),
            dtx: self.dtx,
            inactive: self.inactive(),
            stay_behind_ms: self.stay_ms(),
            ..self.metrics.clone()
        }
    }
    pub fn decode_failed(&mut self) {
        self.metrics.decode_errors += 1;
    }
    #[cfg(test)]
    fn tick(&mut self, now: Instant, pcm_samples: usize) -> Option<Scheduled> {
        self.prepare(now);
        self.poll(now, pcm_samples)
    }
    /// The worker must call prepare once before its bounded decode loop and
    /// honor the flush acknowledgement. Never perform a hidden hard reset here.
    pub fn poll(&mut self, now: Instant, pcm_samples: usize) -> Option<Scheduled> {
        self.metrics.pcm_samples = pcm_samples;
        let elapsed = self
            .last_tick
            .replace(now)
            .map(|at| now.saturating_duration_since(at))
            .unwrap_or_default();
        let timestamp = self.cursor?;
        if !self.playing && (now < self.play_at? || pcm_samples != 0) {
            return None;
        }
        if let Some((latest, arrived)) = self.latest.filter(|_| !self.dtx) {
            let age = now.saturating_duration_since(arrived).as_secs_f64() * 1000.0;
            self.metrics.current_ms = age
                + f64::from(latest.wrapping_sub(timestamp) as i32) / 48.0
                + pcm_samples as f64 / 48.0;
            let deficit = self.metrics.target_ms - self.metrics.current_ms;
            if deficit > 20.0
                && self.metrics.variation_ms > 5.0
                && self.metrics.late_discards > self.late_at_rebuffer
                && self
                    .last_rebuffer
                    .is_none_or(|t| now.saturating_duration_since(t).as_secs() >= 5)
            {
                // A sudden path change needs tolerance now, not after tens of
                // seconds of gentle rate correction. Drain existing PCM, then
                // insert one explicit bounded rebuffer interval. Never cut PCM.
                self.playing = false;
                self.play_at = Some(
                    now + Duration::from_secs_f64(
                        (deficit.min(80.0) + pcm_samples as f64 / 48.0) / 1000.0,
                    ),
                );
                self.last_rebuffer = Some(now);
                self.late_at_rebuffer = self.metrics.late_discards;
                self.metrics.rebufferings += 1;
                self.filtered_error = 0.0;
                self.metrics.correction_ppm = 0.0;
                return None;
            }
            if elapsed <= Duration::from_millis(100) && age < 200.0 && self.missing == 0 {
                let dt = elapsed.as_secs_f64();
                let error = self.metrics.current_ms - self.target_ms();
                self.filtered_error += dt / (5.0 + dt) * (error - self.filtered_error);
                // Slow integral learns sender/output clock skew. Fast delay
                // changes remain the proportional term, not the drift estimate.
                if self.metrics.variation_ms < 5.0
                    && error.abs() < 10.0
                    && self
                        .last_raise
                        .is_none_or(|at| now.saturating_duration_since(at).as_secs() >= 10)
                {
                    self.metrics.drift_ppm = (self.metrics.drift_ppm
                        + self.filtered_error * dt * 5.0)
                        .clamp(-1000.0, 1000.0);
                }
                let wanted =
                    (self.metrics.drift_ppm + self.filtered_error * 100.0).clamp(-5000.0, 5000.0);
                self.metrics.correction_ppm +=
                    (wanted - self.metrics.correction_ppm).clamp(-1000.0 * dt, 1000.0 * dt);
            }
        }

        if pcm_samples > super::mixer::refill_limit(self.callback_samples) {
            return None;
        }
        let deadline = if self.callback_due {
            self.callback_samples
                .saturating_sub(1)
                .clamp(240, super::mixer::refill_limit(self.callback_samples))
        } else {
            240
        };
        let shorten = self.allowance(now, pcm_samples);
        let decode = self.pop(pcm_samples <= deadline, now)?;
        match &decode {
            Playout::Fec(_) => {
                self.metrics.fec_attempts += 1;
                self.metrics.concealments += 1;
            }
            Playout::Conceal(_) | Playout::Dred(..) => self.metrics.concealments += 1,
            Playout::Packet(_) => {}
        }
        Some(Scheduled {
            decode,
            reset: std::mem::take(&mut self.reset_rate),
            correction_ppm: self.metrics.correction_ppm,
            shorten,
        })
    }

    pub(super) fn reject(&mut self) {
        self.counters.rejected += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn push(j: &mut Jitter, seq: u16, ts: u32, now: Instant) {
        j.push(seq, ts, bytes::Bytes::from(seq.to_string()), now, now);
    }
    fn packet(j: &mut Jitter, seq: u16, now: Instant) {
        assert!(!j.maintain(now));
        match j.pop(true, now) {
            Some(Playout::Packet(bytes)) => assert_eq!(bytes, seq.to_string()),
            _ => panic!("expected real packet {seq}"),
        }
    }
    fn conceal(j: &mut Jitter, samples: usize, now: Instant) {
        assert!(!j.maintain(now));
        assert!(matches!(j.pop(true, now), Some(Playout::Conceal(n)) if n == samples));
    }

    #[test]
    fn reordering_duplicates_and_independent_wrap_do_not_rewind_playout() {
        let now = Instant::now();
        let start = u32::MAX - 479;
        let mut j = Jitter::default();
        for (seq, offset) in [(u16::MAX, 960), (0, 1920), (65534, 0), (65535, 960)] {
            push(&mut j, seq, start.wrapping_add(offset), now);
        }
        for seq in [65534, 65535, 0] {
            packet(&mut j, seq, now);
        }
        push(&mut j, 65535, start.wrapping_add(960), now);
        assert!(j.packets.is_empty());
        assert_eq!(j.counters.rejected, 2);
        assert_eq!(j.cursor, Some(start.wrapping_add(2880)));
    }

    #[test]
    fn sender_drops_have_media_holes_without_sequence_holes() {
        let now = Instant::now();
        let mut j = Jitter::default();
        for (seq, ts) in [(0, 0), (1, 1920), (2, 4800)] {
            push(&mut j, seq, ts, now);
        }
        packet(&mut j, 0, now);
        assert!(j.pop(false, now).is_none());
        conceal(&mut j, 960, now);
        packet(&mut j, 1, now);
        conceal(&mut j, 960, now);
        conceal(&mut j, 960, now);
        packet(&mut j, 2, now);
        assert_eq!(j.counters.concealed_samples, 2880);
    }

    #[test]
    fn partial_capture_holes_preserve_exact_sample_count() {
        let now = Instant::now();
        let mut j = Jitter::default();
        for (seq, ts) in [(0, 0), (1, 1097), (2, 2057)] {
            push(&mut j, seq, ts, now);
        }
        packet(&mut j, 0, now);
        conceal(&mut j, 137, now);
        packet(&mut j, 1, now);
        packet(&mut j, 2, now);
        assert_eq!(j.cursor, Some(3017));
    }

    #[test]
    fn fec_waits_for_deadline_and_borrows_successor_once_across_both_wraps() {
        let now = Instant::now();
        let mut j = Jitter::default();
        let start = u32::MAX - 479;
        for (seq, offset) in [(65534, 0), (0, 1920), (1, 2880)] {
            push(&mut j, seq, start.wrapping_add(offset), now);
        }
        packet(&mut j, 65534, now);
        for _ in 0..5 {
            assert!(j.pop(false, now).is_none());
        }
        assert_eq!(
            j.pop(true, now),
            Some(Playout::Fec(bytes::Bytes::from_static(b"0")))
        );
        push(&mut j, 65535, start.wrapping_add(960), now);
        push(&mut j, 0, start.wrapping_add(1920), now);
        packet(&mut j, 0, now);
        packet(&mut j, 1, now);
        assert_eq!(j.counters.rejected, 2);
        assert_eq!(j.counters.concealed_samples, 960);
    }

    #[test]
    fn burst_loss_uses_fec_only_immediately_before_successor_and_never_replays() {
        let now = Instant::now();
        let mut j = Jitter::default();
        for seq in [0, 3, 4] {
            push(&mut j, seq, u32::from(seq) * 960, now);
        }
        packet(&mut j, 0, now);
        conceal(&mut j, 960, now);
        assert_eq!(
            j.pop(true, now),
            Some(Playout::Fec(bytes::Bytes::from_static(b"3")))
        );
        packet(&mut j, 3, now);
        packet(&mut j, 4, now);
        conceal(&mut j, 960, now);
        push(&mut j, 6, 5760, now);
        packet(&mut j, 6, now);
    }

    #[test]
    fn a_fractional_media_gap_with_sequence_loss_does_not_borrow_fec() {
        let now = Instant::now();
        let mut j = Jitter::default();
        for (seq, ts) in [(0, 0), (2, 1097), (3, 2057)] {
            push(&mut j, seq, ts, now);
        }
        packet(&mut j, 0, now);
        conceal(&mut j, 137, now);
        packet(&mut j, 2, now);
        packet(&mut j, 3, now);
    }

    #[test]
    fn network_loss_conceals_once_and_prefetch_waits_for_delayed_packets() {
        let now = Instant::now();
        let mut j = Jitter::default();
        for seq in [0, 2, 3] {
            push(&mut j, seq, u32::from(seq) * 960, now);
        }
        packet(&mut j, 0, now);
        for _ in 0..5 {
            assert!(j.pop(false, now).is_none());
        }
        push(&mut j, 1, 960, now);
        packet(&mut j, 1, now);
        packet(&mut j, 2, now);
        packet(&mut j, 3, now);
        push(&mut j, 5, 4800, now);
        assert_eq!(
            j.pop(true, now),
            Some(Playout::Fec(bytes::Bytes::from_static(b"5")))
        );
        packet(&mut j, 5, now);
        assert_eq!(j.counters.concealed_samples, 960);
    }

    #[test]
    fn long_timestamp_jump_rebuffers_with_no_unbounded_concealment() {
        let now = Instant::now();
        let mut j = Jitter::default();
        for seq in 0..3 {
            push(&mut j, seq, u32::from(seq) * 960, now);
        }
        for seq in 0..3 {
            packet(&mut j, seq, now);
        }
        push(&mut j, 3, 480_000, now);
        assert!(
            !j.maintain(now),
            "decoded audio before the jump still plays"
        );
        assert!(j.pop(true, now).is_none());
        packet(&mut j, 3, now + PREBUFFER);
        assert_eq!(j.counters.concealed_samples, 0);
        assert_eq!(j.counters.resets, 1);
        push(&mut j, 4, 3840, now + PREBUFFER);
        assert!(j.packets.is_empty());
    }

    #[test]
    fn clock_stall_and_queue_age_resume_at_live_edge() {
        let now = Instant::now();
        let mut j = Jitter::default();
        for seq in 0..3 {
            push(&mut j, seq, u32::from(seq) * 960, now);
        }
        packet(&mut j, 0, now);
        let resumed = now + Duration::from_secs(2);
        // Delivered through the worker queue after stalling: preserve arrival age.
        j.push(3, 2880, bytes::Bytes::from_static(b"old"), now, resumed);
        for seq in 4..7 {
            push(&mut j, seq, 96000 + u32::from(seq - 4) * 960, resumed);
        }
        assert!(j.maintain(resumed));
        packet(&mut j, 4, resumed);
        assert_eq!(j.counters.expired, 3);
        assert_eq!(j.counters.resets, 1);
    }

    #[test]
    fn no_packets_means_finite_plc_and_late_audio_stays_late_after_idle() {
        let now = Instant::now();
        let mut j = Jitter::default();
        push(&mut j, 0, 0, now);
        let playing = now + PREBUFFER;
        packet(&mut j, 0, playing);
        for _ in 0..3 {
            conceal(&mut j, 960, playing);
        }
        for _ in 0..1000 {
            assert!(j.pop(true, playing).is_none());
        }
        let later = now + Duration::from_secs(2);
        assert!(j.maintain(later));
        push(&mut j, 1, 960, later);
        assert!(j.packets.is_empty());
        push(&mut j, 2, 96000, later);
        packet(&mut j, 2, later + PREBUFFER);
    }

    #[test]
    fn pressure_and_malformed_headers_have_bounded_storage_and_recovery() {
        let now = Instant::now();
        let mut j = Jitter::default();
        for seq in 0..10_000u16 {
            push(&mut j, seq, u32::from(seq) * 960, now);
            assert!(j.packets.len() <= 25);
            assert_eq!(j.packets.capacity(), STORAGE);
        }
        assert!(!j.maintain(now));
        assert_eq!(j.packets.len(), 25);
        for seq in 9975..10_000 {
            packet(&mut j, seq, now);
        }
        push(&mut j, 10_000, 960, now); // backward media with forward sequence
        j.push(
            10_001,
            9_600_960,
            bytes::Bytes::from(vec![0; 1501]),
            now,
            now,
        );
        assert!(j.packets.is_empty());
        assert_eq!(j.counters.overflow, 10000 - 25);
    }

    #[test]
    fn sequence_holes_do_not_insert_audio_if_media_time_is_contiguous() {
        let now = Instant::now();
        let mut j = Jitter::default();
        for (seq, ts) in [(0, 0), (100, 960), (101, 1920)] {
            push(&mut j, seq, ts, now);
        }
        for seq in [0, 100, 101] {
            packet(&mut j, seq, now);
        }
        assert_eq!(j.counters.concealed_samples, 0);
    }

    #[test]
    fn long_idle_can_cross_the_sequence_half_range_without_losing_the_media_floor() {
        let now = Instant::now();
        let mut j = Jitter::default();
        for seq in 0..3 {
            push(&mut j, seq, u32::from(seq) * 960, now);
        }
        for seq in 0..3 {
            packet(&mut j, seq, now);
        }
        j.discard();
        let later = now + Duration::from_secs(800);
        push(&mut j, 40_000, 38_400_000, later);
        packet(&mut j, 40_000, later + PREBUFFER);
        push(&mut j, 40_001, 960, later + PREBUFFER);
        assert!(j.packets.is_empty());
    }

    #[test]
    fn a_burst_across_a_jump_plays_its_prefix_and_then_the_rest() {
        let now = Instant::now();
        let mut j = Jitter::default();
        push(&mut j, 0, 0, now);
        for seq in 1..4 {
            push(&mut j, seq, 48000 + u32::from(seq - 1) * 960, now);
        }
        packet(&mut j, 0, now + PREBUFFER);
        assert!(!j.maintain(now + PREBUFFER));
        for seq in 1..4 {
            packet(&mut j, seq, now + PREBUFFER);
        }
        assert_eq!(j.counters.concealed_samples, 0);
        assert_eq!(j.counters.resets, 1);
    }
}

#[cfg(test)]
mod dtx_tests {
    use super::*;

    #[test]
    fn silence_consumes_media_time_and_rejects_late_packets_without_losing_identity() {
        let at = Instant::now();
        let mut jitter = Jitter::default();
        jitter.push_packet(
            Packet {
                sequence: 1,
                timestamp: 0,
                marker: false,
                no_data: true,
                arrived: at,
                payload: bytes::Bytes::from_static(b"fixture"),
            },
            at,
        );
        jitter.prepare(at);
        assert!(jitter.poll(at + Duration::from_millis(40), 0).is_some());
        for ms in (60..=2000).step_by(20) {
            let now = at + Duration::from_millis(ms);
            assert!(!jitter.prepare(now));
            assert!(jitter.poll(now, 0).is_none());
        }
        assert!(jitter.metrics().inactive);
        assert!(jitter.metrics().dtx);
        assert!(!jitter.push(
            2,
            960,
            bytes::Bytes::from_static(b"late"),
            at + Duration::from_secs(2),
            at + Duration::from_secs(2)
        ));
        assert_eq!(jitter.metrics().late_discards, 1);
        assert_eq!(jitter.last_sequence, Some(1));
        assert_eq!(jitter.metrics().concealments, 0);
        assert_eq!(jitter.metrics().rebufferings, 0);
    }

    #[test]
    fn buffered_talkspurt_after_silence_cue_keeps_its_deadline_unless_pauses_are_skipped() {
        for skip_pauses in [false, true] {
            buffered_talkspurt(skip_pauses);
        }
    }
    fn buffered_talkspurt(skip_pauses: bool) {
        let at = Instant::now();
        let mut jitter = Jitter::new(PlayoutSettings {
            skip_pauses,
            ..Default::default()
        });
        for (sequence, timestamp, marker, no_data) in [
            (1, 0, false, true),
            (2, 2880, true, false),
            (3, 3840, false, false),
        ] {
            jitter.push_packet(
                Packet {
                    sequence,
                    timestamp,
                    marker,
                    no_data,
                    arrived: at,
                    payload: bytes::Bytes::from_static(b"fixture"),
                },
                at,
            );
        }
        assert!(!jitter.prepare(at));
        assert!(jitter.poll(at + Duration::from_millis(40), 0).is_some());
        assert!(jitter.poll(at + Duration::from_millis(60), 0).is_none());
        let due = if skip_pauses {
            // The burst already waited longer than the target: no more silence.
            assert_eq!(jitter.metrics().skipped_pause_samples, 1920);
            65
        } else {
            assert_eq!(jitter.metrics().skipped_pause_samples, 0);
            assert!(jitter.poll(at + Duration::from_millis(80), 0).is_none());
            100
        };
        assert!(matches!(
            jitter
                .poll(at + Duration::from_millis(due), 0)
                .unwrap()
                .decode,
            Playout::Packet(_)
        ));
        assert_eq!(jitter.metrics().silence_gap_samples, 1920);
        assert_eq!(jitter.metrics().concealments, 0);
        assert_eq!(jitter.metrics().rebufferings, 0);
    }

    #[test]
    fn talkspurt_marker_and_no_data_are_never_fec_donors() {
        for (marker, no_data) in [(true, false), (false, true)] {
            let at = Instant::now();
            let mut jitter = Jitter::default();
            jitter.push(1, 0, bytes::Bytes::from_static(b"speech"), at, at);
            jitter.push(3, 1920, bytes::Bytes::from_static(b"new talkspurt"), at, at);
            jitter.packet_flags(1920, marker, no_data);
            assert!(matches!(
                jitter.pop(true, at + PREBUFFER),
                Some(Playout::Packet(_))
            ));
            assert!(matches!(
                jitter.pop(true, at + PREBUFFER),
                Some(Playout::Conceal(FRAME))
            ));
        }
    }
}

#[cfg(test)]
mod quality_tests {
    use super::*;

    #[test]
    fn observations_distinguish_reorder_duplicates_late_and_local_expiry() {
        let at = Instant::now();
        let mut jitter = Jitter::default();
        let push = |j: &mut Jitter, seq, ts, received, now| {
            j.push(
                seq,
                ts,
                bytes::Bytes::from_static(b"synthetic"),
                received,
                now,
            )
        };
        assert!(push(&mut jitter, 10, 0, at, at));
        assert!(push(&mut jitter, 12, 1920, at, at));
        assert!(push(&mut jitter, 11, 960, at, at));
        assert!(!push(&mut jitter, 11, 960, at, at));
        for _ in 0..3 {
            assert!(jitter.pop(false, at).is_some());
        }
        assert!(!push(&mut jitter, 9, 0u32.wrapping_sub(960), at, at));
        assert!(!push(
            &mut jitter,
            13,
            2880,
            at,
            at + max_age(&Default::default())
        ));
        let q = jitter.quality.snapshot().total;
        assert_eq!(q.received_packets, 6);
        assert_eq!(q.duplicate_packets, 1);
        assert_eq!(q.reordered_packets, 2);
        assert_eq!(q.late_packets, 1);
        assert_eq!(q.resync_discarded_packets, 1);
        assert_eq!(q.sequence_gap_packets, 0);
        assert_eq!(
            Jitter::default().quality.snapshot().total.received_packets,
            0
        );
    }

    #[test]
    fn debug_decisions_redact_encoded_bytes() {
        for decision in [
            Playout::Packet(bytes::Bytes::from_static(b"private-audio")),
            Playout::Fec(bytes::Bytes::from_static(b"private-audio")),
        ] {
            assert!(format!("{decision:?}").contains("<redacted>"));
            assert!(!format!("{decision:?}").contains("private-audio"));
        }
    }
}
