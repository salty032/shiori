use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use tauri::{AppHandle, Emitter, Manager, WebviewUrl, WebviewWindow, WebviewWindowBuilder, WindowEvent};

use crate::commands::AppState;
use crate::types::PendingNotice;

static IS_QUITTING: AtomicBool = AtomicBool::new(false);
static PENDING_NOTICES: Mutex<Vec<PendingNotice>> = Mutex::new(Vec::new());
static PENDING_OPEN_SETTINGS: AtomicBool = AtomicBool::new(false);

pub fn mark_quitting() {
    IS_QUITTING.store(true, Ordering::SeqCst);
}

pub fn is_quitting() -> bool {
    IS_QUITTING.load(Ordering::SeqCst)
}

/// Emits a notice immediately if the main window exists, otherwise queues it (when sticky)
/// so it is delivered as soon as the window opens and calls `boot_info`.
pub fn emit_or_queue_notice(app: &AppHandle, level: &str, message: &str, sticky: bool) {
    let notice = PendingNotice {
        level: level.to_string(),
        message: message.to_string(),
        sticky,
    };
    if app.get_webview_window("main").is_some() {
        let _ = app.emit("shiori://app-notice", notice.clone());
        if sticky {
            // Also keep a brief queue slot only if renderer hasn't drained boot_info yet
            // (boot_info drains & marks renderer ready).
            if !RENDERER_READY.load(Ordering::SeqCst) {
                if let Ok(mut q) = PENDING_NOTICES.lock() {
                    q.push(notice);
                }
            }
        }
    } else if sticky {
        if let Ok(mut q) = PENDING_NOTICES.lock() {
            q.push(notice);
        }
    }
}

static RENDERER_READY: AtomicBool = AtomicBool::new(false);

pub fn drain_pending_notices() -> Vec<PendingNotice> {
    RENDERER_READY.store(true, Ordering::SeqCst);
    PENDING_NOTICES
        .lock()
        .map(|mut q| std::mem::take(&mut *q))
        .unwrap_or_default()
}

pub fn mark_renderer_closed() {
    RENDERER_READY.store(false, Ordering::SeqCst);
}

pub fn take_pending_open_settings() -> bool {
    PENDING_OPEN_SETTINGS.swap(false, Ordering::SeqCst)
}

/// Attaches the close-to-tray / low-memory WebView teardown handler to the main window.
pub fn attach_close_handler(win: &WebviewWindow, app: AppHandle) {
    let win_clone = win.clone();
    win.on_window_event(move |event| match event {
        WindowEvent::Focused(true) => {
            if let Some(state) = app.try_state::<AppState>() {
                let st = state.settings.get();
                if !state.hotkeys.is_capture_registered() {
                    let _ = state.hotkeys.register_capture(&app, &st.capture_hotkey, st.language);
                }
                if !state.hotkeys.is_clip_registered() {
                    let _ = state.hotkeys.register_clip(&app, &st.clip_hotkey, st.language);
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
                mark_renderer_closed();
                return;
            }
            api.prevent_close();
            let _ = win_clone.hide();
        }
        WindowEvent::Destroyed => {
            mark_renderer_closed();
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

    if open_settings_after {
        PENDING_OPEN_SETTINGS.store(true, Ordering::SeqCst);
    }
    if let Ok(win) = WebviewWindowBuilder::new(app, "main", WebviewUrl::default())
        .title("Shiori")
        .inner_size(1280.0, 820.0)
        .min_inner_size(800.0, 600.0)
        .background_color(tauri::window::Color(0x0d, 0x0d, 0x10, 0xff))
        .build()
    {
        attach_close_handler(&win, app.clone());
        let _ = win.show();
        let _ = win.set_focus();
    } else if open_settings_after {
        PENDING_OPEN_SETTINGS.store(false, Ordering::SeqCst);
    }
}
