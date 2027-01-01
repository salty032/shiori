use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use tauri::{AppHandle, Emitter};

use crate::capture::pipeline::CaptureDoneEvent;
use crate::capture::tagger::{spawn_auto_tag, TaggerService};
use crate::capture::thumb::{
    create_image_thumb, create_image_thumb_from_rgb, extract_video_thumb, thumb_path_for,
};
use crate::db::ShioriDb;
use crate::system::busy::{BusyTaskKind, BusyTasks};
use crate::system::paths::{
    capture_file_name, is_decodable_image_ext, is_image_ext, is_video_ext, MAX_MEDIA_FILE_BYTES,
};
use crate::system::settings::SettingsStore;
use crate::system::tasks::{import_duration_error, ExclusiveTask};
use crate::types::{ClipboardPasteResult, ImageSource, ImportFilesResult, JsInt, MediaType};
use crate::video::ffmpeg::get_video_meta;
use crate::win32::clipboard::{read_clipboard_image_png, write_clipboard_image_from_path};
use crate::win32::drag::is_drag_temp_path;

/// Matches `app/src/shared/constants.ts` (`MAX_IMPORT_FILES = 200`).
const MAX_IMPORT_FILES: usize = 200;
const MAX_TEXT_LENGTH: usize = 500;

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn file_mtime_ms(meta: &std::fs::Metadata) -> Option<i64> {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .filter(|&ms| ms > 0)
}

fn collect_import_files(input_paths: &[String], canceled: &dyn Fn() -> bool) -> (Vec<PathBuf>, bool) {
    let mut result = Vec::new();
    let mut truncated = false;

    fn walk(p: &Path, depth: usize, result: &mut Vec<PathBuf>, truncated: &mut bool, canceled: &dyn Fn() -> bool) {
        if result.len() >= MAX_IMPORT_FILES {
            *truncated = true;
            return;
        }
        let Ok(meta) = std::fs::metadata(p) else {
            return;
        };
        if meta.is_dir() {
            if depth > 4 {
                *truncated = true;
                return;
            }
            let Ok(rd) = std::fs::read_dir(p) else {
                return;
            };
            let mut entries: Vec<PathBuf> = rd.flatten().take_while(|_| !canceled()).map(|e| e.path()).collect();
            entries.sort_by(|a, b| a.file_name().cmp(&b.file_name()));
            for entry in entries {
                if canceled() { break; }
                if result.len() >= MAX_IMPORT_FILES {
                    *truncated = true;
                    break;
                }
                walk(&entry, depth + 1, result, truncated, canceled);
            }
        } else if meta.is_file() {
            if depth == 0 || is_image_ext(p) || is_video_ext(p) {
                result.push(p.to_path_buf());
            }
        }
    }

    for raw in input_paths {
        if canceled() { break; }
        if result.len() >= MAX_IMPORT_FILES {
            truncated = true;
            break;
        }
        walk(Path::new(raw), 0, &mut result, &mut truncated, canceled);
    }
    (result, truncated)
}

/// Pastes an image from the OS clipboard into the Shiori library (`app/src/main/ipc/ipc-import.ts`).
pub fn run_clipboard_paste(
    app: &AppHandle,
    db: &ShioriDb,
    settings_store: &SettingsStore,
    tagger: &TaggerService,
) -> ClipboardPasteResult {
    let Some(clip) = read_clipboard_image_png() else {
        return ClipboardPasteResult {
            ok: false,
            id: None,
            reason: Some("empty".to_string()),
        };
    };
    let width = clip.width;
    let height = clip.height;

    let settings = settings_store.get();
    let ts = now_ms();
    let Ok(dir) = db.paths.ensure_capture_sub_dir(&settings, ts) else {
        return ClipboardPasteResult {
            ok: false,
            id: None,
            reason: Some("error".to_string()),
        };
    };
    let dest_file = dir.join(capture_file_name(ts, ".png"));
    if std::fs::write(&dest_file, &clip.png_bytes).is_err() {
        return ClipboardPasteResult {
            ok: false,
            id: None,
            reason: Some("error".to_string()),
        };
    }

    let thumb_file = thumb_path_for(&db.paths, &dest_file, ".jpg");
    let thumb_ok = if let Some(ref rgb) = clip.rgb {
        create_image_thumb_from_rgb(rgb, &thumb_file).is_ok()
    } else {
        create_image_thumb(&dest_file, &thumb_file).is_ok()
    };
    let thumb_str = if thumb_ok {
        Some(thumb_file.to_string_lossy().to_string())
    } else {
        None
    };

    match db.insert_media_full(
        &dest_file.to_string_lossy(),
        ts,
        None,
        None,
        None,
        None,
        if width > 0 { Some(width as i32) } else { None },
        if height > 0 { Some(height as i32) } else { None },
        None,
        "image",
        None,
        None,
        thumb_str.as_deref(),
        ImageSource::Import,
    ) {
        Ok(id) => {
            let _ = app.emit(
                "shiori://capture",
                CaptureDoneEvent {
                    id: Some(id),
                    image_path: dest_file.to_string_lossy().to_string(),
                },
            );
            super::import_ocr::enqueue(app, id);
            let tag_target = if thumb_ok { thumb_file } else { dest_file };
            spawn_auto_tag(app.clone(), db.clone(), tagger.clone(), id, tag_target, false);
            ClipboardPasteResult {
                ok: true,
                id: Some(JsInt(id)),
                reason: None,
            }
        }
        Err(_) => {
            let _ = std::fs::remove_file(&dest_file);
            if thumb_ok {
                let _ = std::fs::remove_file(&thumb_file);
            }
            ClipboardPasteResult {
                ok: false,
                id: None,
                reason: Some("error".to_string()),
            }
        }
    }
}

