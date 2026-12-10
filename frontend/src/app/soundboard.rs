//! Guild soundboard: a call control that plays sounds for everyone in the call,
//! and the server settings page that manages them. On desktop, audio never
//! enters WASM: the native process downloads and mixes clips after the server
//! relays a play. The web client plays them through its WebAudio call graph.
use super::{
    Ui, client,
    icons::{Glyph, Icon},
    settings::ConfirmButton,
};
use leptos::{prelude::*, wasm_bindgen::JsCast};
use serde_json::json;
use thiscord_shared::{ChannelId, GuildId, SoundId, soundboard::*};

/// Built-in names are translated; uploaded names are the server's own text.
fn label(sound: &Sound) -> String {
    if sound.builtin {
        crate::i18n::message(sound.name.clone())
    } else {
        sound.name.clone()
    }
}

fn uploaded(state: &SoundboardState) -> usize {
    state.sounds.iter().filter(|s| !s.builtin).count()
}

async fn send(ui: Ui, request: &SoundboardRequest) -> Result<SoundboardState, String> {
    let token = ui.token.get_untracked();
    client::api_request(SOUNDBOARD_PATH, request, token.as_deref()).await
}

/// The voice dock's last sound list (account, guild, call channel), shown at
/// once on the next open while a background reload refreshes it. Management
/// changes in Server settings and signing out drop it; the dock's own Add
/// replaces it. Every change bumps the generation, so a reload that started
/// earlier never writes back an older list.
type CacheKey = (thiscord_shared::AccountId, GuildId, ChannelId);
thread_local! {
    static CACHE: std::cell::RefCell<Option<(CacheKey, SoundboardState)>> =
        const { std::cell::RefCell::new(None) };
    static GENERATION: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}
fn generation() -> u64 {
    GENERATION.with(std::cell::Cell::get)
}
fn changed() {
    GENERATION.with(|generation| generation.set(generation.get().wrapping_add(1)));
}
fn cache_key(ui: Ui, guild_id: GuildId, channel_id: ChannelId) -> Option<CacheKey> {
    let account = ui.account.with_untracked(|a| a.as_ref().map(|a| a.id))?;
    Some((account, guild_id, channel_id))
}
fn cached(key: &CacheKey) -> Option<SoundboardState> {
    CACHE.with(|cache| {
        cache
            .borrow()
            .as_ref()
            .filter(|(cached, _)| cached == key)
            .map(|(_, state)| state.clone())
    })
}
fn remember(key: CacheKey, state: &SoundboardState) {
    CACHE.with(|cache| *cache.borrow_mut() = Some((key, state.clone())));
}
/// Signing out or switching accounts (`servers::reset_session`).
pub(super) fn reset_cache() {
    forget(None);
}
/// Forgets the cached list (all guilds when `None`).
fn forget(guild: Option<GuildId>) {
    changed();
    CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        if guild.is_none_or(|guild| cache.as_ref().is_some_and(|((_, g, _), _)| *g == guild)) {
            *cache = None;
        }
    });
}

fn call(ui: Ui) -> Option<(GuildId, ChannelId)> {
    let voice = ui.voice.get();
    ui.voice_location
        .get()
        .filter(|l| voice.soundboard && Some(l.channel_id) == voice.channel_id)
        .map(|l| (l.guild_id, l.channel_id))
}

