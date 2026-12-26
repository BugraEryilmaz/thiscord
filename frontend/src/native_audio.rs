//! Control-only IPC. Device samples remain on native threads.
use std::sync::Mutex;
use tauri::{Emitter, Manager, State};
use tauri_plugin_global_shortcut::{GlobalShortcutExt, ShortcutState};
use thiscord_frontend::audio::{self, AudioEngine, Command};
use thiscord_shared::audio::*;

pub struct AudioState {
    pub engine: AudioEngine,
    file_lock: Mutex<Option<AudioSettings>>,
    /// The latest joined room whose speaker levels are saved under another
    /// scope: a private or group call's conversation (stable across calls).
    volume_scope: Mutex<Option<(thiscord_shared::GuildId, thiscord_shared::GuildId)>>,
}
impl Default for AudioState {
    fn default() -> Self {
        Self {
            engine: AudioEngine::new(),
            file_lock: Mutex::new(None),
            volume_scope: Mutex::new(None),
        }
    }
}
impl AudioState {
    pub fn set_volume_scope(
        &self,
        room: thiscord_shared::GuildId,
        saved_as: Option<thiscord_shared::GuildId>,
    ) {
        if let Ok(mut scope) = self.volume_scope.lock() {
            *scope = saved_as.map(|saved_as| (room, saved_as));
        }
    }
    /// Where `room`'s speaker levels are saved; the room itself for guilds.
    fn saved_volume_scope(&self, room: thiscord_shared::GuildId) -> thiscord_shared::GuildId {
        self.volume_scope
            .lock()
            .ok()
            .and_then(|scope| *scope)
            .filter(|(joined, _)| *joined == room)
            .map_or(room, |(_, saved_as)| saved_as)
    }
}
/// The push-to-talk key currently registered, so a changed key unregisters
/// the old one. Held across unregister/register to serialize them.
static PTT: Mutex<Option<tauri_plugin_global_shortcut::Shortcut>> = Mutex::new(None);
#[tauri::command]
pub async fn audio_diagnostics_enabled() -> Result<bool, String> {
    tauri::async_runtime::spawn_blocking(audio::diagnostics::enabled)
        .await
        .map_err(|_| "Diagnostics settings task failed")?
}
#[tauri::command]
pub async fn audio_diagnostics_enable(enabled: bool) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || audio::diagnostics::set_enabled(enabled))
        .await
        .map_err(|_| "Diagnostics settings task failed")?
}
#[tauri::command]
pub async fn audio_diagnostics_folder(state: State<'_, AudioState>) -> Result<(), String> {
    // Does not send a worker command: usable even when that worker is hung.
    state.engine.diagnostic_snapshot();
    let directory = audio::diagnostics::directory()?;
    tauri::async_runtime::spawn_blocking(move || {
        std::fs::create_dir_all(&directory).map_err(|_| "Cannot create diagnostics folder")?;
        open::that(directory).map_err(|_| "Cannot open diagnostics folder".to_string())
    })
    .await
    .map_err(|_| "Cannot open diagnostics folder")?
}
async fn command(engine: AudioEngine, command: Command) -> Result<AudioStatus, String> {
    tauri::async_runtime::spawn_blocking(move || engine.command(command))
        .await
        .map_err(|_| "Audio worker stopped")?
}
#[tauri::command]
pub async fn audio_devices() -> Result<Vec<AudioDevice>, String> {
    tauri::async_runtime::spawn_blocking(audio::devices)
        .await
        .map_err(|_| "Device scan failed")?
}
fn load_settings(
    app: &tauri::AppHandle,
    cached: &mut Option<AudioSettings>,
) -> Result<AudioSettings, String> {
    if let Some(settings) = cached {
        return Ok(settings.clone());
    }
    let path = app
        .path()
        .app_config_dir()
        .map_err(|_| "Settings directory unavailable")?
        .join("audio.json");
    let settings = if path.exists() {
        if std::fs::metadata(&path)
            .map_err(|_| "Cannot read audio settings")?
            .len()
            > 16384
        {
            return Err("Audio settings file is too large".into());
        }
        serde_json::from_slice::<AudioSettings>(
            &std::fs::read(path).map_err(|_| "Cannot read audio settings")?,
        )
        .map_err(|_| "Invalid audio settings file")?
    } else {
        AudioSettings::default()
    };
    settings.validate()?;
    *cached = Some(settings.clone());
    Ok(settings)
}
#[tauri::command]
pub async fn audio_load(app: tauri::AppHandle) -> Result<AudioSettings, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AudioState>();
        let mut cached = state.file_lock.lock().map_err(|_| "Settings unavailable")?;
        load_settings(&app, &mut cached)
    })
    .await
    .map_err(|_| "Settings task failed")?
}
#[tauri::command]
pub async fn audio_current(app: tauri::AppHandle) -> Result<AudioSettings, String> {
    audio_load(app).await
}

