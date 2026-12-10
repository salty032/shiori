use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::video::ffmpeg::ffmpeg_command;
use crate::win32::display::CapturedBitmap;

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

#[cfg(windows)]
fn resolve_wgc_monitor(device_name: &str) -> Result<windows_capture::monitor::Monitor, String> {
    use windows_capture::monitor::Monitor;
    if let Ok(monitors) = Monitor::enumerate() {
        for m in monitors {
            if let Ok(name) = m.device_name() {
                if name.eq_ignore_ascii_case(device_name) {
                    return Ok(m);
                }
            }
        }
    }
    Monitor::primary().map_err(|e| format!("WGC monitor resolve failed: {e}"))
}

/// Captures a single frame of a monitor via Windows Graphics Capture (WGC).
/// Used as an automatic fallback if GDI BitBlt fails or returns a black frame.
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

    let monitor = resolve_wgc_monitor(device_name)?;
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
    pub clean_after_ms: Option<f64>,
    pub clean_deadline_ms: Option<f64>,
}

/// Runs a Windows Graphics Capture session on `device_name`, cropping each frame on the GPU
/// (`buffer_crop`) and piping raw BGRA frames directly into `ffmpeg.exe` (`libvpx` realtime WebM)
/// until `stop_flag` is set. Returns exact per-frame `drawn_at` epoch-ms timestamps.
#[cfg(windows)]
#[allow(clippy::too_many_arguments)]
pub fn run_wgc_recording(
    device_name: &str,
    crop: WgcCrop,
    config: WgcRecordingConfig,
    ffmpeg_path: &Path,
    out_video_webm: PathBuf,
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
            "-c:v",
            "libvpx",
            "-deadline",
            "realtime",
            "-cpu-used",
            "8",
            "-b:v",
            &bitrate_arg,
            "-g",
            "30",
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

    let shared_drawn = Arc::new(Mutex::new(Vec::<f64>::new()));

    struct RecordFlags {
        crop: WgcCrop,
        even_w: u32,
        even_h: u32,
        clean_after_ms: Option<f64>,
        clean_deadline_ms: Option<f64>,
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
        clean_after_ms: Option<f64>,
        clean_deadline_ms: Option<f64>,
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
            Ok(Self {
                crop: ctx.flags.crop,
                even_w: ctx.flags.even_w,
                even_h: ctx.flags.even_h,
                clean_after_ms: ctx.flags.clean_after_ms,
                clean_deadline_ms: ctx.flags.clean_deadline_ms,
                boundary_passed: ctx.flags.clean_after_ms.is_none()
                    && ctx.flags.clean_deadline_ms.is_none(),
                recording_started: ctx.flags.recording_started,
                arming_unconfirmed: ctx.flags.arming_unconfirmed,
                stop_flag: ctx.flags.stop_flag,
                stdin: ctx.flags.stdin.take(),
                drawn_at: ctx.flags.drawn_at,
                scratch: Vec::with_capacity((ctx.flags.even_w as usize) * (ctx.flags.even_h as usize) * 4),
            })
        }

        fn on_frame_arrived(
            &mut self,
            frame: &mut Frame,
            control: InternalCaptureControl,
        ) -> Result<(), Self::Error> {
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
                if let Some(after) = self.clean_after_ms {
                    if now_ms >= after {
                        self.boundary_passed = true;
                    } else if let Some(deadline) = self.clean_deadline_ms {
                        if now_ms >= deadline {
                            self.boundary_passed = true;
                            self.arming_unconfirmed.store(true, Ordering::SeqCst);
                        } else {
                            return Ok(());
                        }
                    } else {
                        return Ok(());
                    }
                } else if let Some(deadline) = self.clean_deadline_ms {
                    if now_ms >= deadline {
                        self.boundary_passed = true;
                        self.arming_unconfirmed.store(true, Ordering::SeqCst);
                    } else {
                        return Ok(());
                    }
                } else {
                    self.boundary_passed = true;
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

    let monitor = resolve_wgc_monitor(device_name)?;
    let stop_watch = stop_flag.clone();
    let settings = Settings::new(
        monitor,
        CursorCaptureSettings::WithoutCursor,
        DrawBorderSettings::WithoutBorder,
        SecondaryWindowSettings::Default,
        MinimumUpdateIntervalSettings::Default,
        DirtyRegionSettings::Default,
        ColorFormat::Bgra8,
        RecordFlags {
            crop,
            even_w,
            even_h,
            clean_after_ms: config.clean_after_ms,
            clean_deadline_ms: config.clean_deadline_ms,
            recording_started,
            arming_unconfirmed,
            stop_flag,
            stdin: Some(stdin),
            drawn_at: shared_drawn.clone(),
        },
    );

    let control = RecordHandler::start_free_threaded(settings)
        .map_err(|e| format!("WGC recording failed to start: {e}"))?;

    while !stop_watch.load(Ordering::Relaxed) && !control.is_finished() {
        std::thread::sleep(std::time::Duration::from_millis(15));
    }

    let stop_res = control.stop();
    wait_ffmpeg_child(child)?;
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
fn wait_ffmpeg_child(child: Child) -> Result<(), String> {
    let output = child
        .wait_with_output()
        .map_err(|e| format!("Failed waiting for ffmpeg encoder: {e}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("ffmpeg encoder exited with error: {stderr}"));
    }
    Ok(())
}

#[cfg(not(windows))]
#[allow(clippy::too_many_arguments)]
pub fn run_wgc_recording(
    _device_name: &str,
    _crop: WgcCrop,
    _config: WgcRecordingConfig,
    _ffmpeg_path: &Path,
    _out_video_webm: PathBuf,
    _recording_started: Arc<AtomicBool>,
    _arming_unconfirmed: Arc<AtomicBool>,
    _stop_flag: Arc<AtomicBool>,
) -> Result<WgcRecordingResult, String> {
    Err("WGC recording is only supported on Windows".to_string())
}
