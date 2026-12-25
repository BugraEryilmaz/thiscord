use super::Ui;
use super::icons::{Glyph, Icon};
use super::wake::{Wake, now, on_attention, set_changed};
use futures_util::{
    SinkExt, StreamExt,
    future::{AbortHandle, Abortable},
};
use gloo_net::websocket::{Message, futures::WebSocket};
use leptos::prelude::*;
use std::collections::HashSet;
use thiscord_frontend::chat_history::{Merge, MessageCache};
use thiscord_frontend::live_edge::Mover;
use thiscord_frontend::outbox::{ChatFrame, ChatOutbox, Step};
use thiscord_frontend::recent::Recent;
use thiscord_frontend::rich_chat::{RichChat, SnapshotStatus};
use thiscord_shared::{
    ChannelId, GuildId, MessageId,
    chat::*,
    pagination::PageCursor,
    permissions::{Permission, Permissions},
};
use wasm_bindgen::{JsCast, closure::Closure};

#[path = "attachments.rs"]
mod attachments;
#[path = "mentions.rs"]
mod mentions;
#[path = "rich_chat.rs"]
mod rich;
#[path = "thread.rs"]
mod thread;
pub(super) use attachments::DownloadHost;
pub(super) use attachments::{Permit as AttachmentPermit, transfer as attachment_transfer};
pub(super) use thread::{
    Attachments, Composer, ComposerBox, FirstRows, Left, MessageFrame, MessageText, PendingRows,
    Room, RowWatch, StatusPill, Target, Thread,
};

/// What a channel showed when it closed: its newest messages and the page before.
type Remembered = (Vec<ChatMessage>, Option<PageCursor>);
/// Messages kept per channel, as many as the server sends for a newly opened one.
const REMEMBERED: usize = 50;
/// Channels left open recently in this session.
pub(super) type RecentChannels = StoredValue<Recent<(GuildId, ChannelId), Remembered>>;

/// A resident message and what its row derives from the list around it.
#[derive(Clone)]
struct Row {
    message: ArcRwSignal<ChatMessage>,
    /// Shares the author header of the row above it.
    follows: ArcRwSignal<bool>,
}
impl Row {
    fn new(message: ChatMessage) -> Self {
        Self {
            message: ArcRwSignal::new(message),
            follows: ArcRwSignal::new(false),
        }
    }
}
impl std::ops::Deref for Row {
    type Target = ArcRwSignal<ChatMessage>;
    fn deref(&self) -> &Self::Target {
        &self.message
    }
}

/// A message row and its offset from the top of the visible list.
#[derive(Clone, PartialEq)]
struct Keep {
    id: String,
    offset: f64,
}

#[derive(Clone, Copy)]
pub(super) struct Chat {
    /// What every conversation view has; fields are reachable directly on `Chat`.
    thread: Thread,
    epoch: u64,
    guild: GuildId,
    channel: ChannelId,
    messages: RwSignal<MessageCache<Row>>,
    online: RwSignal<Vec<OnlineMember>>,
    permissions: RwSignal<Permissions>,
    rows: NodeRef<leptos::html::Ul>,
    watch: RowWatch,
    /// Where the app left the list, to tell its and the browser's moves from the user's.
    left: Left,
    /// The row being read, kept in place while content above it changes.
    keep: RwSignal<Option<Keep>>,
    /// A message to center once its row is in the list (jumps).
    reveal: RwSignal<Option<MessageId>>,
    /// Advances on every list scroll; open message popovers close.
    scrolls: RwSignal<u64>,
    refresh: RwSignal<u64>,
    history_generation: RwSignal<u64>,
    /// Advances when the cache is replaced (reset, context window), so rows for
    /// the same IDs remount with the new row signals. Part of the row keys.
    rows_generation: RwSignal<u64>,
    history_loading: RwSignal<bool>,
    /// The last older page did not arrive: wait for the button, not the scroll.
    older_failed: RwSignal<bool>,
    ready: RwSignal<bool>,
    /// Showing the rows from the last visit until the server sends the current page.
    remembered: RwSignal<bool>,
    bottom: RwSignal<bool>,
    typing: RwSignal<bool>,
    last_read: RwSignal<i64>,
    reply_to: RwSignal<Option<MessageId>>,
    rich: RwSignal<RichChat>,
    highlight: RwSignal<Option<MessageId>>,
    searching: RwSignal<bool>,
    /// Unread count captured when the channel opened; consumed by the first snapshot.
    unread_on_open: RwSignal<i64>,
    /// Oldest message that was unread when the channel opened ("New messages").
    first_unread: RwSignal<Option<MessageId>>,
}