/// All entry points toggle the latest native state, never a WebView snapshot.
#[tauri::command]
pub async fn audio_toggle(app: tauri::AppHandle, action: AudioToggle) -> Result<(), String> {
    // Tighten gates immediately even while a device/model save holds file_lock.
    // Only the serialized change below can relax them or persist preferences.
    if let Ok(mut settings) = app
        .state::<crate::native_voice::VoiceState>()
        .settings
        .lock()
        .map(|s| s.clone())
    {
        action.apply(&mut settings);
        audio_restrict(app.clone(), app.state(), settings)?;
    }
    let (before, after) = change_settings(app.clone(), None, Some(action), None).await?;
    // The main window plays one confirmation cue per toggle, from any entry point.
    let controls = |s: &AudioSettings| thiscord_frontend::voice_cues::Controls {
        muted: s.muted,
        deafened: s.deafened,
    };
    let _ = app.emit_to(
        "main",
        thiscord_frontend::voice_cues::TOGGLED_EVENT,
        thiscord_frontend::voice_cues::Toggled {
            before: controls(&before),
            after: controls(&after),
        },
    );
    Ok(())
}
#[tauri::command]
pub fn audio_restrict(
    app: tauri::AppHandle,
    state: State<'_, AudioState>,
    settings: AudioSettings,
) -> Result<(), String> {
    settings.validate()?;
    state.engine.restrict(&settings);
    if settings.deafened {
        app.state::<crate::native_soundboard::SoundboardState>()
            .silenced();
        crate::native_screen::screen_stop(app.state::<crate::native_screen::ScreenState>());
        app.state::<crate::native_screen::ScreenState>().roster(&[]);
    }
    Ok(())
}
#[tauri::command]
pub async fn audio_save(app: tauri::AppHandle, settings: AudioSettings) -> Result<(), String> {
    settings.validate()?;
    change_settings(app, Some(settings), None, None)
        .await
        .map(|_| ())
}
pub async fn remote_save(
    app: tauri::AppHandle,
    settings: AudioSettings,
    expected: AudioSettings,
    connection: thiscord_frontend::audio::connection::Connection,
) -> Result<(), String> {
    settings.validate()?;
    change_settings(app, Some(settings), None, Some((expected, connection)))
        .await
        .map(|_| ())
}
async fn change_settings(
    app: tauri::AppHandle,
    requested: Option<AudioSettings>,
    action: Option<AudioToggle>,
    remote: Option<(
        AudioSettings,
        thiscord_frontend::audio::connection::Connection,
    )>,
) -> Result<(AudioSettings, AudioSettings), String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AudioState>();
        let mut cached = state.file_lock.lock().map_err(|_| "Settings unavailable")?;
        let previous = load_settings(&app, &mut cached)?;
        if let Some((expected, connection)) = remote {
            validate_remote_settings(&previous, &expected, &connection)?;
        }
        let settings = merge_settings(&previous, requested, action);
        state.engine.restrict(&settings);
        if settings.deafened {
            crate::native_screen::screen_stop(app.state::<crate::native_screen::ScreenState>());
            app.state::<crate::native_screen::ScreenState>().roster(&[]);
        }
        let voice = app.state::<crate::native_voice::VoiceState>();
        let shortcut_changed = (previous.mode != settings.mode
            || previous.global_push_to_talk != settings.global_push_to_talk)
            && state.engine.command(Command::Peek)?.running;
        if shortcut_changed && let Err(error) = register_ptt(&app, &settings) {
            let _ = register_ptt(&app, &previous);
            return Err(error);
        }
        // Apply controls before disk I/O: a failed save must not leave a mic unmuted.
        if let Err(error) = state.engine.command(settings_command(&previous, &settings)) {
            // A failed command must never relax a previously active restriction.
            // Keep any newly applied safety gate visible to subsequent saves.
            let mut safe = previous.clone();
            safe.muted |= settings.muted;
            safe.deafened |= settings.deafened;
            state.engine.restrict(&safe);
            if let Ok(mut configuration) = voice.settings.lock() {
                configuration.muted = safe.muted;
                configuration.deafened = safe.deafened;
            }
            *cached = Some(safe);
            if shortcut_changed {
                if state.engine.command(Command::Peek).is_ok_and(|s| s.running) {
                    // Do not replace a newer session's shortcut after cancellation.
                    if voice.settings.lock().is_ok_and(|current| {
                        current.mode == previous.mode
                            && current.global_push_to_talk == previous.global_push_to_talk
                    }) {
                        let _ = register_ptt(&app, &previous);
                    }
                } else {
                    unregister_ptt(&app);
                }
            }
            return Err(error);
        }
        if let Ok(mut configuration) = voice.settings.lock() {
            *configuration = settings.clone();
        }
        *cached = Some(settings.clone());
        let directory = app
            .path()
            .app_config_dir()
            .map_err(|_| "Settings directory unavailable")?;
        std::fs::create_dir_all(&directory).map_err(|_| "Cannot create settings directory")?;
        let data = serde_json::to_vec_pretty(&settings).map_err(|_| "Invalid settings")?;
        std::fs::write(directory.join("audio.json.tmp"), data)
            .map_err(|_| "Cannot save audio settings")?;
        std::fs::rename(
            directory.join("audio.json.tmp"),
            directory.join("audio.json"),
        )
        .map_err(|_| "Cannot save audio settings")?;
        Ok((previous, settings))
    })
    .await
    .map_err(|_| "Settings task failed")?
}

