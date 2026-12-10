//! Device-local navigation memory for the signed-in account
//! (`docs/navigation.md`). Read from `localStorage` on each use, so other
//! windows of the same account are not overwritten with a stale copy.
use super::Ui;
use leptos::prelude::*;
use std::cell::Cell;
use thiscord_frontend::recall::{Memory, storage_key};
use thiscord_shared::{ChannelId, permissions::Channel};

thread_local! {
    /// A channel selected for the user rather than by them (see [`preselect`]).
    static QUIET: Cell<Option<ChannelId>> = const { Cell::new(None) };
}

fn storage() -> Option<web_sys::Storage> {
    window().local_storage().ok().flatten()
}

fn key(ui: Ui) -> Option<String> {
    ui.account
        .with_untracked(|a| a.as_ref().map(|a| storage_key(a.id)))
}

/// This account's memory on this device; empty when signed out or unavailable.
pub(super) fn read(ui: Ui) -> Memory {
    let text = key(ui).and_then(|key| storage()?.get_item(&key).ok().flatten());
    Memory::load(text.as_deref())
}

/// Changes and saves the memory when `change` reports a change. Device
/// storage is a convenience here: failures leave the app working as before.
pub(super) fn update(ui: Ui, change: impl FnOnce(&mut Memory) -> bool) {
    let Some(key) = key(ui) else {
        return;
    };
    let mut memory = read(ui);
    if change(&mut memory)
        && let Ok(text) = serde_json::to_string(&memory)
        && let Some(storage) = storage()
    {
        let _ = storage.set_item(&key, &text);
    }
}

/// Selects a channel the user did not tap: phones keep showing the channel
/// list with it highlighted instead of jumping into the conversation.
pub(super) fn preselect(ui: Ui, channel: Channel) {
    QUIET.set(Some(channel.id));
    ui.selected_channel.set(Some(channel));
}

/// Whether `opened` is the channel last passed to [`preselect`]; clears it.
pub(super) fn quiet(opened: Option<ChannelId>) -> bool {
    let quiet = QUIET.take();
    opened.is_some() && quiet == opened
}
