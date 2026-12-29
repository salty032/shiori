use std::io::{BufRead, BufReader, Read};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use crate::system::diag_log::log_info;

pub const MAX_ANALYZED_FRAMES: usize = 20_000;
pub const SIGNATURE_GRID: usize = 32;
pub const SIGNATURE_BYTES: usize = SIGNATURE_GRID * SIGNATURE_GRID;
pub const RECORDING_AUDIO_BITRATE: &str = "192k";
const FFPROBE_TIMEOUT: Duration = Duration::from_secs(60);
const FFMPEG_TIMEOUT: Duration = Duration::from_secs(300);
const ENCODER_PROBE_TIMEOUT: Duration = Duration::from_secs(4);
const GPU_NVENC_QP: &str = "18";
const GPU_QSV_QUALITY: &str = "20";
const GPU_AMF_QP: &str = "18";
const GPU_MF_QUALITY: &str = "85";
const GPU_BT709_VF: &str = "scale=out_color_matrix=bt709:out_range=tv,format=nv12";

/// Hardware-accelerated H.264 encoders probed in priority order, with automatic fallback to
/// CPU `libvpx` (VP8/WebM) on systems without a supported GPU encoder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordingEncoder {
    H264Nvenc,
    H264Qsv,
    H264Amf,
    H264Mf,
    Libvpx,
}

impl RecordingEncoder {
    pub fn name(self) -> &'static str {
        match self {
            RecordingEncoder::H264Nvenc => "h264_nvenc",
            RecordingEncoder::H264Qsv => "h264_qsv",
            RecordingEncoder::H264Amf => "h264_amf",
            RecordingEncoder::H264Mf => "h264_mf",
            RecordingEncoder::Libvpx => "libvpx",
        }
    }

    pub fn is_mp4(self) -> bool {
        !matches!(self, RecordingEncoder::Libvpx)
    }

    /// Intermediate recording container written while piping live WGC frames (Matroska for H.264
    /// so an interrupted recording never corrupts an MP4 `moov` atom).
    pub fn temp_ext(self) -> &'static str {
        if self.is_mp4() {
            "mkv"
        } else {
            "webm"
        }
    }

    pub fn final_ext(self) -> &'static str {
        if self.is_mp4() {
            "mp4"
        } else {
            "webm"
        }
    }
}

fn gpu_recording_vf(output_size: Option<(u32, u32)>) -> String {
    match output_size {
        Some((w, h)) => {
            format!("scale={w}:{h}:flags=lanczos:out_color_matrix=bt709:out_range=tv,setsar=1,format=nv12")
        }
        None => GPU_BT709_VF.to_string(),
    }
}

/// Builds the FFmpeg arguments for streaming WGC raw BGRA Matroska input (`pipe:0`) into
/// `out_path` with exact 1ms VFR PTS preservation (`-fps_mode passthrough -enc_time_base 1/1000`).
/// When `output_size` is `Some((w, h))`, downscales with Lanczos in the same filter pass.
pub fn build_recording_ffmpeg_args(
    encoder: RecordingEncoder,
    out_path: &Path,
    bitrate_bps: u32,
    cpu_threads: usize,
    keyframe_interval: &str,
    output_size: Option<(u32, u32)>,
) -> Vec<String> {
    let bitrate_arg = bitrate_bps.max(1_000_000).to_string();
    let threads_arg = cpu_threads.max(1).to_string();
    let gpu_vf = gpu_recording_vf(output_size);
    let mut args = vec![
        "-hide_banner".to_string(),
        "-loglevel".to_string(),
        "error".to_string(),
        "-y".to_string(),
        "-f".to_string(),
        "matroska".to_string(),
        "-i".to_string(),
        "pipe:0".to_string(),
        "-fps_mode".to_string(),
        "passthrough".to_string(),
        "-enc_time_base".to_string(),
        "1/1000".to_string(),
    ];

    match encoder {
        RecordingEncoder::H264Nvenc => {
            // Use Constant QP (`constqp`) instead of VBR+maxrate: with `-enc_time_base 1/1000`
            // on a headerless VFR Matroska pipe, NVENC treats the stream as 1000fps and starves
            // bitrate-based rate control down to ~350kbps. Constant QP is completely immune to
            // timebase scaling, and explicit BT.709 conversion keeps HD anime colors accurate.
            args.extend([
                "-vf".to_string(),
                gpu_vf,
                "-c:v".to_string(),
                "h264_nvenc".to_string(),
                "-profile:v".to_string(),
                "high".to_string(),
                "-preset".to_string(),
                "p4".to_string(),
                "-tune".to_string(),
                "hq".to_string(),
                "-rc".to_string(),
                "constqp".to_string(),
                "-qp".to_string(),
                GPU_NVENC_QP.to_string(),
                "-g".to_string(),
                keyframe_interval.to_string(),
                "-bf".to_string(),
                "0".to_string(),
                "-colorspace".to_string(),
                "bt709".to_string(),
                "-color_primaries".to_string(),
                "bt709".to_string(),
                "-color_trc".to_string(),
                "bt709".to_string(),
                "-color_range".to_string(),
                "tv".to_string(),
            ]);
        }
        RecordingEncoder::H264Qsv => {
            args.extend([
                "-vf".to_string(),
                gpu_vf,
                "-c:v".to_string(),
                "h264_qsv".to_string(),
                "-profile:v".to_string(),
                "high".to_string(),
                "-preset".to_string(),
                "veryfast".to_string(),
                "-global_quality".to_string(),
                GPU_QSV_QUALITY.to_string(),
                "-g".to_string(),
                keyframe_interval.to_string(),
                "-bf".to_string(),
                "0".to_string(),
                "-colorspace".to_string(),
                "bt709".to_string(),
                "-color_primaries".to_string(),
                "bt709".to_string(),
                "-color_trc".to_string(),
                "bt709".to_string(),
                "-color_range".to_string(),
                "tv".to_string(),
            ]);
        }
        RecordingEncoder::H264Amf => {
            args.extend([
                "-vf".to_string(),
                gpu_vf,
                "-c:v".to_string(),
                "h264_amf".to_string(),
                "-profile:v".to_string(),
                "high".to_string(),
                "-quality".to_string(),
                "balanced".to_string(),
                "-rc".to_string(),
                "cqp".to_string(),
                "-qp_i".to_string(),
                GPU_AMF_QP.to_string(),
                "-qp_p".to_string(),
                GPU_AMF_QP.to_string(),
                "-g".to_string(),
                keyframe_interval.to_string(),
                "-bf".to_string(),
                "0".to_string(),
                "-colorspace".to_string(),
                "bt709".to_string(),
                "-color_primaries".to_string(),
                "bt709".to_string(),
                "-color_trc".to_string(),
                "bt709".to_string(),
                "-color_range".to_string(),
                "tv".to_string(),
            ]);
        }
        RecordingEncoder::H264Mf => {
            args.extend([
                "-vf".to_string(),
                gpu_vf,
                "-c:v".to_string(),
                "h264_mf".to_string(),
                "-rate_control".to_string(),
                "quality".to_string(),
                "-quality".to_string(),
                GPU_MF_QUALITY.to_string(),
                "-g".to_string(),
                keyframe_interval.to_string(),
                "-bf".to_string(),
                "0".to_string(),
                "-colorspace".to_string(),
                "bt709".to_string(),
                "-color_primaries".to_string(),
                "bt709".to_string(),
                "-color_trc".to_string(),
                "bt709".to_string(),
                "-color_range".to_string(),
                "tv".to_string(),
            ]);
        }
        RecordingEncoder::Libvpx => {
            if let Some((w, h)) = output_size {
                args.extend([
                    "-vf".to_string(),
                    format!("scale={w}:{h}:flags=lanczos,setsar=1,format=yuv420p"),
                ]);
            } else {
                args.extend(["-pix_fmt".to_string(), "yuv420p".to_string()]);
            }
            args.extend([
                "-c:v".to_string(),
                "libvpx".to_string(),
                "-deadline".to_string(),
                "realtime".to_string(),
                "-cpu-used".to_string(),
                "12".to_string(),
                "-threads".to_string(),
                threads_arg,
                "-b:v".to_string(),
                bitrate_arg,
                "-g".to_string(),
                keyframe_interval.to_string(),
            ]);
        }
    }

    args.push("-an".to_string());
    args.push(out_path.to_string_lossy().to_string());
    args
}