fn validate_remote_settings(
    previous: &AudioSettings,
    expected: &AudioSettings,
    connection: &thiscord_frontend::audio::connection::Connection,
) -> Result<(), String> {
    if !connection.active() {
        return Err("Voice connection ended".into());
    }
    if previous != expected {
        return Err("Audio settings changed on the desktop. Refresh and try again.".into());
    }
    Ok(())
}

/// Playback options alone neither pause the microphone nor clear what waits.
fn settings_command(previous: &AudioSettings, settings: &AudioSettings) -> Command {
    let same = AudioSettings {
        playout: previous.playout,
        ..settings.clone()
    };
    if settings != previous && same == *previous {
        Command::Playout(settings.playout)
    } else {
        Command::Settings(settings.clone())
    }
}

fn merge_settings(
    previous: &AudioSettings,
    requested: Option<AudioSettings>,
    action: Option<AudioToggle>,
) -> AudioSettings {
    let mut settings = requested.unwrap_or_else(|| previous.clone());
    // Device/processing saves cannot undo controls from the overlay or hotkeys.
    settings.muted = previous.muted;
    settings.deafened = previous.deafened;
    if let Some(action) = action {
        action.apply(&mut settings);
    }
    settings
}

#[cfg(test)]
mod control_tests {
    use super::*;
    #[test]
    fn remote_edits_reject_stale_settings_and_closed_connections() {
        let connection = thiscord_frontend::audio::connection::Connection::default();
        let expected = AudioSettings::default();
        assert!(validate_remote_settings(&expected, &expected, &connection).is_ok());
        let changed = AudioSettings {
            input: Some("new microphone".into()),
            ..expected.clone()
        };
        assert!(validate_remote_settings(&changed, &expected, &connection).is_err());
        let muted = merge_settings(&expected, None, Some(AudioToggle::Mute));
        assert!(validate_remote_settings(&muted, &expected, &connection).is_err());
        connection.close();
        assert!(validate_remote_settings(&expected, &expected, &connection).is_err());
    }
    #[test]
    fn only_playback_options_skip_the_full_settings_change() {
        let before = AudioSettings::default();
        let mut after = before.clone();
        assert!(matches!(
            settings_command(&before, &after),
            Command::Settings(_)
        ));
        after.playout.max_packets = 40;
        assert!(matches!(
            settings_command(&before, &after),
            Command::Playout(p) if p.max_packets == 40
        ));
        after.muted = true;
        assert!(matches!(
            settings_command(&before, &after),
            Command::Settings(_)
        ));
    }
    #[test]
    fn stale_device_saves_cannot_undo_toggles_and_toggles_preserve_devices() {
        let before = AudioSettings::default();
        let muted = merge_settings(&before, None, Some(AudioToggle::Mute));
        let deafened = merge_settings(&muted, None, Some(AudioToggle::Deafen));
        let mut stale = before;
        stale.input = Some("new microphone".into());
        let saved = merge_settings(&deafened, Some(stale), None);
        assert!(saved.muted && saved.deafened);
        assert_eq!(saved.input.as_deref(), Some("new microphone"));
        let restored = merge_settings(&saved, None, Some(AudioToggle::Deafen));
        assert!(restored.muted && !restored.deafened);
        assert_eq!(restored.input, saved.input);
    }
}
#[tauri::command]
pub async fn audio_test(
    app: tauri::AppHandle,
    settings: AudioSettings,
    microphone: bool,
) -> Result<AudioStatus, String> {
    settings.validate()?;
    let update_state = app.state::<crate::native_update::UpdateState>();
    let _admission = update_state
        .voice_admission
        .try_lock()
        .map_err(|_| "Wait for the update or voice connection to finish")?;
    if microphone {
        register_ptt(&app, &settings)?;
    }
    let start_app = app.clone();
    let result = tauri::async_runtime::spawn_blocking(move || {
        let state = start_app.state::<AudioState>();
        let mut cached = state.file_lock.lock().map_err(|_| "Settings unavailable")?;
        let current = load_settings(&start_app, &mut cached)?;
        let mut settings = settings;
        settings.muted = current.muted;
        settings.deafened = current.deafened;
        state.engine.command(Command::Start {
            settings,
            microphone,
        })
    })
    .await
    .map_err(|_| "Audio worker stopped")?;
    if result.is_err() {
        drop_ptt_key(&app);
    }
    result
}
#[tauri::command]
pub async fn audio_stop(
    app: tauri::AppHandle,
    state: State<'_, AudioState>,
) -> Result<AudioStatus, String> {
    drop_ptt_key(&app);
    command(state.engine.clone(), Command::Stop).await
}
#[tauri::command]
pub async fn audio_status(
    app: tauri::AppHandle,
    state: State<'_, AudioState>,
    quality: Option<bool>,
) -> Result<AudioStatus, String> {
    // Omitted means the full report, preserving older callers and remote support.
    let request = if quality == Some(false) {
        Command::Peek
    } else {
        Command::Status
    };
    let mut result = command(state.engine.clone(), request).await?;
    result.ui_performance = crate::native_performance::snapshot();
    result.soundboard = app
        .state::<crate::native_soundboard::SoundboardState>()
        .shown();
    if !result.running
        && crate::native_voice::voice_status(app.state()).is_ok_and(|s| s.channel_id.is_none())
    {
        drop_ptt_key(&app);
    }
    Ok(result)
}
#[tauri::command]
pub async fn audio_debug_start(
    app: tauri::AppHandle,
    state: State<'_, AudioState>,
) -> Result<AudioStatus, String> {
    let parent = app
        .path()
        .app_local_data_dir()
        .map_err(|_| "Recording directory unavailable")?
        .join("audio-debug");
    command(state.engine.clone(), Command::DebugStart(parent)).await
}
#[tauri::command]
pub async fn audio_debug_stop(state: State<'_, AudioState>) -> Result<AudioStatus, String> {
    command(state.engine.clone(), Command::DebugStop).await
}
#[tauri::command]
pub async fn audio_debug_folder(state: State<'_, AudioState>) -> Result<(), String> {
    let status = command(state.engine.clone(), Command::Peek).await?;
    let recording = status.recording.ok_or("No diagnostic recording yet")?;
    if recording.active || recording.saving {
        return Err("Stop recording and wait for files to finish saving".into());
    }
    tauri::async_runtime::spawn_blocking(move || {
        open::that(recording.directory).map_err(|_| "Cannot open recording folder".to_string())
    })
    .await
    .map_err(|_| "Cannot open recording folder")?
}

