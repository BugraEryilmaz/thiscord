use gloo_net::http::Request;
use thiscord_shared::{ApiError, ErrorCode, account::*};
use wasm_bindgen::prelude::*;

pub fn admin_page() -> bool {
    !desktop()
        && web_sys::window()
            .and_then(|w| w.location().pathname().ok())
            .is_some_and(|p| p == "/admin" || p.starts_with("/admin/"))
}
/// The browser web client (served at `/app`, or by `trunk serve` with its API
/// proxy). It is same-origin with the API and authenticates with an HttpOnly
/// session cookie, so it never holds a readable session token.
pub fn web_app() -> bool {
    !desktop() && !admin_page()
}
/// Empty for same-origin browser pages (web client and admin dashboard); the
/// desktop uses the compile-time `THISCORD_API_URL`.
pub fn api_base() -> &'static str {
    if desktop() {
        option_env!("THISCORD_API_URL")
            .unwrap_or("http://localhost:3000")
            .trim_end_matches('/')
    } else {
        ""
    }
}
/// Absolute HTTP(S) origin of the API, for links shown to users.
pub fn public_base() -> String {
    if api_base().is_empty() {
        web_sys::window()
            .and_then(|w| w.location().origin().ok())
            .unwrap_or_default()
    } else {
        api_base().to_owned()
    }
}
/// WS(S) origin of the API for socket URLs.
pub fn socket_base() -> String {
    public_base().replacen("http", "ws", 1)
}

#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(catch, js_namespace = ["__TAURI__", "core"], js_name = invoke)]
    async fn native_invoke(command: &str, args: JsValue) -> Result<JsValue, JsValue>;
}
pub fn desktop() -> bool {
    js_sys::Reflect::has(&js_sys::global(), &JsValue::from_str("__TAURI__")).unwrap_or(false)
}
/// Desktop-only integrations. Browsers have no `__TAURI__` global, so web pages
/// fail closed here instead of calling into a missing namespace.
pub async fn native<T: serde::de::DeserializeOwned>(
    command: &str,
    args: serde_json::Value,
) -> Result<T, String> {
    if !desktop() {
        return Err("Available in the desktop app".into());
    }
    let value = native_invoke(
        command,
        serde_wasm_bindgen::to_value(&args).map_err(|_| "Invalid command")?,
    )
    .await
    .map_err(|e| {
        e.as_string()
            .unwrap_or_else(|| "Desktop integration failed".into())
    })?;
    serde_wasm_bindgen::from_value(value).map_err(|_| "Invalid desktop response".into())
}

