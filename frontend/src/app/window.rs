use crate::account_client::native;
use leptos::prelude::*;
use serde_json::json;

#[component]
pub fn WindowSettings() -> impl IntoView {
    let enabled = RwSignal::new(false);
    let loaded = RwSignal::new(false);
    let busy = RwSignal::new(false);
    let error = RwSignal::new(String::new());
    leptos::task::spawn_local(async move {
        let result = native::<bool>("window_close_to_tray", json!({})).await;
        if loaded.try_get_untracked().is_none() {
            return;
        }
        match result {
            Ok(value) => {
                enabled.set(value);
                loaded.set(true);
            }
            Err(message) => error.set(message),
        }
    });
    view! {
        <div class="settings-card">
            <h2 class="settings-panel-title text-xl font-semibold">{move || crate::i18n::t("Desktop")}</h2>
            <label class="flex items-center gap-3">
                <input type="checkbox" prop:checked=move || enabled.get()
                    disabled=move || !loaded.get() || busy.get()
                    on:change=move |ev| {
                        if busy.get_untracked() { return; }
                        let previous = enabled.get_untracked();
                        let value = event_target_checked(&ev);
                        enabled.set(value);
                        busy.set(true);
                        error.set(String::new());
                        leptos::task::spawn_local(async move {
                            let result = native::<()>("window_set_close_to_tray", json!({"enabled":value})).await;
                            if busy.try_get_untracked().is_none() { return; }
                            if let Err(message) = result {
                                enabled.set(previous);
                                error.set(message);
                            }
                            busy.set(false);
                        });
                    }/>
                {move || crate::i18n::t("Keep Thiscord running when I close the window")}
            </label>
            <p class="settings-hint">{move || crate::i18n::t("Calls and screen sharing continue in the background. Reopen Thiscord from the tray, menu bar, or taskbar. Choose Quit Thiscord to exit.")}</p><p class="settings-hint">{move || crate::i18n::t("Off by default. Changes save automatically on this computer.")}</p>
            <Show when=move || busy.get()><p role="status">{move || crate::i18n::t("Saving…")}</p></Show>
            <p role="status" class="text-red-300">{move || crate::i18n::message(error.get())}</p>
        </div>
    }
}

thread_local! {
    /// The desktop main window's zoom in percent (`native_window::Zoom`).
    static ZOOM: ArcRwSignal<u16> = ArcRwSignal::new(thiscord_frontend::zoom::DEFAULT);
    /// A level was chosen here; the startup read must not replace it.
    static ZOOM_CHOSEN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}
fn zoom() -> ArcRwSignal<u16> {
    ZOOM.with(Clone::clone)
}
/// Applies and saves a zoom level; resolves with the error, if any.
async fn set_zoom(level: u16) -> Result<(), String> {
    let level = thiscord_frontend::zoom::snap(level);
    // Replies can arrive out of order; the native side applies this same
    // snapped level, so the newest request stays the one shown.
    ZOOM_CHOSEN.with(|c| c.set(true));
    zoom().set(level);
    native::<u16>("window_zoom", json!({"level":level}))
        .await
        .map(|_| ())
}
/// Desktop only: Ctrl/⌘ + `=`/`-`/`0` zoom the app (see `thiscord_frontend::zoom`).
/// The saved level was applied before the window appeared; this loads it.
pub(super) fn install_zoom() {
    leptos::task::spawn_local(async {
        if let Ok(level) = native::<u16>("window_zoom", json!({})).await
            && !ZOOM_CHOSEN.with(std::cell::Cell::get)
        {
            zoom().set(level);
        }
    });
    let listener = window_event_listener(leptos::ev::keydown, |e| {
        if e.is_composing() || e.default_prevented() {
            return;
        }
        let (key, code) = (e.key(), e.code());
        let keys = thiscord_frontend::keyboard::Keys {
            key: &key,
            code: &code,
            control: e.ctrl_key(),
            shift: e.shift_key(),
            alt: e.alt_key(),
            meta: e.meta_key(),
        };
        let Some(step) = thiscord_frontend::zoom::step(&keys) else {
            return;
        };
        // A shortcut recorded for an app command keeps working. Handled
        // first, so preventing the default also stops the app's own handler.
        if thiscord_frontend::zoom::yields(
            &super::keyboard::bindings_untracked(),
            &keys,
            super::audio::editable(e.target()),
        ) {
            return;
        }
        e.prevent_default();
        let level = thiscord_frontend::zoom::apply(zoom().get_untracked(), step);
        leptos::task::spawn_local(async move {
            let _ = set_zoom(level).await;
        });
    });
    // Lives as long as the app window.
    std::mem::forget(listener);
}
/// Settings → Appearance on desktop: the app zoom, saved on this computer.
#[component]
pub fn ZoomSettings() -> impl IntoView {
    use thiscord_frontend::zoom::{DEFAULT, LEVELS, Step, apply};
    let level = Signal::derive(|| zoom().get());
    let error = RwSignal::new(String::new());
    let change = move |next: u16| {
        error.set(String::new());
        leptos::task::spawn_local(async move {
            if let Err(message) = set_zoom(next).await
                && !error.is_disposed()
            {
                error.set(message);
            }
        });
    };
    view! {
        <section class="settings-card">
            <h3>{move || crate::i18n::t("Zoom")}</h3>
            <p class="settings-hint">{move || crate::i18n::t("Makes everything in Thiscord larger or smaller on this computer. Shortcuts: Ctrl and + or =, Ctrl and -, Ctrl and 0 to reset (⌘ on macOS).")}</p>
            <div class="flex flex-wrap items-center gap-2">
                <button type="button" class="rounded bg-white/10 px-3 py-2 disabled:opacity-40" aria-label=move || crate::i18n::t("Zoom out") disabled={move || level.get() <= LEVELS[0]} on:click=move |_| change(apply(level.get_untracked(), Step::Out))>"−"</button>
                <select class="rounded bg-surface p-2" aria-label=move || crate::i18n::t("Zoom") prop:value=move || level.get().to_string() on:change=move |e| if let Ok(next) = event_target_value(&e).parse() { change(next) }>
                    {LEVELS.map(|l| view! {<option value=l.to_string()>{format!("{l}%")}</option>})}
                </select>
                <button type="button" class="rounded bg-white/10 px-3 py-2 disabled:opacity-40" aria-label=move || crate::i18n::t("Zoom in") disabled={move || level.get() >= LEVELS[LEVELS.len() - 1]} on:click=move |_| change(apply(level.get_untracked(), Step::In))>"+"</button>
                <button type="button" class="rounded bg-white/10 px-3 py-2 disabled:opacity-40" disabled=move || level.get() == DEFAULT on:click=move |_| change(DEFAULT)>{move || crate::i18n::t("Reset")}</button>
            </div>
            <p role="status" class="text-red-300">{move || crate::i18n::message(error.get())}</p>
        </section>
    }
}
