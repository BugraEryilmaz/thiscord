//! One implementation of what server channels and private (1:1 and group)
//! conversations share: the composer, optimistic pending sends, the attachment
//! queue, attachment cards and the message row frame. `Room` adapts them to the
//! two wire APIs (guild `ChatRequest`, private `friends::Request`); features the
//! private wire does not have (replies, reactions, pins, mentions) stay guild-only.
use super::{Chat, attachments, mentions};
use crate::app::{
    Draft, Ui,
    friends::Direct,
    icons::{Glyph, Icon},
    message_content::{Markup, markup},
    wake::set_changed,
};
use leptos::{either::Either, prelude::*};
use std::{
    cell::Cell,
    collections::{HashMap, HashSet},
};
use thiscord_frontend::attachments::{Length, PendingSend as Pending, can_send, length};
use thiscord_frontend::live_edge::{self, Mover, Place};
use thiscord_shared::{
    AttachmentId, ChannelId, ClientMessageId, GuildId, MessageId, Timestamp,
    chat::{ChatMessage, ChatRequest, ChatResponse},
    friends::{DirectMessage, Request, Response},
    ids::ConversationId,
    permissions::Permission,
};
use wasm_bindgen::{JsCast, closure::Closure};

/// Unresolved sends per conversation; the draft stays when the limit is hit.
pub(super) const PENDING_LIMIT: usize = 20;
/// How long a transient error stays in the header.
const NOTICE_DURATION: std::time::Duration = std::time::Duration::from_secs(5);

/// Where messages go: a server text channel or a private conversation.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::app) enum Target {
    Channel { guild: GuildId, channel: ChannelId },
    Conversation(ConversationId),
}
impl Target {
    /// The guild whose members mentions and names resolve against.
    pub(super) fn guild(self) -> Option<GuildId> {
        match self {
            Self::Channel { guild, .. } => Some(guild),
            Self::Conversation(_) => None,
        }
    }
    /// Private attachments use their own API and access rules.
    pub(super) fn private(self) -> bool {
        matches!(self, Self::Conversation(_))
    }
    pub(super) fn upload_path(self, filename: &str, content_type: &str) -> String {
        let (filename, content_type) = (
            js_sys::encode_uri_component(filename),
            js_sys::encode_uri_component(content_type),
        );
        match self {
            Self::Channel { guild, channel } => format!(
                "{}?guild_id={guild}&channel_id={channel}&filename={filename}&content_type={content_type}",
                thiscord_shared::chat::ATTACHMENTS_PATH
            ),
            Self::Conversation(id) => format!(
                "{}?conversation_id={id}&filename={filename}&content_type={content_type}",
                thiscord_shared::friends::DIRECT_ATTACHMENTS_PATH
            ),
        }
    }
    pub(super) fn download_path(self, attachment: AttachmentId) -> String {
        match self {
            Self::Channel { .. } => {
                format!("{}/{attachment}", thiscord_shared::chat::ATTACHMENTS_PATH)
            }
            Self::Conversation(_) => format!(
                "{}/{attachment}",
                thiscord_shared::friends::DIRECT_ATTACHMENTS_PATH
            ),
        }
    }
    fn voice(self) -> crate::app::voice_message::Target {
        match self {
            Self::Channel { guild, channel } => {
                crate::app::voice_message::Target::Guild { guild, channel }
            }
            Self::Conversation(conversation) => {
                crate::app::voice_message::Target::Direct { conversation }
            }
        }
    }
    fn edit_scope(self) -> crate::app::edit_history::Scope {
        match self {
            Self::Channel { guild, channel } => {
                crate::app::edit_history::Scope::Guild { guild, channel }
            }
            Self::Conversation(id) => crate::app::edit_history::Scope::Direct(id),
        }
    }
    fn draft(self) -> Draft {
        match self {
            Self::Channel { channel, .. } => Draft::Channel(channel),
            Self::Conversation(id) => Draft::Conversation(id),
        }
    }
}

thread_local! {
    static NEXT_THREAD: Cell<u64> = const { Cell::new(0) };
    /// When the mouse was last pressed (ms since epoch).
    static MOUSE_DOWN: Cell<f64> = const { Cell::new(f64::NEG_INFINITY) };
}

/// Remembers mouse presses so a conversation opened by a click can focus its
/// composer. Touch and pen presses do not count: focusing there would pop up
/// the on-screen keyboard.
pub(super) fn track_mouse() -> WindowListenerHandle {
    window_event_listener(leptos::ev::pointerdown, |e| {
        if e.pointer_type() == "mouse" {
            MOUSE_DOWN.with(|at| at.set(js_sys::Date::now()));
        }
    })
}

/// Whether the mouse was pressed within the last moment.
fn mouse_recent() -> bool {
    js_sys::Date::now() - MOUSE_DOWN.with(Cell::get) < 1500.0
}

/// Whether focus may move to the composer without taking it from something
/// that is using the keyboard: a field, a dialog, a menu or another widget.
fn focus_free(target: Option<web_sys::EventTarget>) -> bool {
    if crate::app::audio::editable(target.clone()) || crate::app::dialog::modal_open() {
        return false;
    }
    !target
        .and_then(|t| t.dyn_into::<web_sys::Element>().ok())
        .is_some_and(|element| {
            element
                .closest(
                    "dialog,[role=dialog],[role=alertdialog],[role=menu],[role=menubar],[role=listbox],\
                     [role=grid],[role=tree],[role=slider],[role=tablist],[role=radiogroup],[role=combobox],\
                     [role=spinbutton],video,audio",
                )
                .ok()
                .flatten()
                .is_some()
        })
}