/// Builds FFmpeg arguments for streaming continuous WGC BGRA frames (`pipe:0`) into a live
/// Matroska Cluster stream on `stdout` (`pipe:1`) for the in-memory Replay Buffer.
pub fn build_replay_ffmpeg_args(
    encoder: RecordingEncoder,
    bitrate_bps: u32,
    cpu_threads: usize,
    keyframe_interval: &str,
    output_size: Option<(u32, u32)>,
) -> Vec<String> {
    let mut args = build_recording_ffmpeg_args(
        encoder,
        Path::new("pipe:1"),
        bitrate_bps,
        cpu_threads,
        keyframe_interval,
        output_size,
    );
    // Replace the trailing `pipe:1` with `-f matroska pipe:1`
    let tail = args.pop().unwrap_or_else(|| "pipe:1".to_string());
    args.push("-f".to_string());
    args.push("matroska".to_string());
    // A paused input cannot fill the next GOP. Publish each complete packet
    // promptly instead of retaining several pictures until playback resumes.
    args.extend(["-cluster_time_limit", "1", "-flush_packets", "1"].map(String::from));
    match encoder {
        RecordingEncoder::H264Nvenc => args.extend(["-delay", "0"].map(String::from)),
        RecordingEncoder::Libvpx => args.extend(["-lag-in-frames", "0"].map(String::from)),
        _ => {}
    }
    args.push(tail);
    args
}

fn probe_hardware_encoder(ffmpeg: &Path, encoder: RecordingEncoder) -> bool {
    let mut args = vec![
        "-hide_banner".to_string(),
        "-loglevel".to_string(),
        "error".to_string(),
        "-f".to_string(),
        "lavfi".to_string(),
        "-i".to_string(),
        "color=c=black:s=256x256:r=30:d=0.1".to_string(),
        "-frames:v".to_string(),
        "1".to_string(),
    ];
    match encoder {
        RecordingEncoder::H264Nvenc => args.extend([
            "-vf".to_string(),
            GPU_BT709_VF.to_string(),
            "-c:v".to_string(),
            "h264_nvenc".to_string(),
            "-profile:v".to_string(),
            "high".to_string(),
            "-preset".to_string(),
            "p4".to_string(),
            "-tune".to_string(),
            "hq".to_string(),
            "-rc".to_string(),
            "constqp".to_string(),
            "-qp".to_string(),
            GPU_NVENC_QP.to_string(),
            "-g".to_string(),
            "10".to_string(),
            "-bf".to_string(),
            "0".to_string(),
        ]),
        RecordingEncoder::H264Qsv => args.extend([
            "-vf".to_string(),
            GPU_BT709_VF.to_string(),
            "-c:v".to_string(),
            "h264_qsv".to_string(),
            "-profile:v".to_string(),
            "high".to_string(),
            "-preset".to_string(),
            "veryfast".to_string(),
            "-global_quality".to_string(),
            GPU_QSV_QUALITY.to_string(),
            "-g".to_string(),
            "10".to_string(),
            "-bf".to_string(),
            "0".to_string(),
        ]),
        RecordingEncoder::H264Amf => args.extend([
            "-vf".to_string(),
            GPU_BT709_VF.to_string(),
            "-c:v".to_string(),
            "h264_amf".to_string(),
            "-profile:v".to_string(),
            "high".to_string(),
            "-quality".to_string(),
            "balanced".to_string(),
            "-rc".to_string(),
            "cqp".to_string(),
            "-qp_i".to_string(),
            GPU_AMF_QP.to_string(),
            "-qp_p".to_string(),
            GPU_AMF_QP.to_string(),
            "-g".to_string(),
            "10".to_string(),
            "-bf".to_string(),
            "0".to_string(),
        ]),
        RecordingEncoder::H264Mf => args.extend([
            "-vf".to_string(),
            GPU_BT709_VF.to_string(),
            "-c:v".to_string(),
            "h264_mf".to_string(),
            "-rate_control".to_string(),
            "quality".to_string(),
            "-quality".to_string(),
            GPU_MF_QUALITY.to_string(),
            "-g".to_string(),
            "10".to_string(),
            "-bf".to_string(),
            "0".to_string(),
        ]),
        RecordingEncoder::Libvpx => return true,
    }
    args.extend(["-f".to_string(), "null".to_string(), "-".to_string()]);

    let Ok(mut child) = ffmpeg_command_low_priority(ffmpeg)
        .args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };
    matches!(wait_child_with_timeout(&mut child, ENCODER_PROBE_TIMEOUT), Ok(s) if s.success())
}

/// Probes and caches the fastest working recording encoder on this machine.
/// Priority: NVENC -> QSV -> AMF -> MediaFoundation -> CPU `libvpx` fallback.
pub fn detect_recording_encoder(ffmpeg: &Path) -> RecordingEncoder {
    static DETECTED: OnceLock<RecordingEncoder> = OnceLock::new();
    if !ffmpeg.is_file() {
        return RecordingEncoder::Libvpx;
    }
    *DETECTED.get_or_init(|| {
        let candidates = [
            RecordingEncoder::H264Nvenc,
            RecordingEncoder::H264Qsv,
            RecordingEncoder::H264Amf,
            RecordingEncoder::H264Mf,
        ];
        for cand in candidates {
            if probe_hardware_encoder(ffmpeg, cand) {
                log_info(&format!(
                    "[clip] selected recording encoder: {} ({})",
                    cand.name(),
                    cand.final_ext()
                ));
                return cand;
            }
        }
        log_info("[clip] selected recording encoder: libvpx (webm, cpu fallback)");
        RecordingEncoder::Libvpx
    })
}

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
#[cfg(windows)]
const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x0000_4000;

/// Creates an `ffmpeg.exe` `Command` with `CREATE_NO_WINDOW` on Windows so GUI release builds
/// never flash a black Command Prompt window when extracting thumbnails, PTS, or recording.
pub fn ffmpeg_command(ffmpeg: &Path) -> Command {
    #[allow(unused_mut)]
    let mut cmd = Command::new(ffmpeg);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

/// Same as `ffmpeg_command`, but spawns at `BELOW_NORMAL_PRIORITY_CLASS` on Windows so live
/// background video encoding never preempts WGC frame capture or the browser's `rVFC` loop.
pub fn ffmpeg_command_low_priority(ffmpeg: &Path) -> Command {
    #[allow(unused_mut)]
    let mut cmd = Command::new(ffmpeg);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS);
    }
    cmd
}

pub struct DecodedSignatures {
    pub pts: Vec<f64>,
    pub signatures: Vec<Vec<u8>>,
}

pub(super) fn wait_child_with_timeout(child: &mut Child, timeout: Duration) -> Result<std::process::ExitStatus, String> {
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Ok(status),
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!("ffmpeg timed out after {}s", timeout.as_secs()));
                }
                thread::sleep(Duration::from_millis(25));
            }
            Err(err) => return Err(format!("Failed waiting for ffmpeg: {err}")),
        }
    }
}

fn parse_pts_line(line: &str) -> Option<f64> {
    let pos = line.find("pts_time:")?;
    let rest = &line[pos + 9..];
    let token = rest.split_whitespace().next().unwrap_or("");
    token.parse::<f64>().ok().filter(|v| v.is_finite())
}

/// Computes a 32×32 BT.601 grayscale signature (`SIGNATURE_BYTES = 1024`) directly from a raw
/// top-down BGRA frame using 4×4 area subsampling per cell (~0.04ms/frame, zero H.264 decode).
pub fn compute_bgra_signature_32x32(bgra: &[u8], width: u32, height: u32) -> Vec<u8> {
    let w = width as usize;
    let h = height as usize;
    let mut out = vec![0u8; SIGNATURE_BYTES];
    if w == 0 || h == 0 || bgra.len() < w.saturating_mul(h).saturating_mul(4) {
        return out;
    }

    // Precompute 4 sample coordinates per cell along X and Y so inner loop does pure integer math.
    const SAMPLES: usize = 4;
    let mut xs = [[0usize; SAMPLES]; SIGNATURE_GRID];
    let mut ys = [[0usize; SAMPLES]; SIGNATURE_GRID];
    for c in 0..SIGNATURE_GRID {
        let x0 = (c * w) / SIGNATURE_GRID;
        let x1 = (((c + 1) * w) / SIGNATURE_GRID).max(x0 + 1).min(w);
        let cw = x1 - x0;
        for s in 0..SAMPLES {
            xs[c][s] = (x0 + ((2 * s + 1) * cw) / (2 * SAMPLES)).min(w - 1);
        }

        let y0 = (c * h) / SIGNATURE_GRID;
        let y1 = (((c + 1) * h) / SIGNATURE_GRID).max(y0 + 1).min(h);
        let ch = y1 - y0;
        for s in 0..SAMPLES {
            ys[c][s] = (y0 + ((2 * s + 1) * ch) / (2 * SAMPLES)).min(h - 1);
        }
    }

    for gy in 0..SIGNATURE_GRID {
        let row_out = gy * SIGNATURE_GRID;
        for gx in 0..SIGNATURE_GRID {
            let mut sum: u32 = 0;
            for &y in &ys[gy] {
                let row_off = y * w;
                for &x in &xs[gx] {
                    let off = (row_off + x) * 4;
                    let b = u32::from(bgra[off]);
                    let g = u32::from(bgra[off + 1]);
                    let r = u32::from(bgra[off + 2]);
                    sum += (77 * r + 150 * g + 29 * b + 128) >> 8;
                }
            }
            out[row_out + gx] = ((sum + 8) >> 4).min(255) as u8;
        }
    }
    out
}

