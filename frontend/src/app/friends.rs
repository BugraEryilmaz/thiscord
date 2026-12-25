use super::chat::{
    Attachments, Composer, ComposerBox, FirstRows, Left, MessageFrame, MessageText, PendingRows,
    Room, RowWatch, StatusPill, Target, Thread,
};
use super::{
    Field, Ui,
    icons::{Glyph, Icon},
    wake::{Wake, now, on_attention},
};
use crate::account_client;
use futures_util::{
    SinkExt, StreamExt,
    future::{AbortHandle, Abortable, Either, select},
};
use gloo_net::websocket::{Message, futures::WebSocket};
use leptos::prelude::*;
use thiscord_frontend::live_edge::Mover;
use thiscord_frontend::{
    outbox::{FriendsFrame, FriendsOutbox, Step},
    recent::Recent,
};
use thiscord_shared::{
    MessageId,
    frames::COMPRESSED_QUERY,
    friends::*,
    ids::{CallId, ConversationId},
};
use wasm_bindgen::JsCast;

#[derive(Clone, Copy)]
pub(super) struct State {
    /// Without history, so that a message notifies only the open conversation.
    pub snapshot: RwSignal<Snapshot>,
    /// The selected conversation's page, as last delivered.
    history: RwSignal<Page>,
    /// Friends by conversation, without history. Rows read this index instead of
    /// cloning and searching the whole snapshot.
    pub by_id: Memo<std::collections::HashMap<ConversationId, Friend>>,
    pub selected: RwSignal<Option<ConversationId>>,
    pub before: RwSignal<Option<thiscord_shared::pagination::PageCursor>>,
    pub typing_at: RwSignal<f64>,
    pub report_target: RwSignal<Option<thiscord_shared::safety::ReportTarget>>,
    pub(super) connected: RwSignal<bool>,
    intent: RwSignal<Option<CallId>>,
    intent_at: RwSignal<f64>,
    joined: RwSignal<Option<CallId>>,
    /// Group conversations by ID, without history.
    pub groups: Memo<std::collections::HashMap<ConversationId, Group>>,
    /// The open group friend picker (create or add members).
    pub picker: RwSignal<Option<super::groups::Picker>>,
    /// The group member panel; a drawer on narrow layouts.
    pub members_open: RwSignal<bool>,
    /// A group this device just created or joined, with the time: a snapshot read
    /// before that commit must not close it again.
    fresh_group: RwSignal<Option<(ConversationId, f64)>>,
    /// Newest messages of conversations left open recently in this session.
    recent: StoredValue<Recent<ConversationId, History>>,
    /// The conversation whose newest message is on screen in a focused window:
    /// what arrives there is read at once. The lists show no unread count for it,
    /// or the row would jump to the top and back with every message.
    reading: StoredValue<Option<ConversationId>>,
    /// Whether the server still counts unread messages in `reading`.
    unconfirmed: StoredValue<bool>,
}
/// Which conversation and page a history belongs to.
type Page = Option<(
    ConversationId,
    Option<thiscord_shared::pagination::PageCursor>,
    History,
)>;
impl State {
    pub fn new() -> Self {
        let snapshot = RwSignal::<Snapshot>::new(Default::default());
        Self {
            snapshot,
            history: RwSignal::new(None),
            by_id: Memo::new(move |_| {
                snapshot.with(|s| {
                    s.friends
                        .iter()
                        .map(|f| (f.conversation_id, f.clone()))
                        .collect()
                })
            }),
            selected: RwSignal::new(None),
            before: RwSignal::new(None),
            typing_at: RwSignal::new(0.0),
            report_target: RwSignal::new(None),
            connected: RwSignal::new(false),
            intent: RwSignal::new(None),
            intent_at: RwSignal::new(0.0),
            joined: RwSignal::new(None),
            groups: Memo::new(move |_| {
                snapshot.with(|s| {
                    s.groups
                        .iter()
                        .map(|g| (g.conversation_id, g.clone()))
                        .collect()
                })
            }),
            picker: RwSignal::new(None),
            fresh_group: RwSignal::new(None),
            recent: StoredValue::new(Default::default()),
            reading: StoredValue::new(None),
            unconfirmed: StoredValue::new(false),
            members_open: RwSignal::new(
                window()
                    .inner_width()
                    .ok()
                    .and_then(|w| w.as_f64())
                    .is_some_and(|w| w >= 1024.0),
            ),
        }
    }

    /// Shows a group returned by a command before the socket lists it.
    pub fn show_group(self, group: Group) {
        self.fresh_group
            .set(Some((group.conversation_id, js_sys::Date::now())));
        self.snapshot.update(|s| {
            match s
                .groups
                .iter_mut()
                .find(|g| g.conversation_id == group.conversation_id)
            {
                Some(old) if old.revision <= group.revision => *old = group,
                Some(_) => {}
                None => s.groups.push(group),
            }
        });
    }
    fn fresh(self, id: ConversationId) -> bool {
        self.fresh_group
            .get_untracked()
            .is_some_and(|(fresh, at)| fresh == id && js_sys::Date::now() - at < 5000.0)
    }

    pub fn group(self, id: ConversationId) -> Option<Group> {
        self.groups.with(|m| m.get(&id).cloned())
    }

    /// A conversation's display title: the friend's name or the group title.
    pub fn title(
        self,
        id: ConversationId,
        me: Option<thiscord_shared::AccountId>,
    ) -> Option<String> {
        self.friend(id)
            .filter(|f| f.relationship == Relationship::Friend)
            .map(|f| f.person.display_name)
            .or_else(|| {
                self.group(id)
                    .map(|g| thiscord_frontend::groups::title(&g, me, crate::i18n::language()))
            })
    }

    /// Incoming friend requests and pending server invitations.
    pub fn pending_count(self) -> u32 {
        self.snapshot.with(|s| {
            (s.friends
                .iter()
                .filter(|f| f.relationship == Relationship::Incoming)
                .count()
                + s.guild_invitations.len()) as u32
        })
    }

    /// One row by conversation: a map lookup plus a clone of that row only.
    /// Counted as "Friend row snapshot lookup" in the UI performance monitor.
    pub fn friend(self, id: ConversationId) -> Option<Friend> {
        let _timing = crate::performance::start(0);
        self.by_id.with(|m| m.get(&id).cloned())
    }

    /// Whether any private call is listed, without cloning the snapshot.
    pub fn has_calls(self) -> bool {
        self.snapshot.with(|s| !s.calls.is_empty())
    }

    pub fn unread_count(self) -> u32 {
        self.snapshot.with(|s| {
            s.friends
                .iter()
                .filter(|f| f.relationship == Relationship::Friend)
                .map(|f| f.unread_count)
                .chain(s.groups.iter().map(|g| g.unread_count))
                .sum()
        })
    }

    /// Accepted friends and groups for the conversation list: unread first
    /// (unless `muted`), then by how much they are used on this device, fixed
    /// for the session, then by title (docs/navigation.md). `true` marks a group.
    pub fn conversations(
        self,
        me: Option<thiscord_shared::AccountId>,
        muted: impl Fn(ConversationId) -> bool,
    ) -> Vec<(ConversationId, bool)> {
        self.snapshot.with(|s| {
            let language = crate::i18n::language();
            let mut rows: Vec<(String, ConversationId, bool, u32)> = s
                .friends
                .iter()
                .filter(|f| f.relationship == Relationship::Friend)
                .map(|f| {
                    (
                        thiscord_frontend::groups::sort_key(&f.person.display_name),
                        f.conversation_id,
                        false,
                        f.unread_count,
                    )
                })
                .chain(s.groups.iter().map(|g| {
                    let title = thiscord_frontend::groups::title(g, me, language);
                    (
                        thiscord_frontend::groups::sort_key(&title),
                        g.conversation_id,
                        true,
                        g.unread_count,
                    )
                }))
                .collect();
            rows.sort();
            let by_title: Vec<_> = rows.iter().map(|row| row.1).collect();
            let ordered = super::recall::conversation_order(me, &by_title);
            let row = |id: &ConversationId| rows.iter().find(|row| row.1 == *id);
            thiscord_frontend::recall::unread_first(&ordered, |id| {
                row(id).is_some_and(|row| row.3 > 0) && !muted(*id)
            })
            .into_iter()
            .filter_map(|id| row(&id).map(|row| (id, row.2)))
            .collect()
        })
    }
}

/// The conversation list in display order; muted conversations do not float.
fn conversation_list(
    ui: Ui,
    me: Option<thiscord_shared::AccountId>,
) -> Vec<(ConversationId, bool)> {
    ui.friends.conversations(me, |conversation_id| {
        super::notifications::muted(
            ui,
            thiscord_shared::notifications::Target::Conversation { conversation_id },
        )
    })
}

pub(super) fn count_text(count: u32) -> String {
    if count > 99 {
        "99+".into()
    } else {
        count.to_string()
    }
}

