use std::sync::atomic::{AtomicBool, Ordering};

use tauri::{AppHandle, Emitter, Manager, WebviewUrl, WebviewWindow, WebviewWindowBuilder, WindowEvent};

use crate::commands::AppState;

static IS_QUITTING: AtomicBool = AtomicBool::new(false);

pub fn mark_quitting() {
    IS_QUITTING.store(true, Ordering::SeqCst);
}

pub fn is_quitting() -> bool {
    IS_QUITTING.load(Ordering::SeqCst)
}

/// Attaches the close-to-tray / low-memory WebView teardown handler to the main window.
pub fn attach_close_handler(win: &WebviewWindow, app: AppHandle) {
    let win_clone = win.clone();
    win.on_window_event(move |event| match event {
        WindowEvent::Focused(true) => {
            if let Some(state) = app.try_state::<AppState>() {
                if !state.hotkeys.is_capture_registered() {
                    let hk = state.settings.get().capture_hotkey;
                    let _ = state.hotkeys.register_capture(&app, &hk);
                }
            }
        }
        WindowEvent::CloseRequested { api, .. } => {
            if is_quitting() {
                return;
            }
            let low_mem = app
                .try_state::<AppState>()
                .map(|s| s.settings.get().low_memory_mode)
                .unwrap_or(false);
            if low_mem {
                return;
            }
            api.prevent_close();
            let _ = win_clone.hide();
        }
        _ => {}
    });
}

/// Shows and focuses the main window, recreating it cleanly if it was destroyed for
/// low-memory tray residency.
pub fn show_or_create_main_window(app: &AppHandle, open_settings_after: bool) {
    if let Some(win) = app.get_webview_window("main") {
        let _ = win.unminimize();
        let _ = win.show();
        let _ = win.set_focus();
        if open_settings_after {
            let _ = app.emit("shiori://open-settings", ());
        }
        return;
    }

    if let Ok(win) = WebviewWindowBuilder::new(app, "main", WebviewUrl::default())
        .title("Shiori")
        .inner_size(1280.0, 820.0)
        .min_inner_size(800.0, 600.0)
        .build()
    {
        attach_close_handler(&win, app.clone());
        let _ = win.show();
        let _ = win.set_focus();
        if open_settings_after {
            let app_clone = app.clone();
            tauri::async_runtime::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_millis(700)).await;
                let _ = app_clone.emit("shiori://open-settings", ());
            });
        }
    }
}
