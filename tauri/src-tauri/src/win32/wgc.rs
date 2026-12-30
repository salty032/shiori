use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::system::diag_log::{log_info, log_warn};
use crate::video::ffmpeg::{
    build_recording_ffmpeg_args, build_replay_ffmpeg_args, compute_bgra_signature_32x32,
    ffmpeg_command_low_priority, RecordingEncoder,
};
use crate::video::replay::{ingest_matroska_stream, VideoRingBuffer};
use crate::win32::display::{CapturedBitmap, PhysicalRect};

/// Matches `app/src/shared/recorder-api.ts` (`RECORDING_KEYFRAME_INTERVAL_FRAMES = 10`).
const KEYFRAME_INTERVAL_FRAMES: &str = "10";
/// Keyframe interval for Replay Buffer, matched to `KEYFRAME_INTERVAL_FRAMES` (`10`) so
/// frame-stepping and lookback cuts have identical parity with manual `Alt+D` recordings.
const REPLAY_KEYFRAME_INTERVAL_FRAMES: &str = KEYFRAME_INTERVAL_FRAMES;
/// Replay runs continuously and keeps its existing 120 Hz limit.
const REPLAY_INTERVAL: Duration = Duration::from_micros(8333);
const ONE_SHOT_WGC_TIMEOUT: Duration = Duration::from_secs(3);
const FFMPEG_FINALIZE_TIMEOUT: Duration = Duration::from_secs(30);
/// Number of raw BGRA frames buffered between the WGC callback thread and the FFmpeg writer
/// thread (~400ms burst absorption at 60fps so keyframe spikes never stall WGC).
const FRAME_QUEUE_CAPACITY: usize = 24;
/// Pre-allocated buffers ready before the first frame arrives to avoid initial allocation jitter.
const INITIAL_POOL_BUFFERS: usize = 4;

type RawFrame = (f64, Vec<u8>);

struct FrameSender {
    tx: SyncSender<RawFrame>,
    queued: std::sync::Weak<AtomicUsize>,
    free: Receiver<Vec<u8>>,
    spare: Option<Vec<u8>>,
    allocated: usize,
    frame_bytes: usize,
    dropped: Arc<AtomicUsize>,
}

struct FrameReceiver {
    rx: Receiver<RawFrame>,
    queued: Arc<AtomicUsize>,
}

fn frame_channel(
    frame_bytes: usize,
    dropped: Arc<AtomicUsize>,
) -> (FrameSender, FrameReceiver, SyncSender<Vec<u8>>) {
    let (tx, rx) = sync_channel(FRAME_QUEUE_CAPACITY);
    let (free_tx, free) = sync_channel(FRAME_QUEUE_CAPACITY + 2);
    for _ in 0..INITIAL_POOL_BUFFERS {
        let _ = free_tx.try_send(Vec::with_capacity(frame_bytes));
    }
    let queued = Arc::new(AtomicUsize::new(0));
    let sender = FrameSender {
        tx,
        queued: Arc::downgrade(&queued),
        free,
        spare: None,
        allocated: INITIAL_POOL_BUFFERS,
        frame_bytes,
        dropped,
    };
    (sender, FrameReceiver { rx, queued }, free_tx)
}

impl FrameSender {
    // Single producer. Only the writer can change the depth during readback,
    // and only downwards. A dead writer must be noticed even with a full queue.
    fn capture(&mut self, ms: f64, read: impl FnOnce(&mut Vec<u8>) -> bool) -> Result<bool, ()> {
        let queued = self.queued.upgrade().ok_or(())?;
        if queued.load(Ordering::Acquire) >= FRAME_QUEUE_CAPACITY {
            self.dropped.fetch_add(1, Ordering::Relaxed);
            return Ok(false);
        }
        let mut buf = if let Some(buf) = self.spare.take().or_else(|| self.free.try_recv().ok()) {
            buf
        } else if self.allocated < FRAME_QUEUE_CAPACITY + 2 {
            self.allocated += 1;
            Vec::with_capacity(self.frame_bytes)
        } else {
            self.dropped.fetch_add(1, Ordering::Relaxed);
            return Ok(false);
        };
        buf.clear();
        if !read(&mut buf) {
            self.spare = Some(buf);
            return Ok(false);
        }
        queued.fetch_add(1, Ordering::Release);
        match self.tx.try_send((ms, buf)) {
            Ok(()) => Ok(true),
            Err(err) => {
                queued.fetch_sub(1, Ordering::Release);
                match err {
                    TrySendError::Disconnected(_) => Err(()),
                    TrySendError::Full((_, buf)) => {
                        self.spare = Some(buf);
                        self.dropped.fetch_add(1, Ordering::Relaxed);
                        Ok(false)
                    }
                }
            }
        }
    }
}

impl FrameReceiver {
    // The writer may retain a buffer across a replay pause. The queue slot
    // becomes available on receipt, independently of buffer recycling.
    fn received(&self, frame: RawFrame) -> RawFrame {
        self.queued.fetch_sub(1, Ordering::Release);
        frame
    }

    fn recv(&self) -> Result<RawFrame, std::sync::mpsc::RecvError> {
        self.rx.recv().map(|frame| self.received(frame))
    }

    fn recv_timeout(
        &self,
        timeout: Duration,
    ) -> Result<RawFrame, std::sync::mpsc::RecvTimeoutError> {
        self.rx
            .recv_timeout(timeout)
            .map(|frame| self.received(frame))
    }
}

/// Roll over to a new Matroska Cluster every 20s so SimpleBlock's signed 16-bit relative
/// timestamp (`i16`, max 32,767ms) never overflows on long recordings.
const MATROSKA_CLUSTER_ROLLOVER_MS: u64 = 20_000;
const MATROSKA_UNKNOWN_SIZE: [u8; 8] = [0x01, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff];

#[derive(Debug, Clone, Copy)]
pub struct WgcCrop {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, Copy)]
pub struct WgcWindowTarget {
    pub hwnd: usize,
    pub video_screen_rect: PhysicalRect,
    pub window_rect: PhysicalRect,
    pub extended_bounds: PhysicalRect,
}

/// Resolves the exact `(x, y)` crop origin inside a WGC window capture frame (`frame_w x frame_h`)
/// by matching the delivered frame dimensions against `extended_bounds` (DWM visual bounds, used
/// for maximized/fullscreen and most modern windows) and `window_rect` (`GetWindowRect`).
/// Returns `None` if the frame dimensions no longer match (e.g. window resized) or the video lies
/// outside the window bounds.
pub fn resolve_window_crop(
    frame_w: u32,
    frame_h: u32,
    crop_w: u32,
    crop_h: u32,
    target: WgcWindowTarget,
) -> Option<(u32, u32, &'static str)> {
    if crop_w == 0 || crop_h == 0 || crop_w > frame_w || crop_h > frame_h {
        return None;
    }
    const SIZE_TOLERANCE: i32 = 2;
    const EDGE_TOLERANCE: i32 = 4;

    let candidates = [
        (target.extended_bounds, "extended"),
        (target.window_rect, "window"),
    ];
    for (bounds, label) in candidates {
        if bounds.width <= 0 || bounds.height <= 0 {
            continue;
        }
        let dw = (bounds.width - frame_w as i32).abs();
        let dh = (bounds.height - frame_h as i32).abs();
        if dw > SIZE_TOLERANCE || dh > SIZE_TOLERANCE {
            continue;
        }
        let rel_x = target.video_screen_rect.x - bounds.x;
        let rel_y = target.video_screen_rect.y - bounds.y;
        if rel_x < -EDGE_TOLERANCE || rel_y < -EDGE_TOLERANCE {
            continue;
        }
        let sx = rel_x.max(0) as u32;
        let sy = rel_y.max(0) as u32;
        if sx + crop_w > frame_w + EDGE_TOLERANCE as u32
            || sy + crop_h > frame_h + EDGE_TOLERANCE as u32
        {
            continue;
        }
        let clamped_x = sx.min(frame_w - crop_w);
        let clamped_y = sy.min(frame_h - crop_h);
        return Some((clamped_x, clamped_y, label));
    }
    None
}

/// Pre-flight check confirming at least one of the window's known rectangles can contain the
/// requested video crop before starting WGC window capture.
pub fn window_target_can_contain_video(
    target: WgcWindowTarget,
    crop_w: u32,
    crop_h: u32,
) -> bool {
    let ext_ok = target.extended_bounds.width > 0
        && target.extended_bounds.height > 0
        && resolve_window_crop(
            target.extended_bounds.width as u32,
            target.extended_bounds.height as u32,
            crop_w,
            crop_h,
            target,
        )
        .is_some();
    let win_ok = target.window_rect.width > 0
        && target.window_rect.height > 0
        && resolve_window_crop(
            target.window_rect.width as u32,
            target.window_rect.height as u32,
            crop_w,
            crop_h,
            target,
        )
        .is_some();
    ext_ok || win_ok
}

#[derive(Debug, Clone)]
pub struct WgcRecordingResult {
    pub stopped_ms: f64,
    pub video_path: PathBuf,
    pub drawn_at: Vec<f64>,
    /// In-flight 32×32 grayscale signatures (1:1 with `drawn_at`) computed directly from raw WGC
    /// BGRA frames so post-recording frame verification skips full H.264 decoding.
    pub signatures: Vec<Vec<u8>>,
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
    pub capture_stopped: Option<tokio::sync::oneshot::Sender<Instant>>,
}

/// Minimal streaming Matroska writer carrying raw top-down 32bpp BGRA frames with exact 1ms
/// capture timestamps (`TimestampScale = 1_000_000` ns).
///
/// Using Matroska instead of `rawvideo -use_wallclock_as_timestamps 1` solves two bugs at once:
/// 1. FFmpeg's `rawvideo` demuxer defaults to 25fps (40ms quantization) without an explicit rate.
/// 2. Wallclock timestamping on `pipe:0` measures when FFmpeg reads a frame, not when WGC
///    captured it, which drifts whenever frames sit in a decoupling queue.
pub struct MatroskaRawBgraWriter<W: Write> {
    inner: W,
    frame_bytes: usize,
    header: Option<Vec<u8>>,
    first_ms: Option<f64>,
    last_ts_ms: u64,
    cluster_base_ms: Option<u64>,
    frames_written: usize,
}

