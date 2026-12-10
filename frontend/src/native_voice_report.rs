//! Automatic voice diagnostic reports for accounts an instance owner or admin
//! watches (`docs/diagnostic-reports.md`). The person is never asked anything
//! and sees no UI: the server's directive arms a diagnostics tap, a recorder
//! thread turns join episodes into reports, and reports are spooled and
//! uploaded in the background.
//!
//! The session token stays in memory only and is never logged. Nothing here
//! blocks `voice_join` or an audio thread: work happens on the recorder thread
//! and on the Tauri async runtime.
use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
    sync::{
        Arc, LazyLock, Mutex, MutexGuard, OnceLock,
        atomic::{AtomicBool, AtomicU8, AtomicU16, AtomicU64, Ordering},
        mpsc,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tauri::Manager;
use thiscord_frontend::{
    audio::diagnostics,
    voice_report::{self, Client, Marks, Recorder},
};
use thiscord_shared::diagnostics::{
    DEFAULT_OBSERVE_SECS, DIRECTIVE_PATH, Directive, MAX_REPORT_BYTES, REPORTS_PATH, Report,
};

/// A remembered enabled directive is trusted this long without a new answer.
const STALE: Duration = Duration::from_secs(7 * 24 * 60 * 60);
/// Recording before the first answer ends this long after arming when the
/// directive could not be fetched.
const PROVISIONAL: Duration = Duration::from_secs(15);
const SPOOLED: usize = 5;
const QUEUE: usize = 1024;
const DIRECTIVE_BYTES: u64 = 4 * 1024;

#[derive(serde::Serialize, serde::Deserialize)]
struct Persisted {
    directive: Directive,
    fetched_unix: u64,
}

/// What the recorder thread shares with the control paths.
#[derive(Default)]
struct Shared {
    observe: AtomicU16,
    /// Bumped on every arm and disarm; a thread of an older arming is stale.
    generation: AtomicU64,
    /// A report finished while armed provisionally waits here, in memory.
    /// `true` once the server confirmed that this account is watched.
    pending: Mutex<(bool, Option<Report>)>,
}

#[derive(Default)]
struct State {
    token: Option<String>,
    armed: bool,
    provisional_since: Option<Instant>,
    probe: Option<crate::native_probe::Probe>,
    probe_target: Option<String>,
    fetches: u64,
}

struct Reporter {
    config: PathBuf,
    state: Mutex<State>,
    shared: Arc<Shared>,
}

static REPORTER: OnceLock<Reporter> = OnceLock::new();
static MARKS: LazyLock<Mutex<Marks>> = LazyLock::new(Mutex::default);
/// 0 unknown, 1 off, 2 on.
static DETECTION: AtomicU8 = AtomicU8::new(0);
static FLUSHING: AtomicBool = AtomicBool::new(false);

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

fn base() -> &'static str {
    option_env!("THISCORD_API_URL")
        .unwrap_or("http://localhost:3000")
        .trim_end_matches('/')
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

/// Called once diagnostics are initialized. An enabled directive remembered
/// from an earlier run starts recording and probing right away, so the
/// minutes before the next join are covered.
pub fn start(app: &tauri::AppHandle) {
    if let Ok(config) = app.path().app_config_dir() {
        start_at(config.join("voice-report.json"));
    }
}

fn start_at(config: PathBuf) {
    let reporter = Reporter {
        config,
        state: Mutex::default(),
        shared: Arc::default(),
    };
    if REPORTER.set(reporter).is_err() {
        return;
    }
    let reporter = REPORTER.get().expect("set above");
    if let Some(directive) = load(&reporter.config) {
        let mut state = lock(&reporter.state);
        reporter.confirm(&mut state, directive);
    }
}

/// Bounded read; missing, damaged, disabled or stale files fail closed.
fn load(path: &Path) -> Option<Directive> {
    let mut data = Vec::new();
    fs::File::open(path)
        .and_then(|file| file.take(DIRECTIVE_BYTES).read_to_end(&mut data))
        .ok()?;
    let persisted = serde_json::from_slice::<Persisted>(&data).ok();
    let now = unix_now();
    let fresh = persisted.filter(|p| {
        p.directive.enabled
            && p.fetched_unix <= now + 24 * 60 * 60
            && now.saturating_sub(p.fetched_unix) <= STALE.as_secs()
    });
    if fresh.is_none() {
        let _ = fs::remove_file(path);
    }
    fresh.map(|p| p.directive)
}

fn persist(path: &Path, directive: &Directive) {
    let Some(parent) = path.parent() else {
        return;
    };
    let Ok(data) = serde_json::to_vec(&Persisted {
        directive: directive.clone(),
        fetched_unix: unix_now(),
    }) else {
        return;
    };
    let temporary = path.with_extension("tmp");
    let _ = fs::create_dir_all(parent)
        .and_then(|()| fs::write(&temporary, data))
        .and_then(|()| fs::rename(&temporary, path));
}

impl Reporter {
    fn arm(&self, state: &mut State) {
        if state.armed {
            return;
        }
        let generation = self.shared.generation.fetch_add(1, Ordering::AcqRel) + 1;
        let (sender, receiver) = mpsc::sync_channel(QUEUE);
        let shared = self.shared.clone();
        let spawned = std::thread::Builder::new()
            .name("thiscord-voice-report".into())
            .spawn(move || record(receiver, &shared, generation));
        if spawned.is_ok() {
            diagnostics::tap(Some(sender));
            state.armed = true;
        }
    }

    /// The account is watched: keep recording, probe, send what is waiting.
    fn confirm(&self, state: &mut State, directive: Directive) {
        self.shared
            .observe
            .store(voice_report::observe_secs(&directive), Ordering::Release);
        self.arm(state);
        state.provisional_since = None;
        if state.probe.is_none() || state.probe_target != directive.stun {
            state.probe = None;
            state.probe = Some(crate::native_probe::start(directive.stun.clone()));
            state.probe_target = directive.stun;
        }
        let waiting = {
            let mut pending = lock(&self.shared.pending);
            pending.0 = true;
            pending.1.take()
        };
        if let Some(report) = waiting {
            spool(&report);
        }
    }

    /// Stops recording and probing and drops everything held in memory.
    fn disarm(&self, state: &mut State) {
        diagnostics::tap(None);
        self.shared.generation.fetch_add(1, Ordering::AcqRel);
        *lock(&self.shared.pending) = (false, None);
        state.armed = false;
        state.provisional_since = None;
        state.probe = None;
        state.probe_target = None;
        crate::native_probe::clear();
    }

    /// The account is not watched (any more): also forget what is on disk.
    fn forget(&self, state: &mut State) {
        self.disarm(state);
        let _ = fs::remove_file(&self.config);
        for (_, path) in spooled() {
            let _ = fs::remove_file(path);
        }
    }
}

/// Called at the start of every voice join with the session token. Arms
/// provisionally while the directive is unknown, so the first join after
/// being watched is captured, then asks the server in the background.
pub fn session(token: &str) {
    let Some(reporter) = REPORTER.get() else {
        return;
    };
    if token.len() != 43 {
        return;
    }
    let fetch = {
        let mut state = lock(&reporter.state);
        state.token = Some(token.to_owned());
        if !state.armed {
            reporter
                .shared
                .observe
                .store(DEFAULT_OBSERVE_SECS, Ordering::Release);
            reporter.arm(&mut state);
            state.provisional_since = state.armed.then(Instant::now);
        } else if state.provisional_since.is_some() {
            // Still unconfirmed: the grace counts from the latest join.
            state.provisional_since = Some(Instant::now());
        }
        state.fetches += 1;
        state.fetches
    };
    let token = token.to_owned();
    tauri::async_runtime::spawn(async move {
        let answer = directive(&token).await;
        drop(token);
        let Some(reporter) = REPORTER.get() else {
            return;
        };
        let since = {
            let mut state = lock(&reporter.state);
            // A later join's answer wins.
            if state.fetches != fetch {
                return;
            }
            match answer {
                Answer::Watched(directive) => {
                    persist(&reporter.config, &directive);
                    reporter.confirm(&mut state, directive);
                    None
                }
                Answer::NotWatched => {
                    reporter.forget(&mut state);
                    return;
                }
                Answer::Unknown => state.provisional_since,
            }
        };
        let Some(since) = since else {
            flush();
            return;
        };
        // Nothing was learned: provisional recording ends after a short grace.
        tokio::time::sleep_until((since + PROVISIONAL).into()).await;
        let mut state = lock(&reporter.state);
        if state.provisional_since == Some(since) {
            reporter.disarm(&mut state);
        }
    });
}

enum Answer {
    Watched(Directive),
    NotWatched,
    Unknown,
}

async fn directive(token: &str) -> Answer {
    let Ok(client) = reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()
    else {
        return Answer::Unknown;
    };
    let Ok(response) = client
        .get(format!("{}{DIRECTIVE_PATH}", base()))
        .bearer_auth(token)
        .send()
        .await
    else {
        return Answer::Unknown;
    };
    let status = response.status().as_u16();
    if matches!(status, 401 | 403) {
        return Answer::NotWatched;
    }
    if !response.status().is_success()
        || response
            .content_length()
            .is_some_and(|length| length > DIRECTIVE_BYTES)
    {
        return Answer::Unknown;
    }
    let Ok(body) = response.bytes().await else {
        return Answer::Unknown;
    };
    if body.len() as u64 > DIRECTIVE_BYTES {
        return Answer::Unknown;
    }
    match serde_json::from_slice::<Directive>(&body) {
        Ok(directive) if directive.enabled => Answer::Watched(directive),
        Ok(_) => Answer::NotWatched,
        Err(_) => Answer::Unknown,
    }
}

/// The recorder thread: tapped events in, finished episodes out.
fn record(receiver: mpsc::Receiver<diagnostics::Tapped>, shared: &Shared, generation: u64) {
    let mut recorder = Recorder::new(shared.observe.load(Ordering::Acquire));
    loop {
        recorder.set_observe(shared.observe.load(Ordering::Acquire));
        let finished = match receiver.recv_timeout(Duration::from_secs(1)) {
            Ok(tapped) => recorder.event(tapped.instant, tapped.at, tapped.name, tapped.details),
            Err(mpsc::RecvTimeoutError::Timeout) => recorder.tick(Instant::now()),
            // Disarmed: whatever was recorded is dropped.
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
        };
        recorder.lost(diagnostics::tap_lost());
        if let Some(episode) = finished {
            if shared.generation.load(Ordering::Acquire) != generation {
                return;
            }
            let t0 = episode.started;
            let (network, machine) = crate::native_probe::windows(t0);
            let activity = lock(&MARKS).since(t0);
            let mut environment = crate::native_probe::environment();
            environment.activity_detection = match DETECTION.load(Ordering::Acquire) {
                1 => Some(false),
                2 => Some(true),
                _ => None,
            };
            let report = voice_report::assemble(
                episode,
                Client {
                    version: env!("CARGO_PKG_VERSION"),
                    platform: std::env::consts::OS,
                },
                network,
                machine,
                activity,
                environment,
            );
            let confirmed = {
                let mut pending = lock(&shared.pending);
                if !pending.0 {
                    pending.1 = Some(report.clone());
                }
                pending.0
            };
            if confirmed {
                spool(&report);
                flush();
            }
        }
    }
}

fn spool_directory() -> Option<PathBuf> {
    diagnostics::directory().ok().map(|d| d.join("reports"))
}

/// Spooled reports, oldest first.
fn spooled() -> Vec<(u64, PathBuf)> {
    let Some(directory) = spool_directory() else {
        return Vec::new();
    };
    let Ok(entries) = fs::read_dir(&directory) else {
        return Vec::new();
    };
    let mut files: Vec<(u64, PathBuf)> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name();
            let stem = name.to_str()?.strip_suffix(".json")?;
            let number = stem
                .bytes()
                .all(|b| b.is_ascii_digit())
                .then(|| stem.parse().ok())??;
            let metadata = fs::symlink_metadata(entry.path()).ok()?;
            metadata.is_file().then(|| (number, entry.path()))
        })
        .collect();
    files.sort();
    files
}