impl std::ops::Deref for Chat {
    type Target = Thread;
    fn deref(&self) -> &Thread {
        &self.thread
    }
}
impl Chat {
    /// The server channel this panel shows.
    pub(super) fn location(self) -> (GuildId, ChannelId) {
        (self.guild, self.channel)
    }
    fn alive(self) -> bool {
        self.ui.chat_epoch.try_get_untracked() == Some(self.epoch) && self.thread.alive()
    }
    async fn request(self, command: &ChatRequest) -> Result<ChatResponse, String> {
        let ticket = self
            .rich
            .try_update(RichChat::begin_response)
            .ok_or("Chat closed")?;
        let token = self.ui.token.get_untracked();
        let result = match futures_util::future::select(
            Box::pin(crate::account_client::api_request(
                CHAT_PATH,
                command,
                token.as_deref(),
            )),
            Box::pin(gloo_timers::future::TimeoutFuture::new(15000)),
        )
        .await
        {
            futures_util::future::Either::Left((result, _)) => result,
            _ => Err("Request timed out; retry safely with the same message ID".into()),
        };
        // All send/edit/delete/pin/reaction responses pass through here. Never
        // replay a mutation on overflow: it may already have committed. History,
        // context and pins use their own tokens so safe reads can be retried.
        if matches!(&result, Ok(ChatResponse::Message { .. })) {
            match self
                .rich
                .try_with_untracked(|rich| rich.response_status(ticket))
            {
                Some(SnapshotStatus::Ready) => {}
                Some(SnapshotStatus::Overflow) => {
                    return Err("Chat changed while the request was pending. It may have succeeded; reload the message before trying again".into());
                }
                _ => return Err("Chat reconnected; reload the message to check the result".into()),
            }
        }
        result
    }
    // The list renders every resident message and leaves scroll anchoring to
    // the browser (`overflow-anchor`), which keeps the message being read in
    // place when content above it changes. The app adds three rules, applied
    // synchronously from ResizeObservers so they land in the frame of the
    // layout change: follow the live edge, keep the remembered row in place
    // (browsers do not anchor at scroll offset 0, where older pages arrive),
    // and center a jump target.
    fn write_top(self, node: &web_sys::HtmlElement, top: f64) {
        node.set_scroll_top(top.round() as i32);
        self.left.here(node, self.row_list());
    }
    fn row_list(self) -> Option<web_sys::Element> {
        self.rows.get_untracked().map(JsCast::unchecked_into)
    }
    fn row(self, id: &str) -> Option<web_sys::Element> {
        self.rows
            .get_untracked()?
            .query_selector(&format!("li[data-message-id='{id}']"))
            .ok()
            .flatten()
    }
    /// The first row at least partly inside the visible list. Rows are in order,
    /// so a binary search reads a handful of rectangles.
    fn first_visible(self) -> Option<Keep> {
        let list = self.list.get_untracked()?;
        let rows = self.rows.get_untracked()?.children();
        let top = list.get_bounding_client_rect().top();
        let (mut low, mut high) = (0, rows.length());
        while low < high {
            let middle = (low + high) / 2;
            if rows.item(middle)?.get_bounding_client_rect().bottom() <= top {
                low = middle + 1;
            } else {
                high = middle;
            }
        }
        let row = rows.item(low)?;
        Some(Keep {
            id: row.get_attribute("data-message-id")?,
            offset: row.get_bounding_client_rect().top() - top,
        })
    }
    /// Remembers the row being read before content above it can change.
    fn remember(self) {
        if !self.bottom.get_untracked() && !self.searching.get_untracked() {
            self.keep.set(self.first_visible());
        }
    }
    fn settle(self) {
        if !self.alive() || self.searching.get_untracked() {
            return;
        }
        let _timing = crate::performance::start(2);
        let Some(node) = self.list.get_untracked() else {
            return;
        };
        let list_top = node.get_bounding_client_rect().top();
        // A jump target that is not rendered yet (its page is loading) waits.
        if let Some(id) = self.reveal.get_untracked()
            && let Some(row) = self.row(&id.to_string())
        {
            self.reveal.set(None);
            let rect = row.get_bounding_client_rect();
            let centered = (f64::from(node.client_height()) - rect.height()).max(0.0) / 2.0;
            self.write_top(
                &node,
                f64::from(node.scroll_top()) + rect.top() - list_top - centered,
            );
            return;
        }
        // Write only when the position must move: rewriting an unchanged
        // offset cancels an in-progress smooth wheel scroll.
        if self.bottom.get_untracked() {
            if node.scroll_height() - node.client_height() - node.scroll_top() > 1 {
                self.write_top(&node, f64::from(node.scroll_height()));
            } else {
                // The browser may have moved here itself, anchoring to a row while
                // others appeared above. Its scroll event comes later, perhaps after
                // a new message: that is not the user leaving the live edge.
                self.left.here(&node, self.row_list());
            }
        } else if let Some(keep) = self.keep.get_untracked()
            && let Some(row) = self.row(&keep.id)
        {
            let delta = row.get_bounding_client_rect().top() - list_top - keep.offset;
            if delta.abs() >= 0.5 {
                self.write_top(&node, f64::from(node.scroll_top()) + delta);
            }
        }
    }
    fn scrolled(self) {
        self.scrolls.update(|n| *n += 1);
        self.watch.moved();
        if self.searching.get_untracked() {
            return;
        }
        let Some(node) = self.list.get_untracked() else {
            return;
        };
        match self.left.mover(&node, self.bottom.get_untracked()) {
            Mover::App => {}
            // More may have been added since it moved the list.
            Mover::Browser => self.settle(),
            Mover::User => {
                // The browser anchors from here. Allow pixel rounding, but do not
                // pull a deliberate small scroll back to the live edge when rows or
                // the composer resize.
                let bottom = node.scroll_height() - node.scroll_top() - node.client_height() <= 2;
                if bottom {
                    self.left.here(&node, self.row_list());
                } else {
                    self.left.forget();
                }
                set_changed(self.keep, None);
                set_changed(self.reveal, None);
                set_changed(self.bottom, bottom);
                self.read();
                self.read_back();
            }
        }
    }
    /// Reading back continues without a stop at each page: requests the next one
    /// before the oldest message is reached.
    fn read_back(self) {
        if let Some(node) = self.list.get_untracked()
            && node.scroll_top() < node.client_height()
            && !self.bottom.get_untracked()
            && !self.older_failed.get_untracked()
        {
            self.load_older();
        }
    }
    fn merge_batch(self, messages: Vec<ChatMessage>, mode: Merge) {
        self.apply_batch(messages, mode, false);
    }
    fn apply_batch(self, messages: Vec<ChatMessage>, mode: Merge, replace: bool) {
        let _timing = crate::performance::start(1);
        let messages = self
            .rich
            .try_update(|rich| {
                rich.reconcile(messages, |id| {
                    self.messages
                        .with_untracked(|cache| cache.get(id).map(|m| m.get_untracked()))
                })
            })
            .expect("live chat state");
        // Remember the row being read before rows are inserted above it. The
        // rows' ResizeObserver then corrects the position in the same frame.
        self.remember();
        for message in &messages {
            if message.deleted {
                if self.reply_to.get_untracked() == Some(message.id) {
                    self.reply_to.set(None);
                }
                attachments::revoke_message(self.thread, message.id);
            }
        }
        self.settled_sends(&messages);
        self.messages.update(|cache| {
            if replace {
                self.rows_generation.update(|g| *g += 1);
                *cache = MessageCache::default();
                // A context window must never acknowledge the live edge as read.
                cache.newer = true;
            }
            cache.merge(messages.clone(), mode, Row::new, |row, message| {
                row.set(message)
            });
            regroup(cache);
            for row in cache.values() {
                // MessageCache updates bodies only on revision advances; target
                // previews carry their own independently compared revision.
                let update = row.with_untracked(|current| {
                    thiscord_frontend::rich_chat::updated_reply(current, &messages)
                });
                if let Some(reply) = update {
                    row.update(|current| current.reply = Some(reply));
                }
            }
        });
        // The rows' ResizeObserver misses a prepend that evicts rows of the same
        // total height; settle after the list update regardless.
        request_animation_frame(move || self.settle());
    }
    /// Sends contained in `messages` are no longer pending.
    fn settled_sends(self, messages: &[ChatMessage]) {
        let delivered: HashSet<_> = messages.iter().map(|m| m.client_id).collect();
        self.pending
            .update(|p| p.retain(|p| !delivered.contains(&p.id)));
    }
    /// Shows what this channel showed when it closed, if that was recent.
    fn recall(self) {
        let page = self
            .ui
            .recent_channels
            .try_update_value(|recent| recent.take(&(self.guild, self.channel)))
            .flatten();
        if let Some((messages, older)) = page {
            self.remembered.set(true);
            if self.ui.socket_status.get_untracked() == ConnectionStatus::Connected {
                self.thread.status.set("Connected".into());
            }
            self.messages.update_untracked(|m| m.older = older);
            self.merge_batch(messages, Merge::Older);
        }
    }
    /// The counterpart of [`Self::recall`], when the channel closes. Rows cleared
    /// by an access change, or not at the live edge, are not worth keeping.
    fn remember_channel(self) {
        let page = self.messages.try_with_untracked(|cache| {
            let (rows, older) = cache.newest(REMEMBERED);
            let rows: Vec<_> = rows.into_iter().map(|row| row.get_untracked()).collect();
            (!rows.is_empty() && !cache.newer).then_some((rows, older))
        });
        if let Some(page) = page.flatten() {
            self.ui
                .recent_channels
                .update_value(|recent| recent.put((self.guild, self.channel), page));
        }
    }
    /// The server's current page replaces remembered rows. Rows in both stay in
    /// place, so nothing moves or flashes unless something changed.
    fn confirm(self, history: History) {
        self.remembered.set(false);
        self.remember();
        self.settled_sends(&history.messages);
        self.messages.update(|cache| {
            cache.refresh(history.messages, Row::new, |row, message| {
                if row.with_untracked(|current| *current != message) {
                    row.set(message);
                }
            });
            cache.older = history.older;
            regroup(cache);
        });
        request_animation_frame(move || self.settle());
    }
    fn merge(self, message: ChatMessage) {
        self.merge_batch(
            vec![message],
            Merge::Live {
                // Do not evict the boundary of an in-flight older page.
                follow: self.bottom.get_untracked() && !self.history_loading.get_untracked(),
            },
        );
    }
    /// Places "New messages" above the oldest message counted as unread when the
    /// channel opened, matching the server count (others' undeleted messages).
    fn mark_first_unread(self) {
        let mut remaining = self.unread_on_open.get_untracked();
        if remaining <= 0 {
            return;
        }
        self.unread_on_open.set(0);
        let me = self.ui.account.with_untracked(|a| a.as_ref().map(|a| a.id));
        let mut first = None;
        self.messages.with_untracked(|cache| {
            cache.latest_where(|row| {
                row.with_untracked(|m| {
                    if m.deleted || (me.is_some() && m.author_id == me) {
                        return false;
                    }
                    first = Some(m.id);
                    remaining -= 1;
                    remaining == 0
                })
            })
        });
        // If the boundary is older than the loaded page, show no divider rather
        // than mislabel the oldest loaded message.
        self.first_unread.set(first.filter(|_| remaining == 0));
    }
    fn reset(self) {
        // A reconnect snapshot refills the cache before the list renders, with
        // new row signals for the same IDs: remount the rows.
        self.rows_generation.update(|g| *g += 1);
        self.rich.update(RichChat::reset);
        self.reply_to.set(None);
        self.highlight.set(None);
        attachments::clear_downloads(self.thread);
        self.attachment_generation.update(|g| *g += 1);
        // An interrupted request may have committed; retries keep its exact IDs.
        self.pending
            .update(|items| items.iter_mut().for_each(|item| item.failed = true));
        self.history_generation
            .update(|generation| *generation += 1);
        self.history_loading.set(false);
        self.older_failed.set(false);
        self.ready.set(false);
        self.remembered.set(false);
        self.messages.set(MessageCache::default());
        self.keep.set(None);
        self.reveal.set(None);
    }
    fn latest(self) {
        if self.history_loading.get_untracked() {
            self.history_generation
                .update(|generation| *generation += 1);
            self.history_loading.set(false);
            self.rich.update(RichChat::cancel_context);
        }
        self.bottom.set(true);
        if self.messages.with_untracked(|m| m.newer) {
            // Re-subscribe for an atomic history/event snapshot, avoiding a gap
            // between an HTTP latest page and concurrent socket updates.
            self.reset();
            self.refresh.update(|generation| *generation += 1);
            self.set_status("Loading latest messages…");
        }
        self.keep.set(None);
        self.settle();
        self.read();
    }
    /// Escape: jump to the live edge and acknowledge it, like the button.
    /// Returns whether there was anything to catch up on.
    pub(super) fn mark_read(self) -> bool {
        if !self.alive() || self.searching.get_untracked() {
            return false;
        }
        let behind = !self.bottom.get_untracked()
            || self.messages.with_untracked(|m| m.newer)
            || self.ui.unread.with_untracked(|unread| {
                unread
                    .iter()
                    .any(|u| u.channel_id == self.channel && u.count > 0)
            });
        if behind {
            self.latest();
        }
        behind
    }
    fn load_older(self) {
        if self.history_loading.get_untracked() || !self.ready.get_untracked() {
            return;
        }
        let Some(before) = self.messages.with_untracked(|m| m.older.clone()) else {
            return;
        };
        let generation = self.history_generation.get_untracked();
        let ticket = self
            .rich
            .try_update(RichChat::begin_response)
            .expect("live chat state");
        self.history_loading.set(true);
        self.older_failed.set(false);
        self.bottom.set(false);
        leptos::task::spawn_local(async move {
            let result = self
                .request(&ChatRequest::History {
                    guild_id: self.guild,
                    channel_id: self.channel,
                    before: Some(before),
                    limit: Default::default(),
                })
                .await;
            if !self.alive() || self.history_generation.get_untracked() != generation {
                return;
            }
            self.history_loading.set(false);
            match result {
                Ok(ChatResponse::History { history }) => {
                    match self
                        .rich
                        .with_untracked(|rich| rich.response_status(ticket))
                    {
                        SnapshotStatus::Ready => {}
                        SnapshotStatus::Overflow => {
                            self.load_older();
                            return;
                        }
                        SnapshotStatus::Cancelled => return,
                    }
                    // Back at the newest message meanwhile, which rows inserted above
                    // would lose: the next scroll up asks again.
                    if self.bottom.get_untracked() {
                        return;
                    }
                    self.messages.update_untracked(|m| m.older = history.older);
                    self.merge_batch(history.messages, Merge::Older);
                }
                Err(error) => {
                    self.older_failed.set(true);
                    self.fail(error);
                }
                _ => {}
            }
        });
    }
    fn read(self) {
        if self.searching.get_untracked()
            || !self.ready.get_untracked()
            || !self.bottom.get_untracked()
            || self.messages.with_untracked(|m| m.newer)
            || !document().has_focus().unwrap_or(false)
        {
            return;
        }
        let through = self.messages.with_untracked(|m| m.latest_sequence());
        if through <= self.last_read.get_untracked() {
            return;
        }
        self.last_read.set(through);
        leptos::task::spawn_local(async move {
            if self
                .request(&ChatRequest::Read {
                    guild_id: self.guild,
                    channel_id: self.channel,
                    through,
                })
                .await
                .is_err()
                && self.alive()
            {
                self.last_read.set(0);
                gloo_timers::future::TimeoutFuture::new(READ_RETRY_MS).await;
                if self.alive() {
                    self.read();
                }
            }
        });
    }
}