fn parse_framecrc_timebase(line: &str) -> Option<(f64, f64)> {
    // Example: `#tb 0: 1/16000`
    let rest = line.strip_prefix("#tb 0:")?.trim();
    let (num_s, den_s) = rest.split_once('/')?;
    let num: f64 = num_s.trim().parse().ok()?;
    let den: f64 = den_s.trim().parse().ok()?;
    if num.is_finite() && den.is_finite() && num > 0.0 && den > 0.0 {
        Some((num, den))
    } else {
        None
    }
}

fn parse_framecrc_packet_pts(line: &str, tb_num: f64, tb_den: f64) -> Option<f64> {
    if line.is_empty() || line.starts_with('#') {
        return None;
    }
    let mut parts = line.split(',');
    let stream_idx = parts.next()?.trim();
    if stream_idx != "0" {
        return None;
    }
    let _dts = parts.next()?;
    let pts_tok = parts.next()?.trim();
    let pts_i: i64 = pts_tok.parse().ok()?;
    let sec = (pts_i as f64) * tb_num / tb_den;
    if sec.is_finite() {
        Some(sec)
    } else {
        None
    }
}

/// Fast zero-decode packet PTS extractor (`-map 0:v:0 -c copy -f framecrc -`, ~60ms for 12s 1080p).
/// Returns `None` if timebase is missing, any packet lacks a valid PTS, or the clip exceeds
/// `MAX_ANALYZED_FRAMES`, letting callers fall back seamlessly to full decode.
pub fn get_video_packet_pts(ffmpeg: &Path, video_path: &Path) -> Option<Vec<f64>> {
    if !ffmpeg.exists() || !video_path.is_file() {
        return None;
    }
    let mut child = ffmpeg_command(ffmpeg)
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-format_whitelist",
            "matroska,mov",
            "-protocol_whitelist",
            "file",
            "-i",
            &video_path.to_string_lossy(),
            "-map",
            "0:v:0",
            "-c:v",
            "copy",
            "-an",
            "-f",
            "framecrc",
            "-",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;

    let stdout_pipe = child.stdout.take()?;
    let aborted = Arc::new(AtomicBool::new(false));
    let aborted_reader = aborted.clone();
    let reader_handle = thread::spawn(move || -> Option<Vec<f64>> {
        let mut tb: Option<(f64, f64)> = None;
        let mut pts = Vec::new();
        let reader = BufReader::new(stdout_pipe);
        for line in reader.lines().map_while(Result::ok) {
            if line.starts_with("#tb 0:") {
                tb = parse_framecrc_timebase(&line);
                continue;
            }
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let (num, den) = tb?;
            let sec = parse_framecrc_packet_pts(&line, num, den)?;
            pts.push(sec);
            if pts.len() > MAX_ANALYZED_FRAMES {
                aborted_reader.store(true, Ordering::SeqCst);
                return None;
            }
        }
        if pts.is_empty() {
            return None;
        }
        // Sort ascending in case an imported clip contains B-frames (decode order != display order).
        if pts.windows(2).any(|w| w[1] < w[0]) {
            pts.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        }
        Some(pts)
    });

    let deadline = Instant::now() + FFPROBE_TIMEOUT;
    let mut ok_exit = false;
    loop {
        if aborted.load(Ordering::Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            break;
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                ok_exit = status.success();
                break;
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    break;
                }
                thread::sleep(Duration::from_millis(10));
            }
            Err(_) => {
                let _ = child.kill();
                break;
            }
        }
    }

    let parsed = reader_handle.join().ok().flatten();
    if ok_exit && !aborted.load(Ordering::Relaxed) {
        parsed
    } else {
        None
    }
}

/// Extracts per-frame PTS (seconds), trying zero-decode `get_video_packet_pts` first (~8x faster)
/// and falling back to full `-vf showinfo` decode if packet timestamps are unavailable.
pub fn get_video_frame_pts(ffmpeg: &Path, video_path: &Path) -> Vec<f64> {
    if !ffmpeg.exists() || !video_path.is_file() {
        return Vec::new();
    }
    if let Some(pts) = get_video_packet_pts(ffmpeg, video_path) {
        return pts;
    }
    let Ok(mut child) = ffmpeg_command(ffmpeg)
        .args([
            "-hide_banner",
            "-format_whitelist",
            "matroska,mov",
            "-protocol_whitelist",
            "file",
            "-i",
            &video_path.to_string_lossy(),
            "-vf",
            "showinfo",
            "-an",
            "-f",
            "null",
            "-",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
    else {
        return Vec::new();
    };

    let Some(stderr_pipe) = child.stderr.take() else {
        let _ = child.kill();
        return Vec::new();
    };
    let aborted = Arc::new(AtomicBool::new(false));
    let aborted_reader = aborted.clone();
    let reader_handle = thread::spawn(move || -> Vec<f64> {
        let mut pts = Vec::new();
        let reader = BufReader::new(stderr_pipe);
        for line in reader.lines() {
            let Ok(line) = line else {
                aborted_reader.store(true, Ordering::SeqCst);
                return Vec::new();
            };
            if let Some(v) = parse_pts_line(&line) {
                pts.push(v);
                if pts.len() > MAX_ANALYZED_FRAMES {
                    aborted_reader.store(true, Ordering::SeqCst);
                    return Vec::new();
                }
            }
        }
        pts
    });

    let deadline = Instant::now() + FFPROBE_TIMEOUT;
    let mut timed_out = false;
    loop {
        if aborted.load(Ordering::Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            break;
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                if !status.success() { aborted.store(true, Ordering::SeqCst); }
                break;
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    timed_out = true;
                    let _ = child.kill();
                    let _ = child.wait();
                    break;
                }
                thread::sleep(Duration::from_millis(20));
            }
            Err(_) => {
                aborted.store(true, Ordering::SeqCst);
                let _ = child.kill();
                let _ = child.wait();
                break;
            }
        }
    }

    let pts = reader_handle.join().unwrap_or_default();
    if timed_out || aborted.load(Ordering::Relaxed) {
        Vec::new()
    } else {
        pts
    }
}

