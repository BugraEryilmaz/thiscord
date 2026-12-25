use super::Ui;
use crate::account_client;
use leptos::prelude::*;
use thiscord_shared::GuildId;
use wasm_bindgen::{JsCast, closure::Closure};

/// Message markup for `use:markup`; `guild` resolves mentions to that guild's
/// members. Hundreds of messages are resident at once, so their text is plain
/// elements without framework anchors or listeners; [`install`] handles clicks.
#[derive(Clone)]
pub(super) struct Markup {
    text: Signal<String>,
    ui: Ui,
    guild: Option<GuildId>,
}
impl Markup {
    pub(super) fn new(text: impl Into<Signal<String>>, ui: Ui, guild: Option<GuildId>) -> Self {
        Self {
            text: text.into(),
            ui,
            guild,
        }
    }
}

/// Renders the markup at the start of `element` and again when the text, a
/// mentioned member or the language of a spoiler's label changes.
pub(super) fn markup(element: web_sys::Element, content: Markup) {
    let effect = RenderEffect::new(move |shown: Option<Vec<web_sys::Node>>| {
        for node in shown.into_iter().flatten() {
            let _ = element.remove_child(&node);
        }
        let first = element.first_child();
        let writer = Writer {
            document: document(),
            ui: content.ui,
            guild: content.guild,
        };
        let nodes = content
            .text
            .with(|text| writer.nodes(thiscord_frontend::markdown::parse(text), false));
        for node in &nodes {
            let _ = element.insert_before(node, first.as_ref());
        }
        nodes
    });
    // Runs until the row that shows this message is removed.
    StoredValue::new_local(effect);
}

/// Opens links outside the desktop window and reveals spoilers, for every
/// message at once.
pub(super) fn install(ui: Ui) {
    fn target(event: &web_sys::Event, selector: &str) -> Option<web_sys::Element> {
        let element = event.target()?.dyn_into::<web_sys::Element>().ok()?;
        element.closest(selector).ok().flatten()
    }
    let click = Closure::<dyn Fn(web_sys::Event)>::new(move |event: web_sys::Event| {
        if let Some(spoiler) = target(&event, HIDDEN_SPOILER) {
            event.prevent_default();
            event.stop_propagation();
            reveal(&spoiler);
        } else if account_client::desktop()
            && let Some(url) =
                target(&event, "a.message-link").and_then(|link| link.get_attribute("href"))
        {
            event.prevent_default();
            leptos::task::spawn_local(async move {
                if let Err(error) = account_client::native::<()>(
                    "open_external_url",
                    serde_json::json!({ "url": url }),
                )
                .await
                {
                    ui.status.set(error);
                }
            });
        }
    });
    let keydown = Closure::<dyn Fn(web_sys::Event)>::new(|event: web_sys::Event| {
        let key = event
            .dyn_ref::<web_sys::KeyboardEvent>()
            .map(web_sys::KeyboardEvent::key);
        if matches!(key.as_deref(), Some("Enter" | " "))
            && let Some(spoiler) = target(&event, HIDDEN_SPOILER)
        {
            event.prevent_default();
            reveal(&spoiler);
        }
    });
    // Capturing: a hidden spoiler acts before anything that contains it.
    for (name, callback) in [("click", &click), ("keydown", &keydown)] {
        let _ = document().add_event_listener_with_callback_and_bool(
            name,
            callback.as_ref().unchecked_ref(),
            true,
        );
    }
    // The app lives as long as its page.
    click.forget();
    keydown.forget();
}

/// Hidden text: a keyboard-reachable button until revealed. While hidden the
/// content is inert (links cannot be activated) and not exposed to assistive
/// technology; each occurrence is revealed independently and stays revealed.
const HIDDEN_SPOILER: &str = ".spoiler:not(.spoiler-revealed)";

fn reveal(spoiler: &web_sys::Element) {
    let _ = spoiler.class_list().add_1("spoiler-revealed");
    for name in ["role", "tabindex", "aria-label"] {
        let _ = spoiler.remove_attribute(name);
    }
    if let Some(content) = spoiler.first_element_child() {
        for name in ["inert", "aria-hidden"] {
            let _ = content.remove_attribute(name);
        }
    }
}

