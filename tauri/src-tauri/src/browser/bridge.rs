use std::cmp::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager};

use crate::browser::extension_updater::compare_versions;
use crate::browser::ws_server::{
    AppToExtensionMessage, ExtensionMessage, TimecodeMessage, VideoRect, VideoSize, WsHub,
};
use crate::commands::AppState;
use crate::system::window::emit_or_queue_notice;
use crate::types::Lang;

const NOTICE_SHOWN_TIMEOUT_MS: u64 = 1500;

pub const UNFOCUSED_GRACE_MS: u64 = 100;
const FOCUSED_PREFERENCE_WINDOW_MS: u64 = 30_000;
const EXTENSION_RELOAD_GRACE_MS: u64 = 15_000;

#[derive(Debug, Clone, Copy)]
pub struct BrowserWindowRect {
    pub left: f64,
    pub top: f64,
    pub width: f64,
    pub height: f64,
    pub inner_width: f64,
    pub inner_height: f64,
}

#[derive(Debug, Clone)]
pub struct CaptureTimecode {
    pub title: String,
    pub current_time: Option<f64>,
    pub url: Option<String>,
    pub video_size: Option<VideoSize>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtensionTimecodeEvent {
    pub title: String,
    pub current_time: Option<f64>,
    pub url: Option<String>,
    pub version_mismatch: bool,
}

#[derive(Default)]
struct ExtensionStateInner {
    last_timecode: Option<CaptureTimecode>,
    last_timecode_at: Option<Instant>,
    last_focused_at: Option<Instant>,
    browser_window: Option<BrowserWindowRect>,
    video_rect: Option<VideoRect>,
    browser_fullscreen: bool,
    last_playing: Option<bool>,
    last_frame_dur_ms: Option<f64>,
    suppress_target_updates: bool,
    reload_requested_for: Option<String>,
    reload_requested_at: Option<Instant>,
    reload_notified: bool,
    last_extension_version: Option<String>,
}

#[derive(Clone)]
pub struct ExtensionBridge {
    hub: WsHub,
    bundled_version: Option<String>,
    inner: Arc<Mutex<ExtensionStateInner>>,
}

impl ExtensionBridge {
    pub fn new(hub: WsHub, bundled_version: Option<String>) -> Self {
        Self {
            hub,
            bundled_version,
            inner: Arc::new(Mutex::new(ExtensionStateInner::default())),
        }
    }

    pub fn hub(&self) -> &WsHub {
        &self.hub
    }