#[component]
pub(super) fn SoundboardControls(ui: Ui) -> impl IntoView {
    let open = RwSignal::new(false);
    let sounds = RwSignal::new(None::<Result<SoundboardState, String>>);
    let notice = RwSignal::new(String::new());
    // Whether the notice confirms an added sound rather than reporting a problem.
    let added = RwSignal::new(false);
    let position = RwSignal::new((8.0, 8.0));
    let group = NodeRef::<leptos::html::Div>::new();
    let trigger = NodeRef::<leptos::html::Button>::new();
    let adding = RwSignal::new(false);
    // Memoized: voice status updates often and must not remount the dialog.
    let guild = Memo::new(move |_| call(ui).map(|(guild, _)| guild));
    let can_manage = move || sounds.with(|s| matches!(s, Some(Ok(state)) if state.can_manage));
    let available = move || {
        (client::desktop() || super::audio::browser_voice(ui))
            && ui.voice.get().connected
            && call(ui).is_some()
    };
    let close = move || {
        if let Some(button) = trigger.get_untracked() {
            let _ = button.focus();
        }
        open.set(false);
    };
    Effect::new(move |_| {
        if !available() {
            open.set(false);
        }
    });
    // The cache is keyed by account, server and call channel, so another
    // account or server's call never shows it.
    // Permissions and sounds can change at any time: show the cached list at
    // once and reload it on every open.
    Effect::new(move |_| {
        if !open.get() {
            return;
        }
        // Voice status updates often; only opening (re)loads the list.
        let Some((guild_id, channel_id)) = untrack(|| call(ui)) else {
            return;
        };
        // Open beside the voice dock, bottom-aligned, so call status stays visible.
        if let Some(button) = trigger.get_untracked() {
            let dock = button
                .closest(".user-dock")
                .ok()
                .flatten()
                .map(|dock| dock.get_bounding_client_rect())
                .unwrap_or_else(|| button.get_bounding_client_rect());
            let size = |value: Result<leptos::wasm_bindgen::JsValue, _>, fallback| {
                value.ok().and_then(|v| v.as_f64()).unwrap_or(fallback)
            };
            let (width, height) = (
                size(window().inner_width(), 800.0),
                size(window().inner_height(), 600.0),
            );
            // The popover is at most 440 px wide (style.css); keep it on screen.
            position.set((
                (dock.right() + 8.0).min(width - 448.0).max(8.0),
                (height - dock.bottom()).max(8.0),
            ));
        }
        let key = cache_key(ui, guild_id, channel_id);
        sounds.set(key.as_ref().and_then(cached).map(Ok));
        // Each open makes every earlier, still-running refresh stale.
        changed();
        let started = generation();
        notice.set(String::new());
        added.set(false);
        leptos::task::spawn_local(async move {
            let request = SoundboardRequest::List {
                guild_id,
                channel_id: Some(channel_id),
            };
            let result = send(ui, &request).await;
            // Signed out, switched account, or the list changed meanwhile
            // (an Add here, edits in Server settings): this answer is stale.
            if generation() != started || cache_key(ui, guild_id, channel_id) != key {
                return;
            }
            match (&result, key) {
                (Ok(state), Some(key)) => remember(key, state),
                (Ok(_), None) => {}
                // Lost access or a failed reload: never keep showing old sounds.
                (Err(_), _) => forget(Some(guild_id)),
            }
            if !sounds.is_disposed()
                && open.get_untracked()
                && untrack(|| call(ui)) == Some((guild_id, channel_id))
                && sounds.with_untracked(|current| current.as_ref() != Some(&result))
            {
                sounds.set(Some(result));
            }
        });
        let outside = window_event_listener(leptos::ev::pointerdown, move |e| {
            let inside = e
                .target()
                .and_then(|t| t.dyn_into::<web_sys::Node>().ok())
                .is_some_and(|target| {
                    group
                        .get_untracked()
                        .is_some_and(|group| group.contains(Some(&target)))
                });
            if !inside {
                open.set(false);
            }
        });
        let resize = window_event_listener(leptos::ev::resize, move |_| open.set(false));
        on_cleanup(move || {
            outside.remove();
            resize.remove();
        });
    });
    let play = move |sound_id: SoundId| {
        let Some((guild_id, channel_id)) = untrack(|| call(ui)) else {
            return;
        };
        notice.set(String::new());
        added.set(false);
        leptos::task::spawn_local(async move {
            // Native process on desktop, browser voice in the web client.
            let result = crate::audio_control::AudioControl::default()
                .invoke::<()>(
                    "voice_soundboard_play",
                    json!({"guildId":guild_id,"channelId":channel_id,"soundId":sound_id}),
                )
                .await;
            if let Err(error) = result
                && !notice.is_disposed()
            {
                notice.set(error);
                added.set(false);
            }
        });
    };
    view! {<Show when=available>
        <div node_ref=group class="contents" on:keydown=move |e| {
            if e.key() == "Escape" && open.get_untracked() { e.prevent_default(); e.stop_propagation(); close(); }
        }>
            <button node_ref=trigger type="button" class="icon-button voice-action" aria-label=move || crate::i18n::t("Soundboard")
                data-tip=move || crate::i18n::t("Soundboard") aria-haspopup="dialog" aria-expanded=move || open.get().to_string()
                on:click=move |_| open.update(|value| *value = !*value)><Icon kind=Glyph::Soundboard/></button>
            <Show when=move || open.get()>
                <div class="soundboard-popover" role="dialog" aria-label=move || crate::i18n::t("Soundboard")
                    style:left=move || format!("{}px", position.get().0) style:bottom=move || format!("{}px", position.get().1)>
                    <div class="soundboard-head">
                        <h2 class="soundboard-title"><Icon kind=Glyph::Soundboard/><span>{move || crate::i18n::t("Soundboard")}</span></h2>
                        <Show when=can_manage>
                            <button type="button" class="soundboard-add" aria-label=move || crate::i18n::t("Add a sound") data-tip=move || crate::i18n::t("Add a sound")
                                aria-haspopup="dialog" on:click=move |_| adding.set(true)><Icon kind=Glyph::Plus/><span>{move || crate::i18n::t("Add")}</span></button>
                        </Show>
                    </div>
                    {move || match sounds.get() {
                        None => view! {<p class="soundboard-empty">{move || crate::i18n::t("Loading sounds…")}</p>}.into_any(),
                        Some(Err(error)) => view! {<p class="soundboard-empty" role="alert">{error}</p>}.into_any(),
                        Some(Ok(state)) if state.sounds.is_empty() => view! {<p class="soundboard-empty">{move || if state.can_manage {
                            crate::i18n::t("No sounds yet. Press Add to upload one.")
                        } else {
                            crate::i18n::t("This server has no sounds yet.")
                        }}</p>}.into_any(),
                        Some(Ok(state)) => view! {<div class="soundboard-grid" on:keydown=move |e| super::keyboard::rove_grid(&e, ".soundboard-sound")>{state.sounds.into_iter().map(|sound| {
                            let id = sound.id;
                            let name = label(&sound);
                            let title = name.clone();
                            view! {<button type="button" class="soundboard-sound" title=title on:click=move |_| play(id)>
                                {sound.emoji.map(|emoji| view! {<span class="soundboard-emoji" aria-hidden="true">{emoji}</span>})}
                                <span class="soundboard-name">{name}</span>
                            </button>}
                        }).collect_view()}</div>}.into_any(),
                    }}
                    <Show when=move || !notice.get().is_empty()><p class="soundboard-notice" class:soundboard-success=move || added.get() role="status">{move || crate::i18n::message(notice.get())}</p></Show>
                </div>
            </Show>
            {move || guild.get().map(|guild| view! {
                <super::sound_upload::AddSound ui=ui guild=guild open=adding on_added=Callback::new(move |(state, name): (SoundboardState, String)| {
                    changed();
                    if let Some(key) = untrack(|| call(ui)).and_then(|(guild_id, channel_id)| cache_key(ui, guild_id, channel_id)) {
                        remember(key, &state);
                    }
                    sounds.set(Some(Ok(state)));
                    notice.set(thiscord_frontend::localized_format!(crate::i18n::language(), "Added “{}”. Click it to play it for everyone.", name));
                    added.set(true);
                })/>
            })}
        </div>
    </Show>}
}