/// State every open conversation view has, whatever its wire API.
#[derive(Clone, Copy)]
pub(in crate::app) struct Thread {
    pub(in crate::app) ui: Ui,
    pub(in crate::app) target: Target,
    /// Unique per mounted view; downloads started in it belong to it.
    pub(super) key: u64,
    open: RwSignal<bool>,
    /// Advances when previews must be dropped (session or access change).
    pub(in crate::app) attachment_generation: RwSignal<u64>,
    /// Advances when write access may have changed; in-flight results are dropped.
    pub(in crate::app) access_generation: RwSignal<u64>,
    /// Connection state ("Connecting…", "Connected", reconnect notices).
    pub(in crate::app) status: RwSignal<String>,
    /// A transient error, shown instead of `status` until it expires.
    notice: RwSignal<String>,
    notice_serial: StoredValue<u64>,
    pub(in crate::app) pending: RwSignal<Vec<Pending>>,
    /// The scrolling message list (previews load as they near it).
    pub(in crate::app) list: NodeRef<leptos::html::Div>,
    /// Whether this account may post here (guild SendMessages; private access).
    pub(in crate::app) writable: Signal<bool>,
}
impl Thread {
    pub(in crate::app) fn new(
        ui: Ui,
        target: Target,
        writable: Signal<bool>,
        status: &str,
    ) -> Self {
        let key = NEXT_THREAD.with(|next| {
            let key = next.get();
            next.set(key + 1);
            key
        });
        let thread = Self {
            ui,
            target,
            key,
            open: RwSignal::new(true),
            attachment_generation: RwSignal::new(0),
            access_generation: RwSignal::new(0),
            status: RwSignal::new(status.into()),
            notice: RwSignal::new(String::new()),
            notice_serial: StoredValue::new(0),
            pending: RwSignal::new(vec![]),
            list: NodeRef::new(),
            writable,
        };
        on_cleanup(move || {
            thread.open.try_set(false);
        });
        thread
    }
    pub(in crate::app) fn alive(self) -> bool {
        self.open.try_get_untracked() == Some(true)
    }
    /// Shows a transient error in the header; it clears after a few seconds
    /// or on the next success.
    pub(in crate::app) fn fail(self, error: impl Into<String>) {
        let serial = self.notice_serial.get_value().wrapping_add(1);
        self.notice_serial.set_value(serial);
        self.notice.set(error.into());
        set_timeout(
            move || {
                if self.notice_serial.try_get_value() == Some(serial) {
                    self.notice.set(String::new());
                }
            },
            NOTICE_DURATION,
        );
    }
    /// Private access may have changed: drop previews and finished downloads.
    pub(in crate::app) fn drop_attachments(self) {
        self.attachment_generation.update(|g| *g += 1);
        attachments::clear_downloads(self);
    }
    /// A deleted message's attachments may no longer be saved.
    pub(in crate::app) fn forget_downloads(self, message: MessageId) {
        attachments::revoke_message(self, message);
    }
    /// A connection-state change replaces any transient error at once.
    pub(in crate::app) fn set_status(self, status: impl Into<String>) {
        self.notice_serial
            .set_value(self.notice_serial.get_value().wrapping_add(1));
        self.notice.set(String::new());
        self.status.set(status.into());
    }
    /// A success: no visual status, only a screen-reader announcement. It also
    /// clears a showing error.
    pub(in crate::app) fn done(self, message: &str) {
        self.notice_serial
            .set_value(self.notice_serial.get_value().wrapping_add(1));
        if !self.notice.with_untracked(String::is_empty) {
            self.notice.set(String::new());
        }
        crate::app::keyboard::announce(self.ui, crate::i18n::t(message).to_owned());
    }
}

/// A conversation view: the shared parts plus its own wire API and list.
// Both variants are bundles of Copy signal handles; boxing would lose `Copy`.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Copy)]
pub(in crate::app) enum Room {
    Channel(Chat),
    Direct(Direct),
}

/// A message the server returned for a send or edit.
enum Saved {
    Channel(Box<ChatMessage>),
    Direct(Box<DirectMessage>),
}

impl Room {
    pub(in crate::app) fn thread(self) -> Thread {
        match self {
            Self::Channel(chat) => chat.thread,
            Self::Direct(direct) => direct.thread,
        }
    }
    /// Whether posting controls are enabled. Private sends also wait for the
    /// friends connection, as they always have.
    fn can_compose(self) -> bool {
        self.thread().writable.get()
            && match self {
                Self::Channel(_) => true,
                Self::Direct(direct) => direct.thread.ui.friends.connected.get(),
            }
    }
    fn can_compose_untracked(self) -> bool {
        untrack(|| self.can_compose())
    }
    fn reply_to(self) -> Option<MessageId> {
        match self {
            Self::Channel(chat) => chat.reply_to.get_untracked(),
            Self::Direct(_) => None,
        }
    }
    fn clear_reply(self) {
        if let Self::Channel(chat) = self {
            chat.reply_to.set(None);
        }
    }
    /// The composer's text changed: refresh this account's typing state.
    fn typed(self, text: &str) {
        match self {
            Self::Channel(chat) => set_changed(chat.typing, true),
            Self::Direct(direct) => {
                direct
                    .thread
                    .ui
                    .friends
                    .typing_at
                    .set(if text.trim().is_empty() {
                        0.0
                    } else {
                        js_sys::Date::now()
                    })
            }
        }
    }
    /// Your newest editable message: ID, revision and text.
    fn latest_editable(self) -> Option<(MessageId, i32, String)> {
        let me = self
            .thread()
            .ui
            .account
            .with_untracked(|a| a.as_ref().map(|a| a.id))?;
        match self {
            Self::Channel(chat) => {
                if !chat
                    .permissions
                    .with_untracked(|p| p.contains(&Permission::EditOwnMessages))
                {
                    return None;
                }
                chat.messages.with_untracked(|cache| {
                    let id = cache.latest_where(|row| {
                        row.with_untracked(|m| m.author_id == Some(me) && !m.deleted)
                    })?;
                    cache
                        .get(id)?
                        .with_untracked(|m| Some((id, m.revision, m.content.clone())))
                })
            }
            Self::Direct(direct) => direct.messages.with_untracked(|rows| {
                rows.iter().rev().find_map(|row| {
                    row.with_untracked(|m| {
                        (m.author_id == me && !m.deleted && m.system.is_none())
                            .then(|| (m.id, m.revision, m.content.clone()))
                    })
                })
            }),
        }
    }
    /// A shown message's attachment count (its text may then be empty) and
    /// whether it was deleted; `None` while it is not in the list.
    fn edited(self, id: MessageId) -> Option<(usize, bool)> {
        match self {
            Self::Channel(chat) => chat.messages.with(|cache| {
                cache
                    .get(id)
                    .map(|m| m.with(|m| (m.attachments.len(), m.deleted)))
            }),
            Self::Direct(direct) => direct.messages.with(|rows| {
                rows.iter()
                    .find(|row| row.id == id)
                    .map(|row| row.with(|m| (m.attachments.len(), m.deleted)))
            }),
        }
    }
    /// The revision an edit must name: guild reactions and pins advance it, so
    /// a guild edit uses the current one; a private edit keeps the revision it
    /// started from, so an edit from another device conflicts.
    fn edit_revision(self, id: MessageId, started: i32) -> Option<i32> {
        match self {
            Self::Channel(chat) => chat
                .messages
                .with_untracked(|m| m.get(id).map(|m| m.with_untracked(|m| m.revision))),
            Self::Direct(direct) => direct
                .messages
                .with_untracked(|rows| rows.iter().any(|row| row.id == id))
                .then_some(started),
        }
    }
    /// The list moves to its live edge, where the pending row appears.
    fn follow(self) {
        match self {
            Self::Channel(chat) => chat.latest(),
            Self::Direct(direct) => direct.latest(),
        }
    }
    async fn post(self, pending: &Pending) -> Result<Option<Saved>, String> {
        match self {
            Self::Channel(chat) => {
                let (guild, channel) = (chat.guild, chat.channel);
                Ok(
                    match chat.request(&pending.request(guild, channel)).await? {
                        ChatResponse::Message { message } => Some(Saved::Channel(message)),
                        _ => None,
                    },
                )
            }
            Self::Direct(direct) => {
                let ui = direct.thread.ui;
                ui.friends.typing_at.set(0.0);
                Ok(
                    match crate::app::friends::request(ui, &pending.direct_request(direct.id))
                        .await?
                    {
                        Response::Message { message } => Some(Saved::Direct(Box::new(message))),
                        _ => None,
                    },
                )
            }
        }
    }
    async fn save_edit(
        self,
        id: MessageId,
        revision: i32,
        content: String,
    ) -> Result<Option<Saved>, String> {
        match self {
            Self::Channel(chat) => Ok(
                match chat
                    .request(&ChatRequest::Edit {
                        guild_id: chat.guild,
                        channel_id: chat.channel,
                        message_id: id,
                        revision,
                        content,
                    })
                    .await?
                {
                    ChatResponse::Message { message } => Some(Saved::Channel(message)),
                    _ => None,
                },
            ),
            Self::Direct(direct) => Ok(
                match crate::app::friends::request(
                    direct.thread.ui,
                    &Request::Edit {
                        conversation_id: direct.id,
                        message_id: id,
                        revision,
                        content,
                    },
                )
                .await?
                {
                    Response::Message { message } => Some(Saved::Direct(Box::new(message))),
                    _ => None,
                },
            ),
        }
    }
    /// Shows a confirmed send (`sent`) or edit in the list.
    fn apply(self, saved: Saved, sent: bool) {
        match (self, saved) {
            (Self::Channel(chat), Saved::Channel(message)) => {
                chat.merge(*message);
                chat.read();
            }
            (Self::Direct(direct), Saved::Direct(message)) => direct.merge(*message, sent),
            _ => {}
        }
    }
    /// Queues `pending` (or retries it with its frozen IDs) and sends it.
    pub(in crate::app) fn send(self, pending: Pending) {
        let thread = self.thread();
        if !thread.writable.get_untracked() {
            return;
        }
        if thread
            .pending
            .with_untracked(|p| p.len() >= PENDING_LIMIT && !p.iter().any(|p| p.id == pending.id))
        {
            thread.fail("Resolve or discard a pending message before sending more");
            return;
        }
        thread.pending.update(|items| {
            if let Some(p) = items.iter_mut().find(|p| p.id == pending.id) {
                p.failed = false;
            } else {
                items.push(pending.clone());
            }
        });
        self.follow();
        let generation = thread.access_generation.get_untracked();
        leptos::task::spawn_local(async move {
            let response = self.post(&pending).await;
            if !thread.alive() || thread.access_generation.try_get_untracked() != Some(generation) {
                return;
            }
            match response {
                Ok(saved) => {
                    thread.done("Message sent");
                    if let Some(saved) = saved {
                        self.apply(saved, true);
                    }
                }
                Err(error) => {
                    thread.fail(error);
                    thread.pending.update(|items| {
                        if let Some(p) = items.iter_mut().find(|p| p.id == pending.id) {
                            p.failed = true;
                        }
                    });
                }
            }
        });
    }
}

