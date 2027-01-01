use std::cmp::Ordering;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager};

use crate::browser::extension_updater::compare_versions;
use crate::browser::ws_server::{
    AppToExtensionMessage, ExtensionMessage, TabSource, TimecodeMessage, VideoRect, VideoSize,
    WsHub,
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
    pub device_pixel_ratio: f64,
    pub maximized: Option<bool>,
}

impl From<&TimecodeMessage> for BrowserWindowRect {
    fn from(msg: &TimecodeMessage) -> Self {
        Self {
            left: msg.window_left,
            top: msg.window_top,
            width: msg.window_width,
            height: msg.window_height,
            inner_width: msg.inner_width,
            inner_height: msg.inner_height,
            device_pixel_ratio: msg.device_pixel_ratio,
            maximized: msg.maximized,
        }
    }
}

#[derive(Debug, Clone)]
pub struct CaptureTimecode {
    pub source: TabSource,
    pub title: String,
    pub current_time: Option<f64>,
    pub url: Option<String>,
    pub video_size: Option<VideoSize>,
    pub frame_dur_ms: Option<f64>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtensionTimecodeEvent {
    pub title: String,
    pub current_time: Option<f64>,
    pub url: Option<String>,
    pub version_mismatch: bool,
}

#[derive(Debug, PartialEq, Eq)]
enum RefreshAction {
    None,
    Reload,
    Notify(String, String),
}

struct ReloadRequest {
    version: String,
    sent: Instant,
    notified: bool,
}

#[derive(Default)]
struct ExtensionStateInner {
    last_timecode: Option<CaptureTimecode>,
    last_timecode_at: Option<Instant>,
    // An unfocused paused player can announce its version first at startup.
    // Keep it as a fallback only until a playing or user-selected tab reports.
    provisional_paused_target: bool,
    last_status: Option<ExtensionTimecodeEvent>,
    last_indicator_at: Option<Instant>,
    browser_window: Option<BrowserWindowRect>,
    video_rect: Option<VideoRect>,
    browser_fullscreen: bool,
    last_playing: Option<bool>,
    suppress_target_updates: bool,
    bundled_version: Option<String>,
    reloads: HashMap<u64, ReloadRequest>,
    disconnected_reloads: HashMap<String, ReloadRequest>,
    last_extension_version: Option<String>,
}

impl ExtensionStateInner {
    fn hide_target(&mut self, hidden: TabSource) -> bool {
        if hidden.tab.is_none() {
            if let Some(request) = self.reloads.remove(&hidden.client) {
                self.disconnected_reloads.insert(request.version.clone(), request);
            }
            if let Some(status) = &mut self.last_status {
                status.version_mismatch = !self.reloads.is_empty();
            }
        }
        if !self.last_timecode.as_ref().is_some_and(|tc| hidden.covers(tc.source)) {
            return false;
        }
        self.last_timecode = None;
        self.last_timecode_at = None;
        self.provisional_paused_target = false;
        self.browser_window = None;
        self.video_rect = None;
        self.last_playing = None;
        true
    }

    fn accepts(&self, msg: &TimecodeMessage, now: Instant) -> bool {
        if msg.focused
            || (self.provisional_paused_target && msg.playing == Some(true))
            || self.last_timecode_at.is_none_or(|t| {
                now.saturating_duration_since(t)
                    > Duration::from_millis(FOCUSED_PREFERENCE_WINDOW_MS)
            })
        {
            return true;
        }
        // Keep the selected player fresh even while a different app has focus.
        // Older extensions only identify a page by its URL and browser window.
        self.last_timecode.as_ref().is_some_and(|prev| {
            prev.source == msg.source
                && (msg.source.tab.is_some()
                    || (prev.url == msg.url
                        && self
                            .browser_window
                            .is_some_and(|w| w.left == msg.window_left && w.top == msg.window_top)))
        })
    }

    fn update_target(&mut self, msg: &TimecodeMessage, now: Instant, disconnected: bool) -> bool {
        if self.suppress_target_updates {
            return false;
        }
        if !disconnected && !self.accepts(msg, now) {
            return false;
        }
        let same_target = self.last_timecode.as_ref().is_some_and(|tc| tc.source == msg.source);
        self.provisional_paused_target = !msg.focused
            && msg.playing == Some(false)
            && msg.request_id.is_none()
            && (!same_target || self.provisional_paused_target);
        self.last_timecode = Some(CaptureTimecode {
            source: msg.source,
            title: msg.title.clone(),
            current_time: msg.current_time,
            url: msg.url.clone(),
            video_size: msg.video_size,
            frame_dur_ms: msg.frame_dur_ms,
        });
        self.last_timecode_at = Some(now);

        self.browser_window = Some(msg.into());
        self.video_rect = msg.video_rect;
        self.browser_fullscreen = msg.fullscreen;
        self.last_playing = msg.playing;
        true
    }

