//! Window lifetime, a local, opt-in close-to-tray preference and the main
//! window's remembered size and position.
use std::{
    path::PathBuf,
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicU16, AtomicU64, Ordering},
    },
};
use tauri::{
    Manager,
    menu::{Menu, MenuItem},
    tray::TrayIconBuilder,
};
use thiscord_frontend::window_geometry::{Area, Saved, place};

pub struct WindowState {
    enabled: AtomicBool,
    file_lock: Mutex<()>,
    path: PathBuf,
}

impl WindowState {
    fn load(path: PathBuf) -> Self {
        // Missing or damaged preferences retain the normal close behavior.
        let enabled = std::fs::read(&path)
            .ok()
            .and_then(|data| serde_json::from_slice::<bool>(&data).ok())
            .unwrap_or(false);
        Self {
            enabled: AtomicBool::new(enabled),
            file_lock: Mutex::new(()),
            path,
        }
    }

    fn save(&self, enabled: bool) -> Result<(), String> {
        let _guard = self
            .file_lock
            .lock()
            .map_err(|_| "Window settings unavailable")?;
        let directory = self.path.parent().ok_or("Settings directory unavailable")?;
        std::fs::create_dir_all(directory).map_err(|_| "Cannot create settings directory")?;
        let temporary = self.path.with_extension("tmp");
        std::fs::write(&temporary, if enabled { "true" } else { "false" })
            .map_err(|_| "Cannot save window settings")?;
        std::fs::rename(temporary, &self.path).map_err(|_| "Cannot save window settings")?;
        self.enabled.store(enabled, Ordering::Release);
        Ok(())
    }
}

/// The main window's last normal (not maximized) bounds and maximized state,
/// saved per device in `window-state.json`. Other windows place themselves.
pub struct Geometry {
    path: PathBuf,
    last: Mutex<Option<Saved>>,
    changes: AtomicU64,
}

impl Geometry {
    fn save(&self) {
        let Ok(last) = self.last.lock() else {
            return;
        };
        let Some(saved) = *last else {
            return;
        };
        let Ok(text) = serde_json::to_vec(&saved) else {
            return;
        };
        // Same atomic write as the close-to-tray preference; failures keep
        // the previous placement.
        let temporary = self.path.with_extension("tmp");
        if self
            .path
            .parent()
            .is_some_and(|d| std::fs::create_dir_all(d).is_ok())
            && std::fs::write(&temporary, text).is_ok()
        {
            let _ = std::fs::rename(temporary, &self.path);
        }
    }
}

/// The main window's zoom in percent, saved per device in `zoom.json`.
pub struct Zoom {
    path: Option<PathBuf>,
    level: AtomicU16,
    file_lock: Mutex<()>,
}

/// Sets the main window's zoom (snapped to an allowed level), saves it and
/// returns the level in effect. `None` only reads it.
#[tauri::command]
pub async fn window_zoom(app: tauri::AppHandle, level: Option<u16>) -> Result<u16, String> {
    let state = app.state::<Zoom>();
    let Some(level) = level.map(thiscord_frontend::zoom::snap) else {
        return Ok(state.level.load(Ordering::Acquire));
    };
    {
        // Concurrent calls apply and record their levels in the same order.
        let _guard = state.file_lock.lock().map_err(|_| "Zoom unavailable")?;
        app.get_webview_window("main")
            .ok_or("Main window unavailable")?
            .set_zoom(f64::from(level) / 100.0)
            .map_err(|_| "Cannot zoom this window")?;
        state.level.store(level, Ordering::Release);
    }
    let handle = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let state = handle.state::<Zoom>();
        let _guard = state.file_lock.lock().map_err(|_| "Zoom unavailable")?;
        let path = state
            .path
            .as_ref()
            .ok_or("Settings directory unavailable")?;
        let directory = path.parent().ok_or("Settings directory unavailable")?;
        std::fs::create_dir_all(directory).map_err(|_| "Cannot create settings directory")?;
        // Write the level current under the lock, so saves cannot reorder.
        let temporary = path.with_extension("tmp");
        std::fs::write(&temporary, state.level.load(Ordering::Acquire).to_string())
            .map_err(|_| "Cannot save zoom")?;
        std::fs::rename(temporary, path).map_err(|_| "Cannot save zoom")
    })
    .await
    .map_err(|_| "Zoom settings task failed")??;
    Ok(level)
}

