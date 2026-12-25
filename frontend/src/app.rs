use crate::account_client as client;
use leptos::prelude::*;
use thiscord_shared::account::*;
mod activity;
mod admin;
mod appearance;
mod audio;
mod back;
mod browser_media;
mod camera;
mod camera_select;
mod chat;
mod context_menu;
mod diagnostics;
mod dialog;
mod edit_history;
mod emoji;
mod frames;
mod friends;
mod groups;
mod huddles;
mod icons;
mod identity;
mod invites;
mod keyboard;
mod login;
mod media_grid;
mod members;
mod message_content;
mod moderation;
mod nickname;
mod notifications;
mod permissions;
mod profile;
mod reauth;
mod recall;
mod safety;
mod screen;
mod screen_player;
mod scripting_bots;
mod search;
mod server_unread;
mod servers;
mod settings;
mod shortcuts;
mod sound_upload;
mod soundboard;
mod status;
mod tooltip;
mod updates;
mod verify;
mod voice_bots;
mod voice_message;
mod wake;
mod window;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Draft {
    Channel(thiscord_shared::ChannelId),
    Conversation(thiscord_shared::ids::ConversationId),
}
/// Binds a composer signal to the per-target draft store: restore on mount and
/// save every change while not `paused`, so switching channels or conversations keeps unsent text.
fn draft_signal(ui: Ui, key: Draft, paused: impl Fn() -> bool + 'static) -> RwSignal<String> {
    let draft = RwSignal::new(
        ui.drafts
            .with_value(|drafts| drafts.get(&key).cloned())
            .unwrap_or_default(),
    );
    Effect::new(move |_| {
        let text = draft.get();
        if paused() {
            return;
        }
        ui.drafts.update_value(|drafts| {
            if text.is_empty() {
                drafts.remove(&key);
            } else {
                drafts.insert(key, text);
            }
        });
    });
    draft
}