/// Graceful shutdown gives the independent writer time to finalize WAV headers.
/// The writer also checkpoints headers during recording for interrupted exits.
pub fn finish_recording_on_exit(app: &tauri::AppHandle) {
    let engine = &app.state::<AudioState>().engine;
    engine.notify(Command::Stop);
    let started = std::time::Instant::now();
    while started.elapsed() < std::time::Duration::from_secs(3) {
        if let Ok(status) = engine.command(Command::Peek)
            && status.recording.is_none_or(|r| !r.active && !r.saving)
        {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}
pub fn start_voice(
    app: &tauri::AppHandle,
    guild: thiscord_shared::GuildId,
    connection: audio::connection::Connection,
    settings: AudioSettings,
    outgoing: tokio::sync::mpsc::Sender<thiscord_frontend::audio::outgoing::EncodedFrame>,
    microphone: bool,
) -> Result<AudioStatus, String> {
    let state = app.state::<AudioState>();
    let mut cached = state.file_lock.lock().map_err(|_| "Settings unavailable")?;
    let current = load_settings(app, &mut cached)?;
    let mut settings = settings;
    settings.muted = current.muted;
    settings.deafened = current.deafened;
    settings.playout = current.playout;
    audio::voice_control::publish_start_settings(
        &connection,
        &app.state::<crate::native_voice::VoiceState>().settings,
        &settings,
    )?;
    let path = app
        .path()
        .app_config_dir()
        .map_err(|_| "Settings directory unavailable")?
        .join("speaker-volumes.json");
    // A missing, corrupt or oversized level file never keeps voice from starting.
    let volumes = audio::volumes::Store::load_or_default(&path)
        .profile_saved_as(guild, state.saved_volume_scope(guild));
    state.engine.command(Command::VoiceStart {
        volumes,
        connection,
        settings,
        outgoing,
        microphone,
    })
}
#[tauri::command]
pub async fn audio_volume(
    app: tauri::AppHandle,
    stream: usize,
    gain: f32,
    target: Option<SpeakerVolumeTarget>,
) -> Result<AudioStatus, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AudioState>();
        let _guard = state.file_lock.lock().map_err(|_| "Settings unavailable")?;
        let path = app
            .path()
            .app_config_dir()
            .map_err(|_| "Settings directory unavailable")?
            .join("speaker-volumes.json");
        // Read before applying, as before: a file that cannot be read now
        // rejects the change (the slider snaps back, nothing plays louder), and
        // a corrupt file is replaced instead of failing every change.
        let mut store = target
            .map(|_| audio::volumes::Store::load_for_save(&path))
            .transpose()?;
        let status = state.engine.command(Command::Volume {
            stream,
            gain,
            target,
        })?;
        if let (Some(store), Some(target)) = (&mut store, target) {
            let saved = SpeakerVolumeTarget {
                guild_id: state.saved_volume_scope(target.guild_id),
                ..target
            };
            store.save(&path, saved, gain)?;
        }
        Ok(status)
    })
    .await
    .map_err(|_| "Settings task failed")?
}
#[tauri::command]
pub async fn audio_pressed(
    state: State<'_, AudioState>,
    pressed: bool,
) -> Result<AudioStatus, String> {
    command(state.engine.clone(), Command::Pressed(pressed)).await
}
#[tauri::command]
pub async fn audio_webrtc_probe() -> Result<String, String> {
    static BUSY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if BUSY.swap(true, std::sync::atomic::Ordering::AcqRel) {
        return Err("A WebRTC test is already running".into());
    }
    let result = audio::transport::probe().await;
    BUSY.store(false, std::sync::atomic::Ordering::Release);
    result
}

