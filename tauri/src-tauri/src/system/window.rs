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
    let win = WebviewWindowBuilder::new(app, "main", WebviewUrl::default())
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
        })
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
            let _ = app.emit("shiori://open-settings", ());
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

const MAX_PIN_WINDOWS: usize = 12;

/// Computes an initial logical size for a borderless reference pin window matched to the image's
/// natural dimensions and aspect ratio: small images open at 1:1 (never upscaled past natural
/// size), while large images scale down cleanly to fit comfortably (~768px wide / 600px tall).
pub fn pin_window_initial_size(width: Option<i32>, height: Option<i32>) -> (f64, f64, f64) {
    let (nat_w, nat_h) = match (width, height) {
        (Some(w), Some(h)) if w > 0 && h > 0 => (f64::from(w), f64::from(h)),
        _ => (768.0, 432.0),
    };
    let aspect = (nat_w / nat_h).clamp(0.25, 4.0);
    let max_w = 768.0;
    let max_h = 600.0;
    let scale = (max_w / nat_w).min(max_h / nat_h).min(1.0);
    let mut out_w = (nat_w * scale).round();
    let mut out_h = (nat_h * scale).round();
    // Ensure tiny images stay usable while preserving exact aspect ratio
    let min_edge = 180.0;
    if out_w < min_edge && out_h < min_edge {
        let up = min_edge / out_w.max(out_h).max(1.0);
        out_w = (out_w * up).round();
        out_h = (out_h * up).round();
    }
    (out_w.max(120.0), out_h.max(90.0), aspect)
}

/// Pure geometry helper for `WM_SIZING`: adjusts `(left, top, right, bottom)` to strictly preserve
/// `aspect = width / height` while anchoring the opposite edge/corner of `edge`.
pub fn constrain_aspect_rect(
    edge: u32,
    (mut left, mut top, mut right, mut bottom): (i32, i32, i32, i32),
    aspect: f64,
    min_w: i32,
    min_h: i32,
) -> (i32, i32, i32, i32) {
    // Win32 WMSZ_* constants
    const LEFT: u32 = 1;
    const RIGHT: u32 = 2;
    const TOP: u32 = 3;
    const TOPLEFT: u32 = 4;
    const TOPRIGHT: u32 = 5;
    const BOTTOM: u32 = 6;
    const BOTTOMLEFT: u32 = 7;
    const BOTTOMRIGHT: u32 = 8;

    let safe_aspect = aspect.clamp(0.25, 4.0);
    let raw_w = (right - left).max(min_w);
    let raw_h = (bottom - top).max(min_h);

    let (w, h) = match edge {
        LEFT | RIGHT => {
            let mut h = (f64::from(raw_w) / safe_aspect).round() as i32;
            let mut w = raw_w;
            if h < min_h {
                h = min_h;
                w = (f64::from(h) * safe_aspect).round() as i32;
            }
            (w.max(min_w), h.max(min_h))
        }
        TOP | BOTTOM => {
            let mut w = (f64::from(raw_h) * safe_aspect).round() as i32;
            let mut h = raw_h;
            if w < min_w {
                w = min_w;
                h = (f64::from(w) / safe_aspect).round() as i32;
            }
            (w.max(min_w), h.max(min_h))
        }
        _ => {
            // Corner drag: follow whichever axis moved further outward so scaling feels natural
            if f64::from(raw_w) / safe_aspect >= f64::from(raw_h) {
                let mut h = (f64::from(raw_w) / safe_aspect).round() as i32;
                let mut w = raw_w;
                if h < min_h {
                    h = min_h;
                    w = (f64::from(h) * safe_aspect).round() as i32;
                }
                (w.max(min_w), h.max(min_h))
            } else {
                let mut w = (f64::from(raw_h) * safe_aspect).round() as i32;
                let mut h = raw_h;
                if w < min_w {
                    w = min_w;
                    h = (f64::from(w) / safe_aspect).round() as i32;
                }
                (w.max(min_w), h.max(min_h))
            }
        }
    };

    match edge {
        LEFT => {
            left = right - w;
            bottom = top + h;
        }
        RIGHT => {
            right = left + w;
            bottom = top + h;
        }
        TOP => {
            top = bottom - h;
            right = left + w;
        }
        BOTTOM => {
            bottom = top + h;
            right = left + w;
        }
        TOPLEFT => {
            left = right - w;
            top = bottom - h;
        }
        TOPRIGHT => {
            right = left + w;
            top = bottom - h;
        }
        BOTTOMLEFT => {
            left = right - w;
            bottom = top + h;
        }
        BOTTOMRIGHT | _ => {
            right = left + w;
            bottom = top + h;
        }
    }
    (left, top, right, bottom)
}