/// Restores the saved placement onto a present monitor and the saved zoom,
/// then shows the main window (created hidden so it does not jump or flash
/// at the default zoom after appearing).
pub fn place_main(app: &tauri::AppHandle) -> tauri::Result<()> {
    let path = app
        .path()
        .app_config_dir()
        .ok()
        .map(|directory| directory.join("window-state.json"));
    // Missing or damaged state keeps the default size, centered by the OS.
    let saved = path
        .as_ref()
        .and_then(|path| std::fs::read(path).ok())
        .and_then(|data| serde_json::from_slice::<Saved>(&data).ok());
    let zoom_path = path.as_ref().map(|path| path.with_file_name("zoom.json"));
    let zoom = zoom_path
        .as_ref()
        .and_then(|path| std::fs::read_to_string(path).ok())
        .and_then(|text| text.trim().parse::<u16>().ok())
        .map_or(
            thiscord_frontend::zoom::DEFAULT,
            thiscord_frontend::zoom::snap,
        );
    app.manage(Zoom {
        path: zoom_path,
        level: AtomicU16::new(zoom),
        file_lock: Mutex::new(()),
    });
    if let Some(path) = path {
        app.manage(Geometry {
            path,
            last: Mutex::new(saved),
            changes: AtomicU64::new(0),
        });
    }
    let Some(window) = app.get_webview_window("main") else {
        return Ok(());
    };
    if zoom != thiscord_frontend::zoom::DEFAULT {
        let _ = window.set_zoom(f64::from(zoom) / 100.0);
    }
    if let Some(saved) = saved {
        let primary = window.primary_monitor().ok().flatten();
        let monitors: Vec<Area> = primary
            .iter()
            .chain(
                window
                    .available_monitors()
                    .unwrap_or_default()
                    .iter()
                    .filter(|m| {
                        primary
                            .as_ref()
                            .is_none_or(|p| p.position() != m.position())
                    }),
            )
            .map(|m| {
                let area = m.work_area();
                Area {
                    x: area.position.x,
                    y: area.position.y,
                    width: area.size.width,
                    height: area.size.height,
                    scale: m.scale_factor(),
                }
            })
            .collect();
        if let Some(placed) = place(saved, &monitors, (700.0, 500.0)) {
            // Position first: moving to another monitor can rescale the window.
            let _ = window.set_position(tauri::PhysicalPosition::new(placed.x, placed.y));
            let _ = window.set_size(tauri::LogicalSize::new(placed.width, placed.height));
            if placed.maximized {
                let _ = window.maximize();
            }
        }
    }
    window.show()?;
    // First launch: remember the default bounds, so a window maximized right
    // away still restores maximized.
    if saved.is_none()
        && let Some(state) = app.try_state::<Geometry>()
    {
        record(&window.as_ref().window(), &state);
    }
    Ok(())
}

/// Saves the main window's placement shortly after the last move or resize, or
/// at once when `now` (close, hide, quit; after the window is gone only the
/// last recorded placement is written). The state is read only once it has
/// settled: on Windows, maximizing reports a full-screen `Moved` before the
/// window counts as maximized.
pub fn geometry_changed(window: &tauri::Window, now: bool) {
    let Some(state) = window.try_state::<Geometry>() else {
        return;
    };
    let change = state.changes.fetch_add(1, Ordering::AcqRel) + 1;
    if now {
        record(window, &state);
        state.save();
        return;
    }
    let app = window.app_handle().clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        if app.state::<Geometry>().changes.load(Ordering::Acquire) != change {
            return;
        }
        let handle = app.clone();
        let _ = app.run_on_main_thread(move || {
            let state = handle.state::<Geometry>();
            if state.changes.load(Ordering::Acquire) != change {
                return;
            }
            if let Some(window) = handle
                .get_webview_window("main")
                .map(|w| w.as_ref().window())
            {
                record(&window, &state);
            }
            let handle = handle.clone();
            tauri::async_runtime::spawn_blocking(move || handle.state::<Geometry>().save());
        });
    });
}

