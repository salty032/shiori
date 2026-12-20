use std::path::{Path, PathBuf};
use std::sync::Mutex;

use image::codecs::jpeg::JpegEncoder;
use image::imageops::FilterType;

use crate::db::ShioriDb;
use crate::system::paths::{normalized_path_key, AppPaths};
use crate::types::{RepairThumbsResult, Settings};
use crate::video::ffmpeg::ffmpeg_command;

const THUMB_TARGET_WIDTH: u32 = 480;
const THUMB_JPEG_QUALITY: u8 = 85;

/// Shared mutual-exclusion lock between startup `backfill_missing_thumbnails` and manual
/// `repair_all_thumbnails` (matching `exclusiveTask()` in `ipc-images.ts:36-37`).
static THUMB_GEN_LOCK: Mutex<()> = Mutex::new(());

pub fn thumb_path_for(paths: &AppPaths, original_path: &Path, ext: &str) -> PathBuf {
    let stem = original_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("thumb");
    paths.thumbnails_dir.join(format!("{stem}_t{ext}"))
}

/// Generates a 480px-wide JPEG thumbnail (quality 85) directly from an in-memory `RgbImage`
/// without re-reading or re-decoding the saved PNG from disk.
pub fn create_image_thumb_from_rgb(
    img: &image::ImageBuffer<image::Rgb<u8>, Vec<u8>>,
    dst: &Path,
) -> Result<(), String> {
    let (w, h) = (img.width(), img.height());
    let resized_owned;
    let rgb_ref = if w > THUMB_TARGET_WIDTH {
        let target_h = ((u64::from(h) * u64::from(THUMB_TARGET_WIDTH)) as f64 / f64::from(w))
            .round()
            .max(1.0) as u32;
        resized_owned = image::imageops::resize(img, THUMB_TARGET_WIDTH, target_h, FilterType::Triangle);
        &resized_owned
    } else {
        img
    };

    if let Some(parent) = dst.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let mut buf = Vec::new();
    let mut enc = JpegEncoder::new_with_quality(&mut buf, THUMB_JPEG_QUALITY);
    enc.encode_image(rgb_ref)
        .map_err(|e| format!("JPEG encode failed: {e}"))?;
    std::fs::write(dst, buf).map_err(|e| format!("Failed to write thumb {}: {e}", dst.display()))
}

/// Generates a 480px-wide JPEG thumbnail (quality 85), matching `app/src/main/capture/image-thumb.ts`.
pub fn create_image_thumb(src: &Path, dst: &Path) -> Result<(), String> {
    let img = image::open(src).map_err(|e| format!("Failed to open image {}: {e}", src.display()))?;
    create_image_thumb_from_rgb(&preview_rgb(img), dst)
}

// Composite before resizing to keep hidden RGB values out of antialiased edges.
pub(crate) fn preview_rgb(img: image::DynamicImage) -> image::RgbImage {
    if !img.color().has_alpha() {
        return img.into_rgb8();
    }
    let rgba = img.into_rgba8();
    image::RgbImage::from_fn(rgba.width(), rgba.height(), |x, y| {
        let [r, g, b, a] = rgba.get_pixel(x, y).0;
        let alpha = u32::from(a);
        image::Rgb([r, g, b].map(|v| {
            ((u32::from(v) * alpha + 255 * (255 - alpha) + 127) / 255) as u8
        }))
    })
}

/// Extracts a 480px PNG thumbnail from a video clip via `ffmpeg.exe` (with a 60s timeout so a
/// malformed video cannot permanently wedge trim/import/share tasks).
pub fn extract_video_thumb(ffmpeg: &Path, video_path: &Path, dst: &Path) -> Result<(), String> {
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    if !ffmpeg.exists() {
        return Err("ffmpeg.exe not found".to_string());
    }
    if let Some(parent) = dst.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let mut child = ffmpeg_command(ffmpeg)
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
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("Failed to launch ffmpeg: {e}"))?;

    let deadline = Instant::now() + Duration::from_secs(60);
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err("ffmpeg thumbnail extraction timed out".to_string());
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("Failed waiting for ffmpeg: {e}"));
            }
        }
    };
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

/// One-time migration moving legacy `*_t.jpg`/`*_t.png` thumbnails stored alongside originals in
/// `captures/` into `thumbnails/`, matching `app/src/main/capture/migrate-thumbnails.ts`.
/// Skips moving production files in dev-isolated mode (`is_owned_path` guard).
pub fn migrate_thumbnails_to_own_dir(db: &ShioriDb) {
    let marker = db.paths.data_dir.join(".thumbnails-migrated");
    if marker.is_file() {
        return;
    }
    let Ok(rows) = db.list_images_for_thumb_check() else {
        return;
    };
    let thumbs_key = normalized_path_key(&db.paths.thumbnails_dir);
    let _ = std::fs::create_dir_all(&db.paths.thumbnails_dir);

    for (id, _filepath, thumb_opt, _media_type) in rows {
        let Some(old_str) = thumb_opt else {
            continue;
        };
        let old_path = PathBuf::from(&old_str);
        let old_key = normalized_path_key(&old_path);
        if old_key.starts_with(&format!("{thumbs_key}\\")) {
            continue;
        }
        if !old_path.is_file() || old_path.is_symlink() || !super::sweep::is_generated_thumbnail(&old_path)
            || db.has_media_path(&old_str).unwrap_or(true) {
            continue;
        }
        if db.paths.is_dev_isolated && !db.paths.is_owned_path(&old_path) {
            continue;
        }
        let Some(fname) = old_path.file_name() else {
            continue;
        };
        let dest = db.paths.thumbnails_dir.join(fname);
        // A legacy thumb path may share a directory with originals. Never
        // unlink a file there or overwrite an existing destination.
        let Ok(mut src) = std::fs::File::open(&old_path) else { continue };
        let Ok(mut tmp) = tempfile::NamedTempFile::new_in(&db.paths.thumbnails_dir) else { continue };
        if std::io::copy(&mut src, &mut tmp).is_ok() && tmp.persist_noclobber(&dest).is_ok() {
            let _ = db.set_thumb_path(id, &dest.to_string_lossy());
        }
    }
    let _ = std::fs::write(&marker, "1");
}