/// Sound management for members with Manage server.
#[component]
pub(super) fn Panel(ui: Ui) -> impl IntoView {
    view! {
        <For each=move || { ui.server.get().filter(|s| s.can_manage_bots).map(|s| s.guild.id).into_iter().collect::<Vec<_>>() }
            key=|id| *id children=move |guild| view! {<GuildSounds ui=ui guild=guild/>}/>
    }
}

#[component]
fn GuildSounds(ui: Ui, guild: GuildId) -> impl IntoView {
    let state = RwSignal::new(None::<SoundboardState>);
    let adding = RwSignal::new(false);
    let run = move |request: SoundboardRequest| {
        if ui.busy.get_untracked() {
            return;
        }
        ui.busy.set(true);
        ui.status.set(String::new());
        let session = ui.token.get_untracked();
        leptos::task::spawn_local(async move {
            let result = send(ui, &request).await;
            if state.is_disposed() || ui.token.get_untracked() != session {
                ui.busy.set(false);
                return;
            }
            // Uploads and deletions change what the voice dock lists.
            if !matches!(request, SoundboardRequest::List { .. }) {
                forget(Some(guild));
            }
            match result {
                Ok(next) => {
                    if matches!(request, SoundboardRequest::Delete { .. }) {
                        ui.status.set(crate::i18n::t("Sound deleted").into());
                    }
                    state.set(Some(next));
                }
                Err(error) => {
                    ui.status.set(error);
                    // A stale revision or concurrent change needs a fresh snapshot.
                    if !matches!(request, SoundboardRequest::List { .. })
                        && let Ok(next) = send(
                            ui,
                            &SoundboardRequest::List {
                                guild_id: guild,
                                channel_id: None,
                            },
                        )
                        .await
                        && !state.is_disposed()
                    {
                        state.set(Some(next));
                    }
                }
            }
            ui.busy.set(false);
        });
    };
    run(SoundboardRequest::List {
        guild_id: guild,
        channel_id: None,
    });
    let full = move || {
        state
            .get()
            .is_some_and(|s| uploaded(&s) >= s.limit as usize)
    };
    view! {
        <section class="settings-card sound-add-card">
            <div class="min-w-0 flex-1">
                <h3>{move || crate::i18n::t("Add a sound")}</h3>
                <p class="settings-hint">{move || crate::i18n::t("Upload a recording and choose up to 5 seconds of it to play. Loudness is evened out automatically. You can also add sounds with the Add button in the soundboard during a call.")}</p>
                // Why Add sound is unavailable, next to the button it disables.
                <Show when=full><p class="settings-hint sound-add-full" id="sound-add-full">{move || crate::i18n::t("This server has used all its custom sound slots. Delete one below to add another.")}</p></Show>
            </div>
            <button type="button" class="settings-primary" aria-haspopup="dialog" disabled=move || ui.busy.get() || state.get().is_none() || full()
                aria-describedby=move || full().then_some("sound-add-full")
                on:click=move |_| adding.set(true)><Icon kind=Glyph::Plus/><span>{move || crate::i18n::t("Add sound")}</span></button>
        </section>
        <super::sound_upload::AddSound ui=ui guild=guild open=adding on_added=Callback::new(move |(next, name): (SoundboardState, String)| {
            forget(Some(guild));
            state.set(Some(next));
            ui.status.set(thiscord_frontend::localized_format!(crate::i18n::language(), "Added “{}”", name));
        })/>
        <section class="settings-card">
            <h3>{move || crate::i18n::t("Server sounds")}</h3>
            <p class="settings-hint">{move || state.get().map(|s| thiscord_frontend::localized_format!(crate::i18n::language(), "{count} of {limit} sounds used. Control who can see and play them with the Use soundboard permission in Roles or Channels & permissions.", count = uploaded(&s), limit = s.limit))}</p>
            <p class="settings-hint">{move || crate::i18n::t("Built-in sounds are available in every server and do not count toward the limit.")}</p>
            <ul class="settings-device-list">{move || state.get().map(|current| current.sounds.into_iter().map(|sound| {
                let id = sound.id;
                let revision = current.revision;
                view! {<li>
                    <div class="settings-device-icon" aria-hidden="true">{sound.emoji.clone().map_or_else(|| view! {<Icon kind=Glyph::Soundboard/>}.into_any(), |emoji| view! {<span class="text-xl">{emoji}</span>}.into_any())}</div>
                    <div class="min-w-0 flex-1"><strong class="block truncate">{label(&sound)}</strong><p>{format!("{:.1} s", f64::from(sound.duration_ms) / 1000.0)}</p></div>
                    {if sound.builtin {
                        view! {<span class="settings-badge">{move || crate::i18n::t("Built-in")}</span>}.into_any()
                    } else {
                        view! {<ConfirmButton ui=ui label="Delete" title="Delete this sound?" detail="Everyone in this server will lose access to it. This cannot be undone." target=Signal::stored(label(&sound)) on_confirm=Callback::new(move |()| run(SoundboardRequest::Delete { guild_id: guild, revision, sound_id: id }))/>}.into_any()
                    }}
                </li>}
            }).collect_view())}</ul>
        </section>
    }
}