#[cfg(windows)]
fn install_aspect_ratio_lock(window: &WebviewWindow, aspect: f64) {
    use std::collections::HashMap;
    use std::sync::OnceLock;
    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        CallWindowProcW, SetWindowLongPtrW, GWLP_WNDPROC, WM_NCDESTROY, WM_SIZING, WNDPROC,
    };

    struct LockEntry {
        orig_proc: isize,
        aspect: f64,
        min_w: i32,
        min_h: i32,
    }

    static LOCKS: OnceLock<Mutex<HashMap<usize, LockEntry>>> = OnceLock::new();

    unsafe extern "system" fn aspect_wndproc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        let key = hwnd.0 as usize;
        let map = LOCKS.get_or_init(|| Mutex::new(HashMap::new()));
        let info = map
            .lock()
            .ok()
            .and_then(|g| g.get(&key).map(|e| (e.orig_proc, e.aspect, e.min_w, e.min_h)));

        let Some((orig_proc, aspect, min_w, min_h)) = info else {
            return LRESULT(0);
        };

        if msg == WM_SIZING && lparam.0 != 0 {
            let rect = &mut *(lparam.0 as *mut RECT);
            let (l, t, r, b) = constrain_aspect_rect(
                wparam.0 as u32,
                (rect.left, rect.top, rect.right, rect.bottom),
                aspect,
                min_w,
                min_h,
            );
            rect.left = l;
            rect.top = t;
            rect.right = r;
            rect.bottom = b;
            return LRESULT(1);
        }

        if msg == WM_NCDESTROY {
            if let Ok(mut g) = map.lock() {
                g.remove(&key);
            }
        }

        let prev: WNDPROC = std::mem::transmute(orig_proc);
        CallWindowProcW(prev, hwnd, msg, wparam, lparam)
    }

    let Ok(raw_hwnd) = window.hwnd() else {
        return;
    };
    let hwnd = HWND(raw_hwnd.0);
    let scale = window.scale_factor().unwrap_or(1.0).max(1.0);
    let safe_aspect = aspect.clamp(0.25, 4.0);
    let (min_logical_w, min_logical_h) = if safe_aspect >= 1.0 {
        ((140.0 * safe_aspect).round(), 140.0)
    } else {
        (140.0, (140.0 / safe_aspect).round())
    };
    let min_w = (min_logical_w * scale).round() as i32;
    let min_h = (min_logical_h * scale).round() as i32;

    let map = LOCKS.get_or_init(|| Mutex::new(HashMap::new()));
    let key = hwnd.0 as usize;
    unsafe {
        let orig_proc = SetWindowLongPtrW(hwnd, GWLP_WNDPROC, aspect_wndproc as *const () as isize);
        if orig_proc != 0 {
            if let Ok(mut g) = map.lock() {
                g.insert(
                    key,
                    LockEntry {
                        orig_proc,
                        aspect: safe_aspect,
                        min_w: min_w.max(100),
                        min_h: min_h.max(80),
                    },
                );
            }
        }
    }
}

#[cfg(not(windows))]
fn install_aspect_ratio_lock(_window: &WebviewWindow, _aspect: f64) {}

