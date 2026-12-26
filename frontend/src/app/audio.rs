use super::Ui;
use super::icons::{Glyph, Icon};
use super::shortcuts::ShortcutSettings;
use super::wake::Wake;
use crate::account_client::{desktop, native};
use leptos::prelude::*;
use serde_json::json;
use thiscord_frontend::voice_cues::SelfCue;
use thiscord_shared::{ChannelId, GuildId, audio::*, voice::VoiceStatus};

/// Status poll interval during a call or device test.
const ACTIVE_POLL_MS: f64 = 500.0;
/// Otherwise nothing changes the status unannounced: joining a call or starting a
/// test ends the wait, and global shortcuts and the overlay send `TOGGLED_EVENT`.
/// Only the admin relay of another device's audio must be asked.
const REMOTE_IDLE_POLL_MS: f64 = 2_000.0;
/// Every Nth status poll (2 s at the active 500 ms cadence) requests the full
/// quality report for the connection tooltip and diagnostics; the others fetch
/// only live levels, speaking state and volumes.
const QUALITY_POLL_INTERVAL: u8 = 4;

/// Lightweight replies omit the quality report. Keep the last report while
/// audio keeps running so the tooltip and diagnostics do not blank between
/// detailed polls; a stopped worker clears it.
fn set_audio_status(ui: Ui, mut status: AudioStatus) {
    if status.quality.is_none() && status.running {
        status.quality = ui.audio_status.with_untracked(|previous| {
            previous
                .as_ref()
                .filter(|previous| previous.running)
                .and_then(|previous| previous.quality.clone())
        });
    }
    ui.audio_status.set(Some(status));
}
/// Browser-native voice in the web client; the admin relay keeps its own path.
pub(super) fn browser_voice(ui: Ui) -> bool {
    crate::account_client::web_app() && !ui.audio_control.is_remote()
}
/// Voice can be joined and controlled from this page.
pub(super) fn voice_available(ui: Ui) -> bool {
    desktop() || ui.audio_control.is_remote() || browser_voice(ui)
}
/// Screen and camera publishing. Deafen is audio-only and never blocks it.
pub(super) fn media_publish_allowed(ui: Ui) -> bool {
    let voice = ui.voice.get();
    voice.connected
        && voice
            .participants
            .iter()
            .any(|m| Some(m.slot) == voice.own_slot && m.can_speak && !m.server_muted)
}

#[derive(Clone)]
pub(super) struct VoiceLocation {
    pub guild_id: GuildId,
    pub channel_id: ChannelId,
    pub channel_name: String,
    pub guild_name: String,
    /// Saves speaker levels under this scope instead of `guild_id`: a private
    /// or group call's conversation, while the room stays the call ID.
    pub volume_scope: Option<GuildId>,
}

pub(super) fn join(
    ui: Ui,
    guild: thiscord_shared::permissions::Guild,
    channel: thiscord_shared::permissions::Channel,
) {
    if ui.voice.get_untracked().channel_id == Some(channel.id) {
        ui.selected_channel.set(Some(channel));
        ui.page.set("servers");
        return;
    }
    // The roster shows the room at capacity: explain instead of failing.
    if untrack(|| super::servers::voice_full(ui, channel.id)) {
        ui.status.set("This voice channel is full".into());
        return;
    }
    super::friends::end_call(ui);
    join_location(
        ui,
        VoiceLocation {
            guild_id: guild.id,
            channel_id: channel.id,
            channel_name: channel.name,
            guild_name: guild.name,
            volume_scope: None,
        },
    );
}

pub(super) fn join_location(ui: Ui, location: VoiceLocation) {
    if !voice_available(ui) {
        ui.status.set("Open the desktop app to join voice".into());
        return;
    }
    if ui.voice_joining.get_untracked()
        || ui.voice.get_untracked().channel_id == Some(location.channel_id)
    {
        return;
    }
    let Some(token) = ui.token.get_untracked() else {
        return;
    };
    if browser_voice(ui) {
        // Mobile browsers allow playback only inside the click that joins.
        crate::browser_voice::prime();
    }
    // Armed before the join so a quick connect is never missed. Relayed admin
    // control has no local listener. Calls use their conversation's preference,
    // as their join alerts for others do.
    if !ui.audio_control.is_remote() {
        use thiscord_shared::notifications::Target;
        let target = match location.volume_scope {
            Some(scope) => Target::Conversation {
                conversation_id: thiscord_shared::ids::ConversationId::from_uuid(scope.as_uuid()),
            },
            None => Target::Channel {
                guild_id: location.guild_id,
                channel_id: location.channel_id,
            },
        };
        SELF_JOIN.with(|join| join.borrow_mut().joining(target, location.channel_id));
        // Inside the join click, so mobile browsers allow the cue after connecting.
        super::notifications::prime_sound();
    }
    ui.voice_joining.set(true);
    let settings = ui.audio.get_untracked();
    leptos::task::spawn_local(async move {
        let result = ui.audio_control.invoke::<()>("voice_join", json!({"token":token,"guildId":location.guild_id,"channelId":location.channel_id,"settings":settings,"volumeScope":location.volume_scope})).await;
        ui.voice_joining.set(false);
        if result.is_err() {
            SELF_JOIN.with(|join| join.borrow_mut().cancel());
        }
        if ui.token.get_untracked().as_deref() != Some(&token) {
            return;
        }
        match result {
            Ok(()) => {
                ui.voice_location.set(Some(location));
                if let Ok(status) = ui
                    .audio_control
                    .invoke::<VoiceStatus>("voice_status", json!({}))
                    .await
                {
                    ui.voice.set(status);
                }
            }
            Err(error) => ui.status.set(error),
        }
    });
}

thread_local! {
    /// The join this window started, waiting to connect for its join sound.
    static SELF_JOIN: std::cell::RefCell<thiscord_frontend::voice_cues::SelfJoin> =
        std::cell::RefCell::default();
}
/// Plays your own join sound once the join this window started connects.
fn announce_own_join(ui: Ui) {
    if let Some(target) = ui
        .voice
        .with(|status| SELF_JOIN.with(|join| join.borrow_mut().connected(status)))
    {
        super::notifications::own_voice_join(ui, target);
    }
}

