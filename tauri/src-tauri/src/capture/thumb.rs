use std::path::{Path, PathBuf};

use image::codecs::jpeg::JpegEncoder;
use image::imageops::FilterType;

use crate::db::ShioriDb;
use crate::system::paths::AppPaths;
use crate::types::{RepairThumbsResult, Settings};
use crate::video::ffmpeg::ffmpeg_command;

const THUMB_TARGET_WIDTH: u32 = 480;
const THUMB_JPEG_QUALITY: u8 = 85;

pub fn thumb_path_for(paths: &AppPaths, original_path: &Path, ext: &str) -> PathBuf {
    let stem = original_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("thumb");
    paths.thumbnails_dir.join(format!("{stem}_t{ext}"))
}

/// Generates a 480px-wide JPEG thumbnail (quality 85), matching `app/src/main/capture/image-thumb.ts`.
pub fn create_image_thumb(src: &Path, dst: &Path) -> Result<(), String> {
    let img = image::open(src).map_err(|e| format!("Failed to open image {}: {e}", src.display()))?;
    let (w, h) = (img.width(), img.height());
    let rgb = if w > THUMB_TARGET_WIDTH {
        let target_h = ((u64::from(h) * u64::from(THUMB_TARGET_WIDTH)) as f64 / f64::from(w))
            .round()
            .max(1.0) as u32;
        img.resize_exact(THUMB_TARGET_WIDTH, target_h, FilterType::Triangle)
            .to_rgb8()
    } else {
        img.to_rgb8()
    };

    if let Some(parent) = dst.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let mut buf = Vec::new();
    let mut enc = JpegEncoder::new_with_quality(&mut buf, THUMB_JPEG_QUALITY);
    enc.encode_image(&rgb)
        .map_err(|e| format!("JPEG encode failed: {e}"))?;
    std::fs::write(dst, buf).map_err(|e| format!("Failed to write thumb {}: {e}", dst.display()))
}

/// Extracts a 480px PNG thumbnail from a video clip via `ffmpeg.exe`.
pub fn extract_video_thumb(ffmpeg: &Path, video_path: &Path, dst: &Path) -> Result<(), String> {
    if !ffmpeg.exists() {
        return Err("ffmpeg.exe not found".to_string());
    }
    if let Some(parent) = dst.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let status = ffmpeg_command(ffmpeg)
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-y",
            "-format_whitelist",
            "matroska,mov",
            "-protocol_whitelist",
            "file",
            "-i",
            &video_path.to_string_lossy(),
            "-vframes",
            "1",
            "-vf",
            "scale=480:-2",
            &dst.to_string_lossy(),
        ])
        .status()
        .map_err(|e| format!("Failed to launch ffmpeg: {e}"))?;
    if !status.success() || !dst.is_file() {
        return Err("ffmpeg thumbnail extraction failed".to_string());
    }
    Ok(())
}

fn generate_thumb_for_row(
    db: &ShioriDb,
    ffmpeg: &Path,
    id: i64,
    filepath: &str,
    media_type: Option<&str>,
    allowed_bases: &[PathBuf],
) -> bool {
    let Some(resolved) = db.paths.resolve_safe_media_path(Path::new(filepath), allowed_bases) else {
        return false;
    };
    let res = if media_type == Some("video") {
        let dst = thumb_path_for(&db.paths, &resolved, ".png");
        extract_video_thumb(ffmpeg, &resolved, &dst).map(|()| dst)
    } else {
        let dst = thumb_path_for(&db.paths, &resolved, ".jpg");
        create_image_thumb(&resolved, &dst).map(|()| dst)
    };
    match res {
        Ok(dst) => db
            .set_thumb_path(id, &dst.to_string_lossy())
            .is_ok(),
        Err(_) => false,
    }
}

pub fn backfill_missing_thumbnails(db: &ShioriDb, settings: &Settings, ffmpeg: &Path) {
    let Ok(rows) = db.list_images_missing_thumb() else {
        return;
    };
    if rows.is_empty() {
        return;
    }
    let bases = db.paths.allowed_media_bases(settings);
    for (id, filepath, media_type) in rows {
        let _ = generate_thumb_for_row(db, ffmpeg, id, &filepath, media_type.as_deref(), &bases);
    }
}

pub fn repair_all_thumbnails(
    db: &ShioriDb,
    settings: &Settings,
    ffmpeg: &Path,
) -> Result<RepairThumbsResult, String> {
    let rows = db.list_images_for_thumb_check()?;
    let bases = db.paths.allowed_media_bases(settings);
    let mut repaired: i32 = 0;
    let mut failed: i32 = 0;

    for (id, filepath, thumb_path, media_type) in rows {
        if let Some(ref tp) = thumb_path {
            if db
                .paths
                .resolve_safe_media_path(Path::new(tp), &bases)
                .is_some()
            {
                continue;
            }
        }
        if generate_thumb_for_row(db, ffmpeg, id, &filepath, media_type.as_deref(), &bases) {
            repaired += 1;
        } else {
            failed += 1;
        }
    }

    Ok(RepairThumbsResult { repaired, failed })
}