#[derive(Clone, Copy)]
struct Ui {
    confirm: dialog::Confirmations,
    keyboard: keyboard::State,
    invites: invites::State,
    bot_target: RwSignal<Option<voice_bots::Target>>,
    notifications: notifications::State,
    friends: friends::State,
    members: members::State,
    audio_control: crate::audio_control::AudioControl,
    updates: RwSignal<thiscord_shared::update::UpdateStatus>,
    /// This device's game detection (desktop); shared over the friends socket.
    activity: RwSignal<thiscord_frontend::game_activity::ActivityStatus>,
    update_error: RwSignal<String>,
    audio: RwSignal<thiscord_shared::audio::AudioSettings>,
    audio_saving: RwSignal<bool>,
    audio_revision: RwSignal<u64>,
    audio_status: RwSignal<Option<thiscord_shared::audio::AudioStatus>>,
    voice: RwSignal<thiscord_shared::voice::VoiceStatus>,
    voice_location: RwSignal<Option<audio::VoiceLocation>>,
    voice_joining: RwSignal<bool>,
    active_stream: RwSignal<Option<screen::StreamTarget>>,
    selected_channel: RwSignal<Option<thiscord_shared::permissions::Channel>>,
    sidebar_preferences: RwSignal<thiscord_frontend::sidebar::Preferences>,
    context_menu: RwSignal<Option<context_menu::Menu>>,
    context_generation: RwSignal<u64>,
    role_target: RwSignal<Option<(thiscord_shared::GuildId, thiscord_shared::AccountId)>>,
    permission_channel: RwSignal<Option<(thiscord_shared::GuildId, thiscord_shared::ChannelId)>>,
    voice_roster: RwSignal<Vec<thiscord_shared::voice::ChannelRoster>>,
    socket_status: RwSignal<chat::ConnectionStatus>,
    chat_epoch: RwSignal<u64>,
    recent_channels: chat::RecentChannels,
    active_chat: RwSignal<Option<chat::Chat>>,
    chat_jump: RwSignal<Option<(thiscord_shared::ChannelId, thiscord_shared::MessageId)>>,
    /// Unsent composer text per channel or conversation, in memory for this session only.
    drafts: StoredValue<std::collections::HashMap<Draft, String>>,
    unread: RwSignal<Vec<thiscord_shared::chat::Unread>>,
    guilds: RwSignal<Vec<thiscord_shared::permissions::Guild>>,
    server: RwSignal<Option<thiscord_shared::permissions::GuildHome>>,
    navigation: RwSignal<thiscord_frontend::navigation::Navigation>,
    server_error: RwSignal<String>,
    server_refresh: RwSignal<u64>,
    can_create_server: RwSignal<bool>,
    instance_access: RwSignal<Option<thiscord_shared::permissions::InstanceAccess>>,
    moderation_target: RwSignal<Option<thiscord_shared::AccountId>>,
    account: RwSignal<Option<Account>>,
    token: RwSignal<Option<String>>,
    status: RwSignal<String>,
    busy: RwSignal<bool>,
    page: RwSignal<&'static str>,
    settings_dirty: RwSignal<bool>,
    settings_pending: RwSignal<Option<&'static str>>,
    sessions: RwSignal<Vec<SessionInfo>>,
    ticket: RwSignal<Option<String>>,
    authorization_url: RwSignal<Option<String>>,
    /// Narrow screens show either navigation or the open conversation; this is
    /// the user's latest choice. See [`mobile_content`] for the effective view.
    mobile_content: RwSignal<bool>,
}
/// On phones, content replaces navigation only while something is open in the
/// current context; otherwise navigation stays reachable.
fn mobile_content(ui: Ui) -> bool {
    ui.mobile_content.get()
        && if ui.navigation.with(|n| n.current().guild.is_some()) {
            ui.server.with(Option::is_some) && ui.selected_channel.with(Option::is_some)
        } else {
            ui.friends.selected.with(Option::is_some)
        }
}
async fn apply(ui: Ui, response: AccountResponse) {
    match response {
        AccountResponse::Session { session } => {
            let persistence = client::persist(Some(&session.token)).await;
            servers::reset_session(ui);
            if client::web_app() {
                recall::remember_account(Some(session.account.id));
            }
            ui.token.set(Some(session.token));
            ui.account.set(Some(session.account));
            ui.page.set("servers");
            ui.status.set(
                persistence
                    .err()
                    .map(|e| {
                        thiscord_frontend::localized_format!(
                            crate::i18n::language(),
                            "Signed in for this window, but {e}",
                            e = e
                        )
                    })
                    .unwrap_or_else(|| "Signed in".into()),
            );
        }
        AccountResponse::Account { account } => {
            ui.account.set(Some(account));
            servers::refresh(ui).await;
            ui.status.set("Account loaded".into());
        }
        AccountResponse::Sessions { sessions } => {
            ui.sessions.set(sessions);
            ui.status.set("Active devices loaded".into());
        }
        AccountResponse::Done { message } => ui.status.set(message),
        _ => {}
    }
}
async fn clear_local(ui: Ui) {
    servers::reset_session(ui);
    servers::discard_launch();
    voice_message::stop_all();
    if client::desktop() {
        let _ = client::native::<()>("voice_message_reset", serde_json::json!({})).await;
    }
    ui.drafts.update_value(std::collections::HashMap::clear);
    ui.guilds.set(vec![]);
    ui.voice_location.set(None);
    ui.active_stream.set(None);
    ui.can_create_server.set(false);
    ui.instance_access.set(None);
    recall::remember_account(None);
    ui.token.set(None);
    ui.account.set(None);
    ui.sessions.set(vec![]);
    ui.page.set("login");
    if let Err(error) = client::persist(None).await {
        ui.status.set(error);
    }
}
fn run(ui: Ui, command: AccountRequest) {
    if let Some(outcome) = perform(ui, command) {
        leptos::task::spawn_local(async move {
            let _ = outcome.await;
        });
    }
}
/// Account command for a confirmation dialog: its error stays in the dialog.
fn confirmed(ui: Ui, command: impl Fn() -> AccountRequest + 'static) -> dialog::Action {
    dialog::Action::new(move |_| {
        let outcome = perform(ui, command());
        async move {
            match outcome {
                Some(outcome) => outcome.await,
                None => Err(dialog::busy_error()),
            }
        }
    })
}
/// Starts an account command unless another one is running; resolves with the
/// error that was also reported in the status bar.
fn perform(
    ui: Ui,
    command: AccountRequest,
) -> Option<impl std::future::Future<Output = Result<(), String>> + 'static> {
    if ui.busy.get_untracked() {
        return None;
    }
    ui.busy.set(true);
    ui.status.set("Working…".into());
    Some(async move {
        let mut outcome = Ok(());
        let clears = matches!(
            command,
            AccountRequest::Logout
                | AccountRequest::LogoutAll
                | AccountRequest::DeleteAccount { .. }
                | AccountRequest::ChangePassword { .. }
                | AccountRequest::UnlinkIdentity { .. }
        ) || matches!(&command, AccountRequest::RevokeSession { session_id } if ui.sessions.get_untracked().iter().any(|s|s.id==*session_id && s.current));
        let token = ui.token.get_untracked();
        match client::request(&command, token.as_deref()).await {
            Ok(response) => {
                apply(ui, response).await;
                if clears {
                    clear_local(ui).await;
                } else if matches!(command, AccountRequest::RevokeSession { .. }) {
                    if let Ok(response) =
                        client::request(&AccountRequest::Sessions, token.as_deref()).await
                    {
                        apply(ui, response).await;
                    }
                } else if matches!(command, AccountRequest::VerifyEmail { .. })
                    && token.is_some()
                    && let Ok(AccountResponse::Account { account }) =
                        client::request(&AccountRequest::Current, token.as_deref()).await
                {
                    ui.account.set(Some(account));
                }
            }
            Err(error) => {
                outcome = Err(error.clone());
                ui.status.set(error.clone());
                if matches!(command, AccountRequest::Logout) {
                    clear_local(ui).await;
                    ui.status.set(thiscord_frontend::localized_format!(
                        crate::i18n::language(),
                        "Cleared this window's session. Server logout was not confirmed: {error}",
                        error = crate::i18n::message(error)
                    ));
                }
            }
        }
        ui.busy.set(false);
        outcome
    })
}
fn device_name() -> &'static str {
    if client::desktop() {
        "Thiscord desktop"
    } else if client::admin_page() {
        crate::i18n::t("Thiscord admin browser")
    } else {
        crate::i18n::t("Thiscord web")
    }
}
/// Browsers report the on-screen keyboard through the visual viewport. Narrow
/// layouts size the shell to it so the composer stays above the keyboard.
fn track_visual_viewport() {
    use wasm_bindgen::{JsCast, prelude::Closure};
    let Some(viewport) = js_sys::Reflect::get(&window(), &"visualViewport".into())
        .ok()
        .filter(|v| v.is_object())
    else {
        return;
    };
    let update = {
        let viewport = viewport.clone();
        move || {
            if let Some(height) = js_sys::Reflect::get(&viewport, &"height".into())
                .ok()
                .and_then(|v| v.as_f64())
                && let Some(root) = document()
                    .document_element()
                    .and_then(|root| root.dyn_into::<web_sys::HtmlElement>().ok())
            {
                // CSSOM, not a `style` attribute: the web CSP forbids inline styles.
                let _ = root
                    .style()
                    .set_property("--viewport-height", &format!("{height}px"));
            }
        }
    };
    update();
    let listener = Closure::<dyn FnMut()>::new(update);
    let target: web_sys::EventTarget = viewport.unchecked_into();
    let _ = target.add_event_listener_with_callback("resize", listener.as_ref().unchecked_ref());
    // The app shell lives for the whole page.
    listener.forget();
}
thread_local! {
    /// Bumped by every Google attempt and cancellation, so a start that was
    /// still in flight when the user cancelled never opens the browser.
    static GOOGLE_ATTEMPT: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}