pub(super) fn save(ui: Ui) {
    ui.audio_revision.update(|r| *r = r.wrapping_add(1));
    if ui.audio_saving.get_untracked() {
        return; // The save pump picks up the newest controls after this change.
    }
    ui.audio_saving.set(true);
    leptos::task::spawn_local(async move {
        loop {
            let Some(revision) = ui.audio_revision.try_get_untracked() else {
                return;
            };
            let settings = ui.audio.get_untracked();
            if let Err(error) = ui
                .audio_control
                .invoke::<()>("audio_save", json!({"settings":settings}))
                .await
            {
                if ui.status.is_disposed() {
                    return;
                }
                ui.status.set(error);
                if let Ok(saved) = ui
                    .audio_control
                    .invoke::<AudioSettings>("audio_current", json!({}))
                    .await
                    && !ui.audio_revision.is_disposed()
                    && (ui.audio_control.is_remote()
                        || ui.audio_revision.get_untracked() == revision)
                {
                    ui.audio_control.observe(&saved);
                    ui.audio.set(saved);
                }
                if ui.audio_control.is_remote() {
                    if !ui.audio_saving.is_disposed() {
                        ui.audio_saving.set(false);
                    }
                    return;
                }
            }
            if ui.audio_revision.is_disposed() {
                return;
            }
            if ui.audio_control.is_remote()
                && let Ok(saved) = ui
                    .audio_control
                    .invoke::<AudioSettings>("audio_current", json!({}))
                    .await
            {
                if ui.audio.is_disposed() {
                    return;
                }
                ui.audio_control.observe(&saved);
                if ui.audio_revision.get_untracked() == revision {
                    ui.audio.set(saved);
                }
            }
            if ui.audio_revision.get_untracked() == revision {
                break;
            }
        }
        ui.audio_saving.set(false);
    });
}
fn pressed(pressed: bool) {
    if crate::account_client::web_app() {
        crate::browser_voice::pressed(pressed);
        return;
    }
    leptos::task::spawn_local(async move {
        let _ = native::<AudioStatus>("audio_pressed", json!({"pressed":pressed})).await;
    });
}
/// Text fields, where only shortcuts with a command modifier or function key
/// apply so typing is never captured.
pub(super) fn editable(target: Option<web_sys::EventTarget>) -> bool {
    use leptos::wasm_bindgen::JsCast;
    let Some(element) = target.and_then(|t| t.dyn_into::<web_sys::HtmlElement>().ok()) else {
        return false;
    };
    if element.is_content_editable() {
        return true;
    }
    match element.tag_name().as_str() {
        "TEXTAREA" | "SELECT" => true,
        "INPUT" => element
            .dyn_ref::<web_sys::HtmlInputElement>()
            .is_some_and(|input| {
                !matches!(
                    input.type_().as_str(),
                    "checkbox" | "radio" | "range" | "button" | "submit" | "reset" | "color"
                )
            }),
        _ => false,
    }
}
/// Focused-page shortcuts in the browser: the configured push-to-talk key
/// during calls, and the configured mute/deafen toggles.
fn browser_key(ui: Ui, e: &web_sys::KeyboardEvent, down: bool) {
    use thiscord_frontend::web_shortcuts::Pressed;
    let code = e.code();
    let bindings = crate::browser_voice::shortcut_bindings();
    if !down {
        if bindings
            .push_to_talk
            .as_ref()
            .is_some_and(|ptt| ptt.released_by(&code))
        {
            crate::browser_voice::pressed(false);
        }
        return;
    }
    let pressed_keys = Pressed {
        code: &code,
        control: e.ctrl_key(),
        shift: e.shift_key(),
        alt: e.alt_key(),
        meta: e.meta_key(),
    };
    if bindings
        .push_to_talk
        .as_ref()
        .is_some_and(|ptt| ptt.matches(&pressed_keys))
        && ui
            .audio
            .with_untracked(|a| a.mode == TransmitMode::PushToTalk)
        && ui.voice.with_untracked(|v| v.channel_id.is_some())
    {
        e.prevent_default();
        if !e.repeat() {
            crate::browser_voice::pressed(true);
        }
        return;
    }
    if e.repeat() || e.default_prevented() {
        return;
    }
    if let Some(action) = bindings.action(&pressed_keys, editable(e.target())) {
        e.prevent_default();
        toggle(ui, action);
    } else if bindings.huddles(&pressed_keys, editable(e.target()))
        && ui.voice.with_untracked(|v| v.channel_id.is_some())
    {
        e.prevent_default();
        super::huddles::toggle(ui);
    }
}
pub(super) fn leave(ui: Ui) {
    SELF_JOIN.with(|join| join.borrow_mut().cancel());
    super::friends::end_call(ui);
    leptos::task::spawn_local(async move {
        if let Err(error) = ui
            .audio_control
            .invoke::<()>("voice_leave", json!({}))
            .await
        {
            ui.status.set(error);
        }
    });
}
#[component]
pub(super) fn AudioHost(ui: Ui) -> impl IntoView {
    let (abort, registration) = futures_util::future::AbortHandle::new_pair();
    let local = desktop() || browser_voice(ui);
    Effect::new(move |_| announce_own_join(ui));
    if browser_voice(ui) {
        // Browsers deliver keys only while this page has focus; there are no
        // global shortcuts. Push-to-talk uses the key from Settings → Shortcuts.
        let down = window_event_listener(leptos::ev::keydown, move |e| browser_key(ui, &e, true));
        let up = window_event_listener(leptos::ev::keyup, move |e| browser_key(ui, &e, false));
        on_cleanup(move || {
            down.remove();
            up.remove();
        });
    }
    if desktop() {
        let listener = StoredValue::new_local(None::<crate::account_client::EventListener>);
        on_cleanup(move || listener.set_value(None));
        leptos::task::spawn_local(async move {
            if let Ok(handle) = crate::account_client::listen(
                thiscord_frontend::voice_cues::TOGGLED_EVENT,
                move |event| self_toggled(ui, event),
            )
            .await
                && !listener.is_disposed()
            {
                listener.set_value(Some(handle));
            }
        });
    }
    on_cleanup(move || {
        abort.abort();
        if local {
            leptos::task::spawn_local(async move {
                let _ = ui
                    .audio_control
                    .invoke::<()>("voice_leave", json!({}))
                    .await;
                let _ = ui
                    .audio_control
                    .invoke::<AudioStatus>("audio_stop", json!({}))
                    .await;
            });
        }
    });
    if local {
        let in_call =
            Memo::new(move |_| ui.voice.with(|v| v.channel_id.is_some()) || ui.voice_joining.get());
        let audio_active = Memo::new(move |_| {
            ui.voice.with(|v| v.channel_id.is_some())
                || ui
                    .audio_status
                    .with(|s| s.as_ref().is_some_and(|s| s.running))
        });
        async fn next_poll(wake: &Wake, active: bool, remote: bool) {
            if active {
                wake.wait(ACTIVE_POLL_MS).await;
            } else if remote {
                wake.wait(REMOTE_IDLE_POLL_MS).await;
            } else {
                wake.notified().await;
            }
        }
        let remote = ui.audio_control.is_remote();
        let (voice_wake, audio_wake) = (Wake::default(), Wake::default());
        for (active, wake) in [
            (in_call, voice_wake.clone()),
            (audio_active, audio_wake.clone()),
        ] {
            // At the end as well: the last poll releases the push-to-talk key.
            Effect::new(move |_| {
                active.track();
                wake.notify();
            });
        }
        leptos::task::spawn_local(async move {
            let _ = futures_util::future::Abortable::new(
                async move {
                    // Each loop awaits its own reply before scheduling another poll.
                    // Do not time out and resubmit native invokes: dropping a JS
                    // future does not cancel the queued audio-worker command.
                    let voice = async move {
                        loop {
                            if let Ok(status) = ui
                                .audio_control
                                .invoke::<VoiceStatus>("voice_status", json!({}))
                                .await
                            {
                                if ui.voice.get_untracked().channel_id.is_some()
                                    && status.channel_id.is_none()
                                {
                                    ui.status.set(status.message.clone());
                                }
                                if let Some(channel_id) = status.channel_id {
                                    ui.voice_location.update(|location| {
                                        if let Some(location) = location.as_mut()
                                            && location.channel_id != channel_id
                                        {
                                            location.channel_id = channel_id;
                                            location.channel_name = ui
                                                .server
                                                .get_untracked()
                                                .filter(|s| s.guild.id == location.guild_id)
                                                .and_then(|s| {
                                                    s.channels
                                                        .into_iter()
                                                        .find(|c| c.id == channel_id)
                                                        .map(|c| c.name)
                                                })
                                                .unwrap_or_else(|| {
                                                    crate::i18n::t("Moved voice channel").into()
                                                });
                                        }
                                    });
                                }
                                // Unchanged polls must not re-run every roster/dock subscriber.
                                if ui.voice.with_untracked(|voice| *voice != status) {
                                    ui.voice.set(status);
                                }
                            }
                            next_poll(&voice_wake, in_call.get_untracked(), remote).await;
                        }
                    };
                    let audio = async move {
                        let revision = ui.audio_revision.get_untracked();
                        match ui
                            .audio_control
                            .invoke::<AudioSettings>("audio_load", json!({}))
                            .await
                        {
                            Ok(settings)
                                if ui.audio_revision.get_untracked() == revision
                                    && !ui.audio_saving.get_untracked() =>
                            {
                                ui.audio.set(settings)
                            }
                            Ok(_) => {}
                            Err(error) => ui.status.set(error),
                        }
                        let mut polls: u8 = 0;
                        loop {
                            let detailed = polls == 0;
                            polls = (polls + 1) % QUALITY_POLL_INTERVAL;
                            // The remote relay accepts no arguments and always
                            // returns the full report.
                            let args = if ui.audio_control.is_remote() {
                                json!({})
                            } else {
                                json!({"quality": detailed})
                            };
                            if let Ok(status) = ui
                                .audio_control
                                .invoke::<AudioStatus>("audio_status", args)
                                .await
                            {
                                set_audio_status(ui, status);
                            }
                            let revision = ui.audio_revision.get_untracked();
                            if let Ok(settings) = ui
                                .audio_control
                                .invoke::<AudioSettings>("audio_current", json!({}))
                                .await
                                && !ui.audio_saving.get_untracked()
                                && ui.audio_revision.get_untracked() == revision
                                && ui.audio.with_untracked(|current| *current != settings)
                            {
                                ui.audio.set(settings);
                            }
                            // Without voice or a device test nothing here changes
                            // quickly. Joining or starting a test wakes this loop.
                            next_poll(&audio_wake, audio_active.get_untracked(), remote).await;
                        }
                    };
                    futures_util::future::join(voice, audio).await;
                },
                registration,
            )
            .await;
        });
    }
}
pub(super) fn toggle(ui: Ui, action: AudioToggle) {
    leptos::task::spawn_local(async move {
        // The browser client answers with what changed and plays its cue here;
        // the desktop answers nothing and plays it from the native event, which
        // also covers global shortcuts and the overlay.
        let result = ui
            .audio_control
            .invoke::<Option<thiscord_frontend::voice_cues::Toggled>>(
                "audio_toggle",
                json!({"action":action}),
            )
            .await;
        if ui.status.is_disposed() {
            return;
        }
        match result {
            Ok(Some(toggled)) if browser_voice(ui) => return self_toggled(ui, toggled),
            Ok(_) => {}
            Err(error) => ui.status.set(error),
        }
        if let Ok(settings) = ui
            .audio_control
            .invoke::<AudioSettings>("audio_current", json!({}))
            .await
            && !ui.audio.is_disposed()
        {
            ui.audio.update(|current| {
                current.muted = settings.muted;
                current.deafened = settings.deafened;
            });
        }
    });
}
fn controls(settings: &AudioSettings) -> thiscord_frontend::voice_cues::Controls {
    thiscord_frontend::voice_cues::Controls {
        muted: settings.muted,
        deafened: settings.deafened,
    }
}
/// A native toggle from the voice bar, a global shortcut or the overlay.
fn self_toggled(ui: Ui, event: thiscord_frontend::voice_cues::Toggled) {
    if ui.audio.is_disposed() {
        return;
    }
    if let Some(cue) = SelfCue::for_change(event.before, event.after) {
        play_cue(ui, cue);
    }
    // Show the new state now instead of at the next poll.
    if ui.audio.with_untracked(controls) != event.after {
        ui.audio.update(|current| {
            current.muted = event.after.muted;
            current.deafened = event.after.deafened;
        });
    }
}
thread_local! {
    static CUE_AUDIO: std::cell::RefCell<Option<web_sys::AudioContext>> = const { std::cell::RefCell::new(None) };
    /// The cue still playing, stopped when a quicker toggle starts the next.
    static CUE_PLAYING: std::cell::RefCell<Option<web_sys::AudioBufferSourceNode>> = const { std::cell::RefCell::new(None) };
}
/// Plays a mute/deafen confirmation on this device at the output volume (at
/// most 100%). It plays while deafened: it confirms the toggle itself.
fn play_cue(ui: Ui, cue: SelfCue) {
    let volume = ui.audio.with_untracked(|a| a.output_volume).clamp(0.0, 1.0);
    if volume <= 0.0 {
        return;
    }
    CUE_AUDIO.with(|slot| {
        let mut slot = slot.borrow_mut();
        if slot.is_none() {
            *slot = web_sys::AudioContext::new().ok();
        }
        let Some(context) = slot.as_ref() else {
            return;
        };
        let _ = context.resume();
        let rate = context.sample_rate();
        let samples = cue.render(rate as u32);
        let (Ok(buffer), Ok(source), Ok(gain)) = (
            context.create_buffer(1, samples.len() as u32, rate),
            context.create_buffer_source(),
            context.create_gain(),
        ) else {
            return;
        };
        if buffer.copy_to_channel(&samples, 0).is_err() {
            return;
        }
        source.set_buffer(Some(&buffer));
        gain.gain().set_value(volume);
        if source.connect_with_audio_node(&gain).is_err()
            || gain
                .connect_with_audio_node(&context.destination())
                .is_err()
        {
            return;
        }
        if source.start().is_ok() {
            CUE_PLAYING.with(|playing| {
                if let Some(previous) = playing.borrow_mut().replace(source) {
                    use wasm_bindgen::JsCast;
                    let _ = previous
                        .unchecked_ref::<web_sys::AudioScheduledSourceNode>()
                        .stop();
                    let _ = previous.disconnect();
                }
            });
        }
    });
}
#[component]
fn VoiceControls(ui: Ui) -> impl IntoView {
    let available = move || voice_available(ui);
    // Deafened also silences the microphone; unmuting then undeafens too.
    let mic_off = move || ui.audio.with(|a| a.muted || a.deafened);
    view! {<div class="flex shrink-0 items-center">
        <button class="icon-button" disabled=move ||!available() aria-label=move ||crate::i18n::t("Mute") data-tip=move ||if !available(){crate::i18n::t("Microphone requires desktop")}else if mic_off(){crate::i18n::t("Unmute")}else{crate::i18n::t("Mute")} aria-pressed=mic_off on:click=move |_|toggle(ui, AudioToggle::Mute)>{move||view!{<Icon kind=if mic_off(){Glyph::MicOff}else{Glyph::Mic}/>}}</button>
        <button class="icon-button" disabled=move ||!available() aria-label=move ||crate::i18n::t("Deafen") data-tip=move ||if !available(){crate::i18n::t("Audio requires desktop")}else if ui.audio.get().deafened{crate::i18n::t("Undeafen")}else{crate::i18n::t("Deafen")} aria-pressed=move || ui.audio.get().deafened on:click=move |_|toggle(ui, AudioToggle::Deafen)>{move||view!{<Icon kind=if ui.audio.get().deafened{Glyph::Deafen}else{Glyph::Headphones}/>}}</button>
    </div>}
}
#[component]
pub(super) fn VoiceBar(ui: Ui) -> impl IntoView {
    // Talking while muted: fed by the existing in-call status polls (500 ms).
    let detector = StoredValue::new(thiscord_frontend::voice_cues::MutedSpeech::default());
    let muted_speech = Memo::new(move |_| {
        let raw = ui
            .audio_status
            .with(|s| s.as_ref().map_or(0.0, |s| s.raw_input_level));
        let (controls, push_to_talk, threshold, gain) = ui.audio.with(|a| {
            (
                controls(a),
                a.mode == TransmitMode::PushToTalk,
                a.activation_threshold,
                a.input_gain,
            )
        });
        let mut shown = false;
        detector.update_value(|detector| {
            shown = !ui.audio_control.is_remote()
                && detector.update(
                    js_sys::Date::now(),
                    controls,
                    push_to_talk,
                    threshold,
                    gain,
                    raw,
                );
        });
        shown
    });
    let location = move || {
        let channel = ui.voice.get().channel_id;
        ui.voice_location
            .get()
            .filter(|location| Some(location.channel_id) == channel)
            .map(|location| format!("{} / {}", location.channel_name, location.guild_name))
            .or_else(|| {
                ui.server.get().and_then(|home| {
                    home.channels
                        .iter()
                        .find(|c| Some(c.id) == channel)
                        .map(|c| format!("{} / {}", c.name, home.guild.name))
                })
            })
            .unwrap_or_else(|| "Voice channel".into())
    };
    view! {<aside class="user-dock" aria-label=move || crate::i18n::t("Your account and voice controls")>
        <Show when=move||ui.voice.get().channel_id.is_some()><div class="voice-dock">
            <div class="flex items-center gap-2">
                <span class="text-emerald-400"><Icon kind=Glyph::Signal/></span>
                <div class="min-w-0 flex-1"><button class="voice-health text-sm font-semibold" class:voice-reconnecting=move ||ui.voice.with(|v|v.reconnecting) aria-label=move || crate::i18n::t("Voice connection diagnostics") data-tip=move ||if ui.voice.with(|v|v.reconnecting) {reconnect_tip(ui).into()} else if !ui.voice.get().connected {"Connecting · diagnostics pending".into()} else if browser_voice(ui) {ui.audio_status.track();crate::browser_voice::connection_brief()} else {ui.audio_status.with(|s|thiscord_frontend::audio_quality::brief(s.as_ref().and_then(|s|s.quality.as_ref())))} class:text-emerald-400=move ||ui.voice.with(|v|v.connected && !v.reconnecting) class:text-amber-300=move ||ui.voice.with(|v|!v.connected || v.reconnecting) role="status">{move ||voice_label(ui)}</button><button class="block max-w-full truncate text-left text-xs text-white/60 hover:text-white" data-tip=move || crate::i18n::t("Open call controls") aria-label=move || crate::i18n::t("Open call controls") on:click=move |_|super::servers::open_voice(ui)>{location}</button></div>
                <button class="icon-button danger" aria-label=move || crate::i18n::t("Disconnect voice") data-tip=move || crate::i18n::t("Disconnect") disabled=move ||ui.voice_joining.get() on:click=move |_|leave(ui)><Icon kind=Glyph::Disconnect/></button>
            </div>
            <div class="mt-2 flex items-center gap-2">
                <Show when=move ||!browser_voice(ui)>
                    <super::camera::CameraControls ui=ui/>
                    <super::screen::ScreenControls ui=ui/>
                </Show>
                <Show when=move ||browser_voice(ui)>
                    <super::browser_media::BrowserCameraControls ui=ui/>
                    <super::browser_media::BrowserScreenControls ui=ui/>
                </Show>
                <super::soundboard::SoundboardControls ui=ui/>
                <super::huddles::HuddleControls ui=ui/>
                <button class="icon-button voice-action" aria-label=move || crate::i18n::t("Audio settings") data-tip=move || crate::i18n::t("Audio settings") on:click=move |_|ui.page.set("audio")><Icon kind=Glyph::Sliders/></button>
                <Show when=move||!ui.audio_control.is_remote() && ui.audio.get().mode==TransmitMode::PushToTalk><button class="icon-button voice-action touch-none select-none" aria-label=move || crate::i18n::t("Hold to talk") data-tip=move || crate::i18n::t("Hold to talk") on:pointerdown=move |_|pressed(true) on:pointerup=move |_|pressed(false) on:pointerleave=move |_|pressed(false) on:pointercancel=move |_|pressed(false) on:keydown=move|e|{if matches!(e.key().as_str()," "|"Enter"){e.prevent_default();pressed(true);}} on:keyup=move|_|pressed(false) on:blur=move |_|pressed(false)><Icon kind=Glyph::Mic/></button></Show>
            </div>
        <Show when=move ||muted_speech.get()>
            <div class="mt-2 flex items-center gap-2 rounded-md bg-red-500/15 px-2 py-1 text-xs font-semibold text-red-200" role="status">
                <span class="shrink-0"><Icon kind=Glyph::MicOff/></span>
                <span class="min-w-0 flex-1 truncate">{move || crate::i18n::t("You’re muted")}</span>
                <button class="shrink-0 rounded px-2 py-0.5 text-white hover:bg-white/10" on:click=move |_|toggle(ui, AudioToggle::Mute)>{move || crate::i18n::t("Unmute")}</button>
            </div>
        </Show>
        <super::huddles::HuddleStatus ui=ui/>
        <super::huddles::HuddleShortcut ui=ui/>
        <ResumeNotice ui=ui/>
        <Show when=move ||browser_voice(ui)><BrowserVoiceNotice/><super::browser_media::BrowserMediaError/></Show>
        <super::camera_select::CameraNotice/>
        <Show when=move||ui.audio_status.with(|s|s.as_ref().and_then(|s|s.recording.as_ref()).is_some_and(|r|r.active))>
            <button class="mt-2 rounded bg-red-700 px-3 py-1 text-xs text-white" on:click=move |_|debug_command(ui,"audio_debug_stop")>
                {move||thiscord_frontend::localized_format!(crate::i18n::language(), "● Recording {}s · Stop",ui.audio_status.with(|s|s.as_ref().and_then(|s|s.recording.as_ref()).map_or(0,|r|r.elapsed_ms/1000)))}
            </button>
        </Show>
        </div></Show>
        <div class="dock-account flex min-w-0 items-center gap-2 p-2">
            <button class="dock-profile flex min-w-0 flex-1 items-center gap-2 rounded-lg p-1 text-left hover:bg-white/5" aria-label=move || crate::i18n::t("Your profile") data-tip=move ||ui.account.get().map(|a|format!("{} (@{})",a.display_name,a.username)).unwrap_or_default() on:click=move |_|ui.page.set("profile")>
                <span class="relative shrink-0"><crate::avatar::Avatar name=Signal::derive(move ||ui.account.get().map(|a|a.display_name).unwrap_or_default()) avatar_id=Signal::derive(move ||ui.account.get().and_then(|a|a.avatar_id))/><span class="connection-dot" class:dnd=move ||super::notifications::do_not_disturb(ui) class:connected=move ||ui.socket_status.get()==super::chat::ConnectionStatus::Connected class:connecting=move ||matches!(ui.socket_status.get(),super::chat::ConnectionStatus::Connecting|super::chat::ConnectionStatus::Reconnecting)></span></span>
                <span class="min-w-0"><span class="block truncate text-sm font-semibold">{move ||ui.account.get().map(|a|if a.display_name.is_empty(){a.username}else{a.display_name})}</span><span class="block truncate text-xs text-white/60" role="status">{move ||match super::activity::own(ui).or_else(||super::status::own(ui)) {Some(status) if ui.socket_status.get()==super::chat::ConnectionStatus::Connected => status, _ if ui.socket_status.get()==super::chat::ConnectionStatus::Connected && super::notifications::do_not_disturb(ui) => crate::i18n::t("Do not disturb").to_owned(), _ => ui.socket_status.get().label().to_owned()}}</span></span>
            </button>
            <super::status::StatusButton ui=ui/>
            <VoiceControls ui=ui/>
            <button class="dock-settings icon-button shrink-0" aria-label=move || crate::i18n::t("Settings") data-tip=move || crate::i18n::t("Settings") on:click=move |_|ui.page.set("profile")><Icon kind=Glyph::Settings/></button>
        </div>
    </aside>}
}
/// The voice dock's status: connected, calmly reconnecting (restart or a lost
/// path, the call continues on its own), or connecting.
fn voice_label(ui: Ui) -> &'static str {
    ui.voice.with(|v| {
        if v.reconnecting {
            crate::i18n::t("Reconnecting…")
        } else if v.connected {
            crate::i18n::t("Voice connected")
        } else {
            crate::i18n::t("Connecting to voice…")
        }
    })
}
fn reconnect_tip(ui: Ui) -> &'static str {
    if ui
        .voice
        .with(|v| v.message.starts_with("Thiscord is restarting"))
    {
        crate::i18n::t("Thiscord is restarting. You'll be back in the call in a moment.")
    } else {
        crate::i18n::t("Connection interrupted. Reconnecting automatically…")
    }
}