fn release_ptt(
    app: &tauri::AppHandle,
    current: &mut Option<tauri_plugin_global_shortcut::Shortcut>,
) {
    if let Some(key) = current.take() {
        let _ = app.global_shortcut().unregister(key);
    }
    app.state::<AudioState>()
        .engine
        .notify(Command::Pressed(false));
}
/// Unregisters the push-to-talk key without signaling a release.
fn drop_ptt_key(app: &tauri::AppHandle) {
    take_ptt_key(app);
}
/// Unregisters the push-to-talk key without signaling a release; true when one
/// was registered (a running push-to-talk call that `refresh_ptt` restores).
pub fn take_ptt_key(app: &tauri::AppHandle) -> bool {
    let key = PTT.lock().unwrap_or_else(|e| e.into_inner()).take();
    if let Some(key) = key {
        let _ = app.global_shortcut().unregister(key);
    }
    key.is_some()
}
pub fn unregister_ptt(app: &tauri::AppHandle) {
    release_ptt(app, &mut PTT.lock().unwrap_or_else(|e| e.into_inner()));
}
/// Re-registers push-to-talk for a running call after the key changed; a no-op
/// without running audio or global push-to-talk.
pub fn refresh_ptt(app: &tauri::AppHandle) -> Result<(), String> {
    let state = app.state::<AudioState>();
    if !state.engine.command(Command::Peek)?.running {
        return Ok(());
    }
    let settings = app
        .state::<crate::native_voice::VoiceState>()
        .settings
        .lock()
        .map_err(|_| "Settings unavailable")?
        .clone();
    register_ptt(app, &settings)
}
pub fn register_ptt(app: &tauri::AppHandle, settings: &AudioSettings) -> Result<(), String> {
    let wanted = settings.global_push_to_talk && settings.mode == TransmitMode::PushToTalk;
    // Only global push-to-talk depends on the configured key.
    let key = if wanted {
        crate::native_shortcuts::push_to_talk(app)?
    } else {
        None
    };
    let mut current = PTT.lock().unwrap_or_else(|e| e.into_inner());
    release_ptt(app, &mut current);
    // Without a key, push-to-talk uses the in-app hold button only.
    let Some(key) = key else {
        return Ok(());
    };
    {
        #[cfg(target_os = "linux")]
        if std::env::var_os("WAYLAND_DISPLAY").is_some() {
            return Err(
                "Global push-to-talk needs an X11 session. Use the in-app hold button on Wayland."
                    .into(),
            );
        }
        app.global_shortcut().on_shortcut(key,|app,_,event|{app.state::<AudioState>().engine.notify(Command::Pressed(event.state==ShortcutState::Pressed));}).map_err(|_|"Cannot register the push-to-talk key. Check OS shortcut permissions or another app using it.")?;
        *current = Some(key);
    }
    Ok(())
}