    fn decide_refresh(
        &mut self,
        running: Option<&str>,
        client_id: u64,
        now: Instant,
        is_busy: bool,
    ) -> RefreshAction {
        let Some(bundled) = self.bundled_version.as_deref() else {
            return RefreshAction::None;
        };
        let Some(running) = running else {
            return RefreshAction::None;
        };
        if compare_versions(bundled, running) != Ordering::Greater {
            self.reloads.remove(&client_id);
            return RefreshAction::None;
        }
        if is_busy || self.suppress_target_updates {
            return RefreshAction::None;
        }
        // A reload changes the socket ID. Reuse a recently disconnected request
        // when the same old version returns, without sharing live clients' timers.
        self.disconnected_reloads.retain(|_, r| {
            now.saturating_duration_since(r.sent) <= Duration::from_millis(EXTENSION_RELOAD_GRACE_MS)
        });
        if !self.reloads.get(&client_id).is_some_and(|r| r.version == running) {
            if let Some(previous) = self.disconnected_reloads.remove(running) {
                self.reloads.insert(client_id, previous);
            } else {
                self.reloads.insert(client_id, ReloadRequest {
                    version: running.to_string(),
                    sent: now,
                    notified: false,
                });
                return RefreshAction::Reload;
            }
        }
        match self.check_pending_refresh_timeout(now, false, |id| id == client_id) {
            Some((from, to)) => RefreshAction::Notify(from, to),
            None => RefreshAction::None,
        }
    }

    // A paused player may only send heartbeats. Check live sockets before notifying.
    fn check_pending_refresh_timeout(
        &mut self,
        now: Instant,
        is_busy: bool,
        has_client: impl Fn(u64) -> bool,
    ) -> Option<(String, String)> {
        if is_busy || self.suppress_target_updates {
            return None;
        }
        let bundled = self.bundled_version.as_deref()?;
        for (&id, request) in &mut self.reloads {
            if !request.notified
                && now.saturating_duration_since(request.sent) >= Duration::from_millis(EXTENSION_RELOAD_GRACE_MS)
                && has_client(id)
                && compare_versions(bundled, &request.version) == Ordering::Greater
            {
                request.notified = true;
                return Some((request.version.clone(), bundled.to_string()));
            }
        }
        None
    }

    // A heartbeat updates the connection indicator only. It must never revive
    // a stale capture target or change the playback timeline.
    fn heartbeat(&mut self, now: Instant) -> Option<ExtensionTimecodeEvent> {
        // Many open tabs can all ping at once. Limit renderer updates.
        if self
            .last_indicator_at
            .is_some_and(|at| now.saturating_duration_since(at) < Duration::from_secs(4))
        {
            return None;
        }
        self.last_indicator_at = Some(now);
        Some(self.last_status.clone().unwrap_or(ExtensionTimecodeEvent {
            title: String::new(),
            current_time: None,
            url: None,
            version_mismatch: false,
        }))
    }
}

#[derive(Clone)]
pub struct ExtensionBridge {
    hub: WsHub,
    inner: Arc<Mutex<ExtensionStateInner>>,
}

impl ExtensionBridge {
    pub fn new(hub: WsHub, bundled_version: Option<String>) -> Self {
        let mut inner = ExtensionStateInner::default();
        inner.bundled_version = bundled_version;
        Self {
            hub,
            inner: Arc::new(Mutex::new(inner)),
        }
    }