/// After a server restart, offers to resume the screen share and camera the
/// reconnection paused: one click each, nothing restarts without the user.
#[component]
fn ResumeNotice(ui: Ui) -> impl IntoView {
    use thiscord_shared::voice::MediaKind;
    // Hidden kinds: dismissed or already resuming, until the next reconnection.
    let hidden = RwSignal::new(Vec::<MediaKind>::new());
    Effect::new(move |previous: Option<Vec<MediaKind>>| {
        let current = ui.voice.with(|v| v.resumable.clone());
        // A newly paused publication shows again; a resumed one leaves quietly.
        if previous.is_some_and(|previous| current.iter().any(|kind| !previous.contains(kind))) {
            hidden.set(vec![]);
        }
        current
    });
    let pending = move || {
        ui.voice.with(|v| {
            if v.connected && !v.reconnecting {
                hidden.with(|hidden| {
                    v.resumable
                        .iter()
                        .copied()
                        .filter(|kind| !hidden.contains(kind))
                        .collect::<Vec<_>>()
                })
            } else {
                vec![]
            }
        })
    };
    let has = move |kind| pending().contains(&kind);
    let hide = move |kind| hidden.update(|hidden| hidden.push(kind));
    let resume_screen = move |_| {
        hide(MediaKind::ScreenVideo);
        if browser_voice(ui) {
            // getDisplayMedia must start inside this click.
            let started = crate::browser_voice::video::start_screen(
                Default::default(),
                crate::browser_voice::video::screen_audio_supported(),
            );
            leptos::task::spawn_local(started);
        } else {
            leptos::task::spawn_local(async move {
                if let Err(error) = super::screen::resume_share().await {
                    ui.status.set(error);
                }
            });
        }
    };
    let resume_camera = move |_| {
        hide(MediaKind::Camera);
        if browser_voice(ui) {
            leptos::task::spawn_local(crate::browser_voice::video::start_camera());
        } else {
            super::camera::request_resume();
        }
    };
    let message = move || {
        let (screen, camera) = (has(MediaKind::ScreenVideo), has(MediaKind::Camera));
        crate::i18n::t(match (screen, camera) {
            (true, true) => "Your screen share and camera paused while Thiscord restarted.",
            (true, false) => "Your screen share paused while Thiscord restarted.",
            _ => "Your camera paused while Thiscord restarted.",
        })
    };
    view! {
        <Show when=move ||!pending().is_empty()>
            <div class="voice-resume mt-2" role="status">
                <p class="text-xs text-white/70">{message}</p>
                <div class="mt-2 flex flex-wrap items-center gap-2">
                    <Show when=move ||has(MediaKind::ScreenVideo)>
                        <button class="rounded bg-brand px-2.5 py-1 text-xs font-semibold text-white hover:brightness-110" disabled=move ||!media_publish_allowed(ui) on:click=resume_screen>{move || crate::i18n::t("Resume sharing")}</button>
                    </Show>
                    <Show when=move ||has(MediaKind::Camera)>
                        <button class="rounded bg-brand px-2.5 py-1 text-xs font-semibold text-white hover:brightness-110" disabled=move ||!media_publish_allowed(ui) on:click=resume_camera>{move || crate::i18n::t("Turn camera back on")}</button>
                    </Show>
                    <button class="rounded px-2 py-1 text-xs text-white/60 hover:text-white" on:click=move |_|hidden.set(vec![MediaKind::ScreenVideo, MediaKind::Camera])>{move || crate::i18n::t("Not now")}</button>
                </div>
            </div>
        </Show>
    }
}

