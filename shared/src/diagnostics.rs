//! Automatic voice diagnostic reports for accounts an instance owner or admin
//! watches (`docs/diagnostic-reports.md`). Technical values only: never
//! credentials, addresses, SDP, message content, audio or process names.
use crate::{AccountId, RequestId, Timestamp, pagination::PageCursor};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const DIRECTIVE_PATH: &str = "/api/v1/diagnostics/directive";
pub const REPORTS_PATH: &str = "/api/v1/diagnostics/reports";
pub const ADMIN_WATCH_PATH: &str = "/api/v1/admin/voice-reports/watch";
/// The report list; one report is `{ADMIN_REPORTS_PATH}/{id}`.
pub const ADMIN_REPORTS_PATH: &str = "/api/v1/admin/voice-reports";
pub const ADMIN_CONNECTIONS_PATH: &str = "/api/v1/admin/voice-connections";

pub const REPORT_VERSION: u8 = 1;
/// Upload body limit; the client stops recording events well before it.
pub const MAX_REPORT_BYTES: usize = 256 * 1024;
pub const MAX_EVENTS: usize = 500;
/// Serialized details of one event; larger details are replaced by a marker.
pub const MAX_EVENT_BYTES: usize = 2048;
pub const MAX_WINDOWS: usize = 120;
pub const MAX_MARKS: usize = 32;
pub const MAX_WATCHED: usize = 50;
/// Length of one probe summary window.
pub const WINDOW_SECS: u32 = 10;
pub const DEFAULT_OBSERVE_SECS: u16 = 180;
pub const MAX_OBSERVE_SECS: u16 = 600;
/// An episode still retrying after this long is uploaded as it is.
pub const MAX_EPISODE_SECS: u32 = 900;
/// Probe windows from before the first join attempt kept in a report.
pub const PRE_ROLL_SECS: u32 = 120;

/// What the server asks of this account's desktop client.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Directive {
    pub enabled: bool,
    /// Seconds of the connected call recorded after a join.
    #[serde(default)]
    pub observe_secs: u16,
    /// `host:port` of the instance's STUN service for the probe.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stun: Option<String>,
    /// The watched account. The client keeps what it records and has not yet
    /// sent bound to it, and deletes that when another account answers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_id: Option<AccountId>,
}

/// Every event name a report timeline may hold: the voice connection's records
/// in `docs/audio.md`'s diagnostic log. The client records only these and the
/// server stores only these.
pub const EVENT_NAMES: [&str; 30] = [
    "voice_join_outcome",
    "voice_attempt_started",
    "voice_attempt_finished",
    "voice_retry_wait",
    "voice_signaling_connected",
    "voice_signaling_closed",
    "voice_signaling_close_received",
    "voice_signaling_recovery_started",
    "voice_signaling_recovered",
    "voice_offer_received",
    "voice_answer_created",
    "voice_candidate",
    "voice_answer_sent",
    "voice_ice_state",
    "voice_peer_state",
    "voice_media_connected",
    "voice_connect_failed",
    "voice_connection_lost",
    "voice_ice_restart_requested",
    "voice_ice_restart_answered",
    "voice_ice_restart_failed",
    "voice_network_changed",
    "voice_server_error",
    "voice_server_restarting",
    "voice_socket_error",
    "voice_transport_closing",
    "voice_quality",
    "voice_transmit",
    "voice_microphone_paced",
    "worker_scheduling_gap",
];

/// The only detail fields of an event that may hold text, and then only a
/// code: failure reasons, stages, states and request ids. A text field an
/// event gains later is not reported until it is listed here.
pub const CODE_FIELDS: [&str; 11] = [
    "reason",
    "stage",
    "kind",
    "state",
    "code",
    "outcome",
    "operation",
    "io_kind",
    "level",
    "request_id",
    "error_request_id",
];