#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(catch, js_namespace = ["__TAURI__", "event"], js_name = listen)]
    async fn event_listen(name: &str, callback: &js_sys::Function) -> Result<JsValue, JsValue>;
}
pub struct EventListener {
    unlisten: js_sys::Function,
    _callback: Closure<dyn FnMut(JsValue)>,
}
impl Drop for EventListener {
    fn drop(&mut self) {
        let _ = self.unlisten.call0(&JsValue::NULL);
    }
}
pub async fn listen<T: serde::de::DeserializeOwned + 'static>(
    name: &str,
    mut callback: impl FnMut(T) + 'static,
) -> Result<EventListener, String> {
    if !desktop() {
        return Err("Available in the desktop app".into());
    }
    let callback = Closure::wrap(Box::new(move |event: JsValue| {
        if let Ok(payload) = js_sys::Reflect::get(&event, &JsValue::from_str("payload"))
            && let Ok(value) = serde_wasm_bindgen::from_value(payload)
        {
            callback(value);
        }
    }) as Box<dyn FnMut(JsValue)>);
    let unlisten = event_listen(name, callback.as_ref().unchecked_ref())
        .await
        .map_err(|_| "Desktop events unavailable")?
        .dyn_into()
        .map_err(|_| "Invalid desktop listener")?;
    Ok(EventListener {
        unlisten,
        _callback: callback,
    })
}
pub async fn request(
    command: &AccountRequest,
    token: Option<&str>,
) -> Result<AccountResponse, String> {
    api_request(ACCOUNT_PATH, command, token).await
}
/// Asks the user to confirm their identity for the refused session (named by
/// the server in `ApiError::session`); resolves `true` once they did.
pub type Reauthenticator = std::rc::Rc<
    dyn Fn(
        Option<thiscord_shared::SessionId>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = bool>>>,
>;
thread_local! {
    static REAUTHENTICATOR: std::cell::RefCell<Option<Reauthenticator>> =
        const { std::cell::RefCell::new(None) };
}
/// Installs (or removes) the in-place identity prompt used by [`api_request`].
pub fn set_reauthenticator(prompt: Option<Reauthenticator>) {
    REAUTHENTICATOR.with(|slot| *slot.borrow_mut() = prompt);
}
/// What a cancelled identity prompt reports instead of the server's refusal.
pub const NOT_CONFIRMED: &str = "Identity not confirmed, so nothing was changed.";
/// What a retry reports when the server still asks for confirmation after the
/// user confirmed (for example, it expired meanwhile). Nothing was changed.
pub const CONFIRMATION_LAPSED: &str =
    "Your confirmation is no longer valid for this change, so nothing was changed. Try again.";
/// A request the server (or the network) refused.
pub struct Refusal {
    pub message: String,
    /// Allowed after recent reauthentication; nothing was changed.
    pub reauthenticate: bool,
    /// The server's error code; `None` when the request never got an answer.
    pub code: Option<ErrorCode>,
    /// With `reauthenticate`: the session the server refused, which a web
    /// client's retry names so the server runs it only on that session.
    pub session: Option<thiscord_shared::SessionId>,
}
impl From<&str> for Refusal {
    fn from(message: &str) -> Self {
        Self {
            message: message.into(),
            reauthenticate: false,
            code: None,
            session: None,
        }
    }
}
/// Opens the in-place identity prompt for the refused `session`: the
/// confirmation itself is bound to it like the retry (see [`send_bound`]), so
/// a web cookie replaced meanwhile is never the one confirmed. `None` when no
/// prompt is installed.
pub async fn confirm_identity(session: Option<thiscord_shared::SessionId>) -> Option<bool> {
    let prompt = REAUTHENTICATOR.with(|slot| slot.borrow().clone())?;
    Some(prompt(session).await)
}
/// Sends once, without the identity prompt.
pub async fn send_once<T: serde::Serialize, R: serde::de::DeserializeOwned>(
    path: &str,
    command: &T,
    token: Option<&str>,
) -> Result<R, Refusal> {
    send_bound(path, command, token, None).await
}
/// Sends once, as a retry after confirmation of the refused `session`. Only the
/// web client's cookie can change between the refusal and the retry, so only
/// it names the session (`RETRY_SESSION_HEADER`); the server then refuses the
/// retry if it arrives on another one. Desktop and admin tokens are fixed.
pub async fn send_bound<T: serde::Serialize, R: serde::de::DeserializeOwned>(
    path: &str,
    command: &T,
    token: Option<&str>,
    session: Option<thiscord_shared::SessionId>,
) -> Result<R, Refusal> {
    let base = api_base();
    let mut request = Request::post(&format!("{}{path}", base.trim_end_matches('/')));
    if let Some(token) = bearer(token) {
        request = request.header("Authorization", &format!("Bearer {token}"));
    } else if let Some(session) = session.filter(|_| web_app()) {
        request = request.header(
            thiscord_shared::account::RETRY_SESSION_HEADER,
            &session.to_string(),
        );
    }
    if path == ACCOUNT_PATH && web_app() {
        // Sessions issued to this page become an HttpOnly cookie instead of a token.
        request = request.header(SESSION_MODE_HEADER, SESSION_MODE_COOKIE);
    }
    let response = request
        .json(command)
        .map_err(|_| "Invalid request")?
        .send()
        .await
        .map_err(|_| "Cannot reach Thiscord. Check your connection")?;
    if !response.ok() {
        let error = response
            .json::<ApiError>()
            .await
            .map_err(|_| "Server returned an invalid response")?;
        return Err(Refusal {
            message: crate::i18n::api_error(&error),
            reauthenticate: error.reauthenticate,
            code: Some(error.code),
            session: error.session,
        });
    }
    response
        .json()
        .await
        .map_err(|_| "Server returned an invalid response".into())
}
pub async fn api_request<T: serde::Serialize, R: serde::de::DeserializeOwned>(
    path: &str,
    command: &T,
    token: Option<&str>,
) -> Result<R, String> {
    // `Some` once the user confirmed: the session the server refused.
    let mut retry: Option<Option<thiscord_shared::SessionId>> = None;
    loop {
        match send_bound(path, command, token, retry.flatten()).await {
            Ok(response) => return Ok(response),
            // The server refused before changing anything, so after the user
            // confirms their identity the same request is sent once more, bound
            // to the refused session (see `send_bound`).
            Err(refusal) if refusal.reauthenticate && retry.is_none() => {
                match confirm_identity(refusal.session).await {
                    Some(true) => retry = Some(refusal.session),
                    Some(false) => return Err(NOT_CONFIRMED.into()),
                    None => return Err(refusal.message),
                }
            }
            Err(refusal) if refusal.reauthenticate => return Err(CONFIRMATION_LAPSED.into()),
            Err(refusal) => return Err(refusal.message),
        }
    }
}
/// Web client startup: the browser attaches the HttpOnly session cookie, if
/// any. `Ok(None)` means signed out (401) and is not an error.
pub async fn restore_cookie_session() -> Result<Option<Account>, String> {
    let response = Request::post(&format!("{}{ACCOUNT_PATH}", api_base()))
        .header(SESSION_MODE_HEADER, SESSION_MODE_COOKIE)
        .json(&AccountRequest::Current)
        .map_err(|_| "Invalid request")?
        .send()
        .await
        .map_err(|_| "Cannot reach Thiscord. Check your connection")?;
    if response.status() == 401 {
        return Ok(None);
    }
    if !response.ok() {
        let error = response
            .json::<ApiError>()
            .await
            .map_err(|_| "Server returned an invalid response")?;
        return Err(crate::i18n::api_error(&error));
    }
    match response.json().await {
        Ok(AccountResponse::Account { account }) => Ok(Some(account)),
        _ => Err("Server returned an invalid response".into()),
    }
}
/// The web client's signed-in marker is an empty token: its credential is the
/// HttpOnly cookie the browser attaches to same-origin requests. Only non-empty
/// tokens (desktop, admin dashboard) become an `Authorization` header.
pub fn bearer(token: Option<&str>) -> Option<&str> {
    token.filter(|token| !token.is_empty())
}
/// Session tokens live in the OS credential store on desktop. The web client's
/// cookie is set and cleared by the server, so there is nothing to persist.
pub async fn persist(token: Option<&str>) -> Result<(), String> {
    if desktop() {
        if let Some(token) = token {
            native("save_session", serde_json::json!({"token":token})).await
        } else {
            native("clear_session", serde_json::json!({})).await
        }
    } else {
        Ok(())
    }
}

/// Confirm a socket authentication failure with HTTP. Older servers can report
/// socket rate limits/service failures as Unauthorized; those remain retryable.
/// An empty token checks the web client's session cookie instead.
pub async fn session_rejected(token: &str) -> bool {
    let check = async {
        let mut request = Request::post(&format!("{}{ACCOUNT_PATH}", api_base()));
        if let Some(token) = bearer(Some(token)) {
            request = request.header("Authorization", &format!("Bearer {token}"));
        }
        let Ok(request) = request.json(&AccountRequest::Current) else {
            return false;
        };
        request
            .send()
            .await
            .is_ok_and(|response| response.status() == 401)
    };
    matches!(
        futures_util::future::select(
            Box::pin(check),
            Box::pin(gloo_timers::future::TimeoutFuture::new(10_000)),
        )
        .await,
        futures_util::future::Either::Left((true, _))
    )
}

/// Opens an external page in a new browser tab without giving it a handle to
/// this window. With `noopener` browsers return no handle, so callers keep a
/// visible link for popup blockers.
pub fn open_tab(url: &str) {
    if let Some(window) = web_sys::window() {
        let _ = window.open_with_url_and_target_and_features(url, "_blank", "noopener,noreferrer");
    }
}