/// Browser-only call notices: a refused microphone, and remote audio that the
/// browser's autoplay policy blocked until the next tap.
#[component]
fn BrowserVoiceNotice() -> impl IntoView {
    view! {
        <Show when=crate::browser_voice::playback_blocked>
            <button class="browser-voice-unlock mt-2 w-full rounded bg-brand px-3 py-1 text-sm text-white" on:click=move |_|crate::browser_voice::unlock()>{move || crate::i18n::t("Tap to enable call audio")}</button>
        </Show>
        <Show when=move ||!crate::browser_voice::notice().is_empty()>
            <p class="browser-voice-notice mt-2 text-xs text-amber-200" role="status">{move || crate::i18n::message(crate::browser_voice::notice())}</p>
        </Show>
    }
}
fn debug_command(ui: Ui, command: &'static str) {
    leptos::task::spawn_local(async move {
        match ui
            .audio_control
            .invoke::<AudioStatus>(command, json!({}))
            .await
        {
            Ok(status) => set_audio_status(ui, status),
            Err(error) => ui.status.set(error),
        }
    });
}
#[component]
fn DebugRecording(ui: Ui) -> impl IntoView {
    view! {<section class="space-y-2 rounded-lg border border-white/15 p-4" aria-label=move || crate::i18n::t("Echo debug recording")>
        <h3 class="font-semibold">{move || crate::i18n::t("Echo debug recording")}</h3>
        <p class="text-sm text-white/70">{move || crate::i18n::t("Save up to 60 seconds of speaker output, raw microphone, and outgoing audio for troubleshooting. Raw microphone is recorded even while muted. Tell the other participants before starting. Files stay on this computer until you choose to share them.")}</p>
        <button class="rounded bg-brand px-3 py-2 text-sm disabled:opacity-50"
            disabled=move||ui.voice.get().channel_id.is_none() || ui.audio_status.get().is_none_or(|s|!s.running || s.recording.is_some_and(|r|r.active || r.saving))
            on:click=move |_|debug_command(ui,"audio_debug_start")>{move || crate::i18n::t("Start debug recording")}</button>
        <Show when=move||ui.audio_status.get().and_then(|s|s.recording).is_some()>
            <p class="text-sm" role="status">{move||ui.audio_status.get().and_then(|s|s.recording).map(|r| {
                if let Some(error)=r.error { error }
                else if r.active { thiscord_frontend::localized_format!(crate::i18n::language(), "● Recording — {} / 60 seconds",r.elapsed_ms/1000) }
                else if r.saving { "Saving recording…".into() }
                else { thiscord_frontend::localized_format!(crate::i18n::language(), "Saved to {}. Share the entire folder, including timing metadata.",r.directory) }
            })}</p>
            <Show when=move||ui.audio_status.get().and_then(|s|s.recording).is_some_and(|r|r.active)>
                <button class="rounded bg-red-700 px-3 py-2 text-sm" on:click=move |_|debug_command(ui,"audio_debug_stop")>{move || crate::i18n::t("Stop and save")}</button>
            </Show>
            <button class="text-sm underline disabled:opacity-50" disabled=move||ui.audio_status.get().and_then(|s|s.recording).is_none_or(|r|r.active||r.saving)
                on:click=move |_|leptos::task::spawn_local(async move {if let Err(error)=ui.audio_control.invoke::<()>("audio_debug_folder",json!({})).await{ui.status.set(error);}})>{move || crate::i18n::t("Open recording folder")}</button>
        </Show>
        <p class="text-xs text-white/60">{move || crate::i18n::t("Join voice first. For a useful sample, have one person speak for 5–10 seconds, then talk at the same time. Delete the recording when it is no longer needed.")}</p>
    </section>}
}
#[component]
fn StreamVolumes(ui: Ui) -> impl IntoView {
    view! {<div class="space-y-3"><For each=move || ui.audio_status.with(|s| s.as_ref().map(|s| s.streams.iter().filter(|s| !s.target.is_some_and(|t| t.shared_audio)).cloned().collect::<Vec<_>>()).unwrap_or_default()) key=|s| (s.id.clone(), s.target) children=move |stream| view! { <StreamVolume ui=ui stream=stream/> }/></div>}
}

