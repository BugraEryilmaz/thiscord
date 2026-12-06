//! In-place identity confirmation. Changing a password, login method, ownership
//! or instance roles needs recent reauthentication (docs/accounts.md). When the
//! server refuses a request for that reason (`ApiError::reauthenticate`),
//! `account_client` asks this prompt for the password or Google, and on success
//! retries the same request once, so the action the user started just finishes.
use super::{Ui, client};
use leptos::prelude::*;
use std::{cell::Cell, rc::Rc};
use thiscord_shared::{
    ErrorCode,
    account::{ACCOUNT_PATH, AccountRequest, AccountResponse, GooglePurpose, IdentityProvider},
};

const WRONG_PASSWORD: &str = "That password isn’t right. Try again.";
const SESSION_ENDED: &str = "You’re signed out on this device, so this can’t be confirmed. Sign in again, then try the change once more.";

#[component]
pub(super) fn Host(ui: Ui) -> impl IntoView {
    let dialog = NodeRef::<leptos::html::Dialog>::new();
    let field = NodeRef::<leptos::html::Input>::new();
    let open = RwSignal::new(false);
    let password = RwSignal::new(String::new());
    let error = RwSignal::new(String::new());
    let busy = RwSignal::new(false);
    let google = RwSignal::new(false);
    // The session itself ended: confirming cannot help, signing in again can.
    let ended = RwSignal::new(false);
    // Requests waiting for this prompt; all share its outcome.
    let waiting = StoredValue::new_local(Vec::<Rc<Cell<Option<bool>>>>::new());
    let confirmed = StoredValue::new(false);
    // Each opening of the prompt is its own round: a verification still in
    // flight when the prompt closes never confirms a later one.
    let round = StoredValue::new(0_u64);
    // The session the server refused, which the confirmation names like the
    // retry does, so a cookie replaced in another tab is never confirmed.
    let bound = StoredValue::new(None::<thiscord_shared::SessionId>);
    let has = move |provider: IdentityProvider| {
        ui.account
            .with(|a| a.as_ref().is_some_and(|a| a.identities.contains(&provider)))
    };

    let prompt = move |session: Option<thiscord_shared::SessionId>| {
        let outcome = Rc::new(Cell::new(None));
        waiting.update_value(|w| w.push(outcome.clone()));
        // A second request while the prompt is open shares it; reopening would
        // clear what the person is typing. Its retry is still bound to its own
        // refused session, so the server refuses it if that one differs.
        if !open.get_untracked() {
            bound.set_value(session);
            open.set(true);
        }
        Box::pin(async move {
            loop {
                if let Some(result) = outcome.get() {
                    return result;
                }
                gloo_timers::future::TimeoutFuture::new(50).await;
            }
        }) as std::pin::Pin<Box<dyn std::future::Future<Output = bool>>>
    };
    client::set_reauthenticator(Some(Rc::new(prompt)));
    super::dialog::track_focus();
    on_cleanup(move || {
        client::set_reauthenticator(None);
        // Requests still waiting (for example, after signing out) give up.
        for outcome in waiting.try_update_value(std::mem::take).unwrap_or_default() {
            outcome.set(Some(false));
        }
    });

    Effect::new(move |_| {
        let Some(element) = dialog.get() else {
            return;
        };
        if open.get() {
            password.set(String::new());
            error.set(String::new());
            ended.set(false);
            confirmed.set_value(false);
            super::dialog::open(&element);
            if let Some(input) = field.get_untracked() {
                let _ = input.focus();
            }
        } else if element.open() {
            element.close();
        }
    });
    let finish = move |result: bool| {
        confirmed.set_value(result);
        open.set(false);
    };
    let ended_signal = ended;
    let submit = move |event: leptos::ev::SubmitEvent| {
        event.prevent_default();
        let value = password.get_untracked();
        if value.is_empty() || busy.get_untracked() {
            return;
        }
        busy.set(true);
        error.set(String::new());
        let token = ui.token.get_untracked();
        let mine = round.get_value();
        leptos::task::spawn_local(async move {
            let result = client::send_bound::<_, AccountResponse>(
                ACCOUNT_PATH,
                &AccountRequest::Reauthenticate { password: value },
                token.as_deref(),
                bound.get_value(),
            )
            .await;
            // The server answers a wrong password and a session that ended
            // the same way (401); ask whether the session is still signed in
            // to tell them apart.
            let ended = match &result {
                Err(refusal) if refusal.code == Some(ErrorCode::Unauthorized) => {
                    client::send_once::<_, AccountResponse>(
                        ACCOUNT_PATH,
                        &AccountRequest::Current,
                        token.as_deref(),
                    )
                    .await
                    .is_err_and(|current| current.code == Some(ErrorCode::Unauthorized))
                }
                _ => false,
            };
            if round.try_get_value() != Some(mine) {
                return;
            }
            busy.set(false);
            match result {
                Ok(_) => finish(true),
                Err(refusal) => {
                    password.set(String::new());
                    // A wrong password is the usual case: say so plainly,
                    // without the request id other refusals carry. A session
                    // that ended cannot be confirmed: say what to do instead;
                    // the change and its draft stay where they are.
                    ended_signal.set(ended);
                    error.set(if ended {
                        SESSION_ENDED.into()
                    } else if refusal.code == Some(ErrorCode::Unauthorized) {
                        WRONG_PASSWORD.into()
                    } else {
                        refusal.message
                    });
                    // The field is re-enabled on the next render; focus it then.
                    request_animation_frame(move || {
                        if let Some(input) = field.get_untracked() {
                            let _ = input.focus();
                        }
                    });
                }
            }
        });
    };
    let with_google = move |_| {
        if busy.get_untracked() {
            return;
        }
        busy.set(true);
        google.set(true);
        error.set(String::new());
        let mine = round.get_value();
        leptos::task::spawn_local(async move {
            let result =
                super::google_attempt(ui, GooglePurpose::Reauthenticate, bound.get_value()).await;
            if round.try_get_value() != Some(mine) {
                return;
            }
            busy.set(false);
            google.set(false);
            match result {
                Ok(true) => finish(true),
                Ok(false) => {}
                Err(message) => error.set(message),
            }
        });
    };
    let cancel = move || {
        if google.get_untracked() {
            super::cancel_google(ui);
        }
        finish(false);
    };
    // Leaves the dead session for the sign-in screen; the change was not made.
    let sign_in_again = move |_| {
        finish(false);
        leptos::task::spawn_local(super::clear_local(ui));
    };
    view! {
        <dialog node_ref=dialog class="context-dialog reauth-dialog" aria-labelledby="reauth-title" aria-describedby="reauth-detail"
            aria-busy=move || busy.get().to_string()
            on:click=move |e| super::dialog::dismiss_outside(e, dialog, busy.get_untracked())
            on:keydown=move |e: leptos::ev::KeyboardEvent| if e.key() == "Tab" { super::dialog::wrap_tab(&e); }
            on:cancel=move |e: web_sys::Event| { e.prevent_default(); cancel(); }
            on:close=move |_| {
                round.update_value(|r| *r += 1);
                busy.set(false);
                google.set(false);
                open.set(false);
                password.set(String::new());
                let result = confirmed.get_value();
                for outcome in waiting.try_update_value(std::mem::take).unwrap_or_default() {
                    outcome.set(Some(result));
                }
            }>
            <div class="reauth-icon" aria-hidden="true"><super::icons::Icon kind=super::icons::Glyph::Lock/></div>
            <h2 id="reauth-title" class="text-xl font-semibold">{move || crate::i18n::t("Confirm it’s you")}</h2>
            <p id="reauth-detail" class="mt-2 text-sm text-white/70">{move || if has(IdentityProvider::Password) {
                crate::i18n::t("This change needs your password. Once you confirm, Thiscord finishes it for you, and you won’t be asked again for five minutes.")
            } else {
                crate::i18n::t("This change needs you to confirm with Google. Once you do, Thiscord finishes it for you, and you won’t be asked again for five minutes.")
            }}</p>
            <form class="mt-4 space-y-3" on:submit=submit>
                <Show when=move || has(IdentityProvider::Password)>
                    <label class="settings-field"><span>{move || crate::i18n::t("Current password")}</span>
                        <input node_ref=field class="field-input" type="password" autocomplete="current-password" disabled=move || busy.get()
                            prop:value=move || password.get() on:input=move |e| password.set(event_target_value(&e))/></label>
                </Show>
                <Show when=move || google.get()>
                    <p class="text-sm text-white/70" role="status">{move || crate::i18n::t("Finish confirming with Google in your browser…")}
                        {move || ui.authorization_url.get().map(|url| view! { " " <a class="settings-link" href=url target="_blank" rel="noopener noreferrer">{move || crate::i18n::t("Open Google")}</a> })}</p>
                </Show>
                <p class="text-sm text-red-300" role="alert">{move || crate::i18n::message(error.get())}</p>
                <div class="settings-actions reauth-actions">
                    <Show when=move || has(IdentityProvider::Google)>
                        <button type="button" class="settings-secondary reauth-google" disabled=move || busy.get() on:click=with_google>{move || crate::i18n::t("Confirm with Google")}</button>
                    </Show>
                    <button type="button" class="settings-secondary" on:click=move |_| cancel()>{move || crate::i18n::t("Cancel")}</button>
                    <Show when=move || ended.get()>
                        <button type="button" class="settings-primary" on:click=sign_in_again>{move || crate::i18n::t("Sign in again")}</button>
                    </Show>
                    <Show when=move || has(IdentityProvider::Password) && !ended.get()>
                        <button type="submit" class="settings-primary" disabled=move || busy.get() || password.get().is_empty()>
                            {move || if busy.get() && !google.get() { crate::i18n::t("Checking…") } else { crate::i18n::t("Confirm and continue") }}
                        </button>
                    </Show>
                </div>
            </form>
        </dialog>
    }
}
