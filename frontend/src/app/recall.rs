//! Device-local navigation memory for the signed-in account
//! (`docs/navigation.md`). Read from `localStorage` on each use, so other
//! windows of the same account are not overwritten with a stale copy.
use super::Ui;
use leptos::prelude::*;
use std::cell::{Cell, RefCell};
use thiscord_frontend::{
    navigation::Selection,
    recall::{Memory, Place, SessionOrder, restore, storage_key},
};
use thiscord_shared::{
    AccountId, ChannelId, GuildId,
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
    /// The server rail's order, fixed for the app session.
    static SERVER_ORDER: RefCell<SessionOrder<GuildId>> = RefCell::default();
    /// The conversation list's popularity order, fixed for the app session.
    static CONVERSATION_ORDER: RefCell<SessionOrder<ConversationId>> = RefCell::default();
}

fn storage() -> Option<web_sys::Storage> {
    window().local_storage().ok().flatten()
}

fn key(ui: Ui) -> Option<String> {
    ui.account
        .with_untracked(|a| a.as_ref().map(|a| storage_key(a.id)))
}

fn load(account: Option<AccountId>) -> Memory {
    let text = account.and_then(|a| storage()?.get_item(&storage_key(a)).ok().flatten());
    Memory::load(text.as_deref())
}

/// This account's memory on this device; empty when signed out or unavailable.
pub(super) fn read(ui: Ui) -> Memory {
    load(ui.account.with_untracked(|a| a.as_ref().map(|a| a.id)))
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
    SERVER_ORDER.take();
    CONVERSATION_ORDER.take();
}

/// Conversations (given in title order) by how much this device uses them,
/// fixed from the session's first non-empty list (`docs/navigation.md`).
pub(super) fn conversation_order(
    account: Option<AccountId>,
    by_title: &[ConversationId],
) -> Vec<ConversationId> {
    let mut ids = by_title.to_vec();
    // An empty list is the snapshot not having arrived yet: don't freeze it.
    if !ids.is_empty() {
        CONVERSATION_ORDER.with_borrow_mut(|order| {
            order.arrange(
                &mut ids,
                |id| *id,
                |ids| load(account).conversations.order(ids),
            );
        });
    }
    ids
}

/// A message was sent in a conversation: it counts as a use.
pub(super) fn used_conversation(ui: Ui, conversation: ConversationId) {
    update(ui, |memory| {
        memory.conversations.record(conversation);
        true
    });
}

/// Sorts the joined servers into this session's rail order: most opened on
/// this device first, fixed from the session's first list so the rail does
/// not move while in use. Also forgets servers that were left.
pub(super) fn arrange_servers(ui: Ui, guilds: &mut [Guild]) {
    let joined: std::collections::BTreeSet<_> = guilds.iter().map(|g| g.id).collect();
    let mut by_name: Vec<_> = guilds
        .iter()
        .map(|g| (thiscord_frontend::groups::sort_key(&g.name), g.id))
        .collect();
    by_name.sort();
    let mut usage = Default::default();
    update(ui, |memory| {
        let changed = memory.retain_servers(&joined)
            | memory.servers.retain(|g| joined.contains(g))
            | memory.servers.see(by_name.iter().map(|(_, id)| *id));
        usage = memory.servers.clone();
        changed
    });
    let by_name: Vec<_> = by_name.into_iter().map(|(_, id)| id).collect();
    SERVER_ORDER.with_borrow_mut(|order| {
        order.arrange(guilds, |g| g.id, |_| usage.order(&by_name));
    });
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

/// The account that was signed in here last. It names no one and grants nothing:
/// it only tells a launch which requests to make before the session is checked.
const LAST_ACCOUNT_KEY: &str = "thiscord.last-account.v1";

pub(super) fn last_account() -> Option<AccountId> {
    storage()?.get_item(LAST_ACCOUNT_KEY).ok()??.parse().ok()
}
pub(super) fn remember_account(account: Option<AccountId>) {
    let Some(storage) = storage() else {
        return;
    };
    let _ = match account {
        Some(id) => storage.set_item(LAST_ACCOUNT_KEY, &id.to_string()),
        None => storage.remove_item(LAST_ACCOUNT_KEY),
    };
}
/// The server `account` had open last on this device.
pub(super) fn last_server(account: AccountId) -> Option<GuildId> {
    match load(Some(account)).last? {
        Place::Server { guild } => Some(guild),
        _ => None,
    }
}

/// The server this launch will reopen if it is still listed.
pub(super) fn opening_server(ui: Ui) -> Option<GuildId> {
    let Phase::Servers(start) = PHASE.get() else {
        return None;
    };
    match read(ui).last {
        Some(Place::Server { guild }) if untouched(ui, start) => Some(guild),
        _ => None,
    }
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

/// Reopens a waiting conversation, saves the current place and counts
/// server opens.
pub(super) fn track(ui: Ui) {
    let server = Memo::new(move |_| ui.server.with(|h| h.as_ref().map(|h| h.guild.id)));
    Effect::new(move |_| {
        if let Some(guild) = server.get() {
            untrack(|| {
                update(ui, |memory| {
                    memory.servers.record(guild);
                    true
                })
            });
        }
    });
    Effect::new(move |_| {
        if ui.friends.connected.get() {
            untrack(|| {
                conversations_loaded(ui);
                // Fix the list's order now, at launch, not when first shown.
                let me = ui.account.with_untracked(|a| a.as_ref().map(|a| a.id));
                let _ = ui.friends.conversations(me, |_| false);
            });
        }
    });
    // A memo: reselecting the open conversation does not count again.
    let selected = Memo::new(move |_| ui.friends.selected.get());
    Effect::new(move |_| {
        if let Some(conversation) = selected.get() {
            untrack(|| used_conversation(ui, conversation));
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