#[component]
pub(super) fn StreamVolume(
    ui: Ui,
    stream: StreamLevel,
    #[prop(default = false)] compact: bool,
) -> impl IntoView {
    let id = stream.id.parse::<usize>().unwrap_or(0);
    let target = stream.target;
    let shared_audio = target.is_some_and(|t| t.shared_audio);
    let gain = RwSignal::new((stream.volume * 100.0).round());
    let restore = RwSignal::new(if stream.volume > 0.0 {
        stream.volume
    } else {
        1.0
    });
    let busy = RwSignal::new(false);
    let dragging = RwSignal::new(false);
    let error = RwSignal::new(String::new());
    let current_volume = Memo::new(move |_| {
        ui.audio_status.with(|s| {
            s.as_ref()?
                .streams
                .iter()
                .find(|s| s.id == id.to_string() && s.target == target)
                .map(|s| s.volume)
        })
    });
    Effect::new(move |_| {
        if let Some(current) = current_volume.get()
            && !dragging.get_untracked()
            && !busy.get_untracked()
        {
            gain.set((current * 100.0).round());
        }
    });
    let save = move |value: f32| {
        dragging.set(false);
        busy.set(true);
        error.set(String::new());
        leptos::task::spawn_local(async move {
            let result = ui
                .audio_control
                .invoke::<AudioStatus>(
                    "audio_volume",
                    json!({"stream":id,"gain":value,"target":target}),
                )
                .await;
            if busy.try_get_untracked().is_none() {
                return;
            }
            match result {
                Ok(status) => set_audio_status(ui, status),
                Err(message) => {
                    error.set(message);
                    if let Some(current) = current_volume.get_untracked() {
                        gain.set((current * 100.0).round());
                    }
                }
            }
            busy.set(false);
        });
    };
    view! {
        <div class="stream-volume" class:compact=compact>
            <label class="flex flex-wrap items-center gap-3">
                <span class="volume-label">{move || if shared_audio { crate::i18n::t("Stream audio").to_owned() } else if compact {crate::i18n::t("Voice volume").to_owned()} else { stream.label.clone() }}</span>
                <input aria-label=move ||if shared_audio { crate::i18n::t("Screen share volume") } else { crate::i18n::t("Speaker volume") } type="range" min="0" max="200" step="1"
                    disabled=move || busy.get() prop:value=move || gain.get().to_string()
                    on:input=move |e| { if let Ok(value) = event_target_value(&e).parse::<f32>() { dragging.set(true);gain.set(value); } }
                    on:change=move |e| { if let Ok(value) = event_target_value(&e).parse::<f32>() { save(value / 100.0); } }/>
                <output class="volume-value">{move || format!("{}%", gain.get())}</output>
            </label>
            {shared_audio.then(|| view! {
                <button class="icon-button" disabled=move || busy.get()
                    aria-label=move ||crate::i18n::t("Mute stream audio")
                    data-tip=move ||if gain.get()==0.0{crate::i18n::t("Unmute stream audio")}else{crate::i18n::t("Mute stream audio")}
                    aria-pressed=move || (gain.get() == 0.0).to_string()
                    on:click=move |_| {
                        if gain.get_untracked() > 0.0 {
                            restore.set(gain.get_untracked() / 100.0);
                            save(0.0);
                        } else { save(restore.get_untracked()); }
                    }>{move ||view!{<Icon kind=if gain.get()==0.0{Glyph::VolumeOff}else{Glyph::Volume}/ >}}</button>
            })}
            <Show when=move || !error.get().is_empty()><p class="w-full text-sm text-red-300" role="alert">{move || crate::i18n::message(error.get())}</p></Show>
        </div>
    }
}
#[component]
pub(super) fn VoiceChannel(
    ui: Ui,
    guild: GuildId,
    channel: ChannelId,
    name: Signal<String>,
) -> impl IntoView {
    view! {<section class="voice-channel-view">
        <header class="pane-header voice-channel-header"><Icon kind=Glyph::Voice/><h2 class="pane-title min-w-0 flex-1 truncate">{move ||name.get()}</h2><super::members::Toggle ui/></header>
        <Show when=move ||desktop() || ui.audio_control.is_remote() || browser_voice(ui) fallback=move ||view!{<p class="voice-channel-empty">{move ||crate::i18n::t("Open the desktop app to use voice and watch streams.")}</p>}>
            <super::screen::ScreenViewer ui=ui guild=guild channel=channel/>
        </Show>
    </section>}
}

