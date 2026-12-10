use crate::account_client::{desktop, native};
use leptos::prelude::*;
use serde_json::json;
use thiscord_shared::overlay::{
    MAX_OFFSET, OverlayAction, OverlayCorner, OverlaySettings, OverlaySnapshot, OverlayStatus,
};
use wasm_bindgen::JsCast;

fn overlay_action(action: OverlayAction, error: RwSignal<String>) {
    leptos::task::spawn_local(async move {
        let result = native::<()>("overlay_action", json!({ "action": action })).await;
        if error.is_disposed() {
            return;
        }
        error.set(result.err().unwrap_or_default());
    });
}

#[component]
fn EyeIcon(#[prop(into)] open: Signal<bool>) -> impl IntoView {
    view! {
        <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
            <path d="M2 12s3.5-7 10-7 10 7 10 7-3.5 7-10 7S2 12 2 12z"/>
            <circle cx="12" cy="12" r="3"/>
            <Show when=move || !open.get()><path d="M3 3l18 18"/></Show>
        </svg>
    }
}

#[component]
pub fn VoiceOverlay() -> impl IntoView {
    let snapshot = RwSignal::new(OverlaySnapshot::default());
    let busy = RwSignal::new(false);
    let error = RwSignal::new(String::new());
    let toggle = move |action| {
        busy.set(true);
        leptos::task::spawn_local(async move {
            match native::<()>("overlay_toggle_audio", json!({"action":action})).await {
                Ok(()) => {
                    error.set(String::new());
                    if let Ok(Some(value)) =
                        native::<Option<OverlaySnapshot>>("overlay_snapshot", json!({})).await
                    {
                        snapshot.set(value);
                    }
                }
                Err(message) => error.set(message),
            }
            busy.set(false);
        });
    };
    let (abort, registration) = futures_util::future::AbortHandle::new_pair();
    on_cleanup(move || abort.abort());
    if desktop() {
        leptos::task::spawn_local(async move {
            let _ = futures_util::future::Abortable::new(
                async move {
                    loop {
                        // `Ok(None)`: hidden, keep the last roster. Only changed
                        // snapshots re-run the per-participant views.
                        let next =
                            match native::<Option<OverlaySnapshot>>("overlay_snapshot", json!({}))
                                .await
                            {
                                Ok(None) => None,
                                Ok(Some(value)) => Some(value),
                                Err(_) => Some(OverlaySnapshot::default()),
                            };
                        if let Some(next) = next
                            && snapshot.with_untracked(|current| *current != next)
                        {
                            snapshot.set(next);
                        }
                        gloo_timers::future::TimeoutFuture::new(100).await;
                    }
                },
                registration,
            )
            .await;
        });
    }
    let layout = Memo::new(move |_| snapshot.with(|s| s.layout));
    let drawn = Memo::new(move |_| snapshot.with(thiscord_frontend::voice_overlay::roster));
    let groups = move || drawn.with(|d| d.groups.iter().map(|g| g.huddle).collect::<Vec<_>>());
    let group = move |huddle: Option<u8>| {
        drawn.with(|d| d.groups.iter().find(|g| g.huddle == huddle).cloned())
    };
    let own_huddle = Memo::new(move |_| snapshot.with(|s| s.huddles.as_ref().map(|h| h.own)));
    let roster = move || !layout.get().hidden || layout.get().unlocked;
    // In positioning mode the whole overlay is a drag surface except its buttons.
    let start_drag = move |ev: leptos::ev::PointerEvent| {
        let on_button = ev
            .target()
            .and_then(|t| t.dyn_into::<web_sys::Element>().ok())
            .and_then(|e| e.closest("button").ok().flatten())
            .is_some();
        if layout.get_untracked().unlocked && ev.button() == 0 && !on_button {
            ev.prevent_default();
            leptos::task::spawn_local(async move {
                if let Err(message) = native::<()>("overlay_start_drag", json!({})).await {
                    error.set(message);
                }
            });
        }
    };
    view! {
        <main class="voice-overlay" aria-label=move || crate::i18n::t("Active voice chat")
            class:overlay-bottom=move || layout.get().corner.bottom()
            class:overlay-right=move || layout.get().corner.right()
            class:overlay-unlocked=move || layout.get().unlocked
            on:pointerdown=start_drag>
            <Show when=move || layout.get().unlocked>
                <div class="overlay-move-bar">
                    <span>{move || crate::i18n::t("Drag to move")}</span>
                    <button on:click=move |_| overlay_action(OverlayAction::NextCorner, error)>{move || crate::i18n::t("Next corner")}</button>
                    <button class="overlay-done" on:click=move |_| overlay_action(OverlayAction::ToggleUnlock, error)>{move || crate::i18n::t("Done")}</button>
                </div>
            </Show>
            <Show when=move || layout.get().visibility_button && !layout.get().unlocked>
                <button class="overlay-visibility" aria-pressed=move || layout.get().hidden
                    aria-label=move || if layout.get().hidden { crate::i18n::t("Show voice overlay") } else { crate::i18n::t("Hide voice overlay") }
                    title=move || if layout.get().hidden { crate::i18n::t("Show voice overlay") } else { crate::i18n::t("Hide voice overlay") }
                    on:click=move |_| overlay_action(OverlayAction::ToggleVisibility, error)>
                    <EyeIcon open=Signal::derive(move || !layout.get().hidden)/>
                </button>
            </Show>
            <Show when=roster>
                // While split, the first group is you and the people you hear;
                // each other huddle follows under its own label, smaller and dimmed.
                // Your group carries a rail in your huddle's color while split.
                <For each=groups key=|group| *group children=move |huddle| view! {
                    <div class="overlay-group" class:overlay-away-group=huddle.is_some()
                        class:overlay-own-group=move || huddle.is_none() && own_huddle.get().is_some()
                        data-huddle=move || huddle.or(own_huddle.get()).map(|h| h.to_string())
                        // Each group is named for screen readers: your own after your
                        // huddle while split, the others by their visible heading.
                        role=move || (huddle.is_some() || own_huddle.get().is_some()).then_some("group")
                        aria-label=move || if huddle.is_none() { own_huddle.get().map(huddle_name) } else { None }
                        aria-labelledby=huddle.map(|h| format!("overlay-huddle-{h}"))>
                        {huddle.map(|huddle| view! {
                            <div class="overlay-group-head" id=format!("overlay-huddle-{huddle}")><span class="huddle-dot" aria-hidden="true"></span>{move || huddle_name(huddle)}
                                // Collapsed: nobody fits, so the heading carries the count.
                                {move || group(Some(huddle)).filter(|g| g.shown.is_empty() && g.hidden > 0).map(|g| view! {
                                    <span class="overlay-head-count">"· "{if g.hidden == 1 { crate::i18n::t("1 person").to_owned() } else { thiscord_frontend::localized_format!(crate::i18n::language(), "{} people", g.hidden) }}</span>
                                })}
                            </div>
                        })}
                        <For each=move || group(huddle).map(|g| g.shown).unwrap_or_default() key=|id| *id children=move |id| view! {
                            <OverlayRow snapshot=snapshot id=id busy=busy toggle=Callback::new(toggle)/>
                        }/>
                        {move || group(huddle).filter(|g| g.hidden > 0 && !g.shown.is_empty()).map(|g| view! {
                            <div class="overlay-more" class:overlay-more-own=huddle.is_none()>{thiscord_frontend::localized_format!(crate::i18n::language(), "+{} more", g.hidden)}</div>
                        })}
                    </div>
                }/>
                <Show when=move || layout.get().unlocked && snapshot.with(|s| s.participants.is_empty())>
                    <p class="overlay-placeholder">{move || crate::i18n::t("Voice participants appear here while you are in a call.")}</p>
                </Show>
            </Show>
            <Show when=move || !error.get().is_empty()><p class="overlay-error" role="status">{move || crate::i18n::message(error.get())}</p></Show>
        </main>
    }
}

