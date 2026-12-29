use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use chrono::Local;
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager};

use crate::browser::bridge::ExtensionBridge;
use crate::browser::ws_server::{AppToExtensionMessage, ExtensionMessage, VideoSize};
use crate::capture::pipeline::{
    compute_video_crop, resolve_capture_height_limit, CaptureDoneEvent,
};
use crate::capture::thumb::{extract_video_thumb, thumb_path_for};
use crate::commands::AppState;
use crate::db::ShioriDb;
use crate::system::busy::BusyTaskKind;
use crate::system::diag_log::{log_error, log_info, log_warn};
use crate::system::settings::SettingsStore;
use crate::system::tray::set_tray_recording;
use crate::types::{CaptureResize, Lang};
use crate::video::ffmpeg::{
    detect_recording_encoder, get_frame_signatures, get_video_frame_pts, get_video_packet_pts,
    DecodedSignatures,
};
use crate::video::frames::{
    apply_anime_gap_estimates, check_table_against_file, count_frame_table,
    find_frame_divergence, fit_source_period_ms, is_steady_sequence, match_frames,
    verify_frame_table, video_bitrate_for, SourceFrame, StoredFrame,
};
use crate::video::rematch::{is_unconfirmed, rematch_from_pictures, RematchRefinement};
use crate::win32::display::{
    display_at_point, enumerate_displays, find_browser_window_at_video, DipRect, PhysicalRect,
};
use crate::win32::wasapi::{start_wasapi_loopback, WasapiHandle};
use crate::win32::wgc::{
    run_wgc_recording, window_target_can_contain_video, WgcCrop, WgcGateState,
    WgcRecordingConfig, WgcRecordingResult, WgcWindowTarget,
};

const RECORDING_TARGET_TIMEOUT_MS: u64 = 700;
const RECORDING_FALLBACK_MAX_AGE_MS: u64 = 1500;
const RECORDER_PREPARE_TIMEOUT_MS: u64 = 4000;
const UI_HOLD_MARGIN_SEC: u64 = 10;
const CLIP_SETTLE_TIMEOUT_MS: u64 = 2000;
const SETTLE_POLL_MS: u64 = 50;
const ARMED_CLEAR_TIMEOUT_MS: u64 = 200;
const ARMED_CAPTURE_MARGIN_MS: f64 = 34.0;
const WATCHDOG_MARGIN_SEC: u64 = 30;
const AUDIO_WARN_POLL_MS: u64 = 50;
const AUDIO_WARN_MAX_POLLS: usize = 100; // 5s (> WASAPI 2s activation timeout)
const RECHECK_YIELD_MS: u64 = 2000;
const MAX_SOURCE_FRAMES: usize = 8000;

#[derive(Debug, PartialEq)]
enum AudioWarning {
    VideoOnly,
    Interrupted,
}

// FFmpeg pads short audio with silence, so mux success alone cannot prove completeness.
fn audio_warning(
    muxed: bool,
    audio: Option<&crate::win32::wasapi::WasapiRecordingResult>,
    init_failed: bool,
    already_warned: bool,
) -> Option<AudioWarning> {
    if muxed {
        return audio.is_some_and(|a| a.interrupted).then_some(AudioWarning::Interrupted);
    }
    (audio.is_some_and(|a| a.total_bytes > 0) || (init_failed && !already_warned))
        .then_some(AudioWarning::VideoOnly)
}

/// What to do with the raw video and audio of a take that will not be saved.
enum RawFiles {
    Discard,
    Keep(Box<dyn FnOnce() + Send>),
}

/// Leaves whatever a failed save had recorded; false if there was nothing.
/// Never write a journal for these: recovery would register a cut-off video as a finished one.
fn keep_raw_files(files: [&Path; 2]) -> bool {
    let mut kept = false;
    for file in files {
        match std::fs::metadata(file) {
            Ok(meta) if meta.len() == 0 => {
                let _ = std::fs::remove_file(file);
            }
            Ok(_) => {
                kept = true;
                log_warn(&format!("[clip] unsaved recording kept at {}", file.display()));
            }
            Err(_) => {}
        }
    }
    kept
}

#[derive(Debug, PartialEq)]
enum Unsaved {
    Empty,
    Failed { reason: String, kept: bool },
}

/// Separates a take with no frames, whose files are removed, from a failed one, whose files stay.
fn recorded_or_unsaved<E: std::fmt::Display>(
    result: Result<Result<WgcRecordingResult, String>, E>,
    video: &Path,
    pcm: &Path,
) -> Result<WgcRecordingResult, Unsaved> {
    let reason = match result {
        Ok(Ok(r)) if !r.drawn_at.is_empty() && r.video_path.is_file() => return Ok(r),
        // Only a clean writer with no input can report zero frames. Never treat
        // an unreadable or partially written file as evidence of an empty take.
        Ok(Ok(r)) if r.drawn_at.is_empty() && match std::fs::metadata(video) {
            Ok(meta) => meta.is_file() && meta.len() == 0,
            Err(e) => e.kind() == std::io::ErrorKind::NotFound,
        } => {
            let _ = std::fs::remove_file(video);
            let _ = std::fs::remove_file(pcm);
            return Err(Unsaved::Empty);
        }
        Ok(Ok(_)) => "frame times and video file do not match".to_string(),
        Ok(Err(err)) => err,
        Err(err) => format!("recording task failed: {err}"),
    };
    Err(Unsaved::Failed { reason, kept: keep_raw_files([video, pcm]) })
}

fn notify_raw_files_kept(app: &AppHandle, lang: Lang, dir: &Path) {
    let msg = match lang {
        Lang::Ja => "録画を保存できませんでした。録画素材は次のフォルダーに残しています。自動では復旧されません。",
        Lang::En => "The recording could not be saved. Its files remain in this folder and will not be recovered automatically.",
    };
    crate::system::window::emit_or_queue_notice(app, "error", &format!("{msg}\n{}", dir.display()), true);
}

#[allow(clippy::too_many_arguments)]
async fn abort_recording_workers(
    stop_flag: &Arc<AtomicBool>,
    collector_stop: &Arc<AtomicBool>,
    collector_task: tauri::async_runtime::JoinHandle<()>,
    mut wgc_handle: tauri::async_runtime::JoinHandle<Result<WgcRecordingResult, String>>,
    wasapi_handle: WasapiHandle,
    temp_video: PathBuf,
    temp_pcm: PathBuf,
    raw: RawFiles,
) {
    stop_flag.store(true, Ordering::SeqCst);
    collector_stop.store(true, Ordering::Relaxed);
    collector_task.abort();
    let audio = tauri::async_runtime::spawn_blocking(move || wasapi_handle.finish()).await;
    if matches!(raw, RawFiles::Discard) {
        let _ = std::fs::remove_file(&temp_pcm);
    } else if let Ok(audio) = audio {
        log_raw_audio_format(audio.as_ref());
    }
    let settle = move || match raw {
        RawFiles::Discard => {
            let _ = std::fs::remove_file(&temp_video);
        }
        RawFiles::Keep(notify) => {
            if keep_raw_files([&temp_video, &temp_pcm]) {
                notify();
            }
        }
    };
    if tokio::time::timeout(Duration::from_secs(2), &mut wgc_handle)
        .await
        .is_ok()
    {
        settle()
    } else {
        // On Windows, removing `temp_video` while FFmpeg still holds it fails. Wait in the
        // background for WGC/FFmpeg to finish so discarded recordings do not pile up.
        tauri::async_runtime::spawn(async move {
            let _ = wgc_handle.await;
            settle();
        });
    }
}

