//! Automatic voice diagnostic reports for accounts an instance owner or admin
//! watches (`docs/diagnostic-reports.md`). The person is never asked anything
//! and sees no UI: the server's directive arms a diagnostics tap, a recorder
//! thread turns join episodes into reports, and reports are spooled and
//! uploaded in the background.
//!
//! Everything recorded, remembered and waiting to be sent belongs to one
//! account, the one the server named in its last directive answer. Signing
//! out, an answer naming another account and "not watched" all delete it, in
//! memory and on disk, and a report is uploaded only with a session token
//! whose own directive answer named that account.
//!
//! The session token stays in memory only and is never logged. Nothing here
//! blocks `voice_join` or an audio thread: work happens on the recorder
//! thread, on the file thread and on the Tauri async runtime, and the state
//! lock `voice_join` takes is never held across file or network work.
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
use thiscord_shared::{
    AccountId,
    diagnostics::{
        DEFAULT_OBSERVE_SECS, DIRECTIVE_PATH, Directive, MAX_REPORT_BYTES, REPORTS_PATH, Report,
    },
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
    /// The session token of the latest join whose directive answer named
    /// `account`; the only token reports are uploaded with.
    token: Option<String>,
    /// The watched account everything recorded, remembered and spooled
    /// belongs to. `None` while armed provisionally.
    account: Option<AccountId>,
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
    /// File work, done by [`files`] in the order it was decided.
    jobs: mpsc::Sender<Job>,
}

enum Job {
    /// Remember the directive, then spool a report that waited for it.
    Keep(Directive, Option<Report>),
    /// A finished report of the given arming.
    Spool(Report, u64),
    /// Delete the remembered directive and every unsent report.
    Wipe,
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
    let (jobs, queued) = mpsc::channel();
    let reporter = Reporter {
        config,
        state: Mutex::default(),
        shared: Arc::default(),
        jobs,
    };
    if REPORTER.set(reporter).is_err() {
        return;
    }
    let reporter = REPORTER.get().expect("set above");
    let _ = std::thread::Builder::new()
        .name("thiscord-voice-report-files".into())
        .spawn(move || files(&queued, reporter));
    match load(&reporter.config) {
        Some(directive) => {
            reporter.confirm(&mut lock(&reporter.state), &directive);
        }
        // Unsent reports without the directive that names their account.
        None => {
            let _ = reporter.jobs.send(Job::Wipe);
        }
    }
}

/// The one thread that writes and deletes the remembered directive and the
/// spool, a job at a time in the order the jobs were decided under the state
/// lock. No file work runs under that lock or on an async worker.
fn files(queued: &mpsc::Receiver<Job>, reporter: &Reporter) {
    for job in queued {
        match job {
            Job::Keep(directive, waiting) => {
                persist(&reporter.config, &directive);
                if let (Some(report), Some(account)) = (waiting, directive.account_id) {
                    spool(&report, account);
                }
            }
            Job::Spool(report, generation) => {
                // Read together: the account only changes with the generation,
                // both under the state lock. Disarmed since the report
                // finished: it belongs to nobody any more.
                let account = {
                    let state = lock(&reporter.state);
                    (reporter.shared.generation.load(Ordering::Acquire) == generation)
                        .then_some(state.account)
                        .flatten()
                };
                let Some(account) = account else {
                    continue;
                };
                spool(&report, account);
            }
            Job::Wipe => {
                let _ = fs::remove_file(&reporter.config);
                if let Some(directory) = spool_directory() {
                    wipe_in(&directory);
                }
                continue;
            }
        }
        flush();
    }
}