/// Writes a report to `diagnostics/reports/<unix_ms>.json`, keeping the newest five.
fn spool(report: &Report) {
    let Some(directory) = spool_directory() else {
        return;
    };
    let Ok(data) = serde_json::to_vec(report) else {
        return;
    };
    if fs::create_dir_all(&directory).is_err() {
        return;
    }
    let mut stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    while directory.join(format!("{stamp}.json")).exists() {
        stamp += 1;
    }
    let path = directory.join(format!("{stamp}.json"));
    let temporary = directory.join(format!("{stamp}.tmp"));
    if fs::write(&temporary, data)
        .and_then(|()| fs::rename(&temporary, &path))
        .is_err()
    {
        let _ = fs::remove_file(&temporary);
    }
    let files = spooled();
    for (_, old) in files.iter().take(files.len().saturating_sub(SPOOLED)) {
        let _ = fs::remove_file(old);
    }
}

enum Sent {
    Done,
    /// Refused for good: it will never be accepted.
    Refused,
    Retry,
}

/// Uploads spooled reports in the background, oldest first. Without a token,
/// or when the server cannot take them now, they stay for the next join.
fn flush() {
    let Some(token) = REPORTER
        .get()
        .and_then(|reporter| lock(&reporter.state).token.clone())
    else {
        return;
    };
    if FLUSHING.swap(true, Ordering::AcqRel) {
        return;
    }
    tauri::async_runtime::spawn(async move {
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(20))
            .build();
        if let Ok(client) = client {
            // Reports spooled while uploading are picked up by the next pass.
            'passes: for _ in 0..4 {
                let files = spooled();
                if files.is_empty() {
                    break;
                }
                for (_, path) in files {
                    let Some(body) = read_report(&path) else {
                        let _ = fs::remove_file(&path);
                        continue;
                    };
                    match upload(&client, &token, body).await {
                        Sent::Done | Sent::Refused => {
                            let _ = fs::remove_file(&path);
                        }
                        Sent::Retry => break 'passes,
                    }
                }
            }
        }
        FLUSHING.store(false, Ordering::Release);
    });
}

