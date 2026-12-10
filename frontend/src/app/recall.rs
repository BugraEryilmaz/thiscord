//! Device-local navigation memory for the signed-in account
//! (`docs/navigation.md`). Read from `localStorage` on each use, so other
//! windows of the same account are not overwritten with a stale copy.
use super::Ui;
use leptos::prelude::*;
use std::cell::Cell;
use thiscord_frontend::{
    navigation::Selection,
    recall::{Memory, Place, restore, storage_key},
};
use thiscord_shared::{
    ChannelId,
    ids::ConversationId,
    permissions::{Channel, Guild},
};

/// Restoring the last place at launch, once per session.
#[derive(Clone, Copy)]
enum Phase {
    /// The session began at this selection; waiting for the server list.
    Servers(Selection),
    /// Waiting for the friends snapshot to reopen a conversation.
    Conversation(Selection, ConversationId),
    /// Restored or overtaken: the current place is saved as it changes.
    Done,
}

thread_local! {
    /// A channel selected for the user rather than by them (see [`preselect`]).
    static QUIET: Cell<Option<ChannelId>> = const { Cell::new(None) };
    static PHASE: Cell<Phase> = const { Cell::new(Phase::Done) };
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

/// A session began (sign-in or restored session): reopen the last place once
/// the lists it needs have loaded (`docs/navigation.md`).
pub(super) fn begin_session(ui: Ui) {
    PHASE.set(Phase::Servers(ui.navigation.get_untracked().current()));
}

/// Something else (an invite) took over the launch: do not reopen the last place.
pub(super) fn skip_restore() {
    PHASE.set(Phase::Done);
}

/// Nothing else navigated since the session began at `start`: invites,
/// notifications, links and the user's own clicks win over the restore.
fn untouched(ui: Ui, start: Selection) -> bool {
    ui.navigation.get_untracked().current() == start
        && ui.friends.selected.with_untracked(Option::is_none)
        && ui.invites.pending.with_untracked(Option::is_none)
        && ui.page.get_untracked() == "servers"
}

/// The session's server list loaded: reopen the last server, or wait for the
/// conversation list. A server that can no longer be opened falls back to
/// Home without an error.
pub(super) fn servers_loaded(ui: Ui, guilds: &[Guild]) {
    let Phase::Servers(start) = PHASE.get() else {
        return;
    };
    if !untouched(ui, start) {
        PHASE.set(Phase::Done);
        return;
    }
    match read(ui).last {
        Some(Place::Conversation { conversation }) => {
            PHASE.set(Phase::Conversation(start, conversation));
            if ui.friends.connected.get_untracked() {
                conversations_loaded(ui);
            }
        }
        last => {
            PHASE.set(Phase::Done);
            let listed = |id| guilds.iter().any(|g| g.id == id);
            if let Place::Server { guild } = restore(last, listed, |_| false) {
                leptos::task::spawn_local(async move {
                    if super::servers::open(ui, guild).await.is_err() {
                        super::servers::home(ui);
                    }
                });
            }
        }
    }
}

fn conversations_loaded(ui: Ui) {
    let Phase::Conversation(start, conversation) = PHASE.get() else {
        return;
    };
    PHASE.set(Phase::Done);
    let listed = |id| ui.friends.title(id, None).is_some();
    if untouched(ui, start)
        && let Place::Conversation { conversation } = restore(
            Some(Place::Conversation { conversation }),
            |_| false,
            listed,
        )
    {
        super::friends::open(ui, conversation);
    }
}

/// Reopens a waiting conversation and saves the current place.
pub(super) fn track(ui: Ui) {
    Effect::new(move |_| {
        if ui.friends.connected.get() {
            untrack(|| conversations_loaded(ui));
        }
    });
    Effect::new(move |_| {
        let place = match (
            ui.navigation.with(|n| n.current().guild),
            ui.friends.selected.get(),
        ) {
            (Some(guild), _) => Place::Server { guild },
            (None, Some(conversation)) => Place::Conversation { conversation },
            (None, None) => Place::Home,
        };
        untrack(|| {
            match PHASE.get() {
                Phase::Done => {}
                Phase::Servers(start) | Phase::Conversation(start, _) if !untouched(ui, start) => {
                    PHASE.set(Phase::Done)
                }
                // The launch restore has not had its chance yet.
                _ => return,
            }
            update(ui, |memory| {
                let changed = memory.last != Some(place);
                memory.last = Some(place);
                changed
            });
        });
    });
}