#[component]
pub(super) fn CountBubble(count: Signal<u32>, label: &'static str) -> impl IntoView {
    view! {
        <Show when=move ||{count.get()>0}>
            <span class="count-bubble"
                aria-label=move ||format!("{} {}", count_text(count.get()), crate::i18n::t(label))>
                {move ||count_text(count.get())}
            </span>
        </Show>
    }
}
pub(super) async fn request(ui: Ui, command: &Request) -> Result<Response, String> {
    // Writing in a conversation makes it more popular (docs/navigation.md).
    if let Request::Send {
        conversation_id, ..
    } = command
    {
        super::recall::used_conversation(ui, *conversation_id);
    }
    let token = ui.token.get_untracked();
    let response = account_client::api_request(FRIENDS_PATH, command, token.as_deref()).await;
    if token != ui.token.get_untracked() {
        return Err("Session changed".into());
    }
    response
}
/// Ends a friendship; the error is also reported in the status bar.
pub(super) async fn remove(ui: Ui, account_id: thiscord_shared::AccountId) -> Result<(), String> {
    match request(ui, &Request::Remove { account_id }).await {
        Ok(_) => Ok(()),
        Err(error) => {
            ui.status.set(error.clone());
            Err(error)
        }
    }
}
pub(super) fn action(ui: Ui, command: Request) {
    // The call joins after the server replies; prime its join sound in this click.
    if matches!(
        command,
        Request::StartCall { .. } | Request::AcceptCall { .. }
    ) {
        super::notifications::prime_sound();
    }
    // Answering or declining from anywhere stops this device's ring at once,
    // before the server confirms the call left the ringing state.
    if let Request::AcceptCall { call_id } | Request::EndCall { call_id } = command {
        super::notifications::silence(ui, call_id);
    }
    leptos::task::spawn_local(async move {
        match request(ui, &command).await {
            Ok(Response::Call { call }) => {
                leave_other(ui, call.id);
                ui.friends.intent.set(Some(call.id));
                ui.friends.intent_at.set(js_sys::Date::now());
                ui.friends.selected.set(Some(call.conversation_id));
            }
            // Starting or joining a group call joins it from this device.
            Ok(Response::GroupCall { call }) => {
                leave_other(ui, call.id);
                ui.friends.joined.set(None);
                ui.friends.intent.set(Some(call.id));
                ui.friends.intent_at.set(js_sys::Date::now());
                join_room(ui, call.id, call.conversation_id);
            }
            Ok(_) => {}
            Err(error) => ui.status.set(error),
        }
    });
}
/// Moving to another private call ends this device's part in the previous one.
fn leave_other(ui: Ui, next: CallId) {
    if ui
        .friends
        .intent
        .get_untracked()
        .is_some_and(|id| id != next)
    {
        end_call(ui);
    }
}
pub(super) fn end_call(ui: Ui) {
    if let Some(id) = ui.friends.intent.get_untracked() {
        ui.friends.intent.set(None);
        ui.friends.joined.set(None);
        action(ui, Request::EndCall { call_id: id });
    }
}
pub(super) fn open(ui: Ui, id: ConversationId) {
    ui.friends.before.set(None);
    ui.friends.selected.set(Some(id));
    ui.mobile_content.set(true);
    super::servers::home(ui);
}
fn available(ui: Ui) -> bool {
    super::audio::voice_available(ui)
}

#[component]
pub(super) fn Host(ui: Ui) -> impl IntoView {
    let abort = StoredValue::new(None::<AbortHandle>);
    on_cleanup(move || {
        if let Some(a) = abort.get_value() {
            a.abort();
        }
    });
    // The writer sleeps until something it sends, or window focus, changes.
    let wake = StoredValue::new_local(Wake::default());
    Effect::new(move |_| {
        track_selection(ui);
        ui.friends.typing_at.track();
        ui.activity.track();
        wake.with_value(Wake::notify);
    });
    on_attention(move || wake.with_value(Wake::notify));
    Effect::new(move |_| {
        let token = ui.token.get();
        if let Some(a) = abort.get_value() {
            a.abort();
        }
        ui.friends.recent.update_value(Recent::clear);
        ui.friends.snapshot.set(Default::default());
        ui.friends.history.set(None);
        ui.friends.before.set(None);
        ui.friends.typing_at.set(0.0);
        ui.friends.report_target.set(None);
        ui.friends.selected.set(None);
        ui.friends.connected.set(false);
        ui.friends.intent.set(None);
        ui.friends.joined.set(None);
        ui.friends.picker.set(None);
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
                    loop {
                        let started = js_sys::Date::now();
                        let _ = connected(ui, &token, &wake).await;
                        ui.friends.connected.set(false);
                        ui.friends.typing_at.set(0.0);
                        ui.friends.snapshot.update(|s| {
                            s.typing.clear();
                            for f in &mut s.friends {
                                f.online = false;
                            }
                        });
                        if js_sys::Date::now() - started > 10000.0 {
                            delay = 1000;
                        }
                        gloo_timers::future::TimeoutFuture::new(
                            delay + (js_sys::Math::random() * 500.0) as u32,
                        )
                        .await;
                        delay = (delay * 2).min(30000);
                    }
                },
                registration,
            )
            .await;
        });
    });
    view! {<super::safety::ReportHost ui/><super::groups::PickerHost ui/><div class="fixed right-6 top-14 z-40 max-w-sm space-y-2" aria-live="polite">
        <For each=move ||{
            let voice_channel = ui.voice.get().channel_id;
            let account = ui.account.get().map(|a|a.id);
            ui.friends.snapshot.with(|s| s.calls.iter().filter(|c| {
                // The bottom-left voice dock already owns controls for the joined call.
                Some(c.voice_channel()) != voice_channel
                    && (c.state != CallState::Ringing || account == Some(c.caller))
            }).cloned().collect::<Vec<_>>())
        } key=|c|c.id children=move |initial| {
            let id=initial.id;
            let call=Memo::new(move |_|ui.friends.snapshot.with(|s|s.calls.iter().find(|c|c.id==id).cloned()).unwrap_or_else(||initial.clone()));
            let label=move ||{let conversation=call.with(|c|c.conversation_id);ui.friends.by_id.with(|m|m.get(&conversation).map(|f|f.person.display_name.clone())).unwrap_or_else(||crate::i18n::t("Friend").into())};
            let incoming=move ||call.get().state==CallState::Ringing && ui.account.get().is_some_and(|a|a.id==call.get().callee);
            view! {<section class="rounded-xl border border-white/15 bg-surface p-4 shadow-2xl">
                <button class="font-semibold hover:underline" on:click=move |_|open(ui,call.get_untracked().conversation_id)>{label}</button>
                <p class="mb-3 text-sm text-white/60">{move ||if incoming(){crate::i18n::t("Incoming voice call")}else if call.get().state==CallState::Ringing{crate::i18n::t("Calling…")}else{crate::i18n::t("Voice call")}}</p>
                <div class="flex flex-wrap gap-2">
                    <Show when=incoming><button class="rounded-lg bg-emerald-600 px-4 py-2 disabled:opacity-50" disabled=move ||!available(ui) || ui.voice_joining.get() on:click=move |_|action(ui,Request::AcceptCall {call_id:id})>{move || crate::i18n::t("Accept")}</button></Show>
                    <Show when=move ||call.get().state==CallState::Active && ui.voice.get().channel_id!=Some(call.get().voice_channel())><button class="rounded-lg bg-brand px-4 py-2 disabled:opacity-50" disabled=move ||!available(ui) || ui.voice_joining.get() on:click=move |_| {ui.friends.joined.set(None);ui.friends.intent.set(Some(id));ui.friends.intent_at.set(js_sys::Date::now());join_call(ui,call.get_untracked());}>{move || crate::i18n::t("Join call")}</button></Show>
                    <button class="rounded-lg bg-red-500/20 px-4 py-2 text-red-200" on:click=move |_| {
                        action(ui,Request::EndCall {call_id:id});
                        if ui.friends.intent.get_untracked()==Some(id) {ui.friends.intent.set(None);ui.friends.joined.set(None);super::audio::leave(ui);}
                    }>{move ||if incoming(){crate::i18n::t("Decline")}else{crate::i18n::t("End call")}}</button>
                </div>
                <Show when=move ||!available(ui)><p class="mt-2 text-xs text-white/60">{move || crate::i18n::t("Open the desktop app to use voice.")}</p></Show>
            </section>}
        }/>
    </div>}
}
/// A friend's live activity, otherwise their custom status.
fn status_line(friend: &Friend) -> Option<String> {
    friend
        .activity
        .as_ref()
        .map(super::activity::label)
        .or_else(|| {
            friend
                .person
                .custom_status
                .as_ref()
                .map(thiscord_frontend::member_list::status_text)
        })
}
fn join_call(ui: Ui, call: Call) {
    join_room(ui, call.id, call.conversation_id);
}
/// Joins a 1:1 or group call room (equal scope/room UUIDs from the call ID).
fn join_room(ui: Ui, id: CallId, conversation: ConversationId) {
    if ui.friends.joined.get_untracked() == Some(id) || ui.voice_joining.get_untracked() {
        return;
    }
    ui.friends.joined.set(Some(id));
    let group = untrack(|| ui.friends.group(conversation)).is_some();
    let name = untrack(|| ui.friends.title(conversation, super::groups::me(ui)))
        .unwrap_or_else(|| crate::i18n::t("Friend").into());
    super::audio::join_location(
        ui,
        super::audio::VoiceLocation {
            guild_id: thiscord_shared::GuildId::from_uuid(id.as_uuid()),
            channel_id: thiscord_shared::ChannelId::from_uuid(id.as_uuid()),
            guild_name: crate::i18n::t(if group { "Group call" } else { "Private call" }).into(),
            channel_name: name,
            // Levels follow the conversation; each call has a new ID.
            volume_scope: Some(thiscord_shared::GuildId::from_uuid(conversation.as_uuid())),
        },
    );
}
/// How long one keystroke counts as typing.
const TYPING_LASTS_MS: f64 = 2500.0;