fn next_google_attempt() -> u64 {
    GOOGLE_ATTEMPT.with(|attempt| {
        attempt.set(attempt.get().wrapping_add(1));
        attempt.get()
    })
}
fn cancel_google(ui: Ui) {
    next_google_attempt();
    let ticket = ui.ticket.get_untracked();
    ui.ticket.set(None);
    ui.authorization_url.set(None);
    ui.status.set("Google sign-in cancelled".into());
    leptos::task::spawn_local(async move {
        if let Some(ticket) = ticket {
            let _ = client::request(&AccountRequest::GoogleCancel { ticket }, None).await;
        }
        if client::desktop() {
            let _ = client::native::<()>("cancel_google", serde_json::json!({})).await;
        }
    });
}
/// What the desktop loopback received (`native_account::Received`): the
/// completion secret, or none for a failure notification. Kept only in memory
/// for this attempt; deliberately not `Debug`.
#[derive(serde::Deserialize)]
struct LoopbackReceived {
    completion: Option<String>,
}
fn google(ui: Ui, purpose: GooglePurpose) {
    if ui.busy.get_untracked() {
        return;
    }
    ui.busy.set(true);
    leptos::task::spawn_local(async move {
        let result = google_attempt(ui, purpose, None).await;
        ui.busy.set(false);
        if let Err(error) = result {
            ui.status.set(error);
        }
    });
}
/// One Google attempt in the system browser, cleaned up however it ends.
/// `Ok(true)` once Google finished it, `Ok(false)` when it was cancelled.
/// Does not take `ui.busy`, so the identity prompt can run it while the
/// action that needed it waits. `bound` names the session an identity prompt
/// confirms for, so a web cookie replaced meanwhile is refused (`send_bound`).
async fn google_attempt(
    ui: Ui,
    purpose: GooglePurpose,
    bound: Option<thiscord_shared::SessionId>,
) -> Result<bool, String> {
    ui.status.set("Preparing Google sign-in…".into());
    // What this attempt owns, so its cleanup never touches a newer attempt's
    // ticket or desktop callback.
    let attempt = std::cell::Cell::new(next_google_attempt());
    let own = std::cell::RefCell::new(None::<String>);
    {
        let result = async {
            let token = ui.token.get_untracked();
            // `Some` after the user confirmed: the session the server refused.
            let mut retry: Option<Option<thiscord_shared::SessionId>> = None;
            let (authorization_url, ticket) = loop {
                let callback = if client::desktop() {
                    Some(client::native::<String>("prepare_google", serde_json::json!({})).await?)
                } else {
                    None
                };
                let start = AccountRequest::GoogleStart {
                    purpose,
                    callback,
                    device: device_name().into(),
                };
                match client::send_bound(
                    thiscord_shared::account::ACCOUNT_PATH,
                    &start,
                    token.as_deref(),
                    retry.flatten().or(bound),
                )
                .await
                {
                    Ok(AccountResponse::GoogleStarted {
                        authorization_url,
                        ticket,
                    }) => break (authorization_url, ticket),
                    Ok(_) => return Err("Unexpected Google response".to_string()),
                    // Linking needs recent reauthentication. Confirming with Google
                    // replaces this attempt's desktop callback, so start over with a
                    // fresh one instead of resending the old request, bound to the
                    // refused session like any other retry.
                    Err(refusal) if refusal.reauthenticate && retry.is_none() => {
                        match client::confirm_identity(refusal.session).await {
                            Some(true) => {
                                // A Google confirmation ran its own attempt.
                                retry = Some(refusal.session);
                                attempt.set(next_google_attempt());
                            }
                            Some(false) => return Err(client::NOT_CONFIRMED.to_string()),
                            None => return Err(refusal.message),
                        }
                        ui.status.set("Preparing Google sign-in…".into());
                    }
                    Err(refusal) if refusal.reauthenticate => {
                        return Err(client::CONFIRMATION_LAPSED.to_string());
                    }
                    Err(refusal) => return Err(refusal.message),
                }
            };
            own.replace(Some(ticket.clone()));
            if GOOGLE_ATTEMPT.with(std::cell::Cell::get) != attempt.get() {
                // Cancelled while starting: cleanup releases the ticket instead
                // of opening Google.
                return Ok(false);
            }
            ui.ticket.set(Some(ticket.clone()));
            if client::desktop() {
                client::native::<()>(
                    "open_google",
                    serde_json::json!({"authorizationUrl":authorization_url}),
                )
                .await?;
            } else {
                // Browsers may still treat this as part of the click. Popup
                // blockers (and mobile Safari) keep the visible link instead.
                client::open_tab(&authorization_url);
                ui.authorization_url.set(Some(authorization_url));
            }
            ui.status
                .set("Finish signing in with Google in your browser".into());
            // A desktop attempt redeems only with the one-time completion secret
            // that the backend sends to this app's loopback after the Google step,
            // so it waits for the loopback before asking. Browser attempts are
            // bound by their cookie and poll with the ticket alone.
            let mut notified = !client::desktop();
            let mut completion = None;
            // `Some` after the user confirmed during redemption (see below).
            let mut completed: Option<Option<thiscord_shared::SessionId>> = None;
            for _ in 0..150 {
                gloo_timers::future::TimeoutFuture::new(2000).await;
                if ui.ticket.get_untracked().as_deref() != Some(&ticket) {
                    return Ok(false);
                }
                if !notified {
                    let Some(received) = client::native::<Option<LoopbackReceived>>(
                        "google_callback",
                        serde_json::json!({}),
                    )
                    .await?
                    else {
                        continue;
                    };
                    notified = true;
                    completion = received.completion;
                }
                let response = client::send_bound(
                    thiscord_shared::account::ACCOUNT_PATH,
                    &AccountRequest::GoogleComplete {
                        ticket: ticket.clone(),
                        completion: completion.clone(),
                    },
                    None,
                    completed.flatten().or(bound),
                )
                .await;
                // Linking checks recent reauthentication again when it is
                // applied. The prompt runs here rather than inside a generic
                // request, so that a Google confirmation (its own attempt with
                // its own ticket) cannot make this attempt look cancelled: once
                // confirmed, this attempt takes its ticket back and redeems it
                // again, bound to the refused session like any other retry.
                let response = match response {
                    Err(refusal) if refusal.reauthenticate && completed.is_none() => {
                        match client::confirm_identity(refusal.session).await {
                            Some(true) => {
                                completed = Some(refusal.session);
                                attempt.set(next_google_attempt());
                                ui.ticket.set(Some(ticket.clone()));
                                ui.status
                                    .set("Finish signing in with Google in your browser".into());
                                continue;
                            }
                            Some(false) => Err(client::NOT_CONFIRMED.to_string()),
                            None => Err(refusal.message),
                        }
                    }
                    Err(refusal) if refusal.reauthenticate => {
                        Err(client::CONFIRMATION_LAPSED.to_string())
                    }
                    other => other.map_err(|refusal| refusal.message),
                };
                // Cancellation can arrive while redemption is in flight. Never install
                // a late session; revoke it if the backend already issued one.
                if ui.ticket.get_untracked().as_deref() != Some(&ticket) {
                    if let Ok(AccountResponse::Session { session }) = response {
                        let _ =
                            client::request(&AccountRequest::Logout, Some(&session.token)).await;
                    }
                    return Ok(false);
                }
                match response? {
                    AccountResponse::Pending => {}
                    response => {
                        ui.ticket.set(None);
                        apply(ui, response).await;
                        if purpose != GooglePurpose::Login
                            && let Ok(AccountResponse::Account { account }) =
                                client::request(&AccountRequest::Current, token.as_deref()).await
                        {
                            ui.account.set(Some(account));
                        }
                        return Ok(true);
                    }
                }
            }
            Err("Google sign-in timed out. Try again".to_string())
        }
        .await;
        // Release only this attempt's ticket (a redeemed one is already gone),
        // and clear the shared state only while it is still this attempt's.
        if let Some(ticket) = own.take() {
            if ui.ticket.get_untracked().as_deref() == Some(&ticket) {
                ui.ticket.set(None);
                ui.authorization_url.set(None);
            }
            if !matches!(result, Ok(true)) {
                let _ = client::request(&AccountRequest::GoogleCancel { ticket }, None).await;
            }
        }
        // The desktop loopback serves one attempt at a time; a newer attempt
        // (or the cancel that bumped the counter) owns it now.
        if client::desktop() && GOOGLE_ATTEMPT.with(std::cell::Cell::get) == attempt.get() {
            let _ = client::native::<()>("cancel_google", serde_json::json!({})).await;
        }
        result
    }
}
#[component]
fn Field(
    label: &'static str,
    value: RwSignal<String>,
    #[prop(default = "text")] kind: &'static str,
    #[prop(default = "off")] autocomplete: &'static str,
) -> impl IntoView {
    view! { <label class="field"><span class="field-label">{move || crate::i18n::t(label)}</span>
        <input class="field-input"
            type=kind autocomplete=autocomplete prop:value=move ||value.get() on:input=move |event|value.set(event_target_value(&event)) />
    </label> }
}
#[component]
fn StatusNotice(ui: Ui) -> impl IntoView {
    let visible = RwSignal::new(false);
    let generation = RwSignal::new(0_u64);
    Effect::new(move |_| {
        let message = ui.status.get();
        let current = generation.get_untracked().wrapping_add(1);
        generation.set(current);
        visible.set(!message.is_empty());
        leptos::task::spawn_local(async move {
            gloo_timers::future::TimeoutFuture::new(5000).await;
            if generation.try_get_untracked() == Some(current) {
                visible.set(false);
            }
        });
    });
    view! {
        <Show when=move || visible.get()>
            <div class="app-toast">
                <p class="min-w-0 flex-1" role="status" aria-live="polite">{move || crate::i18n::message(ui.status.get())}</p>
                <button class="icon-button" aria-label=move || crate::i18n::t("Dismiss notification") on:click=move |_| visible.set(false)><icons::Icon kind=icons::Glyph::Close/></button>
            </div>
        </Show>
    }
}
/// Startup session restore (desktop saved session, web cookie).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Restore {
    Done,
    Loading,
    /// Desktop: the saved session could not be checked; retrying.
    Unreachable,
}
/// Requests from the unreachable screen to the desktop restore loop.
#[derive(Clone, Copy)]
struct RestoreRetry {
    now: StoredValue<bool>,
    /// The user chose to sign in with another account.
    abandon: StoredValue<bool>,
    token: StoredValue<Option<String>>,
}
/// Rotates the saved desktop session. Only a definitive rejection leads to
/// the login form; unreachable servers are retried with backoff.
async fn restore_desktop(ui: Ui, restoring: RwSignal<Restore>, retry: RestoreRetry, token: String) {
    use futures_util::future::{Either, select};
    use thiscord_frontend::session_restore::{Refused, refused, retry_delay_ms};
    retry.token.set_value(Some(token.clone()));
    // Without a change notification the screen would rebuild (losing focus).
    let unreachable = move || {
        if restoring.get_untracked() != Restore::Unreachable {
            restoring.set(Restore::Unreachable);
        }
    };
    let mut attempt = 0;
    // The chat connects while the session is renewed; the new token follows on it.
    chat::open_early();
    loop {
        retry.now.set_value(false);
        let request = Box::pin(client::send_once::<_, AccountResponse>(
            thiscord_shared::account::ACCOUNT_PATH,
            &AccountRequest::Rotate,
            Some(&token),
        ));
        // A silently dropped connection can take minutes to fail. Offer Retry
        // and another account meanwhile, but keep awaiting this request: a
        // resend after the server already rotated would replay the old token
        // and revoke the session.
        let result = match select(
            request,
            Box::pin(gloo_timers::future::TimeoutFuture::new(10_000)),
        )
        .await
        {
            Either::Left((result, _)) => result,
            Either::Right((_, request)) => {
                if !restoring.is_disposed() {
                    unreachable();
                }
                request.await
            }
        };
        if restoring.is_disposed() {
            return;
        }
        if retry.abandon.get_value() {
            // The user chose another account meanwhile: end a session that
            // was just issued instead of signing it in.
            if let Ok(AccountResponse::Session { session }) = result {
                let _ = client::request(&AccountRequest::Logout, Some(&session.token)).await;
            }
            return;
        }
        let refusal = match result {
            Ok(response) => {
                // Remove the account choice before `apply` awaits the keyring.
                restoring.set(Restore::Loading);
                apply(ui, response).await;
                return;
            }
            Err(refusal) => refusal,
        };
        if refused(refusal.code) == Refused::SignIn {
            if refusal.code == Some(thiscord_shared::ErrorCode::Unauthorized) {
                // Revoked or expired: the next launch need not try it again.
                let _ = client::persist(None).await;
            }
            ui.status.set(thiscord_frontend::localized_format!(
                crate::i18n::language(),
                "Could not restore session: {error}. Sign in to continue",
                error = crate::i18n::message(refusal.message)
            ));
            return;
        }
        attempt += 1;
        // Stays on this screen across retries instead of flashing the splash.
        unreachable();
        let deadline = js_sys::Date::now() + f64::from(retry_delay_ms(attempt));
        while js_sys::Date::now() < deadline && !retry.now.get_value() {
            gloo_timers::future::TimeoutFuture::new(250).await;
            if restoring.is_disposed() || retry.abandon.get_value() {
                return;
            }
        }
    }
}
#[component]
fn Unreachable(ui: Ui, restoring: RwSignal<Restore>, retry: RestoreRetry) -> impl IntoView {
    view! {
        <main class="flex min-h-dvh flex-col items-center justify-center gap-4 px-4 text-center text-white/60">
            <crate::brand::BrandMark class="h-12 w-12 text-brand"/>
            <p role="status" class="text-white">{move || crate::i18n::t("Can’t reach Thiscord. Retrying…")}</p>
            <p class="text-sm">{move || crate::i18n::t("You’re still signed in. Check your connection; Thiscord keeps trying.")}</p>
            <div class="flex flex-wrap justify-center gap-2">
                <button class="rounded bg-brand px-4 py-2 text-white" on:click=move |_| retry.now.set_value(true)>{move || crate::i18n::t("Retry")}</button>
                <button class="rounded bg-white/10 px-4 py-2 text-white" on:click=move |_| {
                    retry.abandon.set_value(true);
                    restoring.set(Restore::Done);
                    ui.busy.set(false);
                    // Forget the saved session; end it on the server if reachable.
                    let token = retry.token.get_value();
                    leptos::task::spawn_local(async move {
                        let _ = client::persist(None).await;
                        if let Some(token) = token {
                            let _ = client::request(&AccountRequest::Logout, Some(&token)).await;
                        }
                    });
                }>{move || crate::i18n::t("Sign in with another account")}</button>
            </div>
        </main>
    }
}
#[component]
pub fn App() -> impl IntoView {
    let ui = Ui {
        confirm: dialog::Confirmations::new(),
        keyboard: keyboard::State::new(),
        invites: invites::State::new(),
        bot_target: RwSignal::new(None),
        friends: friends::State::new(),
        members: members::State::new(),
        notifications: notifications::State::new(),
        audio_control: Default::default(),
        updates: RwSignal::new(Default::default()),
        activity: RwSignal::new(Default::default()),
        update_error: RwSignal::new(String::new()),
        audio: RwSignal::new(Default::default()),
        audio_saving: RwSignal::new(false),
        audio_revision: RwSignal::new(0),
        audio_status: RwSignal::new(None),
        voice: RwSignal::new(Default::default()),
        voice_location: RwSignal::new(None),
        voice_joining: RwSignal::new(false),
        active_stream: RwSignal::new(None),
        selected_channel: RwSignal::new(None),
        sidebar_preferences: RwSignal::new(Default::default()),
        context_menu: RwSignal::new(None),
        context_generation: RwSignal::new(0),
        role_target: RwSignal::new(None),
        permission_channel: RwSignal::new(None),
        voice_roster: RwSignal::new(vec![]),
        socket_status: RwSignal::new(chat::ConnectionStatus::Offline),
        chat_epoch: RwSignal::new(0),
        recent_channels: StoredValue::new(Default::default()),
        active_chat: RwSignal::new(None),
        chat_jump: RwSignal::new(None),
        drafts: StoredValue::new(Default::default()),
        unread: RwSignal::new(vec![]),
        guilds: RwSignal::new(vec![]),
        server: RwSignal::new(None),
        navigation: RwSignal::new(Default::default()),
        server_error: RwSignal::new(String::new()),
        server_refresh: RwSignal::new(0),
        can_create_server: RwSignal::new(false),
        instance_access: RwSignal::new(None),
        moderation_target: RwSignal::new(None),
        account: RwSignal::new(None),
        token: RwSignal::new(None),
        status: RwSignal::new("Welcome to Thiscord".into()),
        busy: RwSignal::new(false),
        page: RwSignal::new("login"),
        settings_dirty: RwSignal::new(false),
        settings_pending: RwSignal::new(None),
        sessions: RwSignal::new(vec![]),
        ticket: RwSignal::new(None),
        authorization_url: RwSignal::new(None),
        mobile_content: RwSignal::new(false),
    };
    let enlarge = crate::avatar::Enlarge(RwSignal::new(None));
    provide_context(enlarge);
    if crate::account_client::admin_page() {
        return view! {
            <tooltip::Host/><context_menu::Host ui=ui/><voice_bots::Host ui=ui/><dialog::ConfirmHost ui=ui/><reauth::Host ui=ui/><dialog::AvatarHost enlarge/>
            <Show when=move ||ui.account.get().is_some() fallback=move ||view!{<login::Login ui=ui admin=true/>}>
                <admin::Dashboard ui=ui/>
            </Show>
        }.into_any();
    }
    // Saved sessions are restored behind a splash; the login form appears only
    // once sign-in is known to be needed.
    let restoring = RwSignal::new(if client::desktop() || client::web_app() {
        Restore::Loading
    } else {
        Restore::Done
    });
    message_content::install(ui);
    if client::desktop() {
        window::install_zoom();
    }
    let retry = RestoreRetry {
        now: StoredValue::new(false),
        abandon: StoredValue::new(false),
        token: StoredValue::new(None),
    };
    if client::desktop() {
        ui.busy.set(true);
        leptos::task::spawn_local(async move {
            match client::native::<Option<String>>("load_session", serde_json::json!({})).await {
                Ok(Some(token)) => restore_desktop(ui, restoring, retry, token).await,
                Ok(None) => {}
                Err(error) => ui.status.set(error),
            }
            if !restoring.is_disposed() && !retry.abandon.get_value() {
                restoring.set(Restore::Done);
                ui.busy.set(false);
            }
        });
    }
    if client::web_app() {
        track_visual_viewport();
        invites::receive_fragment(ui);
        window_event_listener(leptos::ev::hashchange, move |_| {
            invites::receive_fragment(ui)
        });
        // Someone was signed in here last time: ask for what comes next as well.
        let expected = recall::last_account();
        if let Some(account) = expected {
            servers::launch(account);
        }
        leptos::task::spawn_local(async move {
            let restored = client::restore_cookie_session().await;
            let account = restored
                .as_ref()
                .ok()
                .and_then(Option::as_ref)
                .map(|a| a.id);
            if account.is_none() || account != expected {
                servers::discard_launch();
            }
            match restored {
                Ok(Some(account)) => {
                    recall::remember_account(Some(account.id));
                    servers::reset_session(ui);
                    ui.token.set(Some(String::new()));
                    ui.account.set(Some(account));
                    ui.page.set("servers");
                    ui.status.set(String::new());
                }
                Ok(None) => {}
                Err(error) => ui.status.set(thiscord_frontend::localized_format!(
                    crate::i18n::language(),
                    "Could not restore session: {error}. Sign in to continue",
                    error = crate::i18n::message(error)
                )),
            }
            restoring.set(Restore::Done);
        });
    }
    recall::track(ui);
    back::track(ui);
    // Selecting a channel or conversation opens it on phones, unless the app
    // chose it (a server opening at its remembered channel).
    let opened = Memo::new(move |_| {
        (
            ui.selected_channel.with(|c| c.as_ref().map(|c| c.id)),
            ui.friends.selected.get(),
        )
    });
    Effect::new(move |previous: Option<()>| {
        let (channel, conversation) = opened.get();
        let quiet = recall::quiet(channel);
        if previous.is_some() && !quiet && (channel.is_some() || conversation.is_some()) {
            ui.mobile_content.set(true);
        }
    });
    // Pending accounts (unverified email) see only the verification step.
    let verified = Memo::new(move |_| {
        ui.account
            .with(|a| a.as_ref().is_some_and(|a| a.email_verified))
    });
    view! {
        <tooltip::Host/><context_menu::Host ui=ui/><voice_bots::Host ui=ui/><dialog::ConfirmHost ui=ui/><reauth::Host ui=ui/><dialog::AvatarHost enlarge/>
        <invites::Host ui=ui/><nickname::Host ui=ui/>
        <updates::Host ui=ui/><activity::Host ui=ui/>
        <notifications::Host ui=ui/>
        <Show when=move ||ui.account.get().is_some() fallback=move ||view!{
            {move || match restoring.get() {
                Restore::Done => view!{<login::Login ui=ui/>}.into_any(),
                Restore::Loading => view!{
                    <main class="flex min-h-dvh flex-col items-center justify-center gap-4 text-white/60" aria-busy="true">
                        <crate::brand::BrandMark class="h-12 w-12 animate-pulse text-brand"/>
                        <p role="status">{move || crate::i18n::t("Loading Thiscord…")}</p>
                    </main>
                }.into_any(),
                Restore::Unreachable => view!{<Unreachable ui restoring retry/>}.into_any(),
            }}
        }>
        <Show when=move || verified.get() fallback=move || view! {<verify::Gate ui=ui/>}>
        <a class="skip-link" href="#app-content" on:click=move |e| {
            // Focus the region instead of navigating, so the URL fragment stays free for invites.
            e.prevent_default();
            if let Some(main) = document().get_element_by_id("app-content").and_then(|m| wasm_bindgen::JsCast::dyn_into::<web_sys::HtmlElement>(m).ok()) { let _ = main.focus(); }
        }>{move || crate::i18n::t("Skip to content")}</a>
        <div class="app-shell" class:in-voice=move ||ui.voice.with(|v| v.channel_id.is_some())
            class:in-huddle=move || huddles::status_shown(ui)
            class:recording-audio=move || ui.audio_status.with(|s| s.as_ref().and_then(|s| s.recording.as_ref()).is_some_and(|r| r.active))
            class:mobile-content=move ||mobile_content(ui)>
        <h1 class="sr-only">"Thiscord"</h1>
        <keyboard::Host ui=ui/>
        <servers::ServerRail ui=ui/>
        <audio::AudioHost ui=ui/>
        <chat::ChatHost ui=ui/>
        <friends::Host ui=ui/>
        <main id="app-content" tabindex="-1" class="app-main">
            <StatusNotice ui=ui/>
            <div class="min-h-0 min-w-0 flex-1"><servers::ServerHome ui=ui/></div>
        </main>
        <settings::Host ui=ui/>
        <audio::VoiceBar ui=ui/>
        </div>
        </Show>
        </Show>
    }
    .into_any()
}