/// Reduces event details to technical values: numbers, booleans and, in the
/// [`CODE_FIELDS`], short codes such as `offer_timeout`, `ConnectionReset` or
/// a request id. A code is at most 40 letters, digits, `_` and `-`, which no
/// address, URL, session token or sentence is. Every other string goes, with
/// its key, and so does anything nested deeper than three levels. The client
/// applies this to what it records and the server again to what it stores.
pub fn technical(details: Value) -> Value {
    fn code(text: &str) -> bool {
        !text.is_empty()
            && text.len() <= 40
            && text
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    }
    fn reduce(value: Value, depth: u8, text: bool) -> Option<Value> {
        match value {
            Value::Null | Value::Bool(_) | Value::Number(_) => Some(value),
            Value::String(value) => (text && code(&value)).then_some(Value::String(value)),
            Value::Array(items) if depth > 0 => Some(Value::Array(
                items
                    .into_iter()
                    .filter_map(|item| reduce(item, depth - 1, false))
                    .collect(),
            )),
            Value::Object(map) if depth > 0 => Some(Value::Object(
                map.into_iter()
                    .filter(|(key, _)| code(key))
                    .filter_map(|(key, value)| {
                        let text = CODE_FIELDS.contains(&key.as_str());
                        Some((key, reduce(value, depth - 1, text)?))
                    })
                    .collect(),
            )),
            _ => None,
        }
    }
    reduce(details, 3, false).unwrap_or(Value::Null)
}

/// One join episode: every attempt from the first join until the call stayed
/// connected for the observation window, or the attempts ended.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Report {
    pub version: u8,
    pub client_version: String,
    pub platform: String,
    /// Wall clock of the first join attempt; every `at_ms` is relative to it.
    pub started_at: Timestamp,
    pub duration_ms: u32,
    pub end: End,
    #[serde(default)]
    pub events: Vec<Event>,
    #[serde(default)]
    pub dropped_events: u32,
    #[serde(default)]
    pub network: Vec<NetworkWindow>,
    #[serde(default)]
    pub machine: Vec<MachineWindow>,
    #[serde(default)]
    pub activity: Vec<ActivityMark>,
    #[serde(default)]
    pub environment: Environment,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum End {
    /// The call stayed connected for the whole observation window.
    Observed,
    /// The attempts ended first: the user left or the client gave up.
    Ended,
    /// Still retrying at the episode limit.
    Capped,
}

/// One client diagnostic event (the names of `docs/audio.md`'s diagnostic log).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Event {
    pub at_ms: i64,
    pub name: String,
    #[serde(default)]
    pub details: Value,
}

/// Round-trip samples of one probe in one window.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Samples {
    pub sent: u32,
    pub lost: u32,
    #[serde(default)]
    pub min_ms: Option<f64>,
    #[serde(default)]
    pub median_ms: Option<f64>,
    #[serde(default)]
    pub max_ms: Option<f64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct NetworkWindow {
    pub at_ms: i64,
    /// Echo to the gateway on the route to the voice server, timed by the
    /// operating system.
    #[serde(default)]
    pub gateway: Option<Samples>,
    /// Echo to the instance's STUN host, timed by the operating system.
    #[serde(default)]
    pub server: Option<Samples>,
    /// STUN binding on one long-lived UDP socket, timed by the app.
    #[serde(default)]
    pub stun: Option<Samples>,
    /// First STUN binding on a new UDP socket; `lost` counts unanswered first packets.
    #[serde(default)]
    pub fresh: Option<Samples>,
}

/// How late a 20 ms sleep woke up.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Lateness {
    pub median_ms: f64,
    pub p99_ms: f64,
    pub max_ms: f64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct MachineWindow {
    pub at_ms: i64,
    /// A plain operating-system thread.
    #[serde(default)]
    pub thread: Option<Lateness>,
    /// The async runtime that drives the media transport.
    #[serde(default)]
    pub runtime: Option<Lateness>,
    /// Whole machine, 0–100.
    #[serde(default)]
    pub cpu_percent: Option<f64>,
    /// This app's share of the whole machine, 0–100.
    #[serde(default)]
    pub process_cpu_percent: Option<f64>,
    #[serde(default)]
    pub memory_percent: Option<f64>,
}

/// A change of the detected launcher or game. Only the matched display label.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActivityMark {
    pub at_ms: i64,
    /// `None`: nothing known is running.
    #[serde(default)]
    pub label: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Environment {
    /// `ethernet`, `wifi`, `cellular`, `tunnel` or `other`, for the route to the
    /// voice server.
    #[serde(default)]
    pub adapter: Option<String>,
    #[serde(default)]
    pub logical_cpus: Option<u16>,
    /// Whether the user lets the app detect running games at all.
    #[serde(default)]
    pub activity_detection: Option<bool>,
}