/// Single-pass FFmpeg decode returning both per-frame PTS and 32x32 grayscale signatures.
pub fn get_frame_signatures(ffmpeg: &Path, video_path: &Path) -> Result<DecodedSignatures, String> {
    if !ffmpeg.exists() || !video_path.is_file() {
        return Err("ffmpeg or video file not found".to_string());
    }

    let mut child = ffmpeg_command(ffmpeg)
        .args([
            "-hide_banner",
            "-format_whitelist",
            "matroska,mov",
            "-protocol_whitelist",
            "file",
            "-i",
            &video_path.to_string_lossy(),
            "-an",
            "-fps_mode",
            "passthrough",
            "-vf",
            "scale=32:32:flags=area,format=gray,showinfo",
            "-f",
            "rawvideo",
            "pipe:1",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("Failed to spawn ffmpeg for signatures: {e}"))?;

    let stderr_pipe = child.stderr.take().ok_or("missing stderr pipe")?;
    let aborted = Arc::new(AtomicBool::new(false));
    let aborted_stderr = aborted.clone();
    let stderr_handle = thread::spawn(move || -> Vec<f64> {
        let mut pts = Vec::new();
        let reader = BufReader::new(stderr_pipe);
        for line in reader.lines().map_while(Result::ok) {
            if let Some(v) = parse_pts_line(&line) {
                pts.push(v);
                if pts.len() > MAX_ANALYZED_FRAMES {
                    aborted_stderr.store(true, Ordering::SeqCst);
                    return Vec::new();
                }
            }
        }
        pts
    });

    let max_bytes = MAX_ANALYZED_FRAMES * SIGNATURE_BYTES;
    let mut stdout_pipe = child.stdout.take().ok_or("missing stdout pipe")?;
    let aborted_stdout = aborted.clone();
    let stdout_handle = thread::spawn(move || -> Result<Vec<u8>, String> {
        let mut raw = Vec::new();
        let mut buf = [0u8; 64 * 1024];
        loop {
            if aborted_stdout.load(Ordering::Relaxed) {
                return Err("Video exceeded MAX_ANALYZED_FRAMES limit".to_string());
            }
            match stdout_pipe.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    if raw.len() + n > max_bytes {
                        aborted_stdout.store(true, Ordering::SeqCst);
                        return Err("Video exceeded MAX_ANALYZED_FRAMES limit".to_string());
                    }
                    raw.extend_from_slice(&buf[..n]);
                }
                Err(_) => break,
            }
        }
        Ok(raw)
    });

    let deadline = Instant::now() + FFMPEG_TIMEOUT;
    let status = loop {
        if aborted.load(Ordering::Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            return Err("Video exceeded MAX_ANALYZED_FRAMES limit".to_string());
        }
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err("ffmpeg signature decode timed out".to_string());
                }
                thread::sleep(Duration::from_millis(20));
            }
            Err(e) => return Err(format!("Failed waiting for ffmpeg signatures: {e}")),
        }
    };

    let raw = stdout_handle
        .join()
        .map_err(|_| "stdout reader panicked".to_string())??;
    let pts = stderr_handle.join().unwrap_or_default();
    if !status.success() {
        return Err(format!("ffmpeg signature decode failed: {status}"));
    }

    let frame_count = raw.len() / SIGNATURE_BYTES;
    if frame_count != pts.len() {
        return Err(format!(
            "Frame signature count ({frame_count}) did not match showinfo PTS count ({})",
            pts.len()
        ));
    }
    let mut signatures = Vec::with_capacity(frame_count);
    for i in 0..frame_count {
        let start = i * SIGNATURE_BYTES;
        signatures.push(raw[start..start + SIGNATURE_BYTES].to_vec());
    }

    Ok(DecodedSignatures { pts, signatures })
}

/// Remuxes recorded video with raw 32-bit float PCM audio into the final container
/// (`.mp4` with AAC 192k + `+faststart`, or `.webm` with Opus 192k). Zero video re-encoding (`-c:v copy`).
pub fn mux_video_and_pcm_audio(
    ffmpeg: &Path,
    video_in: &Path,
    audio_pcm: &Path,
    sample_rate: u32,
    channels: u16,
    out_path: &Path,
) -> Result<(), String> {
    let sr = sample_rate.to_string();
    let ch = channels.to_string();
    let is_mp4 = out_path
        .extension()
        .and_then(|s| s.to_str())
        .map(|s| s.eq_ignore_ascii_case("mp4"))
        .unwrap_or(false);
    let audio_codec = if is_mp4 { "aac" } else { "libopus" };

    let mut args = vec![
        "-hide_banner".to_string(),
        "-loglevel".to_string(),
        "error".to_string(),
        "-y".to_string(),
        "-i".to_string(),
        video_in.to_string_lossy().to_string(),
        "-f".to_string(),
        "f32le".to_string(),
        "-ar".to_string(),
        sr,
        "-ac".to_string(),
        ch,
        "-i".to_string(),
        audio_pcm.to_string_lossy().to_string(),
        "-map".to_string(),
        "0:v:0".to_string(),
        "-map".to_string(),
        "1:a:0".to_string(),
        "-c:v".to_string(),
        "copy".to_string(),
        // Pad trailing silence on audio before `-shortest` so video is always the limiting stream:
        // if WASAPI stops a few ms earlier than WGC's final frame, `-shortest` alone would drop
        // the last 1-2 video frames and break 1:1 signature/packet correspondence.
        "-af".to_string(),
        "apad".to_string(),
        "-c:a".to_string(),
        audio_codec.to_string(),
        "-b:a".to_string(),
        RECORDING_AUDIO_BITRATE.to_string(),
        "-shortest".to_string(),
    ];
    if is_mp4 {
        args.extend(["-movflags".to_string(), "+faststart".to_string()]);
    }
    args.push(out_path.to_string_lossy().to_string());

    let mut child = ffmpeg_command(ffmpeg)
        .args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("Failed to spawn ffmpeg mux: {e}"))?;

    let mut stderr_pipe = child.stderr.take();
    let stderr_handle = thread::spawn(move || {
        let mut s = String::new();
        if let Some(ref mut p) = stderr_pipe {
            let _ = p.read_to_string(&mut s);
        }
        s
    });

    let status = wait_child_with_timeout(&mut child, FFMPEG_TIMEOUT)?;
    let err_text = stderr_handle.join().unwrap_or_default();
    if !status.success() {
        return Err(format!("ffmpeg mux failed ({status}): {err_text}"));
    }
    Ok(())
}

/// Losslessly remuxes a video-only intermediate `.mkv` recording into a fast-start `.mp4`
/// (`-c:v copy -an -movflags +faststart`), preserving exact VFR 1ms PTS.
pub fn remux_video_to_mp4(ffmpeg: &Path, video_in: &Path, out_mp4: &Path) -> Result<(), String> {
    remux_video_only(ffmpeg, video_in, out_mp4)
}

// Streaming Matroska headers have no duration or seek index. Finalize even
// silent VP8 replays through a seekable WebM muxer, without re-encoding.
pub fn remux_video_only(ffmpeg: &Path, video_in: &Path, output: &Path) -> Result<(), String> {
    let mut command = ffmpeg_command(ffmpeg);
    command.args(["-hide_banner", "-loglevel", "error", "-y", "-i"])
        .arg(video_in).args(["-map", "0:v:0", "-c:v", "copy", "-an"]);
    if output.extension().is_some_and(|e| e == "mp4") {
        command.args(["-movflags", "+faststart"]);
    }
    let mut child = command.arg(output)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("Failed to spawn ffmpeg video remux: {e}"))?;

    let mut stderr_pipe = child.stderr.take();
    let stderr_handle = thread::spawn(move || {
        let mut s = String::new();
        if let Some(ref mut p) = stderr_pipe {
            let _ = p.read_to_string(&mut s);
        }
        s
    });

    let status = wait_child_with_timeout(&mut child, FFMPEG_TIMEOUT)?;
    let err_text = stderr_handle.join().unwrap_or_default();
    if !status.success() {
        return Err(format!("ffmpeg video remux failed ({status}): {err_text}"));
    }
    Ok(())
}

// ── Metadata probing, trimming, H.264 transcode & timeline strip ──

const TRIM_BITRATE_HEADROOM: f64 = 1.15;
const TRIM_FALLBACK_BITRATE: u32 = 8_000_000;
const TRIM_MIN_BITRATE: u32 = 4_000_000;
const TRIM_MAX_BITRATE: u32 = 32_000_000;
const TRIM_KEYFRAME_INTERVAL_FRAMES: &str = "10";

const H264_ENCODER: &str = "libopenh264";
const H264_BITS_PER_PIXEL: f64 = 0.16;
const H264_MIN_BITRATE: u32 = 4_000_000;
const H264_MAX_BITRATE: u32 = 40_000_000;
const H264_FALLBACK_BITRATE: u32 = 16_000_000;

#[derive(Debug, Clone, Default)]
pub struct VideoMeta {
    pub duration: Option<f64>,
    pub fps: Option<f64>,
    pub codec: Option<String>,
}

fn parse_hms_seconds(s: &str) -> Option<f64> {
    let mut parts = s.split(':');
    let h: f64 = parts.next()?.parse().ok()?;
    let m: f64 = parts.next()?.parse().ok()?;
    let sec: f64 = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    let total = h * 3600.0 + m * 60.0 + sec;
    if total.is_finite() && total > 0.0 {
        Some(total)
    } else {
        None
    }
}

/// Parses ffmpeg stderr probe output matching `app/src/main/video/ffmpeg.ts` (`getVideoMeta`).
/// Never falls back to `tbr`.
pub fn parse_video_meta_stderr(stderr: &str) -> VideoMeta {
    let mut duration = None;
    let mut fps = None;
    let mut codec = None;

    for line in stderr.lines() {
        if duration.is_none() {
            if let Some(pos) = line.find("Duration:") {
                let rest = line[pos + 9..].trim_start();
                let token = rest.split([',', ' ']).next().unwrap_or("");
                duration = parse_hms_seconds(token);
            }
        }
        if codec.is_none() && line.contains("Stream #") && line.contains(": Video:") {
            if let Some(vpos) = line.find(": Video:") {
                let after = line[vpos + 8..].trim_start();
                let c: String = after
                    .chars()
                    .take_while(|ch| ch.is_ascii_alphanumeric() || *ch == '_')
                    .collect();
                if !c.is_empty() {
                    codec = Some(c.to_ascii_lowercase());
                }
                for seg in after.split(',') {
                    let s = seg.trim();
                    if let Some(num_str) = s.strip_suffix("fps").map(str::trim) {
                        if let Ok(v) = num_str.parse::<f64>() {
                            if v.is_finite() && v > 0.0 {
                                fps = Some(v);
                                break;
                            }
                        }
                    }
                }
            }
        }
    }

    VideoMeta {
        duration,
        fps,
        codec,
    }
}