/// `Huddle 2`, or `Main room` for 0 (as in the app's huddle planner).
fn huddle_name(huddle: u8) -> String {
    if huddle == 0 {
        crate::i18n::t("Main room").to_owned()
    } else {
        thiscord_frontend::localized_format!(crate::i18n::language(), "Huddle {}", huddle)
    }
}

const MIC_OFF: &str = "m3 3 18 18M9 9v3a3 3 0 0 0 5 2M15 9V5a3 3 0 0 0-5-2M5 10v2a7 7 0 0 0 12 5M19 10v2M12 19v3M8 22h8";
/// "Can't hear you": the speaker-off the voice list shows for other huddles.
const SPEAKER_OFF: &str = "M3 9h4l5-4v14l-5-4H3V9Zm13 0 6 6M16 15l6-6";
const DEAFEN: &str = "m3 3 18 18M3 14v-3a9 9 0 0 1 1-4M8 3a9 9 0 0 1 13 8v3M3 13h4v8H5a2 2 0 0 1-2-2v-6ZM17 13h4v5M17 17v4h2";

/// Speaker-off, muted and deafened marks, the same glyphs as the main window’s voice list.
#[component]
fn StrokeIcon(path: &'static str) -> impl IntoView {
    view! {
        <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
            <path d=path/>
        </svg>
    }
}

