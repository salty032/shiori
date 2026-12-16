use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tauri::{AppHandle, Emitter};

use crate::capture::thumb::{extract_video_thumb, thumb_path_for};
use crate::db::tags::normalize_new_tag_name;
use crate::db::timesheet::sanitize_timesheet_json_max_frame;
use crate::db::ShioriDb;
use crate::system::busy::{BusyTaskKind, BusyTasks};
use crate::system::paths::{
    capture_file_name, is_image_ext, is_video_ext, MAX_MEDIA_FILE_BYTES,
};
use crate::system::settings::SettingsStore;
use crate::system::tasks::{
    format_date_for_filename, import_duration_error, unique_export_filename, ExclusiveTask,
    ProgressThrottle,
};
use crate::system::window::emit_or_queue_notice;
use crate::types::{
    ImageRow, ImageSource, ImageTag, ImageTagSource, Lang, LibraryImportMode, MediaType,
    ProgressEvent, ShareExportResult, ShareImportResult,
};
use crate::video::ffmpeg::get_video_meta;
use crate::video::frames::{decode_frames, encode_frames};
use crate::win32::dialog::pick_folder_dialog;
use crate::win32::drag::safe_external_url;

const MAX_SHARE_METADATA_BYTES: u64 = 64 * 1024 * 1024;
const MAX_SHARE_FRAME_TABLE_BYTES: usize = 2 * 1024 * 1024;
const MAX_SHARE_TIMESHEET_BYTES: usize = 512 * 1024;
const MAX_SHARE_FRAME_ROWS: usize = 4_000;
const MAX_REASONABLE_FPS: f64 = 120.0;
const MAX_REASONABLE_DIMENSION: i64 = 16_384;
const MAX_TEXT_LENGTH: usize = 500;
const MAX_MEMO_LENGTH: usize = 5000;

/// 2100-01-01T00:00:00Z in epoch ms (matches `new Date(2100, 0, 1).getTime()`).
const MAX_REASONABLE_CAPTURED_AT: i64 = 4_102_444_800_000;

pub fn is_valid_captured_at(val: i64) -> bool {
    val > 0 && val < MAX_REASONABLE_CAPTURED_AT
}

fn exact_safe_int(v: &Value) -> Option<i64> {
    if let Some(i) = v.as_i64() {
        return Some(i);
    }
    if let Some(f) = v.as_f64() {
        if f.is_finite() && f.fract() == 0.0 && f.abs() <= 9_007_199_254_740_991.0 {
            return Some(f as i64);
        }
    }
    None
}

