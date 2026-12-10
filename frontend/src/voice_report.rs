//! Pure parts of the automatic voice diagnostic reports
//! (`docs/diagnostic-reports.md`): the join episode recorder, probe window
//! aggregation, the STUN binding probe packets and report assembly. No OS,
//! Tauri or network access; the desktop glue lives in `native_voice_report`
//! and `native_probe`.
use serde_json::{Map, Value};
use std::{
    collections::VecDeque,
    time::{Duration, Instant, SystemTime},
};
use thiscord_shared::diagnostics::{
    ActivityMark, DEFAULT_OBSERVE_SECS, Directive, EVENT_NAMES, End, Environment, Event, Lateness,
    MAX_EPISODE_SECS, MAX_EVENT_BYTES, MAX_EVENTS, MAX_MARKS, MAX_OBSERVE_SECS, MAX_REPORT_BYTES,
    MAX_WINDOWS, MachineWindow, NetworkWindow, PRE_ROLL_SECS, REPORT_VERSION, Report, Samples,
    technical,
};

/// Serialized events of one episode; the rest of the upload limit is left to
/// the probe windows, marks and envelope.
pub const EVENT_BUDGET_BYTES: usize = 160 * 1024;
/// Count and bytes held back from ordinary events for the essential ones, and
/// held back again from the periodic ones for ordinary events.
const RESERVED_EVENTS: usize = 60;
const RESERVED_BYTES: usize = 24 * 1024;
/// Per-event envelope (`at_ms`, name, punctuation) counted with its details.
const EVENT_OVERHEAD: usize = 48;
/// No new attempt this long after one finished: the user left or gave up.
pub const ENDED_AFTER: Duration = Duration::from_secs(45);
/// Grace after a scheduled retry's delay before the episode counts as ended.
pub const RETRY_GRACE: Duration = Duration::from_secs(15);
/// `voice_quality` keys kept in a report.
const QUALITY_KEYS: [&str; 6] = [
    "sfu_hop_rtt_ms",
    "sfu_hop_received_packets",
    "sfu_hop_lost_packets",
    "end_to_end_loss_percent",
    "end_to_end_latency_ms",
    "network",
];
/// Bounded history of activity changes kept for the pre-roll.
const MARK_HISTORY: usize = 64;

/// The observation window a directive asks for: unset means the default.
pub fn observe_secs(directive: &Directive) -> u16 {
    match directive.observe_secs {
        0 => DEFAULT_OBSERVE_SECS,
        secs => secs.clamp(1, MAX_OBSERVE_SECS),
    }
}

/// Signed milliseconds from `t0` to `at`; negative before `t0`.
pub fn relative_ms(t0: Instant, at: Instant) -> i64 {
    if at >= t0 {
        i64::try_from(at.duration_since(t0).as_millis()).unwrap_or(i64::MAX)
    } else {
        -i64::try_from(t0.duration_since(at).as_millis()).unwrap_or(i64::MAX)
    }
}