    pub fn set_bundled_version(&self, version: String) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.bundled_version = Some(version);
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
                    Ok(ExtensionMessage::TabHidden(source)) => {
                        let removed = bridge.inner.lock().is_ok_and(|mut g| g.hide_target(source));
                        if removed {
                            if let Some(state) = app.try_state::<AppState>() {
                                state.recorder.stop_if_active();
                                state.replay.stop_active(&bridge);
                            }
                        }
                    }
                    Ok(ExtensionMessage::Ping) => {
                        let now = Instant::now();
                        let is_busy = app
                            .try_state::<AppState>()
                            .map(|s| s.capture.is_capturing() || s.recorder.is_in_progress())
                            .unwrap_or(false);
                        let (status, fallback_notify) = bridge
                            .inner
                            .lock()
                            .ok()
                            .map(|mut g| {
                                let status = g.heartbeat(now);
                                let notify = g.check_pending_refresh_timeout(
                                    now,
                                    is_busy,
                                    |client_id| bridge.hub.has_client(client_id),
                                );
                                (status, notify)
                            })
                            .unwrap_or((None, None));
                        if let Some((from_v, to_v)) = fallback_notify {
                            bridge.emit_reload_fallback_notice(&app, &from_v, &to_v);
                        }
                        if let Some(status) = status {
                            let _ = app.emit("shiori://extension-timecode", status);
                        }
                    }
                    Ok(ExtensionMessage::PlayerUiMissing { host }) => {
                        crate::system::diag_log::log_info(&format!(
                            "[ext-diag] player UI missing on host: {host}"
                        ));
                    }
                    Ok(_) => {}
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
        });
    }

    fn emit_reload_fallback_notice(&self, app: &AppHandle, from_v: &str, to_v: &str) {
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

    fn handle_timecode(&self, app: &AppHandle, msg: TimecodeMessage) {
        let now = Instant::now();
        let mut selected = false;
        let mut refresh_action = RefreshAction::None;
        let mut version_mismatch = false;
        let is_busy = app
            .try_state::<AppState>()
            .map(|s| s.capture.is_capturing() || s.recorder.is_in_progress())
            .unwrap_or(false);

        if let Ok(mut guard) = self.inner.lock() {
            if let Some(ref ver) = msg.version {
                guard.last_extension_version = Some(ver.clone());
            }
            version_mismatch = match (guard.bundled_version.as_deref(), msg.version.as_deref()) {
                (Some(bundled), Some(running)) => {
                    compare_versions(bundled, running) == Ordering::Greater
                }
                _ => false,
            };
            let disconnected = guard.last_timecode.as_ref().is_some_and(|prev| {
                prev.source.client != msg.source.client && !self.hub.has_client(prev.source.client)
            });
            selected = guard.update_target(&msg, now, disconnected);
            refresh_action = guard.decide_refresh(
                msg.version.as_deref(),
                msg.source.client,
                now,
                is_busy,
            );
            version_mismatch |= !guard.reloads.is_empty();
        }

        if selected {
            if let Some(state) = app.try_state::<AppState>() {
                state.replay.on_target_timecode(&msg);
            }
        }
        match refresh_action {
            RefreshAction::Reload => {
                self.hub
                    .send_to_client(msg.source.client, &AppToExtensionMessage::ReloadExtension);
            }
            RefreshAction::Notify(from_v, to_v) => {
                self.emit_reload_fallback_notice(app, &from_v, &to_v);
            }
            RefreshAction::None => {}
        }

        let payload = ExtensionTimecodeEvent {
            title: msg.title,
            current_time: msg.current_time,
            url: msg.url,
            version_mismatch,
        };
        if let Ok(mut guard) = self.inner.lock() {
            guard.last_status = Some(payload.clone());
            guard.last_indicator_at = Some(now);
        }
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
            .map(|g| {
                (
                    g.last_playing,
                    g.last_timecode.as_ref().and_then(|tc| tc.frame_dur_ms),
                )
            })
            .unwrap_or((None, None))
    }

    pub fn set_last_timecode(&self, tc: CaptureTimecode) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.provisional_paused_target = false;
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
            guard.provisional_paused_target = false;
            guard.last_timecode = Some(CaptureTimecode {
                source: msg.source,
                title: msg.title.clone(),
                current_time: msg.current_time,
                url: msg.url.clone(),
                video_size: msg.video_size,
                frame_dur_ms: msg.frame_dur_ms,
            });
            guard.last_timecode_at = Some(Instant::now());
            guard.browser_window = Some(msg.into());
            guard.video_rect = msg.video_rect;
            guard.browser_fullscreen = msg.fullscreen;
            guard.last_playing = msg.playing;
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
            let deadline =
                tokio::time::Instant::now() + Duration::from_millis(NOTICE_SHOWN_TIMEOUT_MS);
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
                keep_cursor: None,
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
                Ok(Ok(ExtensionMessage::TabHidden(hidden))) => {
                    if fallback.as_ref().is_some_and(|tc| hidden.covers(tc.source)) {
                        fallback = None;
                        grace_deadline = None;
                    }
                }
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

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::browser::ws_server::parse_extension_message;

    fn message(tab: u64) -> TimecodeMessage {
        let raw = serde_json::json!({
            "type":"timecode", "tabId":tab, "title":"Video", "currentTime":1.0,
            "url":"https://example.com/a", "playing":true,
            "windowLeft":0, "windowTop":0, "windowWidth":1280, "windowHeight":800,
            "innerWidth":1280, "innerHeight":720, "devicePixelRatio":1, "maximized":true,
            "videoRect":{"left":0,"top":0,"width":1280,"height":720}
        });
        let Some(ExtensionMessage::Timecode(tc)) = parse_extension_message(&raw.to_string()) else {
            panic!("invalid test timecode")
        };
        tc
    }

    #[test]
    fn both_target_updates_keep_the_page_pixel_ratio() {
        let mut msg = message(1);
        msg.device_pixel_ratio = 1.25;
        let mut state = ExtensionStateInner::default();
        assert!(state.update_target(&msg, Instant::now(), false));
        assert_eq!(state.browser_window.unwrap().device_pixel_ratio, 1.25);
        assert_eq!(state.browser_window.unwrap().maximized, Some(true));
        let bridge = ExtensionBridge::new(WsHub::new(&Default::default()), None);
        bridge.apply_timecode_target(&msg, true);
        assert_eq!(bridge.snapshot_target().2.unwrap().device_pixel_ratio, 1.25);
        assert_eq!(bridge.snapshot_target().2.unwrap().maximized, Some(true));
    }

    pub(crate) fn alternating_tabs() -> Vec<(u64, TimecodeMessage)> {
        let mut state = ExtensionStateInner::default();
        let now = Instant::now();
        let mut accepted = Vec::new();
        for (t, tab) in [(0, 1), (4, 2), (5, 1), (9, 2), (10, 1), (14, 2)] {
            let mut msg = message(tab);
            msg.focused = t == 0;
            if tab == 2 {
                msg.url = Some("https://example.com/b".into());
            }
            if state.update_target(&msg, now + Duration::from_secs(t), false) {
                accepted.push((t, msg));
            }
        }
        accepted
    }

    #[test]
    fn playing_tab_wins_over_passive_paused_tab_in_either_connection_order() {
        let now = Instant::now();
        let mut paused = message(1);
        paused.focused = false;
        paused.playing = Some(false);
        let mut playing = message(2);
        playing.focused = false;
        for order in [[&paused, &playing], [&playing, &paused]] {
            let mut state = ExtensionStateInner::default();
            for msg in order {
                state.update_target(msg, now, false);
            }
            assert_eq!(state.last_timecode.as_ref().unwrap().source, playing.source);
            assert_eq!(state.last_playing, Some(true));
        }
        // A user-selected paused player must still win over background playback.
        let mut state = ExtensionStateInner::default();
        paused.focused = true;
        assert!(state.update_target(&paused, now, false));
        paused.focused = false;
        assert!(state.update_target(&paused, now, false));
        assert!(!state.update_target(&playing, now, false));
    }

    #[test]
    fn switching_apps_keeps_the_selected_tab_fresh_and_focus_can_move() {
        let mut state = ExtensionStateInner::default();
        let now = Instant::now();
        let mut a = message(1);
        let mut b = message(2);
        a.focused = true;
        assert!(state.update_target(&a, now, false));
        a.focused = false;
        for i in 1..=8 {
            let at = now + Duration::from_secs(i * 5);
            assert!(!state.update_target(&b, at, false));
            assert!(state.update_target(&a, at, false));
            assert_eq!(state.last_timecode_at, Some(at));
        }
        let at = now + Duration::from_secs(41);
        b.focused = true;
        assert!(state.update_target(&b, at, false));
        assert!(!state.update_target(&a, at, false));
        b.focused = false;
        b.source.client += 1;
        assert!(!state.update_target(&b, at, false));
        assert!(state.update_target(&b, at, true));
    }

    #[test]
    fn hidden_target_cannot_be_reused_by_replay_or_manual_recording() {
        let mut state = ExtensionStateInner::default();
        let tc = message(4);
        state.update_target(&tc, Instant::now(), false);
        state.suppress_target_updates = true;
        let mut other = message(5);
        other.focused = true;
        assert!(!state.update_target(&other, Instant::now(), false));
        assert!(!state.hide_target(other.source));
        assert!(state.hide_target(tc.source));
        assert!(state.last_timecode.is_none() && state.video_rect.is_none());
        assert!(state.browser_window.is_none() && state.last_timecode_at.is_none());
    }

    #[test]
    fn legacy_tabs_use_url_and_window_and_expire() {
        let now = Instant::now();
        let mut state = ExtensionStateInner::default();
        let mut tc = message(1);
        tc.source.tab = None;
        assert!(state.update_target(&tc, now, false));
        assert!(state.update_target(&tc, now + Duration::from_secs(5), false));
        tc.window_left += 100.0;
        assert!(!state.update_target(&tc, now + Duration::from_secs(10), false));
        tc.window_left = 0.0;
        tc.url = Some("https://example.com/b".into());
        assert!(!state.update_target(&tc, now + Duration::from_secs(10), false));
        assert!(state.update_target(&tc, now + Duration::from_secs(36), false));
    }

    #[test]
    fn paused_heartbeat_preserves_reload_warning_without_refreshing_target() {
        let mut state = ExtensionStateInner::default();
        let now = Instant::now();
        let mut tc = message(1);
        tc.playing = Some(false);
        state.update_target(&tc, now, false);
        state.last_status = Some(ExtensionTimecodeEvent {
            title: tc.title,
            current_time: tc.current_time,
            url: tc.url,
            version_mismatch: true,
        });
        for t in [5, 10, 15, 20, 25, 30] {
            let at = now + Duration::from_secs(t);
            assert!(state.heartbeat(at).unwrap().version_mismatch);
            assert!(state.heartbeat(at).is_none());
        }
        assert_eq!(state.last_timecode_at, Some(now));
        assert_eq!(state.last_playing, Some(false));
    }

    #[test]
    fn refresh_resets_notice_for_new_old_version_and_fires_during_paused_pings() {
        let mut state = ExtensionStateInner::default();
        let t0 = Instant::now();
        // Before bundled_version is synced (e.g. startup sync failed), no reload is requested.
        assert_eq!(
            state.decide_refresh(Some("1.9.3"), 1, t0, false),
            RefreshAction::None
        );
        // Once synced later (e.g. via show_extension_folder), reload is requested once.
        state.bundled_version = Some("2.0.0".into());
        assert_eq!(
            state.decide_refresh(Some("1.9.3"), 1, t0, false),
            RefreshAction::Reload
        );
        state.last_status = Some(ExtensionTimecodeEvent {
            title: "Anime".into(),
            current_time: Some(1.0),
            url: None,
            version_mismatch: true,
        });
        // If the old client already disconnected (e.g. reloaded into 2.0.0 on non-video tabs),
        // a ping from another client must not trigger a stale fallback notice.
        assert_eq!(
            state.check_pending_refresh_timeout(
                t0 + Duration::from_millis(EXTENSION_RELOAD_GRACE_MS),
                false,
                |_| false
            ),
            None
        );
        // While the outdated client stays connected and paused (only ping arrives), 15s triggers notice.
        assert_eq!(
            state.check_pending_refresh_timeout(
                t0 + Duration::from_millis(EXTENSION_RELOAD_GRACE_MS - 1),
                false,
                |id| id == 1
            ),
            None
        );
        assert_eq!(
            state.check_pending_refresh_timeout(
                t0 + Duration::from_millis(EXTENSION_RELOAD_GRACE_MS),
                false,
                |id| id == 1
            ),
            Some(("1.9.3".into(), "2.0.0".into()))
        );
        // Fires only once for the same version.
        assert_eq!(
            state.check_pending_refresh_timeout(
                t0 + Duration::from_millis(EXTENSION_RELOAD_GRACE_MS + 5000),
                false,
                |id| id == 1
            ),
            None
        );
        let t1 = t0 + Duration::from_secs(30);
        assert_eq!(state.decide_refresh(Some("1.9.2"), 2, t1, false), RefreshAction::Reload);
        state.hide_target(TabSource { client: 2, tab: None });
        assert_eq!(
            state.decide_refresh(Some("1.9.2"), 3, t1 + Duration::from_secs(15), false),
            RefreshAction::Notify("1.9.2".into(), "2.0.0".into())
        );
        state.decide_refresh(Some("2.0.0"), 3, t1 + Duration::from_secs(20), false);
        assert!(!state.reloads.contains_key(&3));
        assert!(state.reloads.contains_key(&1));
    }

    #[test]
    fn two_browsers_reload_independently_and_reconnection_does_not_loop() {
        let mut state = ExtensionStateInner::default();
        state.bundled_version = Some("2.0.0".into());
        let now = Instant::now();
        let old = Some("1.9.3");
        assert_eq!(state.decide_refresh(old, 1, now, false), RefreshAction::Reload);
        assert_eq!(state.decide_refresh(old, 2, now, false), RefreshAction::Reload);
        state.decide_refresh(Some("2.0.0"), 2, now, false);
        assert_eq!(state.decide_refresh(old, 1, now, false), RefreshAction::None);
        state.hide_target(TabSource { client: 1, tab: None });
        assert_eq!(state.decide_refresh(old, 3, now, false), RefreshAction::None);
        let later = now + Duration::from_secs(16);
        assert_eq!(state.check_pending_refresh_timeout(later, false, |id| id == 2), None);
        assert!(state.check_pending_refresh_timeout(later, false, |id| id == 3).is_some());
    }
}