/// Opens (or focuses an existing) lightweight always-on-top borderless reference window for an
/// image (`index.html?pin=<id>&port=<http_port>`), sized to the image and locked to its aspect ratio.
pub fn open_pin_window(
    app: &AppHandle,
    http_port: u16,
    image_id: i64,
    title: Option<&str>,
    width: Option<i32>,
    height: Option<i32>,
) -> Result<(), String> {
    let label = format!("pin-{image_id}");
    if let Some(existing) = app.get_webview_window(&label) {
        let _ = existing.unminimize();
        let _ = existing.show();
        let _ = existing.set_focus();
        return Ok(());
    }

    let pin_count = app
        .webview_windows()
        .keys()
        .filter(|k| k.starts_with("pin-"))
        .count();
    if pin_count >= MAX_PIN_WINDOWS {
        return Err(format!("Too many pinned windows open (max {MAX_PIN_WINDOWS})"));
    }

    let (w, h, aspect) = pin_window_initial_size(width, height);
    let win_title = match title.map(str::trim).filter(|s| !s.is_empty()) {
        Some(t) => format!("Shiori - {t}"),
        None => "Shiori".to_string(),
    };
    let url = WebviewUrl::App(format!("index.html?pin={image_id}&port={http_port}").into());

    let win = WebviewWindowBuilder::new(app, &label, url)
        .title(&win_title)
        .inner_size(w, h)
        .min_inner_size(120.0, 90.0)
        .decorations(false)
        .always_on_top(true)
        .resizable(true)
        .shadow(true)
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
        })
        .build()
        .map_err(|e| format!("Failed to create pin window: {e}"))?;

    install_aspect_ratio_lock(&win, aspect);
    let _ = win.show();
    let _ = win.set_focus();
    Ok(())
}

/// Applies native Win32 window opacity (`0.25..=1.0`) to a pinned reference window using
/// `WS_EX_LAYERED` + `SetLayeredWindowAttributes(LWA_ALPHA)`.
#[cfg(windows)]
pub fn set_window_opacity(window: &WebviewWindow, opacity: f32) -> Result<(), String> {
    use windows::Win32::Foundation::{COLORREF, HWND};
    use windows::Win32::UI::WindowsAndMessaging::{
        GetWindowLongPtrW, SetLayeredWindowAttributes, SetWindowLongPtrW, GWL_EXSTYLE, LWA_ALPHA,
        WS_EX_LAYERED,
    };

    let clamped = opacity.clamp(0.25, 1.0);
    let alpha = (clamped * 255.0).round() as u8;
    let raw_hwnd = window
        .hwnd()
        .map_err(|e| format!("Failed to get window HWND: {e}"))?;
    let hwnd = HWND(raw_hwnd.0);
    unsafe {
        let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let layered = WS_EX_LAYERED.0 as isize;
        if (ex_style & layered) == 0 {
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex_style | layered);
        }
        SetLayeredWindowAttributes(hwnd, COLORREF(0), alpha, LWA_ALPHA)
            .map_err(|e| format!("SetLayeredWindowAttributes failed: {e}"))?;
    }
    Ok(())
}

#[cfg(not(windows))]
pub fn set_window_opacity(_window: &WebviewWindow, _opacity: f32) -> Result<(), String> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pin_window_initial_size_preserves_aspect_within_bounds() {
        let (w1, h1, a1) = pin_window_initial_size(Some(1920), Some(1080));
        assert_eq!((w1, h1), (768.0, 432.0));
        assert!((a1 - 16.0 / 9.0).abs() < 1e-6);

        // Small image opens at natural 1:1 size without upscaling
        let (w2, h2, _) = pin_window_initial_size(Some(640), Some(360));
        assert_eq!((w2, h2), (640.0, 360.0));

        // Tall image fits within max height preserving aspect
        let (w3, h3, _) = pin_window_initial_size(Some(1080), Some(1920));
        assert_eq!((w3, h3), (338.0, 600.0));
    }

    #[test]
    fn constrain_aspect_rect_locks_aspect_and_anchors_opposite_edges() {
        let aspect = 16.0 / 9.0;
        // Dragging right edge wider adjusts bottom to match 16:9 while keeping left/top anchored
        let (l, t, r, b) = constrain_aspect_rect(2, (100, 100, 900, 400), aspect, 249, 140);
        assert_eq!((l, t, r, b), (100, 100, 900, 550));

        // Dragging top-left corner anchors right/bottom
        let (l, t, r, b) = constrain_aspect_rect(4, (200, 200, 1000, 700), aspect, 249, 140);
        assert_eq!((r, b), (1000, 700));
        let ratio = f64::from(r - l) / f64::from(b - t);
        assert!((ratio - aspect).abs() < 0.02);

        // Dragging bottom edge adjusts right to match 16:9 while anchoring top/left
        let (l, t, r, b) = constrain_aspect_rect(6, (50, 50, 500, 500), aspect, 249, 140);
        assert_eq!((l, t, b), (50, 50, 500));
        assert_eq!(r - l, 800);
    }
}