/// Bounded read; missing, damaged, disabled, unbound or stale files fail closed.
fn load(path: &Path) -> Option<Directive> {
    let mut data = Vec::new();
    fs::File::open(path)
        .and_then(|file| file.take(DIRECTIVE_BYTES).read_to_end(&mut data))
        .ok()?;
    let persisted = serde_json::from_slice::<Persisted>(&data).ok();
    let now = unix_now();
    let fresh = persisted.filter(|p| {
        p.directive.enabled
            && p.directive.account_id.is_some()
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
        let jobs = self.jobs.clone();
        let spawned = std::thread::Builder::new()
            .name("thiscord-voice-report".into())
            .spawn(move || record(receiver, &shared, generation, &jobs));
        if spawned.is_ok() {
            diagnostics::tap(Some(sender));
            state.armed = true;
        }
    }

    /// The directive's account is watched: keep recording and probe. Returns
    /// a report that finished while the answer was still unknown.
    fn confirm(&self, state: &mut State, directive: &Directive) -> Option<Report> {
        state.account = directive.account_id;
        self.shared
            .observe
            .store(voice_report::observe_secs(directive), Ordering::Release);
        self.arm(state);
        state.provisional_since = None;
        if state.probe.is_none() || state.probe_target != directive.stun {
            state.probe = None;
            state.probe = Some(crate::native_probe::start(directive.stun.clone()));
            state.probe_target = directive.stun.clone();
        }
        let mut pending = lock(&self.shared.pending);
        pending.0 = true;
        pending.1.take()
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
        lock(&MARKS).clear();
    }

    /// Nobody here is watched (any more): also forget the account, its token
    /// and what is on disk.
    fn forget(&self, state: &mut State) {
        self.disarm(state);
        state.account = None;
        state.token = None;
        let _ = self.jobs.send(Job::Wipe);
    }

    /// Applies the server's answer for the join that used `token`. Returns
    /// when provisional recording started if nothing was learned.
    fn answered(&self, state: &mut State, answer: Answer, token: String) -> Option<Instant> {
        match answer {
            Answer::Watched(directive) => {
                // Another account than the one all of this was recorded for:
                // none of it is kept, sent or continued.
                if state.account.is_some() && state.account != directive.account_id {
                    self.forget(state);
                }
                let waiting = self.confirm(state, &directive);
                state.token = Some(token);
                let _ = self.jobs.send(Job::Keep(directive, waiting));
                None
            }
            Answer::NotWatched => {
                self.forget(state);
                None
            }
            Answer::Unknown => state.provisional_since,
        }
    }
}

/// Called when the stored session is cleared. What was recorded for the
/// account that signed out is dropped, on disk too, so none of it can be
/// continued or sent under the next account.
pub fn signed_out() {
    let Some(reporter) = REPORTER.get() else {
        return;
    };
    let mut state = lock(&reporter.state);
    // An answer still on its way belongs to the session that just ended.
    state.fetches += 1;
    reporter.forget(&mut state);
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
        let Some(reporter) = REPORTER.get() else {
            return;
        };
        let unknown = matches!(answer, Answer::Unknown);
        let since = {
            let mut state = lock(&reporter.state);
            // A later join's answer wins, and so does a sign-out.
            if state.fetches != fetch {
                return;
            }
            reporter.answered(&mut state, answer, token)
        };
        let Some(since) = since else {
            // Confirmed by an earlier answer: what waits may still be sent.
            if unknown {
                flush();
            }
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
        Ok(directive) if !directive.enabled => Answer::NotWatched,
        // Without the account there is nothing to bind the recording to.
        Ok(directive) if directive.account_id.is_some() => Answer::Watched(directive),
        _ => Answer::Unknown,
    }
}

/// The recorder thread: tapped events in, finished episodes out.
fn record(
    receiver: mpsc::Receiver<diagnostics::Tapped>,
    shared: &Shared,
    generation: u64,
    jobs: &mpsc::Sender<Job>,
) {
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
            let mut pending = lock(&shared.pending);
            // Disarming bumps the generation before it empties `pending`, so
            // a report of an older arming can never wait here for the next.
            if shared.generation.load(Ordering::Acquire) != generation {
                return;
            }
            if pending.0 {
                drop(pending);
                let _ = jobs.send(Job::Spool(report, generation));
            } else {
                pending.1 = Some(report);
            }
        }
    }
}

fn spool_directory() -> Option<PathBuf> {
    diagnostics::directory().ok().map(|d| d.join("reports"))
}

/// Spooled reports, oldest first, each with the account its name binds it to.
fn spooled() -> Vec<(u64, AccountId, PathBuf)> {
    spool_directory()
        .map(|directory| spooled_in(&directory))
        .unwrap_or_default()
}