/// Probes duration, fps, and video codec without decoding frames (matching `ffmpeg.ts:298-330`).
pub fn get_video_meta(ffmpeg: &Path, input_path: &Path) -> Result<VideoMeta, String> {
    if !ffmpeg.exists() || !input_path.is_file() {
        return Err("ffmpeg or input video not found".to_string());
    }
    let mut child = ffmpeg_command(ffmpeg)
        .args([
            "-hide_banner",
            "-format_whitelist",
            "matroska,mov",
            "-protocol_whitelist",
            "file",
            "-i",
            &input_path.to_string_lossy(),
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("Failed to spawn ffmpeg probe: {e}"))?;

    let mut stderr_pipe = child.stderr.take();
    let stderr_handle = thread::spawn(move || {
        let mut s = String::new();
        if let Some(ref mut p) = stderr_pipe {
            let _ = p.read_to_string(&mut s);
        }
        s
    });

    let _ = wait_child_with_timeout(&mut child, FFPROBE_TIMEOUT)?;
    let stderr = stderr_handle.join().unwrap_or_default();
    let mut meta = parse_video_meta_stderr(&stderr);
    // Legacy silent replays were copied straight from the streaming muxer.
    if meta.duration.is_none() && input_path.extension().is_some_and(|e| e.eq_ignore_ascii_case("webm")) {
        if let Some(pts) = get_video_packet_pts(ffmpeg, input_path) {
            if pts.len() >= 2 {
                let last = pts[pts.len() - 1];
                let step = (last - pts[pts.len() - 2]).clamp(0.001, 0.25);
                meta.duration = Some(last + step);
            }
        }
    }
    Ok(meta)
}

pub fn get_video_duration(ffmpeg: &Path, input_path: &Path) -> Option<f64> {
    get_video_meta(ffmpeg, input_path).ok().and_then(|m| m.duration)
}

/// Computes VP9 trim bitrate from source effective bitrate + 15% headroom (`ffmpeg.ts:366-371`).
pub fn trim_bitrate(file_bytes: Option<u64>, duration_sec: Option<f64>) -> u32 {
    let (Some(bytes), Some(dur)) = (file_bytes, duration_sec) else {
        return TRIM_FALLBACK_BITRATE;
    };
    if bytes == 0 || !(dur > 0.0 && dur.is_finite()) {
        return TRIM_FALLBACK_BITRATE;
    }
    let effective = ((bytes as f64) * 8.0) / dur;
    let raw = (effective * TRIM_BITRATE_HEADROOM).round();
    raw.clamp(TRIM_MIN_BITRATE as f64, TRIM_MAX_BITRATE as f64) as u32
}

fn parse_progress_time_sec(line: &str) -> Option<f64> {
    let pos = line.find("time=")?;
    if pos > 0 {
        let prev = line.as_bytes()[pos - 1];
        if prev.is_ascii_alphanumeric() || prev == b'_' {
            return None;
        }
    }
    let rest = &line[pos + 5..];
    let token = rest.split_whitespace().next().unwrap_or("");
    let mut parts = token.split(':');
    let h: f64 = parts.next()?.parse().ok()?;
    let m: f64 = parts.next()?.parse().ok()?;
    let s: f64 = parts.next()?.parse().ok()?;
    let total = h * 3600.0 + m * 60.0 + s;
    if total.is_finite() && total >= 0.0 {
        Some(total)
    } else {
        None
    }
}

/// Trims a video to `[in_sec, out_sec]`.
/// - When stripping audio from the whole clip with matching container extension (`.mp4` or `.webm`),
///   performs an instant lossless video stream copy (`-c:v copy -an`).
/// - When `out_path` is `.mp4`, encodes with the detected GPU H.264 encoder (Constant QP, VFR
///   passthrough, `-g 10`, `-bf 0`, AAC 192k, `+faststart`), falling back to `libopenh264` if no
///   GPU encoder is available.
/// - When `out_path` is `.webm`, encodes with `libvpx-vp9` + `libopus` (matching Electron `trimWebm`).
pub fn trim_webm<F>(
    ffmpeg: &Path,
    input_path: &Path,
    out_path: &Path,
    in_sec: f64,
    out_sec: f64,
    remove_audio: bool,
    copy_video: bool,
    mut on_progress: F,
) -> Result<(), String>
where
    F: FnMut(f64) + Send + 'static,
{
    let src_bytes = std::fs::metadata(input_path).ok().map(|m| m.len());
    let src_duration = get_video_duration(ffmpeg, input_path);
    let out_is_mp4 = out_path
        .extension()
        .and_then(|s| s.to_str())
        .map(|s| s.eq_ignore_ascii_case("mp4"))
        .unwrap_or(false);

    let same_container = input_path
        .extension()
        .and_then(|s| s.to_str())
        .zip(out_path.extension().and_then(|s| s.to_str()))
        .map(|(a, b)| a.eq_ignore_ascii_case(b))
        .unwrap_or(false);
    if remove_audio && copy_video && same_container {
        let mut copy_args = vec![
            "-hide_banner".to_string(),
            "-y".to_string(),
            "-format_whitelist".to_string(),
            "matroska,mov".to_string(),
            "-protocol_whitelist".to_string(),
            "file".to_string(),
            "-i".to_string(),
            input_path.to_string_lossy().to_string(),
            "-map".to_string(),
            "0:v".to_string(),
            "-c:v".to_string(),
            "copy".to_string(),
            "-an".to_string(),
        ];
        if out_is_mp4 {
            copy_args.extend(["-movflags".to_string(), "+faststart".to_string()]);
        }
        copy_args.push(out_path.to_string_lossy().to_string());

        let mut child = ffmpeg_command(ffmpeg)
            .args(&copy_args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("Failed to spawn ffmpeg stream-copy trim: {e}"))?;

        let mut stderr_pipe = child.stderr.take();
        let stderr_handle = thread::spawn(move || {
            let mut s = String::new();
            if let Some(ref mut p) = stderr_pipe {
                let _ = p.read_to_string(&mut s);
            }
            s
        });
        let status = wait_child_with_timeout(&mut child, FFMPEG_TIMEOUT)?;
        let err_text = stderr_handle.join().unwrap_or_default();
        if !status.success() {
            let tail: String = err_text.chars().rev().take(1000).collect::<String>().chars().rev().collect();
            return Err(format!("ffmpeg exited ({status}): {tail}"));
        }
        on_progress(1.0);
        return Ok(());
    }

    let video_bitrate = trim_bitrate(src_bytes, src_duration);
    let pre_seek = (in_sec - 2.0).max(0.0);
    let mut args: Vec<String> = vec!["-hide_banner".to_string(), "-y".to_string()];
    if pre_seek > 0.0 {
        args.push("-ss".to_string());
        args.push(pre_seek.to_string());
    }
    args.extend([
        "-format_whitelist".to_string(),
        "matroska,mov".to_string(),
        "-protocol_whitelist".to_string(),
        "file".to_string(),
        "-i".to_string(),
        input_path.to_string_lossy().to_string(),
        "-ss".to_string(),
        (in_sec - pre_seek).to_string(),
        "-to".to_string(),
        (out_sec - pre_seek).to_string(),
    ]);

    if out_is_mp4 {
        let encoder = detect_recording_encoder(ffmpeg);
        args.extend([
            "-fps_mode".to_string(),
            "passthrough".to_string(),
            "-enc_time_base".to_string(),
            "1/1000".to_string(),
        ]);
        match encoder {
            RecordingEncoder::H264Nvenc => args.extend([
                "-vf".to_string(),
                "pad=ceil(iw/2)*2:ceil(ih/2)*2,format=nv12".to_string(),
                "-c:v".to_string(),
                "h264_nvenc".to_string(),
                "-profile:v".to_string(),
                "high".to_string(),
                "-preset".to_string(),
                "p4".to_string(),
                "-tune".to_string(),
                "hq".to_string(),
                "-rc".to_string(),
                "constqp".to_string(),
                "-qp".to_string(),
                GPU_NVENC_QP.to_string(),
                "-g".to_string(),
                TRIM_KEYFRAME_INTERVAL_FRAMES.to_string(),
                "-bf".to_string(),
                "0".to_string(),
            ]),
            RecordingEncoder::H264Qsv => args.extend([
                "-vf".to_string(),
                "pad=ceil(iw/2)*2:ceil(ih/2)*2,format=nv12".to_string(),
                "-c:v".to_string(),
                "h264_qsv".to_string(),
                "-profile:v".to_string(),
                "high".to_string(),
                "-preset".to_string(),
                "veryfast".to_string(),
                "-global_quality".to_string(),
                GPU_QSV_QUALITY.to_string(),
                "-g".to_string(),
                TRIM_KEYFRAME_INTERVAL_FRAMES.to_string(),
                "-bf".to_string(),
                "0".to_string(),
            ]),
            RecordingEncoder::H264Amf => args.extend([
                "-vf".to_string(),
                "pad=ceil(iw/2)*2:ceil(ih/2)*2,format=nv12".to_string(),
                "-c:v".to_string(),
                "h264_amf".to_string(),
                "-profile:v".to_string(),
                "high".to_string(),
                "-quality".to_string(),
                "balanced".to_string(),
                "-rc".to_string(),
                "cqp".to_string(),
                "-qp_i".to_string(),
                GPU_AMF_QP.to_string(),
                "-qp_p".to_string(),
                GPU_AMF_QP.to_string(),
                "-g".to_string(),
                TRIM_KEYFRAME_INTERVAL_FRAMES.to_string(),
                "-bf".to_string(),
                "0".to_string(),
            ]),
            RecordingEncoder::H264Mf => args.extend([
                "-vf".to_string(),
                "pad=ceil(iw/2)*2:ceil(ih/2)*2,format=nv12".to_string(),
                "-c:v".to_string(),
                "h264_mf".to_string(),
                "-rate_control".to_string(),
                "quality".to_string(),
                "-quality".to_string(),
                GPU_MF_QUALITY.to_string(),
                "-g".to_string(),
                TRIM_KEYFRAME_INTERVAL_FRAMES.to_string(),
                "-bf".to_string(),
                "0".to_string(),
            ]),
            RecordingEncoder::Libvpx => args.extend([
                "-vf".to_string(),
                "pad=ceil(iw/2)*2:ceil(ih/2)*2".to_string(),
                "-c:v".to_string(),
                H264_ENCODER.to_string(),
                "-b:v".to_string(),
                video_bitrate.to_string(),
                "-g".to_string(),
                TRIM_KEYFRAME_INTERVAL_FRAMES.to_string(),
                "-pix_fmt".to_string(),
                "yuv420p".to_string(),
            ]),
        }
        if remove_audio {
            args.push("-an".to_string());
        } else {
            args.extend([
                "-c:a".to_string(),
                "aac".to_string(),
                "-b:a".to_string(),
                RECORDING_AUDIO_BITRATE.to_string(),
            ]);
        }
        args.extend([
            "-movflags".to_string(),
            "+faststart".to_string(),
            "-avoid_negative_ts".to_string(),
            "make_zero".to_string(),
            out_path.to_string_lossy().to_string(),
        ]);
    } else {
        args.extend([
            "-c:v".to_string(),
            "libvpx-vp9".to_string(),
            "-b:v".to_string(),
            video_bitrate.to_string(),
            "-g".to_string(),
            TRIM_KEYFRAME_INTERVAL_FRAMES.to_string(),
            "-row-mt".to_string(),
            "1".to_string(),
            "-deadline".to_string(),
            "good".to_string(),
            "-cpu-used".to_string(),
            "2".to_string(),
        ]);
        if remove_audio {
            args.push("-an".to_string());
        } else {
            args.extend([
                "-c:a".to_string(),
                "libopus".to_string(),
                "-b:a".to_string(),
                RECORDING_AUDIO_BITRATE.to_string(),
            ]);
        }
        args.extend([
            "-avoid_negative_ts".to_string(),
            "make_zero".to_string(),
            out_path.to_string_lossy().to_string(),
        ]);
    }

    let mut child = ffmpeg_command(ffmpeg)
        .args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("Failed to spawn ffmpeg trim: {e}"))?;

    let stderr_pipe = child.stderr.take();
    let total = (out_sec - in_sec).max(0.0);
    let stderr_handle = thread::spawn(move || -> String {
        let mut tail = String::new();
        let Some(mut pipe) = stderr_pipe else {
            return tail;
        };
        let mut buf = [0u8; 4096];
        let mut line_buf = String::new();
        while let Ok(n) = pipe.read(&mut buf) {
            if n == 0 {
                break;
            }
            let chunk = String::from_utf8_lossy(&buf[..n]);
            for ch in chunk.chars() {
                if ch == '\r' || ch == '\n' {
                    if !line_buf.is_empty() {
                        if total > 0.0 {
                            if let Some(sec) = parse_progress_time_sec(&line_buf) {
                                on_progress((sec / total).clamp(0.0, 1.0));
                            }
                        }
                        if tail.len() > 4000 {
                            let trim_at = tail.len() - 2000;
                            let split = tail.ceil_char_boundary(trim_at);
                            tail.drain(..split);
                        }
                        tail.push_str(&line_buf);
                        tail.push('\n');
                        line_buf.clear();
                    }
                } else {
                    line_buf.push(ch);
                }
            }
        }
        tail
    });

    let status = wait_child_with_timeout(&mut child, FFMPEG_TIMEOUT)?;
    let err_text = stderr_handle.join().unwrap_or_default();
    if !status.success() {
        let tail: String = err_text
            .chars()
            .rev()
            .take(1000)
            .collect::<String>()
            .chars()
            .rev()
            .collect();
        return Err(format!("ffmpeg exited ({status}): {tail}"));
    }
    Ok(())
}

