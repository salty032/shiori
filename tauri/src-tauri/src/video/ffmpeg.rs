use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;

pub const MAX_ANALYZED_FRAMES: usize = 20_000;
pub const SIGNATURE_GRID: usize = 32;
pub const SIGNATURE_BYTES: usize = SIGNATURE_GRID * SIGNATURE_GRID;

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

/// Extracts per-frame PTS (seconds) using `ffmpeg.exe -vf showinfo`.
/// Enforces `-format_whitelist matroska,mov -protocol_whitelist file` matching Electron `ffmpeg.ts`.
pub fn get_video_frame_pts(ffmpeg: &Path, video_path: &Path) -> Vec<f64> {
    if !ffmpeg.exists() || !video_path.is_file() {
        return Vec::new();
    }
    let output = match ffmpeg_command(ffmpeg)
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
        .output()
    {
        Ok(o) => o,
        Err(_) => return Vec::new(),
    };

    let stderr = String::from_utf8_lossy(&output.stderr);
    parse_pts_from_showinfo(&stderr)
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

    let mut stderr_pipe = child.stderr.take().ok_or("missing stderr pipe")?;
    let stderr_handle = thread::spawn(move || {
        let mut s = String::new();
        let _ = stderr_pipe.read_to_string(&mut s);
        s
    });

    let max_bytes = MAX_ANALYZED_FRAMES * SIGNATURE_BYTES;
    let mut stdout_pipe = child.stdout.take().ok_or("missing stdout pipe")?;
    let mut raw = Vec::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        match stdout_pipe.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                if raw.len() + n > max_bytes {
                    let _ = child.kill();
                    return Err("Video exceeded MAX_ANALYZED_FRAMES limit".to_string());
                }
                raw.extend_from_slice(&buf[..n]);
            }
            Err(_) => break,
        }
    }

    let status = child
        .wait()
        .map_err(|e| format!("Failed waiting for ffmpeg signatures: {e}"))?;
    let stderr_str = stderr_handle.join().unwrap_or_default();
    if !status.success() {
        return Err(format!("ffmpeg signature decode failed: {status}"));
    }
    let pts = parse_pts_from_showinfo(&stderr_str);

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

/// Remuxes a VP8/WebM video file with raw 32-bit float PCM audio into final `.webm` (Opus 128k).
/// Zero video re-encoding (`-c:v copy`).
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
    let output = ffmpeg_command(ffmpeg)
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
            "128k",
            "-shortest",
            &out_webm.to_string_lossy(),
        ])
        .output()
        .map_err(|e| format!("Failed to spawn ffmpeg mux: {e}"))?;

    if !output.status.success() {
        let err = String::from_utf8_lossy(&output.stderr);
        return Err(format!("ffmpeg mux failed: {err}"));
    }
    Ok(())
}

fn parse_pts_from_showinfo(stderr: &str) -> Vec<f64> {
    let mut pts = Vec::new();
    for line in stderr.lines() {
        if let Some(pos) = line.find("pts_time:") {
            let rest = &line[pos + 9..];
            let token = rest.split_whitespace().next().unwrap_or("");
            if let Ok(v) = token.parse::<f64>() {
                if v.is_finite() {
                    pts.push(v);
                    if pts.len() > MAX_ANALYZED_FRAMES {
                        return Vec::new();
                    }
                }
            }
        }
    }
    pts
}
