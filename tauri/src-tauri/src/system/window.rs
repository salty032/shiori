use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use tauri::{AppHandle, Emitter, Manager, WebviewUrl, WebviewWindow, WebviewWindowBuilder, WindowEvent};

use crate::commands::AppState;
use crate::types::PendingNotice;
use crate::win32::drag::open_external_url;

static IS_QUITTING: AtomicBool = AtomicBool::new(false);
static PENDING_NOTICES: Mutex<Vec<PendingNotice>> = Mutex::new(Vec::new());
static PENDING_OPEN_SETTINGS: AtomicBool = AtomicBool::new(false);
static PENDING_UPDATED_VERSION: Mutex<Option<String>> = Mutex::new(None);
static RENDERER_READY: AtomicBool = AtomicBool::new(false);

pub fn mark_quitting() {
    IS_QUITTING.store(true, Ordering::SeqCst);
}

pub fn is_quitting() -> bool {
    IS_QUITTING.load(Ordering::SeqCst)
}

/// Emits a notice immediately if the main window is loaded, otherwise queues it while
/// `!RENDERER_READY` (for startup notices) or when `sticky` (across low-memory teardown).
pub fn emit_or_queue_notice(app: &AppHandle, level: &str, message: &str, sticky: bool) {
    let notice = PendingNotice {
        level: level.to_string(),
        message: message.to_string(),
        sticky,
    };
    let ready = RENDERER_READY.load(Ordering::SeqCst);
    if ready && app.get_webview_window("main").is_some() {
        let _ = app.emit("shiori://app-notice", notice);
    } else if sticky || (!ready && app.get_webview_window("main").is_some()) {
        if let Ok(mut q) = PENDING_NOTICES.lock() {
            q.push(notice);
        }
    }
}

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

pub fn set_pending_updated_version(version: String) {
    if let Ok(mut slot) = PENDING_UPDATED_VERSION.lock() {
        *slot = Some(version);
    }
}

pub fn take_pending_updated_version() -> Option<String> {
    PENDING_UPDATED_VERSION
        .lock()
        .ok()
        .and_then(|mut slot| slot.take())
}

/// Waits until the renderer calls `boot_info()` (plus `grace`), or up to `max_wait` if the
/// window stays closed/hidden, matching `bootstrap.ts:313-347`.
pub async fn wait_for_renderer_ready_or_timeout(grace: Duration, max_wait: Duration) {
    let deadline = tokio::time::Instant::now() + max_wait;
    while !RENDERER_READY.load(Ordering::SeqCst) {
        if tokio::time::Instant::now() >= deadline {
            return;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    tokio::time::sleep(grace).await;
}

fn is_allowed_app_navigation(url: &url::Url) -> bool {
    matches!(
        (url.scheme(), url.host_str()),
        ("http" | "https" | "tauri", Some("tauri.localhost" | "localhost" | "127.0.0.1"))
    )
}

/// Attaches the close-to-tray / low-memory WebView teardown handler to the main window.
pub fn attach_close_handler(win: &WebviewWindow, app: AppHandle) {
    let win_clone = win.clone();
    win.on_window_event(move |event| match event {
        WindowEvent::Focused(true) => {
            if let Some(state) = app.try_state::<AppState>() {
                let st = state.settings.get();
                state.hotkeys.reclaim_on_focus(&app, &st);
            }
        }
        WindowEvent::CloseRequested { api, .. } => {
            if is_quitting() {
                return;
            }
            let can_destroy = app
                .try_state::<AppState>()
                .map(|s| {
                    s.settings.get().low_memory_mode
                        && !s.busy.has_active()
                        && !s.recorder.is_in_progress()
                })
                .unwrap_or(false);
            if can_destroy {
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

/// Builds the Shiori `"main"` WebView2 window with external navigation/new-window guards
/// and close-to-tray / low-memory handlers attached.
pub fn create_main_window(app: &AppHandle, visible: bool) -> Result<WebviewWindow, String> {
    let builder = WebviewWindowBuilder::new(app, "main", WebviewUrl::default())
        .title("Shiori")
        .inner_size(1280.0, 800.0)
        .min_inner_size(960.0, 480.0)
        .visible(visible)
        .skip_taskbar(!visible)
        .background_color(tauri::window::Color(0x0d, 0x0d, 0x10, 0xff))
        .on_navigation(|url| {
            if is_allowed_app_navigation(url) {
                true
            } else {
                let _ = open_external_url(url.as_str());
                false
            }
        })
        .on_new_window(|url, _| {
            let _ = open_external_url(url.as_str());
            tauri::webview::NewWindowResponse::Deny
        });
    // Prevent Windows 11 / NVIDIA DirectComposition MPO video-overlay promotion/demotion
    // from jolting `<video>` vertically when controls or the frame-step `<canvas>` overlay appear.
    #[cfg(windows)]
    let builder = builder.additional_browser_args("--disable-direct-composition-video-overlays");
    let win = builder
        .build()
        .map_err(|e| format!("Failed to create main window: {e}"))?;
    attach_close_handler(&win, app.clone());
    if visible {
        let _ = win.show();
        let _ = win.set_focus();
    }
    Ok(win)
}

/// Shows and focuses the main window, recreating it cleanly if it was destroyed for
/// low-memory tray residency.
pub fn show_or_create_main_window(app: &AppHandle, open_settings_after: bool) {
    if let Some(win) = app.get_webview_window("main") {
        let _ = win.set_skip_taskbar(false);
        let _ = win.unminimize();
        let _ = win.show();
        let _ = win.set_focus();
        if open_settings_after {
            // boot_info consumes the request if the webview is still loading.
            PENDING_OPEN_SETTINGS.store(true, Ordering::SeqCst);
            if RENDERER_READY.load(Ordering::SeqCst) && take_pending_open_settings() {
                let _ = app.emit("shiori://open-settings", ());
            }
        }
        return;
    }

    if open_settings_after {
        PENDING_OPEN_SETTINGS.store(true, Ordering::SeqCst);
    }
    if create_main_window(app, true).is_err() && open_settings_after {
        PENDING_OPEN_SETTINGS.store(false, Ordering::SeqCst);
    }
}
