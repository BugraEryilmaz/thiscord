//! Bounded, asynchronous local diagnostics. Never pass frames, credentials or account data.
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc,
    },
    time::{SystemTime, UNIX_EPOCH},
};

const LIMIT: u64 = 2 * 1024 * 1024;
const COPIES: usize = 3;
static LOGGER: OnceLock<Logger> = OnceLock::new();

pub fn initialize(directory: PathBuf, preference: PathBuf) -> Result<(), String> {
    if LOGGER.get().is_some() {
        return Ok(());
    }
    let logger = Logger::new(directory, preference);
    let restored = logger.restore();
    let _ = LOGGER.set(logger);
    application_details();
    // Do not log panic payloads: they can contain arbitrary application data.
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        // Never block a panic on the logger lock or capture stacks while off.
        if LOGGER
            .get()
            .is_some_and(|logger| logger.active.try_lock().is_ok_and(|s| s.is_some()))
        {
            let location = info.location().map(|l| serde_json::json!({"file":Path::new(l.file()).file_name().and_then(|s|s.to_str()),"line":l.line()}));
            let stack: String = std::backtrace::Backtrace::force_capture()
                .to_string()
                .chars()
                .take(8000)
                .collect();
            event(
                "panic",
                serde_json::json!({"location":location,"thread":std::thread::current().name(),"stack":stack}),
            );
        }
        previous(info);
    }));
    restored
}

fn application_details() {
    event(
        "diagnostic_logging_started",
        serde_json::json!({"version":env!("CARGO_PKG_VERSION"),"os":std::env::consts::OS,"arch":std::env::consts::ARCH,"pid":std::process::id(),"logical_cpus":std::thread::available_parallelism().ok().map(|n|n.get()),"cpal":"0.18.2","deep_filter":cfg!(feature="deep-filter"),"neural_echo":cfg!(feature="neural-echo")}),
    );
}

pub fn directory() -> Result<PathBuf, String> {
    LOGGER
        .get()
        .map(|logger| logger.directory.clone())
        .ok_or_else(|| "Audio diagnostics could not be initialized".into())
}

/// Fixed diagnostic files only; no recordings, arbitrary paths or recursive traversal.
/// Rotation can race the snapshot, so missing generations are harmless.
pub fn export() -> Result<Vec<thiscord_shared::remote_audio::DiagnosticFile>, String> {
    export_directory(&directory()?)
}
fn export_directory(
    directory: &Path,
) -> Result<Vec<thiscord_shared::remote_audio::DiagnosticFile>, String> {
    let mut files = Vec::new();
    for index in (0..COPIES).rev() {
        let name = if index == 0 {
            "audio-diagnostics.jsonl".to_owned()
        } else {
            format!("audio-diagnostics.{index}.jsonl")
        };
        let path = directory.join(&name);
        let metadata = match fs::symlink_metadata(&path) {
            Ok(value) => value,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => return Err("Cannot read diagnostic logs".into()),
        };
        if !metadata.is_file() || metadata.file_type().is_symlink() || metadata.len() > LIMIT {
            return Err("Invalid diagnostic log file".into());
        }
        let mut bytes = Vec::new();
        File::open(path)
            .and_then(|file| file.take(LIMIT).read_to_end(&mut bytes))
            .map_err(|_| "Cannot read diagnostic logs")?;
        files.push(thiscord_shared::remote_audio::DiagnosticFile {
            name,
            contents: String::from_utf8_lossy(&bytes).into_owned(),
        });
    }
    Ok(files)
}

pub fn enabled() -> Result<bool, String> {
    let logger = LOGGER.get().ok_or("Audio diagnostics unavailable")?;
    Ok(logger
        .active
        .lock()
        .map_err(|_| "Diagnostics settings unavailable")?
        .is_some())
}

pub fn set_enabled(enabled: bool) -> Result<(), String> {
    let logger = LOGGER.get().ok_or("Audio diagnostics unavailable")?;
    logger.set_enabled(enabled)?;
    if enabled {
        application_details();
    }
    Ok(())
}

/// Call only on control/background threads, never from a realtime callback.
pub fn event(name: &'static str, details: serde_json::Value) {
    let logger = LOGGER.get();
    if TAPPED.load(Ordering::Acquire) {
        match logger.filter(|logger| logger.collecting()) {
            Some(logger) => {
                tap_send(name, details.clone());
                logger.event(name, details);
            }
            None => tap_send(name, details),
        }
        return;
    }
    let Some(logger) = logger else {
        return;
    };
    logger.event(name, details);
}