/// Copies a library image (never video) to the OS clipboard (`app/src/main/ipc/ipc-import.ts`).
pub fn run_clipboard_copy_image(
    db: &ShioriDb,
    settings_store: &SettingsStore,
    image_id: i64,
    owner: Option<isize>,
) -> bool {
    if image_id <= 0 {
        return false;
    }
    let Ok(Some(image)) = db.get_image(image_id) else {
        return false;
    };
    if image.media_type == Some(MediaType::Video) {
        return false;
    }
    let bases = db.paths.allowed_media_bases(&settings_store.get());
    let Some(safe_path) = db.resolve_media_path(image_id, "media", &bases) else {
        return false;
    };
    write_clipboard_image_from_path(&safe_path, owner)
}

/// Imports local files or dropped folders into the Shiori library (`app/src/main/ipc/ipc-import.ts`).
#[allow(clippy::too_many_arguments)]
pub fn run_import_files(
    app: &AppHandle,
    db: &ShioriDb,
    settings_store: &SettingsStore,
    ffmpeg_path: &Path,
    busy: &BusyTasks,
    task: &ExclusiveTask,
    tagger: &TaggerService,
    file_paths: Vec<String>,
) -> ImportFilesResult {
    let Some(run) = task.try_begin(Some((busy, BusyTaskKind::Import))) else {
        return ImportFilesResult {
            count: 0,
            errors: vec!["import already in progress".to_string()],
            truncated: false,
        };
    };

    let filtered: Vec<String> = file_paths
        .into_iter()
        .filter(|p| !p.is_empty() && !is_drag_temp_path(Path::new(p)))
        .collect();
    let (expanded, truncated) = collect_import_files(&filtered, &|| run.is_canceled());

    let settings = settings_store.get();
    let mut count: i32 = 0;
    let mut errors: Vec<String> = Vec::new();

    for raw_path in expanded.into_iter().take_while(|_| !run.is_canceled()) {
        let fname = raw_path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("file")
            .to_string();
        let is_image = is_image_ext(&raw_path);
        let is_video = is_video_ext(&raw_path);
        if !is_image && !is_video {
            errors.push(format!("unsupported: {fname}"));
            continue;
        }

        let Ok(src_meta) = std::fs::metadata(&raw_path) else {
            errors.push(format!("not found: {fname}"));
            continue;
        };
        if !src_meta.is_file() {
            errors.push(format!("not a file: {fname}"));
            continue;
        }
        if src_meta.len() > MAX_MEDIA_FILE_BYTES {
            errors.push(format!("too large: {fname}"));
            continue;
        }

        // Videos must pass duration <= 30.5s check BEFORE copying into captures
        let mut imported_duration: Option<f64> = None;
        let mut imported_fps: Option<f64> = None;
        if is_video {
            if let Ok(meta) = get_video_meta(ffmpeg_path, &raw_path) {
                imported_duration = meta.duration;
                imported_fps = meta.fps;
            }
            if let Some(err) = import_duration_error(imported_duration, &fname) {
                errors.push(err);
                continue;
            }
        }

        let ext = raw_path
            .extension()
            .and_then(|s| s.to_str())
            .map(|e| format!(".{}", e.to_ascii_lowercase()))
            .unwrap_or_else(|| ".png".to_string());
        let ts = now_ms();
        let original_captured_at = file_mtime_ms(&src_meta);
        let Ok(dir) = db.paths.ensure_capture_sub_dir(&settings, ts) else {
            errors.push(format!("copy failed: {fname}"));
            continue;
        };
        let dest_file = dir.join(capture_file_name(ts, &ext));

        if std::fs::copy(&raw_path, &dest_file).is_err() {
            errors.push(format!("copy failed: {fname}"));
            continue;
        }

        let mut width: Option<i32> = None;
        let mut height: Option<i32> = None;
        let mut thumb_path_opt: Option<PathBuf> = None;

        if is_image {
            if let Ok((w, h)) = image::image_dimensions(&dest_file) {
                if w > 0 && h > 0 {
                    width = Some(w as i32);
                    height = Some(h as i32);
                }
            }
            let tf = thumb_path_for(&db.paths, &dest_file, ".jpg");
            if create_image_thumb(&dest_file, &tf).is_ok() {
                thumb_path_opt = Some(tf);
            }
            // Match Electron's full-decode validation: if a decodable image format fails full pixel
            // decode (create_image_thumb fails), reject it even if the 24-byte header parsed cleanly.
            if is_decodable_image_ext(&raw_path) && thumb_path_opt.is_none() {
                let _ = std::fs::remove_file(&dest_file);
                errors.push(format!("not a valid image: {fname}"));
                continue;
            }
        } else {
            let tf = thumb_path_for(&db.paths, &dest_file, ".png");
            if extract_video_thumb(ffmpeg_path, &dest_file, &tf).is_ok() {
                thumb_path_opt = Some(tf);
            }
        }

        let raw_stem = raw_path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("");
        let title_str: String = raw_stem.chars().take(MAX_TEXT_LENGTH).collect();
        let title_opt = if title_str.is_empty() {
            None
        } else {
            Some(title_str.as_str())
        };
        let thumb_str = thumb_path_opt
            .as_ref()
            .map(|p| p.to_string_lossy().to_string());

        match db.insert_media_full(
            &dest_file.to_string_lossy(),
            ts,
            original_captured_at,
            title_opt,
            None,
            None,
            width,
            height,
            None,
            if is_video { "video" } else { "image" },
            imported_duration,
            imported_fps,
            thumb_str.as_deref(),
            ImageSource::Import,
        ) {
            Ok(id) => {
                let _ = app.emit(
                    "shiori://capture",
                    CaptureDoneEvent {
                        id: Some(id),
                        image_path: dest_file.to_string_lossy().to_string(),
                    },
                );
                if is_image {
                    super::import_ocr::enqueue(app, id);
                    let tag_target = thumb_path_opt.unwrap_or(dest_file);
                    spawn_auto_tag(app.clone(), db.clone(), tagger.clone(), id, tag_target, false);
                }
                count += 1;
            }
            Err(_) => {
                let _ = std::fs::remove_file(&dest_file);
                if let Some(ref tf) = thumb_path_opt {
                    let _ = std::fs::remove_file(tf);
                }
                errors.push(format!("insert failed: {fname}"));
            }
        }
    }

    ImportFilesResult {
        count,
        errors,
        truncated,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn cancel_stops_directory_walk_without_truncation() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("image.png"), b"fixture").unwrap();
        let paths = [dir.path().to_string_lossy().to_string()];
        assert_eq!(collect_import_files(&paths, &|| true), (vec![], false));
    }

    #[test]
    fn collect_import_files_respects_depth_sorting_and_non_media_filtering() {
        let tmp = tempdir().unwrap();
        let sub = tmp.path().join("folder");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(sub.join("b.png"), b"x").unwrap();
        std::fs::write(sub.join("a.png"), b"x").unwrap();
        std::fs::write(sub.join("readme.txt"), b"x").unwrap();

        let (files, trunc) = collect_import_files(&[sub.to_string_lossy().to_string()], &|| false);
        assert!(!trunc);
        assert_eq!(files.len(), 2);
        assert_eq!(files[0].file_name().unwrap(), "a.png");
        assert_eq!(files[1].file_name().unwrap(), "b.png");

        // Direct drop of unsupported file IS passed through so caller can report error
        let txt = sub.join("readme.txt");
        let (direct, _) = collect_import_files(&[txt.to_string_lossy().to_string()], &|| false);
        assert_eq!(direct.len(), 1);
    }
}