// The PCM has no header, so a kept file is unusable without this line.
fn log_raw_audio_format(audio: Option<&crate::win32::wasapi::WasapiRecordingResult>) {
    if let Some(a) = audio.filter(|a| a.total_bytes > 0) {
        log_warn(&format!("[clip] unsaved audio format: f32le {}Hz {}ch", a.sample_rate, a.channels));
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct StartDoubts {
    not_settled: bool,
    arming_unconfirmed: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct FramesVerifiedEvent {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current_time: Option<f64>,
    pub id: i64,
    pub uncaptured_frames: Option<i32>,
    pub ambiguous_frames: Option<i32>,
    pub source_frames: Option<i32>,
    pub unreported_frames: Option<i32>,
    pub misaligned_frames: Option<i32>,
    pub anime_missing_frames: Option<i32>,
}

enum RecordingState {
    Idle,
    Starting { cancel_requested: bool },
    Recording { stop_flag: Arc<AtomicBool> },
    Finalizing,
}

/// Single state machine owning the entire `Alt+D` recording lifecycle.
#[derive(Clone)]
pub struct VideoRecorder {
    state: Arc<Mutex<RecordingState>>,
    last_supply_fps: Arc<Mutex<Option<f64>>>,
    exiting: Arc<AtomicBool>,
}

impl Default for VideoRecorder {
    fn default() -> Self {
        Self {
            state: Arc::new(Mutex::new(RecordingState::Idle)),
            last_supply_fps: Arc::new(Mutex::new(None)),
            exiting: Arc::default(),
        }
    }
}

// An early worker error can bypass the WGC stop signal. Release exactly once in
// either case, and keep the original watchdog running across both phases.
async fn wait_for_recording<T>(
    stopped: tokio::sync::oneshot::Receiver<std::time::Instant>,
    worker: impl std::future::Future<Output = T>,
    release: impl FnOnce(std::time::Instant),
) -> T {
    tokio::pin!(worker);
    tokio::select! {
        biased;
        signal = stopped => {
            release(signal.unwrap_or_else(|_| std::time::Instant::now()));
            worker.await
        }
        result = &mut worker => {
            release(std::time::Instant::now());
            result
        }
    }
}

impl VideoRecorder {
    pub fn is_in_progress(&self) -> bool {
        self.state
            .lock()
            .map(|g| !matches!(*g, RecordingState::Idle))
            .unwrap_or(false)
    }

    // Call on a worker thread, before tearing down the bridge or launching an installer.
    pub(crate) fn finish_for_exit(&self) {
        self.exiting.store(true, Ordering::SeqCst);
        self.stop_if_active();
        while self.is_in_progress() {
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    pub(crate) fn cancel_exit(&self) {
        self.exiting.store(false, Ordering::SeqCst);
    }

    pub fn stop_if_active(&self) {
        if let Ok(mut guard) = self.state.lock() {
            match &mut *guard {
                RecordingState::Starting { cancel_requested } => *cancel_requested = true,
                RecordingState::Recording { stop_flag } => stop_flag.store(true, Ordering::SeqCst),
                RecordingState::Idle | RecordingState::Finalizing => {}
            }
        }
    }

    pub fn toggle_recording(
        &self,
        app: AppHandle,
        db: ShioriDb,
        settings: SettingsStore,
        bridge: ExtensionBridge,
        ffmpeg_path: PathBuf,
    ) {
        let should_start = {
            let Ok(mut guard) = self.state.lock() else {
                return;
            };
            match &mut *guard {
                RecordingState::Idle => {
                    if self.exiting.load(Ordering::SeqCst) {
                        return;
                    }
                    // Do not start recording when Shiori itself is focused
                    if let Some(win) = app.get_webview_window("main") {
                        if win.is_focused().unwrap_or(false) {
                            return;
                        }
                    }
                    *guard = RecordingState::Starting {
                        cancel_requested: false,
                    };
                    true
                }
                RecordingState::Starting { cancel_requested } => {
                    *cancel_requested = true;
                    false
                }
                RecordingState::Recording { stop_flag } => {
                    stop_flag.store(true, Ordering::SeqCst);
                    false
                }
                RecordingState::Finalizing => false,
            }
        };

        if should_start {
            let rec = self.clone();
            tauri::async_runtime::spawn(async move {
                rec.run_session(app, db, settings, bridge, ffmpeg_path)
                    .await;
            });
        }
    }

    fn set_state(&self, next: RecordingState) {
        if let Ok(mut g) = self.state.lock() {
            *g = next;
        }
    }

    // Cancellation and arming must share a lock: a stop during preparation
    // either prevents recording or signals the installed stop flag.
    fn try_arm(&self, stop_flag: &Arc<AtomicBool>) -> bool {
        let Ok(mut state) = self.state.lock() else {
            return false;
        };
        if !matches!(*state, RecordingState::Starting { cancel_requested: false }) {
            return false;
        }
        *state = RecordingState::Recording {
            stop_flag: stop_flag.clone(),
        };
        true
    }

    fn is_start_canceled(&self) -> bool {
        self.state
            .lock()
            .map(|g| {
                matches!(
                    *g,
                    RecordingState::Starting {
                        cancel_requested: true
                    }
                )
            })
            .unwrap_or(false)
    }

    async fn run_session(
        &self,
        app: AppHandle,
        db: ShioriDb,
        settings_store: SettingsStore,
        bridge: ExtensionBridge,
        ffmpeg_path: PathBuf,
    ) {
        struct SessionCleanup {
            state: Arc<Mutex<RecordingState>>,
            app: AppHandle,
            bridge: ExtensionBridge,
            lang: Lang,
            ui_hidden: bool,
            released: bool,
        }
        impl SessionCleanup {
            fn release_ui_and_tray(&mut self) {
                if !self.released {
                    self.released = true;
                    if self.ui_hidden {
                        self.bridge
                            .hub()
                            .broadcast(&AppToExtensionMessage::PostCapture {
                                immediate: Some(true),
                            });
                    }
                    self.bridge.set_suppress_target_updates(false);
                    set_tray_recording(&self.app, false, self.lang);
                }
            }
        }
        impl Drop for SessionCleanup {
            fn drop(&mut self) {
                self.release_ui_and_tray();
                if let Ok(mut g) = self.state.lock() {
                    *g = RecordingState::Idle;
                }
                if let Some(st) = self.app.try_state::<AppState>() {
                    st.replay.resume_after_recording();
                }
            }
        }

        if let Some(st) = app.try_state::<AppState>() {
            st.replay.suspend_for_recording(&bridge);
        }

        let settings = settings_store.get();
        let lang = settings.language;
        let max_seconds = settings.clip_max_seconds.clamp(5, 30) as u64;

        let mut cleanup = SessionCleanup {
            state: self.state.clone(),
            app: app.clone(),
            bridge: bridge.clone(),
            lang,
            ui_hidden: false,
            released: false,
        };

        if !ffmpeg_path.is_file() {
            bridge.send_watching_notice(
                &app,
                "error",
                match lang {
                    Lang::Ja => "ffmpeg.exe が見つからないため録画できません",
                    Lang::En => "Cannot record: ffmpeg.exe was not found",
                },
                false,
            );
            return;
        }

        if let Some(ref custom_root) = settings.capture_root {
            if !PathBuf::from(custom_root).is_dir() {
                bridge.send_watching_notice(
                    &app,
                    "error",
                    match lang {
                        Lang::Ja => "保存先のフォルダに届きません。ドライブがつながっているか確認するか、設定 > データ で保存先を選び直してください。",
                        Lang::En => "Shiori cannot reach the folder it saves to. Check that the drive is connected, or choose another folder in Settings > Data.",
                    },
                    false,
                );
                return;
            }
        }

        // 1. Ask extension for active video target (immediate=true, no UI hide yet)
        let latest = bridge
            .request_preferred_timecode(RECORDING_TARGET_TIMEOUT_MS, false)
            .await;
        if self.is_start_canceled() {
            return;
        }
        if let Some(ref msg) = latest {
            bridge.apply_timecode_target(msg, true);
        }

        let (tc_opt, tc_age, browser_win_opt, video_rect_opt, browser_fs) =
            bridge.snapshot_target();
        let has_fresh_tc = latest.is_some()
            || tc_age
                .map(|a| a <= Duration::from_millis(RECORDING_FALLBACK_MAX_AGE_MS))
                .unwrap_or(false);
        let can_capture = browser_win_opt.is_some()
            && video_rect_opt
                .map(|r| r.width > 10.0 && r.height > 10.0)
                .unwrap_or(false);

        if tc_opt.is_none() || !has_fresh_tc || !can_capture {
            bridge.send_watching_notice(
                &app,
                "warning",
                match lang {
                    Lang::Ja => "動画を検出できませんでした。対応サイトの動画ページを開き、ブラウザ拡張が有効になっているか確認してください。",
                    Lang::En => "No video found. Open a video page on a supported site and check that the browser extension is enabled.",
                },
                true,
            );
            return;
        }
        let tc = tc_opt.unwrap();
        let browser_win = browser_win_opt.unwrap();
        let video_rect = video_rect_opt.unwrap();

        let displays = enumerate_displays();
        let center_x = browser_win.left + browser_win.width / 2.0;
        let center_y = browser_win.top + browser_win.height / 2.0;
        let Some(display) = display_at_point(&displays, center_x, center_y).cloned() else {
            bridge.send_watching_notice(
                &app,
                "error",
                match lang {
                    Lang::Ja => "録画する画面が見つかりませんでした",
                    Lang::En => "No recording source found",
                },
                false,
            );
            return;
        };

        let Some(phys_crop) = compute_video_crop(
            browser_win,
            video_rect,
            browser_fs,
            display.physical.width as u32,
            display.physical.height as u32,
            display.clone(),
        ) else {
            bridge.send_watching_notice(
                &app,
                "error",
                match lang {
                    Lang::Ja => "動画の表示領域を特定できませんでした。ページを再読み込みして、もう一度お試しください。",
                    Lang::En => "Could not find the video area. Reload the page and try again.",
                },
                false,
            );
            return;
        };

        if self.is_start_canceled() {
            return;
        }

        // Verify the target browser window and crop bounds BEFORE hiding player UI or starting
        // capture/audio workers so uncapturable windows fail cleanly without flickering the page.
        let browser_window = compute_video_crop(
            browser_win,
            video_rect,
            browser_fs,
            display.dip.width.round().max(1.0) as u32,
            display.dip.height.round().max(1.0) as u32,
            display.clone(),
        )
        .and_then(|dip_crop| {
            let video_dip = DipRect {
                x: display.dip.x + f64::from(dip_crop.x),
                y: display.dip.y + f64::from(dip_crop.y),
                width: f64::from(dip_crop.w),
                height: f64::from(dip_crop.h),
            };
            let browser_dip = DipRect {
                x: browser_win.left,
                y: browser_win.top,
                width: browser_win.width,
                height: browser_win.height,
            };
            find_browser_window_at_video(&displays, video_dip, browser_dip)
        });
        let even_w = (phys_crop.w & !1).max(2);
        let even_h = (phys_crop.h & !1).max(2);
        let wgc_window_target = browser_window
            .map(|w| WgcWindowTarget {
                hwnd: w.hwnd,
                video_screen_rect: PhysicalRect {
                    x: display.physical.x + phys_crop.x as i32,
                    y: display.physical.y + phys_crop.y as i32,
                    width: phys_crop.w as i32,
                    height: phys_crop.h as i32,
                },
                window_rect: w.window_rect,
                extended_bounds: w.extended_bounds,
            })
            .filter(|wt| window_target_can_contain_video(*wt, even_w, even_h));
        let Some(wgc_window_target) = wgc_window_target else {
            bridge.send_watching_notice(
                &app,
                "warning",
                match lang {
                    Lang::Ja => "ブラウザのウィンドウを特定できなかったため録画できませんでした。動画が表示されている状態で、もう一度お試しください。",
                    Lang::En => "Could not identify the browser window to record. Make sure the video is visible and try again.",
                },
                true,
            );
            return;
        };
        let browser_pid = browser_window.map(|w| w.pid);

        // 2. Hide player UI, lock target updates, start collecting source frames BEFORE pre-capture
        bridge.set_suppress_target_updates(true);

        let mut frame_rx = bridge.hub().subscribe();
        let target_source = tc.source;
        // Target selection is locked during recording. Follow pause/resume
        // on this subscription without allowing another tab to take over.
        let target_url = tc.url.clone();
        let paused = Arc::new(AtomicBool::new(false));
        let paused_for_feed = paused.clone();
        let pauses = Arc::new(Mutex::new(super::pause::PauseHistory::default()));
        let feed_pauses = pauses.clone();
        let collected_frames = Arc::new(Mutex::new(Vec::<SourceFrame>::new()));
        let report_gaps = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let frames_collector_stop = Arc::new(AtomicBool::new(false));
        let frames_buf = collected_frames.clone();
        let gaps_counter = report_gaps.clone();
        let collector_stop = frames_collector_stop.clone();
        let collector_task = tauri::async_runtime::spawn(async move {
            let mut cap_logged = false;
            loop {
                if collector_stop.load(Ordering::Relaxed) {
                    break;
                }
                match tokio::time::timeout(Duration::from_millis(50), frame_rx.recv()).await {
                    Ok(Ok(ExtensionMessage::Timecode(msg))) if msg.source == target_source => {
                        if msg.url == target_url {
                            if let Ok(mut history) = feed_pauses.lock() {
                                let now = SystemTime::now().duration_since(UNIX_EPOCH)
                                    .unwrap_or_default().as_secs_f64() * 1000.;
                                history.observe(now, msg.paused);
                            }
                        }
                        paused_for_feed.store(
                            msg.url == target_url && msg.playing == Some(false),
                            Ordering::Release,
                        );
                    }
                    Ok(Ok(ExtensionMessage::FrameGap)) => {
                        gaps_counter.fetch_add(1, Ordering::Relaxed);
                    }
                    Ok(Ok(ExtensionMessage::Frame {
                        source,
                        media_time,
                        display_at,
                        presented_frames,
                        seek_id,
                        presented_at,
                        called_at,
                        thumb,
                    })) => {
                        if source != target_source {
                            continue;
                        }
                        if let Ok(mut list) = frames_buf.lock() {
                            if list.len() >= MAX_SOURCE_FRAMES {
                                if !cap_logged {
                                    cap_logged = true;
                                    log_warn(&format!("[frame-feed] source frame reports hit the cap ({MAX_SOURCE_FRAMES})"));
                                }
                                continue;
                            }
                            list.push(SourceFrame {
                                media_time,
                                display_at,
                                presented_at,
                                called_at,
                                presented_frames: presented_frames.map(|v| v.round() as i64),
                                seek_id,
                                thumb,
                            });
                        }
                    }
                    Ok(Ok(_)) => continue,
                    Ok(Err(tokio::sync::broadcast::error::RecvError::Lagged(_))) => continue,
                    Ok(Err(tokio::sync::broadcast::error::RecvError::Closed)) => break,
                    Err(_) => continue,
                }
            }
        });

        cleanup.ui_hidden = true;
        bridge.hub().broadcast(&AppToExtensionMessage::PreCapture {
            hold_ms: Some((max_seconds + UI_HOLD_MARGIN_SEC) * 1000),
            video: Some(true),
        });
        bridge.hub().broadcast(&AppToExtensionMessage::ClipArming {
            label: match lang {
                Lang::Ja => "録画の準備中".to_string(),
                Lang::En => "Getting ready to record".to_string(),
            },
        });

        // 3. Start WGC capture + WASAPI loopback BEFORE wait_for_steady_frames so settle checks
        //    observe the real capture load (matching app/src/main/video/recording.ts:384-434).
        let stop_flag = Arc::new(AtomicBool::new(false));
        let capture_ready = Arc::new(AtomicBool::new(false));
        let display_ambiguous = Arc::new(AtomicBool::new(false));
        let recording_started = Arc::new(AtomicBool::new(false));
        let arming_unconfirmed_flag = Arc::new(AtomicBool::new(false));
        let audio_init_failed = Arc::new(AtomicBool::new(false));
        let audio_warned = Arc::new(AtomicBool::new(false));
        let (capture_stopped, stopped) = tokio::sync::oneshot::channel();
        let wgc_gate = Arc::new(Mutex::new(WgcGateState {
            capture_stopped: Some(capture_stopped),
            ..Default::default()
        }));

        let encoder = detect_recording_encoder(&ffmpeg_path);
        let run_id = uuid::Uuid::new_v4();
        let temp_dir = db.paths.data_dir.join("pending-recordings");
        if std::fs::create_dir_all(&temp_dir).is_err() || !db.paths.is_owned_path(&temp_dir) {
            frames_collector_stop.store(true, Ordering::Relaxed);
            collector_task.abort();
            bridge.send_watching_notice(&app, "error", match lang {
                Lang::Ja => "録画用の作業フォルダーを作成できませんでした。",
                Lang::En => "Could not create the recording folder.",
            }, false);
            return;
        }
        let temp_video = temp_dir.join(format!("{run_id}.{}", encoder.temp_ext()));
        let temp_pcm = temp_dir.join(format!("{run_id}.pcm"));

        let wasapi_handle = start_wasapi_loopback(
            temp_pcm.clone(),
            browser_pid,
            recording_started.clone(),
            stop_flag.clone(),
            audio_init_failed.clone(),
        );

        let supply_fps_est = self
            .last_supply_fps
            .lock()
            .ok()
            .and_then(|g| *g)
            .unwrap_or(60.0);
        let hint_source_fps = latest
            .as_ref()
            .and_then(|m| m.frame_dur_ms)
            .filter(|&d| d > 0.0)
            .map(|d| 1000.0 / d);
        let bitrate_bps = video_bitrate_for(supply_fps_est, hint_source_fps);

        let source_video_size = latest.as_ref().and_then(|m| m.video_size).or(tc.video_size);
        let output_size = resolve_video_output_size(
            phys_crop.w,
            phys_crop.h,
            phys_crop.inset,
            settings.capture_resize,
            source_video_size,
        );
        let wgc_crop = WgcCrop {
            x: phys_crop.x,
            y: phys_crop.y,
            width: phys_crop.w,
            height: phys_crop.h,
        };
        let wgc_cfg = WgcRecordingConfig {
            video_bitrate_bps: bitrate_bps,
            encoder,
            output_size,
        };
        let dev_name = display.device_name.clone();
        let ff_wgc = ffmpeg_path.clone();
        let temp_video_wgc = temp_video.clone();
        let wgc_gate_arg = wgc_gate.clone();
        let wgc_ready_arg = capture_ready.clone();
        let wgc_ambiguous_arg = display_ambiguous.clone();
        let wgc_started_arg = recording_started.clone();
        let wgc_unconfirmed_arg = arming_unconfirmed_flag.clone();
        let wgc_stop_arg = stop_flag.clone();

        let wgc_finished = Arc::new(AtomicBool::new(false));
        let wgc_finished_arg = wgc_finished.clone();
        let wgc_handle = tauri::async_runtime::spawn_blocking(move || {
            let res = run_wgc_recording(
                &dev_name,
                wgc_crop,
                Some(wgc_window_target),
                wgc_cfg,
                &ff_wgc,
                temp_video_wgc,
                wgc_gate_arg,
                wgc_ready_arg,
                wgc_ambiguous_arg,
                wgc_started_arg,
                wgc_unconfirmed_arg,
                wgc_stop_arg,
            );
            wgc_finished_arg.store(true, Ordering::SeqCst);
            res
        });

        // Wait up to RECORDER_PREPARE_TIMEOUT_MS (4000ms) for WGC capture to initialize
        let prepare_deadline =
            tokio::time::Instant::now() + Duration::from_millis(RECORDER_PREPARE_TIMEOUT_MS);
        while !capture_ready.load(Ordering::SeqCst) {
            if self.is_start_canceled() {
                abort_recording_workers(
                    &stop_flag,
                    &frames_collector_stop,
                    collector_task,
                    wgc_handle,
                    wasapi_handle,
                    temp_video,
                    temp_pcm,
                    RawFiles::Discard,
                )
                .await;
                return;
            }
            if wgc_finished.load(Ordering::SeqCst)
                || tokio::time::Instant::now() >= prepare_deadline
            {
                abort_recording_workers(
                    &stop_flag,
                    &frames_collector_stop,
                    collector_task,
                    wgc_handle,
                    wasapi_handle,
                    temp_video,
                    temp_pcm,
                    RawFiles::Discard,
                )
                .await;
                bridge.send_watching_notice(
                    &app,
                    "error",
                    match lang {
                        Lang::Ja => "レコーダーの準備に失敗しました。もう一度お試しください。",
                        Lang::En => "Could not start the recorder. Please try again.",
                    },
                    false,
                );
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        if display_ambiguous.load(Ordering::SeqCst) {
            log_warn("[clip] recording display could not be identified among multiple screens");
            bridge.send_watching_notice(
                &app,
                "warning",
                match lang {
                    Lang::Ja => "録画対象の画面を特定できませんでした。別のモニターが録画されている可能性があります。",
                    Lang::En => "Could not tell which display to record. Another monitor may have been captured.",
                },
                false,
            );
        }

        // 4. Wait up to CLIP_SETTLE_TIMEOUT_MS for source frames to settle under live WGC load
        let settle_deadline =
            tokio::time::Instant::now() + Duration::from_millis(CLIP_SETTLE_TIMEOUT_MS);
        let mut settled = false;
        loop {
            if self.is_start_canceled() {
                abort_recording_workers(
                    &stop_flag,
                    &frames_collector_stop,
                    collector_task,
                    wgc_handle,
                    wasapi_handle,
                    temp_video,
                    temp_pcm,
                    RawFiles::Discard,
                )
                .await;
                return;
            }
            let steady = collected_frames
                .lock()
                .map(|list| {
                    let times: Vec<f64> = list.iter().map(|f| f.media_time).collect();
                    is_steady_sequence(&times)
                })
                .unwrap_or(false);
            if steady {
                settled = true;
                break;
            }
            if tokio::time::Instant::now() >= settle_deadline {
                break;
            }
            tokio::time::sleep(Duration::from_millis(SETTLE_POLL_MS)).await;
        }

        // 5. Clear the "Preparing to record" badge and wait up to 200ms for repaint confirmation
        let (painted_at, arming_deadline) = clear_arming_overlay(&bridge).await;
        if !self.try_arm(&stop_flag) {
            abort_recording_workers(
                &stop_flag,
                &frames_collector_stop,
                collector_task,
                wgc_handle,
                wasapi_handle,
                temp_video,
                temp_pcm,
                RawFiles::Discard,
            )
            .await;
            return;
        }

        if painted_at.is_none() {
            arming_unconfirmed_flag.store(true, Ordering::SeqCst);
        }
        if let Ok(mut g) = wgc_gate.lock() {
            g.clean_after_ms = painted_at.map(|p| p + ARMED_CAPTURE_MARGIN_MS);
            g.clean_deadline_ms = Some(arming_deadline);
            g.armed = true;
        }

        // 6. Recording is armed: update tray, start max-seconds timer + 30s watchdog
        set_tray_recording(&app, true, lang);

        let timer_flag = stop_flag.clone();
        let max_timer = tauri::async_runtime::spawn(async move {
            tokio::time::sleep(Duration::from_secs(max_seconds)).await;
            timer_flag.store(true, Ordering::SeqCst);
        });

        // Notify user if audio loopback fails during startup or mid-recording (polling beyond
        // WASAPI's 2s activation timeout so late failures are never missed).
        let audio_warn_flag = audio_init_failed.clone();
        let audio_warn_sent = audio_warned.clone();
        let audio_warn_stop = stop_flag.clone();
        let audio_warn_bridge = bridge.clone();
        let audio_warn_app = app.clone();
        let audio_warn_task = tauri::async_runtime::spawn(async move {
            for _ in 0..AUDIO_WARN_MAX_POLLS {
                if audio_warn_stop.load(Ordering::Relaxed) {
                    return;
                }
                if audio_warn_flag.load(Ordering::Relaxed) {
                    if !audio_warn_sent.swap(true, Ordering::SeqCst) {
                        audio_warn_bridge.send_watching_notice(
                            &audio_warn_app,
                            "warning",
                            match lang {
                                Lang::Ja => "音声なしで録画しています（音声デバイスの初期化に失敗しました）。",
                                Lang::En => "Recording without audio — the audio device could not be started.",
                            },
                            false,
                        );
                    }
                    return;
                }
                tokio::time::sleep(Duration::from_millis(AUDIO_WARN_POLL_MS)).await;
            }
        });

        let watchdog_timeout = Duration::from_secs(max_seconds + WATCHDOG_MARGIN_SEC);
        let mut wgc_handle = wgc_handle;
        let mut busy_guard = None;
        let mut paused_at_stop = false;
        let finish = wait_for_recording(stopped, &mut wgc_handle, |started| {
            max_timer.abort();
            audio_warn_task.abort();
            stop_flag.store(true, Ordering::SeqCst);
            frames_collector_stop.store(true, Ordering::Relaxed);
            paused_at_stop = paused.load(Ordering::Acquire);
            self.set_state(RecordingState::Finalizing);
            busy_guard = app
                .try_state::<AppState>()
                .map(|s| s.busy.begin(BusyTaskKind::ClipSave));
            cleanup.release_ui_and_tray();
            log_info(&format!("[clip] stop to UI release_ms={}", started.elapsed().as_millis()));
        });
        let wgc_res = match tokio::time::timeout(watchdog_timeout, finish).await {
            Ok(res) => res,
            Err(_) => {
                log_error("[clip] watchdog: recording exceeded maxSeconds + 30s, forcing reset");
                max_timer.abort();
                audio_warn_task.abort();
                cleanup.release_ui_and_tray();
                let notify_app = app.clone();
                abort_recording_workers(
                    &stop_flag,
                    &frames_collector_stop,
                    collector_task,
                    wgc_handle,
                    wasapi_handle,
                    temp_video,
                    temp_pcm,
                    RawFiles::Keep(Box::new(move || notify_raw_files_kept(&notify_app, lang, &temp_dir))),
                )
                .await;
                bridge.send_watching_notice(
                    &app,
                    "error",
                    match lang {
                        Lang::Ja => "録画処理がタイムアウトしました。もう一度お試しください。",
                        Lang::En => "Recording timed out. Please try again.",
                    },
                    false,
                );
                return;
            }
        };

        let _busy_guard = busy_guard;
        let save_start = std::time::Instant::now();
        let _ = tokio::time::timeout(Duration::from_millis(200), collector_task).await;

        let audio_res = tauri::async_runtime::spawn_blocking(move || wasapi_handle.finish())
            .await
            .ok()
            .flatten();

        let gaps_seen = report_gaps.load(Ordering::Relaxed);
        if gaps_seen > 0 {
            log_info(&format!(
                "[frame-match] source frame reports were interrupted {gaps_seen} time(s) during the recording"
            ));
        }

        let start_doubts = StartDoubts {
            not_settled: !settled,
            arming_unconfirmed: arming_unconfirmed_flag.load(Ordering::Relaxed),
        };

        let recorded = recorded_or_unsaved(wgc_res, &temp_video, &temp_pcm);
        let mut wgc = match recorded {
            Ok(r) => r,
            Err(Unsaved::Failed { reason, kept }) => {
                log_error(&format!("[clip] WGC recording error: {reason}"));
                if kept {
                    log_raw_audio_format(audio_res.as_ref());
                    notify_raw_files_kept(&app, lang, &temp_dir);
                }
                bridge.send_watching_notice(
                    &app,
                    "error",
                    match lang {
                        Lang::Ja => "録画の保存に失敗しました",
                        Lang::En => "Could not save the recording",
                    },
                    false,
                );
                return;
            }
            Err(Unsaved::Empty) => {
                bridge.send_watching_notice(
                    &app,
                    "warning",
                    match lang {
                        Lang::Ja => "録画データが空でした。短すぎる録画は保存されません。",
                        Lang::En => "The recording was empty. Very short recordings are not saved.",
                    },
                    true,
                );
                return;
            }
        };

        let source_frames = collected_frames
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default();

        // 5. Mux audio + move into captures/<YYYY-MM>/ + generate thumbnail + insert DB + match frames
        let active_capture_dir = db.paths.active_capture_dir(&settings);
        let db_save = db.clone();
        let ff_save = ffmpeg_path.clone();
        let audio_done = std::time::Instant::now();
        let notify_clip = settings.clip_notify;
        let last_supply_slot = self.last_supply_fps.clone();

        struct FinalizedClip {
            verification: crate::db::ClipVerification,
            id: i64,
            final_path: PathBuf,
            thumb_path: Option<PathBuf>,
            drawn_at: Vec<f64>,
            signatures: Vec<Vec<u8>>,
            source_frames: Vec<SourceFrame>,
            table: Vec<StoredFrame>,
            duration_sec: f64,
            initial_missed: i32,
        }

        let registration_app = app.clone();
        // Without a journal, startup will not retry the raw files a crash leaves behind.
        let journaled = Arc::new(AtomicBool::new(false));
        let journaled_arg = journaled.clone();
        let (raw_dir, raw_video) = (temp_dir.clone(), temp_video.clone());
        let raw_audio = audio_res.clone();
        let audio_failed_for_finalize = audio_init_failed.clone();
        let audio_warned_for_finalize = audio_warned.clone();
        let finalize_res = tauri::async_runtime::spawn_blocking(move || -> Result<FinalizedClip, String> {
            let held = temp_video.with_extension("hold.mkv");
            // A stationary window can stop delivering WGC frames. Only extend a
            // confirmed pause; an interrupted capture must not look complete.
            let end = wgc.stopped_ms.min(wgc.drawn_at[0] + max_seconds as f64 * 1000.);
            if paused_at_stop && end - wgc.drawn_at.last().unwrap() > 100. {
                let start = wgc.drawn_at[0];
                let count = wgc.drawn_at.len();
                if let Some(edge) = super::pause::PauseEdges::plan(
                    &mut wgc.drawn_at, &mut wgc.signatures, start, end,
                ) {
                    match edge.render(&ff_save, &wgc.video_path, &held, encoder) {
                        Ok(()) => wgc.video_path = held,
                        Err(err) => {
                            wgc.drawn_at.truncate(count);
                            wgc.signatures.truncate(count);
                            log_warn(&format!("[clip] keeping original recording: {err}"));
                            crate::system::window::emit_or_queue_notice(&registration_app, "warning", match lang {
                                Lang::Ja => "末尾の一時停止時間を含められなかったため、録画できたところまで保存します。",
                                Lang::En => "The final pause could not be included. Saving the recorded portion.",
                            }, true);
                        }
                    }
                }
            }
            let now_ms = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_millis() as i64)
                .unwrap_or(0);
            let ym = Local::now().format("%Y-%m").to_string();
            let sub_dir = active_capture_dir.join(ym);
            let final_path = sub_dir.join(format!("cap_{now_ms}_{run_id}.{}", encoder.final_ext()));

            let duration_sec = if wgc.drawn_at.len() >= 2 {
                ((wgc.drawn_at.last().unwrap() - wgc.drawn_at[0]) / 1000.0).max(0.1)
            } else {
                0.1
            };
            if duration_sec >= 0.5 && wgc.drawn_at.len() >= 5 {
                let measured_supply = (wgc.drawn_at.len() as f64) / duration_sec;
                if measured_supply.is_finite() && measured_supply > 0.0 {
                    if let Ok(mut slot) = last_supply_slot.lock() {
                        *slot = Some(measured_supply);
                    }
                }
            }

            let source_fps = if source_frames.len() >= 20 {
                fit_source_period_ms(&source_frames).and_then(|p| {
                    let fps = 1000.0 / p;
                    if (1.0..=240.0).contains(&fps) {
                        Some((fps * 1000.0).round() / 1000.0)
                    } else {
                        None
                    }
                })
            } else {
                None
            };

            let mut matched = match_frames(&source_frames, &wgc.drawn_at, None);
            if let (Some(rows), Ok(history)) = (matched.as_mut(), pauses.lock()) {
                history.mark(rows, &wgc.drawn_at);
            }
            let recorded_start_time = matched
                .as_ref()
                .and_then(|t| t.first())
                .map(|f| f.media_time)
                .filter(|t| t.is_finite() && *t >= 0.0);
            let title_opt = if tc.title.trim().is_empty() {
                None
            } else {
                Some(tc.title.as_str())
            };

            let pending = crate::capture::recovery::Pending {
                file: final_path.clone(),
                captured_at: now_ms,
                title: title_opt.map(str::to_owned),
                current_time: recorded_start_time.or(tc.current_time),
                url: tc.url.clone(),
                width: wgc.width as i32,
                height: wgc.height as i32,
                duration: Some(duration_sec),
                fps: source_fps,
                frames: matched.as_deref().filter(|rows| !rows.is_empty()).map(super::frames::encode_frames),
                recording: Some(crate::capture::recovery::RecordingParts {
                    id: run_id.to_string(),
                    held: wgc.video_path != temp_video,
                    audio: audio_res.as_ref().filter(|a| a.total_bytes > 0 && a.pcm_path.is_file())
                        .map(|a| (a.sample_rate, a.channels)),
                }),
            };
            let journal = pending.journal(&db_save);
            journaled_arg.store(journal.is_ok(), Ordering::SeqCst);
            let mux_start = std::time::Instant::now();
            let muxed = pending.publish(&db_save, &ff_save, false).map_err(|err| {
                if journal.is_err() { log_raw_audio_format(audio_res.as_ref()); }
                let msg = match (lang, journal.is_ok()) {
                    (Lang::Ja, true) => "録画素材を保管しました。次回起動時に保存を再試行します。",
                    (Lang::En, true) => "Recording files retained. Shiori will retry saving at next startup.",
                    (Lang::Ja, false) => "自動復旧の記録を作れませんでした。次の録画素材を保管してください。",
                    (Lang::En, false) => "Could not schedule recovery. Keep these recording files.",
                };
                crate::system::window::emit_or_queue_notice(&registration_app, "error",
                    &format!("{msg}\n{}", temp_dir.display()), true);
                err
            })?;
            let mux_done = std::time::Instant::now();
            match audio_warning(
                muxed,
                audio_res.as_ref(),
                audio_failed_for_finalize.load(Ordering::Relaxed),
                audio_warned_for_finalize.swap(true, Ordering::SeqCst),
            ) {
                Some(AudioWarning::VideoOnly) => super::notify_audio_fallback(&registration_app, lang),
                Some(AudioWarning::Interrupted) => {
                    let message = match lang {
                        Lang::Ja => "録画中に音声の記録が途切れました。映像と、録れたところまでの音声を保存しました。",
                        Lang::En => "Audio recording was interrupted. The video was saved with the audio captured up to that point.",
                    };
                    crate::system::window::emit_or_queue_notice(&registration_app, "warning", message, true);
                }
                None => {}
            }

            let thumb_path = thumb_path_for(&db_save.paths, &final_path, ".png");
            let thumb_ok = extract_video_thumb(&ff_save, &final_path, &thumb_path).is_ok();
            let thumb_str = if thumb_ok {
                Some(thumb_path.to_string_lossy().to_string())
            } else {
                None
            };

            let db_start = std::time::Instant::now();
            let (id, verification) = db_save.register_verifying_clip(|| {
                pending.commit(&registration_app, lang, &db_save, thumb_str.as_deref(), journal)
            })?;

            #[cfg(debug_assertions)]
            if std::env::var("SHIORI_POSITION_TEST").as_deref() == Ok("1") {
                let env = crate::win32::recording_env::snapshot(
                    &display.device_name, wgc.width, wgc.height, encoder.name(),
                );
                log_info(&format!("[frame-env] image {id} manual {env}"));
            }
            log_info(&format!(
                "[clip] save {id}: feed_audio_ms={} prepare_ms={} mux_ms={} thumb_ms={} db_ms={}",
                (audio_done - save_start).as_millis(), (mux_start - audio_done).as_millis(),
                (mux_done - mux_start).as_millis(), (db_start - mux_done).as_millis(),
                db_start.elapsed().as_millis(),
            ));
            let (table, initial_missed) = if let Some(table) = matched {
                let counts = count_frame_table(&table);
                (table, counts.uncaptured)
            } else {
                (Vec::new(), 0)
            };

            Ok(FinalizedClip {
                verification,
                id,
                final_path,
                thumb_path: if thumb_ok { Some(thumb_path) } else { None },
                drawn_at: wgc.drawn_at,
                signatures: wgc.signatures,
                source_frames,
                table,
                duration_sec,
                initial_missed,
            })
        })
        .await;

        if finalize_res.is_err() && !journaled.load(Ordering::SeqCst) && keep_raw_files([&raw_video, &temp_pcm]) {
            log_raw_audio_format(raw_audio.as_ref());
            notify_raw_files_kept(&app, lang, &raw_dir);
        }
        match finalize_outcome(finalize_res) {
            Ok(clip) => {
                let _ = app.emit(
                    "shiori://capture",
                    CaptureDoneEvent {
                        id: Some(clip.id),
                        image_path: clip.final_path.to_string_lossy().to_string(),
                    },
                );
                if let Some(ref thumb) = clip.thumb_path {
                    if let Some(state) = app.try_state::<crate::commands::AppState>() {
                        crate::capture::tagger::spawn_auto_tag(
                            app.clone(),
                            db.clone(),
                            state.tagger.clone(),
                            clip.id,
                            thumb.clone(),
                            false,
                        );
                    }
                }

                let notes = format_start_doubt_notes(lang, start_doubts);
                let should_notify = notify_clip || !notes.is_empty();
                let dur_str = format_clip_duration(clip.duration_sec);

                // 6. Async post-verification: show "checking" notice immediately, overwrite on completion
                if !clip.table.is_empty() && !clip.source_frames.is_empty() {
                    if should_notify {
                        bridge.send_browser_notice_pending(
                            "success",
                            format_clip_saved_checking(lang, &dur_str, &notes),
                            true,
                        );
                    }
                    let app_v = app.clone();
                    let db_v = db.clone();
                    let ff_v = ffmpeg_path.clone();
                    let bridge_v = bridge.clone();
                    tauri::async_runtime::spawn_blocking(move || {
                        let _verification = clip.verification;
                        let verified_missed = verify_clip_frames(
                            &app_v,
                            &db_v,
                            &ff_v,
                            clip.id,
                            &clip.final_path,
                            &clip.table,
                            Some(&clip.drawn_at),
                            Some(&clip.signatures),
                            &clip.source_frames,
                        );
                        if should_notify {
                            let (missed, confirmed) = match verified_missed {
                                Some(m) => (m, true),
                                None => (clip.initial_missed, false),
                            };
                            bridge_v.send_browser_notice(
                                "success",
                                format_clip_saved_final(lang, &dur_str, &notes, missed, confirmed),
                            );
                        }
                    });
                } else if should_notify {
                    bridge.send_browser_notice(
                        "success",
                        format_clip_saved_final(lang, &dur_str, &notes, clip.initial_missed, false),
                    );
                }
            }
            Err(err) => {
                log_error(&format!("[clip] save failed: {err}"));
                bridge.send_watching_notice(
                    &app,
                    "error",
                    match lang {
                        Lang::Ja => "録画の保存に失敗しました",
                        Lang::En => "Could not save the recording",
                    },
                    false,
                );
            }
        }
    }
}

/// A crashed save must reach the user the same way as a failed one: nothing was saved either way.
pub(super) fn finalize_outcome<T, E: std::fmt::Display>(
    task: Result<Result<T, String>, E>,
) -> Result<T, String> {
    task.unwrap_or_else(|err| Err(format!("finalize task failed: {err}")))
}

/// Verifies a saved clip's frame table against the encoded video file (re-picking by picture via
/// `rematch_from_pictures`, checking correspondence, estimating anime gaps, verifying uncaptured
/// frames, and emitting `shiori://frames-verified`).
/// Direct port of `verifyClipFrames` in `app/src/main/video/verify-clip.ts`.
#[allow(clippy::too_many_arguments)]
pub fn verify_clip_frames(
    app: &AppHandle,
    db: &ShioriDb,
    ffmpeg: &Path,
    image_id: i64,
    video_path: &Path,
    table: &[StoredFrame],
    drawn_at: Option<&[f64]>,
    in_flight_signatures: Option<&[Vec<u8>]>,
    source_frames: &[SourceFrame],
) -> Option<i32> {
    let t_start = std::time::Instant::now();
    let (decoded, fast_mode) = match in_flight_signatures.filter(|s| !s.is_empty()) {
        Some(sigs) => match get_video_packet_pts(ffmpeg, video_path) {
            Some(pts) if pts.len() == sigs.len() => (
                DecodedSignatures {
                    pts,
                    signatures: sigs.to_vec(),
                },
                true,
            ),
            _ => match get_frame_signatures(ffmpeg, video_path) {
                Ok(d) => (d, false),
                Err(_) => return None,
            },
        },
        None => match get_frame_signatures(ffmpeg, video_path) {
            Ok(d) => (d, false),
            Err(_) => return None,
        },
    };
    if decoded.pts.is_empty() || decoded.signatures.is_empty() {
        return None;
    }
    let mode_label = if fast_mode { "fast" } else { "decode" };

    let mut frames = table.to_vec();
    let mut capture_owners = Vec::new();

    // Phase-2 picture rematch (thumbnails for non-DRM, whole-recording Viterbi DP for DRM)
    if let Some(da) = drawn_at {
        #[cfg(debug_assertions)]
        match super::frame_diag::write(&db.paths.data_dir, &super::frame_diag::Recording {
            image_id,
            drawn_at: da,
            pts: &decoded.pts,
            table,
            source: source_frames,
            video_path,
        }) {
            Ok(file) => log_info(&format!("[frame-diag] image {image_id}: {}", file.display())),
            Err(err) => log_warn(&format!("[frame-diag] image {image_id}: not saved ({err})")),
        }
        #[cfg(debug_assertions)]
        if std::env::var("SHIORI_POSITION_TEST").as_deref() == Ok("1") {
            match super::position_test::score(source_frames, da, &decoded.signatures) {
                Ok(result) => log_info(&format!("[frame-position] image {image_id}: {result}")),
                Err(reason) => log_info(&format!("[frame-position] image {image_id}: skipped ({reason})")),
            }
        }
        let rematched = rematch_from_pictures(source_frames, da, &decoded.signatures, true);
        let unconfirmed =
            is_unconfirmed(source_frames, rematched.as_ref().and_then(|r| r.refined.as_ref()));
        if let Some(rematched) = rematched {
            match rematched.refined {
                Some(RematchRefinement::Thumbnails { decided, moved, clock }) => {
                    log_info(&format!(
                        "[frame-thumbs] image {image_id}: {decided} row(s) decided by thumbnails, {moved} moved"
                    ));
                    if let Some(report) = clock {
                        capture_owners = report.capture_owners;
                        let max_shift = report.sections.iter().flatten()
                            .map(|ms| (ms - report.delay_ms).abs())
                            .max_by(f64::total_cmp)
                            .map_or_else(|| "-".to_string(), |ms| format!("{ms:.1}"));
                        let sections = report.sections.map(|value| {
                            value.map_or_else(|| "-".to_string(), |ms| format!("{ms:.1}"))
                        });
                        let drift = report.drift.map(|flag| match flag {
                            Some(true) => "suspect",
                            Some(false) => "none",
                            None => "unknown",
                        });
                        log_info(&format!(
                            "[frame-clock] image {image_id}: delay={:.1}ms samples={} fifths_ms=[{}] max_shift_ms={max_shift} drift_by_fifth=[{}] recovered_edges={}",
                            report.delay_ms, report.samples, sections.join(","), drift.join(","), report.recovered
                        ));
                    } else {
                        log_info(&format!("[frame-clock] image {image_id}: drift_by_fifth=unavailable"));
                    }
                }
                Some(RematchRefinement::WholeRecording { delay_ms, moved }) => {
                    log_info(&format!(
                        "[frame-align] image {image_id}: delay {delay_ms}ms, {moved} row(s) moved"
                    ));
                }
                Some(RematchRefinement::DisplayClock(clock)) => {
                    log_info(&format!(
                        "[display-clock] image {image_id}: delay={:.1}ms certain={} lead={:.2} concentration={:.2}",
                        clock.delay_ms, clock.is_certain(), clock.lead, clock.concentration
                    ));
                }
                None => {}
            }
            // A stall can change only capture status. Compare in recording order:
            // the same media time can occur again after a seek.
            let changed = rematched
                .matches
                .iter()
                .zip(table)
                .filter(|(a, b)| {
                    a.media_time != b.media_time || a.frame_index != b.frame_index
                        || a.captured != b.captured
                })
                .count();
            log_info(&format!(
                "[frame-match] image {image_id}: re-picked by picture at {}ms (candidates {}..{}ms); {} of {} paired row(s) changed",
                rematched.offset_ms,
                rematched.tied_range_ms.0,
                rematched.tied_range_ms.1,
                changed,
                rematched.matches.len().min(table.len())
            ));
            if changed > 0 || rematched.matches.len() != table.len() {
                frames = rematched.matches;
                super::pause::retain_pauses(table, &mut frames);
                let counts = count_frame_table(&frames);
                let _ = db.save_video_frames_and_counts(image_id, &frames, counts, None);
            }
        }
        if unconfirmed {
            log_info(&format!("[frame-match] image {image_id}: delay not settled, pairing unconfirmed"));
            for frame in &mut frames {
                frame.unconfirmed = true;
            }
            let counts = count_frame_table(&frames);
            let _ = db.save_video_frames_and_counts(image_id, &frames, counts, None);
        }
    }

    // Correspondence check when encoded frame count differs from supplied drawn_at count
    if let Some(da) = drawn_at {
        if decoded.signatures.len() != da.len() {
            let paired = da.len().min(decoded.pts.len());
            let diverge_at = find_frame_divergence(da, &decoded.pts, None);
            if diverge_at < paired {
                let confirmed = check_table_against_file(&frames, &decoded.pts);
                let marked: Vec<_> = if !confirmed.is_empty() {
                    confirmed
                } else {
                    frames
                        .iter()
                        .filter(|f| f.frame_index < decoded.signatures.len())
                        .cloned()
                        .map(|mut f| {
                            if f.frame_index >= diverge_at {
                                f.misaligned = true;
                            }
                            f
                        })
                        .collect()
                };
                let misaligned = marked.iter().filter(|f| f.misaligned).count();
                if marked.is_empty() || (misaligned > 0 && misaligned == marked.len()) {
                    if db
                        .mark_video_frames_unusable(image_id, "correspondence-break")
                        .is_ok()
                    {
                        db.invalidate_clip_frames_cache(image_id);
                        let _ = app.emit(
                            "shiori://frames-verified",
                            FramesVerifiedEvent {
                                current_time: None,
                                id: image_id,
                                uncaptured_frames: None,
                                ambiguous_frames: None,
                                source_frames: None,
                                unreported_frames: None,
                                misaligned_frames: None,
                                anime_missing_frames: None,
                            },
                        );
                    }
                    return None;
                }
                if misaligned > 0 {
                    let counts = count_frame_table(&marked);
                    if let Ok(event) = db.save_verified_clip(
                        image_id, &marked, counts, None, drawn_at.is_some(),
                    ) {
                        db.invalidate_clip_frames_cache(image_id);
                        let _ = app.emit("shiori://frames-verified", event);
                    }
                    return Some(counts.uncaptured);
                }
                frames = marked;
                let counts = count_frame_table(&frames);
                let _ = db.save_video_frames_and_counts(image_id, &frames, counts, None);
            } else {
                let kept: Vec<_> = frames
                    .iter()
                    .filter(|f| f.frame_index < decoded.signatures.len())
                    .cloned()
                    .collect();
                if kept.is_empty() {
                    if db
                        .mark_video_frames_unusable(image_id, "no-frame-within-file")
                        .is_ok()
                    {
                        db.invalidate_clip_frames_cache(image_id);
                        let _ = app.emit(
                            "shiori://frames-verified",
                            FramesVerifiedEvent {
                                current_time: None,
                                id: image_id,
                                uncaptured_frames: None,
                                ambiguous_frames: None,
                                source_frames: None,
                                unreported_frames: None,
                                misaligned_frames: None,
                                anime_missing_frames: None,
                            },
                        );
                    }
                    return None;
                }
                frames = kept;
                let counts = count_frame_table(&frames);
                let _ = db.save_video_frames_and_counts(image_id, &frames, counts, None);
            }
        }
    }

    let recovered = super::gap_pictures::finish_picture_matching(
        &mut frames, &decoded.signatures, &capture_owners,
    );
    if recovered > 0 {
        log_info(&format!(
            "[frame-gap] image {image_id}: {recovered} unreported frame(s) found in the recording"
        ));
    }
    let (with_gaps, _) = apply_anime_gap_estimates(&frames, &decoded.signatures, &decoded.pts);
    let counts = count_frame_table(&with_gaps);
    if counts.uncaptured == 0 {
        log_info(&format!(
            "[frame-verify] image {image_id}: rows={} uncaptured=0 unreported={} misaligned={} anime_missing={} ({}ms, {mode_label})",
            counts.source_frames,
            counts.unreported,
            counts.misaligned,
            counts.anime_missing,
            t_start.elapsed().as_millis()
        ));
        if let Ok(event) = db.save_verified_clip(
            image_id, &with_gaps, counts, None, drawn_at.is_some(),
        ) {
            db.invalidate_clip_frames_cache(image_id);
            let _ = app.emit("shiori://frames-verified", event);
        }
        return Some(0);
    }

    let (verified, ambiguous) = verify_frame_table(&with_gaps, &decoded.signatures);
    let final_counts = count_frame_table(&verified);
    log_info(&format!(
        "[frame-verify] image {image_id}: rows={} uncaptured={} ambiguous={} unreported={} misaligned={} anime_missing={} ({}ms, {mode_label})",
        final_counts.source_frames,
        final_counts.uncaptured,
        ambiguous,
        final_counts.unreported,
        final_counts.misaligned,
        final_counts.anime_missing,
        t_start.elapsed().as_millis()
    ));
    if let Ok(event) = db.save_verified_clip(
        image_id, &verified, final_counts, Some(ambiguous), drawn_at.is_some(),
    ) {
        db.invalidate_clip_frames_cache(image_id);
        let _ = app.emit("shiori://frames-verified", event);
    }
    Some(final_counts.uncaptured)
}

/// Startup background recovery for clips previously marked unusable or misaligned.
/// Yields while any recording is active so full video decodes never compete with live capture.
/// Direct port of `recheckMarkedClips` in `app/src/main/video/verify-clip.ts`.
pub async fn recheck_marked_clips(
    app: AppHandle,
    db: ShioriDb,
    ffmpeg_path: PathBuf,
    recorder: VideoRecorder,
    targets: Vec<crate::db::RecheckTarget>,
) {
    if !ffmpeg_path.is_file() || targets.is_empty() {
        return;
    }
    log_info(&format!(
        "[frame-recheck] {} marked clip(s), re-checking against the files",
        targets.len()
    ));
    for target in targets {
        while recorder.is_in_progress() {
            tokio::time::sleep(Duration::from_millis(RECHECK_YIELD_MS)).await;
        }
        let ff = ffmpeg_path.clone();
        let path = PathBuf::from(&target.filepath);
        // Only PTS timestamps are needed here — avoid scaling/piping 32x32 frame signatures
        let pts = tauri::async_runtime::spawn_blocking(move || get_video_frame_pts(&ff, &path))
            .await
            .unwrap_or_default();
        if pts.is_empty() {
            let db_mark = db.clone();
            let id = target.image_id;
            let _ = tauri::async_runtime::spawn_blocking(move || db_mark.mark_frames_rechecked(id)).await;
            continue;
        }
        let checked = check_table_against_file(&target.frames, &pts);
        let misaligned = checked.iter().filter(|f| f.misaligned).count();
        let usable = checked.len().saturating_sub(misaligned);
        if usable == 0 {
            let db_mark = db.clone();
            let id = target.image_id;
            let _ = tauri::async_runtime::spawn_blocking(move || db_mark.mark_frames_rechecked(id)).await;
            continue;
        }
        let counts = count_frame_table(&checked);
        let db_save = db.clone();
        let id = target.image_id;
        let saved = tauri::async_runtime::spawn_blocking(move || {
            if db_save
                .save_video_frames_and_counts(id, &checked, counts, None)
                .is_ok()
            {
                db_save.mark_frames_rechecked(id);
                db_save.invalidate_clip_frames_cache(id);
                true
            } else {
                false
            }
        })
        .await
        .unwrap_or(false);
        if saved {
            log_info(&format!(
                "[frame-recheck] image {}: restored ({usable} usable, {misaligned} misaligned)",
                target.image_id
            ));
            let _ = app.emit(
                "shiori://frames-verified",
                FramesVerifiedEvent {
                    current_time: None,
                    id: target.image_id,
                    uncaptured_frames: Some(counts.uncaptured),
                    ambiguous_frames: None,
                    source_frames: Some(counts.source_frames),
                    unreported_frames: Some(counts.unreported),
                    misaligned_frames: Some(counts.misaligned),
                    anime_missing_frames: Some(counts.anime_missing),
                },
            );
        }
    }
}

async fn clear_arming_overlay(bridge: &ExtensionBridge) -> (Option<f64>, f64) {
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64() * 1000.0)
        .unwrap_or(0.0);
    let deadline_epoch = now_ms + ARMED_CLEAR_TIMEOUT_MS as f64;
    let request_id = format!("{}-{}", now_ms as u64, uuid::Uuid::new_v4());
    let mut rx = bridge.hub().subscribe();
    bridge.hub().broadcast(&AppToExtensionMessage::ClipArmed {
        request_id: request_id.clone(),
    });

    let deadline = tokio::time::Instant::now() + Duration::from_millis(ARMED_CLEAR_TIMEOUT_MS);
    loop {
        match tokio::time::timeout_at(deadline, rx.recv()).await {
            Ok(Ok(ExtensionMessage::ClipArmedPainted {
                request_id: rid,
                painted_at,
            })) if rid == request_id => return (Some(painted_at), deadline_epoch),
            Ok(Ok(_)) => continue,
            Ok(Err(tokio::sync::broadcast::error::RecvError::Lagged(_))) => continue,
            Ok(Err(tokio::sync::broadcast::error::RecvError::Closed)) | Err(_) => {
                return (None, deadline_epoch)
            }
        }
    }
}

fn format_clip_duration(seconds: f64) -> String {
    let s = seconds.round().max(0.0) as u64;
    format!("{}:{:02}", s / 60, s % 60)
}

fn format_start_doubt_notes(lang: Lang, doubts: StartDoubts) -> String {
    let mut out = String::new();
    if doubts.not_settled {
        out.push_str(match lang {
            Lang::Ja => "・先頭に抜けの可能性あり",
            Lang::En => ", possible gap at the start",
        });
    }
    if doubts.arming_unconfirmed {
        out.push_str(match lang {
            Lang::Ja => "・冒頭に準備中の表示が写っている可能性あり",
            Lang::En => ", the preparation message may appear at the start",
        });
    }
    out
}

fn format_clip_saved_checking(lang: Lang, duration: &str, notes: &str) -> String {
    match lang {
        Lang::Ja => format!("録画を保存しました（{duration}{notes}・撮り逃し 確認中）"),
        Lang::En => format!("Recording saved ({duration}{notes}, missed frames: checking)"),
    }
}

fn format_clip_saved_final(
    lang: Lang,
    duration: &str,
    notes: &str,
    missed: i32,
    confirmed: bool,
) -> String {
    if missed > 0 {
        match lang {
            Lang::Ja => format!("録画を保存しました（{duration}{notes}・撮り逃し {missed}コマ）"),
            Lang::En => format!("Recording saved ({duration}{notes}, missed frames: {missed})"),
        }
    } else if confirmed {
        match lang {
            Lang::Ja => format!("録画を保存しました（{duration}{notes}・撮り逃し なし）"),
            Lang::En => format!("Recording saved ({duration}{notes}, missed frames: none)"),
        }
    } else {
        match lang {
            Lang::Ja => format!("録画を保存しました（{duration}{notes}）"),
            Lang::En => format!("Recording saved ({duration}{notes})"),
        }
    }
}

const VIDEO_RESIZE_ASPECT_TOLERANCE: f64 = 0.01;

/// Resolves the target even `(width, height)` for downscaling a recorded video according to
/// `capture_resize` and the browser's reported stream resolution (`videoWidth x videoHeight`).
/// Returns `None` when no downscaling is needed (never upscales).
pub fn resolve_video_output_size(
    crop_w: u32,
    crop_h: u32,
    inset: u32,
    resize_mode: CaptureResize,
    source_size: Option<VideoSize>,
) -> Option<(u32, u32)> {
    let even_w = (crop_w & !1).max(2);
    let even_h = (crop_h & !1).max(2);
    let source_h = source_size
        .filter(|s| s.width.is_finite() && s.height.is_finite() && s.width > 0.0 && s.height > 0.0)
        .map(|s| s.height.round() as u32);
    let limit_h = resolve_capture_height_limit(resize_mode, source_h);
    if even_h <= limit_h {
        return None;
    }

    let target_h = (limit_h & !1).max(2);
    if target_h >= even_h {
        return None;
    }

    let exact_source_w = source_size.and_then(|src| {
        if !src.width.is_finite() || !src.height.is_finite() || src.width <= 0.0 || src.height <= 0.0
        {
            return None;
        }
        let sw = src.width.round() as u32;
        let sh = src.height.round() as u32;
        if sh != limit_h || sw < 2 || sh < 2 {
            return None;
        }
        let shown_aspect = f64::from(crop_w + 2 * inset) / f64::from(crop_h + 2 * inset);
        let src_aspect = f64::from(sw) / f64::from(sh);
        if (shown_aspect / src_aspect - 1.0).abs() <= VIDEO_RESIZE_ASPECT_TOLERANCE {
            Some((sw & !1).max(2))
        } else {
            None
        }
    });

    let target_w = match exact_source_w {
        Some(sw) => sw,
        None => {
            let raw_w = ((f64::from(even_w) * f64::from(target_h)) / f64::from(even_h))
                .round()
                .max(2.0) as u32;
            ((raw_w + 1) & !1).max(2)
        }
    }
    .min(even_w);

    if target_w < even_w || target_h < even_h {
        Some((target_w, target_h))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn restores_controls_before_encoder_finishes_without_discarding_the_tail() {
        let (tx, stopped) = tokio::sync::oneshot::channel();
        let (released, ui) = tokio::sync::oneshot::channel();
        let worker = async {
            tx.send(std::time::Instant::now()).unwrap();
            ui.await.unwrap();
            "last frame"
        };
        let finish = wait_for_recording(stopped, worker, |_| released.send(()).unwrap());
        assert_eq!(tokio::time::timeout(Duration::from_secs(2), finish).await.unwrap(), "last frame");
    }

    #[tokio::test]
    async fn restoring_controls_does_not_complete_a_pending_recording() {
        let (tx, stopped) = tokio::sync::oneshot::channel();
        let ui_restored = Arc::new(AtomicBool::new(false));
        let ui_flag = ui_restored.clone();
        let worker = async {
            tx.send(std::time::Instant::now()).unwrap();
            // Only exercise the wait helper, not the production watchdog or FFmpeg.
            std::future::pending::<()>().await;
        };
        let finish = wait_for_recording(stopped, worker, |_| {
            ui_flag.store(true, Ordering::SeqCst);
        });
        assert!(
            tokio::time::timeout(Duration::from_millis(80), finish)
                .await
                .is_err(),
            "restoring the controls must not report the recording as finished"
        );
        assert!(
            ui_restored.load(Ordering::SeqCst),
            "UI controls should still restore promptly once capture stops"
        );
    }

    #[tokio::test]
    async fn worker_error_without_stop_signal_still_restores_controls() {
        let (_tx, stopped) = tokio::sync::oneshot::channel();
        let mut restored = false;
        let result = wait_for_recording(stopped, async { Err::<(), _>("failed") }, |_| restored = true).await;
        assert!(restored);
        assert_eq!(result, Err("failed"));
    }

    #[test]
    fn exit_stops_capture_and_waits_for_save_before_returning() {
        let rec = VideoRecorder::default();
        let flag = Arc::new(AtomicBool::new(false));
        rec.set_state(RecordingState::Recording { stop_flag: flag.clone() });
        let other = rec.clone();
        let worker = std::thread::spawn(move || other.finish_for_exit());
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while !flag.load(Ordering::SeqCst) {
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now();
        }
        rec.set_state(RecordingState::Finalizing);
        assert!(!worker.is_finished());
        rec.set_state(RecordingState::Idle);
        worker.join().unwrap();
        assert!(rec.exiting.load(Ordering::SeqCst));
        rec.cancel_exit();
        assert!(!rec.exiting.load(Ordering::SeqCst));
    }

    #[test]
    fn crashed_finalize_is_reported_as_a_failed_save() {
        let run = |crash: bool| {
            finalize_outcome(tauri::async_runtime::block_on(tauri::async_runtime::spawn_blocking(
                move || -> Result<i32, String> {
                    assert!(!crash, "simulated crash");
                    Ok(7)
                },
            )))
        };
        assert_eq!(run(false), Ok(7));
        assert!(run(true).unwrap_err().contains("finalize task failed"));
        assert_eq!(finalize_outcome::<i32, String>(Ok(Err("disk full".into()))), Err("disk full".into()));
    }

    fn raw_files() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let (video, pcm) = (dir.path().join("take.mkv"), dir.path().join("take.pcm"));
        std::fs::write(&video, b"video").unwrap();
        std::fs::write(&pcm, b"audio").unwrap();
        (dir, video, pcm)
    }

    fn wgc_result(video: &Path, drawn_at: Vec<f64>) -> WgcRecordingResult {
        WgcRecordingResult {
            stopped_ms: 0.,
            video_path: video.into(),
            signatures: vec![Vec::new(); drawn_at.len()],
            drawn_at,
            width: 128,
            height: 72,
        }
    }

    #[test]
    fn failed_save_keeps_raw_video_and_audio() {
        for crash in [false, true] {
            let (_dir, video, pcm) = raw_files();
            let result = if crash { Err("panicked") } else { Ok(Err("No space left on device".into())) };
            let unsaved = recorded_or_unsaved(result, &video, &pcm).unwrap_err();
            assert!(matches!(unsaved, Unsaved::Failed { kept: true, .. }), "{unsaved:?}");
            assert_eq!(std::fs::read(&video).unwrap(), b"video");
            assert_eq!(std::fs::read(&pcm).unwrap(), b"audio");
        }
        // The encoder may never have created its file; the audio still has to survive.
        let (_dir, video, pcm) = raw_files();
        std::fs::remove_file(&video).unwrap();
        let result = Ok::<_, String>(Ok(wgc_result(&video, vec![0.])));
        let unsaved = recorded_or_unsaved(result, &video, &pcm).unwrap_err();
        assert!(matches!(unsaved, Unsaved::Failed { kept: true, .. }));
        assert!(pcm.exists());
    }

    #[test]
    fn failed_save_without_any_data_leaves_no_files() {
        let (_dir, video, pcm) = raw_files();
        std::fs::write(&video, b"").unwrap();
        std::fs::write(&pcm, b"").unwrap();
        let result = Ok::<_, String>(Err("encoder failed".into()));
        let unsaved = recorded_or_unsaved(result, &video, &pcm).unwrap_err();
        assert_eq!(unsaved, Unsaved::Failed { reason: "encoder failed".into(), kept: false });
        assert!(!video.exists() && !pcm.exists());
    }

    #[test]
    fn finished_and_empty_recordings_keep_their_existing_cleanup() {
        let (_dir, video, pcm) = raw_files();
        let result = Ok::<_, String>(Ok(wgc_result(&video, vec![0., 16.])));
        assert_eq!(recorded_or_unsaved(result, &video, &pcm).unwrap().drawn_at.len(), 2);
        assert!(video.exists() && pcm.exists());
        let result = Ok::<_, String>(Ok(wgc_result(&video, Vec::new())));
        assert!(matches!(recorded_or_unsaved(result, &video, &pcm), Err(Unsaved::Failed { kept: true, .. })));
        assert!(video.exists() && pcm.exists());
        std::fs::write(&video, b"").unwrap();
        let result = Ok::<_, String>(Ok(wgc_result(&video, Vec::new())));
        assert_eq!(recorded_or_unsaved(result, &video, &pcm).unwrap_err(), Unsaved::Empty);
        assert!(!video.exists() && !pcm.exists());
    }

    #[test]
    fn lost_frame_times_do_not_make_a_real_cut_off_video_look_empty() {
        let ff = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../app/resources/ffmpeg.exe");
        if !ff.is_file() {
            return;
        }
        let (_dir, video, pcm) = raw_files();
        assert!(crate::video::ffmpeg::ffmpeg_command(&ff)
            .args(["-loglevel", "error", "-y", "-f", "lavfi", "-i"])
            .args(["testsrc2=size=128x72:rate=24:duration=12", "-c:v", "libopenh264"])
            .arg(&video)
            .status()
            .unwrap()
            .success());
        let whole = std::fs::read(&video).unwrap();
        std::fs::write(&video, &whole[..whole.len() * 3 / 4]).unwrap();
        let result = Ok::<_, String>(Ok(wgc_result(&video, Vec::new())));
        let unsaved = recorded_or_unsaved(result, &video, &pcm).unwrap_err();
        assert!(matches!(unsaved, Unsaved::Failed { kept: true, .. }));
        assert!(video.exists() && pcm.exists());
    }

    // Preparation cancel discards; the watchdog keeps, also while the encoder is still closing.
    #[test]
    fn aborting_discards_on_cancel_and_keeps_on_timeout() {
        for (keep, slow, empty) in [(false, false, false), (true, false, false), (true, true, false), (true, false, true)] {
            let (_dir, video, pcm) = raw_files();
            if empty {
                std::fs::write(&video, b"").unwrap();
                std::fs::write(&pcm, b"").unwrap();
            }
            let (notify, notice) = std::sync::mpsc::channel();
            let raw = if keep {
                RawFiles::Keep(Box::new(move || notify.send(()).unwrap()))
            } else {
                drop(notify);
                RawFiles::Discard
            };
            let stop = Arc::new(AtomicBool::new(false));
            // No browser process: this returns without opening an audio device.
            let audio = start_wasapi_loopback(
                pcm.clone(), None, Arc::default(), stop.clone(), Arc::default(),
            );
            let (release, released) = std::sync::mpsc::channel::<()>();
            tauri::async_runtime::block_on(async {
                let worker = tauri::async_runtime::spawn_blocking(move || {
                    if slow {
                        let _ = released.recv_timeout(Duration::from_secs(20));
                    }
                    Err("stopped".to_string())
                });
                let collector = tauri::async_runtime::spawn(async {});
                abort_recording_workers(
                    &stop, &Arc::default(), collector, worker, audio, video.clone(), pcm.clone(), raw,
                )
                .await
            });
            assert!(stop.load(Ordering::SeqCst));
            if slow {
                assert!(matches!(notice.try_recv(), Err(std::sync::mpsc::TryRecvError::Empty)));
            }
            let _ = release.send(());
            let kept = keep && !empty;
            assert_eq!(notice.recv_timeout(Duration::from_secs(2)).is_ok(), kept);
            assert_eq!((video.exists(), pcm.exists()), (kept, kept));
        }
    }

    #[test]
    fn audio_warning_distinguishes_partial_audio_from_video_only() {
        use AudioWarning::*;
        let mut audio = crate::win32::wasapi::WasapiRecordingResult {
            pcm_path: PathBuf::new(), sample_rate: 48_000, channels: 2,
            total_bytes: 800, interrupted: false,
        };
        assert_eq!(audio_warning(true, Some(&audio), false, false), None);
        audio.interrupted = true;
        assert_eq!(audio_warning(true, Some(&audio), false, false), Some(Interrupted));
        assert_eq!(audio_warning(false, Some(&audio), false, false), Some(VideoOnly));
        assert_eq!(audio_warning(false, None, true, false), Some(VideoOnly));
        assert_eq!(audio_warning(false, None, true, true), None);
        assert_eq!(audio_warning(false, None, false, false), None);
    }

    #[test]
    fn stop_cannot_be_lost_at_recording_start() {
        for cancel_first in [true, false] {
            let recorder = VideoRecorder::default();
            let flag = Arc::new(AtomicBool::new(false));
            recorder.set_state(RecordingState::Starting { cancel_requested: false });
            if cancel_first {
                recorder.stop_if_active();
                assert!(!recorder.try_arm(&flag));
                assert!(recorder.is_start_canceled());
            } else {
                assert!(recorder.try_arm(&flag));
                recorder.stop_if_active();
                assert!(flag.load(Ordering::SeqCst));
            }
            recorder.stop_if_active();
            assert!(!recorder.try_arm(&flag));
        }
    }

    fn vs(w: f64, h: f64) -> Option<VideoSize> {
        Some(VideoSize {
            width: w,
            height: h,
        })
    }

    #[test]
    fn video_resize_respects_mode_and_never_upscales() {
        // Standard mode: 720p stream fullscreened on 1080p -> 1280x720
        assert_eq!(
            resolve_video_output_size(1920, 1080, 0, CaptureResize::Fhd, vs(1280.0, 720.0)),
            Some((1280, 720))
        );
        // Standard mode: 720p stream in 1694x952 windowed mode (with 1px inset) -> exact 1280x720
        assert_eq!(
            resolve_video_output_size(1694, 952, 1, CaptureResize::Fhd, vs(1280.0, 720.0)),
            Some((1280, 720))
        );
        // Standard mode: 1080p stream fullscreened on 4K -> 1920x1080
        assert_eq!(
            resolve_video_output_size(3840, 2160, 0, CaptureResize::Fhd, vs(1920.0, 1080.0)),
            Some((1920, 1080))
        );
        // Standard mode: 1080p stream in smaller 1694x952 window -> None (never upscales!)
        assert_eq!(
            resolve_video_output_size(1694, 952, 1, CaptureResize::Fhd, vs(1920.0, 1080.0)),
            None
        );
        // Standard mode: 1080p stream fullscreened on 1080p -> None
        assert_eq!(
            resolve_video_output_size(1920, 1080, 0, CaptureResize::Fhd, vs(1920.0, 1080.0)),
            None
        );
        // HD cap on 1080p stream fullscreened on 1080p -> 1280x720
        assert_eq!(
            resolve_video_output_size(1920, 1080, 0, CaptureResize::Hd, vs(1920.0, 1080.0)),
            Some((1280, 720))
        );
        assert_eq!(resolve_video_output_size(3840, 2160, 0, CaptureResize::Fhd, None), Some((1920, 1080)));
        // FHD cap on 4K stream on 4K monitor -> 1920x1080
        assert_eq!(
            resolve_video_output_size(3840, 2160, 0, CaptureResize::Fhd, vs(3840.0, 2160.0)),
            Some((1920, 1080))
        );
        // Non-16:9 crop with HD cap produces even dimensions preserving aspect ratio
        let res = resolve_video_output_size(1920, 800, 0, CaptureResize::Hd, None).unwrap();
        assert_eq!(res.1, 720);
        assert_eq!(res.0 % 2, 0);
        assert_eq!(res.0, 1728);
    }
}
