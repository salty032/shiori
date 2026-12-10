use std::io::{BufRead, BufReader, Read};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

pub const MAX_ANALYZED_FRAMES: usize = 20_000;
pub const SIGNATURE_GRID: usize = 32;
pub const SIGNATURE_BYTES: usize = SIGNATURE_GRID * SIGNATURE_GRID;
pub const RECORDING_AUDIO_BITRATE: &str = "192k";
const FFPROBE_TIMEOUT: Duration = Duration::from_secs(60);
const FFMPEG_TIMEOUT: Duration = Duration::from_secs(300);

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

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

pub struct DecodedSignatures {
    pub pts: Vec<f64>,
    pub signatures: Vec<Vec<u8>>,
}

fn wait_child_with_timeout(child: &mut Child, timeout: Duration) -> Result<std::process::ExitStatus, String> {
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

/// Extracts per-frame PTS (seconds) using `ffmpeg.exe -vf showinfo` with streaming stderr,
/// `MAX_ANALYZED_FRAMES` early-abort, and a 60s timeout matching Electron `ffmpeg.ts`.
pub fn get_video_frame_pts(ffmpeg: &Path, video_path: &Path) -> Vec<f64> {
    if !ffmpeg.exists() || !video_path.is_file() {
        return Vec::new();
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
        for line in reader.lines().map_while(Result::ok) {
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
            Ok(Some(_)) => break,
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
                let _ = child.kill();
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

/// Remuxes a VP8/WebM video file with raw 32-bit float PCM audio into final `.webm` (Opus 192k,
/// matching Electron `RECORDING_AUDIO_BITS_PER_SECOND = 192_000`). Zero video re-encoding (`-c:v copy`).
pub fn mux_video_and_pcm_audio(
    ffmpeg: &Path,
    video_webm: &Path,
    audio_pcm: &Path,
    sample_rate: u32,
    channels: u16,
    out_webm: &Path,
) -> Result<(), String> {
    let sr = sample_rate.to_string();
    let ch = channels.to_string();
    let mut child = ffmpeg_command(ffmpeg)
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-y",
            "-i",
            &video_webm.to_string_lossy(),
            "-f",
            "f32le",
            "-ar",
            &sr,
            "-ac",
            &ch,
            "-i",
            &audio_pcm.to_string_lossy(),
            "-map",
            "0:v:0",
            "-map",
            "1:a:0",
            "-c:v",
            "copy",
            "-c:a",
            "libopus",
            "-b:a",
            RECORDING_AUDIO_BITRATE,
            "-shortest",
            &out_webm.to_string_lossy(),
        ])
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
