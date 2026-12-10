//! The phone back button and gesture in the web client (`docs/web.md`). Phone
//! layouts show a list or the open conversation, and optionally a member
//! drawer above it: each of those levels owns one browser history entry, so
//! Back returns to the list instead of leaving Thiscord. Wide layouts and the
//! desktop app add no history entries.
use super::Ui;
use leptos::prelude::*;
use std::cell::Cell;
use wasm_bindgen::JsValue;

/// Matches the `max-width: 767px` phone layout in style.css.
const PHONE_BELOW: f64 = 768.0;
const DEPTH: &str = "thiscordDepth";

thread_local! {
    /// History entries this page pushed above its base entry.
    static PUSHED: Cell<u8> = const { Cell::new(0) };
    /// The depth our own `history.go` is travelling to; its `popstate` is
    /// not the user's.
    static EXPECT: Cell<Option<u8>> = const { Cell::new(None) };
}

fn phone() -> bool {
    window()
        .inner_width()
        .ok()
        .and_then(|w| w.as_f64())
        .is_some_and(|w| w < PHONE_BELOW)
}

fn depth_of(state: &JsValue) -> u8 {
    js_sys::Reflect::get(state, &DEPTH.into())
        .ok()
        .and_then(|d| d.as_f64())
        .map_or(0, |d| d.clamp(0.0, 2.0) as u8)
}

/// Whether a member drawer covers the phone content view (only groups have
/// one at Home).
fn drawer(ui: Ui) -> bool {
    ui.members.drawer_open()
        || (ui.navigation.with(|n| n.current().guild.is_none())
            && ui.friends.members_open.get()
            && ui
                .friends
                .selected
                .get()
                .is_some_and(|id| ui.friends.group(id).is_some()))
}

/// How many entries the current view owns: list 0, content 1, drawer 2.
fn wanted(ui: Ui, phone: bool) -> u8 {
    let content = phone && super::mobile_content(ui);
    u8::from(content) + u8::from(content && drawer(ui))
}

/// Travel back to `depth`, marking the resulting `popstate` as ours.
fn back_to(history: &web_sys::History, from: u8, depth: u8) {
    PUSHED.set(depth);
    if history.go_with_delta(-i32::from(from - depth)).is_ok() {
        EXPECT.set(Some(depth));
    }
}

pub(super) fn track(ui: Ui) {
    if !crate::account_client::web_app() {
        return;
    }
    let Ok(history) = window().history() else {
        return;
    };
    // A reload keeps the entries this page pushed before: start from there,
    // so the first sync pops back to the list's entry.
    PUSHED.set(history.state().map_or(0, |state| depth_of(&state)));
    // Rotating a phone can cross the breakpoint.
    let is_phone = RwSignal::new(phone());
    let resize = window_event_listener(leptos::ev::resize, move |_| {
        if is_phone.get_untracked() != phone() {
            is_phone.set(phone());
        }
    });
    Effect::new(move |_| {
        let wanted = wanted(ui, is_phone.get());
        let pushed = PUSHED.get();
        let Ok(history) = window().history() else {
            return;
        };
        if wanted > pushed {
            // One entry per level, never one per channel switch.
            for depth in pushed + 1..=wanted {
                let state = js_sys::Object::new();
                let _ = js_sys::Reflect::set(&state, &DEPTH.into(), &f64::from(depth).into());
                let _ = history.push_state_with_url(&state, "", None);
            }
            PUSHED.set(wanted);
        } else if wanted < pushed {
            // Closed on screen: drop our entries so Back does not replay them.
            back_to(&history, pushed, wanted);
        }
    });
    let listener = window_event_listener(leptos::ev::popstate, move |event| {
        let depth = depth_of(&event.state());
        // While our own travel is pending, its stops above the target are ours.
        if let Some(expected) = EXPECT.get() {
            if depth == expected {
                EXPECT.set(None);
            }
            if depth >= expected {
                return;
            }
        }
        let wanted = wanted(ui, is_phone.get_untracked());
        if depth > wanted {
            // Forward onto an entry for a view that is closed: step back.
            PUSHED.set(depth);
            if let Ok(history) = window().history() {
                back_to(&history, depth, wanted);
            }
            return;
        }
        // Back: close the levels above the entry. Entries this page did not
        // push have depth 0 and return to the list.
        PUSHED.set(depth);
        if depth < 2 && wanted >= 2 {
            ui.members.close_drawer();
            ui.friends.members_open.set(false);
        }
        if depth < 1 && wanted >= 1 {
            ui.mobile_content.set(false);
            // Like the conversation's own back button.
            if ui
                .navigation
                .with_untracked(|n| n.current().guild.is_none())
            {
                ui.friends.selected.set(None);
            }
        }
    });
    on_cleanup(move || {
        listener.remove();
        resize.remove();
    });
}