fn new_client_id() -> Option<ClientMessageId> {
    window()
        .crypto()
        .ok()
        .and_then(|c| c.random_uuid().parse::<ClientMessageId>().ok())
}

/// Composer text, in-place edit state and queued files. Starting an edit
/// stashes the unsent draft; finishing or cancelling the edit restores it.
#[derive(Clone, Copy)]
pub(in crate::app) struct Composer {
    pub(in crate::app) draft: RwSignal<String>,
    pub(in crate::app) editing: RwSignal<Option<MessageId>>,
    /// Revision of the edited message when the edit started.
    edit_revision: StoredValue<i32>,
    stash: StoredValue<Option<String>>,
    pub(in crate::app) input: NodeRef<leptos::html::Textarea>,
    pub(in crate::app) queue: attachments::Queue,
    saving: RwSignal<bool>,
}
impl Composer {
    pub(in crate::app) fn new(thread: Thread) -> Self {
        let editing = RwSignal::new(None::<MessageId>);
        let draft = crate::app::draft_signal(thread.ui, thread.target.draft(), move || {
            editing.get_untracked().is_some()
        });
        Self {
            draft,
            editing,
            edit_revision: StoredValue::new(0),
            stash: StoredValue::new(None),
            input: NodeRef::new(),
            queue: attachments::Queue::new(thread),
            saving: RwSignal::new(false),
        }
    }
    pub(in crate::app) fn begin_edit(self, id: MessageId, revision: i32, content: String) {
        if self.editing.get_untracked().is_none() {
            self.stash.set_value(Some(self.draft.get_untracked()));
        }
        self.edit_revision.set_value(revision);
        self.editing.set(Some(id));
        self.draft.set(content);
        if let Some(input) = self.input.get_untracked() {
            leptos::task::spawn_local(async move {
                leptos::task::tick().await;
                let _ = input.focus();
                let end = input.value().encode_utf16().count() as u32;
                let _ = input.set_selection_range(end, end);
            });
        }
    }
    /// Moves focus to the composer, caret at the end.
    pub(in crate::app) fn focus(self) {
        if let Some(input) = self.input.get_untracked() {
            leptos::task::spawn_local(async move {
                leptos::task::tick().await;
                let _ = input.focus();
                let end = input.value().encode_utf16().count() as u32;
                let _ = input.set_selection_range(end, end);
            });
        }
    }
    pub(in crate::app) fn end_edit(self) {
        self.editing.set(None);
        self.draft.set(
            self.stash
                .try_update_value(Option::take)
                .flatten()
                .unwrap_or_default(),
        );
    }
    /// Files dragged over the conversation are offered as attachments.
    pub(in crate::app) fn drag_over(self, ev: &leptos::ev::DragEvent) {
        ev.prevent_default();
        if let Some(data) = ev.data_transfer() {
            data.set_drop_effect(if self.editing.get_untracked().is_some() {
                "none"
            } else {
                "copy"
            });
        }
    }
    pub(in crate::app) fn drop_files(self, ev: &leptos::ev::DragEvent) {
        ev.prevent_default();
        if self.editing.get_untracked().is_none()
            && let Some(files) = ev.data_transfer().and_then(|d| d.files())
        {
            self.queue.add(files);
        }
    }
}