/// The conversation and history page this socket should follow (tracked).
fn track_selection(
    ui: Ui,
) -> (
    Option<ConversationId>,
    Option<thiscord_shared::pagination::PageCursor>,
) {
    let home = ui.server.with(Option::is_none);
    let selected = ui.friends.selected.get().filter(|_| home);
    (selected, ui.friends.before.get())
}
/// Applies a new snapshot: closes what is no longer accessible and shows the rest.
fn show(ui: Ui, mut snapshot: Snapshot) {
    let state = ui.friends;
    state.connected.set(true);
    // A late selection response must never appear in another DM.
    if snapshot.conversation_id != state.selected.get_untracked() {
        snapshot.history = None;
    }
    let listed = |id: ConversationId| {
        snapshot
            .friends
            .iter()
            .any(|f| f.conversation_id == id && f.relationship == Relationship::Friend)
            || snapshot.groups.iter().any(|g| g.conversation_id == id)
    };
    state
        .recent
        .update_value(|recent| recent.retain(|id| listed(*id)));
    if state
        .selected
        .get_untracked()
        .is_some_and(|id| !listed(id) && !state.fresh(id))
    {
        state.selected.set(None);
    }
    let mut unconfirmed = false;
    if let Some(id) = state.reading.get_value() {
        let friends = snapshot.friends.iter_mut();
        let groups = snapshot.groups.iter_mut();
        for count in friends
            .filter(|f| f.conversation_id == id)
            .map(|f| &mut f.unread_count)
            .chain(
                groups
                    .filter(|g| g.conversation_id == id)
                    .map(|g| &mut g.unread_count),
            )
        {
            unconfirmed = *count > 0;
            *count = 0;
        }
    }
    state.unconfirmed.set_value(unconfirmed);
    // The account's own status, set on this or another device.
    super::status::apply(ui, snapshot.own_status.clone());
    let page = snapshot
        .history
        .take()
        .zip(snapshot.conversation_id)
        .map(|(history, id)| (id, snapshot.before.clone(), history));
    // Most changes concern only one of the two, and servers without
    // `CHANGES_QUERY` repeat unchanged snapshots.
    super::wake::set_changed(state.snapshot, snapshot);
    super::wake::set_changed(state.history, page);
    follow_call(ui);
}
/// Joins the call this device started or accepted once the server lists it, and
/// leaves it once it is gone. Also runs with heartbeats, for calls never listed.
fn follow_call(ui: Ui) {
    let state = ui.friends;
    let Some(intent) = state.intent.get_untracked() else {
        return;
    };
    let (call, group_call) = state.snapshot.with_untracked(|s| {
        (
            s.calls.iter().find(|c| c.id == intent).cloned(),
            // A group call this device joined stays live while listed.
            s.group_calls
                .iter()
                .find(|c| c.id == intent)
                .map(|c| (c.id, c.conversation_id)),
        )
    });
    if let Some(call) = call {
        if call.state == CallState::Active {
            join_call(ui, call);
        }
    } else if let Some((id, conversation)) = group_call {
        join_room(ui, id, conversation);
    } else if js_sys::Date::now() - state.intent_at.get_untracked() > 5000.0 {
        let joined = state.joined.get_untracked();
        state.intent.set(None);
        state.joined.set(None);
        if joined.is_some_and(|id| {
            ui.voice
                .get_untracked()
                .channel_id
                .is_some_and(|c| c.as_uuid() == id.as_uuid())
        }) {
            super::audio::leave(ui);
        }
    }
}
async fn connected(ui: Ui, token: &str, wake: &Wake) -> Result<(), ()> {
    let base = account_client::socket_base();
    // Older servers ignore the queries and keep sending whole snapshots.
    let (mut sink, mut stream) = WebSocket::open(&format!(
        "{base}{FRIENDS_SOCKET_PATH}?{RETAINED_HISTORY_QUERY}&{CHANGES_QUERY}&{COMPRESSED_QUERY}"
    ))
    .map_err(|_| ())?
    .split();
    // History last received on this socket. The server omits an unchanged history
    // only after delivering it on the same socket for the same selection and page.
    let mut received: thiscord_frontend::direct_history::Received = None;
    // The last snapshot exactly as the server sent it, which changes apply to.
    let mut held = None::<Snapshot>;
    // Set by the reader: older servers close sockets sending unknown events.
    let accepts_activity = std::rc::Rc::new(std::cell::Cell::new(false));
    sink.send(Message::Text(
        serde_json::to_string(&ClientFrame {
            version: VERSION,
            event: ClientEvent::Connect {
                token: token.into(),
            },
        })
        .map_err(|_| ())?,
    ))
    .await
    .map_err(|_| ())?;
    let reader = async {
        loop {
            let incoming = select(
                Box::pin(stream.next()),
                Box::pin(gloo_timers::future::TimeoutFuture::new(25000)),
            )
            .await;
            let Either::Left((Some(Ok(message)), _)) = incoming else {
                return Err(());
            };
            let frame: ServerFrame = super::frames::read(message).ok_or(())?;
            if frame.version != VERSION {
                return Err(());
            }
            match frame.event {
                ServerEvent::Snapshot { snapshot } => {
                    let mut snapshot = *snapshot;
                    if accepts_activity.replace(snapshot.accepts_activity)
                        != snapshot.accepts_activity
                    {
                        wake.notify();
                    }
                    thiscord_frontend::direct_history::retain(&mut snapshot, &mut received);
                    held = Some(snapshot.clone());
                    show(ui, snapshot);
                }
                ServerEvent::Changes { changes } => {
                    let held = held.as_mut().ok_or(())?;
                    held.apply(*changes);
                    show(ui, held.clone());
                }
                ServerEvent::Pong {} => follow_call(ui),
                _ => return Err(()),
            }
        }
    };
    let writer = async {
        // What this socket last shared; a new socket starts with nothing.
        let mut shared_activity = None;
        let mut outbox = FriendsOutbox::new(now(), (None, None));
        loop {
            let wanted = untrack(|| track_selection(ui));
            let typing_left = if wanted.0.is_some()
                && !document().hidden()
                && document().has_focus().unwrap_or(false)
            {
                TYPING_LASTS_MS - (js_sys::Date::now() - ui.friends.typing_at.get_untracked())
            } else {
                0.0
            };
            let activity = accepts_activity.get()
                && ui
                    .activity
                    .with_untracked(|s| s.activity != shared_activity);
            let frame = match outbox.next(now(), wanted.clone(), typing_left, activity) {
                Step::Send(frame) => frame,
                Step::Wait(ms) => {
                    wake.wait(ms).await;
                    continue;
                }
            };
            let event = match frame {
                FriendsFrame::Select => ClientEvent::Select {
                    conversation_id: wanted.0,
                    before: wanted.1,
                },
                FriendsFrame::Typing(active) => ClientEvent::Typing { active },
                FriendsFrame::Activity => {
                    shared_activity = ui.activity.with_untracked(|s| s.activity.clone());
                    ClientEvent::Activity {
                        activity: shared_activity.clone(),
                    }
                }
                FriendsFrame::Ping => ClientEvent::Ping {},
            };
            sink.send(Message::Text(
                serde_json::to_string(&ClientFrame {
                    version: VERSION,
                    event,
                })
                .map_err(|_| ())?,
            ))
            .await
            .map_err(|_| ())?;
        }
    };
    match select(Box::pin(reader), Box::pin(writer)).await {
        Either::Left((r, _)) | Either::Right((r, _)) => r,
    }
}