fn label_like(value: &str, max: usize) -> bool {
    !value.is_empty() && value.len() <= max && !value.chars().any(char::is_control)
}

impl Report {
    /// Bounds a client-supplied report before it is classified or stored.
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.version != REPORT_VERSION {
            return Err("Unsupported diagnostic report version");
        }
        if !label_like(&self.client_version, 32) || !label_like(&self.platform, 16) {
            return Err("Invalid diagnostic report client");
        }
        if self.duration_ms > (MAX_EPISODE_SECS + 120) * 1000 {
            return Err("Invalid diagnostic report duration");
        }
        if self.events.len() > MAX_EVENTS
            || self.network.len() > MAX_WINDOWS
            || self.machine.len() > MAX_WINDOWS
            || self.activity.len() > MAX_MARKS
        {
            return Err("Diagnostic report is too large");
        }
        let name = |name: &str| {
            !name.is_empty()
                && name.len() <= 48
                && name.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')
        };
        if !self.events.iter().all(|event| name(&event.name)) {
            return Err("Invalid diagnostic event name");
        }
        let labels = self
            .activity
            .iter()
            .filter_map(|mark| mark.label.as_deref())
            .chain(self.environment.adapter.as_deref());
        if !labels.into_iter().all(|label| label_like(label, 64)) {
            return Err("Invalid diagnostic report label");
        }
        Ok(())
    }
}

#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Default,
)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    /// Nothing wrong; kept as information.
    #[default]
    Clean,
    /// Bad service: the call worked, poorly. Check soon.
    Degraded,
    /// The user could not get or keep a working call. Check immediately.
    Critical,
}

impl Severity {
    pub const ALL: [Self; 3] = [Self::Critical, Self::Degraded, Self::Clean];
    pub const fn code(self) -> &'static str {
        match self {
            Self::Clean => "clean",
            Self::Degraded => "degraded",
            Self::Critical => "critical",
        }
    }
    pub fn from_code(code: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|s| s.code() == code)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    /// Media connected and was still connected when the episode ended.
    Connected,
    /// Media connected, then the user left (or was moved, or the server restarted).
    Left,
    /// Media connected, then the connection was lost.
    Dropped,
    /// Never connected: the attempt failed.
    Failed,
    /// Never connected: the user cancelled (or was moved, or the server restarted).
    Abandoned,
    /// Never connected and still trying when the episode ended.
    Unfinished,
}

/// One join attempt. Durations count from the attempt's start unless noted.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Attempt {
    pub at_ms: i64,
    pub signaling_ms: Option<u32>,
    pub offer_ms: Option<u32>,
    pub answer_ms: Option<u32>,
    /// Waiting for local ICE candidates after the answer was created.
    pub gathering_ms: Option<u32>,
    /// First candidate of each kind, counted from the start of gathering.
    pub host_ms: Option<u32>,
    pub reflexive_ms: Option<u32>,
    pub relay_ms: Option<u32>,
    pub connected_ms: Option<u32>,
    /// How long media stayed connected before the attempt ended.
    pub held_ms: Option<u32>,
    pub outcome: Outcome,
    pub reason: Option<String>,
    pub stage: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Spread {
    pub median: f64,
    pub max: f64,
}

/// One probe over every window of a report.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Probe {
    pub sent: u32,
    pub lost: u32,
    pub median_ms: Option<f64>,
    pub max_ms: Option<f64>,
}

