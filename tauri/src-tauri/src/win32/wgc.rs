use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::video::ffmpeg::ffmpeg_command;
use crate::win32::display::CapturedBitmap;

/// Matches `app/src/shared/recorder-api.ts` (`RECORDING_KEYFRAME_INTERVAL_FRAMES = 10`).
const KEYFRAME_INTERVAL_FRAMES: &str = "10";
/// Matches `app/src/shared/recorder-api.ts` (`MAX_CAPTURE_FPS = 120` -> 8.333ms min interval).
const MIN_CAPTURE_INTERVAL: Duration = Duration::from_micros(8333);
const FFMPEG_FINALIZE_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Copy)]
pub struct WgcCrop {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone)]
pub struct WgcRecordingResult {
    pub video_path: PathBuf,
    pub drawn_at: Vec<f64>,
    pub width: u32,
    pub height: u32,
}

/// Shared recording gate allowing WGC to start capturing BEFORE `wait_for_steady_frames`
/// (so settle checks observe real capture load) and begin encoding frames only once
/// `clear_arming_overlay` publishes `(clean_after_ms, clean_deadline_ms)`.
#[derive(Debug, Default)]
pub struct WgcGateState {
    pub armed: bool,
    pub clean_after_ms: Option<f64>,
    pub clean_deadline_ms: Option<f64>,
}

#[cfg(windows)]
fn resolve_wgc_monitor(
    device_name: &str,
    allow_ambiguous_fallback: bool,
) -> Result<(windows_capture::monitor::Monitor, bool), String> {
    use windows_capture::monitor::Monitor;
    if let Ok(monitors) = Monitor::enumerate() {
        let count = monitors.len();
        for m in monitors {
            if let Ok(name) = m.device_name() {
                if name.eq_ignore_ascii_case(device_name) {
                    return Ok((m, false));
                }
            }
        }
        if count > 1 && !allow_ambiguous_fallback {
            return Err(format!(
                "Target display {device_name} could not be matched among {count} monitors"
            ));
        }
        let primary =
            Monitor::primary().map_err(|e| format!("WGC monitor resolve failed: {e}"))?;
        return Ok((primary, count > 1));
    }
    let primary = Monitor::primary().map_err(|e| format!("WGC monitor resolve failed: {e}"))?;
    Ok((primary, false))
}

/// Captures a single frame of a monitor via Windows Graphics Capture (WGC).
/// Refuses to guess among multiple monitors if `device_name` does not match (matching `capture.ts:361`).
#[cfg(windows)]
pub fn capture_display_wgc(device_name: &str) -> Result<CapturedBitmap, String> {
    use windows_capture::capture::{Context, GraphicsCaptureApiHandler};
    use windows_capture::frame::Frame;
    use windows_capture::graphics_capture_api::InternalCaptureControl;
    use windows_capture::settings::{
        ColorFormat, CursorCaptureSettings, DirtyRegionSettings, DrawBorderSettings,
        MinimumUpdateIntervalSettings, SecondaryWindowSettings, Settings,
    };

    struct OneShotFlags {
        slot: Arc<Mutex<Option<CapturedBitmap>>>,
    }
    struct OneShotHandler {
        slot: Arc<Mutex<Option<CapturedBitmap>>>,
        scratch: Vec<u8>,
    }
    impl GraphicsCaptureApiHandler for OneShotHandler {
        type Flags = OneShotFlags;
        type Error = String;

        fn new(ctx: Context<Self::Flags>) -> Result<Self, Self::Error> {
            Ok(Self {
                slot: ctx.flags.slot,
                scratch: Vec::new(),
            })
        }

        fn on_frame_arrived(
            &mut self,
            frame: &mut Frame,
            control: InternalCaptureControl,
        ) -> Result<(), Self::Error> {
            let w = frame.width();
            let h = frame.height();
            if let Ok(buf) = frame.buffer() {
                let raw = buf.as_nopadding_buffer(&mut self.scratch);
                let mut pixels = raw.to_vec();
                for chunk in pixels.chunks_exact_mut(4) {
                    chunk[3] = 255;
                }
                if let Ok(mut g) = self.slot.lock() {
                    *g = Some(CapturedBitmap {
                        bgra: pixels,
                        width: w,
                        height: h,
                    });
                }
            }
            control.stop();
            Ok(())
        }

        fn on_closed(&mut self) -> Result<(), Self::Error> {
            Ok(())
        }
    }

    let (monitor, _) = resolve_wgc_monitor(device_name, false)?;
    let slot = Arc::new(Mutex::new(None));
    let settings = Settings::new(
        monitor,
        CursorCaptureSettings::WithoutCursor,
        DrawBorderSettings::WithoutBorder,
        SecondaryWindowSettings::Default,
        MinimumUpdateIntervalSettings::Default,
        DirtyRegionSettings::Default,
        ColorFormat::Bgra8,
        OneShotFlags { slot: slot.clone() },
    );

    OneShotHandler::start(settings).map_err(|e| format!("WGC one-shot capture failed: {e}"))?;
    let mut guard = slot.lock().map_err(|e| e.to_string())?;
    guard
        .take()
        .ok_or_else(|| "WGC one-shot capture returned no frame".to_string())
}