#[component]
pub(super) fn Home(ui: Ui) -> impl IntoView {
    let filter = RwSignal::new("online");
    // Friends and groups in one list: unread first, then by use (docs/navigation.md).
    let conversations = Memo::new(move |_| {
        let me = ui.account.with(|a| a.as_ref().map(|a| a.id));
        conversation_list(ui, me)
    });
    let roving = super::keyboard::Roving::new(
        move || conversations.with(|c| c.iter().map(|(id, _)| *id).collect()),
        move || ui.friends.selected.get(),
    );
    view! {<section class="flex h-full min-h-0 pb-[var(--dock-height)] lg:pb-0">
            <nav class="dm-sidebar hidden w-[var(--sidebar-width)] shrink-0 flex-col bg-sidebar lg:flex" aria-label=move || crate::i18n::t("Direct messages")
                data-rove-list on:keydown=move |e| super::keyboard::rove(&e)>
                <div class="pane-header"><h2 class="pane-title flex-1">{move || crate::i18n::t("Home")}</h2></div>
                <div class="relative min-h-0 flex-1 overflow-y-auto px-3 pb-[var(--dock-height)] pt-3">
                <button class="channel-item gap-3" class:channel-selected=move ||ui.friends.selected.get().is_none() aria-current=move ||ui.friends.selected.get().is_none().then_some("page") on:click=move |_|ui.friends.selected.set(None)><span class="channel-glyph"><Icon kind=Glyph::Friends/></span><span class="min-w-0 flex-1 truncate">{move || crate::i18n::t("Friends")}</span><CountBubble count=Signal::derive(move ||ui.friends.pending_count()) label="incoming requests"/></button>
                <h3 class="sidebar-section-title flex items-center gap-2 px-2 pb-1.5 pt-4"><span class="min-w-0 flex-1 truncate">{move || crate::i18n::t("Direct messages")}</span><CountBubble count=Signal::derive(move ||ui.friends.unread_count()) label="unread messages"/>
                    <button type="button" class="sidebar-section-action" aria-label=move || crate::i18n::t("New group") data-tip=move || crate::i18n::t("New group") disabled=move ||!ui.friends.connected.get() on:click=move |_|super::groups::open_picker(ui,super::groups::Picker::Create {preselected:vec![]})><Icon kind=Glyph::Plus/></button></h3>
                <Show when=move ||ui.friends.connected.get() && conversations.with(Vec::is_empty)>
                    <p class="px-2 py-3 text-xs text-muted">{move || crate::i18n::t("Conversations with friends and groups appear here.")}</p>
                </Show>
                <For each=move ||conversations.get() key=|(id,group)|(*id,*group) children=move |(id,group)| {
                    if group { return view!{<super::groups::SidebarRow ui id roving/>}.into_any(); }
                    let Some(initial)=ui.friends.friend(id) else { return ().into_any(); };
                    let friend=Memo::new(move |_|ui.friends.friend(id).unwrap_or_else(||initial.clone()));
                    view!{<button data-rove tabindex=roving.tabindex(id) on:focus=move |_|roving.focus(id) aria-current=move ||(ui.friends.selected.get()==Some(id)).then_some("page") aria-haspopup="menu" data-context-conversation=id.to_string() class="channel-item mb-0.5 gap-3 py-1.5" class:channel-selected=move ||ui.friends.selected.get()==Some(id) on:click=move |_|open(ui,id)><span class="sr-only">{move ||if friend.get().online{crate::i18n::t("Online")}else{crate::i18n::t("Offline")}}</span><span class="relative shrink-0"><crate::avatar::Avatar class="size-8 text-xs" name=Signal::derive(move ||friend.get().person.display_name) avatar_id=Signal::derive(move ||friend.get().person.avatar_id)/><span class="presence-dot" class:online=move ||friend.get().online></span></span><span class="min-w-0 flex-1 truncate">{move ||friend.get().person.display_name}</span><Show when=move ||super::notifications::muted(ui,thiscord_shared::notifications::Target::Conversation {conversation_id:id})><span role="img" aria-label=move || crate::i18n::t("Notifications muted")><Icon kind=Glyph::BellOff/></span></Show><CountBubble count=Signal::derive(move ||friend.get().unread_count) label="unread messages"/></button>}.into_any()
                }/>
                </div>
            </nav>
        <div class="flex min-h-0 min-w-0 flex-1 flex-col">
            <Show when=move ||ui.friends.selected.get().is_none()>
            <header class="pane-header friends-home-header flex-wrap gap-x-4 gap-y-2">
            <button class="pane-title flex items-center gap-2" on:click=move |_|ui.friends.selected.set(None)><span class="text-muted"><Icon kind=Glyph::Friends/></span>{move || crate::i18n::t("Friends")}</button>
            <span class="hidden h-6 w-px bg-white/10 md:block" aria-hidden="true"></span>
            <nav class="segmented" aria-label=move || crate::i18n::t("Friend filters")>
                {[("online","Online"),("all","All"),("pending","Requests"),("messages","Messages")].into_iter().map(|(value,label)|view!{<button class="segmented-item" aria-pressed=move ||(filter.get()==value && ui.friends.selected.get().is_none()).to_string() on:click=move |_|{filter.set(value);ui.friends.selected.set(None);}>{move || crate::i18n::t(label)}
                    <CountBubble count=Signal::derive(move ||match value {"pending"=>ui.friends.pending_count(),"messages"=>ui.friends.unread_count(),_=>0}) label=if value=="pending" {"incoming requests"}else{"unread messages"}/>
                </button>}).collect_view()}
            </nav>
            <div class="ml-auto flex items-center gap-2 py-2"><button type="button" class="btn btn-secondary min-h-9 px-3.5" aria-label=move || crate::i18n::t("New group") disabled=move ||!ui.friends.connected.get() on:click=move |_|super::groups::open_picker(ui,super::groups::Picker::Create {preselected:vec![]})><Icon kind=Glyph::Users/><span class="add-friend-label">{move || crate::i18n::t("New group")}</span></button><AddFriend ui=ui/></div>
            </header>
            </Show>
            <div class="min-h-0 flex-1">
                <Show when=move ||ui.friends.selected.get().is_some() fallback=move ||view!{<FriendList ui=ui filter=filter/>}>
                    <For each=move ||{ui.friends.selected.get().into_iter().collect::<Vec<_>>()} key=|id|*id children=move |id|view!{<Conversation ui=ui id=id/>}/>
                </Show>
            </div>
        </div>
    </section>}
}
#[component]
fn FriendList(ui: Ui, filter: RwSignal<&'static str>) -> impl IntoView {
    let friends = Memo::new(move |_| {
        let filter = filter.get();
        let mut friends = ui.friends.snapshot.with(|s| {
            s.friends
                .iter()
                .filter(|f| match filter {
                    "online" => f.relationship == Relationship::Friend && f.online,
                    "all" | "messages" => f.relationship == Relationship::Friend,
                    _ => f.relationship != Relationship::Friend,
                })
                .cloned()
                .collect::<Vec<_>>()
        });
        // Messages is the phone DM list: the same order as the sidebar's.
        if filter == "messages" {
            let me = ui.account.with(|a| a.as_ref().map(|a| a.id));
            let order = conversation_list(ui, me);
            friends.sort_by_key(|f| order.iter().position(|(id, _)| *id == f.conversation_id));
        }
        friends
    });
    let calling = Memo::new(move |_| ui.friends.has_calls());
    let menu_open = RwSignal::new(None::<thiscord_shared::ids::ConversationId>);
    let trigger = move |id: thiscord_shared::ids::ConversationId| {
        document()
            .query_selector(&format!("[data-row-menu='{id}'] > button"))
            .ok()
            .flatten()
            .and_then(|b| b.dyn_into::<web_sys::HtmlElement>().ok())
    };
    let outside = window_event_listener(leptos::ev::pointerdown, move |e| {
        let inside = e
            .target()
            .and_then(|t| t.dyn_into::<web_sys::Element>().ok())
            .is_some_and(|t| t.closest(".row-menu").ok().flatten().is_some());
        if !inside && menu_open.get_untracked().is_some() {
            menu_open.set(None);
        }
    });
    let escape = window_event_listener(leptos::ev::keydown, move |e| {
        if e.key() == "Escape"
            && let Some(id) = menu_open.get_untracked()
        {
            e.prevent_default();
            menu_open.set(None);
            if let Some(button) = trigger(id) {
                let _ = button.focus();
            }
        }
    });
    on_cleanup(move || {
        outside.remove();
        escape.remove();
    });
    // Opening a menu moves focus to its first item.
    Effect::new(move |_| {
        if let Some(id) = menu_open.get() {
            leptos::task::spawn_local(async move {
                leptos::task::tick().await;
                if let Some(item) = document()
                    .query_selector(&format!("[data-row-menu='{id}'] [role=menuitem]"))
                    .ok()
                    .flatten()
                    .and_then(|b| b.dyn_into::<web_sys::HtmlElement>().ok())
                {
                    let _ = item.focus();
                }
            });
        }
    });
    let has_friends = Memo::new(move |_| {
        ui.friends.snapshot.with(|s| {
            s.friends
                .iter()
                .any(|f| f.relationship == Relationship::Friend)
        })
    });
    let groups = Memo::new(move |_| {
        if filter.get() != "messages" {
            return vec![];
        }
        let me = ui.account.with(|a| a.as_ref().map(|a| a.id));
        conversation_list(ui, me)
            .into_iter()
            .filter(|(_, group)| *group)
            .map(|(id, _)| id)
            .collect::<Vec<_>>()
    });
    let invited = Memo::new(move |_| {
        filter.get() == "pending"
            && ui
                .friends
                .snapshot
                .with(|s| !s.guild_invitations.is_empty())
    });
    view! {<div class="friend-list relative h-full overflow-y-auto p-6" data-rove-list on:keydown=move |e| super::keyboard::rove(&e)>
        <Show when=move ||filter.get()=="pending"><super::invites::PendingServers ui=ui/></Show>
        <Show when=move ||!groups.with(Vec::is_empty)>
            <p class="sidebar-section-title mb-3">{move ||format!("{} — {}",crate::i18n::t("Groups"),groups.with(Vec::len))}</p>
            <For each=move ||groups.get() key=|id|*id children=move |id|view!{<super::groups::ListRow ui id/>}/>
            <div class="mb-6"></div>
        </Show>
        <Show when=move ||!friends.get().is_empty()><p class="sidebar-section-title mb-3">{move ||format!("{} — {}",if filter.get()=="pending"{crate::i18n::t("Requests")}else if filter.get()=="online"{crate::i18n::t("Online friends")}else if filter.get()=="messages"{crate::i18n::t("Direct messages")}else{crate::i18n::t("All friends")},friends.get().len())}</p></Show>
        <Show when=move ||!ui.friends.connected.get()><p role="status" class="mb-4 text-sm text-amber-200">{move || crate::i18n::t("Connecting to friends…")}</p></Show>
        <Show when=move ||friends.get().is_empty() && !invited.get()><div class="empty-state min-h-72"><span class="empty-state-icon"><Icon kind=Glyph::Friends/></span><h2 class="empty-state-title">{move ||if filter.get()=="pending"{crate::i18n::t("No pending requests")}else if filter.get()=="online"{crate::i18n::t("No friends online right now")}else{crate::i18n::t("Make yourself at home")}}</h2><p class="max-w-sm">{move ||if filter.get()=="pending"{crate::i18n::t("Friend requests you send or receive and server invitations you receive will appear here.")}else if filter.get()=="online"{crate::i18n::t("When your friends come online, they’ll show up here.")}else{crate::i18n::t("Use Add friend to find someone by display name or username. Your conversations will appear here.")}}</p>
            <Show when=move ||filter.get()=="online" && has_friends.get() fallback=move ||view!{
                <button type="button" class="btn btn-secondary mt-2" on:click=move |_|{if let Some(button)=document().query_selector("[data-add-friend]").ok().flatten().and_then(|b|b.dyn_into::<web_sys::HtmlElement>().ok()){button.click();}}><Icon kind=Glyph::Plus/>{move || crate::i18n::t("Add friend")}</button>
            }><button type="button" class="btn btn-secondary mt-2" on:click=move |_|filter.set("all")><Icon kind=Glyph::Friends/>{move || crate::i18n::t("Show all friends")}</button></Show></div></Show>
        <For each=move ||friends.get() key=|f|f.conversation_id children=move |initial| {
            let id=initial.conversation_id;let person=initial.person.id;
            let f=Memo::new(move |_|ui.friends.friend(id).unwrap_or_else(||initial.clone()));
            view!{<div data-rove data-context-conversation=id.to_string() tabindex="0" aria-haspopup="menu" aria-label=move ||f.get().person.display_name class="friend-row">
                <crate::avatar::Avatar class="size-10 text-sm" name=Signal::derive(move ||f.get().person.display_name) avatar_id=Signal::derive(move ||f.get().person.avatar_id)/>
                <div class="friend-row-name min-w-0 flex-1"><p class="truncate font-semibold">{move ||f.get().person.display_name}</p><p class="truncate text-xs text-white/60">{move ||format!("@{} · ",f.get().person.username)}{move ||match f.get().relationship {Relationship::Incoming=>crate::i18n::t("Incoming request"),Relationship::Outgoing=>crate::i18n::t("Request sent"),Relationship::Friend if f.get().online=>crate::i18n::t("Online"),Relationship::Friend=>crate::i18n::t("Offline")}}{move ||status_line(&f.get()).map(|s|format!(" · {s}"))}</p></div>
                <Show when=move ||f.get().relationship==Relationship::Friend>
                    <CountBubble count=Signal::derive(move ||f.get().unread_count) label="unread messages"/>
                    <button class="icon-button" aria-label=move || crate::i18n::t("Message friend") data-tip=move || crate::i18n::t("Message") on:click=move |_|open(ui,id)><Icon kind=Glyph::Message/></button>
                    <button class="icon-button friend-call disabled:opacity-40" aria-label=move || crate::i18n::t("Call friend") data-tip=move || crate::i18n::t("Voice call (desktop)") disabled=move ||!available(ui) || !ui.friends.connected.get() || calling.get() on:click=move |_|action(ui,Request::StartCall {conversation_id:id})><Icon kind=Glyph::Phone/></button>
                </Show>
                <Show when=move ||f.get().relationship==Relationship::Incoming><button class="btn btn-primary min-h-9 px-3.5" on:click=move |_|action(ui,Request::Accept {account_id:person})>{move || crate::i18n::t("Accept")}</button></Show>
                <div class="row-menu" data-row-menu=id.to_string()>
                <button type="button" class="icon-button" aria-haspopup="menu" aria-expanded=move ||(menu_open.get()==Some(id)).to_string()
                    aria-label=move || crate::i18n::t("More options") data-tip=move || crate::i18n::t("More options")
                    on:click=move |_|menu_open.update(|open| *open = if *open==Some(id) {None} else {Some(id)})><Icon kind=Glyph::More/></button>
                <Show when=move ||menu_open.get()==Some(id)>
                    <div class="row-menu-scrim" aria-hidden="true" on:click=move |_|menu_open.set(None)></div>
                    <div class="row-menu-panel message-options" role="menu" aria-label=move ||f.get().person.display_name
                        on:keydown=move |e| super::keyboard::rove_items(&e, "[role=menuitem]") on:click=move |_|menu_open.set(None)>
                        <p class="context-heading" aria-hidden="true">{move ||f.get().person.display_name}</p>
                        <Show when=move ||f.get().relationship==Relationship::Friend && window().inner_width().ok().and_then(|w|w.as_f64()).is_some_and(|w|w<768.0)><button type="button" role="menuitem" class="context-item friend-call-item" disabled=move ||!available(ui) || !ui.friends.connected.get() || calling.get() on:click=move |_|action(ui,Request::StartCall {conversation_id:id})><Icon kind=Glyph::Phone/>{move ||crate::i18n::t("Voice call")}</button></Show>
                        <button type="button" role="menuitem" class="context-item" on:click=move |_|ui.friends.report_target.set(Some(thiscord_shared::safety::ReportTarget::User {account_id:person}))><Icon kind=Glyph::Flag/>{move ||crate::i18n::t("Report")}</button>
                        <button type="button" role="menuitem" class="context-item context-danger" on:click=move |_|super::safety::block(ui,person)><Icon kind=Glyph::Ban/>{move ||crate::i18n::t("Block")}</button>
                        <button type="button" role="menuitem" class="context-item context-danger" on:click=move |_|{
                    if f.get_untracked().relationship!=Relationship::Friend {action(ui,Request::Remove {account_id:person});return;}
                    super::dialog::confirm(ui,super::dialog::Confirmation::new(crate::i18n::t("Remove this friend?"),crate::i18n::t("Private messages and calls will be unavailable until you become friends again."),crate::i18n::t("Remove friend"),super::dialog::Action::new(move |_|remove(ui,person))).target(f.get_untracked().person.display_name));
                }><Icon kind=Glyph::UserMinus/>{move ||match f.get().relationship {Relationship::Incoming=>crate::i18n::t("Decline"),Relationship::Outgoing=>crate::i18n::t("Cancel"),Relationship::Friend=>crate::i18n::t("Remove")}}</button>
                    </div>
                </Show>
                </div>
            </div>}
        }/>
    </div>}
}
#[component]
fn AddFriend(ui: Ui) -> impl IntoView {
    let dialog = NodeRef::<leptos::html::Dialog>::new();
    let query = RwSignal::new(String::new());
    let people = RwSignal::new(Vec::<Person>::new());
    let busy = RwSignal::new(false);
    let error = RwSignal::new(String::new());
    let searched = RwSignal::new(false);
    let submit = move |ev: leptos::ev::SubmitEvent| {
        ev.prevent_default();
        if busy.get_untracked() {
            return;
        }
        busy.set(true);
        error.set(String::new());
        leptos::task::spawn_local(async move {
            let result = request(
                ui,
                &Request::Search {
                    query: query.get_untracked(),
                },
            )
            .await;
            if busy.is_disposed() {
                return;
            }
            busy.set(false);
            searched.set(true);
            match result {
                Ok(Response::People { people: found }) => people.set(found),
                Err(e) => {
                    people.set(vec![]);
                    error.set(e);
                }
                _ => {}
            }
        });
    };
    view! {<button class="btn btn-primary min-h-9 px-3.5" data-add-friend="" aria-label=move || crate::i18n::t("Add friend") on:click=move |_|{if let Some(d)=dialog.get(){super::dialog::open(&d);}}><Icon kind=Glyph::Plus/><span class="add-friend-label">{move || crate::i18n::t("Add friend")}</span></button>
        <dialog node_ref=dialog aria-labelledby="add-friend-title" class="app-dialog max-w-lg" on:click=move |ev|super::dialog::dismiss_outside(ev,dialog,false)>
            <header class="mb-4 flex items-start justify-between gap-4"><span class="dialog-mark"><Icon kind=Glyph::Friends/></span><h2 id="add-friend-title" class="dialog-title mr-auto self-center">{move || crate::i18n::t("Add friend")}</h2><button class="icon-button" aria-label=move || crate::i18n::t("Close add friend") on:click=move |_|if let Some(d)=dialog.get(){d.close();}><Icon kind=Glyph::Close/></button></header>
            <p class="dialog-description mb-5">{move || crate::i18n::t("Enter part of a display name or username (at least 2 characters) and send a friend request.")}</p>
            <form class="flex items-end gap-3" on:submit=submit><div class="min-w-0 flex-1"><Field label="Display name or username" value=query/></div><button class="btn btn-primary min-h-11" disabled=move ||busy.get()>{move ||if busy.get(){crate::i18n::t("Searching…")}else{crate::i18n::t("Search")}}</button></form>
            <p role="status" class="my-3 text-sm text-red-200">{move ||crate::i18n::message(error.get())}</p>
            <Show when=move ||searched.get() && people.get().is_empty() && error.get().is_empty()><p class="py-4 text-sm text-white/60">{move || crate::i18n::t("No matching people. Try part of their display name or username.")}</p></Show>
            <ul class="max-h-80 space-y-3 overflow-y-auto"><For each=move ||people.get() key=|p|p.id children=move |person| {
                let id=person.id;let sending=RwSignal::new(false);let sent=RwSignal::new(false);
                let relation=move ||ui.friends.snapshot.with(|s|s.friends.iter().find(|f|f.person.id==id).map(|f|f.relationship));
                view!{<li class="flex items-center gap-3 rounded-lg bg-white/5 p-3"><div class="min-w-0 flex-1"><p class="truncate font-semibold">{person.display_name}</p><p class="text-xs text-white/60">{format!("@{}",person.username)}</p></div><button class="rounded-lg bg-brand px-3 py-2 text-sm disabled:bg-white/10 disabled:text-white/60" disabled=move ||sending.get() || sent.get() || relation().is_some() || !ui.account.get().is_some_and(|a|a.email_verified) on:click=move |_|{
                    sending.set(true);leptos::task::spawn_local(async move{let result=request(ui,&Request::Add {account_id:id}).await;if sending.is_disposed(){return;}sending.set(false);match result {Ok(_)=>sent.set(true),Err(e)=>error.set(e)}});
                }>{move ||match relation(){Some(Relationship::Friend)=>crate::i18n::t("Friends"),Some(Relationship::Incoming)=>crate::i18n::t("Incoming request"),Some(Relationship::Outgoing)=>crate::i18n::t("Request sent"),None if sent.get()=>crate::i18n::t("Request sent"),None if sending.get()=>crate::i18n::t("Sending…"),None=>crate::i18n::t("Add friend")}}</button><super::safety::PersonActions ui account_id=id/></li>}
            }/></ul>
        </dialog>
    }
}