#[component]
fn NoteIcon() -> impl IntoView {
    view! {
        <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
            <path d="M9 18V5l12-2v13"/><circle cx="6" cy="18" r="3"/><circle cx="18" cy="16" r="3"/>
        </svg>
    }
}

/// One person. Your own row (always nearest the anchored corner, where native
/// hit testing expects it) reveals mute/deafen on hover and names your huddle
/// while the room is split.
#[component]
fn OverlayRow(
    snapshot: RwSignal<OverlaySnapshot>,
    id: thiscord_shared::AccountId,
    busy: RwSignal<bool>,
    toggle: Callback<thiscord_shared::audio::AudioToggle>,
) -> impl IntoView {
    let person = Memo::new(move |_| {
        snapshot.with(|s| s.participants.iter().find(|p| p.account_id == id).cloned())
    });
    let get = move |f: fn(&thiscord_shared::overlay::OverlayParticipant) -> bool| {
        person.with(|p| p.as_ref().is_some_and(f))
    };
    let name = move || person.with(|p| p.as_ref().map(|p| p.name.clone()).unwrap_or_default());
    let own_huddle = move || {
        snapshot
            .with(|s| s.huddles.as_ref().map(|h| h.own))
            .filter(|_| get(|p| p.is_self))
    };
    let accessible_name = move || {
        let Some(p) = person.get() else {
            return String::new();
        };
        // Every state that applies, so "speaking while a sound plays" or
        // "muted in another huddle" is read out in full.
        let mut states = vec![];
        if !p.audible {
            states.push(crate::i18n::t("In another huddle"));
        }
        // Mute and deafen are independent; both are read when both apply.
        if p.muted {
            states.push(crate::i18n::t("Muted"));
        }
        if p.deafened {
            states.push(crate::i18n::t("Deafened"));
        }
        if p.speaking {
            states.push(crate::i18n::t("Speaking"));
        }
        if p.soundboard {
            states.push(crate::i18n::t("Playing a sound"));
        }
        if p.is_self && snapshot.with(|s| s.muted_speech) {
            states.push(crate::i18n::t("You’re muted"));
        }
        if states.is_empty() {
            states.push(crate::i18n::t("Listening"));
        }
        let label = thiscord_frontend::localized_format!(
            crate::i18n::language(),
            "{}: {state}",
            p.name,
            state = states.join(" · ")
        );
        match own_huddle() {
            Some(huddle) => format!("{label} · {}", huddle_name(huddle)),
            None => label,
        }
    };
    view! {
        <div class="overlay-person" class:overlay-self=move || get(|p| p.is_self) class:overlay-speaking=move || get(|p| p.speaking)
            class:overlay-soundboard=move || get(|p| p.soundboard) class:overlay-away=move || !get(|p| p.audible)>
            <span class="sr-only">{accessible_name}</span>
            <span class="contents" aria-hidden="true"><crate::avatar::Avatar class="overlay-avatar" name=Signal::derive(name) avatar_id=Signal::derive(move || person.with(|p| p.as_ref().and_then(|p| p.avatar_id)))/></span>
            <span class="overlay-label" aria-hidden="true"><span class="truncate">{name}</span>
                {move || own_huddle().map(|huddle| view! {
                    <span class="overlay-huddle" data-huddle=huddle.to_string() aria-hidden="true"><span class="huddle-dot"></span><span class="truncate">{huddle_name(huddle)}</span></span>
                })}
                // Marks combine: mute/deafen stay visible for people in other huddles.
                <Show when=move || get(|p| !p.audible || p.soundboard || p.deafened || p.muted || p.speaking)>
                    <span class="overlay-status" aria-hidden="true">
                        <Show when=move || !get(|p| p.audible)><span class="overlay-icon"><StrokeIcon path=SPEAKER_OFF/></span></Show>
                        <Show when=move || get(|p| p.soundboard)><span class="overlay-icon overlay-note"><NoteIcon/></span></Show>
                        <Show when=move || get(|p| p.deafened)><span class="overlay-icon"><StrokeIcon path=DEAFEN/></span></Show>
                        <Show when=move || get(|p| p.muted && !p.deafened)><span class="overlay-icon"><StrokeIcon path=MIC_OFF/></span></Show>
                        <Show when=move || get(|p| p.speaking && !p.muted && !p.deafened)>"•"</Show>
                    </span>
                </Show>
                // Talking for a second while muted or deafened.
                <Show when=move || get(|p| p.is_self) && snapshot.with(|s| s.muted_speech)>
                    <span class="overlay-muted-hint">{move || crate::i18n::t("You’re muted")}</span>
                </Show>
            </span>
            <Show when=move || get(|p| p.is_self)>
                <span class="overlay-actions">
                    // Deafened also silences your microphone; Unmute undeafens too.
                    <button aria-pressed=move || get(|p| p.muted || p.deafened) disabled=move || busy.get()
                        on:click=move |_| toggle.run(thiscord_shared::audio::AudioToggle::Mute)>
                        {move || if get(|p| p.muted || p.deafened) { crate::i18n::t("Unmute") } else { crate::i18n::t("Mute") }}
                    </button>
                    <button aria-pressed=move || get(|p| p.deafened) disabled=move || busy.get()
                        on:click=move |_| toggle.run(thiscord_shared::audio::AudioToggle::Deafen)>
                        {move || if get(|p| p.deafened) { crate::i18n::t("Undeafen") } else { crate::i18n::t("Deafen") }}
                    </button>
                </span>
            </Show>
        </div>
    }
}