impl<W: Write> MatroskaRawBgraWriter<W> {
    pub fn new(inner: W, width: u32, height: u32) -> io::Result<Self> {
        let frame_bytes = (width as usize)
            .checked_mul(height as usize)
            .and_then(|px| px.checked_mul(4))
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "frame dimensions overflow"))?;
        let header = build_matroska_header(width, height, frame_bytes);
        Ok(Self {
            inner,
            frame_bytes,
            header: Some(header),
            first_ms: None,
            last_ts_ms: 0,
            cluster_base_ms: None,
            frames_written: 0,
        })
    }

    /// Writes one top-down BGRA frame stamped at `captured_ms` (epoch ms) and returns the
    /// exact relative 1ms PTS assigned inside the stream.
    pub fn write_frame(&mut self, captured_ms: f64, bgra: &[u8]) -> io::Result<u64> {
        if bgra.len() != self.frame_bytes {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "BGRA frame length {} does not match expected {}",
                    bgra.len(),
                    self.frame_bytes
                ),
            ));
        }

        if let Some(header) = self.header.take() {
            self.inner.write_all(&header)?;
        }

        let ts_ms = match self.first_ms {
            None => {
                self.first_ms = Some(captured_ms);
                self.last_ts_ms = 0;
                0
            }
            Some(first) => {
                let raw = ((captured_ms - first).round().max(0.0)) as u64;
                // Strictly increasing 1ms PTS so libvpx / WebM never drops or collapses same-ms frames.
                let monotonic = raw.max(self.last_ts_ms.saturating_add(1));
                self.last_ts_ms = monotonic;
                monotonic
            }
        };

        let need_new_cluster = match self.cluster_base_ms {
            None => true,
            Some(base) => ts_ms.saturating_sub(base) >= MATROSKA_CLUSTER_ROLLOVER_MS,
        };
        if need_new_cluster {
            self.write_cluster_header(ts_ms)?;
            self.cluster_base_ms = Some(ts_ms);
        }

        let rel_ts = (ts_ms - self.cluster_base_ms.unwrap_or(0)) as i16;
        let block_len = 4u64 + (bgra.len() as u64);
        let mut prefix = Vec::with_capacity(16);
        prefix.push(0xa3); // SimpleBlock
        encode_ebml_vint(block_len, &mut prefix);
        prefix.push(0x81); // TrackNumber = 1 (VINT)
        prefix.extend_from_slice(&rel_ts.to_be_bytes());
        prefix.push(0x80); // Flags: keyframe

        self.inner.write_all(&prefix)?;
        self.inner.write_all(bgra)?;
        self.frames_written += 1;
        Ok(ts_ms)
    }

    fn write_cluster_header(&mut self, timestamp_ms: u64) -> io::Result<()> {
        let mut buf = Vec::with_capacity(24);
        buf.extend_from_slice(&[0x1f, 0x43, 0xb6, 0x75]); // Cluster
        buf.extend_from_slice(&MATROSKA_UNKNOWN_SIZE);
        let ts_bytes = encode_ebml_uint(timestamp_ms);
        push_ebml_element(&mut buf, &[0xe7], &ts_bytes); // Timestamp
        self.inner.write_all(&buf)
    }

    pub fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

pub fn encode_ebml_vint(value: u64, out: &mut Vec<u8>) {
    if value < 0x7f {
        out.push(0x80 | (value as u8));
    } else if value < 0x3fff {
        out.push(0x40 | ((value >> 8) as u8));
        out.push((value & 0xff) as u8);
    } else if value < 0x1f_ffff {
        out.push(0x20 | ((value >> 16) as u8));
        out.push(((value >> 8) & 0xff) as u8);
        out.push((value & 0xff) as u8);
    } else if value < 0x0fff_ffff {
        out.push(0x10 | ((value >> 24) as u8));
        out.push(((value >> 16) & 0xff) as u8);
        out.push(((value >> 8) & 0xff) as u8);
        out.push((value & 0xff) as u8);
    } else {
        // 8-byte VINT fallback (handles up to 2^56 - 2 bytes)
        let bytes = value.to_be_bytes();
        out.push(0x01 | (bytes[0] & 0x00));
        out.extend_from_slice(&bytes[1..]);
    }
}

fn encode_ebml_uint(mut value: u64) -> Vec<u8> {
    let mut rev = Vec::with_capacity(8);
    loop {
        rev.push((value & 0xff) as u8);
        value >>= 8;
        if value == 0 {
            break;
        }
    }
    rev.reverse();
    rev
}

fn push_ebml_element(out: &mut Vec<u8>, id: &[u8], payload: &[u8]) {
    out.extend_from_slice(id);
    encode_ebml_vint(payload.len() as u64, out);
    out.extend_from_slice(payload);
}

fn build_matroska_header(width: u32, height: u32, frame_bytes: usize) -> Vec<u8> {
    // EBML Header
    let mut ebml_body = Vec::with_capacity(48);
    push_ebml_element(&mut ebml_body, &[0x42, 0x86], &[1]); // EBMLVersion = 1
    push_ebml_element(&mut ebml_body, &[0x42, 0xf7], &[1]); // EBMLReadVersion = 1
    push_ebml_element(&mut ebml_body, &[0x42, 0xf2], &[4]); // EBMLMaxIDLength = 4
    push_ebml_element(&mut ebml_body, &[0x42, 0xf3], &[8]); // EBMLMaxSizeLength = 8
    push_ebml_element(&mut ebml_body, &[0x42, 0x82], b"matroska"); // DocType
    push_ebml_element(&mut ebml_body, &[0x42, 0x87], &[4]); // DocTypeVersion = 4
    push_ebml_element(&mut ebml_body, &[0x42, 0x85], &[2]); // DocTypeReadVersion = 2

    // Segment Info: TimestampScale = 1_000_000 ns (1 ms)
    let mut info_body = Vec::with_capacity(16);
    push_ebml_element(&mut info_body, &[0x2a, 0xd7, 0xb1], &encode_ebml_uint(1_000_000));

    // 40-byte BITMAPINFOHEADER for top-down 32bpp BI_RGB (BGRA in memory)
    let mut bih = [0u8; 40];
    bih[0..4].copy_from_slice(&40u32.to_le_bytes()); // biSize
    bih[4..8].copy_from_slice(&(width as i32).to_le_bytes()); // biWidth
    bih[8..12].copy_from_slice(&(-(height as i32)).to_le_bytes()); // biHeight (negative = top-down)
    bih[12..14].copy_from_slice(&1u16.to_le_bytes()); // biPlanes
    bih[14..16].copy_from_slice(&32u16.to_le_bytes()); // biBitCount
    bih[16..20].copy_from_slice(&0u32.to_le_bytes()); // biCompression = BI_RGB
    bih[20..24].copy_from_slice(&(frame_bytes.min(u32::MAX as usize) as u32).to_le_bytes()); // biSizeImage

    let mut video_body = Vec::with_capacity(16);
    push_ebml_element(&mut video_body, &[0xb0], &encode_ebml_uint(u64::from(width))); // PixelWidth
    push_ebml_element(&mut video_body, &[0xba], &encode_ebml_uint(u64::from(height))); // PixelHeight

    let mut track_entry_body = Vec::with_capacity(96);
    push_ebml_element(&mut track_entry_body, &[0xd7], &[1]); // TrackNumber = 1
    push_ebml_element(&mut track_entry_body, &[0x73, 0xc5], &[1]); // TrackUID = 1
    push_ebml_element(&mut track_entry_body, &[0x83], &[1]); // TrackType = 1 (video)
    push_ebml_element(&mut track_entry_body, &[0x86], b"V_MS/VFW/FOURCC"); // CodecID
    push_ebml_element(&mut track_entry_body, &[0x63, 0xa2], &bih); // CodecPrivate
    push_ebml_element(&mut track_entry_body, &[0xe0], &video_body); // Video

    let mut tracks_body = Vec::with_capacity(128);
    push_ebml_element(&mut tracks_body, &[0xae], &track_entry_body); // TrackEntry

    let mut out = Vec::with_capacity(256);
    push_ebml_element(&mut out, &[0x1a, 0x45, 0xdf, 0xa3], &ebml_body); // EBML
    out.extend_from_slice(&[0x18, 0x53, 0x80, 0x67]); // Segment
    out.extend_from_slice(&MATROSKA_UNKNOWN_SIZE);
    push_ebml_element(&mut out, &[0x15, 0x49, 0xa9, 0x66], &info_body); // Info
    push_ebml_element(&mut out, &[0x16, 0x54, 0xae, 0x6b], &tracks_body); // Tracks
    out
}

/// Chooses a conservative `libvpx` thread count so live recording leaves ample CPU headroom
/// for Chrome's 60fps video playback and `requestVideoFrameCallback` reporting.
fn encoder_threads_for(width: u32, height: u32) -> usize {
    let cpus = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4);
    let max_threads = if u64::from(width) * u64::from(height) > 1280 * 720 {
        6
    } else {
        4
    };
    (cpus / 2).clamp(2, max_threads)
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

/// windows-capture refuses to start when a custom interval is requested on a Windows without
/// that setting (before build 26100), so leave the interval to Windows there. The border setting
/// must not get the same treatment: its default draws a border around the browser on screen.
#[cfg(windows)]
fn capture_interval(supported: bool, interval: Duration) -> windows_capture::settings::MinimumUpdateIntervalSettings {
    use windows_capture::settings::MinimumUpdateIntervalSettings;
    if supported {
        MinimumUpdateIntervalSettings::Custom(interval)
    } else {
        MinimumUpdateIntervalSettings::Default
    }
}