fn spooled_in(directory: &Path) -> Vec<(u64, AccountId, PathBuf)> {
    let Ok(entries) = fs::read_dir(directory) else {
        return Vec::new();
    };
    let mut files: Vec<(u64, AccountId, PathBuf)> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name();
            let (stamp, account) = name.to_str()?.strip_suffix(".json")?.split_once('.')?;
            let number = stamp
                .bytes()
                .all(|b| b.is_ascii_digit())
                .then(|| stamp.parse().ok())??;
            let account = account.parse().ok()?;
            let metadata = fs::symlink_metadata(entry.path()).ok()?;
            metadata.is_file().then(|| (number, account, entry.path()))
        })
        .collect();
    files.sort();
    files
}

/// Empties the spool: waiting reports and whatever else is there, such as the
/// temporary file of an interrupted write.
fn wipe_in(directory: &Path) {
    for entry in fs::read_dir(directory).into_iter().flatten().flatten() {
        if fs::symlink_metadata(entry.path()).is_ok_and(|m| m.is_file()) {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// Writes a report to `diagnostics/reports/<unix_ms>.<account>.json`, keeping
/// the newest five. The name is what binds a waiting report to its account:
/// it is uploaded only under that account's confirmed token.
fn spool(report: &Report, account: AccountId) {
    if let Some(directory) = spool_directory() {
        spool_in(&directory, report, account);
    }
}

fn spool_in(directory: &Path, report: &Report, account: AccountId) {
    let Ok(data) = serde_json::to_vec(report) else {
        return;
    };
    if fs::create_dir_all(directory).is_err() {
        return;
    }
    let mut stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    while directory.join(format!("{stamp}.{account}.json")).exists() {
        stamp += 1;
    }
    let path = directory.join(format!("{stamp}.{account}.json"));
    let temporary = directory.join(format!("{stamp}.tmp"));
    if fs::write(&temporary, data)
        .and_then(|()| fs::rename(&temporary, &path))
        .is_err()
    {
        let _ = fs::remove_file(&temporary);
    }
    let files = spooled_in(directory);
    for (_, _, old) in files.iter().take(files.len().saturating_sub(SPOOLED)) {
        let _ = fs::remove_file(old);
    }
}

enum Sent {
    Done,
    /// Refused for good: it will never be accepted.
    Refused,
    Retry,
}

/// File work of an async task, on a blocking thread.
async fn off<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    tauri::async_runtime::spawn_blocking(work).await.ok()
}

/// Uploads spooled reports in the background, oldest first. Without a token
/// that the server answered for the watched account, or when the server
/// cannot take them now, they stay for the next join.
fn flush() {
    let Some(reporter) = REPORTER.get() else {
        return;
    };
    let (token, account) = {
        let state = lock(&reporter.state);
        match (state.token.clone(), state.account) {
            (Some(token), Some(account)) => (token, account),
            _ => return,
        }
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
                // Only this account's: another's waits for its wipe, unsent.
                let mut files = off(spooled).await.unwrap_or_default();
                files.retain(|(_, owner, _)| *owner == account);
                if files.is_empty() {
                    break;
                }
                for (_, _, path) in files {
                    let read = path.clone();
                    let body = off(move || {
                        let body = read_report(&read);
                        if body.is_none() {
                            let _ = fs::remove_file(&read);
                        }
                        body
                    })
                    .await
                    .flatten();
                    let Some(body) = body else {
                        continue;
                    };
                    // Signed out or answered for another account meanwhile:
                    // this token is no longer the one to send with.
                    if lock(&reporter.state).token.as_deref() != Some(token.as_str()) {
                        break 'passes;
                    }
                    match upload(&client, &token, body).await {
                        Sent::Done | Sent::Refused => {
                            off(move || fs::remove_file(path)).await;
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

/// Detection was switched off or its lists changed: labels marked under the
/// earlier settings are forgotten.
pub fn activity_reset() {
    lock(&MARKS).clear();
}

/// Whether the user lets the app detect running games at all.
pub fn activity_detection(enabled: bool) {
    DETECTION.store(if enabled { 2 } else { 1 }, Ordering::Release);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn account(n: u8) -> AccountId {
        format!("00000000-0000-4000-8000-0000000000{n:02}")
            .parse()
            .unwrap()
    }

    /// What is recorded and spooled belongs to one account. An answer for
    /// another account, "not watched" and a sign-out wipe before anything
    /// else, and only a matching answer's token may upload.
    #[test]
    fn recordings_stay_bound_to_one_account() {
        let (jobs, queued) = mpsc::channel();
        let reporter = Reporter {
            config: PathBuf::new(),
            state: Mutex::default(),
            shared: Arc::default(),
            jobs,
        };
        let watched = |n| {
            Answer::Watched(Directive {
                enabled: true,
                account_id: Some(account(n)),
                ..Default::default()
            })
        };
        let generation = || reporter.shared.generation.load(Ordering::Acquire);
        let kept = |n| match queued.try_recv() {
            Ok(Job::Keep(directive, None)) => directive.account_id == Some(account(n)),
            _ => false,
        };
        let mut state = lock(&reporter.state);

        // The first join is recorded before the server answered.
        reporter.arm(&mut state);
        state.provisional_since = Some(Instant::now());
        let provisional = generation();
        assert_eq!(
            reporter.answered(&mut state, Answer::Unknown, "x".into()),
            state.provisional_since
        );
        assert!(state.token.is_none() && queued.try_recv().is_err());
        // The answer adopts that recording and binds the token to the account.
        assert!(
            reporter
                .answered(&mut state, watched(1), "a".into())
                .is_none()
        );
        assert_eq!(
            (state.account, state.token.as_deref()),
            (Some(account(1)), Some("a"))
        );
        assert!(kept(1) && generation() == provisional && state.armed);
        // A failed fetch on a later join changes nothing.
        reporter.answered(&mut state, Answer::Unknown, "a2".into());
        assert_eq!(state.token.as_deref(), Some("a"));
        assert!(queued.try_recv().is_err());

        // Another account answers on this device: the first one's recorder is
        // stale and its files go before anything of the second is kept.
        reporter.answered(&mut state, watched(2), "b".into());
        assert!(matches!(queued.try_recv(), Ok(Job::Wipe)));
        assert!(kept(2) && generation() != provisional && state.armed);
        assert_eq!(
            (state.account, state.token.as_deref()),
            (Some(account(2)), Some("b"))
        );

        // No longer watched: nothing stays.
        reporter.answered(&mut state, Answer::NotWatched, "b".into());
        assert!(matches!(queued.try_recv(), Ok(Job::Wipe)));
        assert!(queued.try_recv().is_err());
        assert_eq!(
            (state.account, state.token.take(), state.armed),
            (None, None, false)
        );
        assert!(!lock(&reporter.shared.pending).0);
    }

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
            account_id: Some(account(1)),
        };
        persist(&path, &directive);
        assert_eq!(load(&path), Some(directive.clone()));
        // A directive that names no account binds nothing.
        persist(
            &path,
            &Directive {
                account_id: None,
                ..directive.clone()
            },
        );
        assert_eq!(load(&path), None);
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

    /// A waiting report is bound to its account by its file name; a file
    /// that names none is not a waiting report.
    #[test]
    fn spooled_reports_name_their_account() {
        let directory =
            std::env::temp_dir().join(format!("thiscord-voice-spool-{}", rand::random::<u64>()));
        let report: Report = serde_json::from_value(serde_json::json!({
            "version": 1, "client_version": "0.1.70", "platform": "windows",
            "started_at": "2026-12-09T20:15:00Z", "duration_ms": 1000, "end": "ended"
        }))
        .unwrap();
        spool_in(&directory, &report, account(1));
        spool_in(&directory, &report, account(2));
        fs::write(directory.join("1765311300000.json"), b"{}").unwrap();
        fs::write(directory.join("1765311300000.nobody.json"), b"{}").unwrap();
        let files = spooled_in(&directory);
        let owners: Vec<_> = files.iter().map(|(_, owner, _)| *owner).collect();
        assert_eq!(owners.len(), 2);
        assert!(owners.contains(&account(1)) && owners.contains(&account(2)));
        for (_, owner, path) in &files {
            let name = path.file_name().unwrap().to_str().unwrap();
            assert!(name.ends_with(&format!(".{owner}.json")));
            assert!(read_report(path).is_some());
        }
        // The newest five stay.
        for _ in 0..6 {
            spool_in(&directory, &report, account(1));
        }
        assert_eq!(spooled_in(&directory).len(), SPOOLED);
        // A wipe leaves nothing, bound to an account or not.
        fs::write(directory.join("1765311300001.tmp"), b"{}").unwrap();
        wipe_in(&directory);
        assert_eq!(fs::read_dir(&directory).unwrap().count(), 0);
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