/// The admin relay controls only the on/off preference of a user's desktop.
#[component]
fn RemoteOverlayToggle(control: crate::audio_control::AudioControl) -> impl IntoView {
    let enabled = RwSignal::new(true);
    let busy = RwSignal::new(true);
    let error = RwSignal::new(String::new());
    let loaded = RwSignal::new(false);
    control.poll::<bool>("overlay_enabled", move |result| {
        if loaded.get_untracked() && busy.get_untracked() {
            return;
        }
        match result {
            Ok(value) => {
                enabled.set(value);
                loaded.set(true);
                busy.set(false);
            }
            Err(message) => error.set(message),
        }
    });
    view! {
        <section class="space-y-2 rounded-lg border border-white/15 p-4">
            <h3 class="font-semibold">{move || crate::i18n::t("In-game voice overlay")}</h3>
            <label class="flex items-center gap-3">
                <input type="checkbox" prop:checked=move || enabled.get() disabled=move || busy.get()
                    on:change=move |ev| {
                        let value = event_target_checked(&ev);
                        busy.set(true);
                        leptos::task::spawn_local(async move {
                            let result = control.invoke::<()>("overlay_enable", json!({"enabled": value})).await;
                            if busy.is_disposed() { return; }
                            match result {
                                Ok(()) => { enabled.set(value); error.set(String::new()); },
                                Err(message) => error.set(message),
                            }
                            busy.set(false);
                        });
                    }/>
                {move || crate::i18n::t("Show voice participants when Thiscord is out of focus")}
            </label>
            <p class="text-sm text-white/60">{move || crate::i18n::t("Overlay position is set on the user's computer.")}</p>
            <p class="text-sm text-red-300" role="status">{move || crate::i18n::message(error.get())}</p>
        </section>
    }
}

#[component]
pub fn OverlaySettings(
    #[prop(default = crate::audio_control::AudioControl::default())]
    control: crate::audio_control::AudioControl,
) -> impl IntoView {
    if control.is_remote() {
        return view! { <RemoteOverlayToggle control=control/> }.into_any();
    }
    view! { <LocalOverlaySettings control=control/> }.into_any()
}