/// Header status for the open conversation: a transient error, otherwise the
/// connection state while it is not "Connected". Successes are announced only.
#[component]
pub(in crate::app) fn StatusPill(thread: Thread) -> impl IntoView {
    let text = move || {
        let notice = thread.notice.get();
        if !notice.is_empty() {
            return notice;
        }
        // "Connected" is announced by the app-wide socket status; repeating it
        // here would be read out every time an error clears.
        let status = thread.status.get();
        if status == "Connected" {
            String::new()
        } else {
            status
        }
    };
    view! {
        <p class="pane-status" class:sr-only=move ||text().is_empty() role="status">{move||crate::i18n::message(text())}</p>
    }
}

/// The message composer for any conversation.
#[component]
pub(in crate::app) fn ComposerBox(
    room: Room,
    composer: Composer,
    #[prop(into)] placeholder: Signal<String>,
    /// "… typing" for the people currently typing here.
    #[prop(into)]
    typing: Signal<String>,
    /// Hidden while search results replace the conversation.
    #[prop(into)]
    hidden: Signal<bool>,
) -> impl IntoView {
    let thread = room.thread();
    let ui = thread.ui;
    let Composer {
        draft,
        editing,
        input,
        queue,
        saving,
        ..
    } = composer;
    let mentions = match room {
        Room::Channel(chat) => Some(mentions::Picker::new(chat, draft, input)),
        Room::Direct(_) => None,
    };
    // A message deleted while being edited cannot be saved.
    Effect::new(move |_| {
        if let Some(id) = editing.get()
            && room.edited(id).is_some_and(|(_, deleted)| deleted)
            && thread.alive()
        {
            composer.end_edit();
        }
    });
    let size = Memo::new(move |_| draft.with(|content| length(content)));
    let too_long = move || matches!(size.get(), Length::Over(_));
    let ready = move || {
        if too_long() {
            return false;
        }
        if let Some(id) = editing.get() {
            let count = room.edited(id).map_or(0, |(count, _)| count);
            draft.with(|content| can_send(content, count))
        } else {
            queue.ready() && draft.with(|content| can_send(content, queue.count()))
        }
    };
    let send = move || {
        if saving.get_untracked() || !room.can_compose_untracked() {
            return;
        }
        let content = draft.get_untracked();
        // Over-long text is never cut; the composer explains why it waits.
        if !untrack(ready) {
            return;
        }
        if let Some(id) = editing.get_untracked() {
            let Some(revision) = room.edit_revision(id, composer.edit_revision.get_value()) else {
                thread.fail("That message left the history window; load it again to edit");
                return;
            };
            saving.set(true);
            let generation = thread.access_generation.get_untracked();
            leptos::task::spawn_local(async move {
                let result = room.save_edit(id, revision, content).await;
                if !thread.alive() {
                    return;
                }
                saving.set(false);
                if thread.access_generation.get_untracked() != generation {
                    return;
                }
                match result {
                    Ok(saved) => {
                        if let Some(saved) = saved {
                            room.apply(saved, false);
                        }
                        // The user may have cancelled (restoring the draft) while saving.
                        if editing.get_untracked() == Some(id) {
                            composer.end_edit();
                        }
                    }
                    Err(error) => thread.fail(error),
                }
            });
            return;
        }
        if thread.pending.with_untracked(|p| p.len() >= PENDING_LIMIT) {
            thread.fail("Resolve or discard a pending message before sending more");
            return;
        }
        let Some(id) = new_client_id() else {
            thread.fail("Secure random IDs are unavailable; use HTTPS or localhost");
            return;
        };
        let (attachments, spoilers) = queue.take();
        room.send(Pending {
            attachment_ids: attachments.iter().map(|a| a.id).collect(),
            spoilers,
            filenames: attachments.into_iter().map(|a| a.filename).collect(),
            id,
            content,
            failed: false,
            reply_to: room.reply_to(),
        });
        draft.set(String::new());
        room.clear_reply();
    };
    // Voice messages are sent on their own; the draft and queued files stay.
    let send_voice = Callback::new(move |recorded: crate::app::voice_message::Recorded| {
        if thread.pending.with_untracked(|p| p.len() >= PENDING_LIMIT) {
            thread.fail("Resolve or discard a pending message before sending more");
            return;
        }
        let Some(id) = new_client_id() else {
            thread.fail("Secure random IDs are unavailable; use HTTPS or localhost");
            return;
        };
        let attachment = recorded.attachment.id;
        room.send(Pending {
            attachment_ids: vec![attachment],
            spoilers: if recorded.spoiler {
                vec![attachment]
            } else {
                vec![]
            },
            filenames: vec![crate::i18n::t("Voice message").into()],
            id,
            content: String::new(),
            failed: false,
            reply_to: room.reply_to(),
        });
        room.clear_reply();
    });
    // Playback stops when access changes or the conversation closes.
    Effect::new(move |previous: Option<u64>| {
        let generation = thread.access_generation.get();
        if previous.is_some_and(|p| p != generation) {
            crate::app::voice_message::stop_all();
        }
        generation
    });
    on_cleanup(crate::app::voice_message::stop_all);
    let keydown = move |ev: leptos::ev::KeyboardEvent| {
        if mentions.is_some_and(|m| m.keydown(&ev)) {
            return;
        }
        let plain = !ev.shift_key() && !ev.ctrl_key() && !ev.alt_key() && !ev.meta_key();
        // Escape first drops a pending reply, then an edit; otherwise it falls
        // through to the global "mark read".
        if ev.key() == "Escape" && !ev.is_composing() && room.reply_to().is_some() {
            ev.prevent_default();
            room.clear_reply();
            return;
        }
        if ev.key() == "Escape" && !ev.is_composing() && editing.get_untracked().is_some() {
            ev.prevent_default();
            composer.end_edit();
            return;
        }
        // Up in an empty composer edits your newest editable message.
        if ev.key() == "ArrowUp"
            && plain
            && !ev.is_composing()
            && editing.get_untracked().is_none()
            && draft.with_untracked(String::is_empty)
            && room.can_compose_untracked()
            && let Some((id, revision, content)) = room.latest_editable()
        {
            ev.prevent_default();
            composer.begin_edit(id, revision, content);
            return;
        }
        // Leave Enter available for IME candidate selection and Shift+Enter newlines.
        if ev.key() == "Enter" && !ev.shift_key() && !ev.is_composing() && ev.key_code() != 229 {
            ev.prevent_default();
            if !ev.repeat() {
                send();
            }
        }
    };
    let disabled = Signal::derive(move || !room.can_compose());
    // Opened with a mouse click: focus the composer once it can be typed in
    // (guild permissions arrive with the subscription), unless focus moved on.
    if mouse_recent() {
        let opened = js_sys::Date::now();
        // What the click focused; anything focused after it is the user's choice.
        let clicked = StoredValue::new_local(document().active_element());
        Effect::new(move |done: Option<bool>| {
            if done == Some(true) {
                return true;
            }
            if !thread.writable.get() || hidden.get() {
                return false;
            }
            let active = document().active_element();
            let moved = active != clicked.get_value()
                && active.as_ref() != document().body().as_ref().map(AsRef::as_ref);
            if js_sys::Date::now() - opened < 5000.0 && !moved && focus_free(active.map(Into::into))
            {
                composer.focus();
            }
            true
        });
    }
    // Typing a character while nothing else takes keys starts a message.
    let type_to_focus = window_event_listener(leptos::ev::keydown, move |e| {
        let key = e.key();
        // Windows reports AltGr as Ctrl+Alt; its characters (e.g. @) still type.
        let modified = (e.ctrl_key() || e.alt_key()) && !e.get_modifier_state("AltGraph");
        if e.default_prevented()
            || e.is_composing()
            || modified
            || e.meta_key()
            || key.chars().count() != 1
            || key == " "
            || hidden.get_untracked()
            || !room.can_compose_untracked()
            || ui.context_menu.with_untracked(Option::is_some)
            || !focus_free(e.target())
            || crate::app::keyboard::command(&e, false).is_some()
        {
            return;
        }
        let code = e.code();
        let pressed = thiscord_frontend::web_shortcuts::Pressed {
            code: &code,
            control: false,
            shift: e.shift_key(),
            alt: false,
            meta: false,
        };
        if crate::account_client::web_app()
            && crate::browser_voice::shortcut_bindings()
                .action(&pressed, false)
                .is_some()
        {
            return;
        }
        // A hidden composer (another page is showing) has no layout box.
        let Some(textarea) = input
            .get_untracked()
            .filter(|t| t.offset_parent().is_some())
        else {
            return;
        };
        // A recording covers the composer, and fullscreen media hides it.
        let covered = document()
            .query_selector(".voice-recorder")
            .ok()
            .flatten()
            .is_some()
            || document()
                .fullscreen_element()
                .is_some_and(|full| !full.contains(Some(textarea.as_ref())));
        if covered {
            return;
        }
        e.prevent_default();
        let _ = textarea.focus();
        let text = format!("{}{key}", textarea.value());
        textarea.set_value(&text);
        let end = text.encode_utf16().count() as u32;
        let _ = textarea.set_selection_range(end, end);
        room.typed(&text);
        draft.set(text);
        if let Some(m) = mentions {
            m.input();
        }
    });
    on_cleanup(move || type_to_focus.remove());
    let reply = move || match room {
        Room::Channel(chat) => chat.reply_to.get().map(|id| {
            chat.messages.with(|cache| {
                cache
                    .get(id)
                    .map(|m| {
                        m.with(|m| {
                            thiscord_frontend::localized_format!(
                                crate::i18n::language(),
                                "Reply to {}: {}",
                                m.display_name(),
                                thiscord_shared::chat::mask_spoilers(&m.content)
                                    .chars()
                                    .take(80)
                                    .collect::<String>()
                            )
                        })
                    })
                    .unwrap_or_else(|| crate::i18n::t("Reply selected").into())
            })
        }),
        Room::Direct(_) => None,
    };
    view! {
        <footer class="composer-area" style:display=move ||if hidden.get(){"none"}else{""}>
            <p class="composer-hint" class:sr-only=move ||typing.with(String::is_empty) aria-live="polite" aria-atomic="true">{move ||typing.get()}</p>
            <Show when=move||editing.get().is_some()><p class="composer-banner"><button class="composer-banner-action" on:click=move |_|composer.end_edit()>{move || crate::i18n::t("Cancel edit")}</button>" · "{move || crate::i18n::t("Escape to cancel · Enter to save")}</p></Show>
            <Show when=move ||reply().is_some()><div class="composer-banner"><Icon kind=Glyph::Reply/><span class="min-w-0 flex-1 truncate">{reply}</span><button class="composer-banner-action" on:click=move |_|room.clear_reply()>{move ||crate::i18n::t("Cancel reply")}</button></div></Show>
            <attachments::QueuedFiles queue/>
            <form class="composer" on:submit=move |ev: leptos::ev::SubmitEvent| { ev.prevent_default(); send(); }>
                <div class="relative min-w-0 flex-1 self-stretch">
                    {mentions.map(|picker| view! { <mentions::Suggestions picker/> })}
                    <label class="block"><span class="sr-only">{move || crate::i18n::t("Message")}</span>
                        <textarea node_ref=input id="chat-composer" class="composer-input block w-full resize-none"
                            aria-autocomplete=mentions.map(|_| "list") aria-controls=mentions.map(|_| "mention-suggestions")
                            aria-expanded=move || mentions.map(|m| m.expanded().to_string())
                            aria-activedescendant=move || mentions.and_then(|m| m.active_descendant())
                            on:keydown=keydown
                            on:click=move |_| if let Some(m) = mentions { m.refresh(); }
                            on:select=move |_| if let Some(m) = mentions { m.refresh(); }
                            on:keyup=move |ev| if let Some(m) = mentions && matches!(ev.key().as_str(), "ArrowLeft" | "ArrowRight" | "Home" | "End") { m.refresh(); }
                            on:blur=move |_| if let Some(m) = mentions { m.dismiss(); }
                            on:compositionstart=move |_| if let Some(m) = mentions { m.composition(true); }
                            on:compositionend=move |_| if let Some(m) = mentions { m.composition(false); }
                            rows="1" placeholder=placeholder
                            aria-invalid=move || too_long().then_some("true")
                            aria-describedby=move || (size.get() != Length::Fine).then_some("composer-length") prop:value=move||draft.get()
                            disabled=move || !thread.writable.get()
                            on:paste=move |ev: leptos::ev::ClipboardEvent| {
                                // Screenshots and copied files become attachments; text pastes normally.
                                if editing.get_untracked().is_none()
                                    && let Some(files) = ev.clipboard_data().and_then(|d| d.files())
                                    && files.length() > 0
                                {
                                    ev.prevent_default();
                                    queue.add(files);
                                }
                            }
                            on:input=move |ev| {
                                let text = event_target_value(&ev);
                                room.typed(&text);
                                draft.set(text);
                                if let Some(m) = mentions { m.input(); }
                            }/>
                    </label>
                </div>
                <div class="composer-tools">
                    <crate::app::emoji::ComposerEmoji input draft disabled/>
                    <attachments::Picker queue disabled=Signal::derive(move || editing.get().is_some() || disabled.get())/>
                    <crate::app::voice_message::Recorder ui target=thread.target.voice()
                        disabled=Signal::derive(move || editing.get().is_some() || disabled.get())
                        on_send=send_voice/>
                    <button class="composer-send" aria-label=move ||if editing.get().is_some(){crate::i18n::t("Save message")}else{crate::i18n::t("Send message")} data-tip=move ||if editing.get().is_some(){crate::i18n::t("Save")}else{crate::i18n::t("Send")} disabled=move||saving.get()||!ready()||disabled.get()><Icon kind=Glyph::Send/></button>
                </div>
            </form>
            <Show when=move || size.get() != Length::Fine>
                <p id="composer-length" class="composer-length" class:composer-length-over=too_long>{move || match size.get() {
                    Length::Over(1) => crate::i18n::t("The message is 1 character too long. Shorten it to send.").to_owned(),
                    Length::Over(n) => thiscord_frontend::localized_format!(crate::i18n::language(), "The message is {} characters too long. Shorten it to send.", n),
                    Length::Left(1) => crate::i18n::t("1 character left").to_owned(),
                    Length::Left(n) => thiscord_frontend::localized_format!(crate::i18n::language(), "{} characters left", n),
                    Length::Fine => String::new(),
                }}</p>
            </Show>
            // Only crossing the limit is announced; the countdown would speak on
            // every keystroke.
            <p class="sr-only" role="status">{move || if too_long() { crate::i18n::t("The message is too long. Shorten it to send.") } else { "" }}</p>
        </footer>
    }
}