impl Probe {
    pub fn loss_percent(&self) -> f64 {
        if self.sent == 0 {
            0.0
        } else {
            100.0 * f64::from(self.lost) / f64::from(self.sent)
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Summary {
    pub attempts: Vec<Attempt>,
    /// From the first attempt to the first connected media, retries included.
    pub time_to_voice_ms: Option<u32>,
    pub failures: u16,
    pub drops: u16,
    pub ice_restarts: u16,
    pub signaling_recoveries: u16,
    pub network_changes: u16,
    /// Round trip to the voice server as the call measured it.
    pub ping_ms: Option<Spread>,
    pub jitter_ms: Option<Spread>,
    pub loss_percent: Option<Spread>,
    pub gateway: Option<Probe>,
    pub server: Option<Probe>,
    pub stun: Option<Probe>,
    pub fresh: Option<Probe>,
    pub thread_late_ms: Option<f64>,
    pub runtime_late_ms: Option<f64>,
    pub cpu_percent: Option<Spread>,
    pub memory_percent: Option<f64>,
    pub activity: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Code {
    NeverConnected,
    RepeatedJoinFailures,
    JoinFailed,
    RepeatedDrops,
    CallDropped,
    VerySlowJoin,
    SlowJoin,
    SlowGathering,
    SlowSignaling,
    HighPing,
    PingSpikes,
    HighJitter,
    PacketLoss,
    IceRestarts,
    SignalingRecoveries,
    NetworkChanged,
    LocalNetwork,
    InternetPath,
    UdpDelayed,
    /// Probes were lost or slow, but no system echo answered to say where.
    PathUnstable,
    NewFlowsDelayed,
    AppStarved,
    HighCpu,
    HighMemory,
    Incomplete,
    /// A code from a newer server.
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Finding {
    pub code: Code,
    pub severity: Severity,
    /// Numbers and units only, such as `10.2 s` or `3/4`.
    pub detail: String,
}

/// Findings, most severe first. The overall severity is the worst finding's.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Assessment {
    pub severity: Severity,
    pub findings: Vec<Finding>,
}

fn number(details: &Value, key: &str) -> Option<f64> {
    details.get(key)?.as_f64().filter(|v| v.is_finite())
}
fn millis(details: &Value, key: &str) -> Option<u32> {
    number(details, key).map(|v| v.clamp(0.0, f64::from(u32::MAX)) as u32)
}
fn between(from: i64, to: i64) -> u32 {
    (to - from).clamp(0, i64::from(u32::MAX)) as u32
}
fn spread(mut values: Vec<f64>) -> Option<Spread> {
    values.retain(|v| v.is_finite());
    values.sort_by(f64::total_cmp);
    Some(Spread {
        median: *values.get(values.len() / 2)?,
        max: *values.last()?,
    })
}
fn probe<'a>(windows: impl Iterator<Item = &'a Samples>) -> Option<Probe> {
    let mut total = Probe::default();
    let mut medians = Vec::new();
    for window in windows {
        total.sent += window.sent;
        total.lost += window.lost;
        medians.extend(window.median_ms);
        total.max_ms = total
            .max_ms
            .into_iter()
            .chain(window.max_ms)
            .reduce(f64::max);
    }
    total.median_ms = spread(medians).map(|s| s.median);
    (total.sent > 0).then_some(total)
}
/// Ends that say nothing about the connection's quality.
fn neutral(reason: &str) -> bool {
    matches!(
        reason,
        "cancelled" | "moderator_move" | "server_restart" | "server_unavailable" | "replaced"
    )
}

/// Reduces the event timeline and probe windows to the values the admin panel
/// shows and [`classify`] judges. Unknown events are ignored.
pub fn summarize(report: &Report) -> Summary {
    struct Open {
        attempt: Attempt,
        gathering_at: Option<i64>,
        connected_at: Option<i64>,
    }
    fn close(open: Open, summary: &mut Summary) {
        match open.attempt.outcome {
            Outcome::Failed => summary.failures += 1,
            Outcome::Dropped => summary.drops += 1,
            _ => {}
        }
        summary.attempts.push(open.attempt);
    }
    let mut summary = Summary::default();
    let mut open: Option<Open> = None;
    let (mut ping, mut jitter, mut loss) = (Vec::new(), Vec::new(), Vec::new());
    for event in &report.events {
        let (at, details) = (event.at_ms, &event.details);
        match event.name.as_str() {
            "voice_attempt_started" => {
                if let Some(previous) = open.take() {
                    close(previous, &mut summary);
                }
                open = Some(Open {
                    attempt: Attempt {
                        at_ms: at,
                        signaling_ms: None,
                        offer_ms: None,
                        answer_ms: None,
                        gathering_ms: None,
                        host_ms: None,
                        reflexive_ms: None,
                        relay_ms: None,
                        connected_ms: None,
                        held_ms: None,
                        outcome: Outcome::Unfinished,
                        reason: None,
                        stage: None,
                    },
                    gathering_at: None,
                    connected_at: None,
                });
            }
            "voice_ice_restart_requested" => {
                // Relay credentials are refreshed by a planned restart.
                if details.get("reason").and_then(Value::as_str) != Some("RelayRefresh") {
                    summary.ice_restarts += 1;
                }
            }
            "voice_signaling_recovery_started" => summary.signaling_recoveries += 1,
            "voice_network_changed" => summary.network_changes += 1,
            "voice_quality" => {
                ping.extend(number(details, "sfu_hop_rtt_ms"));
                if let Some(network) = details.get("network") {
                    jitter.extend(number(network, "uplink_jitter_ms"));
                    loss.extend(number(network, "uplink_loss_percent"));
                }
            }
            _ => {}
        }
        let Some(current) = open.as_mut() else {
            continue;
        };
        let attempt = &mut current.attempt;
        match event.name.as_str() {
            "voice_signaling_connected" => attempt.signaling_ms = millis(details, "elapsed_ms"),
            "voice_offer_received" => attempt.offer_ms = millis(details, "elapsed_ms"),
            "voice_answer_created" => current.gathering_at = Some(at),
            "voice_candidate" => {
                if let Some(started) = current.gathering_at {
                    let slot = match details.get("kind").and_then(Value::as_str) {
                        Some("host") => &mut attempt.host_ms,
                        Some("srflx" | "prflx") => &mut attempt.reflexive_ms,
                        Some("relay") => &mut attempt.relay_ms,
                        _ => continue,
                    };
                    slot.get_or_insert(between(started, at));
                }
            }
            "voice_answer_sent" => {
                attempt.answer_ms = millis(details, "elapsed_ms");
                attempt.gathering_ms = millis(details, "gathering_wait_ms");
            }
            "voice_media_connected" => {
                if current.connected_at.is_none() {
                    current.connected_at = Some(at);
                    attempt.connected_ms = Some(between(attempt.at_ms, at));
                    attempt.outcome = Outcome::Connected;
                    summary.time_to_voice_ms.get_or_insert(between(
                        summary.attempts.first().map_or(attempt.at_ms, |a| a.at_ms),
                        at,
                    ));
                }
            }
            "voice_attempt_finished" => {
                let reason = details
                    .get("reason")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown");
                let fault = !neutral(reason);
                attempt.outcome = match (current.connected_at.is_some(), fault) {
                    (true, true) => Outcome::Dropped,
                    (true, false) => Outcome::Left,
                    (false, true) => Outcome::Failed,
                    (false, false) => Outcome::Abandoned,
                };
                attempt.held_ms = current.connected_at.map(|from| between(from, at));
                // A gathering that never finished has no `voice_answer_sent`.
                if attempt.gathering_ms.is_none() {
                    attempt.gathering_ms = current.gathering_at.map(|from| between(from, at));
                }
                attempt.reason = Some(reason.chars().take(48).collect());
                attempt.stage = details
                    .get("stage")
                    .and_then(Value::as_str)
                    .map(|stage| stage.chars().take(48).collect());
                if let Some(finished) = open.take() {
                    close(finished, &mut summary);
                }
            }
            _ => {}
        }
    }
    if let Some(unfinished) = open {
        close(unfinished, &mut summary);
    }
    summary.ping_ms = spread(ping);
    summary.jitter_ms = spread(jitter);
    summary.loss_percent = spread(loss);
    let network = &report.network;
    summary.gateway = probe(network.iter().filter_map(|w| w.gateway.as_ref()));
    summary.server = probe(network.iter().filter_map(|w| w.server.as_ref()));
    summary.stun = probe(network.iter().filter_map(|w| w.stun.as_ref()));
    summary.fresh = probe(network.iter().filter_map(|w| w.fresh.as_ref()));
    let late = |pick: fn(&MachineWindow) -> Option<Lateness>| {
        report
            .machine
            .iter()
            .filter_map(pick)
            .map(|l| l.max_ms)
            .reduce(f64::max)
    };
    summary.thread_late_ms = late(|w| w.thread);
    summary.runtime_late_ms = late(|w| w.runtime);
    summary.cpu_percent = spread(
        report
            .machine
            .iter()
            .filter_map(|w| w.cpu_percent)
            .collect(),
    );
    summary.memory_percent = report
        .machine
        .iter()
        .filter_map(|w| w.memory_percent)
        .reduce(f64::max);
    for label in report
        .activity
        .iter()
        .filter_map(|mark| mark.label.as_ref())
    {
        if !summary.activity.contains(label) {
            summary.activity.push(label.clone());
        }
    }
    summary
}

/// Thresholds of [`classify`], documented in `docs/diagnostic-reports.md`.
pub mod thresholds {
    pub const VERY_SLOW_JOIN_MS: u32 = 20_000;
    pub const SLOW_JOIN_MS: u32 = 5_000;
    pub const SLOW_STEP_MS: u32 = 3_000;
    pub const PING_MS: f64 = 150.0;
    pub const PING_SPIKE_MS: f64 = 400.0;
    pub const JITTER_MS: f64 = 30.0;
    pub const LOSS_PERCENT: f64 = 2.0;
    pub const LOSS_SPIKE_PERCENT: f64 = 8.0;
    /// Probes need this many samples before their loss counts.
    pub const PROBE_SAMPLES: u32 = 20;
    pub const PROBE_LOSS_PERCENT: f64 = 2.0;
    pub const GATEWAY_MS: f64 = 150.0;
    pub const SERVER_MS: f64 = 300.0;
    pub const FRESH_SAMPLES: u32 = 5;
    pub const FRESH_LOSS_PERCENT: f64 = 20.0;
    pub const LATE_MS: f64 = 250.0;
    pub const CPU_PERCENT: f64 = 90.0;
    pub const MEMORY_PERCENT: f64 = 95.0;
}

fn seconds(ms: u32) -> String {
    format!("{:.1} s", f64::from(ms) / 1000.0)
}
fn unstable(probe: &Probe, worst_ms: f64) -> Option<String> {
    use thresholds::*;
    let lossy = probe.sent >= PROBE_SAMPLES && probe.loss_percent() >= PROBE_LOSS_PERCENT;
    let slow = probe.max_ms.is_some_and(|max| max >= worst_ms);
    (lossy || slow).then(|| {
        format!(
            "{:.1}% · {:.0} ms",
            probe.loss_percent(),
            probe.max_ms.unwrap_or_default()
        )
    })
}

/// Sorts a report into the admin panel's tabs. Pure: the same report always
/// gives the same assessment, so stored reports can be judged again later.
pub fn classify(report: &Report) -> Assessment {
    assess(report, &summarize(report))
}

pub fn assess(report: &Report, summary: &Summary) -> Assessment {
    use Code::*;
    use Severity::{Clean, Critical, Degraded};
    use thresholds::*;
    let mut findings = Vec::new();
    let mut add = |code, severity, detail: String| {
        findings.push(Finding {
            code,
            severity,
            detail,
        })
    };
    let attempts = summary.attempts.len();
    let connected = summary.time_to_voice_ms.is_some();
    let last_reason = |outcome| {
        summary
            .attempts
            .iter()
            .rev()
            .find(|a| a.outcome == outcome)
            .and_then(|a| a.reason.clone())
            .unwrap_or_default()
    };
    if !connected && summary.failures > 0 {
        add(
            NeverConnected,
            Critical,
            format!(
                "{}/{attempts} · {}",
                summary.failures,
                last_reason(Outcome::Failed)
            ),
        );
    } else if summary.failures >= 2 {
        add(
            RepeatedJoinFailures,
            Critical,
            format!(
                "{}/{attempts} · {}",
                summary.failures,
                last_reason(Outcome::Failed)
            ),
        );
    } else if summary.failures == 1 {
        add(JoinFailed, Degraded, last_reason(Outcome::Failed));
    }
    if summary.drops >= 2 {
        add(
            RepeatedDrops,
            Critical,
            format!("{} · {}", summary.drops, last_reason(Outcome::Dropped)),
        );
    } else if summary.drops == 1 {
        let held = summary
            .attempts
            .iter()
            .find(|a| a.outcome == Outcome::Dropped)
            .and_then(|a| a.held_ms)
            .unwrap_or_default();
        add(
            CallDropped,
            Degraded,
            format!("{} · {}", seconds(held), last_reason(Outcome::Dropped)),
        );
    }
    match summary.time_to_voice_ms {
        Some(ms) if ms >= VERY_SLOW_JOIN_MS => add(VerySlowJoin, Critical, seconds(ms)),
        Some(ms) if ms >= SLOW_JOIN_MS => add(SlowJoin, Degraded, seconds(ms)),
        _ => {}
    }
    let slowest = |pick: fn(&Attempt) -> Option<u32>| {
        summary
            .attempts
            .iter()
            .filter_map(pick)
            .max()
            .filter(|ms| *ms >= SLOW_STEP_MS)
    };
    if let Some(ms) = slowest(|a| a.gathering_ms) {
        add(SlowGathering, Degraded, seconds(ms));
    }
    if let Some(ms) = slowest(|a| a.signaling_ms) {
        add(SlowSignaling, Degraded, seconds(ms));
    }
    if let Some(ping) = summary.ping_ms {
        if ping.median >= PING_MS {
            add(HighPing, Degraded, format!("{:.0} ms", ping.median));
        } else if ping.max >= PING_SPIKE_MS {
            add(PingSpikes, Degraded, format!("{:.0} ms", ping.max));
        }
    }
    if let Some(jitter) = summary.jitter_ms.filter(|j| j.median >= JITTER_MS) {
        add(HighJitter, Degraded, format!("{:.0} ms", jitter.median));
    }
    if let Some(loss) = summary
        .loss_percent
        .filter(|l| l.median >= LOSS_PERCENT || l.max >= LOSS_SPIKE_PERCENT)
    {
        add(PacketLoss, Degraded, format!("{:.1}%", loss.max));
    }
    if summary.ice_restarts > 0 {
        add(IceRestarts, Degraded, summary.ice_restarts.to_string());
    }
    if summary.signaling_recoveries > 0 {
        add(
            SignalingRecoveries,
            Degraded,
            summary.signaling_recoveries.to_string(),
        );
    }
    if summary.network_changes > 0 {
        add(NetworkChanged, Clean, summary.network_changes.to_string());
    }
    // Nearest hop first: a bad gateway explains everything behind it.
    let late = summary
        .thread_late_ms
        .into_iter()
        .chain(summary.runtime_late_ms)
        .reduce(f64::max)
        .filter(|ms| *ms >= LATE_MS);
    // An echo column is evidence only when the hop answered at all: it is
    // empty where the system offers no echo, and all lost where the hop
    // ignores them. A hop clears the ones behind it only on enough samples.
    let answered = |p: &Probe| p.lost < p.sent;
    let healthy = |p: Option<Probe>, worst_ms| {
        p.is_some_and(|p| p.sent >= PROBE_SAMPLES && unstable(&p, worst_ms).is_none())
    };
    let gateway = summary.gateway.filter(answered);
    let server = summary.server.filter(answered);
    let stun = summary.stun.and_then(|p| unstable(&p, SERVER_MS));
    if let Some(detail) = gateway.and_then(|p| unstable(&p, GATEWAY_MS)) {
        add(LocalNetwork, Degraded, detail);
    } else if let Some(detail) = server.and_then(|p| unstable(&p, SERVER_MS)) {
        let code = if healthy(gateway, GATEWAY_MS) {
            InternetPath
        } else {
            PathUnstable
        };
        add(code, Degraded, detail);
    } else if let (Some(detail), None) = (stun.clone(), late) {
        // Echoes are timed by the system and were fine; only app-timed UDP was not.
        let code = if healthy(server, SERVER_MS) {
            UdpDelayed
        } else {
            PathUnstable
        };
        add(code, Degraded, detail);
    }
    if let Some(ms) = late {
        add(AppStarved, Degraded, format!("{ms:.0} ms"));
    }
    if let Some(fresh) = summary.fresh.filter(|p| {
        p.sent >= FRESH_SAMPLES
            && p.loss_percent() >= FRESH_LOSS_PERCENT
            && healthy(summary.stun, SERVER_MS)
    }) {
        add(
            NewFlowsDelayed,
            Degraded,
            format!("{}/{}", fresh.lost, fresh.sent),
        );
    }
    let busy = report
        .machine
        .iter()
        .filter(|w| w.cpu_percent.is_some_and(|cpu| cpu >= CPU_PERCENT))
        .count();
    if busy >= 3 {
        add(
            HighCpu,
            Degraded,
            format!("{:.0}%", summary.cpu_percent.map_or(0.0, |c| c.max)),
        );
    }
    if let Some(memory) = summary.memory_percent.filter(|m| *m >= MEMORY_PERCENT) {
        add(HighMemory, Degraded, format!("{memory:.0}%"));
    }
    if report.dropped_events > 0 {
        add(Incomplete, Clean, report.dropped_events.to_string());
    }
    findings.sort_by_key(|finding| std::cmp::Reverse(finding.severity));
    Assessment {
        severity: findings.first().map_or(Clean, |finding| finding.severity),
        findings,
    }
}

pub use crate::ids::DiagnosticReportId;

/// An account whose desktop client reports its voice joins.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Watched {
    pub account_id: AccountId,
    pub username: String,
    pub display_name: String,
    pub since: Timestamp,
    pub reports: u32,
    pub last_report_at: Option<Timestamp>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct WatchList {
    pub entries: Vec<Watched>,
    /// Submitted usernames that match no account.
    #[serde(default)]
    pub unknown: Vec<String>,
}

/// Replaces the watch list. Usernames, with or without a leading `@`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WatchUpdate {
    pub usernames: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ReportSummary {
    pub id: DiagnosticReportId,
    pub account_id: AccountId,
    pub username: String,
    pub display_name: String,
    pub received_at: Timestamp,
    pub started_at: Timestamp,
    pub client_version: String,
    pub platform: String,
    pub assessment: Assessment,
    pub attempts: u16,
    pub time_to_voice_ms: Option<u32>,
    #[serde(default)]
    pub activity: Vec<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Counts {
    pub critical: u32,
    pub degraded: u32,
    pub clean: u32,
}

impl Counts {
    pub const fn of(&self, severity: Severity) -> u32 {
        match severity {
            Severity::Critical => self.critical,
            Severity::Degraded => self.degraded,
            Severity::Clean => self.clean,
        }
    }
}

/// Newest first. `next_cursor` continues with older reports of the same tab.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ReportPage {
    pub items: Vec<ReportSummary>,
    pub next_cursor: Option<PageCursor>,
    pub counts: Counts,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ReportDetail {
    pub summary: ReportSummary,
    pub overview: Summary,
    pub report: Report,
    /// The server's record of this account's connections during the episode.
    #[serde(default)]
    pub server: Vec<VoiceConnection>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Range {
    pub min: f64,
    pub max: f64,
    pub last: f64,
}

impl Range {
    pub fn observe(range: &mut Option<Self>, value: Option<f64>) {
        let Some(value) = value.filter(|v| v.is_finite()) else {
            return;
        };
        *range = Some(match *range {
            None => Self {
                min: value,
                max: value,
                last: value,
            },
            Some(seen) => Self {
                min: seen.min.min(value),
                max: seen.max.max(value),
                last: value,
            },
        });
    }
}

/// The server's record of one voice signaling connection of a person.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct VoiceConnection {
    pub request_id: RequestId,
    pub account_id: AccountId,
    pub username: String,
    pub display_name: String,
    pub started_at: Timestamp,
    #[serde(default)]
    pub ended_at: Option<Timestamp>,
    /// From the offer being sent to the client's answer arriving.
    #[serde(default)]
    pub answer_ms: Option<u32>,
    /// From the connection starting to media being connected.
    #[serde(default)]
    pub connected_ms: Option<u32>,
    #[serde(default)]
    pub end_reason: Option<String>,
    #[serde(default)]
    pub end_stage: Option<String>,
    #[serde(default)]
    pub ice_restarts: u16,
    #[serde(default)]
    pub round_trip_ms: Option<Range>,
    #[serde(default)]
    pub jitter_ms: Option<Range>,
    #[serde(default)]
    pub packets_received: Option<u64>,
    #[serde(default)]
    pub packets_lost: Option<i64>,
}

#[cfg(test)]
mod tests;