struct Writer {
    document: web_sys::Document,
    ui: Ui,
    guild: Option<GuildId>,
}
impl Writer {
    fn element(
        &self,
        tag: &str,
        attributes: &[(&str, &str)],
        children: Vec<web_sys::Node>,
    ) -> web_sys::Node {
        let element = self.document.create_element(tag).expect("a valid tag name");
        for (name, value) in attributes {
            let _ = element.set_attribute(name, value);
        }
        for child in children {
            let _ = element.append_child(&child);
        }
        element.into()
    }
    /// Only ever a text node, whatever the message contains.
    fn text(&self, text: &str) -> web_sys::Node {
        self.document.create_text_node(text).into()
    }
    fn link(&self, href: &str, children: Vec<web_sys::Node>) -> web_sys::Node {
        self.element(
            "a",
            &[
                ("href", href),
                ("target", "_blank"),
                ("rel", "noopener noreferrer"),
                ("class", "message-link"),
            ],
            children,
        )
    }
    fn spoiler(&self, children: Vec<web_sys::Node>) -> web_sys::Node {
        let hidden = [
            ("class", "spoiler-content"),
            ("inert", ""),
            ("aria-hidden", "true"),
        ];
        let content = self.element("span", &hidden, children);
        self.element(
            "span",
            &[
                ("class", "spoiler"),
                ("role", "button"),
                ("tabindex", "0"),
                ("aria-label", crate::i18n::t("Spoiler, press to reveal")),
            ],
            vec![content],
        )
    }
    /// Links, and mentions of listed guild members with their guild name (nickname
    /// or profile name) in their role colour and the `@username` as the tooltip.
    /// Other mentions, and every mention outside guilds, show the text as written.
    fn plain(&self, text: &str, nodes: &mut Vec<web_sys::Node>) {
        use thiscord_frontend::mentions::Span;
        for span in thiscord_frontend::message_links::spans(text) {
            if let Some(href) = &span.href {
                nodes.push(self.link(href, vec![self.text(span.text)]));
                continue;
            }
            for span in thiscord_frontend::mentions::spans(span.text) {
                nodes.push(match span {
                    Span::Text(text) => self.text(text),
                    Span::Mention(text) => {
                        let member = self
                            .guild
                            .and_then(|guild| self.ui.members.mention(guild, &text[1..]));
                        let style = member
                            .as_ref()
                            .and_then(|m| super::members::mention_colors(m.color))
                            .map(|(color, background)| {
                                format!("color:{color};background-color:{background}")
                            });
                        let shown = member.map(|m| format!("@{}", m.name));
                        let chip = self.element(
                            "span",
                            &[("class", "mention-chip"), ("title", text)],
                            vec![self.text(shown.as_deref().unwrap_or(text))],
                        );
                        if let (Some(style), Some(chip)) =
                            (style, chip.dyn_ref::<web_sys::HtmlElement>())
                        {
                            // Not the attribute: the content security policy forbids it.
                            chip.style().set_css_text(&style);
                        }
                        chip
                    }
                });
            }
        }
    }
    fn nodes(
        &self,
        items: Vec<thiscord_frontend::markdown::Node>,
        literal: bool,
    ) -> Vec<web_sys::Node> {
        use thiscord_frontend::markdown::{Kind, Node};
        let mut nodes = vec![];
        for item in items {
            let (kind, children) = match item {
                Node::Text(text) | Node::Literal(text) if literal => {
                    nodes.push(self.text(&text));
                    continue;
                }
                Node::Text(text) | Node::Literal(text) => {
                    self.plain(&text, &mut nodes);
                    continue;
                }
                Node::Break => {
                    nodes.push(self.element("br", &[], vec![]));
                    continue;
                }
                Node::Element(kind, children) => (kind, children),
            };
            let code = matches!(kind, Kind::Code | Kind::CodeBlock | Kind::Link(_));
            let mut inner = self.nodes(children, literal || code);
            let (tag, class) = match kind {
                Kind::Plain => {
                    nodes.extend(inner);
                    continue;
                }
                Kind::Link(href) => {
                    nodes.push(self.link(&href, inner));
                    continue;
                }
                Kind::Spoiler => {
                    nodes.push(self.spoiler(inner));
                    continue;
                }
                Kind::CodeBlock => {
                    inner = vec![self.element("code", &[], inner)];
                    ("pre", "code-block")
                }
                Kind::Strong => ("strong", ""),
                Kind::Emphasis => ("em", ""),
                Kind::Strike => ("s", ""),
                Kind::Code => ("code", "inline-code"),
                Kind::Quote => ("blockquote", "message-quote"),
                Kind::List => ("ul", "list-disc pl-6"),
                Kind::Item => ("li", ""),
                Kind::Paragraph => ("div", "whitespace-pre-wrap break-words"),
            };
            let class = [("class", class)];
            let attributes = if class[0].1.is_empty() {
                &[][..]
            } else {
                &class
            };
            nodes.push(self.element(tag, attributes, inner));
        }
        nodes
    }
}

/// Covers a spoiler attachment (image, video, file or voice message) with a
/// blurred "Spoiler" button until the viewer reveals it. The cover shrinks to
/// its content unless `class` gives it a width; a virtualized chat card needs
/// one, or its reserved media box collapses until the image decodes.
#[component]
pub(super) fn SpoilerCover(
    spoiler: bool,
    #[prop(optional)] class: &'static str,
    children: Children,
) -> impl IntoView {
    if !spoiler {
        return children().into_any();
    }
    let revealed = RwSignal::new(false);
    let content = NodeRef::<leptos::html::Div>::new();
    view! {
        <div class=format!("spoiler-cover {class}") class:spoiler-cover-revealed=move || revealed.get()>
            <div node_ref=content class="spoiler-cover-content" tabindex="-1" inert=move || !revealed.get() aria-hidden=move || (!revealed.get()).then_some("true")>{children()}</div>
            <Show when=move || !revealed.get()>
                <button type="button" class="spoiler-cover-button" aria-label=move || crate::i18n::t("Spoiler attachment, press to reveal")
                    on:click=move |event| {
                        event.stop_propagation();
                        revealed.set(true);
                        // Keep keyboard focus with the revealed attachment.
                        request_animation_frame(move || {
                            if let Some(node) = content.get_untracked() {
                                let _ = node.focus();
                            }
                        });
                    }>
                    <span>{move || crate::i18n::t("Spoiler")}</span>
                </button>
            </Show>
        </div>
    }
    .into_any()
}