#[component]
fn LocalOverlaySettings(control: crate::audio_control::AudioControl) -> impl IntoView {
    let status = RwSignal::new(None::<OverlayStatus>);
    let busy = RwSignal::new(true);
    // Distances being typed; polling must not overwrite them before they save.
    let dirty = RwSignal::new(false);
    let error = RwSignal::new(String::new());
    let offset_x = RwSignal::new(String::new());
    let offset_y = RwSignal::new(String::new());
    let accept = move |value: OverlayStatus| {
        offset_x.set(value.settings.offset_x.to_string());
        offset_y.set(value.settings.offset_y.to_string());
        status.set(Some(value));
    };
    let refresh = move || {
        leptos::task::spawn_local(async move {
            let result = native::<OverlayStatus>("overlay_settings", json!({})).await;
            if status.is_disposed() || dirty.get_untracked() {
                return;
            }
            if let Ok(value) = result {
                accept(value);
            }
        });
    };
    // Follow Done/shortcut changes promptly while positioning mode is on.
    let (abort, registration) = futures_util::future::AbortHandle::new_pair();
    on_cleanup(move || abort.abort());
    leptos::task::spawn_local(async move {
        let _ = futures_util::future::Abortable::new(
            async move {
                loop {
                    gloo_timers::future::TimeoutFuture::new(400).await;
                    let unlocked = status
                        .try_get_untracked()
                        .flatten()
                        .is_some_and(|s| s.layout.unlocked);
                    if unlocked && !busy.get_untracked() {
                        refresh();
                    }
                }
            },
            registration,
        )
        .await;
    });
    control.poll::<OverlayStatus>("overlay_settings", move |result| {
        if status.get_untracked().is_some() && (busy.get_untracked() || dirty.get_untracked()) {
            return;
        }
        match result {
            Ok(value) => {
                accept(value);
                busy.set(false);
            }
            Err(message) => error.set(message),
        }
    });
    let settings = move || status.get().map(|s| s.settings).unwrap_or_default();
    let save = move |change: &dyn Fn(&mut OverlaySettings)| {
        let Some(mut next) = status.get_untracked().map(|s| s.settings) else {
            return;
        };
        change(&mut next);
        busy.set(true);
        leptos::task::spawn_local(async move {
            let result = native::<()>("overlay_settings_save", json!({ "settings": next })).await;
            if busy.is_disposed() {
                return;
            }
            dirty.set(false);
            match result {
                Ok(()) => error.set(String::new()),
                Err(message) => error.set(message),
            }
            busy.set(false);
            refresh();
        });
    };
    let save_offsets = move || {
        let parse = |value: String| {
            value
                .trim()
                .parse::<u16>()
                .ok()
                .filter(|v| *v <= MAX_OFFSET)
        };
        match (
            parse(offset_x.get_untracked()),
            parse(offset_y.get_untracked()),
        ) {
            (Some(x), Some(y)) => save(&move |s| {
                s.offset_x = x;
                s.offset_y = y;
            }),
            _ => error.set("Enter a distance between 0 and 4096 pixels".into()),
        }
    };
    let act = move |action: OverlayAction| {
        busy.set(true);
        leptos::task::spawn_local(async move {
            let result = native::<()>("overlay_action", json!({ "action": action })).await;
            if busy.is_disposed() {
                return;
            }
            error.set(result.err().unwrap_or_default());
            busy.set(false);
            refresh();
        });
    };
    let unlocked = move || status.get().is_some_and(|s| s.layout.unlocked);
    let locked_out = move || busy.get() || status.get().is_none();
    view! {
        <section class="space-y-3 rounded-lg border border-white/15 p-4" aria-label=move || crate::i18n::t("In-game voice overlay")>
            <h3 class="font-semibold">{move || crate::i18n::t("In-game voice overlay")}</h3>
            <label class="flex items-center gap-3 text-sm">
                <input type="checkbox" prop:checked=move || settings().enabled disabled=locked_out
                    on:change=move |ev| { let value = event_target_checked(&ev); save(&move |s| s.enabled = value); }/>
                {move || crate::i18n::t("Show voice participants when Thiscord is out of focus")}
            </label>
            <label class="flex items-center gap-3 text-sm">
                <input type="checkbox" prop:checked=move || settings().visibility_button disabled=move || locked_out() || !settings().enabled
                    on:change=move |ev| { let value = event_target_checked(&ev); save(&move |s| s.visibility_button = value); }/>
                {move || crate::i18n::t("Show a hide/show button on the overlay")}
            </label>
            <p class="settings-hint">{move || crate::i18n::t("The small button sits in the overlay's corner and stays visible while the roster is hidden. It is faint until you point at it.")}</p>

            <fieldset class="space-y-3" disabled=move || locked_out() || !settings().enabled>
                <legend class="mb-2 text-sm font-semibold text-white/80">{move || crate::i18n::t("Position")}</legend>
                <div class="grid max-w-xs grid-cols-2 gap-2" role="group" aria-label=move || crate::i18n::t("Corner")>
                    {[OverlayCorner::TopLeft, OverlayCorner::TopRight, OverlayCorner::BottomLeft, OverlayCorner::BottomRight].map(|corner| view! {
                        <button type="button" class="rounded-md border border-white/10 bg-white/5 px-3 py-2 text-sm hover:bg-white/10 aria-pressed:border-indigo-400 aria-pressed:bg-indigo-500/20"
                            aria-pressed=move || settings().corner == corner
                            on:click=move |_| save(&move |s| s.corner = corner)>
                            {move || crate::i18n::t(corner.label())}
                        </button>
                    })}
                </div>
                <label class="settings-field">
                    <span>{move || crate::i18n::t("Display")}</span>
                    <select on:change=move |ev| {
                        let value = event_target_value(&ev);
                        save(&move |s| s.display = (!value.is_empty()).then(|| value.clone()));
                    }>
                        <option value="" selected=move || settings().display.is_none()>{move || crate::i18n::t("Same display as Thiscord")}</option>
                        {move || {
                            let current = settings().display;
                            let mut displays = status.get().map(|s| s.displays).unwrap_or_default();
                            // Keep a disconnected saved display selectable instead of silently dropping it.
                            if let Some(name) = current.as_ref().filter(|n| !displays.iter().any(|d| &d.name == *n)) {
                                displays.push(thiscord_shared::overlay::OverlayDisplay { name: name.clone(), width: 0, height: 0, primary: false });
                            }
                            displays.into_iter().enumerate().map(|(index, display)| {
                                let label = if display.width == 0 {
                                    thiscord_frontend::localized_format!(crate::i18n::language(), "{} (disconnected)", display.name)
                                } else if display.primary {
                                    thiscord_frontend::localized_format!(crate::i18n::language(), "Display {index} · {width}×{height} · primary", index = index + 1, width = display.width, height = display.height)
                                } else {
                                    thiscord_frontend::localized_format!(crate::i18n::language(), "Display {index} · {width}×{height}", index = index + 1, width = display.width, height = display.height)
                                };
                                let selected = current.as_ref() == Some(&display.name);
                                view! { <option value=display.name.clone() selected=selected>{label}</option> }
                            }).collect_view()
                        }}
                    </select>
                </label>
                <div class="grid grid-cols-2 gap-3">
                    <label class="settings-field">
                        <span>{move || if settings().corner.right() { crate::i18n::t("From right edge (px)") } else { crate::i18n::t("From left edge (px)") }}</span>
                        <input type="number" min="0" max=MAX_OFFSET.to_string() step="1" prop:value=move || offset_x.get()
                            on:input=move |ev| { dirty.set(true); offset_x.set(event_target_value(&ev)); }
                            on:change=move |_| save_offsets()/>
                    </label>
                    <label class="settings-field">
                        <span>{move || if settings().corner.bottom() { crate::i18n::t("From bottom edge (px)") } else { crate::i18n::t("From top edge (px)") }}</span>
                        <input type="number" min="0" max=MAX_OFFSET.to_string() step="1" prop:value=move || offset_y.get()
                            on:input=move |ev| { dirty.set(true); offset_y.set(event_target_value(&ev)); }
                            on:change=move |_| save_offsets()/>
                    </label>
                </div>
                <div class="settings-actions justify-start">
                    <button type="button" class=move || if unlocked() { "settings-primary" } else { "settings-secondary" }
                        on:click=move |_| act(OverlayAction::ToggleUnlock)>
                        {move || if unlocked() { crate::i18n::t("Done moving") } else { crate::i18n::t("Move on screen") }}
                    </button>
                    <button type="button" class="settings-secondary" on:click=move |_| {
                        let defaults = OverlaySettings::default();
                        save(&move |s| {
                            s.corner = defaults.corner;
                            s.offset_x = defaults.offset_x;
                            s.offset_y = defaults.offset_y;
                            s.display = None;
                        });
                    }>{move || crate::i18n::t("Reset position")}</button>
                </div>
                <p class="settings-hint">{move || crate::i18n::t("Move on screen shows the overlay so you can drag it anywhere. It snaps to the nearest corner when you press Done. Some Linux (Wayland) and macOS fullscreen setups do not allow apps to move windows.")}</p>
            </fieldset>
            <p class="settings-hint">{move || crate::i18n::t("Hover over your own entry to mute or deafen. The rest of the roster passes clicks through. Green rings show who is talking. Use windowed or borderless games; exclusive fullscreen is not supported.")}</p>
            <p class="text-sm text-red-300" role="status">{move || crate::i18n::message(error.get())}</p>
        </section>
    }
}