/// Computes H.264 export bitrate matching `app/src/main/video/ffmpeg.ts` (`h264Bitrate`).
pub fn h264_bitrate(width: Option<i32>, height: Option<i32>, fps: Option<f64>) -> u32 {
    let (Some(w), Some(h)) = (width, height) else {
        return H264_FALLBACK_BITRATE;
    };
    if w <= 0 || h <= 0 {
        return H264_FALLBACK_BITRATE;
    }
    let rate = match fps {
        Some(f) if f.is_finite() && f > 0.0 => f.min(120.0),
        _ => 60.0,
    };
    let raw = ((w as f64) * (h as f64) * rate * H264_BITS_PER_PIXEL).round();
    raw.clamp(H264_MIN_BITRATE as f64, H264_MAX_BITRATE as f64) as u32
}

/// Builds `libopenh264` MP4 transcode arguments preserving VFR frame count & exact demux timebase
/// (`-fps_mode passthrough -enc_time_base demux`) matching `app/src/main/video/ffmpeg.ts` (`h264Args`).
pub fn h264_args(
    input_path: &Path,
    out_path: &Path,
    width: Option<i32>,
    height: Option<i32>,
    fps: Option<f64>,
) -> Vec<String> {
    vec![
        "-hide_banner".to_string(),
        "-y".to_string(),
        "-format_whitelist".to_string(),
        "matroska,mov".to_string(),
        "-protocol_whitelist".to_string(),
        "file".to_string(),
        "-i".to_string(),
        input_path.to_string_lossy().to_string(),
        "-fps_mode".to_string(),
        "passthrough".to_string(),
        "-enc_time_base".to_string(),
        "demux".to_string(),
        "-vf".to_string(),
        "pad=ceil(iw/2)*2:ceil(ih/2)*2".to_string(),
        "-c:v".to_string(),
        H264_ENCODER.to_string(),
        "-b:v".to_string(),
        h264_bitrate(width, height, fps).to_string(),
        "-pix_fmt".to_string(),
        "yuv420p".to_string(),
        "-c:a".to_string(),
        "aac".to_string(),
        "-b:a".to_string(),
        RECORDING_AUDIO_BITRATE.to_string(),
        "-movflags".to_string(),
        "+faststart".to_string(),
        out_path.to_string_lossy().to_string(),
    ]
}