/// Sends that have not been confirmed yet, with Retry/Discard once failed.
#[component]
pub(in crate::app) fn PendingRows(
    room: Room,
    #[prop(optional)] node: NodeRef<leptos::html::Ul>,
) -> impl IntoView {
    let thread = room.thread();
    view! {
        <ul node_ref=node class="mt-4 space-y-3">
            <For each=move || thread.pending.with(|p| p.iter().map(|p| p.id).collect::<Vec<_>>()) key=|id| *id
                children=move |id| {
                    let pending = Memo::new(move |_| thread.pending.with(|p| p.iter().find(|p| p.id == id).cloned()));
                    let failed = move || pending.with(|p| p.as_ref().is_some_and(|p| p.failed));
                    view! {
                        <li class="whitespace-pre-wrap break-words text-white/60">
                            <div use:markup=Markup::new(Signal::derive(move || pending.with(|p| p.as_ref().map(|p| p.content.clone()).unwrap_or_default())), thread.ui, thread.target.guild())></div>
                            <p class="text-xs">{move || pending.with(|p| p.as_ref().map(|p| p.filenames.join(", ")).unwrap_or_default())}</p>
                            {move || if failed() { crate::i18n::t("Failed to send") } else { crate::i18n::t("Sending…") }}
                            <Show when=failed>
                                <button class="icon-button" aria-label=move || crate::i18n::t("Retry message") data-tip=move || crate::i18n::t("Retry") on:click=move |_| {
                                    if let Some(p) = thread.pending.with_untracked(|p| p.iter().find(|p| p.id == id).cloned()) { room.send(p); }
                                }><Icon kind=Glyph::Refresh/></button>
                                <button class="icon-button" aria-label=move || crate::i18n::t("Discard message") data-tip=move || crate::i18n::t("Discard") on:click=move |_| thread.pending.update(|p| p.retain(|p| p.id != id))><Icon kind=Glyph::Trash/></button>
                            </Show>
                        </li>
                    }
                }
            />
        </ul>
    }
}