#[cfg(windows)]
fn supported_capture_interval(interval: Duration) -> windows_capture::settings::MinimumUpdateIntervalSettings {
    use windows_capture::graphics_capture_api::GraphicsCaptureApi;
    static SUPPORTED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    capture_interval(*SUPPORTED.get_or_init(|| {
        let supported = GraphicsCaptureApi::is_minimum_update_interval_supported().unwrap_or(false);
        if !supported {
            log_warn("[wgc] this Windows has no capture update interval setting; using its default");
        }
        supported
    }), interval)
}

/// Waits for a one-shot WGC callback to populate `slot` or signal `done` (e.g. window closed),
/// returning `None` if `timeout` elapses first so still captures can never hang permanently.
fn wait_one_shot_result<T>(
    state: &(Mutex<(Option<T>, bool)>, std::sync::Condvar),
    timeout: Duration,
) -> Option<T> {
    let (lock, cvar) = state;
    let deadline = Instant::now() + timeout;
    let mut guard = lock.lock().ok()?;
    while guard.0.is_none() && !guard.1 {
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        let (next, res) = cvar.wait_timeout(guard, deadline - now).ok()?;
        guard = next;
        if res.timed_out() {
            break;
        }
    }
    guard.0.take()
}

/// Captures a single frame of a monitor via Windows Graphics Capture (WGC).
/// Refuses to guess among multiple monitors if `device_name` does not match (matching `capture.ts:361`).
#[cfg(windows)]
pub fn capture_display_wgc(device_name: &str) -> Result<CapturedBitmap, String> {
    use std::sync::Condvar;
    use windows_capture::capture::{Context, GraphicsCaptureApiHandler};
    use windows_capture::frame::Frame;
    use windows_capture::graphics_capture_api::InternalCaptureControl;
    use windows_capture::settings::{
        ColorFormat, CursorCaptureSettings, DirtyRegionSettings, DrawBorderSettings,
        MinimumUpdateIntervalSettings, SecondaryWindowSettings, Settings,
    };

    type OneShotState = Arc<(Mutex<(Option<CapturedBitmap>, bool)>, Condvar)>;

    struct OneShotFlags {
        state: OneShotState,
    }
    struct OneShotHandler {
        state: OneShotState,
        scratch: Vec<u8>,
    }
    impl GraphicsCaptureApiHandler for OneShotHandler {
        type Flags = OneShotFlags;
        type Error = String;

        fn new(ctx: Context<Self::Flags>) -> Result<Self, Self::Error> {
            Ok(Self {
                state: ctx.flags.state,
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
            let captured = frame.buffer().ok().map(|buf| {
                let raw = buf.as_nopadding_buffer(&mut self.scratch);
                let mut pixels = raw.to_vec();
                for chunk in pixels.chunks_exact_mut(4) {
                    chunk[3] = 255;
                }
                CapturedBitmap {
                    bgra: pixels,
                    width: w,
                    height: h,
                }
            });
            let (lock, cvar) = &*self.state;
            if let Ok(mut g) = lock.lock() {
                g.0 = captured;
                g.1 = true;
                cvar.notify_all();
            }
            control.stop();
            Ok(())
        }

        fn on_closed(&mut self) -> Result<(), Self::Error> {
            let (lock, cvar) = &*self.state;
            if let Ok(mut g) = lock.lock() {
                g.1 = true;
                cvar.notify_all();
            }
            Ok(())
        }
    }

    let (monitor, _) = resolve_wgc_monitor(device_name, false)?;
    let state: OneShotState = Arc::new((Mutex::new((None, false)), Condvar::new()));
    let settings = Settings::new(
        monitor,
        CursorCaptureSettings::WithoutCursor,
        DrawBorderSettings::WithoutBorder,
        SecondaryWindowSettings::Default,
        MinimumUpdateIntervalSettings::Default,
        DirtyRegionSettings::Default,
        ColorFormat::Bgra8,
        OneShotFlags {
            state: state.clone(),
        },
    );

    let control = OneShotHandler::start_free_threaded(settings)
        .map_err(|e| format!("WGC one-shot capture failed: {e}"))?;
    let result = wait_one_shot_result(&state, ONE_SHOT_WGC_TIMEOUT);
    let _ = control.stop();
    result.ok_or_else(|| "WGC one-shot capture returned no frame".to_string())
}

#[cfg(not(windows))]
pub fn capture_display_wgc(_device_name: &str) -> Result<CapturedBitmap, String> {
    Err("WGC capture is only supported on Windows".to_string())
}

/// Captures a single cropped video frame directly from a browser window (`HWND`) via WGC so
/// overlapping notifications or small windows above the video are excluded from the screenshot.
#[cfg(windows)]
pub fn capture_window_wgc_cropped(
    target: WgcWindowTarget,
    crop_w: u32,
    crop_h: u32,
) -> Result<CapturedBitmap, String> {
    use std::sync::Condvar;
    use windows_capture::capture::{Context, GraphicsCaptureApiHandler};
    use windows_capture::frame::Frame;
    use windows_capture::graphics_capture_api::InternalCaptureControl;
    use windows_capture::settings::{
        ColorFormat, CursorCaptureSettings, DirtyRegionSettings, DrawBorderSettings,
        MinimumUpdateIntervalSettings, SecondaryWindowSettings, Settings,
    };
    use windows_capture::window::Window;

    if !window_target_can_contain_video(target, crop_w, crop_h) {
        return Err("Video crop lies outside browser window bounds".to_string());
    }
    if !crate::win32::display::is_window_usable(target.hwnd) {
        return Err("Browser window is no longer visible or is minimized".to_string());
    }
    let win = Window::from_raw_hwnd(target.hwnd as *mut std::ffi::c_void);
    if !win.is_valid() {
        return Err("Browser window is no longer valid for WGC capture".to_string());
    }

    type OneShotState = Arc<(Mutex<(Option<CapturedBitmap>, bool)>, Condvar)>;

    struct OneShotWinFlags {
        target: WgcWindowTarget,
        crop_w: u32,
        crop_h: u32,
        state: OneShotState,
    }
    struct OneShotWinHandler {
        target: WgcWindowTarget,
        crop_w: u32,
        crop_h: u32,
        state: OneShotState,
        scratch: Vec<u8>,
    }
    impl GraphicsCaptureApiHandler for OneShotWinHandler {
        type Flags = OneShotWinFlags;
        type Error = String;

        fn new(ctx: Context<Self::Flags>) -> Result<Self, Self::Error> {
            Ok(Self {
                target: ctx.flags.target,
                crop_w: ctx.flags.crop_w,
                crop_h: ctx.flags.crop_h,
                state: ctx.flags.state,
                scratch: Vec::new(),
            })
        }

        fn on_frame_arrived(
            &mut self,
            frame: &mut Frame,
            control: InternalCaptureControl,
        ) -> Result<(), Self::Error> {
            let fw = frame.width();
            let fh = frame.height();
            let captured = resolve_window_crop(fw, fh, self.crop_w, self.crop_h, self.target)
                .and_then(|(sx, sy, label)| {
                    frame
                        .buffer_crop(sx, sy, sx + self.crop_w, sy + self.crop_h)
                        .ok()
                        .map(|buf| {
                            let raw = buf.as_nopadding_buffer(&mut self.scratch);
                            let mut pixels = raw.to_vec();
                            for chunk in pixels.chunks_exact_mut(4) {
                                chunk[3] = 255;
                            }
                            log_info(&format!(
                                "[wgc] still window capture active (frame={fw}x{fh}, origin={label}, crop={sx},{sy}+{}x{})",
                                self.crop_w, self.crop_h
                            ));
                            CapturedBitmap {
                                bgra: pixels,
                                width: self.crop_w,
                                height: self.crop_h,
                            }
                        })
                });
            let (lock, cvar) = &*self.state;
            if let Ok(mut g) = lock.lock() {
                g.0 = captured;
                g.1 = true;
                cvar.notify_all();
            }
            control.stop();
            Ok(())
        }

        fn on_closed(&mut self) -> Result<(), Self::Error> {
            let (lock, cvar) = &*self.state;
            if let Ok(mut g) = lock.lock() {
                g.1 = true;
                cvar.notify_all();
            }
            Ok(())
        }
    }

    let state: OneShotState = Arc::new((Mutex::new((None, false)), Condvar::new()));
    let settings = Settings::new(
        win,
        CursorCaptureSettings::WithoutCursor,
        DrawBorderSettings::WithoutBorder,
        SecondaryWindowSettings::Default,
        MinimumUpdateIntervalSettings::Default,
        DirtyRegionSettings::Default,
        ColorFormat::Bgra8,
        OneShotWinFlags {
            target,
            crop_w,
            crop_h,
            state: state.clone(),
        },
    );

    let control = OneShotWinHandler::start_free_threaded(settings)
        .map_err(|e| format!("WGC one-shot window capture failed: {e}"))?;
    let result = wait_one_shot_result(&state, ONE_SHOT_WGC_TIMEOUT);
    let _ = control.stop();
    result.ok_or_else(|| "WGC one-shot window capture returned no usable frame".to_string())
}

#[cfg(not(windows))]
pub fn capture_window_wgc_cropped(
    _target: WgcWindowTarget,
    _crop_w: u32,
    _crop_h: u32,
) -> Result<CapturedBitmap, String> {
    Err("WGC window capture is only supported on Windows".to_string())
}

#[derive(Debug, Clone)]
pub struct WgcRecordingConfig {
    pub video_bitrate_bps: u32,
    pub encoder: RecordingEncoder,
    /// Optional target `(width, height)` to downscale to inside FFmpeg during encoding.
    pub output_size: Option<(u32, u32)>,
}

#[cfg(any(windows, test))]
struct StopTimings {
    capture_ms: u128,
    writer_wait_ms: u128,
    encoder_wait_ms: u128,
    stderr_wait_ms: u128,
}

#[cfg(any(windows, test))]
type WriterResult = io::Result<(Vec<f64>, Vec<Vec<u8>>)>;

#[cfg(any(windows, test))]
fn run_recording_writer<W: Write>(
    sink: W,
    even_w: u32,
    even_h: u32,
    frame_rx: FrameReceiver,
    free_tx: SyncSender<Vec<u8>>,
) -> WriterResult {
    let buffered = BufWriter::with_capacity(256 * 1024, sink);
    let mut mkv = MatroskaRawBgraWriter::new(buffered, even_w, even_h)?;
    let mut drawn_at = Vec::with_capacity(512);
    let mut signatures = Vec::with_capacity(512);
    while let Ok((captured_ms, buf)) = frame_rx.recv() {
        mkv.write_frame(captured_ms, &buf)?;
        let sig = compute_bgra_signature_32x32(&buf, even_w, even_h);
        drawn_at.push(captured_ms);
        signatures.push(sig);
        let _ = free_tx.try_send(buf);
    }
    mkv.flush()?;
    // `mkv` (and FFmpeg's stdin) drops here, signaling clean EOF to FFmpeg.
    Ok((drawn_at, signatures))
}

#[cfg(any(windows, test))]
fn finish_recording_workers<TStop, TEnc>(
    gate: &Mutex<WgcGateState>,
    drain_start: Instant,
    stop_capture: impl FnOnce() -> TStop,
    writer_handle: std::thread::JoinHandle<WriterResult>,
    wait_encoder: impl FnOnce() -> TEnc,
    wait_stderr: impl FnOnce() -> String,
) -> (TStop, WriterResult, TEnc, String, StopTimings) {
    let stop_res = stop_capture();
    let capture_done = Instant::now();
    // No more screen reads. The player may restore its controls while queued frames drain.
    if let Ok(mut state) = gate.lock() {
        if let Some(tx) = state.capture_stopped.take() {
            let _ = tx.send(drain_start);
        }
    }
    let writer_out = writer_handle.join()
        .unwrap_or_else(|_| Err(io::Error::other("recording writer panicked")));
    let writer_done = Instant::now();
    let wait_res = wait_encoder();
    let encoder_done = Instant::now();
    let stderr_text = wait_stderr();
    let timings = StopTimings {
        capture_ms: (capture_done - drain_start).as_millis(),
        writer_wait_ms: (writer_done - capture_done).as_millis(),
        encoder_wait_ms: (encoder_done - writer_done).as_millis(),
        stderr_wait_ms: encoder_done.elapsed().as_millis(),
    };
    (stop_res, writer_out, wait_res, stderr_text, timings)
}

/// Runs a Windows Graphics Capture session on `device_name`:
/// 1. Starts WGC immediately (signaling `capture_ready` on startup) so `wait_for_steady_frames`
///    observes real capture CPU/GPU load (matching `recording.ts:384-434`).
/// 2. Drops frames until `gate.armed` is set and either `now_ms >= clean_after_ms` or
///    `clean_deadline_ms` passes (setting `arming_unconfirmed = true` on deadline expiry).
/// 3. Hands GPU-cropped BGRA frames (with exact 1ms capture timestamps) through a non-blocking
///    reusable buffer queue to a dedicated Matroska writer thread feeding a low-priority
///    `ffmpeg.exe` (`libvpx` VP8, `-cpu-used 12`, `-g 10`, `-enc_time_base 1/1000`).
#[cfg(windows)]
#[allow(clippy::too_many_arguments)]
pub fn run_wgc_recording(
    _device_name: &str,
    crop: WgcCrop,
    window_target: Option<WgcWindowTarget>,
    config: WgcRecordingConfig,
    ffmpeg_path: &Path,
    out_video_webm: PathBuf,
    gate: Arc<Mutex<WgcGateState>>,
    capture_ready: Arc<AtomicBool>,
    _display_ambiguous: Arc<AtomicBool>,
    recording_started: Arc<AtomicBool>,
    arming_unconfirmed: Arc<AtomicBool>,
    stop_flag: Arc<AtomicBool>,
) -> Result<WgcRecordingResult, String> {
    use windows_capture::capture::{Context, GraphicsCaptureApiHandler};
    use windows_capture::frame::Frame;
    use windows_capture::graphics_capture_api::InternalCaptureControl;
    use windows_capture::settings::{
        ColorFormat, CursorCaptureSettings, DirtyRegionSettings, DrawBorderSettings,
        SecondaryWindowSettings, Settings,
    };
    use windows_capture::window::Window;

    // H.264/VP8/YUV420 requires even dimensions
    let even_w = (crop.width & !1).max(2);
    let even_h = (crop.height & !1).max(2);
    let scale_to = config.output_size.and_then(|(w, h)| {
        let tw = (w & !1).max(2).min(even_w);
        let th = (h & !1).max(2).min(even_h);
        if tw < even_w || th < even_h {
            Some((tw, th))
        } else {
            None
        }
    });
    let (out_w, out_h) = scale_to.unwrap_or((even_w, even_h));
    let frame_bytes = (even_w as usize) * (even_h as usize) * 4;
    let enc_threads = encoder_threads_for(out_w, out_h);
    let encoder = config.encoder;
    let ffmpeg_args = build_recording_ffmpeg_args(
        encoder,
        &out_video_webm,
        config.video_bitrate_bps,
        enc_threads,
        KEYFRAME_INTERVAL_FRAMES,
        scale_to,
    );

    struct RecordFlags {
        crop: WgcCrop,
        window_target: Option<WgcWindowTarget>,
        even_w: u32,
        even_h: u32,
        frame_bytes: usize,
        gate: Arc<Mutex<WgcGateState>>,
        capture_ready: Arc<AtomicBool>,
        recording_started: Arc<AtomicBool>,
        arming_unconfirmed: Arc<AtomicBool>,
        stop_flag: Arc<AtomicBool>,
        frame_tx_slot: Arc<Mutex<Option<FrameSender>>>,
    }

    struct RecordHandler {
        crop: WgcCrop,
        window_target: Option<WgcWindowTarget>,
        last_window_crop: Option<(u32, u32)>,
        window_logged: bool,
        even_w: u32,
        even_h: u32,
        gate: Arc<Mutex<WgcGateState>>,
        capture_ready: Arc<AtomicBool>,
        boundary_passed: bool,
        recording_started: Arc<AtomicBool>,
        arming_unconfirmed: Arc<AtomicBool>,
        stop_flag: Arc<AtomicBool>,
        frame_tx_slot: Arc<Mutex<Option<FrameSender>>>,
        frame_tx: Option<FrameSender>,
        scratch: Vec<u8>,
    }

    impl GraphicsCaptureApiHandler for RecordHandler {
        type Flags = RecordFlags;
        type Error = String;

        fn new(ctx: Context<Self::Flags>) -> Result<Self, Self::Error> {
            ctx.flags.capture_ready.store(true, Ordering::SeqCst);
            let frame_bytes = ctx.flags.frame_bytes;
            Ok(Self {
                crop: ctx.flags.crop,
                window_target: ctx.flags.window_target,
                last_window_crop: None,
                window_logged: false,
                even_w: ctx.flags.even_w,
                even_h: ctx.flags.even_h,
                gate: ctx.flags.gate,
                capture_ready: ctx.flags.capture_ready,
                boundary_passed: false,
                recording_started: ctx.flags.recording_started,
                arming_unconfirmed: ctx.flags.arming_unconfirmed,
                stop_flag: ctx.flags.stop_flag,
                frame_tx_slot: ctx.flags.frame_tx_slot,
                frame_tx: None,
                scratch: Vec::with_capacity(frame_bytes),
            })
        }

        fn on_frame_arrived(
            &mut self,
            frame: &mut Frame,
            control: InternalCaptureControl,
        ) -> Result<(), Self::Error> {
            self.capture_ready.store(true, Ordering::SeqCst);
            if self.stop_flag.load(Ordering::Relaxed) {
                self.frame_tx.take();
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
            let (sx, sy) = if let Some(wt) = self.window_target {
                if let Some((rx, ry, label)) =
                    resolve_window_crop(fw, fh, self.even_w, self.even_h, wt)
                {
                    self.last_window_crop = Some((rx, ry));
                    if !self.window_logged {
                        self.window_logged = true;
                        log_info(&format!(
                            "[wgc] window capture active (frame={fw}x{fh}, origin={label}, crop={rx},{ry}+{}x{})",
                            self.even_w, self.even_h
                        ));
                    }
                    (rx, ry)
                } else if let Some((px, py)) = self.last_window_crop {
                    (px.min(fw.saturating_sub(2)), py.min(fh.saturating_sub(2)))
                } else {
                    return Ok(());
                }
            } else {
                (
                    self.crop.x.min(fw.saturating_sub(2)),
                    self.crop.y.min(fh.saturating_sub(2)),
                )
            };
            let ex = (sx + self.even_w).min(fw);
            let ey = (sy + self.even_h).min(fh);
            if ex <= sx || ey <= sy || (ex - sx) != self.even_w || (ey - sy) != self.even_h {
                return Ok(());
            }

            if self.frame_tx.is_none() {
                if let Ok(mut slot) = self.frame_tx_slot.lock() {
                    self.frame_tx = slot.take();
                }
            }
            if let Some(tx) = &mut self.frame_tx {
                let result = tx.capture(now_ms, |dst| {
                    let Ok(buf) = frame.buffer_crop(sx, sy, ex, ey) else {
                        return false;
                    };
                    dst.extend_from_slice(buf.as_nopadding_buffer(&mut self.scratch));
                    true
                });
                match result {
                    Ok(true) => self.recording_started.store(true, Ordering::SeqCst),
                    Ok(false) => {}
                    Err(()) => {
                        self.frame_tx.take();
                        control.stop();
                        return Ok(());
                    }
                }
            }

            if self.stop_flag.load(Ordering::Relaxed) {
                self.frame_tx.take();
                control.stop();
            }
            Ok(())
        }

        fn on_closed(&mut self) -> Result<(), Self::Error> {
            self.frame_tx.take();
            Ok(())
        }
    }

    let dropped_queue_full = Arc::new(AtomicUsize::new(0));
    let frame_tx_slot = Arc::new(Mutex::new(None::<FrameSender>));

    let make_flags = |wt: Option<WgcWindowTarget>| RecordFlags {
        crop,
        window_target: wt,
        even_w,
        even_h,
        frame_bytes,
        gate: gate.clone(),
        capture_ready: capture_ready.clone(),
        recording_started: recording_started.clone(),
        arming_unconfirmed: arming_unconfirmed.clone(),
        stop_flag: stop_flag.clone(),
        frame_tx_slot: frame_tx_slot.clone(),
    };

    // Never substitute a monitor: a different application may cover the video.
    let wt = window_target.filter(|wt| window_target_can_contain_video(*wt, even_w, even_h))
        .ok_or("No matching browser window")?;
    let win = Window::from_raw_hwnd(wt.hwnd as *mut std::ffi::c_void);
    if !win.is_valid() {
        return Err("Browser window no longer available".into());
    }
    let win_settings = Settings::new(
        win,
        CursorCaptureSettings::WithoutCursor,
        DrawBorderSettings::WithoutBorder,
        SecondaryWindowSettings::Default,
        supported_capture_interval(Duration::ZERO),
        DirtyRegionSettings::Default,
        ColorFormat::Bgra8,
        make_flags(Some(wt)),
    );
    let control = RecordHandler::start_free_threaded(win_settings)
        .map_err(|e| format!("WGC browser window capture failed: {e}"))?;

    let mut child = match ffmpeg_command_low_priority(ffmpeg_path)
        .args(&ffmpeg_args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(c) => c,
        Err(e) => {
            stop_flag.store(true, Ordering::SeqCst);
            let _ = control.stop();
            return Err(format!("Failed to spawn ffmpeg encoder: {e}"));
        }
    };

    let stdin = match child.stdin.take() {
        Some(s) => s,
        None => {
            stop_flag.store(true, Ordering::SeqCst);
            let _ = control.stop();
            let _ = child.kill();
            let _ = child.wait();
            return Err("Failed to open ffmpeg stdin".to_string());
        }
    };

    // Drain ffmpeg's stderr on a background thread so the ~4 KB Windows pipe buffer can never fill
    // and deadlock ffmpeg -> stdin -> writer thread during long or warning-heavy recordings.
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

    // Decouple WGC capture from FFmpeg pipe I/O with a bounded channel and recycled frame buffers.
    let (frame_tx, frame_rx, free_tx) = frame_channel(frame_bytes, dropped_queue_full.clone());
    if let Ok(mut g) = frame_tx_slot.lock() {
        *g = Some(frame_tx);
    }

    let writer_handle = match std::thread::Builder::new()
        .name("shiori-wgc-writer".to_string())
        .spawn(move || run_recording_writer(stdin, even_w, even_h, frame_rx, free_tx))
    {
        Ok(h) => h,
        Err(e) => {
            stop_flag.store(true, Ordering::SeqCst);
            let _ = frame_tx_slot.lock().map(|mut g| g.take());
            let _ = control.stop();
            let _ = child.kill();
            let _ = child.wait();
            if let Some(sh) = stderr_tail {
                let _ = sh.join();
            }
            return Err(format!("Failed to spawn WGC writer thread: {e}"));
        }
    };

    while !stop_flag.load(Ordering::Relaxed) && !control.is_finished() {
        // Stop promptly if the browser window was minimized or closed, even if the extension's
        // tab-hidden event is delayed or dropped.
        if !crate::win32::display::is_window_usable(wt.hwnd) {
            log_info("[wgc] browser window minimized or closed during recording; stopping");
            stop_flag.store(true, Ordering::SeqCst);
            break;
        }
        // Active deadline check for static screens where no WGC frame arrives before deadline
        if !recording_started.load(Ordering::Relaxed) {
            if let Ok(g) = gate.lock() {
                if g.armed {
                    if let Some(deadline) = g.clean_deadline_ms {
                        let now_ms = SystemTime::now()
                            .duration_since(UNIX_EPOCH)
                            .map(|d| d.as_secs_f64() * 1000.0)
                            .unwrap_or(0.0);
                        if now_ms >= deadline {
                            arming_unconfirmed.store(true, Ordering::SeqCst);
                        }
                    }
                }
            }
        }
        std::thread::sleep(Duration::from_millis(15));
    }

    stop_flag.store(true, Ordering::SeqCst);
    let drain_start = Instant::now();
    // Measure before draining the encoder: its shutdown time is not part of the clip.
    let stopped_ms = SystemTime::now().duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64() * 1000.).unwrap_or_default();
    // Drop any unclaimed sender so the writer thread sees EOF even if zero frames arrived.
    let _ = frame_tx_slot.lock().map(|mut g| g.take());
    let (stop_res, writer_out, wait_res, stderr_text, timings) =
        finish_recording_workers(
            &gate,
            drain_start,
            || control.stop(),
            writer_handle,
            || wait_ffmpeg_child(child),
            || stderr_tail.and_then(|h| h.join().ok()).unwrap_or_default(),
        );
    log_info(&format!(
        "[wgc] stop: capture_ms={} writer_wait_ms={} encoder_wait_ms={} stderr_wait_ms={}",
        timings.capture_ms, timings.writer_wait_ms, timings.encoder_wait_ms, timings.stderr_wait_ms,
    ));
    // Reap the child and drain stderr even when the first pipe write failed.
    let (drawn_at, signatures) = writer_out.map_err(|err| {
        format!("recording writer failed: {err}; {}", stderr_text.trim())
    })?;
    if drawn_at.is_empty() {
        stop_res.map_err(|err| format!("capture stopped without frames: {err}"))?;
        // Short/empty recordings emit zero frames; return empty `drawn_at` so caller shows the
        // empty-recording warning rather than an encoder failure error.
        return Ok(WgcRecordingResult {
            stopped_ms,
            video_path: out_video_webm,
            drawn_at,
            signatures,
            width: out_w,
            height: out_h,
        });
    }
    if let Err(err) = wait_res {
        let trimmed = stderr_text.trim();
        if !trimmed.is_empty() {
            return Err(format!("{err}: {trimmed}"));
        }
        return Err(err);
    }
    if let Err(e) = stop_res {
        log_warn(&format!("[wgc] capture stop note: {e}"));
    }

    let dropped = dropped_queue_full.load(Ordering::Relaxed);
    let dur_sec = if drawn_at.len() >= 2 {
        ((drawn_at.last().unwrap() - drawn_at[0]) / 1000.0).max(0.001)
    } else {
        0.0
    };
    let avg_fps = if dur_sec > 0.0 {
        (drawn_at.len() as f64) / dur_sec
    } else {
        0.0
    };
    let dim_log = if scale_to.is_some() {
        format!("{even_w}x{even_h}->{out_w}x{out_h}")
    } else {
        format!("{out_w}x{out_h}")
    };
    log_info(&format!(
        "[wgc] encoded {} frames ({dim_log}, {dur_sec:.2}s, {avg_fps:.1} fps, mode=window, encoder={}, queue_dropped={dropped})",
        drawn_at.len(),
        encoder.name()
    ));

    Ok(WgcRecordingResult {
        stopped_ms,
        video_path: out_video_webm,
        drawn_at,
        signatures,
        width: out_w,
        height: out_h,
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
    _window_target: Option<WgcWindowTarget>,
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

/// Handle to a running background WGC + FFmpeg Replay Buffer stream.
pub struct WgcReplayHandle {
    alive: Arc<AtomicBool>,
    stop_fn: Option<Box<dyn FnOnce() + Send>>,
}

impl WgcReplayHandle {
    #[cfg(test)]
    pub(crate) fn from_test_stop(
        alive: Arc<AtomicBool>,
        stop_fn: impl FnOnce() + Send + 'static,
    ) -> Self {
        Self {
            alive,
            stop_fn: Some(Box::new(stop_fn)),
        }
    }

    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::Relaxed)
    }

    pub fn stop(mut self) {
        if let Some(f) = self.stop_fn.take() {
            f();
        }
    }
}

impl Drop for WgcReplayHandle {
    fn drop(&mut self) {
        if let Some(f) = self.stop_fn.take() {
            f();
        }
    }
}

/// Starts a continuous WGC capture -> FFmpeg `pipe:1` -> `VideoRingBuffer` session for the
/// Replay Buffer. Returns immediately once WGC and FFmpeg are running.
#[cfg(windows)]
pub fn start_wgc_replay_stream(
    _device_name: &str,
    crop: WgcCrop,
    window_target: Option<WgcWindowTarget>,
    config: WgcRecordingConfig,
    ffmpeg_path: &Path,
    video_ring: VideoRingBuffer,
    stop_flag: Arc<AtomicBool>,
) -> Result<WgcReplayHandle, String> {
    use windows_capture::capture::{Context, GraphicsCaptureApiHandler};
    use windows_capture::frame::Frame;
    use windows_capture::graphics_capture_api::InternalCaptureControl;
    use windows_capture::settings::{
        ColorFormat, CursorCaptureSettings, DirtyRegionSettings, DrawBorderSettings,
        SecondaryWindowSettings, Settings,
    };
    use windows_capture::window::Window;

    let even_w = (crop.width & !1).max(2);
    let even_h = (crop.height & !1).max(2);
    let scale_to = config.output_size.and_then(|(w, h)| {
        let tw = (w & !1).max(2).min(even_w);
        let th = (h & !1).max(2).min(even_h);
        if tw < even_w || th < even_h {
            Some((tw, th))
        } else {
            None
        }
    });
    let (out_w, out_h) = scale_to.unwrap_or((even_w, even_h));
    let frame_bytes = (even_w as usize) * (even_h as usize) * 4;
    let enc_threads = encoder_threads_for(out_w, out_h);
    let ffmpeg_args = build_replay_ffmpeg_args(
        config.encoder,
        config.video_bitrate_bps,
        enc_threads,
        REPLAY_KEYFRAME_INTERVAL_FRAMES,
        scale_to,
    );

    struct ReplayFlags {
        paused: Arc<AtomicBool>,
        crop: WgcCrop,
        window_target: Option<WgcWindowTarget>,
        even_w: u32,
        even_h: u32,
        frame_bytes: usize,
        stop_flag: Arc<AtomicBool>,
        alive: Arc<AtomicBool>,
        frame_tx_slot: Arc<Mutex<Option<FrameSender>>>,
    }

    struct ReplayHandler {
        paused: Arc<AtomicBool>,
        crop: WgcCrop,
        window_target: Option<WgcWindowTarget>,
        last_window_crop: Option<(u32, u32)>,
        even_w: u32,
        even_h: u32,
        stop_flag: Arc<AtomicBool>,
        alive: Arc<AtomicBool>,
        frame_tx_slot: Arc<Mutex<Option<FrameSender>>>,
        frame_tx: Option<FrameSender>,
        scratch: Vec<u8>,
    }

    impl GraphicsCaptureApiHandler for ReplayHandler {
        type Flags = ReplayFlags;
        type Error = String;

        fn new(ctx: Context<Self::Flags>) -> Result<Self, Self::Error> {
            let frame_bytes = ctx.flags.frame_bytes;
            Ok(Self {
                paused: ctx.flags.paused,
                crop: ctx.flags.crop,
                window_target: ctx.flags.window_target,
                last_window_crop: None,
                even_w: ctx.flags.even_w,
                even_h: ctx.flags.even_h,
                stop_flag: ctx.flags.stop_flag,
                alive: ctx.flags.alive,
                frame_tx_slot: ctx.flags.frame_tx_slot,
                frame_tx: None,
                scratch: Vec::with_capacity(frame_bytes),
            })
        }

        fn on_frame_arrived(
            &mut self,
            frame: &mut Frame,
            control: InternalCaptureControl,
        ) -> Result<(), Self::Error> {
            if self.stop_flag.load(Ordering::Relaxed) {
                self.frame_tx.take();
                self.alive.store(false, Ordering::SeqCst);
                control.stop();
                return Ok(());
            }

            // Pause before the GPU readback. Keep the time origin across resume.
            if self.paused.load(Ordering::Acquire) { return Ok(()); }
            let now_ms = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs_f64() * 1000.0)
                .unwrap_or(0.0);

            let fw = frame.width();
            let fh = frame.height();
            let (sx, sy) = if let Some(wt) = self.window_target {
                if let Some((rx, ry, _)) = resolve_window_crop(fw, fh, self.even_w, self.even_h, wt)
                {
                    self.last_window_crop = Some((rx, ry));
                    (rx, ry)
                } else if let Some((px, py)) = self.last_window_crop {
                    (px.min(fw.saturating_sub(2)), py.min(fh.saturating_sub(2)))
                } else {
                    return Ok(());
                }
            } else {
                (
                    self.crop.x.min(fw.saturating_sub(2)),
                    self.crop.y.min(fh.saturating_sub(2)),
                )
            };
            let ex = (sx + self.even_w).min(fw);
            let ey = (sy + self.even_h).min(fh);
            if ex <= sx || ey <= sy || (ex - sx) != self.even_w || (ey - sy) != self.even_h {
                return Ok(());
            }

            if self.frame_tx.is_none() {
                if let Ok(mut slot) = self.frame_tx_slot.lock() {
                    self.frame_tx = slot.take();
                }
            }
            if let Some(tx) = &mut self.frame_tx {
                let result = tx.capture(now_ms, |dst| {
                    let Ok(buf) = frame.buffer_crop(sx, sy, ex, ey) else {
                        return false;
                    };
                    dst.extend_from_slice(buf.as_nopadding_buffer(&mut self.scratch));
                    true
                });
                if result.is_err() {
                    self.frame_tx.take();
                    self.alive.store(false, Ordering::SeqCst);
                    control.stop();
                    return Ok(());
                }
            }
            Ok(())
        }

        fn on_closed(&mut self) -> Result<(), Self::Error> {
            self.frame_tx.take();
            self.alive.store(false, Ordering::SeqCst);
            Ok(())
        }
    }

    let alive = Arc::new(AtomicBool::new(true));
    let frame_tx_slot = Arc::new(Mutex::new(None));

    let make_flags = |wt: Option<WgcWindowTarget>| ReplayFlags {
        paused: video_ring.paused.clone(),
        crop,
        window_target: wt,
        even_w,
        even_h,
        frame_bytes,
        stop_flag: stop_flag.clone(),
        alive: alive.clone(),
        frame_tx_slot: frame_tx_slot.clone(),
    };

    // Never substitute a monitor: a different application may cover the video.
    let wt = window_target.filter(|wt| window_target_can_contain_video(*wt, even_w, even_h))
        .ok_or("No matching browser window")?;
    let win = Window::from_raw_hwnd(wt.hwnd as *mut std::ffi::c_void);
    if !win.is_valid() {
        return Err("Browser window no longer available".into());
    }
    let win_settings = Settings::new(
        win,
        CursorCaptureSettings::WithoutCursor,
        DrawBorderSettings::WithoutBorder,
        SecondaryWindowSettings::Default,
        supported_capture_interval(REPLAY_INTERVAL),
        DirtyRegionSettings::Default,
        ColorFormat::Bgra8,
        make_flags(Some(wt)),
    );
    let control = ReplayHandler::start_free_threaded(win_settings)
        .map_err(|e| format!("WGC browser window capture failed: {e}"))?;

    let mut child = match ffmpeg_command_low_priority(ffmpeg_path)
        .args(&ffmpeg_args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(c) => c,
        Err(e) => {
            stop_flag.store(true, Ordering::SeqCst);
            let _ = control.stop();
            return Err(format!("Failed to spawn ffmpeg replay encoder: {e}"));
        }
    };

    let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
        stop_flag.store(true, Ordering::SeqCst);
        let _ = control.stop();
        let _ = child.kill();
        let _ = child.wait();
        return Err("Failed to open ffmpeg replay pipes".to_string());
    };

    let dropped_queue_full = Arc::new(AtomicUsize::new(0));
    let (frame_tx, frame_rx, free_tx) = frame_channel(frame_bytes, dropped_queue_full.clone());
    if let Ok(mut g) = frame_tx_slot.lock() {
        *g = Some(frame_tx);
    }

    let ring_for_writer = video_ring.clone();
    let alive_for_writer = alive.clone();
    let writer_handle = match std::thread::Builder::new()
        .name("shiori-replay-writer".to_string())
        .spawn(move || {
            let buffered = BufWriter::with_capacity(256 * 1024, stdin);
            let Ok(mut mkv) = MatroskaRawBgraWriter::new(buffered, even_w, even_h) else {
                alive_for_writer.store(false, Ordering::SeqCst);
                return;
            };
            // Retain one pooled buffer until its successor arrives. When a pause
            // cuts off input, one held copy closes the last Matroska cluster.
            // No new source frame or repeated readback during the pause.
            use std::sync::mpsc::RecvTimeoutError;
            let mut last: Option<Vec<u8>> = None;
            loop {
                let (captured_ms, buf, held) = match frame_rx.recv_timeout(Duration::from_millis(100)) {
                    Ok((time, buf)) => (time, buf, false),
                    Err(RecvTimeoutError::Disconnected) => break,
                    Err(RecvTimeoutError::Timeout) => {
                        if !ring_for_writer.paused.load(Ordering::Acquire) { continue; }
                        let Some(buf) = last.take() else { continue };
                        let now = SystemTime::now().duration_since(UNIX_EPOCH)
                            .map(|d| d.as_secs_f64() * 1000.).unwrap_or_default();
                        (now, buf, true)
                    }
                };
                if let Some(prev) = last.take() {
                    let _ = free_tx.try_send(prev);
                }
                let Ok(pts_ms) = mkv.write_frame(captured_ms, &buf) else { break };
                let sig = compute_bgra_signature_32x32(&buf, even_w, even_h);
                ring_for_writer.record_drawn_frame(pts_ms, captured_ms, sig);
                if held {
                    let _ = free_tx.try_send(buf);
                    if mkv.flush().is_err() { break; }
                } else {
                    last = Some(buf);
                }
            }
            let _ = mkv.flush();
        }) {
        Ok(h) => h,
        Err(e) => {
            stop_flag.store(true, Ordering::SeqCst);
            alive.store(false, Ordering::SeqCst);
            let _ = frame_tx_slot.lock().map(|mut g| g.take());
            let _ = control.stop();
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("Failed to spawn replay writer thread: {e}"));
        }
    };

    let ring_for_reader = video_ring;
    let alive_for_reader = alive.clone();
    let reader_handle = match std::thread::Builder::new()
        .name("shiori-replay-reader".to_string())
        .spawn(move || {
            ingest_matroska_stream(stdout, &ring_for_reader);
            alive_for_reader.store(false, Ordering::SeqCst);
        }) {
        Ok(h) => h,
        Err(e) => {
            stop_flag.store(true, Ordering::SeqCst);
            alive.store(false, Ordering::SeqCst);
            let _ = frame_tx_slot.lock().map(|mut g| g.take());
            let _ = control.stop();
            let _ = child.kill();
            let _ = child.wait();
            let _ = writer_handle.join();
            return Err(format!("Failed to spawn replay reader thread: {e}"));
        }
    };

    let stop_alive = alive.clone();
    let stop_fn = Box::new(move || {
        stop_flag.store(true, Ordering::SeqCst);
        stop_alive.store(false, Ordering::SeqCst);
        let _ = frame_tx_slot.lock().map(|mut g| g.take());
        let _ = control.stop();
        // Kill FFmpeg before joining writer/reader so a stalled encoder pipe can never deadlock
        // shutdown (replay stop discards any un-flushed tail anyway).
        let _ = child.kill();
        let _ = child.wait();
        let _ = writer_handle.join();
        let _ = reader_handle.join();
        let dropped = dropped_queue_full.load(Ordering::Relaxed);
        if dropped > 0 {
            log_info(&format!("[wgc] replay stopped (queue_dropped={dropped})"));
        }
    });

    Ok(WgcReplayHandle {
        alive,
        stop_fn: Some(stop_fn),
    })
}