#[component]
pub(super) fn AudioSettingsPanel(ui: Ui) -> impl IntoView {
    // Browser voice uses the browser's capture, processing and playback; only
    // settings with a browser equivalent are shown.
    let browser = browser_voice(ui);
    let outputs = !browser || crate::browser_voice::output_selectable();
    let devices = RwSignal::new(Vec::<AudioDevice>::new());
    let busy = RwSignal::new(false);
    let message = RwSignal::new(String::new());
    let (abort, registration) = futures_util::future::AbortHandle::new_pair();
    on_cleanup(move || {
        abort.abort();
        // Leaving the page ends a running device test.
        if (desktop() || browser)
            && !ui.audio_control.is_remote()
            && ui.voice.get_untracked().channel_id.is_none()
        {
            leptos::task::spawn_local(async move {
                let _ = ui
                    .audio_control
                    .invoke::<AudioStatus>("audio_stop", json!({}))
                    .await;
            });
        }
    });
    if voice_available(ui) {
        leptos::task::spawn_local(async move {
            let _ = futures_util::future::Abortable::new(
                async move {
                    loop {
                        match ui
                            .audio_control
                            .invoke::<Vec<AudioDevice>>("audio_devices", json!({}))
                            .await
                        {
                            Ok(list) => devices.set(list),
                            Err(error) => message.set(error),
                        }
                        gloo_timers::future::TimeoutFuture::new(3000).await;
                    }
                },
                registration,
            )
            .await;
        });
    }
    let loopback = RwSignal::new(true);
    let test = move |microphone| {
        if browser {
            // Mobile browsers start audio only inside the click itself.
            crate::browser_voice::prime();
        }
        busy.set(true);
        let settings = ui.audio.get_untracked();
        let loopback = loopback.get_untracked();
        leptos::task::spawn_local(async move {
            let result = ui
                .audio_control
                .invoke::<AudioStatus>(
                    "audio_test",
                    json!({"settings":settings,"microphone":microphone,"loopback":loopback}),
                )
                .await;
            if busy.try_get_untracked().is_none() {
                return;
            }
            busy.set(false);
            match result {
                Ok(status) => set_audio_status(ui, status),
                Err(error) => message.set(error),
            }
        });
    };
    let testing = move || {
        ui.audio_status
            .with(|s| s.as_ref().is_some_and(|s| s.running))
            && ui.voice.get().channel_id.is_none()
    };
    view! {<div class="space-y-5"><h2 class="settings-panel-title text-xl font-semibold">{move || crate::i18n::t("Audio & voice")}</h2>
            <Show when=move ||ui.audio_control.is_remote() && !ui.audio_control.is_bot()><ShortcutSettings control=ui.audio_control/><crate::overlay::OverlaySettings control=ui.audio_control/></Show>
            <Show when=move ||voice_available(ui) fallback=||view!{<p>{move || crate::i18n::t("Audio devices and voice are available in the desktop app.")}</p>}>
                <Show when=move ||browser><p class="settings-hint">{move || crate::i18n::t("Browser voice uses your browser’s echo cancellation, noise suppression and automatic gain. Neural noise suppression models, packet-loss options and debug recordings are available in the desktop app.")}</p></Show>
                <section class="settings-card"><h3>{move || crate::i18n::t("Devices & microphone")}</h3><p class="settings-hint">{move || crate::i18n::t("Changes save automatically and apply to your current call.")}</p>
                {[(true,"Microphone"),(false,"Speakers / headphones")].into_iter().filter(move |(input,_)|*input || outputs).map(move|(input,label)|view!{
                    <label class="block space-y-2"><span>{move || crate::i18n::t(label)}</span><select class="w-full rounded bg-slate-900 p-2 disabled:opacity-50" disabled=move||ui.audio_saving.get() prop:value=move||{let s=ui.audio.get();if input{s.input}else{s.output}.unwrap_or_default()} on:change=move|e|{let v=event_target_value(&e);ui.audio.update(|s|{let value=(!v.is_empty()).then_some(v);if input{s.input=value;}else{s.output=value;}});save(ui);}>
                        <option value="">{move || crate::i18n::t("System default")}</option>{move||devices.get().into_iter().filter(|d|d.input==input).map(|d|view!{<option value=d.id>{d.name}</option>}).collect_view()}
                    </select></label>
                }).collect_view()}
                <Show when=move ||!outputs><p class="settings-hint">{move || crate::i18n::t("This browser always plays through your system’s output device.")}</p></Show>
                <label class="flex flex-wrap gap-3"><span>{move || crate::i18n::t("Output volume")}</span><output class="text-xs text-white/60">{move ||format!("{}%",(ui.audio.get().output_volume*100.0).round())}</output><input type="range" min="0" max="200" prop:value=move||(ui.audio.get().output_volume*100.0).to_string() on:change=move|e|{if let Ok(v)=event_target_value(&e).parse::<f32>(){ui.audio.update(|s|s.output_volume=v/100.0);save(ui);}}/></label>
                <label class="block space-y-2"><span>{move || crate::i18n::t("Transmit mode")}</span><select class="w-full rounded bg-slate-900 p-2" prop:value=move||if ui.audio.get().mode==TransmitMode::PushToTalk{"ptt"}else{"activity"} on:change=move|e|{ui.audio.update(|s|s.mode=if event_target_value(&e)=="ptt"{TransmitMode::PushToTalk}else{TransmitMode::VoiceActivity});save(ui);}><option value="activity">{move || crate::i18n::t("Voice activation")}</option><option value="ptt">{move || crate::i18n::t("Push to talk")}</option></select></label>
                <label class="flex flex-wrap gap-3"><span>{move || crate::i18n::t("Microphone boost")}</span><output class="text-xs text-white/60">{move||format!("{:.1}×",ui.audio.get().input_gain)}</output><input type="range" min="1" max="10" step="0.1" disabled=move||ui.audio_saving.get() prop:value=move||ui.audio.get().input_gain.to_string() on:change=move|e|{if let Ok(v)=event_target_value(&e).parse::<f32>(){ui.audio.update(|s|s.input_gain=v);save(ui);}}/></label>
                <p class="settings-hint">{move ||if browser {crate::i18n::t("Boosts your microphone after the browser’s processing and before voice activation. Start at 2× for a quiet microphone; reduce it if your voice distorts or background noise activates it. 1× leaves the level unchanged.")} else {crate::i18n::t("Boosts your microphone before voice activation and automatic gain. Start at 2× for a quiet microphone; reduce it if your voice distorts or background noise activates it. 1× leaves the level unchanged.")}}</p>
                <label class="flex flex-wrap gap-3"><span>{move || crate::i18n::t("Activation threshold")}</span><input type="range" min="1" max="100" prop:value=move||(ui.audio.get().activation_threshold*1000.0).to_string() on:change=move|e|{if let Ok(v)=event_target_value(&e).parse::<f32>(){ui.audio.update(|s|s.activation_threshold=v/1000.0);save(ui);}}/></label>
                <Show when=move ||browser><p class="settings-hint">{move || crate::i18n::t("Hold your push-to-talk key or the talk button in the voice bar. Browsers receive keys only while this Thiscord tab is focused; choose the push-to-talk, mute and deafen keys in Settings → Keyboard shortcuts.")}</p></Show>
                <Show when=move || !ui.audio_control.is_bot() && !browser><label class="flex items-center gap-3"><input type="checkbox" disabled=move||ui.audio_saving.get() prop:checked=move||ui.audio.get().global_push_to_talk on:change=move|e|{ui.audio.update(|s|s.global_push_to_talk=event_target_checked(&e));save(ui);}/>{move || crate::i18n::t("Global push-to-talk: works while other apps are focused (Windows, macOS, Linux/X11)")}</label></Show>
                <Show when=move || ui.audio.get().mode==TransmitMode::PushToTalk && !ui.audio_control.is_remote() && !ui.audio_control.is_bot()><button type="button" class="settings-link text-left" on:click=move |_| super::settings::navigate(ui,"shortcuts")>{move || crate::i18n::t("Change push-to-talk key")}</button></Show>
                <Show when=move ||voice_available(ui)>
                <div class="settings-actions">                <button class="rounded bg-brand px-4 py-2 disabled:opacity-50" disabled=move||busy.get()||ui.voice.get().channel_id.is_some() on:click=move |_|test(false)>{move || crate::i18n::t("Test playback (5 seconds)")}</button>
                    <button class="rounded bg-white/10 px-4 py-2 disabled:opacity-50" disabled=move||busy.get()||ui.voice.get().channel_id.is_some() on:click=move |_|test(true)>{move || crate::i18n::t("Test microphone (60 seconds)")}</button>
                    <Show when=move ||browser && testing()><button class="rounded bg-white/10 px-4 py-2" on:click=move |_|leptos::task::spawn_local(async move {if let Ok(status)=ui.audio_control.invoke::<AudioStatus>("audio_stop",json!({})).await{set_audio_status(ui,status);}})>{move || crate::i18n::t("Stop test")}</button></Show>
    </div>
                <Show when=move ||browser><label class="flex items-center gap-3"><input type="checkbox" prop:checked=move||loopback.get() on:change=move|e|loopback.set(event_target_checked(&e))/>{move || crate::i18n::t("Hear my microphone during the test")}</label></Show>
                <p class="settings-hint">{move || crate::i18n::t("Use headphones for the microphone test. Sound tests are available when you’re outside a call.")}</p>
                </Show>
                </section>
                <Show when=move ||!ui.audio_control.is_remote() && (desktop() || browser)><super::camera_select::CameraSettings ui=ui/></Show>
                <section class="settings-card"><h3>{move || crate::i18n::t("Voice processing")}</h3>
                    <label class="flex gap-3"><input type="checkbox" prop:checked=move||ui.audio.get().noise_suppression on:change=move|e|{ui.audio.update(|s|s.noise_suppression=event_target_checked(&e));save(ui);}/>{move || crate::i18n::t("Noise suppression")}</label>
                    <Show when=move ||!browser>
                    <details><summary>{move || crate::i18n::t("Noise suppression model")}</summary><label class="block space-y-2"><span>{move || crate::i18n::t("Model")}</span><select class="w-full rounded bg-slate-900 p-2 disabled:opacity-50" disabled=move||ui.audio_saving.get() prop:value=move||match ui.audio.get().noise_suppression_model { NoiseSuppressionModel::Sonora=>"sonora", NoiseSuppressionModel::DeepFilterNet3=>"deep_filter_net3", NoiseSuppressionModel::Rnnoise=>"rnnoise", NoiseSuppressionModel::Gtcrn=>"gtcrn" } on:change=move|e|{let model=match event_target_value(&e).as_str() { "deep_filter_net3"=>NoiseSuppressionModel::DeepFilterNet3, "rnnoise"=>NoiseSuppressionModel::Rnnoise, "gtcrn"=>NoiseSuppressionModel::Gtcrn, _=>NoiseSuppressionModel::Sonora };ui.audio.update(|s|s.noise_suppression_model=model);save(ui);}>
                        <option value="sonora">{move || crate::i18n::t("Standard (Sonora)")}</option><option value="deep_filter_net3">{move || crate::i18n::t("DeepFilterNet3 (experimental)")}</option><option value="rnnoise">{move || crate::i18n::t("RNNoise (lightweight)")}</option><option value="gtcrn">{move || crate::i18n::t("GTCRN (experimental, 16 kHz)")}</option>
                    </select></label>
                    <label class="mt-2 block space-y-2"><span>{move || crate::i18n::t("Suppression strength")}</span><select class="w-full rounded bg-slate-900 p-2 disabled:opacity-50" disabled=move||ui.audio_saving.get() prop:value=move||match ui.audio.get().noise_suppression_strength { NoiseSuppressionStrength::Light=>"light", NoiseSuppressionStrength::Balanced=>"balanced", NoiseSuppressionStrength::Strong=>"strong", NoiseSuppressionStrength::Maximum=>"maximum" } on:change=move|e|{let strength=match event_target_value(&e).as_str() { "light"=>NoiseSuppressionStrength::Light, "balanced"=>NoiseSuppressionStrength::Balanced, "maximum"=>NoiseSuppressionStrength::Maximum, _=>NoiseSuppressionStrength::Strong };ui.audio.update(|s|s.noise_suppression_strength=strength);save(ui);}>
                        <option value="light">{move || crate::i18n::t("Light (up to 6 dB)")}</option><option value="balanced">{move || crate::i18n::t("Balanced (up to 12 dB)")}</option><option value="strong">{move || crate::i18n::t("Strong (up to 18 dB)")}</option><option value="maximum">{move || crate::i18n::t("Maximum")}</option>
                    </select></label>
                    <p class="text-sm text-white/60">{move ||crate::i18n::t("Lower strength leaves some background noise but keeps your voice more natural. Neural models stop at the listed limit; Maximum removes as much as the model can. Strength applies immediately.")}</p>
                    <p class="text-sm text-white/60">{move ||crate::i18n::t("Models can be changed during a call. Echo cancellation needs time to adapt after a change. Neural models use more CPU and add buffering; test them with your microphone. They reduce noise but may preserve other people's voices. RNNoise is lightweight but leaves hiss. GTCRN removes everything above 8 kHz, so voices sound less crisp.")}</p>
                    </details>
                    </Show>
                    <label class="flex gap-3"><input type="checkbox" prop:checked=move||ui.audio.get().automatic_gain on:change=move|e|{ui.audio.update(|s|s.automatic_gain=event_target_checked(&e));save(ui);}/>{move || crate::i18n::t("Automatic microphone gain")}</label>
                    <label class="flex gap-3"><input type="checkbox" prop:checked=move||ui.audio.get().echo_cancellation on:change=move|e|{ui.audio.update(|s|s.echo_cancellation=event_target_checked(&e));save(ui);}/>{move || crate::i18n::t("Echo cancellation")}</label>
                    <Show when=move ||browser><p class="settings-hint">{move || crate::i18n::t("Changing these briefly reopens your microphone during a call.")}</p></Show>
                    <Show when=move ||!browser>
                    <details><summary>{move || crate::i18n::t("Experimental echo processing")}</summary><label class="flex gap-3"><input type="checkbox" disabled=move||ui.audio_saving.get() prop:checked=move||ui.audio.get().neural_echo on:change=move|e|{ui.audio.update(|s|s.neural_echo=event_target_checked(&e));save(ui);}/>{move || crate::i18n::t("Neural residual echo estimation (experimental)")}</label>
                    <Show when=move||ui.audio.get().neural_echo>
                        <Show when=move || !ui.audio_control.is_bot()><details><summary class="cursor-pointer text-sm text-white/60">{move || crate::i18n::t("Advanced model settings")}</summary><label class="mt-2 block space-y-2"><span>{move || crate::i18n::t("Model file override (optional)")}</span><input type="text" class="w-full rounded bg-slate-900 p-2 disabled:opacity-50" placeholder=move || crate::i18n::t("Bundled REE v2 model") disabled=move||ui.audio_saving.get() prop:value=move||ui.audio.get().neural_echo_model.unwrap_or_default() on:change=move|e|{let value=event_target_value(&e);ui.audio.update(|s|s.neural_echo_model=(!value.trim().is_empty()).then_some(value));save(ui);}/></label></details></Show>
                        <p class="text-sm text-slate-400">{move || crate::i18n::t("Uses the bundled model when the override is empty. Enable echo cancellation too. Changes apply without leaving voice.")}</p>
                    </Show>
                    </details>
                    </Show>
                </section>
                <Show when=move||ui.audio_saving.get()><p class="text-sm text-white/60" role="status">{move || crate::i18n::t("Applying audio settings...")}</p></Show>
                <VoiceControls ui=ui/>
                <Show when=move ||browser><label class="block">{move || crate::i18n::t("Microphone level")}<meter class="ml-3 w-48" min="0" max="1" value=move||ui.audio_status.with(|s|s.as_ref().map_or(0.0,|s|s.input_level)) /></label>
                    <p class="settings-hint">{move || crate::i18n::t("Allow microphone access for this site in your browser. Voice needs a secure (HTTPS) page.")}</p></Show>
                <Show when=move ||!browser>
                <details class="settings-card"><summary>{move || crate::i18n::t("Advanced & troubleshooting")}</summary><div class="space-y-5"><p class="settings-hint">{move || crate::i18n::t("During calls, instance administrators can adjust audio settings and request technical diagnostics for support.")}</p>
                <fieldset class="space-y-3"><legend class="text-sm font-semibold">{move || crate::i18n::t("Packet loss protection")}</legend>
                <label class="flex gap-3"><input type="checkbox" disabled=move||ui.audio_saving.get() prop:checked=move||ui.audio.get().network_adaptation on:change=move|e|{ui.audio.update(|s|s.network_adaptation=event_target_checked(&e));save(ui);}/>{move || crate::i18n::t("Automatic network adaptation (recommended)")}</label>
                <p class="settings-hint">{move ||crate::i18n::t("Native voice: measures your connection from server reports during calls. Congestion lowers your microphone from 32 to 24, 16 or 12 kbit/s; sustained packet loss raises loss protection and sends deep redundancy. Incoming voices use Opus neural enhancement, which restores fullband sound at low bitrates, and deep-redundancy recovery is used for lossy speakers only while needed (40 ms more buffering). Adds a little CPU work.")}</p>
                <label class="flex gap-3"><input type="checkbox" disabled=move||ui.audio_saving.get() prop:checked=move||ui.audio.get().adaptive_fec on:change=move|e|{ui.audio.update(|s|s.adaptive_fec=event_target_checked(&e));save(ui);}/>{move || crate::i18n::t("Adaptive Opus in-band FEC")}</label>
                <Show when=move||ui.audio.get().network_adaptation><p class="settings-hint">{move || crate::i18n::t("Already included in automatic network adaptation.")}</p></Show>
                <p class="settings-hint">{move ||crate::i18n::t("Adjusts microphone loss protection from server receiver reports during your call. Keeps the codec budget (32 kbit/s, or 40 with DRED); more protection can reduce speech detail. Adds no buffering delay. Uses a 5% minimum hint, raised to 20% with DRED, including absent or stale feedback; burst losses may remain audible.")}</p>
                <Show when=move||ui.audio_control.is_remote() && ui.audio_status.get().is_some_and(|s|s.quality.is_none_or(|q|q.adaptive_fec.is_none()))><p class="settings-hint">{move || crate::i18n::t("Adaptive FEC status is unavailable on this client. Update the remote desktop app if it does not support or retain this setting.")}</p></Show>
                    <label class="flex gap-3"><input type="checkbox" disabled=move||ui.audio_saving.get() prop:checked=move||ui.audio.get().packet_redundancy on:change=move|e|{ui.audio.update(|s|s.packet_redundancy=event_target_checked(&e));save(ui);}/>{move || crate::i18n::t("Microphone packet redundancy (RED)")}</label>
                    <p class="settings-hint">{move ||crate::i18n::t("Repeats two 20 ms frames: about 3× microphone payload bandwidth; recovery arrives 20–40 ms later. PTT/settings changes pause sending/listening for signaling and publisher refresh exchanges. Older peers use Opus fallback; a legacy replacement may require rejoining. Padded DRED and large frames are not repeated.")}</p>
                    <label class="flex gap-3"><input type="checkbox" disabled=move||ui.audio_saving.get() prop:checked=move||ui.audio.get().deep_redundancy on:change=move|e|{ui.audio.update(|s|s.deep_redundancy=event_target_checked(&e));save(ui);}/>{move || crate::i18n::t("Always use Opus deep redundancy (experimental)")}</label>
                    <p class="settings-hint">{move ||crate::i18n::t("Network adaptation already sends deep redundancy during sustained packet loss and uses it for lossy speakers. This option keeps it on for everyone. It protects up to 60 ms of lost speech when the next packet arrives before playback, targets 40 instead of 32 kbit/s, raises the minimum receive buffer from 40 to 80 ms and adds CPU work. Applies during calls; legacy sources use ordinary Opus without recovery. PTT/settings exchanges briefly pause microphone sending and listening. Browser voice is unsupported.")}</p>
                </fieldset>
                <PlayoutControls ui=ui/>
                <Show when=move || !ui.audio_control.is_remote()><DebugRecording ui=ui/></Show>
                <super::diagnostics::DiagnosticsSettings control=ui.audio_control/>
                <label class="block">{move || crate::i18n::t("Raw microphone")}<meter class="ml-3 w-48" min="0" max="1" value=move||ui.audio_status.with(|s|s.as_ref().map_or(0.0,|s|s.raw_input_level)) /></label>
                <label class="block">{move || crate::i18n::t("After noise / echo processing")}<meter class="ml-3 w-48" min="0" max="1" value=move||ui.audio_status.with(|s|s.as_ref().map_or(0.0,|s|s.input_level)) /></label>
                <p class="text-sm" role="status">{move||ui.audio_status.get().map(|s|thiscord_frontend::localized_format!(crate::i18n::language(), "{} · processing resets {}",s.message,s.processing_resets))}</p>
                <p class="text-sm text-slate-300">{move||ui.audio_status.with(|s|thiscord_frontend::audio_quality::summary(s.as_ref().and_then(|s|s.quality.as_ref())))}</p>
                <details class="rounded border border-white/10 p-3 text-sm">
                    <summary class="cursor-pointer">{move || crate::i18n::t("Advanced voice quality diagnostics")}</summary>
                    <pre class="mt-3 max-h-96 overflow-auto whitespace-pre-wrap text-xs text-slate-300">{move||thiscord_frontend::audio_quality::detail(ui.audio_status.get().and_then(|s|s.quality).as_ref())}</pre>
                </details>
                <details class="space-y-2 text-sm text-white/70">
                    <summary class="cursor-pointer">{move || crate::i18n::t("Echo diagnostics")}</summary>
                    <p>{move||ui.audio_status.get().and_then(|s|s.echo).map(|d|thiscord_frontend::localized_format!(crate::i18n::language(), "Playback reference: {:.1}% · Filter estimate: {} · Estimated delay: {} · Input clipping: {:.2}% · Automatic gain: {}",
                        d.reference_level*100.0,
                        d.filter_reduction_db.map(|v|format!("{v:.1} dB")).unwrap_or_else(||"warming up / no playback".into()),
                        d.estimated_delay_ms.map(|v|format!("{v} ms")).unwrap_or_else(||"unavailable".into()),
                        d.clipped_input_percent,if d.automatic_gain{"on"}else{"off"}
                    )).unwrap_or_else(||"Join voice and enable echo cancellation to view diagnostics.".into())}</p>
                    <p>{move || crate::i18n::t("The filter estimate is not a measurement of audible echo. Compare these values while only the other person speaks, then while both of you speak. Rising processing resets indicate lost audio blocks. Repeated input clipping suggests lowering microphone gain.")}</p>
                </details>
                <p class="text-sm text-white/60">{move ||crate::i18n::t("Allow microphone access in your OS privacy settings. Use headphones for the microphone test. Echo cancellation removes Thiscord playback from your microphone; it cannot remove sound from other apps. Allow a few seconds for it to adapt. Compare the meters while someone else speaks and you stay quiet.")}</p>
                <Show when=move || !ui.audio_control.is_remote()><div class="flex flex-wrap gap-3">
                    <button class="underline" on:click=move |_|{leave(ui);leptos::task::spawn_local(async move{let _=ui.audio_control.invoke::<AudioStatus>("audio_stop",json!({})).await;});}>{move || crate::i18n::t("Stop audio")}</button>
                    <button class="underline disabled:opacity-50" disabled=move||busy.get() on:click=move |_|{busy.set(true);message.set("Testing encrypted WebRTC forwarding…".into());leptos::task::spawn_local(async move{let result=ui.audio_control.invoke::<String>("audio_webrtc_probe",json!({})).await;if busy.try_get_untracked().is_some(){busy.set(false);message.set(result.unwrap_or_else(|e|e));}});}>{move || crate::i18n::t("Test WebRTC")}</button>
                </div></Show>
                <StreamVolumes ui=ui/><super::screen::ShareDiagnostics/><p role="status" class="text-sm text-white/70">{move||crate::i18n::message(message.get())}</p></div></details>
                </Show>
                <Show when=move ||browser><StreamVolumes ui=ui/><p role="status" class="text-sm text-white/70">{move||crate::i18n::message(message.get())}</p></Show>
            </Show>
        </div>}
}