/// Row buttons follow the visible part of the list once it has been still this long.
/// Opening, scrolling and arriving messages never wait for them; a row that is
/// pointed at, tapped, focused or about to be reached by key gets them at once.
const BUTTONS_DELAY_MS: f64 = 600.0;

#[derive(Default)]
struct WatchedRows {
    near: HashMap<MessageId, RwSignal<bool>>,
    /// The rows that have their buttons.
    shown: HashSet<MessageId>,
    /// When the list last moved, unless the buttons have followed since.
    moved: Option<f64>,
    settle: Option<TimeoutHandle>,
    /// A row that scrolled away while one of its buttons was in use.
    in_use: Option<MessageId>,
}

/// A conversation that opens at its newest message shows as many rows as fit the
/// window in the first frame and the ones above them in the next.
#[derive(Clone, Copy)]
pub(in crate::app) struct FirstRows(RwSignal<bool>);
impl FirstRows {
    /// `ready`: whether there are rows, and whether the view starts at the newest.
    /// `completed` runs when the rows above are being added.
    pub(in crate::app) fn new(
        ready: impl Fn() -> (bool, bool) + 'static,
        completed: impl Fn() + Copy + 'static,
    ) -> Self {
        let partial = RwSignal::new(true);
        Effect::new(move |done: Option<bool>| {
            if done == Some(true) {
                return true;
            }
            let (rows, newest) = ready();
            if !newest {
                partial.set(false);
                return true;
            }
            if rows {
                request_animation_frame(move || {
                    set_timeout(
                        move || {
                            if partial.try_set(false).is_none() {
                                completed();
                            }
                        },
                        std::time::Duration::ZERO,
                    );
                });
            }
            rows
        });
        Self(partial)
    }
    /// How many of `rows` to leave out, oldest first (tracked).
    pub(in crate::app) fn missing(self, rows: usize) -> usize {
        if !self.0.get() {
            return 0;
        }
        /// The height of the smallest row, a one-line follow-up.
        const ROW_HEIGHT: f64 = 30.0;
        let height = window().inner_height().ok().and_then(|h| h.as_f64());
        rows.saturating_sub((height.unwrap_or(1_000.0) / ROW_HEIGHT).ceil() as usize)
    }
}

