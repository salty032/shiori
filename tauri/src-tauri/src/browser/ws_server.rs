use std::collections::HashMap;
use std::sync::atomic::{AtomicU16, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use futures_util::{SinkExt, StreamExt};
use serde::Serialize;
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{broadcast, mpsc, watch};
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tokio_tungstenite::tungstenite::http::StatusCode;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::Message;

use crate::browser::hotkey::capture_hotkey_main_key;
use crate::types::{Lang, Settings};

// ==== ここから自動生成: wire-limits ====
// 以下は app/src/shared/wire-limits.ts が原本。**手で書き換えない**（test:parity が落とす）。
// 直すときは wire-limits.ts を変えてから app/ で `npm run ext:limits` を実行する。
pub const WS_PORTS: &[u16] = &[39821, 41821, 43821, 45821];
pub const MAX_TITLE_LENGTH: usize = 500;
pub const MAX_URL_LENGTH: usize = 2048;
pub const MAX_WS_PAYLOAD_BYTES: usize = 16384;
pub const MAX_REQUEST_ID_LENGTH: usize = 80;
pub const MAX_TIMECODE_SECONDS: f64 = 10000000.0;
pub const MIN_SCREEN_COORD: f64 = -100000.0;
pub const MAX_SCREEN_COORD: f64 = 100000.0;
pub const MIN_SCREEN_SIZE: f64 = 1.0;
pub const MAX_SCREEN_SIZE: f64 = 20000.0;
pub const MIN_DEVICE_PIXEL_RATIO: f64 = 0.25;
pub const MAX_DEVICE_PIXEL_RATIO: f64 = 8.0;
pub const MIN_SOURCE_FRAME_MS: f64 = 8.333333333333334;
pub const MAX_SOURCE_FRAME_MS: f64 = 100.0;
pub const MAX_EPOCH_MS: f64 = 4102444800000.0;
pub const MAX_PRESENTED_FRAMES: f64 = 100000000.0;
pub const FRAME_THUMB_BASE64_LENGTH: usize = 1368;
// ==== ここまで自動生成: wire-limits ====
const MAX_VERSION_LENGTH: usize = 32;

#[derive(Debug, Clone, Copy)]
pub struct VideoRect {
    pub left: f64,
    pub top: f64,
    pub width: f64,
    pub height: f64,
}

#[derive(Debug, Clone, Copy)]
pub struct VideoSize {
    pub width: f64,
    pub height: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TabSource {
    pub client: u64,
    pub tab: Option<u64>,
}

impl TabSource {
    // A disconnected browser invalidates all its tabs.
    pub fn covers(self, other: Self) -> bool {
        self.client == other.client && (self.tab.is_none() || self.tab == other.tab)
    }
}

#[derive(Debug, Clone)]
pub struct TimecodeMessage {
    pub source: TabSource,
    pub current_time: Option<f64>,
    pub title: String,
    pub url: Option<String>,
    pub focused: bool,
    pub request_id: Option<String>,
    pub window_left: f64,
    pub window_top: f64,
    pub window_width: f64,
    pub window_height: f64,
    pub inner_width: f64,
    pub inner_height: f64,
    pub device_pixel_ratio: f64,
    pub maximized: Option<bool>,
    pub video_rect: Option<VideoRect>,
    pub video_size: Option<VideoSize>,
    pub fullscreen: bool,
    pub playing: Option<bool>,
    pub paused: Option<bool>,
    pub frame_dur_ms: Option<f64>,
    pub version: Option<String>,
}

#[derive(Debug, Clone)]
pub enum ExtensionMessage {
    Timecode(TimecodeMessage),
    TabHidden(TabSource),
    Ping,
    Frame {
        source: TabSource,
        media_time: f64,
        display_at: f64,
        presented_frames: Option<f64>,
        seek_id: Option<u64>,
        presented_at: Option<f64>,
        called_at: Option<f64>,
        thumb: Option<String>,
    },
    FrameGap,
    ClipArmedPainted {
        request_id: String,
        painted_at: f64,
    },
    NoticeShown {
        request_id: String,
    },
    PlayerUiMissing {
        host: String,
    },
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type")]
pub enum AppToExtensionMessage {
    #[serde(rename = "connected")]
    Connected,
    #[serde(rename = "pre-capture")]
    PreCapture {
        #[serde(rename = "holdMs", skip_serializing_if = "Option::is_none")]
        hold_ms: Option<u64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        video: Option<bool>,
        #[serde(rename = "keepCursor", skip_serializing_if = "Option::is_none")]
        keep_cursor: Option<bool>,
    },
    #[serde(rename = "post-capture")]
    PostCapture {
        #[serde(skip_serializing_if = "Option::is_none")]
        immediate: Option<bool>,
    },
    #[serde(rename = "clip-arming")]
    ClipArming {
        label: String,
    },
    #[serde(rename = "clip-armed")]
    ClipArmed {
        #[serde(rename = "requestId")]
        request_id: String,
    },
    #[serde(rename = "request-timecode")]
    RequestTimecode {
        #[serde(rename = "requestId")]
        request_id: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        immediate: Option<bool>,
    },
    #[serde(rename = "reload-extension")]
    ReloadExtension,
    #[serde(rename = "replay-frames")]
    ReplayFrames {
        active: bool,
    },
    #[serde(rename = "notice")]
    Notice {
        level: &'static str,
        message: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        pending: Option<bool>,
        #[serde(skip_serializing_if = "Option::is_none")]
        id: Option<String>,
    },
    #[serde(rename = "settings")]
    Settings {
        #[serde(rename = "captureKey")]
        capture_key: String,
        #[serde(rename = "stepLabels")]
        step_labels: StepLabels,
    },
}

#[derive(Debug, Clone, Serialize)]
pub struct StepLabels {
    pub blocked: &'static str,
    pub dropped: &'static str,
}

pub fn extension_settings_message(settings: &Settings) -> AppToExtensionMessage {
    let step_labels = match settings.language {
        Lang::Ja => StepLabels {
            blocked: "これ以上進めません",
            dropped: "入力が速すぎたため、{count}回分を省略しました",
        },
        Lang::En => StepLabels {
            blocked: "Cannot step any further",
            dropped: "Too fast — dropped {count}",
        },
    };
    AppToExtensionMessage::Settings {
        capture_key: capture_hotkey_main_key(&settings.capture_hotkey),
        step_labels,
    }
}

#[derive(Clone)]
pub struct WsHub {
    active_port: Arc<AtomicU16>,
    allowed_ids: Arc<Mutex<Vec<String>>>,
    initial_settings: Arc<Mutex<AppToExtensionMessage>>,
    clients: Arc<Mutex<HashMap<u64, mpsc::UnboundedSender<String>>>>,
    next_client_id: Arc<AtomicU64>,
    incoming_tx: broadcast::Sender<ExtensionMessage>,
    shutdown_tx: watch::Sender<bool>,
}

impl WsHub {
    pub fn new(settings: &Settings) -> Self {
        let (incoming_tx, _) = broadcast::channel(512);
        let (shutdown_tx, _) = watch::channel(false);
        Self {
            active_port: Arc::new(AtomicU16::new(0)),
            allowed_ids: Arc::new(Mutex::new(settings.allowed_extension_ids.clone())),
            initial_settings: Arc::new(Mutex::new(extension_settings_message(settings))),
            clients: Arc::new(Mutex::new(HashMap::new())),
            next_client_id: Arc::new(AtomicU64::new(1)),
            incoming_tx,
            shutdown_tx,
        }
    }

    pub fn stop(&self) {
        let _ = self.shutdown_tx.send(true);
        self.active_port.store(0, Ordering::Relaxed);
        if let Ok(mut map) = self.clients.lock() {
            map.clear();
        }
    }

    pub fn active_port(&self) -> Option<u16> {
        let p = self.active_port.load(Ordering::Relaxed);
        if p == 0 {
            None
        } else {
            Some(p)
        }
    }

    pub fn has_client(&self, id: u64) -> bool {
        self.clients.lock().is_ok_and(|clients| clients.contains_key(&id))
    }

    pub fn has_clients(&self) -> bool {
        self.clients
            .lock()
            .map(|m| !m.is_empty())
            .unwrap_or(false)
    }

    pub fn subscribe(&self) -> broadcast::Receiver<ExtensionMessage> {
        self.incoming_tx.subscribe()
    }

    pub fn update_settings(&self, settings: &Settings) {
        if let Ok(mut ids) = self.allowed_ids.lock() {
            *ids = settings.allowed_extension_ids.clone();
        }
        let msg = extension_settings_message(settings);
        if let Ok(mut init) = self.initial_settings.lock() {
            *init = msg.clone();
        }
        self.broadcast(&msg);
    }

    pub fn broadcast(&self, msg: &AppToExtensionMessage) {
        let Ok(json) = serde_json::to_string(msg) else {
            return;
        };
        let Ok(mut map) = self.clients.lock() else {
            return;
        };
        map.retain(|_, tx| tx.send(json.clone()).is_ok());
    }

    pub fn send_to_client(&self, client_id: u64, msg: &AppToExtensionMessage) -> bool {
        let Ok(json) = serde_json::to_string(msg) else {
            return false;
        };
        let Ok(mut map) = self.clients.lock() else {
            return false;
        };
        if let Some(tx) = map.get(&client_id) {
            if tx.send(json).is_ok() {
                return true;
            }
            map.remove(&client_id);
        }
        false
    }

    pub fn start(&self, on_all_ports_busy: impl FnOnce() + Send + 'static) {
        let hub = self.clone();
        tauri::async_runtime::spawn(async move {
            let mut bound: Option<(TcpListener, u16)> = None;
            for &port in WS_PORTS {
                match TcpListener::bind(("127.0.0.1", port)).await {
                    Ok(listener) => {
                        bound = Some((listener, port));
                        break;
                    }
                    Err(err) => {
                        crate::system::diag_log::log_warn(&format!("[WS] port {port} unavailable: {err}"));
                    }
                }
            }
            let Some((listener, port)) = bound else {
                crate::system::diag_log::log_error(&format!("[WS] failed to bind any candidate port ({WS_PORTS:?})"));
                on_all_ports_busy();
                return;
            };
            hub.active_port.store(port, Ordering::Relaxed);
            crate::system::diag_log::log_info(&format!("[WS] listening on 127.0.0.1:{port}"));

            let mut shutdown_rx = hub.shutdown_tx.subscribe();
            loop {
                tokio::select! {
                    _ = shutdown_rx.changed() => {
                        if *shutdown_rx.borrow() {
                            break;
                        }
                    }
                    accepted = listener.accept() => {
                        let Ok((stream, _peer)) = accepted else {
                            continue;
                        };
                        let hub_clone = hub.clone();
                        tauri::async_runtime::spawn(async move {
                            handle_connection(stream, hub_clone).await;
                        });
                    }
                }
            }
        });
    }

    fn is_allowed_origin(&self, origin: Option<&str>) -> bool {
        let allowed = self
            .allowed_ids
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default();
        is_allowed_extension_origin(origin, &allowed)
    }
}

async fn handle_connection(mut stream: TcpStream, hub: WsHub) {
    // Peek initial bytes to handle Chrome PNA HTTP OPTIONS preflight before WebSocket upgrade
    let mut peek_buf = [0u8; 4096];
    let Ok(n) = stream.peek(&mut peek_buf).await else {
        return;
    };
    if n == 0 {
        return;
    }
    let header_preview = String::from_utf8_lossy(&peek_buf[..n]);
    if header_preview.starts_with("OPTIONS ") {
        let mut req_buf = vec![0u8; n];
        let _ = stream.read(&mut req_buf).await;
        let origin = extract_http_header(&header_preview, "origin");
        if hub.is_allowed_origin(origin) {
            let origin_val = origin.unwrap_or("*");
            let resp = format!(
                "HTTP/1.1 204 No Content\r\n\
                 Access-Control-Allow-Origin: {origin_val}\r\n\
                 Access-Control-Allow-Private-Network: true\r\n\
                 Access-Control-Allow-Methods: GET, OPTIONS\r\n\
                 Access-Control-Allow-Headers: *\r\n\
                 Content-Length: 0\r\n\
                 Connection: close\r\n\r\n"
            );
            let _ = stream.write_all(resp.as_bytes()).await;
        } else {
            let _ = stream
                .write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .await;
        }
        return;
    }

    let hub_check = hub.clone();
    let mut ws_cfg = WebSocketConfig::default();
    ws_cfg.max_message_size = Some(MAX_WS_PAYLOAD_BYTES);
    ws_cfg.max_frame_size = Some(MAX_WS_PAYLOAD_BYTES);
    let ws_res = tokio_tungstenite::accept_hdr_async_with_config(
        stream,
        move |req: &Request, resp: Response| {
            let origin = req
                .headers()
                .get("origin")
                .and_then(|v| v.to_str().ok());
            if hub_check.is_allowed_origin(origin) {
                Ok(resp)
            } else {
                crate::system::diag_log::log_warn(&format!("[WS] rejected connection with origin: {:?}", origin));
                let mut err = ErrorResponse::new(Some("Forbidden".to_string()));
                *err.status_mut() = StatusCode::FORBIDDEN;
                Err(err)
            }
        },
        Some(ws_cfg),
    )
    .await;

    let Ok(ws_stream) = ws_res else {
        return;
    };

    let (mut ws_sink, mut ws_source) = ws_stream.split();
    let (tx, mut rx) = mpsc::unbounded_channel::<String>();
    let client_id = hub.next_client_id.fetch_add(1, Ordering::Relaxed);

    if let Ok(connected_json) = serde_json::to_string(&AppToExtensionMessage::Connected) {
        let _ = tx.send(connected_json);
    }
    if let Ok(init_settings) = hub.initial_settings.lock() {
        if let Ok(settings_json) = serde_json::to_string(&*init_settings) {
            let _ = tx.send(settings_json);
        }
    }
    if let Ok(mut map) = hub.clients.lock() {
        map.insert(client_id, tx);
    }

    let writer = tauri::async_runtime::spawn(async move {
        while let Some(text) = rx.recv().await {
            if ws_sink.send(Message::Text(text.into())).await.is_err() {
                break;
            }
        }
    });

    while let Some(Ok(msg)) = ws_source.next().await {
        match msg {
            Message::Text(text) => {
                if let Some(parsed) = parse_client_message(text.as_str(), client_id) {
                    let _ = hub.incoming_tx.send(parsed);
                }
            }
            Message::Close(_) => break,
            _ => {}
        }
    }

    if let Ok(mut map) = hub.clients.lock() {
        map.remove(&client_id);
    }
    let _ = hub.incoming_tx.send(ExtensionMessage::TabHidden(TabSource { client: client_id, tab: None }));
    writer.abort();
}

fn extract_http_header<'a>(raw: &'a str, header_name: &str) -> Option<&'a str> {
    for line in raw.lines().skip(1) {
        if let Some((k, v)) = line.split_once(':') {
            if k.trim().eq_ignore_ascii_case(header_name) {
                return Some(v.trim());
            }
        }
    }
    None
}

pub fn is_chrome_extension_id(s: &str) -> bool {
    s.len() == 32 && s.bytes().all(|b| (b'a'..=b'p').contains(&b))
}

fn is_moz_extension_uuid(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() != 36 {
        return false;
    }
    for (i, &ch) in b.iter().enumerate() {
        if matches!(i, 8 | 13 | 18 | 23) {
            if ch != b'-' {
                return false;
            }
        } else if !matches!(ch, b'0'..=b'9' | b'a'..=b'f') {
            return false;
        }
    }
    true
}

pub fn is_allowed_extension_origin(origin: Option<&str>, allowlist: &[String]) -> bool {
    let Some(raw) = origin else {
        return false;
    };
    let trimmed = raw.trim().trim_end_matches('/');
    if let Some(host) = trimmed.strip_prefix("chrome-extension://") {
        if host.contains('/') || !is_chrome_extension_id(host) {
            return false;
        }
        return allowlist.iter().any(|id| id == host);
    }
    if let Some(host) = trimmed.strip_prefix("moz-extension://") {
        if host.contains('/') {
            return false;
        }
        return is_moz_extension_uuid(host);
    }
    false
}

fn bounded_f64(val: Option<&Value>, min: f64, max: f64) -> Option<f64> {
    let v = val?.as_f64()?;
    if v.is_finite() && v >= min && v <= max {
        Some(v)
    } else {
        None
    }
}

fn safe_url(val: Option<&Value>) -> Option<String> {
    let s = val?.as_str()?.trim();
    if s.is_empty() || s.chars().count() > MAX_URL_LENGTH {
        return None;
    }
    let parsed = url::Url::parse(s).ok()?;
    if matches!(parsed.scheme(), "http" | "https") {
        Some(s.to_string())
    } else {
        None
    }
}

fn is_valid_base64_thumb(s: &str) -> bool {
    if s.len() != FRAME_THUMB_BASE64_LENGTH {
        return false;
    }
    let mut seen_pad = false;
    for b in s.bytes() {
        if b == b'=' {
            seen_pad = true;
        } else if seen_pad || !(b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/')) {
            return false;
        }
    }
    true
}

fn safe_rect(val: Option<&Value>) -> Option<VideoRect> {
    let obj = val?.as_object()?;
    let left = bounded_f64(obj.get("left"), MIN_SCREEN_COORD, MAX_SCREEN_COORD)?;
    let top = bounded_f64(obj.get("top"), MIN_SCREEN_COORD, MAX_SCREEN_COORD)?;
    let width = bounded_f64(obj.get("width"), 0.0, MAX_SCREEN_SIZE)?;
    let height = bounded_f64(obj.get("height"), 0.0, MAX_SCREEN_SIZE)?;
    Some(VideoRect {
        left,
        top,
        width,
        height,
    })
}

fn safe_video_size(val: Option<&Value>) -> Option<VideoSize> {
    let obj = val?.as_object()?;
    let width = bounded_f64(obj.get("width"), 1.0, MAX_SCREEN_SIZE)?;
    let height = bounded_f64(obj.get("height"), 1.0, MAX_SCREEN_SIZE)?;
    Some(VideoSize { width, height })
}

#[cfg(test)]
pub fn parse_extension_message(raw: &str) -> Option<ExtensionMessage> {
    parse_client_message(raw, 0)
}

fn parse_client_message(raw: &str, client: u64) -> Option<ExtensionMessage> {
    if raw.len() > MAX_WS_PAYLOAD_BYTES {
        return None;
    }
    let val: Value = serde_json::from_str(raw).ok()?;
    let obj = val.as_object()?;
    let kind = obj.get("type")?.as_str()?;
    let source = TabSource { client, tab: obj.get("tabId").and_then(Value::as_u64) };

    match kind {
        "tab-hidden" if source.tab.is_some() => Some(ExtensionMessage::TabHidden(source)),
        "ping" => Some(ExtensionMessage::Ping),
        "frame-gap" => Some(ExtensionMessage::FrameGap),
        "player-ui-missing" => {
            let host: String = obj
                .get("host")?
                .as_str()?
                .chars()
                .take(MAX_URL_LENGTH)
                .collect();
            if host.is_empty() {
                None
            } else {
                Some(ExtensionMessage::PlayerUiMissing { host })
            }
        }
        "notice-shown" => {
            let request_id: String = obj
                .get("requestId")?
                .as_str()?
                .chars()
                .take(MAX_REQUEST_ID_LENGTH)
                .collect();
            if request_id.is_empty() {
                None
            } else {
                Some(ExtensionMessage::NoticeShown { request_id })
            }
        }
        "clip-armed-painted" => {
            let request_id: String = obj
                .get("requestId")?
                .as_str()?
                .chars()
                .take(MAX_REQUEST_ID_LENGTH)
                .collect();
            let painted_at = bounded_f64(obj.get("paintedAt"), 0.0, MAX_EPOCH_MS)?;
            if request_id.is_empty() {
                None
            } else {
                Some(ExtensionMessage::ClipArmedPainted {
                    request_id,
                    painted_at,
                })
            }
        }
        "frame" => {
            let media_time = bounded_f64(obj.get("mediaTime"), 0.0, MAX_TIMECODE_SECONDS)?;
            let display_at = bounded_f64(obj.get("displayAt"), 0.0, MAX_EPOCH_MS)?;
            let presented_frames =
                bounded_f64(obj.get("presentedFrames"), 0.0, MAX_PRESENTED_FRAMES);
            let presented_at = bounded_f64(obj.get("presentedAt"), 0.0, MAX_EPOCH_MS);
            let called_at = bounded_f64(obj.get("calledAt"), 0.0, MAX_EPOCH_MS);
            let thumb = obj
                .get("thumb")
                .and_then(Value::as_str)
                .filter(|s| is_valid_base64_thumb(s))
                .map(str::to_string);
            Some(ExtensionMessage::Frame {
                source,
                media_time,
                display_at,
                presented_frames,
                seek_id: obj.get("seekId").and_then(Value::as_u64),
                presented_at,
                called_at,
                thumb,
            })
        }
        "timecode" => {
            // Electron ws-server.ts:239,249 requires the `currentTime` key to exist (null or number).
            let current_time = match obj.get("currentTime")? {
                Value::Null => None,
                other => Some(bounded_f64(Some(other), 0.0, MAX_TIMECODE_SECONDS)?),
            };
            let window_left = bounded_f64(obj.get("windowLeft"), MIN_SCREEN_COORD, MAX_SCREEN_COORD)?;
            let window_top = bounded_f64(obj.get("windowTop"), MIN_SCREEN_COORD, MAX_SCREEN_COORD)?;
            let window_width = bounded_f64(obj.get("windowWidth"), MIN_SCREEN_SIZE, MAX_SCREEN_SIZE)?;
            let window_height =
                bounded_f64(obj.get("windowHeight"), MIN_SCREEN_SIZE, MAX_SCREEN_SIZE)?;
            let inner_width = bounded_f64(obj.get("innerWidth"), MIN_SCREEN_SIZE, MAX_SCREEN_SIZE)?;
            let inner_height =
                bounded_f64(obj.get("innerHeight"), MIN_SCREEN_SIZE, MAX_SCREEN_SIZE)?;
            let device_pixel_ratio = bounded_f64(
                obj.get("devicePixelRatio"),
                MIN_DEVICE_PIXEL_RATIO,
                MAX_DEVICE_PIXEL_RATIO,
            )?;

            let title: String = obj
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or("")
                .chars()
                .take(MAX_TITLE_LENGTH)
                .collect();
            let request_id = obj
                .get("requestId")
                .and_then(Value::as_str)
                .map(|s| s.chars().take(MAX_REQUEST_ID_LENGTH).collect::<String>());
            let version = obj
                .get("version")
                .and_then(Value::as_str)
                .map(|s| s.chars().take(MAX_VERSION_LENGTH).collect::<String>());

            Some(ExtensionMessage::Timecode(TimecodeMessage {
                source,
                current_time,
                title,
                url: safe_url(obj.get("url")),
                focused: obj.get("focused").and_then(Value::as_bool) == Some(true),
                request_id,
                window_left,
                window_top,
                window_width,
                window_height,
                inner_width,
                inner_height,
                device_pixel_ratio,
                maximized: obj.get("maximized").and_then(Value::as_bool),
                video_rect: safe_rect(obj.get("videoRect")),
                video_size: safe_video_size(obj.get("videoSize")),
                fullscreen: obj.get("fullscreen").and_then(Value::as_bool) == Some(true),
                paused: obj.get("paused").and_then(Value::as_bool),
                playing: obj.get("playing").and_then(Value::as_bool),
                frame_dur_ms: bounded_f64(
                    obj.get("frameDurMs"),
                    MIN_SOURCE_FRAME_MS,
                    MAX_SOURCE_FRAME_MS,
                ),
                version,
            }))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_chrome_and_firefox_extension_origins() {
        let allow = vec!["cgoodmpndbpjjlhpeimjjjjccioebdpn".to_string()];
        assert!(is_allowed_extension_origin(
            Some("chrome-extension://cgoodmpndbpjjlhpeimjjjjccioebdpn"),
            &allow
        ));
        assert!(!is_allowed_extension_origin(
            Some("chrome-extension://aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"),
            &allow
        ));
        assert!(is_allowed_extension_origin(
            Some("moz-extension://12345678-1234-1234-1234-123456789abc"),
            &allow
        ));
        assert!(!is_allowed_extension_origin(
            Some("https://evil.example"),
            &allow
        ));
    }

    #[test]
    fn frame_seek_id_is_optional_and_preserved() {
        for (field, expected) in [("", None), (r#","seekId":0"#, Some(0)), (r#","seekId":3"#, Some(3))] {
            let raw = format!(r#"{{"type":"frame","displayAt":123456,"mediaTime":1{field}}}"#);
            let Some(ExtensionMessage::Frame { seek_id, .. }) = parse_client_message(&raw, 1)
                else { panic!("invalid frame") };
            assert_eq!(seek_id, expected);
        }
    }

    #[test]
    fn frame_diagnostic_clocks_are_optional_and_bounded() {
        let valid = r#"{"type":"frame","displayAt":123456.5,"mediaTime":1.0,"presentedAt":123440.25,"calledAt":123441.5}"#;
        let Some(ExtensionMessage::Frame {
            display_at,
            presented_at,
            called_at,
            ..
        }) = parse_client_message(valid, 1)
        else {
            panic!("invalid frame")
        };
        assert_eq!(display_at, 123456.5);
        assert_eq!(presented_at, Some(123440.25));
        assert_eq!(called_at, Some(123441.5));

        let out_of_range = r#"{"type":"frame","displayAt":123456.5,"mediaTime":1.0,"presentedAt":-1,"calledAt":99999999999999}"#;
        let Some(ExtensionMessage::Frame {
            presented_at,
            called_at,
            ..
        }) = parse_client_message(out_of_range, 1)
        else {
            panic!("invalid frame")
        };
        assert_eq!(presented_at, None);
        assert_eq!(called_at, None);
    }

    #[test]
    fn frames_are_scoped_to_browser_connection_and_tab() {
        let raw = r#"{"type":"frame","tabId":42,"displayAt":123456,"mediaTime":1}"#;
        for client in [1, 2] {
            let Some(ExtensionMessage::Frame { source, .. }) = parse_client_message(raw, client)
                else { panic!("invalid frame") };
            assert_eq!(source, TabSource { client, tab: Some(42) });
        }
    }

    #[test]
    fn parses_timecode_and_rejects_oversized_payloads() {
        let json = r#"{
            "type": "timecode",
            "currentTime": 42.5,
            "title": "Test Anime Ep 1",
            "url": "https://abema.tv/video/episode/1",
            "focused": true,
            "requestId": "req-1",
            "windowLeft": 0,
            "windowTop": 0,
            "windowWidth": 1920,
            "windowHeight": 1080,
            "innerWidth": 1920,
            "innerHeight": 1000,
            "devicePixelRatio": 1.0,
            "videoRect": {"left": 0, "top": 0, "width": 1920, "height": 1000},
            "videoSize": {"width": 1920, "height": 1080},
            "fullscreen": false,
            "paused": true,
            "frameDurMs": 41.7,
            "version": "1.9.3"
        }"#;
        let msg = parse_extension_message(json).expect("valid timecode");
        match msg {
            ExtensionMessage::Timecode(tc) => {
                assert_eq!(tc.title, "Test Anime Ep 1");
                assert_eq!(tc.maximized, None);
                assert_eq!(tc.paused, Some(true));
                assert_eq!(tc.current_time, Some(42.5));
                assert_eq!(tc.video_size.map(|s| s.height), Some(1080.0));
            }
            _ => panic!("expected timecode"),
        }

        let huge = "x".repeat(MAX_WS_PAYLOAD_BYTES + 1);
        assert!(parse_extension_message(&huge).is_none());
    }
}