/// How received voice waits, catches up and fills gaps. One packet is 20 ms.
#[component]
fn PlayoutControls(ui: Ui) -> impl IntoView {
    const SPARE: u8 = PlayoutSettings::SPARE_PACKETS;
    const MOST: u8 = PlayoutSettings::MAX_PACKETS;
    let hint =
        |text: &'static str| view! { <p class="settings-hint">{move || crate::i18n::t(text)}</p> };
    let heading = |text: &'static str| view! { <h4 class="pt-2 text-sm font-semibold text-white/80">{move || crate::i18n::t(text)}</h4> };
    view! {
        <fieldset class="space-y-3">
            <legend class="text-sm font-semibold">{move || crate::i18n::t("Playback buffer and interruptions")}</legend>
            {hint("When your connection stalls, voices arrive late and all at once. These options decide how much is kept, how playback catches up and what you hear meanwhile. One packet is 20 ms, so 25 packets are half a second. Changes apply during calls.")}
            {heading("Buffer")}
            {playout_number(ui, "Packets to hold per speaker", |_| true, |_| (PlayoutSettings::MIN_PACKETS, MOST), |s| s.max_packets, |s, value| {
                s.max_packets = value;
                s.min_packets = s.min_packets.min(value - SPARE);
            })}
            {playout_number(ui, "Always stay this many packets behind (0: automatic)", |_| true, |s| (0, s.max_packets - SPARE), |s| s.min_packets, |s, value| s.min_packets = value)}
            {hint("Hides interruptions up to that long, but you always hear everyone that much later. 15 packets are 300 ms.")}
            {playout_toggle(ui, "Stay slightly behind after an interruption", |s| s.stay_behind, |s, on| s.stay_behind = on)}
            {hint("Keeps enough delay to hide another interruption like the last one, instead of catching up at once.")}
            {playout_number(ui, "Stay behind by at most this many packets", |s| s.stay_behind, |_| (1, MOST), |s| s.stay_behind_packets, |s, value| s.stay_behind_packets = value)}
            {playout_number(ui, "Catch up after this many minutes without interruptions", |s| s.stay_behind, |_| (1, PlayoutSettings::MAX_STAY_MINUTES), |s| s.stay_behind_minutes, |s, value| s.stay_behind_minutes = value)}
            {heading("Catching up")}
            {playout_toggle(ui, "Shorten pauses to catch up", |s| s.skip_pauses, |s, on| s.skip_pauses = on)}
            {playout_number(ui, "Shorten pauses when more than this many packets behind", |s| s.skip_pauses, |_| (1, MOST), |s| s.skip_pauses_above, |s, value| s.skip_pauses_above = value)}
            {playout_number(ui, "Speed up when more packets than this wait", |_| true, |_| (0, MOST), |s| s.speed_up_above, |s, value| {
                s.speed_up_above = value;
                s.speed_up_until = s.speed_up_until.min(value);
            })}
            {playout_number(ui, "Back to normal speed at this many packets", |_| true, |s| (0, s.speed_up_above), |s| s.speed_up_until, |s, value| s.speed_up_until = value)}
            {playout_number(ui, "Catch-up speed (%)", |_| true, |_| (100, PlayoutSettings::MAX_SPEED_PERCENT), |s| s.speed_percent, |s, value| s.speed_percent = value)}
            {heading("Gaps")}
            {playout_toggle(ui, "Fill gaps with a guess of up to 60 ms", |s| s.guess_gaps, |s, on| s.guess_gaps = on)}
            {hint("Continues the last sound while nothing arrives. When off, gaps are silent.")}
            {playout_toggle(ui, "Still play speech that arrives after its gap was filled", |s| s.replay_guessed, |s, on| s.replay_guessed = on)}
            {hint("When off, that speech counts as over and is skipped. When on, nothing is skipped, but you may hear up to 60 ms twice and playback falls further behind.")}
            <button type="button" class="settings-link text-left disabled:opacity-50" disabled=move || ui.audio_saving.get() || ui.audio.get().playout == PlayoutSettings::default() on:click=move |_| { ui.audio.update(|s| s.playout = PlayoutSettings::default()); save(ui); }>{move || crate::i18n::t("Restore recommended values")}</button>
        </fieldset>
    }
}