/// Transcodes a video clip to H.264/MP4 (`libopenh264`), polling `canceled` every 250ms.
pub fn transcode_to_h264(
    ffmpeg: &Path,
    input_path: &Path,
    out_path: &Path,
    width: Option<i32>,
    height: Option<i32>,
    fps: Option<f64>,
    canceled: Option<&AtomicBool>,
) -> Result<(), String> {
    if let Some(parent) = out_path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let args = h264_args(input_path, out_path, width, height, fps);
    let mut child = ffmpeg_command(ffmpeg)
        .args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("Failed to spawn ffmpeg h264 transcode: {e}"))?;

    let mut stderr_pipe = child.stderr.take();
    let stderr_handle = thread::spawn(move || {
        let mut s = String::new();
        if let Some(ref mut p) = stderr_pipe {
            let _ = p.read_to_string(&mut s);
        }
        s
    });

    let deadline = Instant::now() + FFMPEG_TIMEOUT;
    let status = loop {
        if let Some(flag) = canceled {
            if flag.load(Ordering::Relaxed) {
                let _ = child.kill();
                let _ = child.wait();
                let _ = stderr_handle.join();
                return Err("ffmpeg canceled".to_string());
            }
        }
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = stderr_handle.join();
                    return Err("ffmpeg timeout".to_string());
                }
                thread::sleep(Duration::from_millis(50));
            }
            Err(err) => return Err(format!("Failed waiting for ffmpeg: {err}")),
        }
    };

    let err_text = stderr_handle.join().unwrap_or_default();
    if !status.success() {
        return Err(format!("ffmpeg h264 failed ({status}): {err_text}"));
    }
    Ok(())
}