#[cfg(not(windows))]
pub fn start_wgc_replay_stream(
    _device_name: &str,
    _crop: WgcCrop,
    _window_target: Option<WgcWindowTarget>,
    _config: WgcRecordingConfig,
    _ffmpeg_path: &Path,
    _video_ring: VideoRingBuffer,
    _stop_flag: Arc<AtomicBool>,
) -> Result<WgcReplayHandle, String> {
    Err("WGC replay is only supported on Windows".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_queue_skips_readback_and_recovers_before_buffer_recycling() {
        let drops = Arc::new(AtomicUsize::new(0));
        let (mut tx, rx, _free) = frame_channel(4, drops.clone());
        assert!(rx.recv_timeout(Duration::ZERO).is_err());
        for i in 0..FRAME_QUEUE_CAPACITY {
            assert_eq!(tx.capture(i as f64, |_| true), Ok(true));
        }
        for _ in 0..1000 {
            assert_eq!(
                tx.capture(40., |_| panic!("unexpected readback")),
                Ok(false)
            );
        }
        assert_eq!(tx.allocated, FRAME_QUEUE_CAPACITY);
        assert_eq!(drops.load(Ordering::Relaxed), 1000);
        let held = rx.recv_timeout(Duration::ZERO).unwrap();
        assert_eq!(held.0, 0.);
        assert_eq!(tx.capture(50., |_| true), Ok(true));
        assert_eq!(tx.capture(51., |_| unreachable!()), Ok(false));
        let writing = rx.recv().unwrap();
        assert_eq!(writing.0, 1.);
        assert_eq!(tx.capture(52., |_| true), Ok(true));
        drop(rx);
        assert_eq!(tx.capture(53., |_| unreachable!()), Err(()));
    }

    #[test]
    fn failed_readback_reuses_buffer_and_does_not_consume_queue_slots() {
        let drops = Arc::new(AtomicUsize::new(0));
        let (mut tx, rx, free) = frame_channel(4, drops.clone());
        for _ in 0..100 {
            assert_eq!(
                tx.capture(1., |buf| {
                    buf.push(1);
                    false
                }),
                Ok(false)
            );
        }
        for _ in 0..100 {
            assert_eq!(tx.capture(2., |buf| buf.is_empty()), Ok(true));
            let (ms, buf) = rx.recv().unwrap();
            assert_eq!(ms, 2.);
            free.try_send(buf).unwrap();
        }
        assert_eq!(tx.allocated, INITIAL_POOL_BUFFERS);
        assert_eq!(drops.load(Ordering::Relaxed), 0);
    }

    struct StallControl {
        state: Mutex<StallState>,
        cv: std::sync::Condvar,
    }

    struct StallState {
        bytes_written: usize,
        block_after_bytes: usize,
        blocked: bool,
        released: bool,
        eof_reached: bool,
    }

    impl StallControl {
        fn new(block_after_bytes: usize) -> Arc<Self> {
            Arc::new(Self {
                state: Mutex::new(StallState {
                    bytes_written: 0,
                    block_after_bytes,
                    blocked: false,
                    released: false,
                    eof_reached: false,
                }),
                cv: std::sync::Condvar::new(),
            })
        }

        fn wait_until_blocked(&self, timeout: Duration) -> bool {
            let deadline = Instant::now() + timeout;
            let mut g = self.state.lock().unwrap();
            while !g.blocked {
                let now = Instant::now();
                if now >= deadline {
                    return false;
                }
                let (next, res) = self.cv.wait_timeout(g, deadline - now).unwrap();
                g = next;
                if res.timed_out() {
                    return g.blocked;
                }
            }
            true
        }

        fn release(&self) {
            let mut g = self.state.lock().unwrap();
            g.released = true;
            self.cv.notify_all();
        }

        fn is_eof(&self) -> bool {
            self.state.lock().unwrap().eof_reached
        }
    }

    struct BlockingPipeSink {
        ctrl: Arc<StallControl>,
    }

    impl Write for BlockingPipeSink {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            let mut g = self.ctrl.state.lock().unwrap();
            if !g.released && g.bytes_written >= g.block_after_bytes {
                g.blocked = true;
                self.ctrl.cv.notify_all();
                while !g.released {
                    g = self.ctrl.cv.wait(g).unwrap();
                }
            }
            g.bytes_written += buf.len();
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl Drop for BlockingPipeSink {
        fn drop(&mut self) {
            let mut g = self.ctrl.state.lock().unwrap();
            g.eof_reached = true;
            self.ctrl.cv.notify_all();
        }
    }

    #[test]
    fn broken_pipe_on_first_frame_is_not_an_empty_recording() {
        const BYTES: usize = 320 * 256 * 4;
        let (mut tx, rx, free) = frame_channel(BYTES, Arc::default());
        tx.capture(0., |buf| { buf.resize(BYTES, 0); true }).unwrap();
        drop(tx);
        // A fixed-size sink runs out of space before the first frame is complete.
        let mut short = [0u8; 512];
        assert!(run_recording_writer(&mut short[..], 320, 256, rx, free).is_err());
    }

    #[test]
    fn final_flush_failure_is_not_a_successful_recording() {
        let (mut tx, rx, free) = frame_channel(4096, Arc::default());
        tx.capture(0., |buf| { buf.resize(4096, 0); true }).unwrap();
        drop(tx);
        let mut short = [0u8; 512];
        assert!(run_recording_writer(&mut short[..], 32, 32, rx, free).is_err());
    }

    #[test]
    fn stalled_writer_drops_tail_frames_after_queue_fills() {
        // 320x256 BGRA = 327,680 bytes (> 256 KiB BufWriter), so every frame hits the pipe sink.
        const W: u32 = 320;
        const H: u32 = 256;
        const FRAME_BYTES: usize = (W as usize) * (H as usize) * 4;
        const PASSED_BEFORE_STALL: usize = 6;
        const TAIL_AFTER_FULL: usize = 30;
        const STEP_MS: f64 = 40.0;

        let drops = Arc::new(AtomicUsize::new(0));
        let (mut tx, rx, free_tx) = frame_channel(FRAME_BYTES, drops.clone());
        let ctrl = StallControl::new(PASSED_BEFORE_STALL * FRAME_BYTES);
        let sink = BlockingPipeSink { ctrl: ctrl.clone() };

        let writer_handle =
            std::thread::spawn(move || run_recording_writer(sink, W, H, rx, free_tx));

        let mut next_idx = 0usize;
        let fill_frame = |dst: &mut Vec<u8>, idx: usize| {
            dst.resize(FRAME_BYTES, (idx & 0xff) as u8);
            true
        };
        for _ in 0..=PASSED_BEFORE_STALL {
            assert_eq!(
                tx.capture((next_idx as f64) * STEP_MS, |dst| fill_frame(dst, next_idx)),
                Ok(true)
            );
            next_idx += 1;
        }
        assert!(
            ctrl.wait_until_blocked(Duration::from_secs(2)),
            "writer did not block on simulated full pipe"
        );
        // Fill remaining FIFO slots until the first tail frame is rejected on full queue.
        let mut queued_while_stalled = 0usize;
        while tx
            .capture((next_idx as f64) * STEP_MS, |dst| fill_frame(dst, next_idx))
            .unwrap()
        {
            queued_while_stalled += 1;
            next_idx += 1;
            assert!(queued_while_stalled <= FRAME_QUEUE_CAPACITY + 2);
        }
        let first_dropped_idx = next_idx;
        next_idx += 1;
        for _ in 1..TAIL_AFTER_FULL {
            assert_eq!(
                tx.capture((next_idx as f64) * STEP_MS, |_| {
                    panic!("readback must be skipped while queue is full")
                }),
                Ok(false)
            );
            next_idx += 1;
        }

        // Stop capture, then release the stalled pipe so queued frames drain.
        drop(tx);
        ctrl.release();
        let (drawn_at, signatures) = writer_handle.join().unwrap().unwrap();

        assert!(ctrl.is_eof());
        assert_eq!(drops.load(Ordering::Relaxed), TAIL_AFTER_FULL);
        assert_eq!(drawn_at.len(), first_dropped_idx);
        assert_eq!(signatures.len(), first_dropped_idx);
        assert!(first_dropped_idx >= PASSED_BEFORE_STALL + FRAME_QUEUE_CAPACITY);
        // Only frames captured BEFORE the queue filled remain; the entire tail was discarded.
        assert_eq!(drawn_at.first().copied(), Some(0.0));
        assert_eq!(
            drawn_at.last().copied(),
            Some(((first_dropped_idx - 1) as f64) * STEP_MS)
        );
        assert!(
            *drawn_at.last().unwrap() < (first_dropped_idx as f64) * STEP_MS,
            "tail frames after queue saturation must be absent"
        );
    }

    #[test]
    fn stop_blocks_in_writer_before_encoder_wait_while_capture_stop_fires_early() {
        const W: u32 = 320;
        const H: u32 = 256;
        const FRAME_BYTES: usize = (W as usize) * (H as usize) * 4;
        const STALL_MS: u64 = 160;

        let drops = Arc::new(AtomicUsize::new(0));
        let (mut tx, rx, free_tx) = frame_channel(FRAME_BYTES, drops);
        // Block on the very first pipe write (after header + first frame fill BufWriter).
        let ctrl = StallControl::new(0);
        let sink = BlockingPipeSink { ctrl: ctrl.clone() };
        let writer_handle =
            std::thread::spawn(move || run_recording_writer(sink, W, H, rx, free_tx));

        for i in 0..4usize {
            assert_eq!(
                tx.capture((i as f64) * 40.0, |dst| {
                    dst.resize(FRAME_BYTES, i as u8);
                    true
                }),
                Ok(true)
            );
        }
        assert!(
            ctrl.wait_until_blocked(Duration::from_secs(2)),
            "writer did not block on first pipe write"
        );

        let (cap_tx, mut cap_rx) = tokio::sync::oneshot::channel::<Instant>();
        let gate = Arc::new(Mutex::new(WgcGateState {
            armed: true,
            clean_after_ms: None,
            clean_deadline_ms: None,
            capture_stopped: Some(cap_tx),
        }));
        let encoder_wait_started = Arc::new(AtomicBool::new(false));
        let enc_flag = encoder_wait_started.clone();
        let ctrl_for_enc = ctrl.clone();
        let gate_c = gate.clone();

        // Simulate `run_wgc_recording` stop sequence: drop sender inside `stop_capture`,
        // emit `capture_stopped`, join writer, and only then wait for the encoder.
        let finish_handle = std::thread::spawn(move || {
            let drain_start = Instant::now();
            finish_recording_workers(
                &gate_c,
                drain_start,
                move || {
                    drop(tx);
                    Ok::<(), String>(())
                },
                writer_handle,
                move || {
                    // Encoder wait must only begin after `writer` finished and closed stdin (EOF).
                    assert!(ctrl_for_enc.is_eof());
                    enc_flag.store(true, Ordering::SeqCst);
                    Ok::<(), String>(())
                },
                || String::new(),
            )
        });

        // 1. Capture stop signal (UI control restore) arrives promptly despite the stalled writer.
        let deadline = Instant::now() + Duration::from_secs(1);
        let mut restored = false;
        while Instant::now() < deadline {
            if cap_rx.try_recv().is_ok() {
                restored = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(restored, "capture_stopped should fire before writer drains");

        // 2. While the pipe remains stalled, stop stays inside `writer_handle.join()`:
        //    EOF is never sent and `wait_encoder` (30s timeout) does not even start.
        std::thread::sleep(Duration::from_millis(STALL_MS));
        assert!(!finish_handle.is_finished());
        assert!(!ctrl.is_eof());
        assert!(!encoder_wait_started.load(Ordering::SeqCst));

        // 3. Releasing the pipe unblocks writer drain, sends EOF, and completes encoder wait.
        ctrl.release();
        let (stop_res, writer_out, wait_res, _, timings) = finish_handle.join().unwrap();
        let (drawn_at, _) = writer_out.unwrap();
        assert!(stop_res.is_ok());
        assert!(wait_res.is_ok());
        assert!(encoder_wait_started.load(Ordering::SeqCst));
        assert_eq!(drawn_at.len(), 4);
        assert!(
            timings.writer_wait_ms >= (STALL_MS as u128).saturating_sub(25),
            "expected stall time in writer_wait_ms, got capture={} writer={} encoder={}",
            timings.capture_ms,
            timings.writer_wait_ms,
            timings.encoder_wait_ms
        );
    }

    #[test]
    fn capture_interval_is_left_to_windows_when_unsupported() {
        use windows_capture::settings::MinimumUpdateIntervalSettings as I;
        assert_eq!(capture_interval(false, Duration::ZERO), I::Default);
        assert_eq!(capture_interval(true, Duration::ZERO), I::Custom(Duration::ZERO));
        assert_eq!(capture_interval(true, REPLAY_INTERVAL), I::Custom(Duration::from_micros(8333)));
    }

    #[test]
    fn one_shot_wait_returns_value_or_times_out_without_hanging() {
        use std::sync::Condvar;
        let ready = Arc::new((Mutex::new((None::<u32>, false)), Condvar::new()));
        let ready_tx = ready.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(15));
            let (lock, cvar) = &*ready_tx;
            let mut g = lock.lock().unwrap();
            g.0 = Some(42);
            g.1 = true;
            cvar.notify_all();
        });
        assert_eq!(wait_one_shot_result(&ready, Duration::from_secs(1)), Some(42));

        let closed = (Mutex::new((None::<u32>, true)), Condvar::new());
        assert_eq!(wait_one_shot_result(&closed, Duration::from_secs(1)), None);

        let stalled = (Mutex::new((None::<u32>, false)), Condvar::new());
        let started = Instant::now();
        assert_eq!(wait_one_shot_result(&stalled, Duration::from_millis(40)), None);
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn replay_handle_drop_runs_cleanup_exactly_once() {
        let count = Arc::new(AtomicUsize::new(0));
        {
            let c = count.clone();
            let _handle = WgcReplayHandle::from_test_stop(Arc::new(AtomicBool::new(true)), move || {
                c.fetch_add(1, Ordering::SeqCst);
            });
        }
        assert_eq!(count.load(Ordering::SeqCst), 1);

        let c = count.clone();
        let handle = WgcReplayHandle::from_test_stop(Arc::new(AtomicBool::new(true)), move || {
            c.fetch_add(1, Ordering::SeqCst);
        });
        handle.stop();
        assert_eq!(count.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn ebml_vint_encodes_1_to_4_bytes() {
        let mut v = Vec::new();
        encode_ebml_vint(0, &mut v);
        assert_eq!(v, vec![0x80]);

        v.clear();
        encode_ebml_vint(126, &mut v);
        assert_eq!(v, vec![0xfe]);

        v.clear();
        encode_ebml_vint(127, &mut v);
        assert_eq!(v, vec![0x40, 0x7f]);

        // 1080p BGRA SimpleBlock payload (8,294,404 bytes)
        v.clear();
        encode_ebml_vint(1920 * 1080 * 4 + 4, &mut v);
        assert_eq!(v.len(), 4);
        assert_eq!(v[0] & 0xf0, 0x10);
    }

    #[test]
    fn matroska_writer_assigns_monotonic_1ms_pts_and_rolls_clusters() {
        let mut out = Vec::new();
        let mut writer = MatroskaRawBgraWriter::new(&mut out, 2, 2).unwrap();
        let frame = vec![0u8; 16];

        // Start at arbitrary epoch ms; first frame -> 0ms
        assert_eq!(writer.write_frame(1_700_000_000_000.0, &frame).unwrap(), 0);
        // 16.67ms -> 17ms
        assert_eq!(writer.write_frame(1_700_000_000_016.67, &frame).unwrap(), 17);
        // Same-ms clock glitch bumps monotonically by +1ms rather than duplicating PTS
        assert_eq!(writer.write_frame(1_700_000_000_016.8, &frame).unwrap(), 18);
        // Jump past 20s rollover boundary starts a new Cluster cleanly
        assert_eq!(writer.write_frame(1_700_000_025_000.0, &frame).unwrap(), 25_000);
        assert_eq!(writer.cluster_base_ms, Some(25_000));
        assert_eq!(writer.write_frame(1_700_000_025_016.0, &frame).unwrap(), 25_016);
        writer.flush().unwrap();

        // Starts with EBML magic bytes
        assert_eq!(&out[0..4], &[0x1a, 0x45, 0xdf, 0xa3]);
        // Contains two Cluster headers (0x1f 0x43 0xb6 0x75)
        let cluster_count = out
            .windows(4)
            .filter(|w| *w == [0x1f, 0x43, 0xb6, 0x75])
            .count();
        assert_eq!(cluster_count, 2);
    }

    #[test]
    fn encoder_threads_respects_bounds() {
        assert!((2..=4).contains(&encoder_threads_for(1180, 662)));
        assert!((2..=6).contains(&encoder_threads_for(1920, 1080)));
    }

    #[test]
    fn resolve_window_crop_matches_extended_bounds_and_window_rect() {
        // Maximized browser on 1920x1080: GetWindowRect overhangs by 8px on each side,
        // DWM extended bounds are exact 0..1920 x 0..1080.
        let maximized = WgcWindowTarget {
            hwnd: 1,
            video_screen_rect: PhysicalRect {
                x: 100,
                y: 120,
                width: 1280,
                height: 720,
            },
            window_rect: PhysicalRect {
                x: -8,
                y: -8,
                width: 1936,
                height: 1096,
            },
            extended_bounds: PhysicalRect {
                x: 0,
                y: 0,
                width: 1920,
                height: 1080,
            },
        };
        assert_eq!(
            resolve_window_crop(1920, 1080, 1280, 720, maximized),
            Some((100, 120, "extended"))
        );
        // If WGC instead delivers the full GetWindowRect texture (1936x1096), origin shifts by +8px
        assert_eq!(
            resolve_window_crop(1936, 1096, 1280, 720, maximized),
            Some((108, 128, "window"))
        );

        // Multi-monitor negative screen coordinates (secondary monitor left of primary)
        let left_monitor = WgcWindowTarget {
            hwnd: 2,
            video_screen_rect: PhysicalRect {
                x: -1720,
                y: 200,
                width: 1280,
                height: 720,
            },
            window_rect: PhysicalRect {
                x: -1928,
                y: -8,
                width: 1936,
                height: 1096,
            },
            extended_bounds: PhysicalRect {
                x: -1920,
                y: 0,
                width: 1920,
                height: 1080,
            },
        };
        assert_eq!(
            resolve_window_crop(1920, 1080, 1280, 720, left_monitor),
            Some((200, 200, "extended"))
        );

        // Resized/mismatched frame returns None safely
        assert_eq!(resolve_window_crop(1400, 900, 1280, 720, maximized), None);
        assert!(window_target_can_contain_video(maximized, 1280, 720));
    }
}
