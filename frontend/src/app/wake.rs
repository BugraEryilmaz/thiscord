//! Wakes a sleeping task from signals and browser events, so socket writers
//! need no polling timer (see `thiscord_frontend::outbox`).
use leptos::prelude::*;
use std::{
    cell::{Cell, RefCell},
    future::poll_fn,
    rc::Rc,
    task::{Poll, Waker},
};
use wasm_bindgen::{JsCast, closure::Closure};

#[derive(Default)]
struct Shared {
    set: Cell<bool>,
    waker: RefCell<Option<Waker>>,
}

/// A single-listener notification. One sent while nobody waits is kept.
#[derive(Clone, Default)]
pub(super) struct Wake(Rc<Shared>);
impl Wake {
    pub(super) fn notify(&self) {
        self.0.set.set(true);
        if let Some(waker) = self.0.waker.take() {
            waker.wake();
        }
    }
    /// Resolves at the next notification.
    pub(super) async fn notified(&self) {
        poll_fn(|context| {
            if self.0.set.replace(false) {
                return Poll::Ready(());
            }
            self.0.waker.replace(Some(context.waker().clone()));
            Poll::Pending
        })
        .await;
    }
    /// Resolves at the next notification, or after `ms`.
    pub(super) async fn wait(&self, ms: f64) {
        let notified = std::pin::pin!(self.notified());
        let ms = ms.ceil().max(0.0);
        let due = now() + ms;
        let hidden = document().hidden();
        let timer = gloo_timers::future::TimeoutFuture::new(ms as u32);
        let woken = futures_util::future::select(notified, timer).await;
        // Hidden pages run timers late on purpose; becoming visible notifies.
        if matches!(woken, futures_util::future::Either::Right(_))
            && !hidden
            && !document().hidden()
        {
            crate::performance::timer_ran(now() - due);
        }
    }
}

/// Monotonic milliseconds.
pub(super) fn now() -> f64 {
    window().performance().map_or(0.0, |p| p.now())
}

/// Runs `callback` when the window gains or loses focus, is shown or hidden, or
/// the network connection changes, until the current owner is cleaned up.
pub(super) fn on_attention(callback: impl Fn() + 'static) {
    let document = document();
    let window: web_sys::EventTarget = window().into();
    let callback = Closure::<dyn Fn()>::new(callback);
    let targets = [
        (window.clone(), "focus"),
        (window.clone(), "blur"),
        (window.clone(), "online"),
        (window, "offline"),
        (document.into(), "visibilitychange"),
    ];
    for (target, event) in &targets {
        let _ = target.add_event_listener_with_callback(event, callback.as_ref().unchecked_ref());
    }
    let resource = StoredValue::new_local((targets, callback));
    on_cleanup(move || {
        resource.with_value(|(targets, callback)| {
            for (target, event) in targets {
                let _ = target
                    .remove_event_listener_with_callback(event, callback.as_ref().unchecked_ref());
            }
        });
    });
}

/// Sets a signal only when its value changes, so nothing reruns otherwise.
pub(super) fn set_changed<T: PartialEq + Send + Sync + 'static>(signal: RwSignal<T>, value: T) {
    if signal.with_untracked(|current| *current != value) {
        signal.set(value);
    }
}