fn is_safe_basename(s: &str) -> bool {
    if s.is_empty() || s.contains('/') || s.contains('\\') || s == "." || s == ".." {
        return false;
    }
    Path::new(s).file_name().and_then(|f| f.to_str()) == Some(s)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShareEntry {
    pub version: u32,
    pub file: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thumb: Option<String>,
    pub url: Option<String>,
    pub current_time: Option<f64>,
    pub title: Option<String>,
    pub tags: Vec<String>,
    pub memo: Option<String>,
    pub captured_at: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub original_captured_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub width: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub height: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub media_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration: Option<Option<f64>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fps: Option<Option<f64>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub frame_table_file: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ambiguous_frames: Option<Option<i32>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unreported_frames: Option<Option<i32>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timesheet: Option<String>,
}

/// Direct port of `buildShareEntry` in `app/src/main/ipc/share-entry.ts`.
pub fn build_share_entry(
    item: &ImageRow,
    manual_tags: Vec<String>,
    file: String,
    thumb: Option<String>,
    frame_table_file: Option<String>,
    timesheet: Option<String>,
) -> ShareEntry {
    let is_video = item.media_type == Some(MediaType::Video);
    let origin = match item.source {
        ImageSource::Capture => "capture".to_string(),
        ImageSource::Import => "import".to_string(),
    };
    ShareEntry {
        version: 2,
        file,
        thumb,
        url: item.url.clone(),
        current_time: item.current_time.map(|v| v.0),
        title: item.title.clone(),
        tags: manual_tags,
        memo: item.memo.clone(),
        captured_at: item.captured_at.0,
        origin: Some(origin),
        original_captured_at: item.original_captured_at.map(|v| v.0),
        width: item.width,
        height: item.height,
        media_type: if is_video {
            Some("video".to_string())
        } else {
            None
        },
        duration: if is_video {
            Some(item.duration.map(|v| v.0))
        } else {
            None
        },
        fps: if is_video {
            Some(item.fps.map(|v| v.0))
        } else {
            None
        },
        frame_table_file: if is_video {
            frame_table_file.clone()
        } else {
            None
        },
        ambiguous_frames: if is_video {
            Some(item.ambiguous_frames)
        } else {
            None
        },
        unreported_frames: if is_video {
            Some(item.unreported_frames)
        } else {
            None
        },
        timesheet: if is_video && frame_table_file.is_some() {
            timesheet
        } else {
            None
        },
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ParsedShareEntry {
    pub file: String,
    pub ext: String,
    pub thumb_file: Option<String>,
    pub thumb_ext: Option<String>,
    pub captured_at: i64,
    pub original_captured_at: Option<i64>,
    pub source: ImageSource,
    pub title: Option<String>,
    pub current_time: Option<f64>,
    pub url: Option<String>,
    pub tags: Vec<String>,
    pub memo: Option<String>,
    pub media_type: MediaType,
    pub fps: Option<f64>,
    pub width: Option<i32>,
    pub height: Option<i32>,
    pub frame_table_data: Option<String>,
    pub frame_table_file: Option<String>,
    pub ambiguous_frames: Option<i32>,
    pub timesheet_data: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ShareEntryParse {
    Skip,
    Error(String),
    Ok(ParsedShareEntry),
}

/// Direct port of `parseShareEntry` in `app/src/main/ipc/share-entry.ts`.
pub fn parse_share_entry(line: &str, now_ms: i64, mode: LibraryImportMode) -> ShareEntryParse {
    let preview: String = line.chars().take(50).collect();
    let parsed: Value = match serde_json::from_str(line) {
        Ok(v) => v,
        Err(_) => return ShareEntryParse::Error(format!("invalid JSON: {preview}")),
    };
    let Some(obj) = parsed.as_object() else {
        return ShareEntryParse::Error(format!("invalid entry: {preview}"));
    };

    let Some(raw_file) = obj.get("file").and_then(Value::as_str) else {
        return ShareEntryParse::Skip;
    };
    if raw_file.is_empty() {
        return ShareEntryParse::Skip;
    }
    if !is_safe_basename(raw_file) {
        return ShareEntryParse::Error(format!("unsafe filename: {raw_file}"));
    }

    let file_path = Path::new(raw_file);
    let is_video = is_video_ext(file_path);
    let is_image = is_image_ext(file_path);
    if !is_image && !is_video {
        return ShareEntryParse::Error(format!("unsupported extension: {raw_file}"));
    }
    let ext = file_path
        .extension()
        .and_then(|s| s.to_str())
        .map(|e| format!(".{}", e.to_ascii_lowercase()))
        .unwrap_or_default();

    let mut thumb_file = None;
    let mut thumb_ext = None;
    if let Some(raw_thumb) = obj.get("thumb").and_then(Value::as_str) {
        if !raw_thumb.is_empty() && is_safe_basename(raw_thumb) {
            let tp = Path::new(raw_thumb);
            let cand_ext = tp
                .extension()
                .and_then(|s| s.to_str())
                .map(|e| format!(".{}", e.to_ascii_lowercase()))
                .unwrap_or_else(|| ".png".to_string());
            if is_image_ext(Path::new(&format!("x{cand_ext}"))) {
                thumb_file = Some(raw_thumb.to_string());
                thumb_ext = Some(cand_ext);
            }
        }
    }

    let mut seen_tags = HashSet::new();
    let mut tags = Vec::new();
    if let Some(arr) = obj.get("tags").and_then(Value::as_array) {
        for item in arr {
            if let Some(s) = item.as_str() {
                if let Some(norm) = normalize_new_tag_name(s) {
                    if seen_tags.insert(norm.clone()) {
                        tags.push(norm);
                    }
                }
            }
        }
    }

    let sent_captured_at = obj
        .get("captured_at")
        .and_then(exact_safe_int)
        .filter(|&v| is_valid_captured_at(v));
    let sent_original = obj
        .get("original_captured_at")
        .and_then(exact_safe_int)
        .filter(|&v| is_valid_captured_at(v));
    let restore = mode == LibraryImportMode::Restore;

    let captured_at = if restore {
        sent_captured_at.unwrap_or(now_ms)
    } else {
        now_ms
    };
    let original_captured_at = if restore {
        sent_original
    } else {
        sent_original.or(sent_captured_at)
    };
    let source = if restore {
        if obj.get("origin").and_then(Value::as_str) == Some("import") {
            ImageSource::Import
        } else {
            ImageSource::Capture
        }
    } else {
        ImageSource::Import
    };

    let title = obj
        .get("title")
        .and_then(Value::as_str)
        .map(|s| s.chars().take(MAX_TEXT_LENGTH).collect::<String>())
        .filter(|s| !s.is_empty());
    let current_time = obj
        .get("current_time")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite());
    let url = obj.get("url").and_then(Value::as_str).map(String::from);
    let memo = obj
        .get("memo")
        .and_then(Value::as_str)
        .map(|s| s.chars().take(MAX_MEMO_LENGTH).collect::<String>())
        .filter(|s| !s.is_empty());

    let fps = if is_video {
        obj.get("fps")
            .and_then(Value::as_f64)
            .filter(|&v| v.is_finite() && v > 0.0 && v <= MAX_REASONABLE_FPS)
    } else {
        None
    };

    let width = obj
        .get("width")
        .and_then(exact_safe_int)
        .filter(|&v| v > 0 && v <= MAX_REASONABLE_DIMENSION)
        .map(|v| v as i32);
    let height = obj
        .get("height")
        .and_then(exact_safe_int)
        .filter(|&v| v > 0 && v <= MAX_REASONABLE_DIMENSION)
        .map(|v| v as i32);

    let frame_table_data = if is_video {
        obj.get("frame_table")
            .and_then(Value::as_str)
            .filter(|s| s.len() <= MAX_SHARE_FRAME_TABLE_BYTES)
            .map(String::from)
    } else {
        None
    };
    let frame_table_file = if is_video {
        obj.get("frame_table_file")
            .and_then(Value::as_str)
            .filter(|s| is_safe_basename(s) && s.ends_with(".frames.json"))
            .map(String::from)
    } else {
        None
    };
    let ambiguous_frames = if is_video {
        obj.get("ambiguous_frames")
            .and_then(exact_safe_int)
            .filter(|&v| (0..=1_000_000).contains(&v))
            .map(|v| v as i32)
    } else {
        None
    };
    let timesheet_data = if is_video {
        obj.get("timesheet")
            .and_then(Value::as_str)
            .filter(|s| s.len() <= MAX_SHARE_TIMESHEET_BYTES)
            .map(String::from)
    } else {
        None
    };

    ShareEntryParse::Ok(ParsedShareEntry {
        file: raw_file.to_string(),
        ext,
        thumb_file,
        thumb_ext,
        captured_at,
        original_captured_at,
        source,
        title,
        current_time,
        url,
        tags,
        memo,
        media_type: if is_video {
            MediaType::Video
        } else {
            MediaType::Image
        },
        fps,
        width,
        height,
        frame_table_data,
        frame_table_file,
        ambiguous_frames,
        timesheet_data,
    })
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn create_unique_export_dir(parent: &Path, timestamp: i64) -> Result<PathBuf, String> {
    let base = format!("shiori_export_{}", format_date_for_filename(timestamp));
    for n in 0usize.. {
        let name = if n == 0 {
            base.clone()
        } else {
            format!("{base}_{n}")
        };
        let candidate = parent.join(name);
        match std::fs::create_dir(&candidate) {
            Ok(()) => return Ok(candidate),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(format!("Failed to create export dir: {err}")),
        }
    }
    unreachable!()
}

/// Exports the entire library as a portable `shiori_export_<date>/` bundle (`images/`, `frames/`,
/// `metadata.jsonl`). Direct port of `CH.shareExport` in `app/src/main/ipc/ipc-share.ts`.
pub fn run_share_export(
    app: &AppHandle,
    db: &ShioriDb,
    settings_store: &SettingsStore,
    busy: &BusyTasks,
    task: &ExclusiveTask,
    owner_hwnd: Option<isize>,
) -> Result<ShareExportResult, String> {
    let Some(run) = task.try_begin(Some((busy, BusyTaskKind::Export))) else {
        return Ok(ShareExportResult {
            canceled: true,
            count: None,
            path: None,
        });
    };

    let settings = settings_store.get();
    let title = match settings.language {
        Lang::Ja => "エクスポート先フォルダを選択",
        Lang::En => "Choose a folder to export to",
    };
    let Some(parent_dir) = pick_folder_dialog(title, None, owner_hwnd) else {
        return Ok(ShareExportResult {
            canceled: true,
            count: None,
            path: None,
        });
    };
    run.clear_cancel();

    let dest_dir = create_unique_export_dir(&parent_dir, now_ms())?;
    let images_dir = dest_dir.join("images");
    let frames_dir = dest_dir.join("frames");
    std::fs::create_dir_all(&images_dir).map_err(|e| e.to_string())?;
    std::fs::create_dir_all(&frames_dir).map_err(|e| e.to_string())?;

    let items = db.list_images_for_export()?;
    let allowed_bases = db.paths.allowed_media_bases(&settings);
    let total = items.len();

    let _ = app.emit(
        "shiori://export-progress",
        ProgressEvent {
            current: 0,
            total: total as i32,
        },
    );
    let mut throttle = ProgressThrottle::new(total);

    let mut lines: Vec<String> = Vec::new();
    let mut count: i32 = 0;

    for (i, (item, manual_tags)) in items.into_iter().enumerate() {
        if run.is_canceled() {
            break;
        }
        let emit_progress = |done: usize, thr: &mut ProgressThrottle| {
            if thr.should_send(done) {
                let _ = app.emit(
                    "shiori://export-progress",
                    ProgressEvent {
                        current: done as i32,
                        total: total as i32,
                    },
                );
            }
        };

        let Some(src) = db.resolve_media_path(item.id.0, "media", &allowed_bases) else {
            emit_progress(i + 1, &mut throttle);
            continue;
        };
        if !src.is_file() {
            emit_progress(i + 1, &mut throttle);
            continue;
        }

        let base_name = src
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("file.png");
        let filename = unique_export_filename(&images_dir, base_name);
        if let Err(err) = std::fs::copy(&src, images_dir.join(&filename)) {
            crate::system::diag_log::log_error(&format!("[share:export] copy failed {}: {err}", src.display()));
            emit_progress(i + 1, &mut throttle);
            continue;
        }

        let mut thumb_filename: Option<String> = None;
        if let Some(ref tp) = item.thumb_path {
            if let Some(thumb_src) = db
                .paths
                .resolve_safe_media_path(Path::new(tp), &allowed_bases)
                .filter(|p| p.is_file())
            {
                if let Some(tb) = thumb_src.file_name().and_then(|s| s.to_str()) {
                    let tf = unique_export_filename(&images_dir, tb);
                    if std::fs::copy(&thumb_src, images_dir.join(&tf)).is_ok() {
                        thumb_filename = Some(tf);
                    }
                }
            }
        }

        let mut frame_table_file: Option<String> = None;
        if item.media_type == Some(MediaType::Video) {
            if let Some(frames) = db.get_video_frames(item.id.0) {
                let ftf = format!("{filename}.frames.json");
                if std::fs::write(frames_dir.join(&ftf), encode_frames(&frames)).is_ok() {
                    frame_table_file = Some(ftf);
                }
            }
        }

        let timesheet = if frame_table_file.is_some() {
            db.get_timesheet(item.id.0).ok().flatten()
        } else {
            None
        };

        let entry = build_share_entry(
            &item,
            manual_tags,
            filename,
            thumb_filename,
            frame_table_file,
            timesheet,
        );
        if let Ok(line) = serde_json::to_string(&entry) {
            lines.push(line);
            count += 1;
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

    // Always write valid metadata.jsonl for everything copied so far (even if canceled mid-way)
    std::fs::write(dest_dir.join("metadata.jsonl"), lines.join("\n"))
        .map_err(|e| format!("Failed to write metadata.jsonl: {e}"))?;

    Ok(ShareExportResult {
        canceled: run.is_canceled(),
        count: Some(count),
        path: Some(dest_dir.to_string_lossy().to_string()),
    })
}

/// Imports a portable Shiori export bundle in `restore` or `receive` mode.
/// Direct port of `CH.shareImport` in `app/src/main/ipc/ipc-share.ts`.
#[allow(clippy::too_many_arguments)]
pub fn run_share_import(
    app: &AppHandle,
    db: &ShioriDb,
    settings_store: &SettingsStore,
    ffmpeg_path: &Path,
    busy: &BusyTasks,
    task: &ExclusiveTask,
    owner_hwnd: Option<isize>,
    mode: LibraryImportMode,
) -> ShareImportResult {
    let Some(run) = task.try_begin(Some((busy, BusyTaskKind::LibraryImport))) else {
        return ShareImportResult {
            canceled: true,
            count: None,
            errors: None,
        };
    };

    let settings = settings_store.get();
    let lang = settings.language;
    let title = match lang {
        Lang::Ja => "インポートするフォルダを選択",
        Lang::En => "Choose a folder to import",
    };
    let Some(src_dir) = pick_folder_dialog(title, None, owner_hwnd) else {
        return ShareImportResult {
            canceled: true,
            count: None,
            errors: None,
        };
    };
    run.clear_cancel();

    let metadata_path = src_dir.join("metadata.jsonl");
    let content = match std::fs::metadata(&metadata_path) {
        Ok(meta) => {
            if !meta.is_file() || meta.len() > MAX_SHARE_METADATA_BYTES {
                let mb = MAX_SHARE_METADATA_BYTES / (1024 * 1024);
                let msg = match lang {
                    Lang::Ja => format!("metadata.jsonl が大きすぎます（上限{mb}MB）"),
                    Lang::En => format!("metadata.jsonl is too large ({mb} MB limit)"),
                };
                return ShareImportResult {
                    canceled: false,
                    count: Some(0),
                    errors: Some(vec![msg]),
                };
            }
            match std::fs::read_to_string(&metadata_path) {
                Ok(s) => s,
                Err(_) => {
                    let msg = match lang {
                        Lang::Ja => "metadata.jsonl が見つかりません".to_string(),
                        Lang::En => "metadata.jsonl not found".to_string(),
                    };
                    return ShareImportResult {
                        canceled: false,
                        count: Some(0),
                        errors: Some(vec![msg]),
                    };
                }
            }
        }
        Err(_) => {
            let msg = match lang {
                Lang::Ja => "metadata.jsonl が見つかりません".to_string(),
                Lang::En => "metadata.jsonl not found".to_string(),
            };
            return ShareImportResult {
                canceled: false,
                count: Some(0),
                errors: Some(vec![msg]),
            };
        }
    };

    let lines: Vec<&str> = content
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let total = lines.len();

    let _ = app.emit(
        "shiori://share-import-progress",
        ProgressEvent {
            current: 0,
            total: total as i32,
        },
    );
    let mut throttle = ProgressThrottle::new(total);

    let mut count: i32 = 0;
    let mut errors: Vec<String> = Vec::new();

    for (i, line) in lines.into_iter().enumerate() {
        if run.is_canceled() {
            break;
        }
        let parsed = match parse_share_entry(line, now_ms(), mode) {
            ShareEntryParse::Skip => {
                if throttle.should_send(i + 1) {
                    let _ = app.emit(
                        "shiori://share-import-progress",
                        ProgressEvent {
                            current: (i + 1) as i32,
                            total: total as i32,
                        },
                    );
                }
                continue;
            }
            ShareEntryParse::Error(err) => {
                errors.push(err);
                if throttle.should_send(i + 1) {
                    let _ = app.emit(
                        "shiori://share-import-progress",
                        ProgressEvent {
                            current: (i + 1) as i32,
                            total: total as i32,
                        },
                    );
                }
                continue;
            }
            ShareEntryParse::Ok(entry) => entry,
        };

        let src_file = src_dir.join("images").join(&parsed.file);
        let Ok(src_meta) = std::fs::metadata(&src_file) else {
            errors.push(format!("file not found: {}", parsed.file));
            if throttle.should_send(i + 1) {
                let _ = app.emit(
                    "shiori://share-import-progress",
                    ProgressEvent {
                        current: (i + 1) as i32,
                        total: total as i32,
                    },
                );
            }
            continue;
        };
        if src_meta.len() > MAX_MEDIA_FILE_BYTES {
            errors.push(format!("file too large: {}", parsed.file));
            if throttle.should_send(i + 1) {
                let _ = app.emit(
                    "shiori://share-import-progress",
                    ProgressEvent {
                        current: (i + 1) as i32,
                        total: total as i32,
                    },
                );
            }
            continue;
        }

        let ts = now_ms();
        let Ok(dir) = db.paths.ensure_capture_sub_dir(&settings, parsed.captured_at) else {
            errors.push(format!("import failed: {}", parsed.file));
            if throttle.should_send(i + 1) {
                let _ = app.emit(
                    "shiori://share-import-progress",
                    ProgressEvent {
                        current: (i + 1) as i32,
                        total: total as i32,
                    },
                );
            }
            continue;
        };
        let dest_file = dir.join(capture_file_name(ts, &parsed.ext));

        let mut thumb_dest: Option<PathBuf> = None;
        if let (Some(ref tf), Some(ref text)) = (&parsed.thumb_file, &parsed.thumb_ext) {
            let src_thumb = src_dir.join("images").join(tf);
            if src_thumb.is_file() {
                let dest_t = thumb_path_for(&db.paths, &dest_file, text);
                if std::fs::create_dir_all(&db.paths.thumbnails_dir).is_ok()
                    && std::fs::copy(&src_thumb, &dest_t).is_ok()
                {
                    thumb_dest = Some(dest_t);
                }
            }
        }

        if std::fs::copy(&src_file, &dest_file).is_err() {
            errors.push(format!("copy failed: {}", parsed.file));
            if let Some(ref td) = thumb_dest {
                let _ = std::fs::remove_file(td);
            }
            if throttle.should_send(i + 1) {
                let _ = app.emit(
                    "shiori://share-import-progress",
                    ProgressEvent {
                        current: (i + 1) as i32,
                        total: total as i32,
                    },
                );
            }
            continue;
        }

        let mut duration: Option<f64> = None;
        let mut fps = parsed.fps;
        if parsed.media_type == MediaType::Video {
            if thumb_dest.is_none() {
                let tf = thumb_path_for(&db.paths, &dest_file, ".png");
                if extract_video_thumb(ffmpeg_path, &dest_file, &tf).is_ok() {
                    thumb_dest = Some(tf);
                }
            }
            if let Ok(meta) = get_video_meta(ffmpeg_path, &dest_file) {
                duration = meta.duration;
                if fps.is_none() {
                    fps = meta.fps;
                }
            }
            if let Some(err) = import_duration_error(duration, &parsed.file) {
                errors.push(err);
                let _ = std::fs::remove_file(&dest_file);
                if let Some(ref td) = thumb_dest {
                    let _ = std::fs::remove_file(td);
                }
                if throttle.should_send(i + 1) {
                    let _ = app.emit(
                        "shiori://share-import-progress",
                        ProgressEvent {
                            current: (i + 1) as i32,
                            total: total as i32,
                        },
                    );
                }
                continue;
            }
        }

        let clean_url = parsed.url.as_deref().and_then(safe_external_url);
        let thumb_str = thumb_dest.as_ref().map(|p| p.to_string_lossy().to_string());
        let media_type_str = match parsed.media_type {
            MediaType::Video => "video",
            MediaType::Image => "image",
        };

        let new_id = match db.insert_media_full(
            &dest_file.to_string_lossy(),
            parsed.captured_at,
            parsed.original_captured_at,
            parsed.title.as_deref(),
            parsed.current_time,
            clean_url.as_deref(),
            parsed.width,
            parsed.height,
            parsed.memo.as_deref(),
            media_type_str,
            duration,
            fps,
            thumb_str.as_deref(),
            parsed.source,
        ) {
            Ok(id) => id,
            Err(_) => {
                let _ = std::fs::remove_file(&dest_file);
                if let Some(ref td) = thumb_dest {
                    let _ = std::fs::remove_file(td);
                }
                errors.push(format!("insert failed: {}", parsed.file));
                if throttle.should_send(i + 1) {
                    let _ = app.emit(
                        "shiori://share-import-progress",
                        ProgressEvent {
                            current: (i + 1) as i32,
                            total: total as i32,
                        },
                    );
                }
                continue;
            }
        };

        if !parsed.tags.is_empty() {
            let tag_items: Vec<ImageTag> = parsed
                .tags
                .iter()
                .map(|name| ImageTag {
                    name: name.clone(),
                    source: ImageTagSource::Manual,
                })
                .collect();
            if db.add_tags_for_image(new_id, &tag_items).is_err() {
                let msg = match lang {
                    Lang::Ja => "タグを保存できませんでした。撮ったものは保存されています。",
                    Lang::En => "Could not save the tags. The capture itself was saved.",
                };
                emit_or_queue_notice(app, "warning", msg, false);
            }
        }

        // Restore v2 frame table & timesheet (best-effort)
        let mut frame_table_data = parsed.frame_table_data;
        if frame_table_data.is_none() {
            if let Some(ref ftf) = parsed.frame_table_file {
                let ft_path = src_dir.join("frames").join(ftf);
                if let Ok(st) = std::fs::metadata(&ft_path) {
                    if st.is_file() && st.len() <= MAX_SHARE_FRAME_TABLE_BYTES as u64 {
                        frame_table_data = std::fs::read_to_string(&ft_path).ok();
                    }
                }
            }
        }
        if let Some(ref data) = frame_table_data {
            if let Some(frames) = decode_frames(data) {
                if frames.len() <= MAX_SHARE_FRAME_ROWS {
                    if db
                        .restore_video_frames(new_id, &frames, parsed.ambiguous_frames)
                        .is_ok()
                    {
                        if let Some(ref ts_raw) = parsed.timesheet_data {
                            let clean_ts = sanitize_timesheet_json_max_frame(ts_raw, frames.len());
                            if clean_ts != "[]" {
                                let _ = db.save_timesheet(new_id, &clean_ts);
                            }
                        }
                    }
                }
            }
        }

        count += 1;

        if throttle.should_send(i + 1) {
            let _ = app.emit(
                "shiori://share-import-progress",
                ProgressEvent {
                    current: (i + 1) as i32,
                    total: total as i32,
                },
            );
        }
    }

    ShareImportResult {
        canceled: run.is_canceled(),
        count: Some(count),
        errors: Some(errors),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{FiniteF64, JsInt};

    const NOW: i64 = 1_700_000_000_000;

    #[test]
    fn parse_share_entry_matches_share_entry_test_ts() {
        assert!(matches!(
            parse_share_entry("{not json", NOW, LibraryImportMode::Receive),
            ShareEntryParse::Error(ref e) if e.contains("invalid JSON")
        ));
        for non_obj in ["null", "123", "[]"] {
            assert!(matches!(
                parse_share_entry(non_obj, NOW, LibraryImportMode::Receive),
                ShareEntryParse::Error(ref e) if e.contains("invalid entry")
            ));
        }
        for skip in [r#"{"version":1}"#, r#"{"file":""}"#, r#"{"file":123}"#] {
            assert_eq!(
                parse_share_entry(skip, NOW, LibraryImportMode::Receive),
                ShareEntryParse::Skip
            );
        }
        assert!(matches!(
            parse_share_entry(r#"{"file":"../../etc/passwd.png"}"#, NOW, LibraryImportMode::Receive),
            ShareEntryParse::Error(ref e) if e.contains("unsafe filename")
        ));
        assert!(matches!(
            parse_share_entry(r#"{"file":"note.txt"}"#, NOW, LibraryImportMode::Receive),
            ShareEntryParse::Error(ref e) if e.contains("unsupported extension")
        ));

        // Roundtrip video with frame_table_file + timesheet in receive & restore modes
        let item = ImageRow {
            id: JsInt(1),
            filepath: "C:\\clip.webm".to_string(),
            captured_at: JsInt(1_600_000_000_000),
            original_captured_at: Some(1_500_000_000_000).map(JsInt),
            title: Some("Title".to_string()),
            current_time: Some(FiniteF64(12.5)),
            url: Some("https://example.com/watch".to_string()),
            memo: Some("memo".to_string()),
            media_type: Some(MediaType::Video),
            duration: Some(FiniteF64(10.0)),
            fps: Some(FiniteF64(23.976)),
            width: Some(1280),
            height: Some(720),
            uncaptured_frames: None,
            ambiguous_frames: Some(3),
            source_frames: None,
            unreported_frames: Some(1),
            misaligned_frames: None,
            anime_missing_frames: None,
            thumb_path: None,
            source: ImageSource::Import,
        };
        let entry = build_share_entry(
            &item,
            vec!["Tag One".to_string(), "tag_one".to_string()],
            "clip.webm".to_string(),
            Some("clip.png".to_string()),
            Some("clip.webm.frames.json".to_string()),
            Some(r#"[[0,"1"],[3]]"#.to_string()),
        );
        let json_line = serde_json::to_string(&entry).unwrap();

        let ShareEntryParse::Ok(recv) = parse_share_entry(&json_line, NOW, LibraryImportMode::Receive) else {
            panic!("expected Ok");
        };
        assert_eq!(recv.captured_at, NOW);
        assert_eq!(recv.original_captured_at, Some(1_500_000_000_000));
        assert_eq!(recv.source, ImageSource::Import);
        assert_eq!(recv.tags, vec!["tag_one"]);
        assert_eq!(recv.frame_table_file.as_deref(), Some("clip.webm.frames.json"));
        assert_eq!(recv.timesheet_data.as_deref(), Some(r#"[[0,"1"],[3]]"#));

        let ShareEntryParse::Ok(restored) = parse_share_entry(&json_line, NOW, LibraryImportMode::Restore) else {
            panic!("expected Ok");
        };
        assert_eq!(restored.captured_at, 1_600_000_000_000);
        assert_eq!(restored.original_captured_at, Some(1_500_000_000_000));
        assert_eq!(restored.source, ImageSource::Import);

        // No timesheet emitted when frame_table_file is absent
        let no_ft = build_share_entry(&item, vec![], "clip.webm".to_string(), None, None, Some("[[0]]".to_string()));
        assert!(no_ft.timesheet.is_none());

        // Path traversal thumb ignored silently
        let ShareEntryParse::Ok(bad_thumb) = parse_share_entry(
            r#"{"file":"a.png","thumb":"../evil.jpg"}"#,
            NOW,
            LibraryImportMode::Receive,
        ) else {
            panic!("expected Ok");
        };
        assert!(bad_thumb.thumb_file.is_none());
    }
}