    pub fn start_listener(&self, app: AppHandle) {
        let mut rx = self.hub.subscribe();
        let bridge = self.clone();

        tauri::async_runtime::spawn(async move {
            loop {
                match rx.recv().await {
                    Ok(ExtensionMessage::Timecode(tc)) => {
                        bridge.handle_timecode(&app, tc);
                    }
                    Ok(ExtensionMessage::PlayerUiMissing { host }) => {
                        crate::system::diag_log::log_info(&format!("[ext-diag] player UI missing on host: {host}"));
                    }
                    Ok(_) => {}
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
        });
    }

    fn handle_timecode(&self, app: &AppHandle, msg: TimecodeMessage) {
        let now = Instant::now();
        let mut should_reload = false;
        let mut fallback_notify: Option<(String, String)> = None;
        let version_mismatch = match (self.bundled_version.as_deref(), msg.version.as_deref()) {
            (Some(bundled), Some(running)) => {
                compare_versions(bundled, running) == Ordering::Greater
            }
            _ => false,
        };
        let is_busy = app
            .try_state::<AppState>()
            .map(|s| s.capture.is_capturing() || s.recorder.is_in_progress())
            .unwrap_or(false);

        if let Ok(mut guard) = self.inner.lock() {
            if let Some(ref ver) = msg.version {
                guard.last_extension_version = Some(ver.clone());
            }
            if msg.focused {
                guard.last_focused_at = Some(now);
            }
            let accept = msg.focused
                || guard
                    .last_focused_at
                    .map(|t| now.duration_since(t) > Duration::from_millis(FOCUSED_PREFERENCE_WINDOW_MS))
                    .unwrap_or(true);

            if accept {
                guard.last_timecode = Some(CaptureTimecode {
                    title: msg.title.clone(),
                    current_time: msg.current_time,
                    url: msg.url.clone(),
                    video_size: msg.video_size,
                });
                guard.last_timecode_at = Some(now);

                if !guard.suppress_target_updates {
                    guard.browser_window = Some(BrowserWindowRect {
                        left: msg.window_left,
                        top: msg.window_top,
                        width: msg.window_width,
                        height: msg.window_height,
                        inner_width: msg.inner_width,
                        inner_height: msg.inner_height,
                    });
                    guard.video_rect = msg.video_rect;
                    guard.browser_fullscreen = msg.fullscreen;
                    guard.last_playing = msg.playing;
                    guard.last_frame_dur_ms = msg.frame_dur_ms;
                }
            }

            if version_mismatch && !is_busy && !guard.suppress_target_updates {
                if let (Some(running), Some(bundled)) =
                    (msg.version.as_ref(), self.bundled_version.as_ref())
                {
                    if guard.reload_requested_for.as_deref() != Some(running.as_str()) {
                        guard.reload_requested_for = Some(running.clone());
                        guard.reload_requested_at = Some(now);
                        should_reload = true;
                    } else if let Some(req_at) = guard.reload_requested_at {
                        if now.duration_since(req_at)
                            >= Duration::from_millis(EXTENSION_RELOAD_GRACE_MS)
                            && !guard.reload_notified
                        {
                            guard.reload_notified = true;
                            fallback_notify = Some((running.clone(), bundled.clone()));
                        }
                    }
                }
            }
        }

        if should_reload {
            self.hub.broadcast(&AppToExtensionMessage::ReloadExtension);
        } else if let Some((from_v, to_v)) = fallback_notify {
            let lang = app
                .try_state::<AppState>()
                .map(|s| s.settings.get().language)
                .unwrap_or(Lang::Ja);
            let text = match lang {
                Lang::Ja => format!(
                    "ブラウザ拡張を {from_v} → {to_v} に更新しました。ブラウザの拡張機能ページで再読み込みするまで、更新前のバージョンが動作します。"
                ),
                Lang::En => format!(
                    "The browser extension was updated from {from_v} to {to_v}. It keeps running the old version until you reload it on your browser’s extensions page."
                ),
            };
            emit_or_queue_notice(app, "info", &text, true);
        }

        let payload = ExtensionTimecodeEvent {
            title: msg.title,
            current_time: msg.current_time,
            url: msg.url,
            version_mismatch,
        };
        let _ = app.emit("shiori://extension-timecode", payload);
    }

    pub fn snapshot_target(
        &self,
    ) -> (
        Option<CaptureTimecode>,
        Option<Duration>,
        Option<BrowserWindowRect>,
        Option<VideoRect>,
        bool,
    ) {
        let Ok(guard) = self.inner.lock() else {
            return (None, None, None, None, false);
        };
        let age = guard.last_timecode_at.map(|t| t.elapsed());
        (
            guard.last_timecode.clone(),
            age,
            guard.browser_window,
            guard.video_rect,
            guard.browser_fullscreen,
        )
    }

    pub fn snapshot_replay_state(&self) -> (Option<bool>, Option<f64>) {
        self.inner
            .lock()
            .map(|g| (g.last_playing, g.last_frame_dur_ms))
            .unwrap_or((None, None))
    }

    pub fn set_last_timecode(&self, tc: CaptureTimecode) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.last_timecode = Some(tc);
            guard.last_timecode_at = Some(Instant::now());
        }
    }

    /// Atomically applies a fresh `TimecodeMessage` reply (metadata + browser window + video rect +
    /// fullscreen flag) so capture/recording callers never race with `start_listener`.
    /// When `clear_missing_video_rect` is true (still capture), a `None` `video_rect` clears any
    /// stale previous rect; when false (recording), only replies carrying a `video_rect` update
    /// target state (matching `recording.ts:309-314`).
    pub fn apply_timecode_target(&self, msg: &TimecodeMessage, clear_missing_video_rect: bool) {
        if let Ok(mut guard) = self.inner.lock() {
            if !clear_missing_video_rect && msg.video_rect.is_none() {
                return;
            }
            guard.last_timecode = Some(CaptureTimecode {
                title: msg.title.clone(),
                current_time: msg.current_time,
                url: msg.url.clone(),
                video_size: msg.video_size,
            });
            guard.last_timecode_at = Some(Instant::now());
            guard.browser_window = Some(BrowserWindowRect {
                left: msg.window_left,
                top: msg.window_top,
                width: msg.window_width,
                height: msg.window_height,
                inner_width: msg.inner_width,
                inner_height: msg.inner_height,
            });
            guard.video_rect = msg.video_rect;
            guard.browser_fullscreen = msg.fullscreen;
            guard.last_playing = msg.playing;
            guard.last_frame_dur_ms = msg.frame_dur_ms;
        }
    }

    pub fn last_extension_version(&self) -> Option<String> {
        self.inner
            .lock()
            .ok()
            .and_then(|g| g.last_extension_version.clone())
    }