/// One open private conversation: the shared thread plus its bounded window.
#[derive(Clone, Copy)]
pub(super) struct Direct {
    pub(super) thread: Thread,
    pub(super) id: ConversationId,
    /// In order; notifies only when a message joins or leaves the window.
    pub(super) messages: RwSignal<Vec<DirectEntry>>,
    rows: RowWatch,
    /// Where the app left the list, to tell the browser's moves from the user's.
    left: Left,
    shown: NodeRef<leptos::html::Ol>,
    highlight: RwSignal<Option<MessageId>>,
    pending_jump: RwSignal<Option<MessageId>>,
    first_unread: RwSignal<Option<MessageId>>,
    /// Following the newest message.
    bottom: RwSignal<bool>,
    /// Showing an older page instead of the live window.
    past: RwSignal<bool>,
}
/// A shown private message and whether it shares the header of the one above it.
#[derive(Clone)]
pub(super) struct DirectEntry {
    pub(super) id: MessageId,
    message: ArcRwSignal<DirectMessage>,
    follows: ArcRwSignal<bool>,
}
impl DirectEntry {
    fn new(message: DirectMessage) -> Self {
        Self {
            id: message.id,
            message: ArcRwSignal::new(message),
            follows: ArcRwSignal::new(false),
        }
    }
}
impl std::ops::Deref for DirectEntry {
    type Target = ArcRwSignal<DirectMessage>;
    fn deref(&self) -> &Self::Target {
        &self.message
    }
}
/// Tells rows whose neighbour changed whether they still share its header.
fn regroup(rows: &[DirectEntry]) {
    // The author and time of the message above, unless that is a notice.
    let mut previous = None;
    for row in rows {
        let (author, at, system) =
            row.with_untracked(|m| (m.author_id, m.created_at, m.system.is_some()));
        let follows = previous.is_some_and(|(before, sent)| {
            thiscord_frontend::chat_history::groups_with(Some(before), sent, Some(author), at)
        });
        if row.follows.get_untracked() != follows {
            row.follows.set(follows);
        }
        previous = (!system).then_some((author, at));
    }
}
impl Direct {
    /// Back to the live window, following new messages.
    pub(super) fn latest(self) {
        if self.past.get_untracked() {
            self.pending_jump.set(None);
            self.highlight.set(None);
            self.past.set(false);
            self.thread.ui.friends.before.set(None);
        }
        self.bottom.set(true);
        self.scroll_to_bottom();
    }
    fn scroll_to_bottom(self) {
        let list = self.thread.list;
        request_animation_frame(move || {
            if let Some(node) = list.get_untracked() {
                self.to_newest(&node);
            }
        });
    }
    fn to_newest(self, list: &web_sys::Element) {
        if list.scroll_height() - list.client_height() - list.scroll_top() > 1 {
            list.set_scroll_top(list.scroll_height());
        }
        self.left.here(list, self.row_list());
    }
    fn row_list(self) -> Option<web_sys::Element> {
        self.shown.get_untracked().map(JsCast::unchecked_into)
    }
    fn following(self) -> bool {
        self.bottom.get_untracked() && !self.past.get_untracked()
    }
    /// The list or its rows have another size. Runs before that is painted.
    fn resized(self) {
        // Not a list the user left a little above its end, nor one that search hides.
        if self.following()
            && self.left.known()
            && let Some(node) = self.thread.list.get_untracked()
            && node.client_height() > 0
        {
            self.to_newest(&node);
        }
    }
    fn scrolled(self, list: &web_sys::HtmlDivElement) {
        self.rows.moved();
        match self.left.mover(list, self.following()) {
            Mover::App => {}
            // More may have been added since it moved the list.
            Mover::Browser => self.to_newest(list),
            Mover::User => {
                let below = list.scroll_height() - list.scroll_top() - list.client_height();
                if below <= 2 {
                    self.left.here(list, self.row_list());
                } else {
                    self.left.forget();
                }
                super::wake::set_changed(self.bottom, below < 80);
            }
        }
    }
    /// Makes the window show `messages`. Messages that stay keep their rows, and
    /// their revision when an answer that arrives late carries an older one.
    /// Returns whether anything changed.
    fn show(self, messages: Vec<DirectMessage>) -> bool {
        let mut edited = false;
        let rows = self.messages.with_untracked(|current| {
            let mut known: std::collections::HashMap<_, _> =
                current.iter().map(|row| (row.id, row)).collect();
            messages
                .into_iter()
                .map(|message| match known.remove(&message.id) {
                    Some(row) => {
                        if row.with_untracked(|old| {
                            thiscord_frontend::direct_history::replaces(&message, old)
                        }) {
                            row.set(message);
                            edited = true;
                        }
                        row.clone()
                    }
                    None => DirectEntry::new(message),
                })
                .collect::<Vec<_>>()
        });
        regroup(&rows);
        let same = self
            .messages
            .with_untracked(|current| current.iter().map(|r| r.id).eq(rows.iter().map(|r| r.id)));
        if !same {
            self.messages.set(rows);
        }
        edited || !same
    }
    /// A message the server confirmed; newer revisions win. A send also joins
    /// the window; an edit or deletion only updates a row that is shown.
    pub(super) fn merge(self, message: DirectMessage, sent: bool) {
        let client = message.client_id;
        if message.deleted {
            self.thread.forget_downloads(message.id);
        }
        let known = self.messages.with_untracked(|rows| {
            rows.iter().find(|row| row.id == message.id).map(|row| {
                if row.with_untracked(|old| {
                    thiscord_frontend::direct_history::replaces(&message, old)
                }) {
                    row.set(message.clone());
                }
            })
        });
        if known.is_none() && sent {
            self.messages.update(|rows| {
                rows.push(DirectEntry::new(message));
                rows.sort_by_key(|row| row.with_untracked(|m| (m.created_at, m.id)));
                regroup(rows);
            });
        }
        if sent {
            self.thread.pending.update(|p| p.retain(|p| p.id != client));
            if self.bottom.get_untracked() {
                self.scroll_to_bottom();
            }
        }
    }
}

