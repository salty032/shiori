use std::collections::HashSet;
use std::path::{Path, PathBuf};

use tauri::{AppHandle, Emitter};

use crate::db::ShioriDb;
use crate::system::busy::{BusyTaskKind, BusyTasks};
use crate::system::settings::SettingsStore;
use crate::system::tasks::{
    format_date_for_filename, format_timecode_for_filename, sanitize_filename, unique_export_path,
    ExclusiveTask, ProgressThrottle,
};
use crate::types::{
    ExportImagesResult, ImageRow, Lang, MediaType, ProgressEvent, VideoExportFormat,
};
use crate::video::ffmpeg::{get_video_meta, transcode_to_h264};
use crate::win32::dialog::pick_folder_dialog;

const MAX_EXPORT_IDS: usize = 1000;

// The name picked by unique_export_path can become occupied during conversion.
// Only publish completed files, and never clean up a competing writer's file.
fn stage_export(
    output: &Path,
    write: impl FnOnce(&Path) -> Result<(), String>,
) -> Result<(), String> {
    let dir = output.parent().ok_or("missing export directory")?;
    let staged = tempfile::Builder::new()
        .prefix(".shiori-export-")
        .suffix(".mp4") // FFmpeg infers the container from the extension.
        .tempfile_in(dir)
        .map_err(|e| e.to_string())?
        .into_temp_path();
    write(&staged)?;
    staged.persist_noclobber(output).map_err(|e| e.error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn concurrent_export_does_not_overwrite_or_remove_existing_file() {
        let dir = tempfile::tempdir().unwrap();
        let output = dir.path().join("動画.mp4");
        let result = stage_export(&output, |tmp| {
            std::fs::write(tmp, b"export").unwrap();
            std::fs::write(&output, b"other").unwrap();
            Ok(())
        });
        assert!(result.is_err());
        assert_eq!(std::fs::read(&output).unwrap(), b"other");
        assert_eq!(dir.path().read_dir().unwrap().count(), 1);
    }

    #[test]
    fn partial_export_is_removed_and_retry_can_publish() {
        let dir = tempfile::tempdir().unwrap();
        let output = dir.path().join("画像.png");
        assert!(stage_export(&output, |tmp| {
            std::fs::write(tmp, b"partial").unwrap();
            Err("disk full".into())
        }).is_err());
        assert_eq!(dir.path().read_dir().unwrap().count(), 0);
        stage_export(&output, |tmp| {
            std::fs::write(tmp, b"complete").map_err(|e| e.to_string())
        }).unwrap();
        assert_eq!(std::fs::read(output).unwrap(), b"complete");
    }
}

/// Whether the user still has to be asked before exporting: nothing would be left to write, or
/// more originals are missing than the number the user agreed to leave out (0 = never asked).
pub(crate) fn must_ask_about_missing(missing: usize, exportable: usize, agreed_missing: u32) -> bool {
    missing > 0 && (exportable == 0 || missing > agreed_missing as usize)
}

/// Exports selected images/videos to a user-chosen folder, with pre-flight missing-file check,
/// optional H.264 MP4 transcoding (`libopenh264`, skipping clips already encoded in H.264),
/// live progress/cancel, and all-or-nothing rollback on write failure.
/// Direct port of `CH.imagesExport` in `app/src/main/ipc/ipc-images.ts`.
#[allow(clippy::too_many_arguments)]
pub fn run_export_images(
    app: &AppHandle,
    db: &ShioriDb,
    settings_store: &SettingsStore,
    ffmpeg_path: &Path,
    busy: &BusyTasks,
    task: &ExclusiveTask,
    owner_hwnd: Option<isize>,
    image_ids: Vec<i64>,
    agreed_missing: u32,
) -> ExportImagesResult {
    let canceled_empty = || ExportImagesResult {
        canceled: true,
        count: None,
        missing: None,
        exportable: None,
        write_failed: None,
        truncated: None,
        not_converted: None,
    };

    let Some(mut run) = task.try_pick(busy) else {
        return canceled_empty();
    };

    let mut seen = HashSet::new();
    let unique_ids: Vec<i64> = image_ids
        .into_iter()
        .filter(|&id| id > 0 && seen.insert(id))
        .collect();
    let truncated = unique_ids.len() > MAX_EXPORT_IDS;
    let ids: Vec<i64> = unique_ids.into_iter().take(MAX_EXPORT_IDS).collect();

    let settings = settings_store.get();
    let allowed_bases = db.paths.allowed_media_bases(&settings);

    let mut ready: Vec<(ImageRow, PathBuf)> = Vec::new();
    let mut missing: usize = 0;
    for id in ids {
        let img = db.get_image(id).ok().flatten();
        let src = img
            .as_ref()
            .and_then(|_| db.resolve_media_path(id, "media", &allowed_bases))
            .filter(|p| p.is_file());
        match (img, src) {
            (Some(image), Some(path)) => ready.push((image, path)),
            _ => {
                missing += 1;
                crate::system::diag_log::log_warn(&format!("[images:export] source unavailable id={id}"));
            }
        }
    }

    if must_ask_about_missing(missing, ready.len(), agreed_missing) {
        return ExportImagesResult {
            canceled: false,
            count: None,
            missing: Some(missing as i32),
            exportable: Some(ready.len() as i32),
            write_failed: None,
            truncated: None,
            not_converted: None,
        };
    }

    let dialog_title = match settings.language {
        Lang::Ja => "エクスポート先フォルダを選択",
        Lang::En => "Choose a folder to export to",
    };
    let Some(dest) = pick_folder_dialog(dialog_title, None, owner_hwnd) else {
        return canceled_empty();
    };
    if !run.start_work(busy, BusyTaskKind::Export) {
        return canceled_empty();
    }

    // Read export format once AFTER folder selection so changes mid-export never mix formats
    let to_h264 = settings_store.get().video_export_format == VideoExportFormat::H264;

    let mut used = HashSet::new();
    let mut written: Vec<PathBuf> = Vec::new();
    let mut not_converted: i32 = 0;
    let mut count: i32 = 0;
    let total = ready.len();

    let _ = app.emit(
        "shiori://export-progress",
        ProgressEvent {
            current: 0,
            total: total as i32,
        },
    );
    let mut throttle = ProgressThrottle::new(total);

    for (i, (image, src)) in ready.into_iter().enumerate() {
        if run.is_canceled() {
            break;
        }

        let fallback_stem = src
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("capture");
        let base_title = sanitize_filename(
            image
                .title
                .as_deref()
                .filter(|t| !t.is_empty())
                .unwrap_or(fallback_stem),
        );
        let date_part = format_date_for_filename(image.captured_at.0);
        let time_part = format_timecode_for_filename(image.current_time.map(|v| v.0));
        let time_suffix = if time_part.is_empty() {
            String::new()
        } else {
            format!("_t{time_part}")
        };
        let src_ext = src
            .extension()
            .and_then(|s| s.to_str())
            .map(|e| format!(".{e}"))
            .unwrap_or_else(|| ".png".to_string());

        let mut handled = false;
        if to_h264 && image.media_type == Some(MediaType::Video) {
            let already_h264 = get_video_meta(ffmpeg_path, &src)
                .ok()
                .and_then(|m| m.codec)
                .as_deref()
                == Some("h264");
            if !already_h264 {
                let preferred = format!("{base_title}_{date_part}{time_suffix}.mp4");
                let out_path = unique_export_path(&dest, &preferred, &mut used);
                match stage_export(&out_path, |tmp| transcode_to_h264(
                    ffmpeg_path,
                    &src,
                    tmp,
                    image.width,
                    image.height,
                    image.fps.map(|f| f.0),
                    Some(run.cancel_flag()),
                )) {
                    Ok(()) => {
                        written.push(out_path);
                        count += 1;
                        handled = true;
                    }
                    Err(err) => {
                        if run.is_canceled() {
                            break;
                        }
                        crate::system::diag_log::log_error(&format!("[images:export] h264 transcode failed id={}: {err}", image.id.0));
                        not_converted += 1;
                    }
                }
            }
        }

        if !handled {
            let preferred = format!("{base_title}_{date_part}{time_suffix}{src_ext}");
            let out_path = unique_export_path(&dest, &preferred, &mut used);
            match stage_export(&out_path, |tmp| {
                std::fs::copy(&src, tmp).map(|_| ()).map_err(|e| e.to_string())
            }) {
                Ok(_) => {
                    written.push(out_path);
                    count += 1;
                }
                Err(err) => {
                    crate::system::diag_log::log_error(&format!("[images:export] copy failed id={}: {err}", image.id.0));
                    for path in &written {
                        let _ = std::fs::remove_file(path);
                    }
                    let _ = app.emit(
                        "shiori://export-progress",
                        ProgressEvent {
                            current: total as i32,
                            total: total as i32,
                        },
                    );
                    return ExportImagesResult {
                        canceled: false,
                        count: None,
                        missing: None,
                        exportable: None,
                        write_failed: Some(true),
                        truncated: None,
                        not_converted: None,
                    };
                }
            }
        }

        if throttle.should_send(i + 1) {
            let _ = app.emit(
                "shiori://export-progress",
                ProgressEvent {
                    current: (i + 1) as i32,
                    total: total as i32,
                },
            );
        }
    }

    if run.is_canceled() {
        return ExportImagesResult {
            canceled: true,
            count: Some(count),
            missing: None,
            exportable: None,
            write_failed: None,
            truncated: None,
            not_converted: None,
        };
    }

    ExportImagesResult {
        canceled: false,
        count: Some(count),
        missing: None,
        exportable: None,
        write_failed: None,
        truncated: Some(truncated),
        not_converted: Some(not_converted),
    }
}