    pub fn set_suppress_target_updates(&self, suppress: bool) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.suppress_target_updates = suppress;
        }
    }

    pub fn send_browser_notice(&self, level: &'static str, message: impl Into<String>) {
        self.send_browser_notice_pending(level, message, false);
    }

    pub fn send_browser_notice_pending(
        &self,
        level: &'static str,
        message: impl Into<String>,
        pending: bool,
    ) {
        self.hub.broadcast(&AppToExtensionMessage::Notice {
            level,
            message: message.into(),
            pending: if pending { Some(true) } else { None },
            id: None,
        });
    }

    /// Sends a warning/error notice to the active browser tab and waits up to 1500ms for
    /// `notice-shown`. If the extension is disconnected or did not display it (e.g. non-streaming
    /// tab), falls back to showing the notice inside the Shiori app window (sticky unless
    /// `transient == true`), matching `app/src/main/browser/browser-notice.ts`.
    pub fn send_watching_notice(
        &self,
        app: &AppHandle,
        level: &'static str,
        message: impl Into<String>,
        transient: bool,
    ) {
        let msg_text = message.into();
        let fallback = |app_h: &AppHandle, lvl: &str, text: &str, is_transient: bool| {
            if is_transient {
                if app_h.get_webview_window("main").is_some() {
                    let _ = app_h.emit(
                        "shiori://app-notice",
                        crate::types::PendingNotice {
                            level: lvl.to_string(),
                            message: text.to_string(),
                            sticky: false,
                        },
                    );
                }
            } else {
                emit_or_queue_notice(app_h, lvl, text, true);
            }
        };

        if !self.hub.has_clients() {
            fallback(app, level, &msg_text, transient);
            return;
        }

        let notice_id = uuid::Uuid::new_v4().to_string();
        let mut rx = self.hub.subscribe();
        self.hub.broadcast(&AppToExtensionMessage::Notice {
            level,
            message: msg_text.clone(),
            pending: None,
            id: Some(notice_id.clone()),
        });

        let app_clone = app.clone();
        let lvl = level.to_string();
        tauri::async_runtime::spawn(async move {
            let deadline = tokio::time::Instant::now() + Duration::from_millis(NOTICE_SHOWN_TIMEOUT_MS);
            loop {
                match tokio::time::timeout_at(deadline, rx.recv()).await {
                    Ok(Ok(ExtensionMessage::NoticeShown { request_id }))
                        if request_id == notice_id =>
                    {
                        return;
                    }
                    Ok(Ok(_)) => continue,
                    Ok(Err(tokio::sync::broadcast::error::RecvError::Lagged(_))) => continue,
                    Ok(Err(tokio::sync::broadcast::error::RecvError::Closed)) | Err(_) => {
                        if transient {
                            if app_clone.get_webview_window("main").is_some() {
                                let _ = app_clone.emit(
                                    "shiori://app-notice",
                                    crate::types::PendingNotice {
                                        level: lvl,
                                        message: msg_text,
                                        sticky: false,
                                    },
                                );
                            }
                        } else {
                            emit_or_queue_notice(&app_clone, &lvl, &msg_text, true);
                        }
                        return;
                    }
                }
            }
        });
    }

    /// Requests a fresh timecode from the extension and waits up to `timeout_ms` (preferring a
    /// focused tab, or accepting an unfocused reply after 100ms grace).
    /// When `hide_player_ui` is true (still capture), broadcasts `pre-capture` first; when false
    /// (recording target probe), sends `request-timecode { immediate: true }` without hiding UI.
    pub async fn request_preferred_timecode(
        &self,
        timeout_ms: u64,
        hide_player_ui: bool,
    ) -> Option<TimecodeMessage> {
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        let request_id = format!("{now_ms}-{}", uuid::Uuid::new_v4());
        let mut rx = self.hub.subscribe();

        if hide_player_ui {
            self.hub.broadcast(&AppToExtensionMessage::PreCapture {
                hold_ms: None,
                video: None,
            });
        }
        self.hub.broadcast(&AppToExtensionMessage::RequestTimecode {
            request_id: request_id.clone(),
            immediate: if hide_player_ui { None } else { Some(true) },
        });

        let overall_deadline = tokio::time::Instant::now() + Duration::from_millis(timeout_ms);
        let mut fallback: Option<TimecodeMessage> = None;
        let mut grace_deadline: Option<tokio::time::Instant> = None;

        loop {
            let next_deadline = match grace_deadline {
                Some(g) => g.min(overall_deadline),
                None => overall_deadline,
            };

            match tokio::time::timeout_at(next_deadline, rx.recv()).await {
                Ok(Ok(ExtensionMessage::Timecode(tc))) => {
                    if tc.request_id.as_deref() != Some(request_id.as_str()) {
                        continue;
                    }
                    if tc.focused {
                        return Some(tc);
                    }
                    if fallback.is_none() {
                        fallback = Some(tc);
                        grace_deadline = Some(
                            tokio::time::Instant::now() + Duration::from_millis(UNFOCUSED_GRACE_MS),
                        );
                    }
                }
                Ok(Ok(_)) => continue,
                Ok(Err(tokio::sync::broadcast::error::RecvError::Lagged(_))) => continue,
                Ok(Err(tokio::sync::broadcast::error::RecvError::Closed)) => return fallback,
                Err(_) => return fallback,
            }
        }
    }
}