/// Where the app left a message list, to tell its own and the browser's moves from
/// the user's (`live_edge`).
#[derive(Clone, Copy)]
pub(in crate::app) struct Left {
    at: StoredValue<Option<LeftAt>, LocalStorage>,
    /// When the user last did something on the list that can scroll it.
    touched: StoredValue<f64>,
}
/// How long after that a scroll event may still be its result. A longer movement
/// is known to be the user's from its first event on.
const TOUCHED_MS: f64 = 300.0;
const TOUCHES: [&str; 5] = ["wheel", "touchmove", "pointerdown", "keydown", "focusin"];
#[derive(Clone)]
struct LeftAt {
    place: Place,
    /// The newest message's row and how far below the list's top edge it was.
    newest: Option<(web_sys::Element, f64)>,
}
fn below_top(list: &web_sys::Element, row: &web_sys::Element) -> f64 {
    row.get_bounding_client_rect().top() - list.get_bounding_client_rect().top()
}
fn place(list: &web_sys::Element) -> Place {
    Place {
        top: list.scroll_top(),
        height: list.scroll_height(),
        view: list.client_height(),
    }
}
impl Left {
    pub(in crate::app) fn new(list: NodeRef<leptos::html::Div>) -> Self {
        let touched = StoredValue::new(0.0);
        Effect::new(move |_| {
            let Some(list) = list.get() else {
                return;
            };
            let touch = Closure::<dyn FnMut()>::new(move || {
                touched.try_set_value(js_sys::Date::now());
            });
            // Passive: the browser does not wait for these before it scrolls.
            let options = web_sys::AddEventListenerOptions::new();
            options.set_passive(true);
            for event in TOUCHES {
                let _ = list.add_event_listener_with_callback_and_add_event_listener_options(
                    event,
                    touch.as_ref().unchecked_ref(),
                    &options,
                );
            }
            let resource = StoredValue::new_local((list, touch));
            on_cleanup(move || {
                resource.with_value(|(list, touch)| {
                    for event in TOUCHES {
                        let touch = touch.as_ref().unchecked_ref();
                        let _ = list.remove_event_listener_with_callback(event, touch);
                    }
                });
            });
        });
        Self {
            at: StoredValue::new_local(None),
            touched,
        }
    }
    /// `list` is at its newest message, or where the app scrolled it. `rows` holds
    /// its messages.
    pub(in crate::app) fn here(self, list: &web_sys::Element, rows: Option<web_sys::Element>) {
        let newest = rows
            .and_then(|rows| rows.last_element_child())
            .map(|row| (below_top(list, &row), row))
            .map(|(top, row)| (row, top));
        let place = place(list);
        self.at.try_set_value(Some(LeftAt { place, newest }));
    }
    pub(in crate::app) fn forget(self) {
        self.at.try_set_value(None);
    }
    pub(in crate::app) fn known(self) -> bool {
        self.at.with_value(Option::is_some)
    }
    /// Who caused a scroll event of a list that was `following` its newest message.
    pub(in crate::app) fn mover(self, list: &web_sys::Element, following: bool) -> Mover {
        let left = self.at.get_value();
        let touched = js_sys::Date::now() - self.touched.get_value() < TOUCHED_MS;
        live_edge::mover(
            left.as_ref().map(|left| left.place),
            place(list),
            following,
            touched,
            || {
                left.as_ref()
                    .and_then(|left| left.newest.as_ref())
                    .is_some_and(|(row, top)| {
                        !row.is_connected() || (below_top(list, row) - top).abs() < 1.0
                    })
            },
        )
    }
}

/// Tells the rows of one message list whether they are near its visible part.
/// Rows further away have no action buttons; half a screen of margin keeps the
/// rows that Tab, Shift+Tab or a screen reader reaches next complete.
#[derive(Clone, Copy)]
pub(in crate::app) struct RowWatch {
    list: NodeRef<leptos::html::Div>,
    rows: StoredValue<WatchedRows, LocalStorage>,
}
impl RowWatch {
    pub(in crate::app) fn new(list: NodeRef<leptos::html::Div>) -> Self {
        let rows = StoredValue::new_local(WatchedRows::default());
        let watch = Self { list, rows };
        // Runs before the key moves focus. Letters never do.
        let keys = window_event_listener(leptos::ev::keydown, move |event| {
            if event.key().chars().nth(1).is_some() {
                watch.follow();
            }
        });
        on_cleanup(move || {
            keys.remove();
            if let Some(settle) = rows.try_update_value(|rows| rows.settle.take()).flatten() {
                settle.clear();
            }
        });
        watch
    }
    fn add(self, id: MessageId, near: RwSignal<bool>) {
        self.rows.update_value(|rows| {
            rows.near.insert(id, near);
        });
        self.moved();
        on_cleanup(move || {
            self.rows.try_update_value(|rows| {
                // The same message may have a new row already.
                if rows.near.get(&id) == Some(&near) {
                    rows.near.remove(&id);
                    rows.shown.remove(&id);
                }
            });
        });
    }
    /// The list scrolled or has other rows. Looks at them only once it is still:
    /// an observer would check every row in every frame.
    pub(in crate::app) fn moved(self) {
        self.rows.try_update_value(|rows| {
            rows.moved = Some(js_sys::Date::now());
            if rows.settle.is_none() {
                rows.settle = self.settle(BUTTONS_DELAY_MS);
            }
        });
    }
    fn settle(self, delay: f64) -> Option<TimeoutHandle> {
        let still = move || {
            let still = self.rows.try_update_value(|rows| {
                rows.settle = None;
                let left = BUTTONS_DELAY_MS - (js_sys::Date::now() - rows.moved?);
                if left > 0.0 {
                    rows.settle = self.settle(left.min(BUTTONS_DELAY_MS));
                    return None;
                }
                Some(())
            });
            if still.flatten().is_some() {
                self.follow();
            }
        };
        set_timeout_with_handle(still, std::time::Duration::from_millis(delay.ceil() as u64)).ok()
    }
    /// Gives the rows near the visible part their buttons, and takes others'.
    fn follow(self) {
        if !self.rows.with_value(|rows| rows.moved.is_some()) {
            return;
        }
        // A hidden list has no visible part; ask again when it moves.
        let Some(near) = self.near() else {
            return;
        };
        let far = self.rows.try_update_value(|rows| {
            rows.moved = None;
            let far = rows.shown.iter().filter(|id| !near.contains(id));
            far.copied().collect::<Vec<_>>()
        });
        let focused = document().active_element().and_then(|e| row_of(&e));
        for id in far.into_iter().flatten() {
            // Buttons in use keep their focus when their row scrolls away.
            self.show(id, false, focused == Some(id));
        }
        for id in near {
            self.show(id, true, false);
        }
    }
    /// The rows in view and within half a view above and below it.
    fn near(self) -> Option<HashSet<MessageId>> {
        let list = self.list.get_untracked()?;
        let view = list.get_bounding_client_rect();
        if view.height() <= 0.0 {
            return None;
        }
        let (top, bottom) = (
            view.top() - view.height() / 2.0,
            view.bottom() + view.height() / 2.0,
        );
        let row = list.query_selector("li[data-message-id]").ok().flatten()?;
        let rows = row.parent_element()?.children();
        let edges = |index: u32| {
            let edges = rows.item(index)?.get_bounding_client_rect();
            Some((edges.top(), edges.bottom()))
        };
        // Rows follow each other downwards.
        let (mut first, mut end) = (0, rows.length());
        while first < end {
            let middle = first + (end - first) / 2;
            if edges(middle)?.1 < top {
                first = middle + 1;
            } else {
                end = middle;
            }
        }
        Some(
            (first..rows.length())
                .take_while(|index| edges(*index).is_some_and(|(start, _)| start <= bottom))
                .filter_map(|index| message_id(&rows.item(index)?))
                .collect(),
        )
    }
    /// For the list's `pointerover` and `focusin`: the row about to be used.
    pub(in crate::app) fn reached(self, event: &web_sys::Event) {
        if let Some(id) = event
            .target()
            .and_then(|t| t.dyn_into::<web_sys::Element>().ok())
            .and_then(|e| row_of(&e))
        {
            self.show(id, true, false);
        }
    }
    fn show(self, id: MessageId, near: bool, in_use: bool) {
        let state = self.rows.try_update_value(|rows| {
            if in_use {
                rows.in_use = Some(id);
                return None;
            }
            if rows.in_use == Some(id) {
                rows.in_use = None;
            }
            let state = rows.near.get(&id).copied()?;
            if near {
                rows.shown.insert(id);
            } else {
                rows.shown.remove(&id);
            }
            Some(state)
        });
        if let Some(state) = state.flatten()
            && state.try_get_untracked() == Some(!near)
        {
            state.set(near);
        }
    }
    /// For the list's `focusout`: a far row whose buttons were kept for their
    /// focus loses them once focus moves on.
    pub(in crate::app) fn focus_left(self, event: &web_sys::FocusEvent) {
        let next = event
            .related_target()
            .and_then(|t| t.dyn_into::<web_sys::Element>().ok())
            .and_then(|e| row_of(&e));
        if let Some(id) = self.rows.with_value(|rows| rows.in_use)
            && next != Some(id)
        {
            self.show(id, false, false);
        }
    }
}
fn message_id(row: &web_sys::Element) -> Option<MessageId> {
    row.get_attribute("data-message-id")?.parse().ok()
}
/// The message whose row contains `element`.
fn row_of(element: &web_sys::Element) -> Option<MessageId> {
    message_id(&element.closest("li[data-message-id]").ok().flatten()?)
}