/// Generates a horizontal JPEG thumbnail strip (`count` tiles × 40px tall) for the VideoTrimmer
/// timeline bar, matching `app/src/main/video/ffmpeg.ts` (`getTimelineStrip`).
pub fn get_timeline_strip(
    ffmpeg: &Path,
    input_path: &Path,
    duration: f64,
    count: u32,
) -> Result<Vec<u8>, String> {
    if !ffmpeg.exists() || !input_path.is_file() {
        return Err("ffmpeg or input video not found".to_string());
    }
    let tmp_path = std::env::temp_dir().join(format!("shiori_tl_{}.jpg", uuid::Uuid::new_v4()));
    let fps_rate = ((count as f64) / duration.max(0.1)).max(0.01);
    let vf = format!(
        "tpad=stop_mode=clone:stop_duration={duration},fps={fps_rate},scale=-1:40,tile={count}x1"
    );

    let res = (|| -> Result<Vec<u8>, String> {
        let mut child = ffmpeg_command(ffmpeg)
            .args([
                "-hide_banner",
                "-y",
                "-format_whitelist",
                "matroska,mov",
                "-protocol_whitelist",
                "file",
                "-i",
                &input_path.to_string_lossy(),
                "-vf",
                &vf,
                "-frames:v",
                "1",
                "-q:v",
                "8",
                &tmp_path.to_string_lossy(),
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("Failed to spawn ffmpeg timeline strip: {e}"))?;

        let mut stderr_pipe = child.stderr.take();
        let stderr_handle = thread::spawn(move || {
            let mut s = String::new();
            if let Some(ref mut p) = stderr_pipe {
                let _ = p.read_to_string(&mut s);
            }
            s
        });

        let status = wait_child_with_timeout(&mut child, FFMPEG_TIMEOUT)?;
        let err_text = stderr_handle.join().unwrap_or_default();
        if !status.success() {
            return Err(format!("ffmpeg timeline strip failed ({status}): {err_text}"));
        }
        std::fs::read(&tmp_path).map_err(|e| format!("Failed reading timeline strip: {e}"))
    })();

    let _ = std::fs::remove_file(&tmp_path);
    res
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_video_meta_without_falling_back_to_tbr() {
        let sample = "  Duration: 00:00:12.50, start: 0.000000, bitrate: 8000 kb/s\n\
                      Stream #0:0(eng): Video: h264 (High), yuv420p, 1920x1080, 23.98 fps, 23.98 tbr\n";
        let m = parse_video_meta_stderr(sample);
        assert_eq!(m.duration, Some(12.5));
        assert_eq!(m.fps, Some(23.98));
        assert_eq!(m.codec.as_deref(), Some("h264"));

        let no_fps = "  Duration: 00:01:05.00, start: 0.0\n\
                      Stream #0:0: Video: vp9, yuv420p, 1280x720, 1k tbr\n";
        let m2 = parse_video_meta_stderr(no_fps);
        assert_eq!(m2.duration, Some(65.0));
        assert_eq!(m2.fps, None);
        assert_eq!(m2.codec.as_deref(), Some("vp9"));
    }

    #[test]
    fn bitrate_and_h264_args_preserve_vfr_timebase_and_even_padding() {
        assert_eq!(trim_bitrate(None, None), 8_000_000);
        assert_eq!(trim_bitrate(Some(1_000_000), Some(10.0)), 4_000_000); // clamped min
        assert_eq!(trim_bitrate(Some(50_000_000), Some(5.0)), 32_000_000); // clamped max

        assert_eq!(h264_bitrate(None, None, None), 16_000_000);
        assert_eq!(h264_bitrate(Some(1920), Some(1080), Some(60.0)), 19_906_560);

        let args = h264_args(Path::new("in.webm"), Path::new("out.mp4"), Some(1920), Some(1080), Some(60.0));
        assert!(args.windows(2).any(|w| w == ["-fps_mode", "passthrough"]));
        assert!(args.windows(2).any(|w| w == ["-enc_time_base", "demux"]));
        assert!(args.windows(2).any(|w| w == ["-vf", "pad=ceil(iw/2)*2:ceil(ih/2)*2"]));
        assert!(args.windows(2).any(|w| w == ["-c:v", "libopenh264"]));
    }

    #[test]
    fn real_bundled_ffmpeg_end_to_end_smoke_test() {
        let ffmpeg = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../app/resources/ffmpeg.exe");
        if !ffmpeg.is_file() {
            // Skip cleanly only on environments without the bundled Windows binary
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let src_webm = tmp.path().join("src.webm");

        // 1. Synthesize a real 1.5s 24fps VP9+Opus clip with odd dimensions (321x181 -> tests H.264 even pad too)
        let status = ffmpeg_command(&ffmpeg)
            .args([
                "-hide_banner",
                "-y",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=321x181:rate=24:duration=1.5",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:duration=1.5",
                "-pix_fmt",
                "yuv420p",
                "-c:v",
                "libvpx-vp9",
                "-deadline",
                "realtime",
                "-cpu-used",
                "8",
                "-g",
                "10",
                "-b:v",
                "2000000",
                "-c:a",
                "libopus",
                "-b:a",
                "192k",
                &src_webm.to_string_lossy(),
            ])
            .status()
            .expect("spawn ffmpeg synth");
        assert!(status.success(), "failed to generate synthetic VP9 webm");

        // 2. get_video_meta
        let meta = get_video_meta(&ffmpeg, &src_webm).expect("get_video_meta");
        assert_eq!(meta.codec.as_deref(), Some("vp9"));
        let dur = meta.duration.expect("duration present");
        assert!((dur - 1.5).abs() < 0.25, "unexpected duration {dur}");
        assert!(meta.fps.unwrap_or(0.0) > 20.0);

        // 3. get_video_frame_pts & get_frame_signatures
        let pts = get_video_frame_pts(&ffmpeg, &src_webm);
        assert!(pts.len() >= 30, "expected ~36 frames, got {}", pts.len());
        let sigs = get_frame_signatures(&ffmpeg, &src_webm).expect("get_frame_signatures");
        assert_eq!(sigs.pts.len(), pts.len());
        assert_eq!(sigs.signatures.len(), pts.len());
        assert!(sigs.signatures.iter().all(|s| s.len() == SIGNATURE_BYTES));

        // 4. get_timeline_strip (valid JPEG header)
        let strip = get_timeline_strip(&ffmpeg, &src_webm, dur, 6).expect("get_timeline_strip");
        assert!(strip.len() > 200);
        assert_eq!(&strip[0..3], &[0xFF, 0xD8, 0xFF]);

        // 5. trim_webm re-encode path + progress callback
        let trimmed = tmp.path().join("trimmed.webm");
        let progress_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let pc = progress_calls.clone();
        trim_webm(&ffmpeg, &src_webm, &trimmed, 0.25, 1.05, false, false, move |r| {
            assert!((0.0..=1.0).contains(&r));
            pc.fetch_add(1, Ordering::Relaxed);
        })
        .expect("trim_webm re-encode");
        assert!(trimmed.is_file());
        assert!(progress_calls.load(Ordering::Relaxed) >= 1);
        let trimmed_meta = get_video_meta(&ffmpeg, &trimmed).expect("trimmed meta");
        assert_eq!(trimmed_meta.codec.as_deref(), Some("vp9"));
        assert!((trimmed_meta.duration.unwrap_or(0.0) - 0.8).abs() < 0.25);

        // 6. trim_webm whole-clip audio-strip lossless stream-copy path
        let muted = tmp.path().join("muted.webm");
        trim_webm(&ffmpeg, &src_webm, &muted, 0.0, dur, true, true, |_| {})
            .expect("trim_webm whole-clip mute copy");
        assert!(muted.is_file());
        let muted_pts = get_video_frame_pts(&ffmpeg, &muted);
        assert_eq!(muted_pts.len(), pts.len());

        // 7. transcode_to_h264 (libopenh264, odd 321x181 padded to even, exact VFR frame count preserved!)
        let mp4 = tmp.path().join("exported.mp4");
        transcode_to_h264(&ffmpeg, &src_webm, &mp4, Some(321), Some(181), meta.fps, None)
            .expect("transcode_to_h264");
        assert!(mp4.is_file());
        let mp4_meta = get_video_meta(&ffmpeg, &mp4).expect("mp4 meta");
        assert_eq!(mp4_meta.codec.as_deref(), Some("h264"));
        let mp4_pts = get_video_frame_pts(&ffmpeg, &mp4);
        assert_eq!(
            mp4_pts.len(),
            pts.len(),
            "H.264 export must preserve exact VFR frame count (no duplicated/dropped frames)"
        );

        // 8. remux_video_to_mp4 preserves exact frame count
        let remuxed = tmp.path().join("remuxed.mp4");
        remux_video_to_mp4(&ffmpeg, &mp4, &remuxed).expect("remux_video_to_mp4");
        let remux_pts = get_video_frame_pts(&ffmpeg, &remuxed);
        assert_eq!(remux_pts.len(), mp4_pts.len());

        // 9. Zero-decode get_video_packet_pts matches full decoded get_frame_signatures PTS
        let pkt_pts = get_video_packet_pts(&ffmpeg, &remuxed).expect("packet pts");
        let dec = get_frame_signatures(&ffmpeg, &remuxed).expect("decoded sigs");
        assert_eq!(pkt_pts.len(), dec.pts.len());
        for (a, b) in pkt_pts.iter().zip(dec.pts.iter()) {
            assert!((a - b).abs() < 0.002, "packet pts {a} != decoded pts {b}");
        }

        // 10. compute_bgra_signature_32x32 produces exact 1024-byte BT.601 grayscale grid
        let mut bgra = vec![0u8; 64 * 64 * 4];
        for px in bgra.chunks_exact_mut(4) {
            px[0] = 0;   // B
            px[1] = 200; // G
            px[2] = 100; // R -> 0.299*100 + 0.587*200 = 147.3
            px[3] = 255;
        }
        let sig = compute_bgra_signature_32x32(&bgra, 64, 64);
        assert_eq!(sig.len(), SIGNATURE_BYTES);
        assert!((sig[0] as i32 - 147).abs() <= 1, "sig[0]={}", sig[0]);
        // 11. mux_video_and_pcm_audio preserves 100% of video packets whether PCM is shorter or longer
        let short_pcm = tmp.path().join("short.pcm");
        // 1.0s of 48kHz stereo f32 silence (< 1.5s video)
        std::fs::write(&short_pcm, vec![0u8; 48_000 * 2 * 4]).expect("write short pcm");
        let muxed_short = tmp.path().join("muxed_short.mp4");
        mux_video_and_pcm_audio(&ffmpeg, &remuxed, &short_pcm, 48_000, 2, &muxed_short)
            .expect("mux with shorter audio");
        let muxed_short_pts = get_video_packet_pts(&ffmpeg, &muxed_short).expect("short mux pts");
        assert_eq!(
            muxed_short_pts.len(),
            pkt_pts.len(),
            "shorter audio must never truncate trailing video frames"
        );
        let muxed_short_meta = get_video_meta(&ffmpeg, &muxed_short).expect("short mux meta");
        assert!((muxed_short_meta.duration.unwrap_or(0.0) - dur).abs() < 0.25);

        let long_pcm = tmp.path().join("long.pcm");
        // 2.5s of 48kHz stereo f32 silence (> 1.5s video)
        std::fs::write(&long_pcm, vec![0u8; 48_000 * 5 * 4]).expect("write long pcm");
        let muxed_long = tmp.path().join("muxed_long.mp4");
        mux_video_and_pcm_audio(&ffmpeg, &remuxed, &long_pcm, 48_000, 2, &muxed_long)
            .expect("mux with longer audio");
        let muxed_long_pts = get_video_packet_pts(&ffmpeg, &muxed_long).expect("long mux pts");
        assert_eq!(
            muxed_long_pts.len(),
            pkt_pts.len(),
            "longer audio must preserve all video frames"
        );
        let muxed_long_meta = get_video_meta(&ffmpeg, &muxed_long).expect("long mux meta");
        assert!(
            muxed_long_meta.duration.unwrap_or(9.9) < dur + 0.35,
            "longer audio must be trimmed to video duration, got {:?}",
            muxed_long_meta.duration
        );

        // 12. MP4 trim (GPU H.264 if available, else libopenh264) + whole-clip lossless mute copy
        let trimmed_mp4 = tmp.path().join("trimmed_gpu.mp4");
        trim_webm(&ffmpeg, &muxed_short, &trimmed_mp4, 0.25, 1.05, false, false, |_| {})
            .expect("trim mp4");
        let trimmed_mp4_meta = get_video_meta(&ffmpeg, &trimmed_mp4).expect("trimmed mp4 meta");
        assert_eq!(trimmed_mp4_meta.codec.as_deref(), Some("h264"));
        assert!((trimmed_mp4_meta.duration.unwrap_or(0.0) - 0.8).abs() < 0.25);
        let trimmed_mp4_pts = get_video_packet_pts(&ffmpeg, &trimmed_mp4).expect("trimmed mp4 pts");
        assert!(
            (17..=22).contains(&trimmed_mp4_pts.len()),
            "expected ~19 frames for 0.8s @ 24fps, got {}",
            trimmed_mp4_pts.len()
        );

        let muted_mp4 = tmp.path().join("muted_copy.mp4");
        let muxed_dur = muxed_short_meta.duration.unwrap_or(dur);
        trim_webm(&ffmpeg, &muxed_short, &muted_mp4, 0.0, muxed_dur, true, true, |_| {})
            .expect("whole-clip mp4 mute copy");
        let muted_mp4_pts = get_video_packet_pts(&ffmpeg, &muted_mp4).expect("muted mp4 pts");
        assert_eq!(muted_mp4_pts.len(), muxed_short_pts.len());
    }

    #[test]
    fn recording_encoder_args_preserve_vfr_pts_and_keyframe_interval() {
        for enc in [
            RecordingEncoder::H264Nvenc,
            RecordingEncoder::H264Qsv,
            RecordingEncoder::H264Amf,
            RecordingEncoder::H264Mf,
            RecordingEncoder::Libvpx,
        ] {
            let out = Path::new("out.mkv");
            let args = build_recording_ffmpeg_args(enc, out, 12_000_000, 4, "10", None);
            assert!(args.windows(2).any(|w| w == ["-fps_mode", "passthrough"]));
            assert!(args.windows(2).any(|w| w == ["-enc_time_base", "1/1000"]));
            assert!(args.windows(2).any(|w| w == ["-g", "10"]));
            assert!(args.windows(2).any(|w| w == ["-c:v", enc.name()]));
            if enc.is_mp4() {
                assert!(args.windows(2).any(|w| w == ["-bf", "0"]));
                assert!(args.windows(2).any(|w| w == ["-vf", GPU_BT709_VF]));
                assert_eq!(enc.temp_ext(), "mkv");
                assert_eq!(enc.final_ext(), "mp4");
            } else {
                assert!(args.windows(2).any(|w| w == ["-pix_fmt", "yuv420p"]));
                assert_eq!(enc.temp_ext(), "webm");
                assert_eq!(enc.final_ext(), "webm");
            }

            let scaled = build_recording_ffmpeg_args(enc, out, 12_000_000, 4, "10", Some((1280, 720)));
            if enc.is_mp4() {
                assert!(scaled.windows(2).any(|w| {
                    w == [
                        "-vf",
                        "scale=1280:720:flags=lanczos:out_color_matrix=bt709:out_range=tv,setsar=1,format=nv12",
                    ]
                }));
            } else {
                assert!(scaled.windows(2).any(|w| {
                    w == ["-vf", "scale=1280:720:flags=lanczos,setsar=1,format=yuv420p"]
                }));
            }
        }
    }
}
