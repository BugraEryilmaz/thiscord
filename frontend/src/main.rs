#[cfg(all(target_arch = "wasm32", not(feature = "welcome")))]
mod account_client;
#[cfg(all(target_arch = "wasm32", not(feature = "welcome")))]
mod app;
#[cfg(all(target_arch = "wasm32", not(feature = "welcome")))]
mod audio_control;
#[cfg(all(target_arch = "wasm32", not(feature = "welcome")))]
mod avatar;
#[cfg(target_arch = "wasm32")]
mod brand;
#[cfg(all(target_arch = "wasm32", not(feature = "welcome")))]
mod browser_notify;
#[cfg(all(target_arch = "wasm32", not(feature = "welcome")))]
mod browser_voice;
#[cfg(all(target_arch = "wasm32", not(feature = "welcome")))]
mod cameras;
#[cfg(all(target_arch = "wasm32", not(feature = "welcome")))]
mod i18n;
#[cfg(all(target_arch = "wasm32", not(feature = "welcome")))]
mod notification_banner;
#[cfg(all(target_arch = "wasm32", not(feature = "welcome")))]
mod overlay;
#[cfg(all(target_arch = "wasm32", not(feature = "welcome")))]
mod performance;
#[cfg(all(target_arch = "wasm32", not(feature = "welcome")))]
mod theme;
#[cfg(all(target_arch = "wasm32", feature = "welcome"))]
mod welcome;

#[cfg(all(target_arch = "wasm32", feature = "welcome"))]
fn main() {
    console_error_panic_hook::set_once();
    leptos::mount::mount_to_body(welcome::Welcome);
}

#[cfg(all(target_arch = "wasm32", not(feature = "welcome")))]
fn main() {
    console_error_panic_hook::set_once();
    // The static start screen from index.html; what mounts below replaces it before
    // the browser paints again.
    if let Some(boot) = web_sys::window()
        .and_then(|w| w.document())
        .and_then(|d| d.get_element_by_id("boot"))
    {
        boot.remove();
    }
    // Overlay and banner windows are transparent; style.css keys on this class.
    let transparent = || {
        if let Some(root) = web_sys::window()
            .and_then(|w| w.document())
            .and_then(|d| d.document_element())
        {
            let _ = root.class_list().add_1("overlay-window");
        }
    };
    if web_sys::window()
        .is_some_and(|w| w.location().hash().ok().as_deref() == Some("#voice-overlay"))
    {
        transparent();
        leptos::mount::mount_to_body(|| {
            i18n::initialize();
            theme::initialize();
            overlay::VoiceOverlay()
        });
    } else if web_sys::window()
        .is_some_and(|w| w.location().hash().ok().as_deref() == Some("#notifications"))
    {
        transparent();
        leptos::mount::mount_to_body(|| {
            i18n::initialize();
            theme::initialize();
            notification_banner::DesktopBanners()
        });
    } else {
        leptos::mount::mount_to_body(|| {
            i18n::initialize();
            theme::initialize();
            app::App()
        });
        // mount_to_body initializes Leptos's local task executor.
        performance::install();
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn main() {
    eprintln!("Use `trunk serve` for the UI or `cargo tauri dev` for the desktop app.");
}