/// Avatar, author, time and grouping around one message's content. Up to
/// `RESIDENT_LIMIT` of these exist at once, so whatever cannot change is plain
/// text: lists put the language in their row keys.
#[component]
pub(in crate::app) fn MessageFrame(
    id: MessageId,
    #[prop(into)] divider: Signal<bool>,
    /// Must only notify when it changes (a memo), as must `divider`.
    #[prop(into)]
    grouped: Signal<bool>,
    #[prop(into)] name: Signal<String>,
    #[prop(into)] color: Signal<Option<String>>,
    #[prop(into)] avatar: Signal<Option<thiscord_shared::AvatarId>>,
    /// Account ID for the profile context menu.
    #[prop(into)]
    author: Signal<Option<String>>,
    created_at: Timestamp,
    #[prop(into)] mentioned: Signal<bool>,
    #[prop(into)] highlighted: Signal<bool>,
    #[prop(into)] editing: Signal<bool>,
    rows: RowWatch,
    /// Set by `rows`: close enough to the visible list to need its buttons.
    near: RwSignal<bool>,
    children: Children,
) -> impl IntoView {
    rows.add(id, near);
    let stamp = created_at.to_rfc3339();
    let full_time = untrack(|| crate::i18n::datetime(created_at));
    let label = {
        let full_time = full_time.clone();
        move || format!("{}, {full_time}", name.get())
    };
    let gutter = {
        let (stamp, full_time) = (stamp.clone(), full_time.clone());
        move || {
            if grouped.get() {
                Either::Left(view! {
                    <time class="message-hover-time" datetime=stamp.clone() title=full_time.clone() prop:textContent=untrack(|| crate::i18n::clock(created_at))></time>
                })
            } else {
                Either::Right(view! {
                    <span class="block" aria-hidden="true" data-context-user=author data-context-name=name>
                        <crate::avatar::Avatar class="size-10 text-sm" name avatar_id=avatar/>
                    </span>
                })
            }
        }
    };
    let header = move || {
        (!grouped.get()).then(|| view! {
            <div class="flex flex-wrap items-baseline gap-x-2">
                <button class="message-author" aria-haspopup="menu" data-context-user=author data-context-name=name style:color=move || color.get() prop:textContent=name></button>
                <time class="message-time" datetime=stamp.clone() title=full_time.clone() prop:textContent=untrack(|| crate::i18n::message_time(created_at))></time>
            </div>
        })
    };
    let class = move || {
        let mut class = String::from("message-body");
        for (on, name) in [
            (mentioned.get(), " message-mentioned"),
            (highlighted.get(), " ring-2 ring-brand"),
            (editing.get(), " message-editing"),
        ] {
            if on {
                class.push_str(name);
            }
        }
        class
    };
    view! {
        <li class=move || if grouped.get() { "message-row message-grouped" } else { "message-row" } data-message-id=id.to_string()>
            {move || divider.get().then(|| view! {
                <div class="unread-divider" role="separator"><span>{crate::i18n::fixed("New messages")}</span></div>
            })}
            <article tabindex="-1" aria-label=label class=class>
                <div class="message-gutter">{gutter}</div>
                <div class="min-w-0 flex-1">
                    {header}
                    {children()}
                </div>
            </article>
        </li>
    }
}

/// A message's text (or its deletion notice) with the edited marker.
#[component]
pub(in crate::app) fn MessageText(
    thread: Thread,
    id: MessageId,
    #[prop(into)] content: Signal<String>,
    #[prop(into)] deleted: Signal<bool>,
    #[prop(into)] edited_at: Signal<Option<Timestamp>>,
    created_at: Timestamp,
) -> impl IntoView {
    let edited = Memo::new(move |_| edited_at.with(Option::is_some) && !deleted.get());
    // Reactions and pins also update the message; they must not render the text
    // again, which would hide revealed spoilers.
    let text = Memo::new(move |_| {
        if deleted.get() {
            crate::i18n::fixed("Message deleted").to_owned()
        } else {
            content.get()
        }
    });
    view! {
        <div class="message-text whitespace-pre-wrap break-words" use:markup=Markup::new(text, thread.ui, thread.target.guild())>
            {move || edited.get().then(|| view! {
                <crate::app::edit_history::Edited ui=thread.ui scope=thread.target.edit_scope() message=id edited_at created_at content/>
            })}
        </div>
    }
}

/// Every attachment of a message, for either conversation kind.
#[component]
pub(in crate::app) fn Attachments(
    thread: Thread,
    message: MessageId,
    #[prop(into)] attachments: Signal<Vec<thiscord_shared::chat::ChatAttachment>>,
) -> impl IntoView {
    // Cards capture the access generation when they mount; remount them
    // when previews are dropped (new session or reconnect) so they reload.
    move || {
        thread.attachment_generation.track();
        view! {
            <For each=move || attachments.get() key=|a| a.id children=move |attachment| view! { <attachments::Card thread message attachment/> }/>
        }
    }
}
