use super::*;
use crate::app::message_content::{Markup, markup};
impl Chat {
    fn action(self, request: ChatRequest) {
        let outcome = self.perform(request);
        leptos::task::spawn_local(async move {
            let _ = outcome.await;
        });
    }
    /// Resolves with the error that was also shown in the chat status.
    fn perform(
        self,
        request: ChatRequest,
    ) -> impl std::future::Future<Output = Result<(), String>> + 'static {
        let generation = self.access_generation.get_untracked();
        async move {
            let result = self.request(&request).await;
            if !self.alive() || self.access_generation.get_untracked() != generation {
                return result.map(|_| ());
            }
            match result {
                Ok(ChatResponse::Message { message }) => self.merge(*message),
                Err(e) => {
                    self.fail(e.clone());
                    return Err(e);
                }
                _ => {}
            }
            Ok(())
        }
    }
    pub(super) fn jump(self, id: MessageId) {
        // Cached jumps supersede pending context/older requests too.
        self.history_generation.update(|g| *g += 1);
        self.history_loading.set(false);
        self.rich.update(RichChat::cancel_context);
        self.highlight.set(Some(id));
        self.bottom.set(false);
        self.keep.set(None);
        self.reveal.set(Some(id));
        if self.messages.with_untracked(|m| m.get(id).is_some()) {
            self.settle();
            return;
        }
        let generation = self.history_generation.get_untracked();
        let access = self.access_generation.get_untracked();
        let ticket = self
            .rich
            .try_update(RichChat::begin_context)
            .expect("live chat state");
        self.history_loading.set(true);
        leptos::task::spawn_local(async move {
            let result = self
                .request(&ChatRequest::Context {
                    guild_id: self.guild,
                    channel_id: self.channel,
                    message_id: id,
                })
                .await;
            if !self.alive()
                || self.access_generation.get_untracked() != access
                || self.history_generation.get_untracked() != generation
            {
                return;
            }
            self.history_loading.set(false);
            let snapshot = self.rich.try_update(|rich| rich.finish_context(ticket));
            if snapshot == Some(SnapshotStatus::Cancelled) {
                return;
            }
            match result {
                Ok(ChatResponse::History { history }) => {
                    if snapshot == Some(SnapshotStatus::Overflow) {
                        self.jump(id);
                        return;
                    }
                    // Reconcile against both resident rows and updates received
                    // outside the window BEFORE replacing the old cache.
                    self.bottom.set(false);
                    self.apply_batch(history.messages, Merge::Older, true);
                    self.messages.update(|m| {
                        m.older = history.older;
                        m.newer = true;
                    });
                    // The rows' ResizeObserver centers the target once it renders.
                    self.reveal.set(Some(id));
                }
                Err(error) => self.fail(error),
                _ => {}
            }
        });
    }

    pub(super) fn load_pins(self) {
        if !self.ready.get_untracked()
            || !self
                .permissions
                .with_untracked(|p| p.contains(&Permission::ReadHistory))
            || self.rich.with_untracked(RichChat::pins_loading)
        {
            return;
        }
        let ticket = self
            .rich
            .try_update(RichChat::begin_pins)
            .expect("live chat state");
        let generation = self.access_generation.get_untracked();
        leptos::task::spawn_local(async move {
            let result = self
                .request(&ChatRequest::Pins {
                    guild_id: self.guild,
                    channel_id: self.channel,
                })
                .await;
            if !self.alive() || self.access_generation.get_untracked() != generation {
                return;
            }
            match result {
                Ok(ChatResponse::Pins { messages }) => {
                    let status = self.rich.try_update(|rich| {
                        rich.finish_pins(ticket, messages, |id| {
                            self.messages
                                .with_untracked(|cache| cache.get(id).map(|m| m.get_untracked()))
                        })
                    });
                    if status == Some(SnapshotStatus::Overflow) {
                        self.load_pins();
                    }
                }
                result => {
                    if self.rich.try_update(|rich| rich.cancel_pins(ticket)) == Some(true)
                        && let Err(error) = result
                    {
                        self.fail(error);
                    }
                }
            }
        });
    }
}
#[component]
pub(super) fn Reply(chat: Chat, message: RwSignal<ChatMessage>) -> impl IntoView {
    // Follows the list, which changes with every message; renders only on a change.
    let author = Memo::new(move |_| {
        let id = message.with(|m| m.reply.as_ref().map(|r| r.id))?;
        chat.messages.with(|cache| {
            cache
                .get(id)
                .map(|m| m.with(|m| m.display_name().to_owned()))
        })
    });
    view! {<Show when=move ||message.with(|m|m.reply.is_some())>
        <button class="reply-preview" disabled=move ||message.with(|m|m.reply.as_ref().is_none_or(|r|r.preview.is_none())) on:click=move |_|{
            if let Some(id)=message.with_untracked(|m|m.reply.as_ref().map(|r|r.id)) {chat.jump(id);}
        }><Icon kind=Glyph::Reply/>{move ||author.get().map(|author|view!{<span class="reply-author">{author}</span>})}<span class="min-w-0 truncate">{move ||message.with(|m|m.reply.as_ref().map(|r|r.preview.clone().filter(|s|!s.is_empty()).unwrap_or_else(||if r.preview.is_some(){crate::i18n::t("Attachment message").into()}else{crate::i18n::t("Original message unavailable").into()})).unwrap_or_default())}</span></button>
    </Show>}
}
/// A small button panel with the same surface as the app's context menus. The
/// panel, its listeners and its contents exist only while it is open.
#[component]
fn ActionPopover(
    chat: Chat,
    label: &'static str,
    icon: Glyph,
    children: ChildrenFn,
) -> impl IntoView {
    let label = crate::i18n::fixed(label);
    let open = RwSignal::new(false);
    let group = NodeRef::<leptos::html::Div>::new();
    let trigger = NodeRef::<leptos::html::Button>::new();
    let panel = NodeRef::<leptos::html::Div>::new();
    let position = RwSignal::new((8.0, 8.0));
    let dismiss = move || {
        if let Some(button) = trigger.get_untracked() {
            let _ = button.focus();
        }
        open.set(false);
    };
    Effect::new(move |_| {
        if !open.get() {
            return;
        }
        // Losing access closes the panel, and so does scrolling its button away. A
        // scroll event may still be under way from before the panel opened.
        let anchored = StoredValue::new(None::<f64>);
        Effect::new(move |watching: Option<()>| {
            chat.access_generation.track();
            if watching.is_some() {
                open.set(false);
            }
        });
        Effect::new(move |watching: Option<()>| {
            chat.scrolls.track();
            if watching.is_some()
                && let (Some(top), Some(button)) = (anchored.get_value(), trigger.get_untracked())
                && (button.get_bounding_client_rect().top() - top).abs() >= 1.0
            {
                open.set(false);
            }
        });
        let place = move || {
            let (Some(button), Some(panel)) = (trigger.get_untracked(), panel.get_untracked())
            else {
                return;
            };
            let anchor = button.get_bounding_client_rect();
            anchored.set_value(Some(anchor.top()));
            let size = panel.get_bounding_client_rect();
            let w = window()
                .inner_width()
                .ok()
                .and_then(|v| v.as_f64())
                .unwrap_or(800.0);
            let h = window()
                .inner_height()
                .ok()
                .and_then(|v| v.as_f64())
                .unwrap_or(600.0);
            let y = if anchor.bottom() + 6.0 + size.height() <= h - 8.0 {
                anchor.bottom() + 6.0
            } else {
                anchor.top() - size.height() - 6.0
            };
            position.set((
                (anchor.right() - size.width()).clamp(8.0, (w - size.width() - 8.0).max(8.0)),
                y.clamp(8.0, (h - size.height() - 8.0).max(8.0)),
            ));
        };
        if let Some(panel) = panel.get() {
            place();
            // Re-place when contents grow, such as the expanded emoji palette.
            super::observe_size(panel.unchecked_ref(), place);
            if let Ok(Some(first)) = panel.query_selector("button:not(:disabled)")
                && let Ok(first) = first.dyn_into::<web_sys::HtmlElement>()
            {
                let _ = first.focus();
            }
        }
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
    view! {
        <div node_ref=group
            on:focusout=move |e| {
                let inside = e.related_target().and_then(|t| t.dyn_into::<web_sys::Node>().ok())
                    .is_some_and(|target| group.get_untracked().is_some_and(|group| group.contains(Some(&target))));
                if !inside { open.set(false); }
            }
            on:keydown=move |e| {
                if e.key() == "Escape" && open.get_untracked() {
                    e.prevent_default(); e.stop_propagation(); dismiss();
                }
            }>
            <button node_ref=trigger type="button" class="icon-button" aria-label=label
                data-tip=label aria-haspopup="true" aria-expanded=move ||open.get().to_string()
                on:click=move |_|open.update(|value| *value = !*value)><Icon kind=icon/></button>
            <Show when=move ||open.get()>
                <div node_ref=panel class="message-popover" role="group" aria-label=label
                    style:left=move ||format!("{}px",position.get().0) style:top=move ||format!("{}px",position.get().1)
                    on:click=move |e| {
                        if e.target().and_then(|t| t.dyn_into::<web_sys::Element>().ok())
                            .and_then(|e| e.closest("button").ok().flatten()).is_some() { dismiss(); }
                    }>
                    {children()}
                </div>
            </Show>
        </div>
    }
}

/// Toggles this account's `emoji` reaction, using the current recipient state.
fn react(chat: Chat, message: RwSignal<ChatMessage>, busy: RwSignal<bool>, emoji: String) {
    if busy.get_untracked() {
        return;
    }
    busy.set(true);
    let (id, present) = message.with_untracked(|m| {
        (
            m.id,
            !m.reactions.iter().any(|r| r.emoji == emoji && r.mine),
        )
    });
    let generation = chat.access_generation.get_untracked();
    leptos::task::spawn_local(async move {
        let result = chat
            .request(&ChatRequest::React {
                guild_id: chat.guild,
                channel_id: chat.channel,
                message_id: id,
                emoji,
                present,
            })
            .await;
        if !chat.alive() || chat.access_generation.get_untracked() != generation {
            return;
        }
        busy.try_set(false);
        match result {
            Ok(ChatResponse::Message { message }) => chat.merge(*message),
            Err(e) => chat.fail(e),
            _ => {}
        }
    });
}

#[component]
fn ReactionButton(
    chat: Chat,
    message: RwSignal<ChatMessage>,
    busy: RwSignal<bool>,
    emoji: String,
    #[prop(default = false)] count: bool,
) -> impl IntoView {
    let emoji = StoredValue::new(emoji);
    let reaction = Memo::new(move |_| {
        message.with(|m| {
            m.reactions
                .iter()
                .find(|r| r.emoji == emoji.get_value())
                .cloned()
        })
    });
    view! {
        <button type="button" aria-pressed=move ||reaction.with(|r|r.as_ref().is_some_and(|r|r.mine)).to_string()
            aria-label=move ||thiscord_frontend::localized_format!(crate::i18n::language(), "React {}", emoji.get_value())
            disabled=move ||busy.get() || !chat.permissions.with(|p|p.contains(&Permission::SendMessages))
            on:click=move |_| react(chat, message, busy, emoji.get_value())>
            <span>{emoji.get_value()}</span>
            {count.then(||view! {<span>{move ||reaction.with(|r|r.as_ref().map(|r|r.count.to_string()).unwrap_or_default())}</span>})}
        </button>
    }
}

/// The full emoji palette, built when first expanded.
#[component]
fn MoreReactions(
    chat: Chat,
    message: RwSignal<ChatMessage>,
    busy: RwSignal<bool>,
) -> impl IntoView {
    let more = RwSignal::new(false);
    view! {
        <details class="message-reaction-more" on:toggle=move |e| more.set(e.target().and_then(|t| t.dyn_into::<web_sys::HtmlDetailsElement>().ok()).is_some_and(|d| d.open()))>
            <summary>{crate::i18n::fixed("More reactions")}</summary>
            <Show when=move ||more.get()>
                <super::super::emoji::EmojiGrid pick=Callback::new(move |emoji: &'static str| react(chat, message, busy, emoji.to_owned()))/>
            </Show>
        </details>
    }
}

#[component]
pub(super) fn Actions(
    chat: Chat,
    message: RwSignal<ChatMessage>,
    composer: Composer,
    /// Whether the row is close enough to the visible list to need its toolbar.
    near: RwSignal<bool>,
) -> impl IntoView {
    let busy = RwSignal::new(false);
    let own = move || {
        message.with(|m| {
            chat.ui
                .account
                .with(|a| a.as_ref().is_some_and(|a| m.author_id == Some(a.id)))
        })
    };
    let can_send = move || {
        chat.permissions
            .with(|p| p.contains(&Permission::SendMessages))
    };
    let can_edit = move || {
        own()
            && chat
                .permissions
                .with(|p| p.contains(&Permission::EditOwnMessages))
    };
    let can_delete = move || {
        chat.permissions.with(|p| {
            p.contains(&Permission::ManageMessages)
                || (own() && p.contains(&Permission::DeleteOwnMessages))
        })
    };
    let can_pin = move || {
        chat.permissions
            .with(|p| p.contains(&Permission::ManageMessages))
    };
    let has_more = move || !own() || can_edit() || can_delete() || can_pin();
    let actions = Memo::new(move |_| {
        near.get() && message.with(|m| !m.deleted) && (can_send() || has_more())
    });
    let reactions = Memo::new(move |_| message.with(|m| !m.deleted && !m.reactions.is_empty()));
    view! {
        {move ||actions.get().then(||view! {
            <div class="message-actions" role="group" aria-label=crate::i18n::fixed("Message actions")>
                <Show when=can_send>
                    <button type="button" class="icon-button" aria-label=crate::i18n::fixed("Reply") data-tip=crate::i18n::fixed("Reply")
                        on:click=move |_|{chat.reply_to.set(Some(message.with_untracked(|m|m.id)));composer.focus();}><Icon kind=Glyph::Reply/></button>
                    <ActionPopover chat label="Add reaction" icon=Glyph::Reaction>
                        <div class="message-reaction-picker" role="group" aria-label=move ||crate::i18n::t("Quick reactions")
                            on:keydown=move |e| super::super::keyboard::rove_grid(&e, "button")>
                            {REACTION_EMOJI.iter().map(|emoji| view! {<ReactionButton chat message busy emoji=emoji.to_string()/>}).collect_view()}
                        </div>
                        <MoreReactions chat message busy/>
                    </ActionPopover>
                </Show>
                <Show when=has_more>
                    <ActionPopover chat label="More message options" icon=Glyph::More>
                        <div class="message-options" on:keydown=move |e| super::super::keyboard::rove_items(&e, ".context-item")>
                            <Show when=can_pin>
                                <button type="button" class="context-item" on:click=move |_|message.with_untracked(|m|chat.action(ChatRequest::Pin {guild_id:chat.guild,channel_id:chat.channel,message_id:m.id,revision:m.revision,pinned:!m.pinned}))>
                                    <Icon kind=Glyph::Pin/>{move ||message.with(|m|if m.pinned {crate::i18n::t("Unpin")}else{crate::i18n::t("Pin")})}
                                </button>
                            </Show>
                            <Show when=can_edit>
                                <button type="button" class="context-item" on:click=move |_| {
                                    let (id, revision, content) = message.with_untracked(|m| (m.id, m.revision, m.content.clone()));
                                    composer.begin_edit(id, revision, content);
                                }><Icon kind=Glyph::Edit/>{move ||crate::i18n::t("Edit message")}</button>
                            </Show>
                            <Show when=move ||!own()>
                                <button type="button" class="context-item" on:click=move |_|chat.ui.friends.report_target.set(Some(thiscord_shared::safety::ReportTarget::GuildMessage {guild_id:chat.guild,channel_id:chat.channel,message_id:message.with_untracked(|m|m.id)}))>
                                    <Icon kind=Glyph::Flag/>{move ||crate::i18n::t("Report")}
                                </button>
                            </Show>
                            <Show when=can_delete>
                                <button type="button" class="context-item context-danger" title=move ||crate::i18n::t("Shift-click to delete without confirming") on:click=move |ev:leptos::ev::MouseEvent| {
                                    // Discord-style: Shift skips the prompt for quick cleanup.
                                    if ev.shift_key() {
                                        message.with_untracked(|m|chat.action(ChatRequest::Delete {guild_id:chat.guild,channel_id:chat.channel,message_id:m.id,revision:m.revision}));
                                        return;
                                    }
                                    let preview = message.with_untracked(|m| thiscord_shared::chat::mask_spoilers(&m.content).chars().take(120).collect::<String>());
                                    crate::app::dialog::confirm(chat.ui, crate::app::dialog::Confirmation::new(
                                        crate::i18n::t("Delete this message?"),
                                        crate::i18n::t("The message, its attachments, reactions and pin are removed for everyone. Replies show it as deleted. This cannot be undone."),
                                        crate::i18n::t("Delete"),
                                        crate::app::dialog::Action::new(move |_| {
                                            let (id, revision) = message.with_untracked(|m| (m.id, m.revision));
                                            chat.perform(ChatRequest::Delete {guild_id:chat.guild,channel_id:chat.channel,message_id:id,revision})
                                        }),
                                    ).target(preview));
                                }><Icon kind=Glyph::Trash/>{move ||crate::i18n::t("Delete message")}</button>
                            </Show>
                        </div>
                    </ActionPopover>
                </Show>
            </div>
        })}
        {move ||reactions.get().then(||view! {
            <div class="message-reactions">
                <For each=move ||message.with(|m|m.reactions.iter().filter(|r|r.count > 0).map(|r|r.emoji.clone()).collect::<Vec<_>>()) key=|emoji|emoji.clone()
                    children=move |emoji|view! {<ReactionButton chat message busy emoji count=true/>}/>
            </div>
        })}
    }
}
/// Device preference: whether the pinned-messages bar is expanded.
const PINS_EXPANDED_KEY: &str = "thiscord.pins.expanded";

fn pins_storage() -> Option<web_sys::Storage> {
    window().local_storage().ok().flatten()
}

/// Pinned messages behind a one-line "N pinned messages" bar. Collapsed by
/// default so pins never take a third of the window; the choice is remembered
/// on this device for every channel.
#[component]
pub(super) fn Pins(chat: Chat) -> impl IntoView {
    let expanded = RwSignal::new(
        pins_storage()
            .and_then(|s| s.get_item(PINS_EXPANDED_KEY).ok().flatten())
            .is_some_and(|value| value == "1"),
    );
    let toggle = move |_| {
        let open = !expanded.get_untracked();
        expanded.set(open);
        if let Some(storage) = pins_storage() {
            let _ = storage.set_item(PINS_EXPANDED_KEY, if open { "1" } else { "0" });
        }
    };
    let count = move || chat.rich.with(|r| r.pins().len());
    view! {
        <Show when=move || !chat.searching.get() && chat.ready.get()
            && chat.permissions.with(|p|p.contains(&Permission::ReadHistory))
            && chat.rich.with(|r|!r.pins_open() || !r.pins().is_empty())>
            <section class="shrink-0 border-b border-white/10 bg-surface" aria-label=move ||crate::i18n::t("Pinned messages")>
                <Show when=move ||chat.rich.with(RichChat::pins_loading)>
                    <p class="px-4 py-2 text-xs text-white/60" role="status">{move ||crate::i18n::t("Loading pinned messages…")}</p>
                </Show>
                <Show when=move ||chat.rich.with(|r|!r.pins_open() && !r.pins_loading())>
                    <button class="m-3 rounded px-3 py-2 text-sm text-link hover:bg-white/5" on:click=move |_|chat.load_pins()>{move ||crate::i18n::t("Retry pinned messages")}</button>
                </Show>
                <Show when=move ||count() != 0>
                    <button type="button" class="pins-toggle" aria-expanded=move ||expanded.get().to_string() aria-controls="pinned-messages" on:click=toggle>
                        <Icon kind=Glyph::Pin/>
                        <span class="min-w-0 flex-1 truncate text-left">{move ||match count() {
                            1 => crate::i18n::t("1 pinned message").to_owned(),
                            n => thiscord_frontend::localized_format!(crate::i18n::language(), "{} pinned messages", n),
                        }}</span>
                        <span class="pins-chevron" aria-hidden="true"><Icon kind=Glyph::Chevron/></span>
                    </button>
                    <div id="pinned-messages" class="max-h-[30vh] overflow-y-auto overscroll-contain border-t border-white/5" hidden=move ||!expanded.get()>
                        <For each=move ||chat.rich.with(|r|r.pins().iter().map(|m|m.id).collect::<Vec<_>>()) key=|id|*id
                            children=move |id|view!{<PinnedMessage chat id/>}/>
                    </div>
                </Show>
            </section>
        </Show>
    }.into_any()
}

#[component]
fn PinnedMessage(chat: Chat, id: MessageId) -> impl IntoView {
    let message = Signal::derive(move || {
        chat.rich
            .with(|r| r.pins().iter().find(|m| m.id == id).cloned())
    });
    view! {
        <article class="border-b border-white/5 px-4 py-3 last:border-b-0" data-pinned-message=id.to_string()>
            <div class="mb-1 flex items-center gap-2">
                <span class="text-brand" aria-label=move ||crate::i18n::t("Pinned")><Icon kind=Glyph::Pin/></span>
                <button class="flex min-w-0 flex-1 flex-wrap items-baseline gap-x-3 text-left hover:underline"
                    title=move ||crate::i18n::t("Jump to pinned message") on:click=move |_|chat.jump(id)>
                    <span class="truncate text-sm font-semibold">{move ||message.with(|m|m.as_ref().map(|m|m.display_name().to_owned()))}</span>
                    <time class="text-xs text-white/60">{move ||message.with(|m|m.as_ref().map(|m|crate::i18n::datetime(m.created_at)))}</time>
                </button>
                <button class="icon-button shrink-0" aria-label=move ||crate::i18n::t("Jump to pinned message") title=move ||crate::i18n::t("Jump to pinned message") on:click=move |_|chat.jump(id)><Icon kind=Glyph::Join/></button>
                <Show when=move ||chat.permissions.with(|p|p.contains(&Permission::ManageMessages))>
                    <button class="icon-button shrink-0" aria-label=move ||crate::i18n::t("Unpin") title=move ||crate::i18n::t("Unpin") on:click=move |_|{
                        if let Some(message)=message.get_untracked(){chat.action(ChatRequest::Pin{guild_id:chat.guild,channel_id:chat.channel,message_id:id,revision:message.revision,pinned:false});}
                    }><Icon kind=Glyph::Close/></button>
                </Show>
            </div>
            <div class="pl-7 text-sm text-content" use:markup=Markup::new(Signal::derive(move ||message.with(|m|m.as_ref().map(|m|m.content.clone()).unwrap_or_default())),chat.ui,Some(chat.guild))></div>
            <For each=move ||message.with(|m|m.as_ref().map(|m|m.attachments.clone()).unwrap_or_default()) key=|a|a.id children=move |attachment|view!{
                <button class="ml-7 mt-2 block max-w-full truncate text-sm text-link hover:underline" title=move ||crate::i18n::t("Jump to pinned message") on:click=move |_|chat.jump(id)>{attachment.filename}</button>
            }/>
        </article>
    }.into_any()
}