/// Whether an event belongs in a report timeline: only the listed names, so
/// an event added to the diagnostic log later is not reported unreviewed.
pub fn kept(name: &str) -> bool {
    EVENT_NAMES.contains(&name)
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Priority {
    /// Frequent records that would crowd out the rest.
    Periodic,
    Normal,
    /// What `summarize` needs to rebuild every attempt.
    Essential,
}

fn priority(name: &str) -> Priority {
    match name {
        "voice_attempt_started"
        | "voice_attempt_finished"
        | "voice_media_connected"
        | "voice_answer_sent" => Priority::Essential,
        "voice_quality" | "voice_transmit" | "voice_microphone_paced" => Priority::Periodic,
        _ => Priority::Normal,
    }
}

/// The details a report keeps: no connection id, `voice_quality` reduced to
/// call quality, technical values only (see [`technical`]), and nothing above
/// [`MAX_EVENT_BYTES`].
pub fn compact(name: &str, details: Value) -> Value {
    let details = match details {
        Value::Object(mut map) => {
            map.remove("connection_id");
            if name == "voice_quality" {
                let mut kept = Map::new();
                for key in QUALITY_KEYS {
                    if let Some(value) = map.remove(key) {
                        kept.insert(key.to_owned(), value);
                    }
                }
                map = kept;
            }
            Value::Object(map)
        }
        Value::Null => Value::Object(Map::new()),
        other => other,
    };
    let details = technical(details);
    if serialized_len(&details) > MAX_EVENT_BYTES {
        serde_json::json!({"omitted":true})
    } else {
        details
    }
}

fn serialized_len(value: &Value) -> usize {
    size(value)
}

/// A finished join episode, before probe windows are added.
#[derive(Clone, Debug, PartialEq)]
pub struct Episode {
    pub started: Instant,
    pub started_at: SystemTime,
    pub duration: Duration,
    pub end: End,
    pub events: Vec<Event>,
    pub dropped_events: u32,
}

struct Open {
    started: Instant,
    started_at: SystemTime,
    events: Vec<Event>,
    bytes: usize,
    dropped: u32,
    /// Media connected and no attempt finished since.
    connected: Option<Instant>,
    attempting: bool,
    /// With no attempt running, the episode ends at this time.
    idle_until: Option<Instant>,
}

impl Open {
    fn push(&mut self, now: Instant, name: &str, details: Value) {
        let class = priority(name);
        let details = compact(name, details);
        let size = serialized_len(&details)
            .saturating_add(name.len())
            .saturating_add(EVENT_OVERHEAD);
        let (events, bytes) = match class {
            Priority::Essential => (MAX_EVENTS, EVENT_BUDGET_BYTES),
            Priority::Normal => (
                MAX_EVENTS - RESERVED_EVENTS,
                EVENT_BUDGET_BYTES - RESERVED_BYTES,
            ),
            Priority::Periodic => (
                MAX_EVENTS - 2 * RESERVED_EVENTS,
                EVENT_BUDGET_BYTES - 2 * RESERVED_BYTES,
            ),
        };
        if self.events.len() >= events || self.bytes.saturating_add(size) > bytes {
            self.dropped = self.dropped.saturating_add(1);
            return;
        }
        self.bytes += size;
        self.events.push(Event {
            at_ms: relative_ms(self.started, now),
            name: name.to_owned(),
            details,
        });
    }

    fn finish(self, now: Instant, end: End) -> Episode {
        Episode {
            started: self.started,
            started_at: self.started_at,
            duration: now.saturating_duration_since(self.started),
            end,
            events: self.events,
            dropped_events: self.dropped,
        }
    }
}

/// The episode state machine. Idle until `voice_attempt_started`; finishes
/// as [`End::Observed`] once media stayed connected for the observation
/// window, [`End::Ended`] when attempts stopped without a new one, and
/// [`End::Capped`] at [`MAX_EPISODE_SECS`].
pub struct Recorder {
    observe: Duration,
    open: Option<Open>,
}

impl Recorder {
    pub fn new(observe_secs: u16) -> Self {
        let mut recorder = Self {
            observe: Duration::ZERO,
            open: None,
        };
        recorder.set_observe(observe_secs);
        recorder
    }

    /// `0` means the default; values are clamped like a directive's.
    pub fn set_observe(&mut self, secs: u16) {
        self.observe = Duration::from_secs(u64::from(observe_secs(&Directive {
            enabled: true,
            observe_secs: secs,
            ..Default::default()
        })));
    }

    pub fn is_open(&self) -> bool {
        self.open.is_some()
    }

    /// Counts events lost before they reached the recorder.
    pub fn lost(&mut self, count: u64) {
        if let Some(open) = &mut self.open {
            open.dropped = open
                .dropped
                .saturating_add(u32::try_from(count).unwrap_or(u32::MAX));
        }
    }

    /// Feeds one diagnostic event. An episode whose time ran out before this
    /// event is finished first and returned.
    pub fn event(
        &mut self,
        now: Instant,
        wall: SystemTime,
        name: &str,
        details: Value,
    ) -> Option<Episode> {
        let finished = self.tick(now);
        if name == "voice_attempt_started" && self.open.is_none() {
            self.open = Some(Open {
                started: now,
                started_at: wall,
                events: Vec::new(),
                bytes: 0,
                dropped: 0,
                connected: None,
                attempting: false,
                idle_until: None,
            });
        }
        let Some(open) = &mut self.open else {
            return finished;
        };
        if !kept(name) {
            return finished;
        }
        match name {
            "voice_attempt_started" => {
                open.attempting = true;
                open.connected = None;
                open.idle_until = None;
            }
            "voice_media_connected" => {
                open.connected.get_or_insert(now);
            }
            "voice_attempt_finished" => {
                open.attempting = false;
                open.connected = None;
                open.idle_until = Some(now + ENDED_AFTER);
            }
            "voice_retry_wait" if !open.attempting => {
                let delay = details
                    .get("delay_ms")
                    .and_then(Value::as_u64)
                    .unwrap_or(0)
                    .min(u64::from(MAX_EPISODE_SECS) * 1000);
                open.idle_until = Some(now + Duration::from_millis(delay) + RETRY_GRACE);
            }
            _ => {}
        }
        open.push(now, name, details);
        finished
    }

    /// Finishes the open episode when its time is up.
    pub fn tick(&mut self, now: Instant) -> Option<Episode> {
        let open = self.open.as_ref()?;
        let end = if open
            .connected
            .is_some_and(|since| now.saturating_duration_since(since) >= self.observe)
        {
            End::Observed
        } else if !open.attempting && open.idle_until.is_some_and(|until| now >= until) {
            End::Ended
        } else if now.saturating_duration_since(open.started)
            >= Duration::from_secs(u64::from(MAX_EPISODE_SECS))
        {
            End::Capped
        } else {
            return None;
        };
        self.finish(now, end)
    }

    /// Finishes the open episode now, with the given end.
    pub fn finish(&mut self, now: Instant, end: End) -> Option<Episode> {
        Some(self.open.take()?.finish(now, end))
    }
}

/// Round trips of one probe in one window; `None` is a lost probe.
#[derive(Debug, Default)]
pub struct SampleWindow {
    sent: u32,
    lost: u32,
    round_trips: Vec<f64>,
}

impl SampleWindow {
    pub fn record(&mut self, round_trip: Option<Duration>) {
        self.sent = self.sent.saturating_add(1);
        match round_trip {
            Some(rtt) => self.round_trips.push(rtt.as_secs_f64() * 1000.0),
            None => self.lost = self.lost.saturating_add(1),
        }
    }

    /// The window's summary, or `None` when nothing was sent; resets the window.
    pub fn take(&mut self) -> Option<Samples> {
        let sent = std::mem::take(&mut self.sent);
        let lost = std::mem::take(&mut self.lost);
        let values = &mut self.round_trips;
        values.sort_by(f64::total_cmp);
        let samples = Samples {
            sent,
            lost,
            min_ms: values.first().copied().map(round),
            median_ms: values.get(values.len() / 2).copied().map(round),
            max_ms: values.last().copied().map(round),
        };
        values.clear();
        (sent > 0).then_some(samples)
    }
}

/// How late timed sleeps woke up in one window.
#[derive(Debug, Default)]
pub struct LatenessWindow {
    values: Vec<f64>,
}

impl LatenessWindow {
    pub fn record(&mut self, late: Duration) {
        self.values.push(late.as_secs_f64() * 1000.0);
    }

    /// The window's summary, or `None` without samples; resets the window.
    pub fn take(&mut self) -> Option<Lateness> {
        let values = &mut self.values;
        if values.is_empty() {
            return None;
        }
        values.sort_by(f64::total_cmp);
        let p99 = (values.len() * 99).div_ceil(100).clamp(1, values.len()) - 1;
        let lateness = Lateness {
            median_ms: round(values[values.len() / 2]),
            p99_ms: round(values[p99]),
            max_ms: round(values[values.len() - 1]),
        };
        values.clear();
        Some(lateness)
    }
}

/// Two decimals keep reports small without hiding sub-millisecond values.
fn round(value: f64) -> f64 {
    (value * 100.0).round() / 100.0
}

/// The last [`MAX_WINDOWS`] probe windows, stamped with their start.
#[derive(Debug)]
pub struct Ring<T> {
    items: VecDeque<(Instant, T)>,
}

impl<T> Default for Ring<T> {
    fn default() -> Self {
        Self {
            items: VecDeque::new(),
        }
    }
}

impl<T: Clone> Ring<T> {
    pub fn push(&mut self, at: Instant, value: T) {
        if self.items.len() >= MAX_WINDOWS {
            self.items.pop_front();
        }
        self.items.push_back((at, value));
    }

    pub fn clear(&mut self) {
        self.items.clear();
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// Windows that started at most [`PRE_ROLL_SECS`] before `t0`, with their
    /// `at_ms` relative to `t0`.
    pub fn since(&self, t0: Instant, stamp: impl Fn(i64, &T) -> T) -> Vec<T> {
        let pre_roll = Duration::from_secs(u64::from(PRE_ROLL_SECS));
        self.items
            .iter()
            .filter(|(at, _)| t0.saturating_duration_since(*at) <= pre_roll)
            .map(|(at, value)| stamp(relative_ms(t0, *at), value))
            .collect()
    }
}

pub fn network_since(ring: &Ring<NetworkWindow>, t0: Instant) -> Vec<NetworkWindow> {
    ring.since(t0, |at_ms, window| NetworkWindow {
        at_ms,
        ..window.clone()
    })
}

pub fn machine_since(ring: &Ring<MachineWindow>, t0: Instant) -> Vec<MachineWindow> {
    ring.since(t0, |at_ms, window| MachineWindow {
        at_ms,
        ..window.clone()
    })
}

/// Changes of the detected game or launcher label.
#[derive(Debug, Default)]
pub struct Marks {
    items: VecDeque<(Instant, Option<String>)>,
}

impl Marks {
    /// Records a change; an unchanged label is ignored. Returns whether it changed.
    pub fn set(&mut self, at: Instant, label: Option<String>) -> bool {
        if self.items.back().map(|(_, last)| last) == Some(&label)
            || (self.items.is_empty() && label.is_none())
        {
            return false;
        }
        if self.items.len() >= MARK_HISTORY {
            self.items.pop_front();
        }
        self.items.push_back((at, label));
        true
    }

    pub fn clear(&mut self) {
        self.items.clear();
    }

    /// The mark in effect at the start of the pre-roll (stamped at its start),
    /// then every later change; at most [`MAX_MARKS`].
    pub fn since(&self, t0: Instant) -> Vec<ActivityMark> {
        let pre_roll = Duration::from_secs(u64::from(PRE_ROLL_SECS));
        let earliest = -i64::from(PRE_ROLL_SECS) * 1000;
        // The first change after the pre-roll started; the one before it was
        // in effect at that start.
        let first_inside = self
            .items
            .iter()
            .position(|(at, _)| t0.saturating_duration_since(*at) < pre_roll)
            .unwrap_or(self.items.len());
        let start = first_inside.saturating_sub(1);
        self.items
            .iter()
            .skip(start)
            .take(MAX_MARKS)
            .map(|(at, label)| ActivityMark {
                at_ms: relative_ms(t0, *at).max(earliest),
                label: label.clone(),
            })
            .collect()
    }
}

pub const STUN_BINDING_REQUEST: u16 = 0x0001;
pub const STUN_BINDING_SUCCESS: u16 = 0x0101;
pub const STUN_MAGIC_COOKIE: u32 = 0x2112_A442;

/// An RFC 5389 Binding Request without attributes.
pub fn stun_request(transaction: &[u8; 12]) -> [u8; 20] {
    let mut packet = [0u8; 20];
    packet[..2].copy_from_slice(&STUN_BINDING_REQUEST.to_be_bytes());
    // Message length 0: no attributes.
    packet[4..8].copy_from_slice(&STUN_MAGIC_COOKIE.to_be_bytes());
    packet[8..].copy_from_slice(transaction);
    packet
}

/// Whether `response` is a Binding Success answering `transaction`. The
/// mapped address is deliberately not parsed.
pub fn stun_matches(response: &[u8], transaction: &[u8; 12]) -> bool {
    if response.len() < 20 {
        return false;
    }
    let kind = u16::from_be_bytes([response[0], response[1]]);
    let length = usize::from(u16::from_be_bytes([response[2], response[3]]));
    let cookie = u32::from_be_bytes([response[4], response[5], response[6], response[7]]);
    kind == STUN_BINDING_SUCCESS
        && length % 4 == 0
        && 20 + length <= response.len()
        && cookie == STUN_MAGIC_COOKIE
        && response[8..20] == transaction[..]
}

/// Who sends the report.
pub struct Client<'a> {
    pub version: &'a str,
    pub platform: &'a str,
}

/// Single-line text of at most `max` bytes (cut at a character boundary).
fn label(value: &str, max: usize) -> Option<String> {
    let mut text: String = value.chars().filter(|c| !c.is_control()).collect();
    let trimmed = text.trim();
    if trimmed.len() != text.len() {
        text = trimmed.to_owned();
    }
    if text.len() > max {
        let mut end = max;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
    }
    (!text.is_empty()).then_some(text)
}

/// Builds the upload. The result always passes [`Report::validate`] and
/// serializes below [`MAX_REPORT_BYTES`]: the oldest probe windows go first,
/// then the newest non-essential events.
pub fn assemble(
    episode: Episode,
    client: Client<'_>,
    mut network: Vec<NetworkWindow>,
    mut machine: Vec<MachineWindow>,
    mut activity: Vec<ActivityMark>,
    mut environment: Environment,
) -> Report {
    // Keep the newest windows: they cover the join.
    let excess = network.len().saturating_sub(MAX_WINDOWS);
    network.drain(..excess);
    let excess = machine.len().saturating_sub(MAX_WINDOWS);
    machine.drain(..excess);
    activity.truncate(MAX_MARKS);
    for mark in &mut activity {
        mark.label = mark.label.as_deref().and_then(|l| label(l, 64));
    }
    environment.adapter = environment.adapter.as_deref().and_then(|a| label(a, 64));
    let mut events = episode.events;
    let mut dropped_events = episode.dropped_events;
    let excess = events.len().saturating_sub(MAX_EVENTS);
    events.truncate(MAX_EVENTS);
    dropped_events = dropped_events.saturating_add(excess as u32);
    events.retain(|event| {
        let valid = kept(&event.name);
        if !valid {
            dropped_events = dropped_events.saturating_add(1);
        }
        valid
    });
    let duration_ms = u32::try_from(episode.duration.as_millis())
        .unwrap_or(u32::MAX)
        .min((MAX_EPISODE_SECS + 120) * 1000);
    let mut report = Report {
        version: REPORT_VERSION,
        client_version: label(client.version, 32).unwrap_or_else(|| "unknown".into()),
        platform: label(client.platform, 16).unwrap_or_else(|| "unknown".into()),
        started_at: thiscord_shared::Timestamp::from(episode.started_at),
        duration_ms,
        end: episode.end,
        events,
        dropped_events,
        network,
        machine,
        activity,
        environment,
    };
    // Room for the server's own envelope and rounding.
    let limit = MAX_REPORT_BYTES - 4 * 1024;
    let mut total = size(&report);
    // Estimate with the removed items' sizes, then confirm with the real size.
    while total > limit {
        let removed = if report.network.len() >= report.machine.len() && !report.network.is_empty()
        {
            size(&report.network.remove(0))
        } else if !report.machine.is_empty() {
            size(&report.machine.remove(0))
        } else if let Some(index) = report
            .events
            .iter()
            .rposition(|e| priority(&e.name) != Priority::Essential)
            .or_else(|| report.events.len().checked_sub(1))
        {
            report.dropped_events = report.dropped_events.saturating_add(1);
            size(&report.events.remove(index))
        } else {
            report.activity.clear();
            break;
        };
        total = total.saturating_sub(removed + 1);
        if total <= limit {
            total = size(&report);
        }
    }
    report
}

/// Serialized length of a report or one of its parts.
fn size<T: serde::Serialize>(value: &T) -> usize {
    serde_json::to_vec(value).map_or(usize::MAX, |bytes| bytes.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use thiscord_shared::diagnostics::{Code, Severity, classify};

    const S: Duration = Duration::from_secs(1);

    struct Clock {
        base: Instant,
        wall: SystemTime,
    }
    impl Clock {
        fn new() -> Self {
            Self {
                base: Instant::now(),
                wall: SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000),
            }
        }
        fn at(&self, ms: u64) -> Instant {
            self.base + Duration::from_millis(ms)
        }
        fn feed(
            &self,
            recorder: &mut Recorder,
            ms: u64,
            name: &str,
            details: Value,
        ) -> Option<Episode> {
            recorder.event(
                self.at(ms),
                self.wall + Duration::from_millis(ms),
                name,
                details,
            )
        }
    }

    fn names(episode: &Episode) -> Vec<&str> {
        episode.events.iter().map(|e| e.name.as_str()).collect()
    }

    #[test]
    fn observed_after_the_window_of_connected_media() {
        let clock = Clock::new();
        let mut recorder = Recorder::new(180);
        assert!(
            clock
                .feed(&mut recorder, 0, "voice_media_connected", json!({}))
                .is_none()
        );
        assert!(!recorder.is_open(), "idle until an attempt starts");
        clock.feed(&mut recorder, 1_000, "voice_attempt_started", json!({}));
        clock.feed(
            &mut recorder,
            1_400,
            "voice_answer_sent",
            json!({"elapsed_ms":400}),
        );
        clock.feed(&mut recorder, 2_000, "voice_media_connected", json!({}));
        assert!(recorder.tick(clock.at(181_999)).is_none());
        let episode = recorder.tick(clock.at(182_000)).unwrap();
        assert_eq!(episode.end, End::Observed);
        assert_eq!(episode.started, clock.at(1_000));
        assert_eq!(
            episode.started_at,
            clock.wall + Duration::from_millis(1_000)
        );
        assert_eq!(episode.duration, Duration::from_secs(181));
        assert_eq!(
            names(&episode),
            [
                "voice_attempt_started",
                "voice_answer_sent",
                "voice_media_connected"
            ]
        );
        assert_eq!(episode.events[2].at_ms, 1_000);
        assert!(!recorder.is_open());
        assert!(recorder.tick(clock.at(400_000)).is_none());
    }

    #[test]
    fn ended_after_a_leave_or_a_retry_that_never_came() {
        let clock = Clock::new();
        let mut recorder = Recorder::new(180);
        clock.feed(&mut recorder, 0, "voice_attempt_started", json!({}));
        clock.feed(&mut recorder, 1_000, "voice_media_connected", json!({}));
        clock.feed(
            &mut recorder,
            30_000,
            "voice_attempt_finished",
            json!({"reason":"cancelled"}),
        );
        // The connected clock stopped with the attempt.
        assert!(recorder.tick(clock.at(74_999)).is_none());
        let left = recorder.tick(clock.at(75_000)).unwrap();
        assert_eq!(left.end, End::Ended);

        clock.feed(&mut recorder, 100_000, "voice_attempt_started", json!({}));
        clock.feed(
            &mut recorder,
            105_000,
            "voice_attempt_finished",
            json!({"reason":"offer_timeout"}),
        );
        clock.feed(
            &mut recorder,
            105_001,
            "voice_retry_wait",
            json!({"reason":"offer_timeout","delay_ms":2_000}),
        );
        assert!(recorder.tick(clock.at(122_000)).is_none());
        let gave_up = recorder.tick(clock.at(122_001)).unwrap();
        assert_eq!(gave_up.end, End::Ended);
        assert_eq!(gave_up.started, clock.at(100_000));
        assert_eq!(gave_up.events[1].at_ms, 5_000);
    }

    #[test]
    fn a_retry_that_came_keeps_the_episode_open() {
        let clock = Clock::new();
        let mut recorder = Recorder::new(60);
        clock.feed(&mut recorder, 0, "voice_attempt_started", json!({}));
        clock.feed(
            &mut recorder,
            5_000,
            "voice_attempt_finished",
            json!({"reason":"signaling_close"}),
        );
        clock.feed(
            &mut recorder,
            5_000,
            "voice_retry_wait",
            json!({"delay_ms":2_000}),
        );
        assert!(
            clock
                .feed(&mut recorder, 7_000, "voice_attempt_started", json!({}))
                .is_none()
        );
        // A running attempt never ends the episode as idle.
        assert!(recorder.tick(clock.at(100_000)).is_none());
        clock.feed(&mut recorder, 110_000, "voice_media_connected", json!({}));
        assert!(recorder.tick(clock.at(169_999)).is_none());
        let episode = recorder.tick(clock.at(170_000)).unwrap();
        assert_eq!(episode.end, End::Observed);
        assert_eq!(
            episode
                .events
                .iter()
                .filter(|e| e.name == "voice_attempt_started")
                .count(),
            2
        );
    }

    #[test]
    fn capped_then_a_second_episode() {
        let clock = Clock::new();
        let mut recorder = Recorder::new(180);
        clock.feed(&mut recorder, 0, "voice_attempt_started", json!({}));
        assert!(recorder.tick(clock.at(899_999)).is_none());
        // An event after the limit finishes the old episode first.
        let capped = clock
            .feed(&mut recorder, 900_000, "voice_attempt_started", json!({}))
            .unwrap();
        assert_eq!(capped.end, End::Capped);
        assert_eq!(capped.duration, Duration::from_secs(900));
        assert!(recorder.is_open(), "the new attempt opens a second episode");
        clock.feed(&mut recorder, 901_000, "voice_media_connected", json!({}));
        let second = recorder.tick(clock.at(1_081_000)).unwrap();
        assert_eq!(second.end, End::Observed);
        assert_eq!(second.started, clock.at(900_000));
        assert_eq!(second.events[1].at_ms, 1_000);
        let mut recorder = Recorder::new(0);
        clock.feed(&mut recorder, 0, "voice_attempt_started", json!({}));
        assert_eq!(
            recorder.finish(clock.at(10), End::Ended).unwrap().end,
            End::Ended
        );
        assert!(recorder.finish(clock.at(20), End::Ended).is_none());
    }

    #[test]
    fn observation_window_follows_the_directive() {
        let directive = |secs| Directive {
            enabled: true,
            observe_secs: secs,
            ..Default::default()
        };
        assert_eq!(observe_secs(&directive(0)), DEFAULT_OBSERVE_SECS);
        assert_eq!(observe_secs(&directive(30)), 30);
        assert_eq!(observe_secs(&directive(u16::MAX)), MAX_OBSERVE_SECS);
    }

    #[test]
    fn events_are_filtered_compacted_and_bounded() {
        let clock = Clock::new();
        let mut recorder = Recorder::new(180);
        clock.feed(
            &mut recorder,
            0,
            "voice_attempt_started",
            json!({"connection_id":7,"request_id":"r"}),
        );
        for (name, kept) in [
            ("voice_stream_quality", false),
            ("window_focus", false),
            ("audio_snapshot", false),
            ("network_probe", false),
            ("worker_scheduling_gap", true),
            ("voice_peer_state", true),
            ("voice_bad_Name", false),
            // Voice messages and the soundboard are not the voice connection.
            ("voice_message_upload", false),
            ("voice_soundboard_play", false),
            ("voice_something_new", false),
        ] {
            let before = recorder.open.as_ref().unwrap().events.len();
            clock.feed(&mut recorder, 10, name, json!({}));
            assert_eq!(
                recorder.open.as_ref().unwrap().events.len() - before,
                usize::from(kept),
                "{name}"
            );
        }
        clock.feed(
            &mut recorder,
            20,
            "voice_quality",
            json!({"sfu_hop_rtt_ms":24.0,"network":{"uplink_jitter_ms":3.0},"streams":[],"metrics":{"x":1},"connection_id":1}),
        );
        // Only numbers, booleans and short codes stay.
        clock.feed(
            &mut recorder,
            25,
            "voice_socket_error",
            json!({"operation":"send","note":"10.0.0.7 said no","error":{"kind":"io","os_code":10054,"peer":"host.example.test"}}),
        );
        clock.feed(
            &mut recorder,
            30,
            "voice_socket_error",
            json!({"values":vec![123_456_789_u64; 300]}),
        );
        let episode = recorder.finish(clock.at(40), End::Ended).unwrap();
        assert_eq!(
            episode.events[episode.events.len() - 2].details,
            json!({"operation":"send","error":{"kind":"io","os_code":10054}})
        );
        let first = &episode.events[0];
        assert_eq!(first.details, json!({"request_id":"r"}));
        let quality = episode
            .events
            .iter()
            .find(|e| e.name == "voice_quality")
            .unwrap();
        assert_eq!(
            quality.details,
            json!({"sfu_hop_rtt_ms":24.0,"network":{"uplink_jitter_ms":3.0}})
        );
        assert_eq!(
            episode.events.last().unwrap().details,
            json!({"omitted":true})
        );

        // Periodic records stop first; the essential ones still fit.
        let mut recorder = Recorder::new(180);
        clock.feed(&mut recorder, 0, "voice_attempt_started", json!({}));
        for i in 0..1_000 {
            clock.feed(
                &mut recorder,
                i,
                "voice_quality",
                json!({"sfu_hop_rtt_ms":20.0}),
            );
        }
        assert_eq!(
            recorder.open.as_ref().unwrap().events.len(),
            MAX_EVENTS - 2 * RESERVED_EVENTS
        );
        for i in 0..100 {
            clock.feed(
                &mut recorder,
                2_000 + i,
                "voice_peer_state",
                json!({"state":"Connecting"}),
            );
        }
        assert_eq!(
            recorder.open.as_ref().unwrap().events.len(),
            MAX_EVENTS - RESERVED_EVENTS
        );
        clock.feed(
            &mut recorder,
            3_000,
            "voice_answer_sent",
            json!({"elapsed_ms":300}),
        );
        clock.feed(&mut recorder, 3_100, "voice_media_connected", json!({}));
        recorder.lost(3);
        let episode = recorder.finish(clock.at(4_000), End::Ended).unwrap();
        assert_eq!(
            &names(&episode)[episode.events.len() - 2..],
            ["voice_answer_sent", "voice_media_connected"]
        );
        assert_eq!(
            episode.dropped_events as usize,
            1_000 - (MAX_EVENTS - 2 * RESERVED_EVENTS - 1) + 100 - RESERVED_EVENTS + 3
        );

        // The byte budget holds with large details.
        let mut recorder = Recorder::new(180);
        clock.feed(&mut recorder, 0, "voice_attempt_started", json!({}));
        let large = json!({"values":vec![123_456_789_u64; 200]});
        for i in 0..400 {
            clock.feed(&mut recorder, i, "voice_socket_error", large.clone());
        }
        let open = recorder.open.as_ref().unwrap();
        assert!(open.bytes <= EVENT_BUDGET_BYTES - RESERVED_BYTES);
        assert!(open.events.len() < 100 && open.dropped > 300);
    }

    #[test]
    fn windows_summarize_round_trips_and_lateness() {
        let mut window = SampleWindow::default();
        assert_eq!(window.take(), None);
        for rtt in [Some(30), None, Some(10), Some(20)] {
            window.record(rtt.map(Duration::from_millis));
        }
        assert_eq!(
            window.take(),
            Some(Samples {
                sent: 4,
                lost: 1,
                min_ms: Some(10.0),
                median_ms: Some(20.0),
                max_ms: Some(30.0)
            })
        );
        window.record(None);
        assert_eq!(
            window.take(),
            Some(Samples {
                sent: 1,
                lost: 1,
                min_ms: None,
                median_ms: None,
                max_ms: None
            })
        );
        assert_eq!(window.take(), None);

        let mut late = LatenessWindow::default();
        assert_eq!(late.take(), None);
        for ms in (0..100).rev() {
            late.record(Duration::from_millis(ms));
        }
        assert_eq!(
            late.take(),
            Some(Lateness {
                median_ms: 50.0,
                p99_ms: 98.0,
                max_ms: 99.0
            })
        );
        late.record(Duration::from_micros(1_234));
        assert_eq!(
            late.take(),
            Some(Lateness {
                median_ms: 1.23,
                p99_ms: 1.23,
                max_ms: 1.23
            })
        );
    }

    #[test]
    fn pre_roll_selects_windows_and_the_mark_in_effect() {
        let base = Instant::now();
        let t0 = base + Duration::from_secs(1_000);
        let mut ring = Ring::default();
        for offset in [-200i64, -121, -120, -10, 0, 10] {
            let at = if offset < 0 {
                t0 - Duration::from_secs(offset.unsigned_abs())
            } else {
                t0 + Duration::from_secs(offset as u64)
            };
            ring.push(
                at,
                NetworkWindow {
                    at_ms: 99,
                    ..Default::default()
                },
            );
        }
        let selected: Vec<i64> = network_since(&ring, t0).iter().map(|w| w.at_ms).collect();
        assert_eq!(selected, [-120_000, -10_000, 0, 10_000]);
        for i in 0..(MAX_WINDOWS as u64 + 5) {
            ring.push(t0 + S * i as u32, NetworkWindow::default());
        }
        assert_eq!(ring.len(), MAX_WINDOWS);
        let mut machine = Ring::default();
        machine.push(
            t0 - S * 5,
            MachineWindow {
                cpu_percent: Some(5.0),
                ..Default::default()
            },
        );
        assert_eq!(machine_since(&machine, t0)[0].at_ms, -5_000);
        assert_eq!(machine_since(&machine, t0)[0].cpu_percent, Some(5.0));

        let mut marks = Marks::default();
        assert!(
            !marks.set(t0 - S * 400, None),
            "nothing known is the default"
        );
        assert!(marks.set(t0 - S * 300, Some("Riot Client".into())));
        assert!(!marks.set(t0 - S * 290, Some("Riot Client".into())));
        assert!(marks.set(t0 - S * 200, None));
        assert!(marks.set(t0 - S * 150, Some("Riot Client".into())));
        assert!(marks.set(t0 + S * 5, Some("League of Legends · in match".into())));
        assert_eq!(
            marks.since(t0),
            [
                ActivityMark {
                    at_ms: -120_000,
                    label: Some("Riot Client".into())
                },
                ActivityMark {
                    at_ms: 5_000,
                    label: Some("League of Legends · in match".into())
                },
            ]
        );
        let mut late = Marks::default();
        late.set(t0 - S * 30, Some("Factorio".into()));
        assert_eq!(
            late.since(t0),
            [ActivityMark {
                at_ms: -30_000,
                label: Some("Factorio".into())
            }]
        );
        assert!(Marks::default().since(t0).is_empty());
        let mut many = Marks::default();
        for i in 0..100u32 {
            many.set(t0 + S * i, Some(format!("Game {}", i % 2)));
        }
        assert_eq!(many.since(t0).len(), MAX_MARKS);
    }

    #[test]
    fn stun_binding_request_and_success() {
        let id = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12];
        let request = stun_request(&id);
        assert_eq!(
            request,
            [
                0, 1, 0, 0, 0x21, 0x12, 0xA4, 0x42, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12
            ]
        );
        let mut response = request.to_vec();
        response[1] = 0x01;
        response[0] = 0x01;
        // XOR-MAPPED-ADDRESS attribute (contents are not inspected).
        response[3] = 12;
        response.extend_from_slice(&[0, 0x20, 0, 8, 0, 1, 0, 0, 0, 0, 0, 0]);
        assert!(stun_matches(&response, &id));
        assert!(!stun_matches(&request, &id), "a request is not an answer");
        assert!(
            !stun_matches(&response[..20], &id),
            "declared length must be present"
        );
        assert!(!stun_matches(&response, &[0; 12]), "another transaction");
        let mut wrong = response.clone();
        wrong[4] = 0;
        assert!(!stun_matches(&wrong, &id));
        response[1] = 0x11;
        assert!(!stun_matches(&response, &id), "an error response");
        assert!(!stun_matches(&[], &id));
    }

    /// 2026-12-09: two failed negotiations, then an answer after ten seconds.
    #[test]
    fn assembled_reports_validate_round_trip_and_classify() {
        let clock = Clock::new();
        let mut recorder = Recorder::new(180);
        let mut feed = |ms, name, details| clock.feed(&mut recorder, ms, name, details);
        for (start, end) in [(0, 8_300), (9_500, 11_900)] {
            feed(start, "voice_attempt_started", json!({}));
            feed(
                start + 80,
                "voice_signaling_connected",
                json!({"elapsed_ms":80}),
            );
            feed(
                start + 150,
                "voice_answer_created",
                json!({"elapsed_ms":150}),
            );
            feed(start + 152, "voice_candidate", json!({"kind":"host"}));
            feed(
                end,
                "voice_attempt_finished",
                json!({"reason":"signaling_close","retryable":true,"failed":true,"stage":"negotiate","connection_id":3}),
            );
            feed(
                end,
                "voice_retry_wait",
                json!({"reason":"signaling_close","delay_ms":1_000}),
            );
        }
        feed(13_000, "voice_attempt_started", json!({}));
        feed(13_150, "voice_answer_created", json!({"elapsed_ms":150}));
        feed(
            23_223,
            "voice_answer_sent",
            json!({"elapsed_ms":10_223,"gathering_wait_ms":10_073}),
        );
        feed(24_123, "voice_media_connected", json!({}));
        let episode = recorder.tick(clock.at(204_123)).unwrap();
        let t0 = episode.started;
        let mut network = Ring::default();
        network.push(
            t0 - S * 20,
            NetworkWindow {
                stun: Some(Samples {
                    sent: 10,
                    lost: 0,
                    min_ms: Some(20.0),
                    median_ms: Some(21.0),
                    max_ms: Some(25.0),
                }),
                ..Default::default()
            },
        );
        let mut marks = Marks::default();
        marks.set(t0 - S * 60, Some(format!("{}\n{}", "x".repeat(70), "é")));
        let report = assemble(
            episode,
            Client {
                version: "0.1.70",
                platform: "windows",
            },
            network_since(&network, t0),
            Vec::new(),
            marks.since(t0),
            Environment {
                adapter: Some("wifi".into()),
                logical_cpus: Some(8),
                activity_detection: Some(true),
            },
        );
        assert_eq!(report.validate(), Ok(()));
        assert_eq!(report.end, End::Observed);
        assert_eq!(report.network[0].at_ms, -20_000);
        assert_eq!(report.activity[0].label.as_ref().unwrap().len(), 64);
        let text = serde_json::to_string(&report).unwrap();
        assert!(!text.contains("connection_id"));
        let back: Report = serde_json::from_str(&text).unwrap();
        assert_eq!(back, report);
        let assessment = classify(&back);
        assert_eq!(assessment.severity, Severity::Critical);
        assert_eq!(assessment.findings[0].code, Code::RepeatedJoinFailures);
        assert!(
            assessment
                .findings
                .iter()
                .any(|f| f.code == Code::VerySlowJoin)
        );
    }

    #[test]
    fn assembly_bounds_oversized_input() {
        let t0 = Instant::now();
        let event = |name: &str| Event {
            at_ms: 1,
            name: name.into(),
            details: json!({"error":"z".repeat(MAX_EVENT_BYTES - 40)}),
        };
        let mut events = vec![event("voice_attempt_started")];
        events.extend((0..600).map(|_| event("voice_socket_error")));
        events.push(event("Not A Name"));
        let episode = Episode {
            started: t0,
            started_at: SystemTime::now(),
            duration: Duration::from_secs(5_000),
            end: End::Capped,
            events,
            dropped_events: 2,
        };
        let window = NetworkWindow {
            stun: Some(Samples {
                sent: 10,
                lost: 1,
                min_ms: Some(1.0),
                median_ms: Some(2.0),
                max_ms: Some(3.0),
            }),
            ..Default::default()
        };
        let report = assemble(
            episode,
            Client {
                version: &"v".repeat(40),
                platform: "",
            },
            vec![window; 200],
            vec![MachineWindow::default(); 130],
            vec![ActivityMark::default(); 40],
            Environment {
                adapter: Some("\n".into()),
                ..Default::default()
            },
        );
        assert_eq!(report.validate(), Ok(()));
        assert!(serde_json::to_vec(&report).unwrap().len() <= MAX_REPORT_BYTES);
        assert_eq!(report.events[0].name, "voice_attempt_started");
        assert!(report.dropped_events > 2 + 100);
        assert_eq!(report.duration_ms, (MAX_EPISODE_SECS + 120) * 1000);
        assert_eq!(report.platform, "unknown");
        assert_eq!(report.environment.adapter, None);
        assert!(report.network.len() <= MAX_WINDOWS && report.machine.len() <= MAX_WINDOWS);
    }
}