pub(super) fn collecting() -> bool {
    TAPPED.load(Ordering::Acquire) || LOGGER.get().is_some_and(Logger::collecting)
}

/// One event as the tap receives it.
#[derive(Debug)]
pub struct Tapped {
    /// Wall clock when the event was produced.
    pub at: SystemTime,
    /// Monotonic clock when the event was produced.
    pub instant: std::time::Instant,
    pub name: &'static str,
    pub details: serde_json::Value,
}

/// The one cheap check every event pays while no tap is installed.
static TAPPED: AtomicBool = AtomicBool::new(false);
static TAP: Mutex<Option<mpsc::SyncSender<Tapped>>> = Mutex::new(None);
static TAP_LOST: AtomicU64 = AtomicU64::new(0);

/// Installs (`Some`) or removes (`None`) a second consumer of every event,
/// independent of the user's file log. While installed, lazy snapshots are
/// produced even with the file log off. Sends never block: a full or busy
/// queue drops the event and counts it (see [`tap_lost`]).
pub fn tap(sender: Option<mpsc::SyncSender<Tapped>>) {
    let mut slot = TAP.lock().unwrap_or_else(|e| e.into_inner());
    TAPPED.store(sender.is_some(), Ordering::Release);
    TAP_LOST.store(0, Ordering::Relaxed);
    // Dropping the previous sender lets its receiver see the disconnect.
    *slot = sender;
}

/// Events the tap had to drop since the last call.
pub fn tap_lost() -> u64 {
    TAP_LOST.swap(0, Ordering::Relaxed)
}

fn tap_send(name: &'static str, details: serde_json::Value) {
    // Never wait for `tap()` on a control thread.
    let Ok(slot) = TAP.try_lock() else {
        TAP_LOST.fetch_add(1, Ordering::Relaxed);
        return;
    };
    let Some(sender) = slot.as_ref() else {
        return;
    };
    let tapped = Tapped {
        at: SystemTime::now(),
        instant: std::time::Instant::now(),
        name,
        details,
    };
    if sender.try_send(tapped).is_err() {
        TAP_LOST.fetch_add(1, Ordering::Relaxed);
    }
}

/// Like [`event`], but builds the details only while logging is on, so periodic
/// snapshots cost nothing on audio threads when diagnostics are off.
pub fn event_with(name: &'static str, details: impl FnOnce() -> serde_json::Value) {
    if collecting() {
        event(name, details());
    }
}

/// Lazy numeric snapshots: opt-out performs no serialization or writer work.
pub fn quality(snapshot: impl FnOnce() -> thiscord_shared::audio::AudioQuality) {
    let logger = LOGGER.get();
    if !TAPPED.load(Ordering::Acquire) {
        if let Some(logger) = logger {
            logger.quality(snapshot);
        }
        return;
    }
    let mut quality = snapshot();
    // The tap gets the call-wide record only; per-stream records stay in the file log.
    let streams = std::mem::take(&mut quality.streams);
    tap_send("voice_quality", serde_json::json!(quality));
    if let Some(logger) = logger.filter(|logger| logger.collecting()) {
        quality.streams = streams;
        logger.write_quality(quality);
    }
}

struct Logger {
    directory: PathBuf,
    preference: PathBuf,
    active: Mutex<Option<Session>>,
}

impl Logger {
    fn collecting(&self) -> bool {
        self.active.try_lock().is_ok_and(|s| s.is_some())
    }
    fn quality(&self, snapshot: impl FnOnce() -> thiscord_shared::audio::AudioQuality) {
        if !self.collecting() {
            return;
        }
        self.write_quality(snapshot());
    }
    fn write_quality(&self, mut quality: thiscord_shared::audio::AudioQuality) {
        let streams = std::mem::take(&mut quality.streams);
        self.event("voice_quality", serde_json::json!(quality));
        // Each record stays below the existing 16 KiB limit even at room capacity.
        for stream in streams.into_iter().take(super::mixer::MAX_STREAMS) {
            self.event("voice_stream_quality", serde_json::json!(stream));
        }
    }
    fn new(directory: PathBuf, preference: PathBuf) -> Self {
        Self {
            directory,
            preference,
            active: Mutex::new(None),
        }
    }

    fn restore(&self) -> Result<(), String> {
        // Bound reads and fail closed for missing, unreadable or damaged settings.
        let mut data = Vec::new();
        let opted_in = File::open(&self.preference)
            .and_then(|file| file.take(16).read_to_end(&mut data))
            .is_ok()
            && data == b"true";
        if opted_in {
            *self
                .active
                .lock()
                .map_err(|_| "Diagnostics settings unavailable")? =
                Some(Session::start(&self.directory)?);
        }
        Ok(())
    }