pub fn backfill_missing_thumbnails(db: &ShioriDb, settings: &Settings, ffmpeg: &Path) {
    let Ok(_guard) = THUMB_GEN_LOCK.try_lock() else {
        return;
    };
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

// Rebuild transparent PNG previews on explicit repair only. Write a new
// cache file so a legacy thumbnail path can never overwrite an original.
fn repair_png_preview(db: &ShioriDb, id: i64, src: &Path, old: &Path) -> Result<bool, String> {
    use image::ImageDecoder;
    let decoder = image::ImageReader::open(src).map_err(|e| e.to_string())?
        .into_decoder().map_err(|e| e.to_string())?;
    if !decoder.color_type().has_alpha() {
        return Ok(false);
    }
    let rgba = image::DynamicImage::from_decoder(decoder).map_err(|e| e.to_string())?.into_rgba8();
    if rgba.pixels().all(|p| p[3] == 255) {
        return Ok(false);
    }
    let tmp = tempfile::NamedTempFile::new_in(&db.paths.thumbnails_dir).map_err(|e| e.to_string())?;
    create_image_thumb_from_rgb(&preview_rgb(rgba.into()), tmp.path())?;
    if old.metadata().ok().map(|m| m.len()) == tmp.as_file().metadata().ok().map(|m| m.len())
        && std::fs::read(tmp.path()).map_err(|e| e.to_string())? == std::fs::read(old).unwrap_or_default() {
        return Ok(false);
    }
    let name = crate::system::paths::capture_file_name(chrono::Utc::now().timestamp_millis(), ".png");
    let dst = thumb_path_for(&db.paths, Path::new(&name), ".jpg");
    tmp.persist_noclobber(&dst).map_err(|e| e.to_string())?;
    db.set_thumb_path(id, &dst.to_string_lossy())?;
    Ok(true)
}

pub fn repair_all_thumbnails(
    db: &ShioriDb,
    settings: &Settings,
    ffmpeg: &Path,
) -> Result<RepairThumbsResult, String> {
    let Ok(_guard) = THUMB_GEN_LOCK.lock() else {
        return Err("Thumbnail generator lock poisoned".to_string());
    };
    let rows = db.list_images_for_thumb_check()?;
    let bases = db.paths.allowed_media_bases(settings);
    let mut repaired: i32 = 0;
    let mut failed: i32 = 0;

    for (id, filepath, thumb_path, media_type) in rows {
        if let Some(ref tp) = thumb_path {
            if let Some(old) = db.paths.resolve_safe_media_path(Path::new(tp), &bases) {
                let src = Path::new(&filepath);
                if src.extension().is_some_and(|e| e.eq_ignore_ascii_case("png")) {
                    if let Some(path) = db.paths.resolve_safe_media_path(src, &bases) {
                        match repair_png_preview(db, id, &path, &old) {
                            Ok(true) => repaired += 1,
                            Ok(false) => {}
                            Err(_) => failed += 1,
                        }
                    }
                }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transparent_line_art_is_visible_after_import_and_repair() {
        let tmp = tempfile::tempdir().unwrap();
        let mut paths = AppPaths::resolve_from(tmp.path(), true, None, false).unwrap();
        paths.ensure_initialized().unwrap();
        let db = ShioriDb::open(paths).unwrap();
        let src = db.paths.captures_dir.join("line.png");
        let old = db.paths.thumbnails_dir.join("old.jpg");
        let image = image::RgbaImage::from_fn(96, 32, |x, _| {
            image::Rgba([0, 0, 0, [0, 128, 255][x as usize / 32]])
        });
        image.save(&src).unwrap();
        let original = std::fs::read(&src).unwrap();
        image::RgbImage::new(96, 32).save(&old).unwrap();
        let id = db.insert_media_full(&src.to_string_lossy(), 1, None, None, None, None,
            None, None, None, "image", None, None, Some(&old.to_string_lossy()),
            crate::types::ImageSource::Import).unwrap();
        let repair = || repair_all_thumbnails(&db, &Settings::default(), Path::new("unused")).unwrap();
        assert_eq!(repair().repaired, 1);
        let fixed = db.get_image(id).unwrap().unwrap().thumb_path.unwrap();
        let preview = image::open(&fixed).unwrap().to_rgb8();
        assert!(preview.get_pixel(16, 16)[0] > 250);
        assert!((125..=130).contains(&preview.get_pixel(48, 16)[0]));
        assert!(preview.get_pixel(80, 16)[0] < 5);
        let fresh = tmp.path().join("fresh.jpg");
        create_image_thumb(&src, &fresh).unwrap();
        assert_eq!(std::fs::read(fresh).unwrap(), std::fs::read(fixed).unwrap());
        assert_eq!(repair().repaired, 0);
        assert_eq!(std::fs::read(src).unwrap(), original);
    }
}