/// A spooled file that is still a valid, bounded report.
fn read_report(path: &Path) -> Option<Vec<u8>> {
    let mut data = Vec::new();
    fs::File::open(path)
        .ok()?
        .take(MAX_REPORT_BYTES as u64 + 1)
        .read_to_end(&mut data)
        .ok()?;
    if data.len() > MAX_REPORT_BYTES {
        return None;
    }
    let report: Report = serde_json::from_slice(&data).ok()?;
    report.validate().ok()?;
    Some(data)
}

async fn upload(client: &reqwest::Client, token: &str, body: Vec<u8>) -> Sent {
    let response = client
        .post(format!("{}{REPORTS_PATH}", base()))
        .bearer_auth(token)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body)
        .send()
        .await;
    match response {
        Ok(response) if response.status().is_success() => Sent::Done,
        Ok(response) if matches!(response.status().as_u16(), 400 | 403 | 413) => Sent::Refused,
        _ => Sent::Retry,
    }
}

/// The detected game or launcher label, from `native_activity` after each scan.
/// Only the matched display label; never a process name.
pub fn activity(label: Option<String>) {
    lock(&MARKS).set(Instant::now(), label);
}

/// Whether the user lets the app detect running games at all.
pub fn activity_detection(enabled: bool) {
    DETECTION.store(if enabled { 2 } else { 1 }, Ordering::Release);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remembered_directives_fail_closed() {
        let directory =
            std::env::temp_dir().join(format!("thiscord-voice-report-{}", rand::random::<u64>()));
        fs::create_dir_all(&directory).unwrap();
        let path = directory.join("voice-report.json");
        assert_eq!(load(&path), None);
        let directive = Directive {
            enabled: true,
            observe_secs: 120,
            stun: Some("stun.example.test:3478".into()),
        };
        persist(&path, &directive);
        assert_eq!(load(&path), Some(directive.clone()));
        let old = Persisted {
            directive: directive.clone(),
            fetched_unix: unix_now() - STALE.as_secs() - 1,
        };
        fs::write(&path, serde_json::to_vec(&old).unwrap()).unwrap();
        assert_eq!(load(&path), None);
        assert!(!path.exists(), "a stale directive is deleted");
        persist(
            &path,
            &Directive {
                enabled: false,
                ..directive
            },
        );
        assert_eq!(load(&path), None);
        fs::write(&path, vec![b' '; 8 * 1024]).unwrap();
        assert_eq!(load(&path), None);
        fs::remove_dir_all(directory).unwrap();
    }

    /// Manual end-to-end check against a running backend, never hardcoded:
    /// build with `THISCORD_API_URL` pointing at it and pass the session token
    /// of a watched account in `THISCORD_REPORT_TOKEN`. Plays one failed and
    /// one working join into the diagnostics, then waits for the report to be
    /// recorded, probed, spooled and uploaded. Look for it in `/admin`.
    #[test]
    #[ignore]
    fn live_report_reaches_the_server() {
        let token = std::env::var("THISCORD_REPORT_TOKEN").expect("THISCORD_REPORT_TOKEN");
        let directory =
            std::env::temp_dir().join(format!("thiscord-live-report-{}", rand::random::<u64>()));
        diagnostics::initialize(directory.join("diagnostics"), directory.join("preference"))
            .unwrap();
        start_at(directory.join("voice-report.json"));
        let step = |ms: u64, name: &'static str, details: serde_json::Value| {
            std::thread::sleep(Duration::from_millis(ms));
            diagnostics::event(name, details);
        };
        session(&token);
        step(0, "voice_attempt_started", serde_json::json!({}));
        step(
            2_000,
            "voice_attempt_finished",
            serde_json::json!({"reason":"offer_timeout","retryable":true,"failed":true,"stage":"offer"}),
        );
        step(
            0,
            "voice_retry_wait",
            serde_json::json!({"reason":"offer_timeout","delay_ms":1_000}),
        );
        step(1_000, "voice_attempt_started", serde_json::json!({}));
        step(
            200,
            "voice_signaling_connected",
            serde_json::json!({"elapsed_ms":200}),
        );
        step(
            100,
            "voice_offer_received",
            serde_json::json!({"elapsed_ms":300}),
        );
        step(
            50,
            "voice_answer_created",
            serde_json::json!({"elapsed_ms":350}),
        );
        step(10, "voice_candidate", serde_json::json!({"kind":"host"}));
        step(300, "voice_candidate", serde_json::json!({"kind":"srflx"}));
        step(
            10,
            "voice_answer_sent",
            serde_json::json!({"elapsed_ms":670,"gathering_wait_ms":320}),
        );
        step(400, "voice_media_connected", serde_json::json!({}));
        assert!(
            REPORTER.get().is_some_and(|r| lock(&r.shared.pending).0),
            "the server must answer that this account is watched"
        );
        // Two probe windows of the call, then the user leaves.
        step(
            25_000,
            "voice_attempt_finished",
            serde_json::json!({"reason":"cancelled","retryable":false,"failed":false,"stage":"active"}),
        );
        // The episode ends without a new attempt; the report is then uploaded.
        let deadline = Instant::now() + voice_report::ENDED_AFTER + Duration::from_secs(30);
        let mut spooled_once = false;
        while Instant::now() < deadline {
            let waiting = !spooled().is_empty();
            if spooled_once && !waiting && !FLUSHING.load(Ordering::Acquire) {
                break;
            }
            spooled_once |= waiting;
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(spooled_once, "a report must have been spooled");
        assert!(spooled().is_empty(), "the server must have answered");
        let _ = fs::remove_dir_all(directory);
    }
}
