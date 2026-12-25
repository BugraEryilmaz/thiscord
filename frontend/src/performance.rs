//! Main-WebView counters. No identities, messages, URLs or interaction history.
use std::cell::{Cell, RefCell};
use thiscord_shared::performance::{UI_TIMINGS, UiPerformance};

thread_local! { static COUNTERS: RefCell<UiPerformance> = RefCell::new(UiPerformance::default()); }

pub fn snapshot() -> UiPerformance {
    COUNTERS.with(|c| c.borrow().clone())
}
fn now() -> Option<f64> {
    web_sys::window()?.performance().map(|p| p.now())
}
fn observe(slot: usize, us: u64) {
    COUNTERS.with(|c| {
        let mut c = c.borrow_mut();
        let t = &mut c.timings[slot];
        t.calls = t.calls.saturating_add(1);
        t.total_us = t.total_us.saturating_add(us);
        t.max_us = t.max_us.max(us);
        t.over_budget = t
            .over_budget
            .saturating_add(u64::from(us > UI_TIMINGS[slot].1));
    });
}
pub struct Timer {
    slot: usize,
    start: Option<f64>,
}
pub fn start(slot: usize) -> Timer {
    Timer { slot, start: now() }
}
impl Drop for Timer {
    fn drop(&mut self) {
        if let Some(elapsed) = self.start.zip(now()).map(|(a, b)| b - a) {
            observe(self.slot, (elapsed.max(0.0) * 1000.0) as u64);
        }
    }
}

/// How late a timer ran that something else needed anyway (socket heartbeats), so
/// that measuring wakes nothing. Desktop snapshots stay in process memory and are
/// exposed only through the existing admin relay.
pub fn timer_ran(late_ms: f64) {
    /// Between two reports to the native side.
    const REPORT_MS: f64 = 60_000.0;
    thread_local! { static REPORTED: Cell<Option<f64>> = const { Cell::new(None) }; }
    observe(3, (late_ms.max(0.0) * 1000.0) as u64);
    let Some(now) = now().filter(|_| crate::account_client::desktop()) else {
        return;
    };
    if REPORTED.get().is_none_or(|at| now - at >= REPORT_MS) {
        REPORTED.set(Some(now));
        leptos::task::spawn_local(async {
            let _: Result<(), _> = crate::account_client::native(
                "performance_report",
                serde_json::json!({"measurements":snapshot()}),
            )
            .await;
        });
    }
}