/// Records the visible, not minimized window's normal bounds (kept while it is
/// maximized) and maximized state.
fn record(window: &tauri::Window, state: &Geometry) {
    if !window.is_visible().unwrap_or(false) || window.is_minimized().unwrap_or(true) {
        return;
    }
    let maximized = window.is_maximized().unwrap_or(false);
    let bounds = (!maximized)
        .then(|| {
            let position = window.outer_position().ok()?;
            let size = window.inner_size().ok()?;
            let scale = window.scale_factor().ok()?;
            Some((position, size.to_logical::<f64>(scale)))
        })
        .flatten();
    if let Ok(mut last) = state.last.lock() {
        *last = match (bounds, *last) {
            (Some((position, size)), _) => Some(Saved {
                x: position.x,
                y: position.y,
                width: size.width,
                height: size.height,
                maximized,
            }),
            (None, Some(previous)) => Some(Saved {
                maximized,
                ..previous
            }),
            (None, None) => None,
        };
    }
}

pub fn restore(app: &tauri::AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
    }
}

pub fn start(app: &tauri::AppHandle) -> tauri::Result<()> {
    app.manage(WindowState::load(
        app.path().app_config_dir()?.join("close-to-tray.json"),
    ));
    let open = MenuItem::with_id(app, "tray-open", "Open Thiscord", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "tray-quit", "Quit Thiscord", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&open, &quit])?;
    let mut tray = TrayIconBuilder::with_id("thiscord")
        .tooltip("Thiscord")
        .menu(&menu)
        .show_menu_on_left_click(true)
        .on_menu_event(|app, event| match event.id.as_ref() {
            "tray-open" => restore(app),
            "tray-quit" => {
                // Quitting skips CloseRequested; save a move made just before.
                if let Some(window) = app.get_webview_window("main") {
                    geometry_changed(&window.as_ref().window(), true);
                }
                app.exit(0)
            }
            _ => {}
        });
    if let Some(icon) = app.default_window_icon() {
        tray = tray.icon(icon.clone());
    }
    tray.build(app)?;
    Ok(())
}

pub fn close_to_tray(app: &tauri::AppHandle) -> bool {
    app.tray_by_id("thiscord").is_some()
        && app
            .try_state::<WindowState>()
            .is_some_and(|s| s.enabled.load(Ordering::Acquire))
}

#[tauri::command]
pub fn window_close_to_tray(app: tauri::AppHandle) -> Result<bool, String> {
    if app.tray_by_id("thiscord").is_none() {
        return Err("The system tray is unavailable on this computer".into());
    }
    Ok(close_to_tray(&app))
}

#[tauri::command]
pub async fn window_set_close_to_tray(app: tauri::AppHandle, enabled: bool) -> Result<(), String> {
    window_close_to_tray(app.clone())?;
    tauri::async_runtime::spawn_blocking(move || app.state::<WindowState>().save(enabled))
        .await
        .map_err(|_| "Window settings task failed")?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preference_persists_and_failed_save_keeps_current_behavior() {
        let directory =
            std::env::temp_dir().join(format!("thiscord-window-{}", rand::random::<u64>()));
        let path = directory.join("close-to-tray.json");
        let state = WindowState::load(path.clone());
        assert!(!state.enabled.load(Ordering::Acquire));
        state.save(true).unwrap();
        assert!(
            WindowState::load(path.clone())
                .enabled
                .load(Ordering::Acquire)
        );
        state.save(false).unwrap();
        assert!(
            !WindowState::load(path.clone())
                .enabled
                .load(Ordering::Acquire)
        );
        std::fs::write(&path, "invalid").unwrap();
        assert!(
            !WindowState::load(path.clone())
                .enabled
                .load(Ordering::Acquire)
        );
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert!(state.save(true).is_err());
        assert!(!state.enabled.load(Ordering::Acquire));
        std::fs::remove_file(path.with_extension("tmp")).unwrap();
        std::fs::remove_dir(path).unwrap();
        std::fs::remove_dir(directory).unwrap();
    }
}