#[component]
fn Conversation(ui: Ui, id: ConversationId) -> impl IntoView {
    let search = super::search::State::new(
        ui,
        thiscord_shared::search::Scope::Private {
            conversation_id: Some(id),
        },
    );
    let friend = Memo::new(move |_| ui.friends.friend(id));
    let group = Memo::new(move |_| ui.friends.group(id));
    let thread = Thread::new(
        ui,
        Target::Conversation(id),
        Signal::derive(move || {
            friend.with(|f| {
                f.as_ref()
                    .is_some_and(|f| f.relationship == Relationship::Friend)
            }) || group.with(Option::is_some)
        }),
        "",
    );
    let direct = Direct {
        thread,
        id,
        messages: RwSignal::new(vec![]),
        rows: RowWatch::new(thread.list),
        left: Left::new(thread.list),
        shown: NodeRef::new(),
        highlight: RwSignal::new(None),
        pending_jump: RwSignal::new(None),
        first_unread: RwSignal::new(None),
        bottom: RwSignal::new(true),
        past: RwSignal::new(false),
    };
    let Direct {
        messages,
        highlight,
        pending_jump,
        first_unread,
        bottom,
        past,
        ..
    } = direct;
    let room = Room::Direct(direct);
    let composer = Composer::new(thread);
    let saved_top = StoredValue::new(0);
    let older = RwSignal::new(None);
    // Unread count when the conversation opened, consumed by the first history.
    let unread_on_open = StoredValue::new(
        ui.friends
            .snapshot
            .with_untracked(|s| {
                s.friends
                    .iter()
                    .find(|f| f.conversation_id == id)
                    .map(|f| f.unread_count)
                    .or_else(|| {
                        s.groups
                            .iter()
                            .find(|g| g.conversation_id == id)
                            .map(|g| g.unread_count)
                    })
            })
            .unwrap_or(0),
    );
    let loading = RwSignal::new(false);
    // Whether a page was shown, so an empty list means an empty conversation.
    let loaded = RwSignal::new(false);
    // Going back shows the last visit's messages until the current ones arrive.
    if let Some(page) = ui
        .friends
        .recent
        .try_update_value(|recent| recent.take(&id))
        .flatten()
    {
        direct.show(page.messages);
        older.set(page.older);
        loaded.set(true);
        direct.scroll_to_bottom();
    }
    // A new session drops uploads, sends and previews; a friends-socket
    // reconnect, which rechecks private access, reloads previews.
    Effect::new(move |_| {
        ui.token.track();
        thread.access_generation.update(|g| *g += 1);
        thread.drop_attachments();
    });
    Effect::new(move |was: Option<bool>| {
        let connected = ui.friends.connected.get();
        if was == Some(false) && connected {
            thread.drop_attachments();
        }
        connected
    });
    let session = ui.token.get_untracked();
    on_cleanup(move || {
        ui.friends.typing_at.set(0.0);
        ui.friends.reading.set_value(None);
        // Only while still accessible, in the same session and at the live edge.
        let accessible =
            untrack(|| ui.friends.title(id, None)).is_some() && ui.token.get_untracked() == session;
        let messages = messages.with_untracked(|rows| {
            rows.iter()
                .map(|row| row.get_untracked())
                .collect::<Vec<_>>()
        });
        if accessible && !past.get_untracked() && !messages.is_empty() {
            let older = older.get_untracked();
            ui.friends
                .recent
                .update_value(|recent| recent.put(id, History { messages, older }));
        }
    });
    let list = thread.list;
    // Search hid the list, which forgets its position.
    Effect::new(move |was_searching: Option<bool>| {
        let searching = search.active.get();
        if !searching && was_searching == Some(true) {
            request_animation_frame(move || {
                if let Some(node) = list.get_untracked() {
                    node.set_scroll_top(saved_top.get_value());
                }
            });
        }
        searching
    });
    let acknowledged = StoredValue::new(None);
    let reading = StoredValue::new(false);
    let recheck = RwSignal::new(0_u32);
    let session = ui.token.get_untracked();
    let acknowledge = move || {
        let attentive = !search.active.get_untracked()
            && bottom.get_untracked()
            && !past.get_untracked()
            && ui.friends.connected.get_untracked()
            && ui.friends.selected.get_untracked() == Some(id)
            && ui.navigation.get_untracked().current().guild.is_none()
            && ui.page.get_untracked() == "servers"
            && ui.token.get_untracked() == session
            && !document().hidden()
            && document().has_focus().unwrap_or(false);
        ui.friends.reading.set_value(attentive.then_some(id));
        let unread = ui.friends.unconfirmed.get_value()
            || ui.friends.snapshot.with_untracked(|s| {
                s.friends
                    .iter()
                    .any(|f| f.conversation_id == id && f.unread_count > 0)
                    || s.groups
                        .iter()
                        .any(|g| g.conversation_id == id && g.unread_count > 0)
            });
        if !attentive || !unread || reading.try_get_value() != Some(false) {
            return;
        }
        let Some(through) = messages.with_untracked(|m| m.last().map(|m| m.id)) else {
            return;
        };
        if acknowledged.get_value() == Some(through) {
            return;
        }
        reading.set_value(true);
        leptos::task::spawn_local(async move {
            let result = request(
                ui,
                &Request::Read {
                    conversation_id: id,
                    through,
                },
            )
            .await;
            if reading.is_disposed() {
                return;
            }
            reading.set_value(false);
            if result.is_ok() {
                acknowledged.set_value(Some(through));
            }
            // A failed read is repeated; messages may also have arrived meanwhile.
            gloo_timers::future::TimeoutFuture::new(1000).await;
            if !reading.is_disposed() {
                recheck.update(|n| *n += 1);
            }
        });
    };
    // Whatever can make the newest message read: content, position, visibility.
    on_attention(acknowledge.clone());
    Effect::new(move |_| {
        search.active.track();
        bottom.track();
        past.track();
        messages.track();
        recheck.track();
        ui.friends.connected.track();
        ui.friends.snapshot.track();
        ui.friends.selected.track();
        ui.navigation.track();
        ui.page.track();
        acknowledge();
    });
    let first_rows = FirstRows::new(
        move || {
            let newest = bottom.get()
                && !past.get()
                && first_unread.get().is_none()
                && direct.pending_jump.get().is_none();
            (messages.with(|m| !m.is_empty()), newest)
        },
        move || {
            if bottom.get_untracked() {
                direct.scroll_to_bottom();
            }
        },
    );
    let pending_rows = NodeRef::<leptos::html::Ul>::new();
    Effect::new(move |_| {
        let nodes: [Option<web_sys::Element>; 3] = [
            list.get().map(|node| node.unchecked_into()),
            direct.shown.get().map(|node| node.unchecked_into()),
            pending_rows.get().map(|node| node.unchecked_into()),
        ];
        for node in nodes.into_iter().flatten() {
            super::chat::observe_size(&node, move || direct.resized());
        }
    });
    let is_group = move || group.with(Option::is_some);
    let group_title = move || {
        group.with(|g| {
            g.as_ref()
                .map(|g| super::groups::title(ui, g))
                .unwrap_or_default()
        })
    };
    // Message authors other than this account: the friend, or group members.
    let people = Memo::new(move |_| {
        let mut people = std::collections::HashMap::new();
        if let Some(f) = friend.get() {
            people.insert(f.person.id, (f.person.display_name, f.person.avatar_id));
        }
        if let Some(g) = group.get() {
            for m in &g.members {
                people.insert(
                    m.person.id,
                    (
                        thiscord_frontend::groups::name(m).to_owned(),
                        m.person.avatar_id,
                    ),
                );
            }
        }
        people
    });
    Effect::new(move |_| {
        let before = ui.friends.before.get();
        // Clone only this conversation's history, never the friends list.
        let history = ui.friends.history.with(|page| {
            page.as_ref()
                .filter(|(conversation, at, _)| *conversation == id && *at == before)
                .map(|(_, _, history)| history.clone())
        });
        if let Some(history) = history {
            loading.set(false);
            loaded.set(true);
            super::wake::set_changed(older, history.older);
            let mut remaining = unread_on_open.get_value();
            if remaining > 0 && !history.messages.is_empty() {
                // Same rule as the server count: the friend's undeleted messages.
                unread_on_open.set_value(0);
                let me = ui.account.with_untracked(|a| a.as_ref().map(|a| a.id));
                let mut first = None;
                for m in history.messages.iter().rev() {
                    if m.deleted || m.system.is_some() || Some(m.author_id) == me {
                        continue;
                    }
                    first = Some(m.id);
                    remaining -= 1;
                    if remaining == 0 {
                        break;
                    }
                }
                first_unread.set(first.filter(|_| remaining == 0));
            }
            // A send whose response was lost is confirmed by the snapshot.
            let delivered = |p: &thiscord_frontend::attachments::PendingSend| {
                history.messages.iter().any(|m| m.client_id == p.id)
            };
            if thread.pending.with_untracked(|p| p.iter().any(delivered)) {
                thread.pending.update(|p| p.retain(|p| !delivered(p)));
            }
            // The live window is a complete bounded snapshot, so reconnect
            // cannot leave a gap after more than one page of missed messages.
            for message in history.messages.iter().filter(|m| m.deleted) {
                thread.forget_downloads(message.id);
            }
            if direct.show(history.messages)
                && bottom.get_untracked()
                && !search.active.get_untracked()
            {
                direct.scroll_to_bottom();
            }
            if let Some(target) = pending_jump.get_untracked() {
                pending_jump.set(None);
                if messages.with_untracked(|rows| rows.iter().any(|m| m.id == target)) {
                    request_animation_frame(move || {
                        if let Some(list) = list.get_untracked()
                            && let Ok(Some(row)) =
                                list.query_selector(&format!("[data-message-id='{target}']"))
                        {
                            let top = f64::from(list.scroll_top())
                                + row.get_bounding_client_rect().top()
                                - list.get_bounding_client_rect().top()
                                - f64::from(list.client_height()) / 2.0;
                            list.set_scroll_top(top.max(0.0).round() as i32);
                        }
                    });
                } else {
                    thread.fail("That message is no longer available");
                }
            }
        }
    });
    let jump = Callback::new(move |hit: thiscord_shared::search::Hit| {
        let Some(before) =
            thiscord_frontend::direct_history::before_including(hit.created_at, hit.id)
        else {
            thread.fail("That message is no longer available");
            return;
        };
        bottom.set(false);
        past.set(true);
        highlight.set(Some(hit.id));
        pending_jump.set(Some(hit.id));
        messages.set(vec![]);
        older.set(None);
        loading.set(true);
        // Use the normal socket selection so edits/deletions keep updating this
        // exact bounded history page after the jump, including on reconnect.
        ui.friends.before.set(Some(before));
    });
    let typing = Signal::derive(move || {
        let typing = ui.friends.snapshot.with(|s| {
            if s.conversation_id == Some(id) {
                s.typing.clone()
            } else {
                vec![]
            }
        });
        if !ui.friends.connected.get() || typing.is_empty() {
            String::new()
        } else if is_group() {
            super::groups::typing(ui, id, &typing).unwrap_or_default()
        } else {
            crate::i18n::t("Typing…").to_owned()
        }
    });
    let live = Memo::new(move |_| super::groups::live_call(ui, id));
    let online = move || {
        group.with(|g| {
            g.as_ref()
                .map_or(0, |g| g.members.iter().filter(|m| m.online).count())
        })
    };
    view! {<div class="chat-layout"><section class="flex h-full min-h-0 min-w-0 flex-1 flex-col"
        on:dragover=move |ev: leptos::ev::DragEvent| composer.drag_over(&ev)
        on:drop=move |ev: leptos::ev::DragEvent| composer.drop_files(&ev)>
        <super::chat::DownloadHost thread/>
        <Show when=is_group>
        <header data-context-conversation=id.to_string() class="pane-header gap-3"><button class="icon-button lg:hidden" aria-label=move || crate::i18n::t("Back to friends") on:click=move |_|{ui.mobile_content.set(false);ui.friends.selected.set(None);}><Icon kind=Glyph::Back/></button>
            <super::groups::GroupAvatar ui group=group/>
            <div class="min-w-0 flex-1"><super::groups::Title ui id/><p class="truncate text-xs text-muted">{move ||thiscord_frontend::groups::member_count(group.with(|g|g.as_ref().map_or(0,|g|g.members.len())),crate::i18n::language())}" · "{move ||thiscord_frontend::localized_format!(crate::i18n::language(), "{} online", online())}</p></div>
            <StatusPill thread/>
            <button class="icon-button disabled:opacity-40" class:text-success=move ||live.with(Option::is_some) aria-label=move ||if live.with(Option::is_some){crate::i18n::t("Join group call")}else{crate::i18n::t("Start group call")} data-tip=move ||if live.with(Option::is_some){crate::i18n::t("Join call")}else{crate::i18n::t("Start group call")} disabled=move ||!available(ui) || !ui.friends.connected.get() || live.with(|c|c.as_ref().is_some_and(|c|ui.voice.with(|v|v.connected && v.channel_id==Some(c.voice_channel())))) on:click=move |_|super::groups::call(ui,id)><Icon kind=Glyph::Phone/></button>
            <button class="icon-button header-optional" aria-label=move || crate::i18n::t("Add friends to group") data-tip=move || crate::i18n::t("Add friends") disabled=move ||group.with(|g|g.as_ref().is_some_and(|g|g.members.len()>=MAX_GROUP_MEMBERS)) on:click=move |_|super::groups::open_picker(ui,super::groups::Picker::Add {conversation_id:id})><Icon kind=Glyph::Plus/></button>
            <button class="icon-button" aria-label=move || crate::i18n::t("Group members") data-tip=move ||if ui.friends.members_open.get(){crate::i18n::t("Hide members")}else{crate::i18n::t("Show members")} aria-pressed=move ||ui.friends.members_open.get().to_string() on:click=move |_|ui.friends.members_open.update(|o| *o = !*o)><Icon kind=Glyph::Users/></button>
            <super::search::Launcher state=search/></header>
        </Show>
        <Show when=move ||!is_group()>
        <header data-context-conversation=id.to_string() class="pane-header gap-3"><button class="icon-button lg:hidden" aria-label=move || crate::i18n::t("Back to friends") on:click=move |_|{ui.mobile_content.set(false);ui.friends.selected.set(None);}><Icon kind=Glyph::Back/></button><span class="relative shrink-0"><crate::avatar::Avatar class="size-8 text-xs" name=Signal::derive(move ||friend.get().map(|f|f.person.display_name).unwrap_or_default()) avatar_id=Signal::derive(move ||friend.get().and_then(|f|f.person.avatar_id))/><span class="presence-dot header" class:online=move ||friend.get().is_some_and(|f|f.online)></span></span><div class="min-w-0 flex-1"><h2 class="pane-title truncate">{move ||friend.get().map(|f|f.person.display_name).unwrap_or_default()}</h2><Show when=move ||friend.get().is_some_and(|f|status_line(&f).is_some())><p class="truncate text-xs text-muted">{move ||friend.get().and_then(|f|status_line(&f))}</p></Show></div><StatusPill thread/><span class="presence-pill hidden md:inline-flex" class:online=move ||friend.get().is_some_and(|f|f.online)>{move ||if friend.get().is_some_and(|f|f.online){crate::i18n::t("Online")}else{crate::i18n::t("Offline")}}</span><button class="icon-button disabled:opacity-40" aria-label=move || crate::i18n::t("Start private voice call") data-tip=move || crate::i18n::t("Voice call (desktop)") disabled=move ||!available(ui) || ui.friends.has_calls() on:click=move |_|action(ui,Request::StartCall {conversation_id:id})><Icon kind=Glyph::Phone/></button><button class="icon-button" aria-label=move || crate::i18n::t("Start a group with this friend") data-tip=move || crate::i18n::t("Add friends") disabled=move ||!ui.friends.connected.get() on:click=move |_|super::groups::open_picker(ui,super::groups::Picker::Create {preselected:friend.get_untracked().map(|f|vec![f.person.id]).unwrap_or_default()})><Icon kind=Glyph::Users/></button><super::search::Launcher state=search/></header>
        </Show>
        <Show when=is_group><super::groups::CallBar ui id/></Show>
        <super::search::Bar state=search/>
        <super::search::Results state=search on_jump=jump/>
        <For each=move ||{let me=ui.account.with(|a|a.as_ref().map(|a|a.id));ui.friends.snapshot.with(|s|s.calls.iter().filter(|c|c.conversation_id==id && c.state==CallState::Ringing && me==Some(c.callee)).cloned().collect::<Vec<_>>())} key=|c|c.id children=move |call|view!{
            <div class="flex items-center gap-3 border-b border-white/10 px-6 py-3" aria-label=move || crate::i18n::t("Incoming call controls")><span class="flex-1">{move || crate::i18n::t("Incoming voice call")}</span><button class="rounded bg-emerald-600 px-4 py-2 disabled:opacity-50" disabled=move ||!available(ui)||ui.voice_joining.get() on:click=move |_|action(ui,Request::AcceptCall {call_id:call.id})>{move || crate::i18n::t("Accept")}</button><button class="rounded bg-red-500/20 px-4 py-2" on:click=move |_|action(ui,Request::EndCall {call_id:call.id})>{move || crate::i18n::t("Decline")}</button></div>
        }/>
        <For each=move ||{let (connected,channel)=ui.voice.with(|v|(v.connected,v.channel_id));ui.friends.snapshot.with(|s|s.calls.iter().filter(|c|c.conversation_id==id).map(|c|c.id).chain(s.group_calls.iter().filter(|c|c.conversation_id==id).map(|c|c.id)).filter(|c|connected && channel.is_some_and(|ch|ch.as_uuid()==c.as_uuid())).collect::<Vec<_>>())} key=|c|*c children=move |call|view!{
            <div class="private-call-media"><super::screen::ScreenViewer ui=ui guild=thiscord_shared::GuildId::from_uuid(call.as_uuid()) channel=thiscord_shared::ChannelId::from_uuid(call.as_uuid()) compact=true/></div>
        }/>
        <div node_ref=list class="private-messages min-h-0 flex-1 overflow-y-auto p-4" style:display=move ||if search.active.get(){"none"}else{""} on:scroll=move |_|if !search.active.get_untracked() && let Some(node)=list.get(){saved_top.set_value(node.scroll_top());direct.scrolled(&node);} on:pointerover=move |e|direct.rows.reached(&e) on:focusin=move |e|direct.rows.reached(&e) on:focusout=move |e|direct.rows.focus_left(&e)>
            <Show when=move ||older.get().is_some()><button class="mb-4 text-sm text-brand disabled:opacity-50" disabled=move ||loading.get() on:click=move |_| {
                let before=older.get_untracked();if loading.get_untracked(){return;}pending_jump.set(None);highlight.set(None);loading.set(true);past.set(true);ui.friends.before.set(before.clone());

                leptos::task::spawn_local(async move {let result=request(ui,&Request::History {conversation_id:id,before:before.clone(),limit:Default::default()}).await;if loading.is_disposed(){return;}loading.set(false);if ui.friends.before.get_untracked()!=before{return;}match result {Ok(Response::History {history})=>{past.set(true);older.set(history.older);direct.show(history.messages);request_animation_frame(move ||if let Some(n)=list.get_untracked(){n.set_scroll_top(0);});},Err(e)=>thread.fail(e),_=>{}}});
            }>{move ||if loading.get(){crate::i18n::t("Loading…")}else{crate::i18n::t("Older messages")}}</button></Show>
            <Show when=move ||past.get()><button class="mb-4 ml-4 text-sm text-brand" on:click=move |_|direct.latest()>{move || crate::i18n::t("Jump to latest")}</button></Show>
            <p class="text-sm text-white/60" role="status">{move ||if loading.get(){crate::i18n::t("Loading…")}else{""}}</p>
            <Show when=move ||loaded.get() && messages.with(Vec::is_empty) && thread.pending.with(Vec::is_empty) && !loading.get()><div class="private-empty empty-state"><span class="empty-state-icon"><Icon kind=Glyph::Lock/></span><h3 class="empty-state-title">{move || crate::i18n::t("Start a conversation")}</h3><p class="mt-2 text-sm text-white/60">{move ||if is_group(){crate::i18n::t("Only members of this group can access this conversation.")}else{crate::i18n::t("Only you and your friend can access this conversation.")}}</p></div></Show>
            <Show when=move ||older.get().is_none() && !messages.with(Vec::is_empty)>
                <div class="conversation-start">
                    <Show when=is_group fallback=move ||view!{<crate::avatar::Avatar class="size-16 text-2xl" name=Signal::derive(move ||friend.get().map(|f|f.person.display_name).unwrap_or_default()) avatar_id=Signal::derive(move ||friend.get().and_then(|f|f.person.avatar_id))/>}>
                        <super::groups::GroupAvatar ui group=group large=true/>
                    </Show>
                    <h3 class="empty-state-title">{move ||if is_group(){group_title()}else{friend.get().map(|f|f.person.display_name).unwrap_or_default()}}</h3>
                    <p>{move ||if is_group(){if group.with(|g|g.as_ref().is_some_and(|g|g.name.trim().is_empty())){thiscord_frontend::localized_format!(crate::i18n::language(), "This is the beginning of your group with {}.", group_title())}else{thiscord_frontend::localized_format!(crate::i18n::language(), "Welcome to {}. This is the beginning of the group.", group_title())}}else{thiscord_frontend::localized_format!(crate::i18n::language(), "This is the beginning of your private conversation with {}.", friend.get().map(|f|f.person.display_name).unwrap_or_default())}}</p>
                </div>
            </Show>
            <ol node_ref=direct.shown aria-label=move ||crate::i18n::t("Private messages")><For each=move ||{let language=crate::i18n::language();messages.with(|rows|rows.iter().skip(first_rows.missing(rows.len())).map(|row|(language,row.clone())).collect::<Vec<_>>())} key=|(language,row)|(*language,row.id) children=move |(_,row)|view!{<DirectRow direct composer row people=people.into()/>}/></ol>
            <PendingRows room node=pending_rows/>
        </div>
        <ComposerBox room composer typing hidden=search.active
            placeholder=Signal::derive(move ||if is_group(){crate::i18n::t("Message the group…").to_owned()}else{crate::i18n::t("Message your friend…").to_owned()})/>
    </section><Show when=is_group><super::groups::MemberPanel ui id/></Show></div>}
}