fn playout_toggle(
    ui: Ui,
    label: &'static str,
    read: fn(PlayoutSettings) -> bool,
    write: fn(&mut PlayoutSettings, bool),
) -> impl IntoView {
    view! {
        <label class="flex gap-3"><input type="checkbox" disabled=move || ui.audio_saving.get() prop:checked=move || read(ui.audio.get().playout) on:change=move |e| { ui.audio.update(|s| write(&mut s.playout, event_target_checked(&e))); save(ui); }/>{move || crate::i18n::t(label)}</label>
    }
}

fn playout_number(
    ui: Ui,
    label: &'static str,
    used: fn(PlayoutSettings) -> bool,
    bounds: fn(PlayoutSettings) -> (u8, u8),
    read: fn(PlayoutSettings) -> u8,
    write: fn(&mut PlayoutSettings, u8),
) -> impl IntoView {
    view! {
        <label class="flex flex-wrap items-center gap-3"><span>{move || crate::i18n::t(label)}</span>
            <input type="number" inputmode="numeric" class="w-24 rounded bg-slate-900 p-2 disabled:opacity-50" disabled=move || ui.audio_saving.get() || !used(ui.audio.get().playout)
                min=move || bounds(ui.audio.get().playout).0.to_string()
                max=move || bounds(ui.audio.get().playout).1.to_string()
                prop:value=move || read(ui.audio.get().playout).to_string()
                on:change=move |e| {
                    let current = ui.audio.get_untracked().playout;
                    let (low, high) = bounds(current);
                    let value = event_target_value(&e).trim().parse::<f64>().map_or(read(current), |v| v.round().clamp(f64::from(low), f64::from(high)) as u8);
                    ui.audio.update(|s| write(&mut s.playout, value));
                    save(ui);
                }/>
        </label>
    }
}