    fn set_enabled(&self, enabled: bool) -> Result<(), String> {
        let mut active = self
            .active
            .lock()
            .map_err(|_| "Diagnostics settings unavailable")?;
        let next = if enabled && active.is_none() {
            Some(Session::start(&self.directory)?)
        } else {
            None
        };
        let parent = self
            .preference
            .parent()
            .ok_or("Invalid diagnostics settings path")?;
        fs::create_dir_all(parent).map_err(|_| "Cannot create settings directory")?;
        let temporary = self.preference.with_extension("tmp");
        fs::write(
            &temporary,
            if enabled {
                b"true".as_slice()
            } else {
                b"false".as_slice()
            },
        )
        .and_then(|()| fs::rename(temporary, &self.preference))
        .map_err(|_| "Cannot save diagnostics settings")?;
        if !enabled {
            // Drop joins the writer: no queued records can leak into a later session,
            // and no writes remain in flight when the command succeeds.
            active.take();
        } else if next.is_some() {
            *active = next;
        }
        Ok(())
    }

    fn event(&self, name: &'static str, details: serde_json::Value) {
        // Settings and disk operations must never stall audio control threads.
        let Ok(active) = self.active.try_lock() else {
            return;
        };
        let Some(session) = active.as_ref() else {
            return;
        };
        let line = serde_json::json!({"unix_ms":SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis(),"event":name,"details":details}).to_string();
        // Bound each record as well as queue depth and retained disk usage.
        let line = if line.len() <= 16 * 1024 {
            line
        } else {
            serde_json::json!({"event":name,"details_omitted":"record too large"}).to_string()
        };
        if session.sender.as_ref().unwrap().try_send(line).is_err() {
            session.lost.fetch_add(1, Ordering::Relaxed);
        }
    }
}