#[component]
fn DirectRow(
    direct: Direct,
    composer: Composer,
    row: DirectEntry,
    people: Signal<
        std::collections::HashMap<
            thiscord_shared::AccountId,
            (String, Option<thiscord_shared::AvatarId>),
        >,
    >,
) -> impl IntoView {
    if let Some(system) = row.with_untracked(|m| m.system.clone()) {
        return row.with_untracked(|m| system_row(m, &system).into_any());
    }
    let Direct { thread, id, .. } = direct;
    let ui = thread.ui;
    let DirectEntry {
        id: message_id,
        message,
        follows,
    } = row;
    let message = RwSignal::from(message);
    let near = RwSignal::new(false);
    let created_at = message.with_untracked(|m| m.created_at);
    let own = ui
        .account
        .get_untracked()
        .is_some_and(|a| message.with_untracked(|m| m.author_id == a.id));
    let busy = RwSignal::new(false);
    let error = RwSignal::new(String::new());
    let divider = Memo::new(move |_| direct.first_unread.get() == Some(message_id));
    let grouped = Memo::new(move |_| follows.get() && !divider.get());
    let actions = Memo::new(move |_| near.get() && message.with(|m| !m.deleted));
    let name = Signal::derive(move || {
        if own {
            ui.account
                .with(|a| {
                    a.as_ref().map(|a| {
                        if a.display_name.is_empty() {
                            a.username.clone()
                        } else {
                            a.display_name.clone()
                        }
                    })
                })
                .unwrap_or_default()
        } else {
            let author = message.with(|m| m.author_id);
            people
                .with(|p| p.get(&author).map(|(name, _)| name.clone()))
                .unwrap_or_else(|| crate::i18n::t("Former member").to_owned())
        }
    });
    let avatar = Signal::derive(move || {
        if own {
            ui.account.with(|a| a.as_ref().and_then(|a| a.avatar_id))
        } else {
            let author = message.with(|m| m.author_id);
            people.with(|p| p.get(&author).and_then(|(_, avatar)| *avatar))
        }
    });
    let delete = move || {
        if busy.get_untracked() {
            return;
        }
        let revision = message.with_untracked(|m| m.revision);
        busy.set(true);
        error.set(String::new());
        leptos::task::spawn_local(async move {
            let result = request(
                ui,
                &Request::Delete {
                    conversation_id: id,
                    message_id,
                    revision,
                },
            )
            .await;
            if busy.is_disposed() {
                return;
            }
            busy.set(false);
            match result {
                Ok(Response::Message { message }) => direct.merge(message, false),
                Err(e) => error.set(e),
                _ => {}
            }
        });
    };
    view! {
        <MessageFrame id=message_id divider grouped name color={None::<String>} avatar
            author=Signal::derive(move || Some(message.with(|m| m.author_id.to_string())))
            created_at mentioned=false rows=direct.rows near
            highlighted=Signal::derive(move || direct.highlight.get() == Some(message_id))
            editing=Signal::derive(move || composer.editing.get() == Some(message_id))>
            <MessageText thread id=message_id
                content=Signal::derive(move || message.with(|m| m.content.clone()))
                deleted=Signal::derive(move || message.with(|m| m.deleted))
                edited_at=Signal::derive(move || message.with(|m| m.edited_at)) created_at/>
            // A message never gains attachments later.
            {message.with_untracked(|m| !m.attachments.is_empty()).then(|| view! {
                <Show when=move || message.with(|m| !m.deleted)>
                    <Attachments thread message=message_id attachments=Signal::derive(move || message.with(|m| m.attachments.clone()))/>
                </Show>
            })}
            {move || actions.get().then(|| view! {
                <div class="direct-actions" role="group" aria-label=crate::i18n::fixed("Message actions")><Show when=move ||own><button type="button" class="icon-button" aria-label=crate::i18n::fixed("Edit message") data-tip=crate::i18n::fixed("Edit") disabled=move ||busy.get() on:click=move |_| {
                    let (revision, content) = message.with_untracked(|m| (m.revision, m.content.clone()));
                    composer.begin_edit(message_id, revision, content);
                }><Icon kind=Glyph::Edit/></button><button type="button" class="icon-button" aria-label=crate::i18n::fixed("Delete message") data-tip=format!("{}\n{}",crate::i18n::fixed("Delete"),crate::i18n::fixed("Shift-click to delete without confirming")) disabled=move ||busy.get() on:click=move |ev:leptos::ev::MouseEvent|{
                    if ev.shift_key() { delete(); return; }
                    super::dialog::confirm(ui,super::dialog::Confirmation::new(crate::i18n::t("Delete this message?"),if ui.friends.group(id).is_some(){crate::i18n::t("The message and its attachments are deleted for everyone in the group. This cannot be undone.")}else{crate::i18n::t("The private message and its attachments are deleted for both of you. This cannot be undone.")},crate::i18n::t("Delete"),super::dialog::Action::tracked(delete,busy,error)));
                }><Icon kind=Glyph::Trash/></button></Show>
                <Show when=move ||!own><super::safety::ReportButton ui icon=true target=thiscord_shared::safety::ReportTarget::DirectMessage {conversation_id:id,message_id}/></Show></div>
            })}
            {move || (!error.with(String::is_empty)).then(|| view! {
                <p role="alert" class="text-xs text-red-200">{move ||crate::i18n::message(error.get())}</p>
            })}
        </MessageFrame>
    }.into_any()
}
/// A group membership or metadata notice: one centered line, no actions.
fn system_row(message: &DirectMessage, system: &SystemMessage) -> impl IntoView {
    let glyph = match system.event {
        SystemEvent::Created {} | SystemEvent::Added { .. } => Glyph::Users,
        SystemEvent::Left {} | SystemEvent::Removed { .. } => Glyph::UserMinus,
        SystemEvent::Renamed { .. } => Glyph::Edit,
        SystemEvent::OwnerChanged { .. } => Glyph::Crown,
    };
    let text = thiscord_frontend::groups::system_text(system, crate::i18n::language());
    let at = message.created_at;
    view! {<li class="system-row" data-message-id=message.id.to_string()>
        <span class="system-row-icon" aria-hidden="true"><Icon kind=glyph/></span>
        <p class="min-w-0 flex-1">{text}</p>
        <time class="message-time" datetime=at.to_rfc3339() title=crate::i18n::datetime(at)>{crate::i18n::message_time(at)}</time>
    </li>}
}