#[cfg(not(windows))]
pub fn capture_display_wgc(_device_name: &str) -> Result<CapturedBitmap, String> {
    Err("WGC capture is only supported on Windows".to_string())
}

#[derive(Debug, Clone)]
pub struct WgcRecordingConfig {
    pub video_bitrate_bps: u32,
}

/// Runs a Windows Graphics Capture session on `device_name`:
/// 1. Starts WGC immediately (signaling `capture_ready` on startup) so `wait_for_steady_frames`
///    observes real capture CPU/GPU load (matching `recording.ts:384-434`).
/// 2. Drops frames until `gate.armed` is set and either `now_ms >= clean_after_ms` or
///    `clean_deadline_ms` passes (setting `arming_unconfirmed = true` on deadline expiry).
/// 3. Encodes GPU-cropped BGRA frames into `ffmpeg.exe` (`libvpx`, `-g 10`, calibrated bitrate,
///    120fps cap) until `stop_flag` is set, with a 30s finalize timeout.
#[cfg(windows)]
#[allow(clippy::too_many_arguments)]
pub fn run_wgc_recording(
    device_name: &str,
    crop: WgcCrop,
    config: WgcRecordingConfig,
    ffmpeg_path: &Path,
    out_video_webm: PathBuf,
    gate: Arc<Mutex<WgcGateState>>,
    capture_ready: Arc<AtomicBool>,
    display_ambiguous: Arc<AtomicBool>,
    recording_started: Arc<AtomicBool>,
    arming_unconfirmed: Arc<AtomicBool>,
    stop_flag: Arc<AtomicBool>,
) -> Result<WgcRecordingResult, String> {
    use windows_capture::capture::{Context, GraphicsCaptureApiHandler};
    use windows_capture::frame::Frame;
    use windows_capture::graphics_capture_api::InternalCaptureControl;
    use windows_capture::settings::{
        ColorFormat, CursorCaptureSettings, DirtyRegionSettings, DrawBorderSettings,
        MinimumUpdateIntervalSettings, SecondaryWindowSettings, Settings,
    };

    let (monitor, ambiguous) = resolve_wgc_monitor(device_name, true)?;
    if ambiguous {
        display_ambiguous.store(true, Ordering::SeqCst);
    }

    // VP8/YUV420 requires even dimensions
    let even_w = (crop.width & !1).max(2);
    let even_h = (crop.height & !1).max(2);
    let size_arg = format!("{even_w}x{even_h}");
    let bitrate_arg = config.video_bitrate_bps.max(1_000_000).to_string();

    let mut child = ffmpeg_command(ffmpeg_path)
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-y",
            "-f",
            "rawvideo",
            "-pix_fmt",
            "bgra",
            "-s",
            &size_arg,
            "-use_wallclock_as_timestamps",
            "1",
            "-i",
            "pipe:0",
            "-fps_mode",
            "passthrough",
            "-pix_fmt",
            "yuv420p",
            "-c:v",
            "libvpx-vp9",
            "-deadline",
            "realtime",
            "-cpu-used",
            "8",
            "-row-mt",
            "1",
            "-tile-columns",
            "2",
            "-threads",
            "8",
            "-b:v",
            &bitrate_arg,
            "-g",
            KEYFRAME_INTERVAL_FRAMES,
            "-an",
            &out_video_webm.to_string_lossy(),
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("Failed to spawn ffmpeg encoder: {e}"))?;

    let stdin = child
        .stdin
        .take()
        .ok_or_else(|| "Failed to open ffmpeg stdin".to_string())?;

    // Drain ffmpeg's stderr on a background thread so the ~4 KB Windows pipe buffer can never fill
    // and deadlock ffmpeg -> stdin -> WGC frame callback during long or warning-heavy recordings.
    let stderr_tail = child.stderr.take().map(|stderr| {
        std::thread::spawn(move || {
            use std::io::Read;
            let mut reader = stderr;
            let mut buf = [0u8; 4096];
            let mut tail = Vec::<u8>::new();
            const MAX_TAIL: usize = 8192;
            loop {
                match reader.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        tail.extend_from_slice(&buf[..n]);
                        if tail.len() > MAX_TAIL * 2 {
                            let drop_n = tail.len() - MAX_TAIL;
                            tail.drain(..drop_n);
                        }
                    }
                }
            }
            if tail.len() > MAX_TAIL {
                let drop_n = tail.len() - MAX_TAIL;
                tail.drain(..drop_n);
            }
            String::from_utf8_lossy(&tail).into_owned()
        })
    });

    let shared_drawn = Arc::new(Mutex::new(Vec::<f64>::new()));

    struct RecordFlags {
        crop: WgcCrop,
        even_w: u32,
        even_h: u32,
        gate: Arc<Mutex<WgcGateState>>,
        capture_ready: Arc<AtomicBool>,
        recording_started: Arc<AtomicBool>,
        arming_unconfirmed: Arc<AtomicBool>,
        stop_flag: Arc<AtomicBool>,
        stdin: Option<ChildStdin>,
        drawn_at: Arc<Mutex<Vec<f64>>>,
    }

    struct RecordHandler {
        crop: WgcCrop,
        even_w: u32,
        even_h: u32,
        gate: Arc<Mutex<WgcGateState>>,
        capture_ready: Arc<AtomicBool>,
        boundary_passed: bool,
        recording_started: Arc<AtomicBool>,
        arming_unconfirmed: Arc<AtomicBool>,
        stop_flag: Arc<AtomicBool>,
        stdin: Option<ChildStdin>,
        drawn_at: Arc<Mutex<Vec<f64>>>,
        scratch: Vec<u8>,
    }

    impl GraphicsCaptureApiHandler for RecordHandler {
        type Flags = RecordFlags;
        type Error = String;

        fn new(mut ctx: Context<Self::Flags>) -> Result<Self, Self::Error> {
            ctx.flags.capture_ready.store(true, Ordering::SeqCst);
            Ok(Self {
                crop: ctx.flags.crop,
                even_w: ctx.flags.even_w,
                even_h: ctx.flags.even_h,
                gate: ctx.flags.gate,
                capture_ready: ctx.flags.capture_ready,
                boundary_passed: false,
                recording_started: ctx.flags.recording_started,
                arming_unconfirmed: ctx.flags.arming_unconfirmed,
                stop_flag: ctx.flags.stop_flag,
                stdin: ctx.flags.stdin.take(),
                drawn_at: ctx.flags.drawn_at,
                scratch: Vec::with_capacity(
                    (ctx.flags.even_w as usize) * (ctx.flags.even_h as usize) * 4,
                ),
            })
        }

        fn on_frame_arrived(
            &mut self,
            frame: &mut Frame,
            control: InternalCaptureControl,
        ) -> Result<(), Self::Error> {
            self.capture_ready.store(true, Ordering::SeqCst);
            if self.stop_flag.load(Ordering::Relaxed) {
                self.stdin.take();
                control.stop();
                return Ok(());
            }

            let now_ms = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs_f64() * 1000.0)
                .unwrap_or(0.0);

            if !self.boundary_passed {
                let (armed, clean_after, clean_deadline) = self
                    .gate
                    .lock()
                    .map(|g| (g.armed, g.clean_after_ms, g.clean_deadline_ms))
                    .unwrap_or((false, None, None));
                if !armed {
                    return Ok(());
                }
                match (clean_after, clean_deadline) {
                    (Some(after), Some(deadline)) => {
                        if now_ms >= deadline && now_ms < after {
                            self.boundary_passed = true;
                            self.arming_unconfirmed.store(true, Ordering::SeqCst);
                        } else if now_ms >= after {
                            self.boundary_passed = true;
                        } else {
                            return Ok(());
                        }
                    }
                    (Some(after), None) => {
                        if now_ms >= after {
                            self.boundary_passed = true;
                        } else {
                            return Ok(());
                        }
                    }
                    (None, Some(deadline)) => {
                        if now_ms >= deadline {
                            self.boundary_passed = true;
                            self.arming_unconfirmed.store(true, Ordering::SeqCst);
                        } else {
                            return Ok(());
                        }
                    }
                    (None, None) => {
                        self.boundary_passed = true;
                    }
                }
            }

            let fw = frame.width();
            let fh = frame.height();
            let sx = self.crop.x.min(fw.saturating_sub(2));
            let sy = self.crop.y.min(fh.saturating_sub(2));
            let ex = (sx + self.even_w).min(fw);
            let ey = (sy + self.even_h).min(fh);
            if ex <= sx || ey <= sy || (ex - sx) != self.even_w || (ey - sy) != self.even_h {
                return Ok(());
            }

            if let Ok(buf) = frame.buffer_crop(sx, sy, ex, ey) {
                let raw = buf.as_nopadding_buffer(&mut self.scratch);
                if let Some(ref mut pipe) = self.stdin {
                    if pipe.write_all(raw).is_ok() {
                        self.recording_started.store(true, Ordering::SeqCst);
                        if let Ok(mut list) = self.drawn_at.lock() {
                            list.push(now_ms);
                        }
                    } else {
                        self.stdin.take();
                        control.stop();
                        return Ok(());
                    }
                }
            }

            if self.stop_flag.load(Ordering::Relaxed) {
                self.stdin.take();
                control.stop();
            }
            Ok(())
        }

        fn on_closed(&mut self) -> Result<(), Self::Error> {
            self.stdin.take();
            Ok(())
        }
    }

    let stop_watch = stop_flag.clone();
    let gate_watch = gate.clone();
    let started_watch = recording_started.clone();
    let unconfirmed_watch = arming_unconfirmed.clone();
    let settings = Settings::new(
        monitor,
        CursorCaptureSettings::WithoutCursor,
        DrawBorderSettings::WithoutBorder,
        SecondaryWindowSettings::Default,
        MinimumUpdateIntervalSettings::Custom(MIN_CAPTURE_INTERVAL),
        DirtyRegionSettings::Default,
        ColorFormat::Bgra8,
        RecordFlags {
            crop,
            even_w,
            even_h,
            gate,
            capture_ready,
            recording_started,
            arming_unconfirmed,
            stop_flag,
            stdin: Some(stdin),
            drawn_at: shared_drawn.clone(),
        },
    );

    let control = match RecordHandler::start_free_threaded(settings) {
        Ok(c) => c,
        Err(e) => {
            let _ = child.kill();
            let _ = child.wait();
            if let Some(h) = stderr_tail {
                let _ = h.join();
            }
            return Err(format!("WGC recording failed to start: {e}"));
        }
    };

    while !stop_watch.load(Ordering::Relaxed) && !control.is_finished() {
        // Active deadline check for static screens where no WGC frame arrives before deadline
        if !started_watch.load(Ordering::Relaxed) {
            if let Ok(g) = gate_watch.lock() {
                if g.armed {
                    if let Some(deadline) = g.clean_deadline_ms {
                        let now_ms = SystemTime::now()
                            .duration_since(UNIX_EPOCH)
                            .map(|d| d.as_secs_f64() * 1000.0)
                            .unwrap_or(0.0);
                        if now_ms >= deadline {
                            unconfirmed_watch.store(true, Ordering::SeqCst);
                        }
                    }
                }
            }
        }
        std::thread::sleep(Duration::from_millis(15));
    }

    let stop_res = control.stop();
    let wait_res = wait_ffmpeg_child(child);
    let stderr_text = stderr_tail
        .and_then(|h| h.join().ok())
        .unwrap_or_default();
    if let Err(err) = wait_res {
        let trimmed = stderr_text.trim();
        if !trimmed.is_empty() {
            return Err(format!("{err}: {trimmed}"));
        }
        return Err(err);
    }
    if let Err(e) = stop_res {
        eprintln!("[wgc] capture stop note: {e}");
    }

    let drawn_at = shared_drawn
        .lock()
        .map(|g| g.clone())
        .unwrap_or_default();

    Ok(WgcRecordingResult {
        video_path: out_video_webm,
        drawn_at,
        width: even_w,
        height: even_h,
    })
}

#[cfg(windows)]
fn wait_ffmpeg_child(mut child: Child) -> Result<(), String> {
    let deadline = Instant::now() + FFMPEG_FINALIZE_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if !status.success() {
                    return Err(format!("ffmpeg encoder exited with status: {status}"));
                }
                return Ok(());
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err("ffmpeg encoder timed out during finalize".to_string());
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(e) => return Err(format!("Failed waiting for ffmpeg encoder: {e}")),
        }
    }
}

#[cfg(not(windows))]
#[allow(clippy::too_many_arguments)]
pub fn run_wgc_recording(
    _device_name: &str,
    _crop: WgcCrop,
    _config: WgcRecordingConfig,
    _ffmpeg_path: &Path,
    _out_video_webm: PathBuf,
    _gate: Arc<Mutex<WgcGateState>>,
    _capture_ready: Arc<AtomicBool>,
    _display_ambiguous: Arc<AtomicBool>,
    _recording_started: Arc<AtomicBool>,
    _arming_unconfirmed: Arc<AtomicBool>,
    _stop_flag: Arc<AtomicBool>,
) -> Result<WgcRecordingResult, String> {
    Err("WGC recording is only supported on Windows".to_string())
}