struct Session {
    sender: Option<mpsc::SyncSender<String>>,
    stopped: Arc<AtomicBool>,
    lost: Arc<AtomicU64>,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl Session {
    fn start(directory: &Path) -> Result<Self, String> {
        fs::create_dir_all(directory).map_err(|_| "Cannot create audio diagnostics folder")?;
        let mut writer =
            Writer::new(directory.to_owned()).map_err(|_| "Cannot open audio diagnostics log")?;
        let (sender, rx) = mpsc::sync_channel::<String>(512);
        let stopped = Arc::new(AtomicBool::new(false));
        let lost = Arc::new(AtomicU64::new(0));
        let stop = stopped.clone();
        let dropped = lost.clone();
        let worker = std::thread::Builder::new()
            .name("thiscord-audio-log".into())
            .spawn(move || {
                while let Ok(line) = rx.recv() {
                    if stop.load(Ordering::Acquire) {
                        break;
                    }
                    let lost = dropped.swap(0, Ordering::Relaxed);
                    if lost > 0 {
                        let _ = writer.write(&format!(
                            "{{\"event\":\"diagnostic_queue_overflow\",\"dropped\":{lost}}}"
                        ));
                    }
                    if writer.write(&line).is_err() {
                        dropped.fetch_add(1, Ordering::Relaxed);
                    }
                }
            })
            .map_err(|_| "Cannot start audio diagnostics writer")?;
        Ok(Self {
            sender: Some(sender),
            stopped,
            lost,
            worker: Some(worker),
        })
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Release);
        self.sender.take();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

struct Writer {
    directory: PathBuf,
    file: Option<File>,
    bytes: u64,
}
impl Writer {
    fn new(directory: PathBuf) -> std::io::Result<Self> {
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(directory.join("audio-diagnostics.jsonl"))?;
        let bytes = file.metadata()?.len();
        Ok(Self {
            directory,
            file: Some(file),
            bytes,
        })
    }
    fn write(&mut self, line: &str) -> std::io::Result<()> {
        if self.bytes + line.len() as u64 + 1 > LIMIT {
            self.file.take();
            let oldest = self
                .directory
                .join(format!("audio-diagnostics.{}.jsonl", COPIES - 1));
            if oldest.exists() {
                fs::remove_file(oldest)?;
            }
            for i in (1..COPIES).rev() {
                let from = self.directory.join(if i == 1 {
                    "audio-diagnostics.jsonl".into()
                } else {
                    format!("audio-diagnostics.{}.jsonl", i - 1)
                });
                if from.exists() {
                    fs::rename(
                        from,
                        self.directory.join(format!("audio-diagnostics.{i}.jsonl")),
                    )?;
                }
            }
            self.bytes = 0;
        }
        if self.file.is_none() {
            self.file = Some(
                OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(self.directory.join("audio-diagnostics.jsonl"))?,
            );
        }
        let file = self.file.as_mut().expect("file opened above");
        writeln!(file, "{line}")?;
        file.flush()?;
        self.bytes += line.len() as u64 + 1;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temporary() -> PathBuf {
        std::env::temp_dir().join(format!(
            "thiscord-logging-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ))
    }

    #[test]
    fn export_contains_only_bounded_technical_log_generations() {
        let root = temporary();
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("audio-diagnostics.jsonl"), "current\n").unwrap();
        fs::write(root.join("audio-diagnostics.1.jsonl"), "previous\n").unwrap();
        fs::write(root.join("microphone.wav"), "private recording").unwrap();
        fs::write(root.join("audio.json"), "preferences").unwrap();
        let exported = export_directory(&root).unwrap();
        assert_eq!(exported.len(), 2);
        assert_eq!(exported[0].contents, "previous\n");
        assert_eq!(exported[1].contents, "current\n");
        File::create(root.join("audio-diagnostics.2.jsonl"))
            .unwrap()
            .set_len(LIMIT + 1)
            .unwrap();
        assert!(export_directory(&root).is_err());
        fs::remove_dir_all(root).unwrap();
    }

    fn wait_for(directory: &Path, marker: &str) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !fs::read_to_string(directory.join("audio-diagnostics.jsonl"))
            .unwrap_or_default()
            .contains(marker)
        {
            assert!(
                std::time::Instant::now() < deadline,
                "diagnostic event was not written"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    #[test]
    fn quality_logs_all_slots_in_bounded_identity_free_records() {
        let root = temporary();
        let directory = root.join("logs");
        let logger = Logger::new(directory.clone(), root.join("diagnostics.json"));
        logger.set_enabled(true).unwrap();
        logger.quality(|| thiscord_shared::audio::AudioQuality {
            streams: (0..super::super::mixer::MAX_STREAMS)
                .map(|slot| thiscord_shared::audio::StreamQuality {
                    slot,
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        });
        logger.event("quality_complete", serde_json::json!({}));
        wait_for(&directory, "quality_complete");
        logger.set_enabled(false).unwrap();
        let text = fs::read_to_string(directory.join("audio-diagnostics.jsonl")).unwrap();
        let mut streams = 0;
        for line in text.lines() {
            assert!(line.len() < 16 * 1024);
            let value: serde_json::Value = serde_json::from_str(line).unwrap();
            if value["event"] == "voice_stream_quality" {
                streams += 1;
            }
            assert!(value.get("details_omitted").is_none());
        }
        assert_eq!(streams, super::super::mixer::MAX_STREAMS);
        for forbidden in [
            "account_id",
            "guild_id",
            "payload",
            "token",
            "sdp",
            "model_path",
            "endpoint_id",
            "credential",
        ] {
            assert!(!text.contains(forbidden));
        }
        drop(logger);
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn opt_in_persists_and_disable_stops_writes_without_deleting_logs() {
        let root = temporary();
        let directory = root.join("logs");
        let preference = root.join("config/diagnostics.json");
        let logger = Logger::new(directory.clone(), preference.clone());
        logger.restore().unwrap();
        logger.quality(|| panic!("opt-out must not request a snapshot"));
        logger.event("off_by_default", serde_json::json!({}));
        assert!(!root.exists());
        logger.set_enabled(true).unwrap();
        logger.event("first_session", serde_json::json!({}));
        wait_for(&directory, "first_session");
        drop(logger);

        let logger = Logger::new(directory.clone(), preference.clone());
        logger.restore().unwrap();
        assert!(logger.active.lock().unwrap().is_some());
        logger.event("after_restart", serde_json::json!({}));
        wait_for(&directory, "after_restart");
        for _ in 0..1000 {
            logger.event("queued", serde_json::json!({}));
        }
        logger.set_enabled(false).unwrap();
        logger.quality(|| panic!("disabled writer must stay stopped"));
        let file = directory.join("audio-diagnostics.jsonl");
        let before = fs::read(&file).unwrap();
        logger.event("disabled_event", serde_json::json!({}));
        assert_eq!(before, fs::read(&file).unwrap());
        drop(logger);

        let logger = Logger::new(directory.clone(), preference);
        logger.restore().unwrap();
        assert!(logger.active.lock().unwrap().is_none());
        logger.set_enabled(true).unwrap();
        logger.event("reenabled", serde_json::json!({}));
        wait_for(&directory, "reenabled");
        logger.set_enabled(false).unwrap();
        let log = fs::read_to_string(file).unwrap();
        assert!(log.contains("first_session"));
        assert!(!log.contains("off_by_default"));
        assert!(!log.contains("disabled_event"));
        assert!(!log[before.len()..].contains("queued"));
        drop(logger);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn invalid_preferences_and_failed_saves_do_not_enable_logging() {
        let root = temporary();
        fs::create_dir_all(&root).unwrap();
        let preference = root.join("diagnostics.json");
        fs::write(&preference, "invalid").unwrap();
        let logger = Logger::new(root.join("logs"), preference);
        logger.restore().unwrap();
        assert!(logger.active.lock().unwrap().is_none());
        assert!(!logger.directory.exists());
        fs::create_dir(root.join("diagnostics.tmp")).unwrap();
        assert!(logger.set_enabled(true).is_err());
        assert!(logger.active.lock().unwrap().is_none());
        fs::remove_dir(root.join("diagnostics.tmp")).unwrap();
        logger.set_enabled(true).unwrap();
        fs::create_dir(root.join("diagnostics.tmp")).unwrap();
        assert!(logger.set_enabled(false).is_err());
        assert!(logger.active.lock().unwrap().is_some());
        assert_eq!(fs::read(&logger.preference).unwrap(), b"true");
        drop(logger);
        fs::remove_dir_all(root).unwrap();
    }

    /// One test owns the process-wide tap; other tests' events are filtered by name.
    #[test]
    fn tap_receives_events_and_snapshots_without_the_file_log_and_never_blocks() {
        let mine = |rx: &mpsc::Receiver<Tapped>| {
            rx.try_iter()
                .filter(|t| t.name.starts_with("tap_test_") || t.name == "voice_quality")
                .collect::<Vec<_>>()
        };
        let (tx, rx) = mpsc::sync_channel(64);
        tap(Some(tx));
        assert!(collecting());
        let before = SystemTime::now();
        event("tap_test_plain", serde_json::json!({"n":1}));
        let mut built = false;
        event_with("tap_test_lazy", || {
            built = true;
            serde_json::json!({"n":2})
        });
        assert!(built, "a tap must make lazy details");
        quality(|| thiscord_shared::audio::AudioQuality {
            capture_blocks: 4242,
            streams: vec![thiscord_shared::audio::StreamQuality::default(); 3],
            ..Default::default()
        });
        let received = mine(&rx);
        let plain = received
            .iter()
            .find(|t| t.name == "tap_test_plain")
            .unwrap();
        assert_eq!(plain.details["n"], 1);
        assert!(plain.at >= before);
        assert!(received.iter().any(|t| t.name == "tap_test_lazy"));
        let snapshot = received
            .iter()
            .find(|t| t.name == "voice_quality" && t.details["capture_blocks"] == 4242)
            .expect("quality snapshot reaches the tap");
        assert_eq!(snapshot.details["streams"], serde_json::json!([]));

        // A full queue drops and counts instead of blocking.
        let (tx, rx) = mpsc::sync_channel(1);
        tap(Some(tx));
        for _ in 0..3 {
            event("tap_test_overflow", serde_json::json!({}));
        }
        assert!(tap_lost() >= 2);
        assert!(mine(&rx).len() <= 1);

        // Removing the tap disconnects its receiver and restores the cheap path.
        tap(None);
        assert!(rx.recv().is_err() || rx.recv().is_err());
        event("tap_test_after", serde_json::json!({}));
        if LOGGER.get().is_none() {
            assert!(!collecting());
            event_with("tap_test_after", || panic!("no consumer: nothing to build"));
            quality(|| panic!("no consumer: no snapshot"));
        }
    }

    #[test]
    fn rotation_preserves_recent_logs_across_restart_and_bounds_disk_use() {
        let directory = std::env::temp_dir().join(format!(
            "thiscord-log-test-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&directory).unwrap();
        let mut writer = Writer::new(directory.clone()).unwrap();
        for i in 0..5 {
            writer.bytes = LIMIT;
            writer.write(&format!("{{\"sequence\":{i}}}")).unwrap();
        }
        drop(writer);
        Writer::new(directory.clone())
            .unwrap()
            .write("{\"restart\":true}")
            .unwrap();
        assert_eq!(fs::read_dir(&directory).unwrap().count(), COPIES);
        let latest = fs::read_to_string(directory.join("audio-diagnostics.jsonl")).unwrap();
        assert!(latest.contains("\"sequence\":4"));
        assert!(latest.contains("restart"));
        fs::remove_dir_all(directory).unwrap();
    }
}