/// Tells rows whose neighbour changed whether they still share its header.
fn regroup(cache: &MessageCache<Row>) {
    cache.regroup(
        |row| row.with_untracked(|m| (m.author_id, m.created_at)),
        |row, follows| {
            if row.follows.get_untracked() != follows {
                row.follows.set(follows);
            }
        },
    );
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ConnectionStatus {
    Connecting,
    Connected,
    Reconnecting,
    Offline,
}
impl ConnectionStatus {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Connecting => crate::i18n::t("Connecting…"),
            Self::Connected => crate::i18n::t("Connected"),
            Self::Reconnecting => crate::i18n::t("Reconnecting…"),
            Self::Offline => crate::i18n::t("Offline"),
        }
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct Subscription {
    guild: Option<GuildId>,
    channel: Option<ChannelId>,
    epoch: u64,
    refresh: u64,
}
fn desired(ui: Ui) -> Subscription {
    untrack(|| track_desired(ui))
}
/// [`desired`], tracking every signal it depends on.
fn track_desired(ui: Ui) -> Subscription {
    ui.chat_epoch.track();
    let guild = ui.server.with(|s| s.as_ref().map(|s| s.guild.id));
    let chat = ui
        .active_chat
        .get()
        .filter(|c| c.alive() && Some(c.guild) == guild);
    Subscription {
        guild,
        channel: chat.map(|c| c.channel),
        epoch: chat.map_or(0, |c| c.epoch),
        refresh: chat.map_or(0, |c| c.refresh.get()),
    }
}
/// Whether an unsent keystroke waits in the open channel (tracked).
fn track_typing(ui: Ui) -> bool {
    ui.active_chat
        .get()
        .is_some_and(|c| c.alive() && c.typing.get())
}

#[component]
pub(super) fn ChatHost(ui: Ui) -> impl IntoView {
    let abort = StoredValue::new(None::<AbortHandle>);
    let mouse = thread::track_mouse();
    // The writer sleeps until a selection, a keystroke or a browser event.
    let wake = StoredValue::new_local(Wake::default());
    Effect::new(move |_| {
        track_desired(ui);
        track_typing(ui);
        wake.with_value(Wake::notify);
    });
    on_attention(move || {
        // Returning to a visible conversation acknowledges what arrived.
        if let Some(chat) = ui.active_chat.get_untracked().filter(|c| c.alive()) {
            chat.read();
        }
        wake.with_value(Wake::notify);
    });
    on_cleanup(move || {
        mouse.remove();
        if let Some(abort) = abort.get_value() {
            abort.abort();
        }
    });
    Effect::new(move |_| {
        let token = ui.token.get();
        if let Some(previous) = abort.get_value() {
            previous.abort();
        }
        ui.recent_channels.update_value(Recent::clear);
        ui.unread.set(vec![]);
        ui.voice_roster.set(vec![]);
        ui.members.clear();
        ui.socket_status.set(ConnectionStatus::Offline);
        let Some(token) = token else {
            return;
        };
        let (handle, registration) = AbortHandle::new_pair();
        abort.set_value(Some(handle));
        let wake = wake.get_value();
        leptos::task::spawn_local(async move {
            let _ = Abortable::new(
                async move {
                    let mut delay = 1000;
                    // After a restart notice: steady, quick retries for a while.
                    let mut restart_until = 0.0;
                    loop {
                        if !window().navigator().on_line() {
                            ui.socket_status.set(ConnectionStatus::Offline);
                            gloo_timers::future::TimeoutFuture::new(1000).await;
                            continue;
                        }
                        ui.socket_status.set(ConnectionStatus::Connecting);
                        let started = js_sys::Date::now();
                        let restart = std::cell::Cell::new(None::<u64>);
                        let error = connected(ui, &token, &restart, &wake)
                            .await
                            .err()
                            .unwrap_or_else(|| "Disconnected".into());
                        ui.socket_status.set(if window().navigator().on_line() {
                            ConnectionStatus::Reconnecting
                        } else {
                            ConnectionStatus::Offline
                        });
                        ui.voice_roster.set(vec![]);
                        ui.members.clear();
                        ui.unread.set(vec![]);
                        let restarting = restart.get();
                        if restarting.is_some() {
                            restart_until = js_sys::Date::now() + 180_000.0;
                            delay = 1000;
                        }
                        let calm = js_sys::Date::now() < restart_until;
                        if let Some(chat) = ui.active_chat.get_untracked() {
                            chat.online.set(vec![]);
                            // A planned restart is not an error: say so calmly.
                            chat.set_status(if calm {
                                crate::i18n::t("Thiscord is restarting. Reconnecting…").to_owned()
                            } else {
                                thiscord_frontend::localized_format!(
                                    crate::i18n::language(),
                                    "{error}. Retrying...",
                                    error = crate::i18n::message(error)
                                )
                            });
                        }
                        if js_sys::Date::now() - started > 10000.0 {
                            delay = 1000;
                        }
                        let wait = match restarting {
                            Some(hint) => {
                                hint.min(30_000) as u32 + (js_sys::Math::random() * 250.0) as u32
                            }
                            None if calm => 1500 + (js_sys::Math::random() * 1000.0) as u32,
                            None => delay + (js_sys::Math::random() * 500.0) as u32,
                        };
                        gloo_timers::future::TimeoutFuture::new(wait).await;
                        if !calm {
                            delay = (delay * 2).min(30000);
                        }
                    }
                },
                registration,
            )
            .await;
        });
    });
}

thread_local! {
    /// A socket opened while the session is still being checked, and when.
    static EARLY: std::cell::RefCell<Option<(WebSocket, f64)>> = const { std::cell::RefCell::new(None) };
}
fn open() -> Result<WebSocket, String> {
    let base = crate::account_client::socket_base();
    // Older servers ignore the queries; current ones then announce restarts and
    // compress large frames.
    WebSocket::open(&format!(
        "{base}{SOCKET_PATH}?{RESTART_NOTICE_QUERY}&{}",
        thiscord_shared::frames::COMPRESSED_QUERY
    ))
    .map_err(|_| crate::i18n::t("Cannot open chat connection").into())
}
/// Starts connecting before the token is known; the token is the first frame.
pub(super) fn open_early() {
    EARLY.set(open().ok().map(|socket| (socket, now())));
}
pub(super) fn discard_early() {
    EARLY.take();
}
/// The early socket while the server still waits for its first frame (5 s).
fn take_early() -> Option<WebSocket> {
    use gloo_net::websocket::State;
    let (socket, at) = EARLY.take()?;
    let usable = matches!(socket.state(), State::Connecting | State::Open);
    (usable && now() - at < 3_500.0).then_some(socket)
}

/// One chat socket session. A restart notice stores its retry hint in `restart`.
async fn connected(
    ui: Ui,
    token: &str,
    restart: &std::cell::Cell<Option<u64>>,
    wake: &Wake,
) -> Result<(), String> {
    use std::cell::Cell;
    let socket = match take_early() {
        Some(socket) => socket,
        None => open()?,
    };
    let (mut sink, mut stream) = socket.split();
    sink.send(Message::Text(
        serde_json::to_string(&ClientFrame {
            version: SOCKET_VERSION,
            event: ClientEvent::Connect {
                token: token.into(),
                guild_updates: true,
                permission_set: Some(thiscord_shared::permissions::PERMISSION_SET),
            },
        })
        .map_err(|_| crate::i18n::t("Invalid socket request"))?,
    ))
    .await
    .map_err(|_| crate::i18n::t("Connection failed"))?;
    let sent = Cell::new(None::<(u64, Subscription)>);
    let reader = async {
        loop {
            let incoming = futures_util::future::select(
                Box::pin(stream.next()),
                Box::pin(gloo_timers::future::TimeoutFuture::new(25000)),
            )
            .await;
            let futures_util::future::Either::Left((Some(Ok(message)), _)) = incoming else {
                return Err("Connection interrupted".to_string());
            };
            let frame: ServerFrame = super::frames::read(message)
                .ok_or_else(|| crate::i18n::t("Invalid socket response"))?;
            if frame.version != SOCKET_VERSION {
                return Err("Unsupported socket version".into());
            }
            match frame.event {
                ServerEvent::Authenticated {} => {
                    // Access may have changed while no socket was open.
                    ui.recent_channels.update_value(Recent::clear);
                    ui.socket_status.set(ConnectionStatus::Connected);
                }
                ServerEvent::Pong {} => {}
                // A planned restart: reconnect after the hint, calmly.
                ServerEvent::Restarting { retry_after_ms } => {
                    restart.set(Some(retry_after_ms));
                    return Err("Thiscord is restarting".into());
                }
                // Another member renamed the server or changed its icon. The
                // hint carries no data; re-read guilds over authorized HTTP.
                ServerEvent::GuildUpdated { .. } => {
                    leptos::task::spawn_local(super::servers::refresh(ui));
                }
                ServerEvent::Revoked {} => {
                    ui.recent_channels.update_value(Recent::clear);
                    ui.unread.set(vec![]);
                    ui.members.clear();
                    if let Some(chat) = ui.active_chat.get_untracked() {
                        let _ = deliver(chat, ServerEvent::Revoked {});
                    }
                    return Err("Access changed".into());
                }
                ServerEvent::Error { error } => {
                    if error.code == thiscord_shared::ErrorCode::Unauthorized
                        && crate::account_client::session_rejected(token).await
                    {
                        // Clearing the token aborts this socket task. Finish native
                        // credential/voice cleanup on an independent task, and never
                        // clear a replacement login because of an old socket reply.
                        let token = token.to_owned();
                        leptos::task::spawn_local(async move {
                            if ui.token.get_untracked().as_ref() == Some(&token) {
                                super::clear_local(ui).await;
                                if ui.token.get_untracked().is_none() {
                                    ui.status.set("Please sign in again.".into());
                                }
                            }
                        });
                    }
                    // Authoritative socket errors (including a session revoked
                    // while offline) must invalidate assets before reconnecting.
                    if let Some(chat) = ui.active_chat.get_untracked() {
                        return deliver(chat, ServerEvent::Error { error });
                    }
                    return Err(crate::i18n::api_error(&error));
                }
                ServerEvent::Subscribed {
                    subscription,
                    history,
                    permissions,
                } => {
                    if !sent
                        .get()
                        .is_some_and(|(id, sub)| id == subscription && sub == desired(ui))
                    {
                        continue;
                    }
                    if let Some(chat) = ui
                        .active_chat
                        .get_untracked()
                        .filter(|c| Some(c.channel) == desired(ui).channel)
                    {
                        if chat.permissions.with_untracked(|p| {
                            p.contains(&Permission::SendMessages)
                                && !permissions.contains(&Permission::SendMessages)
                        }) {
                            // Reconnect can reveal permission changes without a
                            // Revoked event having reached this client.
                            chat.access_generation.update(|g| *g += 1);
                            chat.pending.set(vec![]);
                        }
                        chat.permissions.set(permissions);
                        if let Some(history) = history {
                            deliver(chat, ServerEvent::Ready { history })?;
                        }
                    }
                }
                ServerEvent::Update {
                    subscription,
                    event,
                } => {
                    if !sent
                        .get()
                        .is_some_and(|(id, sub)| id == subscription && sub == desired(ui))
                    {
                        continue;
                    }
                    match *event {
                        ServerEvent::Unread { channels } => {
                            super::server_unread::live(desired(ui).guild, &channels);
                            ui.unread.set(channels)
                        }
                        ServerEvent::VoiceRoster { channels } => ui.voice_roster.set(channels),
                        ServerEvent::Members { members } => {
                            ui.members.replace(desired(ui).guild, members)
                        }
                        ServerEvent::MemberPresence { online, activities } => {
                            ui.members.presence(&online, &activities)
                        }
                        event => {
                            if let Some(chat) = ui
                                .active_chat
                                .get_untracked()
                                .filter(|c| Some(c.channel) == desired(ui).channel)
                            {
                                deliver(chat, event)?;
                            }
                        }
                    }
                }
                _ => return Err("Unexpected socket event".into()),
            }
        }
    };
    let writer = async {
        // The subscription follows the token without waiting for a reply: the
        // server reads it once it has checked the session.
        let mut outbox = ChatOutbox::new(now(), Subscription::default());
        let mut serial = 0;
        loop {
            if !window().navigator().on_line() {
                return Err("Offline".to_string());
            }
            let wanted = desired(ui);
            let typing = untrack(|| track_typing(ui)) && wanted.channel.is_some();
            let frame = match outbox.next(now(), wanted, wanted.guild.is_none(), typing) {
                Step::Send(frame) => frame,
                Step::Wait(ms) => {
                    wake.wait(ms).await;
                    continue;
                }
            };
            let event = match frame {
                ChatFrame::Subscribe => {
                    serial += 1;
                    sent.set(Some((serial, wanted)));
                    ui.unread.set(vec![]);
                    ui.voice_roster.set(vec![]);
                    // The list is guild-wide: keep it while switching channels in a guild.
                    if ui.members.guild() != wanted.guild {
                        ui.members.clear();
                    }
                    ClientEvent::Subscribe {
                        subscription: serial,
                        guild_id: wanted.guild,
                        channel_id: wanted.channel,
                        voice_roster: true,
                        members: wanted.guild.is_some(),
                    }
                }
                ChatFrame::Typing => {
                    if let Some(chat) = ui.active_chat.get_untracked() {
                        chat.typing.set(false);
                    }
                    ClientEvent::Typing { active: true }
                }
                ChatFrame::Ping => {
                    // Focus events normally cover this; never miss it for long.
                    if let Some(chat) = ui.active_chat.get_untracked() {
                        chat.read();
                    }
                    ClientEvent::Ping {}
                }
            };
            if sink
                .send(Message::Text(
                    serde_json::to_string(&ClientFrame {
                        version: SOCKET_VERSION,
                        event,
                    })
                    .map_err(|_| crate::i18n::t("Invalid socket request"))?,
                ))
                .await
                .is_err()
            {
                return Err("Connection interrupted".to_string());
            }
        }
    };
    futures_util::try_join!(reader, writer).map(|_: ((), ())| ())
}

fn deliver(chat: Chat, event: ServerEvent) -> Result<(), String> {
    match event {
        ServerEvent::Ready { history } => {
            if chat.remembered.get_untracked() {
                chat.confirm(history);
            } else {
                chat.reset();
                chat.bottom.set(true);
                chat.messages.update_untracked(|m| m.older = history.older);
                chat.merge_batch(history.messages, Merge::Older);
            }
            chat.ready.set(true);
            // Remembered messages can be scrolled before the server's arrive.
            request_animation_frame(move || {
                if chat.alive() {
                    chat.read_back();
                }
            });
            chat.mark_first_unread();
            chat.load_pins();
            chat.set_status("Connected");
            chat.read();
        }
        ServerEvent::Message { message, .. } => {
            let me = chat.ui.account.with_untracked(|a| a.as_ref().map(|a| a.id));
            let arrived = !message.deleted
                && message.author_id != me
                && chat.ready.get_untracked()
                && chat
                    .messages
                    .with_untracked(|cache| cache.get(message.id).is_none());
            if arrived {
                super::keyboard::announce_message(
                    chat.ui,
                    message.display_name(),
                    &message.content,
                    message.attachments.len(),
                );
            }
            chat.merge(*message);
            chat.read();
        }
        ServerEvent::Presence { members } => chat.online.set(members),
        ServerEvent::Pong {} => {}
        ServerEvent::Revoked {} => {
            chat.access_generation.update(|g| *g += 1);
            chat.pending.set(vec![]);
            chat.reset();
            chat.online.set(vec![]);
            chat.permissions.set(Permissions::new());
            return Err("Access changed; reconnecting".into());
        }
        ServerEvent::Error { error } => {
            chat.ui.recent_channels.update_value(Recent::clear);
            chat.access_generation.update(|g| *g += 1);
            chat.pending.set(vec![]);
            chat.reset();
            chat.permissions.set(Permissions::new());
            return Err(crate::i18n::api_error(&error));
        }
        _ => {}
    }
    Ok(())
}

/// How long a failed read acknowledgement waits before it is sent again.
const READ_RETRY_MS: u32 = 1000;

/// Observers and callbacks are disposed with the keyed row/effect that owns them.
pub(super) fn observe_size(element: &web_sys::Element, callback: impl FnMut() + 'static) {
    let callback = Closure::<dyn FnMut()>::new(callback);
    if let Ok(observer) = web_sys::ResizeObserver::new(callback.as_ref().unchecked_ref()) {
        observer.observe(element);
        let resource = StoredValue::new_local((observer, callback));
        on_cleanup(move || resource.with_value(|(observer, _)| observer.disconnect()));
    }
}

#[component]
fn MessageRow(chat: Chat, id: MessageId, row: Row, composer: Composer) -> impl IntoView {
    // These arena handles belong to the keyed row, not the chat panel. The cache
    // retains only the Arcs; evicted rows release their state.
    let Row { message, follows } = row;
    let near = RwSignal::new(false);
    let message = RwSignal::from(message);
    let divider = Memo::new(move |_| chat.first_unread.get() == Some(id));
    // Follow-ups from the same author share the previous row's header.
    let grouped =
        Memo::new(move |_| follows.get() && !divider.get() && message.with(|m| m.reply.is_none()));
    // The member list keeps names and colours current (nicknames, role edits)
    // without reloading history; messages carry the name at delivery time.
    let identity = Memo::new(move |_| {
        message
            .with(|m| m.author_id)
            .and_then(|id| chat.ui.members.identity(chat.guild, id))
    });
    let name = Signal::derive(move || {
        identity
            .with(|i| i.as_ref().map(|i| i.name.clone()))
            .unwrap_or_else(|| message.with(|m| m.display_name().to_owned()))
    });
    let mentioned = Signal::derive(move || {
        message.with(|m| {
            chat.ui
                .account
                .with(|a| a.as_ref().is_some_and(|a| m.mentions.contains(&a.id)))
        })
    });
    view! {
        <MessageFrame id divider grouped name
            color=Signal::derive(move || identity.with(|i| i.as_ref().and_then(|i| super::members::name_color(i.color))))
            avatar=Signal::derive(move || message.with(|m| m.author_avatar_id))
            author=Signal::derive(move || message.with(|m| m.author_id.map(|id| id.to_string())))
            created_at=message.with_untracked(|m| m.created_at)
            mentioned rows=chat.watch near
            highlighted=Signal::derive(move || chat.highlight.get() == Some(id))
            editing=Signal::derive(move || composer.editing.get() == Some(id))>
            // A message never becomes a reply, or gains attachments, later.
            {message.with_untracked(|m| m.reply.is_some()).then(|| view! {<rich::Reply chat message/>})}
            <MessageText thread=chat.thread id
                content=Signal::derive(move || message.with(|m| m.content.clone()))
                deleted=Signal::derive(move || message.with(|m| m.deleted))
                edited_at=Signal::derive(move || message.with(|m| m.edited_at))
                created_at=message.with_untracked(|m| m.created_at)/>
            {message.with_untracked(|m| !m.attachments.is_empty()).then(|| view! {
                <Show when=move || message.with(|m| !m.deleted)>
                    <Attachments thread=chat.thread message=id attachments=Signal::derive(move || message.with(|m| m.attachments.clone()))/>
                </Show>
            })}
            <rich::Actions chat message composer near/>
        </MessageFrame>
    }
}

/// Keep presence in the header, using the same overlapping bubbles and root
/// tooltip as stream viewers, with profile pictures when the server supplies them.
#[component]
fn OnlineMembers(chat: Chat) -> impl IntoView {
    const VISIBLE: usize = 4;
    let names = Memo::new(move |_| {
        thiscord_frontend::localized_format!(
            crate::i18n::language(),
            "Online here: {}",
            chat.online.with(|members| members
                .iter()
                .map(|m| m.display_name())
                .collect::<Vec<_>>()
                .join(", "))
        )
    });
    view! {
        <Show when=move ||!chat.online.with(Vec::is_empty)>
            <div class="chat-online" role="group" aria-label=move ||names.get()>
                <For each=move ||chat.online.with(|members|members.iter().take(VISIBLE).cloned().collect::<Vec<_>>())
                    key=|member|member.account_id children=move |initial| {
                        let id = initial.account_id;
                        let name = Signal::derive(move ||chat.online.with(|members|members.iter().find(|m|m.account_id==id)
                            .map(|m|m.display_name().to_owned()).unwrap_or_else(||initial.display_name().to_owned())));
                        view! {
                            <span class="stream-watcher" tabindex="0" role="img" data-tip=move ||names.get()
                                aria-label=move ||thiscord_frontend::localized_format!(crate::i18n::language(), "Online here: {}", name.get())>
                                <crate::avatar::Avatar class="size-6 text-xs" name avatar_id=Signal::derive(move ||chat.online.with(|members|members.iter().find(|m|m.account_id==id).and_then(|m|m.avatar_id)))/>
                            </span>
                        }
                    }/>
                <Show when=move ||chat.online.with(|members| members.len() > VISIBLE)>
                    <span class="stream-watcher" tabindex="0" role="img" data-tip=move ||names.get() aria-label=move ||names.get()>
                        <span class="inline-grid size-6 place-items-center rounded-full text-xs font-semibold" aria-hidden="true">
                            {move ||format!("+{}",chat.online.with(Vec::len).saturating_sub(VISIBLE))}
                        </span>
                    </span>
                </Show>
            </div>
        </Show>
    }
}

#[component]
pub(super) fn ChatPanel(
    ui: Ui,
    guild: GuildId,
    channel: ChannelId,
    name: Signal<String>,
) -> impl IntoView {
    ui.chat_epoch.update(|e| *e += 1);
    let search = super::search::State::new(
        ui,
        thiscord_shared::search::Scope::Guild {
            guild_id: guild,
            channel_id: Some(channel),
        },
    );
    let unread_count = move || {
        ui.unread.with(|unread| {
            unread
                .iter()
                .find(|c| c.channel_id == channel)
                .map_or(0, |c| c.count)
        })
    };
    let epoch = ui.chat_epoch.get_untracked();
    let permissions = RwSignal::new(Permissions::new());
    let thread = Thread::new(
        ui,
        Target::Channel { guild, channel },
        Signal::derive(move || permissions.with(|p| p.contains(&Permission::SendMessages))),
        "Connecting…",
    );
    let chat = Chat {
        thread,
        epoch,
        guild,
        channel,
        messages: RwSignal::new(MessageCache::default()),
        online: RwSignal::new(vec![]),
        permissions,
        rows: NodeRef::new(),
        watch: RowWatch::new(thread.list),
        left: Left::new(thread.list),
        keep: RwSignal::new(None),
        reveal: RwSignal::new(None),
        scrolls: RwSignal::new(0),
        refresh: RwSignal::new(0),
        history_generation: RwSignal::new(0),
        rows_generation: RwSignal::new(0),
        history_loading: RwSignal::new(false),
        older_failed: RwSignal::new(false),
        ready: RwSignal::new(false),
        remembered: RwSignal::new(false),
        bottom: RwSignal::new(true),
        typing: RwSignal::new(false),
        last_read: RwSignal::new(0),
        reply_to: RwSignal::new(None),
        rich: RwSignal::new(RichChat::default()),
        highlight: RwSignal::new(None),
        searching: search.active,
        unread_on_open: RwSignal::new(unread_count()),
        first_unread: RwSignal::new(None),
    };
    chat.recall();
    // The channel list's count can arrive with the new subscription; keep the
    // latest value until the first history snapshot consumes it.
    Effect::new(move |_| {
        let count = unread_count();
        if count > 0 && !chat.ready.get_untracked() && chat.first_unread.get_untracked().is_none() {
            chat.unread_on_open.set(count);
        }
    });
    // Search replaces the list. Hide it only after remembering the row being
    // read: a hidden list has no layout to remember it from.
    let list_hidden = RwSignal::new(search.active.get_untracked());
    Effect::new(move |was_searching: Option<bool>| {
        let searching = search.active.get();
        if searching && was_searching == Some(false) {
            // `searching` is already set, so remember the row directly.
            if !chat.bottom.get_untracked() {
                chat.keep.set(chat.first_visible());
            }
            list_hidden.set(true);
        } else if !searching && was_searching == Some(true) {
            list_hidden.set(false);
            // Settle once the list is displayed again.
            request_animation_frame(move || {
                chat.settle();
                chat.read();
            });
        }
        searching
    });
    let composer = Composer::new(thread);
    Effect::new(move |_| {
        ui.token.track();
        chat.access_generation.update(|g| *g += 1);
        chat.rich.update(RichChat::reset);
        attachments::clear_downloads(thread);
        chat.attachment_generation.update(|g| *g += 1);
    });
    Effect::new(move |_| {
        if let Some(node) = chat.list.get() {
            observe_size(node.unchecked_ref(), move || chat.settle());
        }
    });
    let first_rows = FirstRows::new(
        move || {
            let newest = chat.bottom.get()
                && chat.first_unread.get().is_none()
                && chat.reveal.get().is_none()
                && ui.chat_jump.get().is_none();
            (chat.messages.with(|m| !m.is_empty()), newest)
        },
        // At once, not with the rows' ResizeObserver: a message may arrive before it
        // runs, and the browser's own correction would look like the user's scroll.
        move || {
            leptos::task::spawn_local(async move {
                leptos::task::tick().await;
                chat.settle();
            });
        },
    );
    let pending_rows = NodeRef::<leptos::html::Ul>::new();
    for rows in [chat.rows, pending_rows] {
        Effect::new(move |_| {
            if let Some(node) = rows.get() {
                observe_size(node.unchecked_ref(), move || chat.settle());
            }
        });
    }
    ui.active_chat.set(Some(chat));
    Effect::new(move |_| {
        if chat.ready.get()
            && let Some((channel_id, message_id)) = ui.chat_jump.get()
            && channel_id == channel
        {
            ui.chat_jump.set(None);
            chat.jump(message_id);
        }
    });
    on_cleanup(move || {
        chat.remember_channel();
        // Only the epoch: the thread may already have closed itself.
        if ui.chat_epoch.try_get_untracked() == Some(epoch) {
            ui.active_chat.set(None);
            ui.chat_epoch.update(|e| *e += 1);
        }
    });
    let typing_notice = Signal::derive(move || {
        let names = chat.online.with(|members| {
            members
                .iter()
                .filter(|m| {
                    m.typing
                        && ui
                            .account
                            .with(|a| a.as_ref().is_none_or(|a| a.id != m.account_id))
                })
                .map(|m| m.display_name().to_owned())
                .collect::<Vec<_>>()
        });
        if names.is_empty() {
            String::new()
        } else {
            thiscord_frontend::localized_format!(
                crate::i18n::language(),
                "{} typing…",
                names.join(", ")
            )
        }
    });
    view! {
        <div class="chat-layout">
        <section class="chat-pane flex h-full min-h-0 min-w-0 flex-1 flex-col overflow-hidden" aria-label=move || crate::i18n::t("Text chat")
            on:dragover=move |ev: leptos::ev::DragEvent| composer.drag_over(&ev)
            on:drop=move |ev: leptos::ev::DragEvent| composer.drop_files(&ev)>
            <DownloadHost thread/>
            <header class="pane-header">
                <div class="flex min-w-0 flex-1 items-center gap-2">
                    <super::servers::BackButton ui/>
                    <span class="pane-header-icon" aria-hidden="true">"#"</span>
                    <h2 class="pane-title min-w-0 truncate"><span class="sr-only">"# "</span>{move ||name.get()}</h2>
                    <StatusPill thread/>
                    <span class="flex-1"></span>
                    <OnlineMembers chat/>
                    <super::search::Launcher state=search/>
                    <super::members::Toggle ui/>
                </div>
            </header>
            <rich::Pins chat/>
            <super::search::Bar state=search/>
            <super::search::Results state=search on_jump=Callback::new(move |hit: thiscord_shared::search::Hit| {
                ui.chat_jump.set(Some((channel, hit.id)));
            })/>
            // The jump button overlays the list: toggling it must not resize the
            // scroller, or reaching the live edge would shift the content.
            <div class="relative flex min-h-0 flex-1 flex-col" style:display=move ||if list_hidden.get(){"none"}else{""}>
            <div node_ref=chat.list role="region" tabindex="0" aria-label=move || crate::i18n::t("Messages") class="min-h-0 flex-1 overflow-x-hidden overflow-y-auto overscroll-contain p-4"
                style:padding-bottom=move || chat.messages.with(|m| m.newer).then_some("3.5rem") on:scroll=move |_|chat.scrolled()
                on:pointerover=move |e|chat.watch.reached(&e) on:focusin=move |e|chat.watch.reached(&e) on:focusout=move |e|chat.watch.focus_left(&e)>
                <div class="h-10">
                    <Show when=move || chat.messages.with(|m| m.older.is_some())>
                        <button class="text-sm text-brand underline" disabled=move || chat.history_loading.get() || !chat.ready.get()
                            on:click=move |_| chat.load_older()>{move || crate::i18n::t("Load older messages")}</button>
                    </Show>
                </div>
                // Every resident message (at most `RESIDENT_LIMIT`) is rendered.
                <ul node_ref=chat.rows aria-label=move || crate::i18n::t("Message history")>
                    <For
                        each=move || {
                            // Row labels are fixed text: a new language remounts them.
                            let generation = (chat.rows_generation.get(), crate::i18n::language());
                            chat.messages.with(|cache| {
                                let missing = first_rows.missing(cache.len());
                                cache.ordered().skip(missing).map(|(id, row)| (generation, id, row.clone())).collect::<Vec<_>>()
                            })
                        }
                        key=|(generation, id, _)| (*generation, *id)
                        children=move |(_, id, row)| view! { <MessageRow chat id row composer/> }
                    />
                </ul>
                <PendingRows room=Room::Channel(chat) node=pending_rows/>
            </div>
            <Show when=move || !search.active.get() && (!chat.bottom.get() || chat.messages.with(|m| m.newer))>
                <button class="jump-latest" on:click=move |_| chat.latest()>{move || crate::i18n::t("Jump to latest / mark read")}</button>
            </Show>
            </div>
            <ComposerBox room=Room::Channel(chat) composer
                placeholder=Signal::derive(move || thiscord_frontend::localized_format!(crate::i18n::language(), "Message #{}", name.get()))
                typing=typing_notice hidden=search.active/>
        </section>
        </div>
    }
}
