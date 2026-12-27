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
use crate::system::diag_log::log_warn;
use crate::system::paths::{capture_file_name, is_image_ext, is_video_ext, MAX_MEDIA_FILE_BYTES};
use crate::system::settings::SettingsStore;
use crate::system::tasks::{
    format_date_for_filename, import_duration_error, unique_export_filename, ExclusiveTask,
    ProgressThrottle,
};
use crate::types::{
    ImageRow, ImageSource, ImageTag, ImageTagSource, Lang, LibraryImportMode, MediaType,
    ProgressEvent, ShareExportResult, ShareImportResult,
};
use crate::video::ffmpeg::get_video_meta;
use crate::video::frames::{decode_frames, read_unusable_frames, read_unusable_reason};
use crate::win32::dialog::pick_folder_dialog;
use crate::win32::drag::safe_external_url;
use sha2::{Digest, Sha256};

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

fn digest(data: &[u8]) -> String {
    format!("{:x}", Sha256::digest(data))
}

// Publish only after the copy has been flushed and read back. This also
// catches same-size damage when restoring a bundle from removable storage.
fn copy_checked(src: &Path, dst: &Path, expected: Option<&str>) -> Result<String, String> {
    let run = || -> std::io::Result<String> {
        use std::io::{Read, Write};
        let mut input = std::fs::File::open(src)?;
        let size = input.metadata()?.len();
        if size == 0 || size > MAX_MEDIA_FILE_BYTES {
            return Err(std::io::Error::other("invalid media size"));
        }
        let mut tmp = tempfile::NamedTempFile::new_in(dst.parent().unwrap())?;
        let mut hash = Sha256::new();
        let mut buf = vec![0; 256 * 1024];
        loop {
            let n = input.read(&mut buf)?;
            if n == 0 {
                break;
            }
            tmp.write_all(&buf[..n])?;
            hash.update(&buf[..n]);
        }
        tmp.as_file().sync_all()?;
        let actual = format!("{:x}", hash.finalize());
        if tmp.as_file().metadata()?.len() != size
            || expected.is_some_and(|e| e != actual)
            || !crate::system::updater::verify_file_sha256(tmp.path(), &actual)
        {
            return Err(std::io::Error::other("media verification failed"));
        }
        tmp.persist_noclobber(dst).map_err(|e| e.error)?;
        Ok(actual)
    };
    run().map_err(|e| format!("{}: {e}", src.display()))
}

fn publish_text(path: &Path, data: &str) -> Result<(), String> {
    use std::io::Write;
    let mut tmp =
        tempfile::NamedTempFile::new_in(path.parent().unwrap()).map_err(|e| e.to_string())?;
    tmp.write_all(data.as_bytes())
        .and_then(|_| tmp.as_file().sync_all())
        .map_err(|e| e.to_string())?;
    if std::fs::read(tmp.path()).map_err(|e| e.to_string())? != data.as_bytes() {
        return Err(format!("verification failed: {}", path.display()));
    }
    tmp.persist_noclobber(path).map_err(|e| e.to_string())?;
    Ok(())
}

fn checked_edits(frames: Option<&str>, sheet: Option<&str>) -> Result<Option<String>, String> {
    let Some(data) = frames else {
        return if sheet.is_some() {
            Err("missing frame table".into())
        } else {
            Ok(None)
        };
    };
    if data.len() > MAX_SHARE_FRAME_TABLE_BYTES {
        return Err("frame table too large".into());
    }
    let table = decode_frames(data)
        .or_else(|| read_unusable_reason(data).and_then(|_| read_unusable_frames(data)))
        .filter(|t| t.len() <= MAX_SHARE_FRAME_ROWS)
        .ok_or("invalid frame table")?;
    let Some(raw) = sheet else { return Ok(None) };
    if raw.len() > MAX_SHARE_TIMESHEET_BYTES {
        return Err("timesheet too large".into());
    }
    crate::db::timesheet::validate_marks(raw)?;
    let clean = sanitize_timesheet_json_max_frame(raw, table.len());
    let original: Vec<Value> = serde_json::from_str(raw).map_err(|_| "invalid timesheet")?;
    let saved: Vec<Value> = serde_json::from_str(&clean).map_err(|_| "invalid timesheet")?;
    if original.len() != saved.len() {
        return Err("timesheet marks out of range or invalid".into());
    }
    Ok(Some(clean))
}

fn load_edits(
    src_dir: &Path,
    parsed: &ParsedShareEntry,
    json: &Value,
) -> Result<(Option<String>, Option<String>), String> {
    for (key, valid) in [
        ("frame_table", parsed.frame_table_data.is_some()),
        ("frame_table_file", parsed.frame_table_file.is_some()),
        ("timesheet", parsed.timesheet_data.is_some()),
    ] {
        if !valid && json.get(key).is_some_and(|v| !v.is_null()) {
            return Err(format!("invalid {key}"));
        }
    }
    let data = if let Some(name) = &parsed.frame_table_file {
        let path = src_dir.join("frames").join(name);
        let meta = std::fs::metadata(&path).map_err(|e| e.to_string())?;
        if !meta.is_file() || meta.len() > MAX_SHARE_FRAME_TABLE_BYTES as u64 {
            return Err("invalid frame table file".into());
        }
        Some(std::fs::read_to_string(path).map_err(|e| e.to_string())?)
    } else {
        parsed.frame_table_data.clone()
    };
    if let Some(hash) = json.get("frames_sha256").and_then(Value::as_str) {
        if data.as_ref().is_none_or(|d| digest(d.as_bytes()) != hash) {
            return Err("frame table verification failed".into());
        }
    }
    let sheet = checked_edits(data.as_deref(), parsed.timesheet_data.as_deref())?;
    Ok((data, sheet))
}

fn bundle_duration_error(duration: Option<f64>, name: &str, json: &Value) -> Option<String> {
    // Older replays included the previous keyframe. Only accept the extra
    // buffer margin for a captured clip matching its recorded duration.
    if let (Some(actual), Some(recorded)) = (duration, json["duration"].as_f64()) {
        if json["origin"] == "capture"
            && actual > 30.5
            && actual <= 34.5
            && (actual - recorded).abs() <= 0.5
        {
            return None;
        }
    }
    import_duration_error(duration, name)
}

fn verify_metadata(dir: &Path, content: &str) -> Result<(), String> {
    let path = dir.join("metadata.sha256");
    if path.try_exists().map_err(|e| e.to_string())?
        && std::fs::read_to_string(path)
            .map_err(|e| e.to_string())?
            .trim()
            != digest(content.as_bytes())
    {
        return Err("metadata.jsonl verification failed".into());
    }
    Ok(())
}

/// IDs whose original cannot be read now, and the number of items that can be exported.
fn find_missing_originals(
    db: &ShioriDb,
    settings: &crate::types::Settings,
) -> Result<(HashSet<i64>, usize), String> {
    let bases = db
        .paths
        .canonicalize_allowed_bases(&db.paths.allowed_media_bases(settings));
    let items = db.list_image_paths()?;
    let missing: HashSet<i64> = items
        .iter()
        .map(|(id, _)| *id)
        .filter(|&id| {
            !db.resolve_media_path_canonical(id, "media", &bases)
                .is_some_and(|p| p.is_file())
        })
        .collect();
    let exportable = items.len() - missing.len();
    Ok((missing, exportable))
}

/// Exports the entire library as a portable `shiori_export_<date>/` bundle (`images/`, `frames/`,
/// `metadata.jsonl`). Direct port of `CH.shareExport` in `app/src/main/ipc/ipc-share.ts`.
/// Whether the user still has to be asked before exporting: nothing would be left to write, or
/// more originals are missing than the number the user agreed to leave out (0 = never asked).
fn must_ask_about_missing(missing: usize, exportable: usize, agreed_missing: u32) -> bool {
    missing > 0 && (exportable == 0 || missing > agreed_missing as usize)
}

pub fn run_share_export(
    app: &AppHandle,
    db: &ShioriDb,
    settings_store: &SettingsStore,
    busy: &BusyTasks,
    task: &ExclusiveTask,
    owner_hwnd: Option<isize>,
    agreed_missing: u32,
) -> Result<ShareExportResult, String> {
    let canceled = || ShareExportResult {
        canceled: true,
        missing: None,
        exportable: None,
        count: None,
        path: None,
    };
    let Some(run) = task.try_begin(Some((busy, BusyTaskKind::Export))) else {
        return Ok(canceled());
    };

    let settings = settings_store.get();
    // Ask before writing anything. The caller retries with the number the user agreed to
    // leave out, and is asked again if more have gone missing since.
    let (missing, exportable) = find_missing_originals(db, &settings)?;
    if must_ask_about_missing(missing.len(), exportable, agreed_missing) {
        log_warn(&format!(
            "[share:export] {} original(s) unavailable, {exportable} exportable",
            missing.len()
        ));
        return Ok(ShareExportResult {
            canceled: false,
            missing: Some(missing.len() as i32),
            exportable: Some(exportable as i32),
            count: None,
            path: None,
        });
    }
    let title = match settings.language {
        Lang::Ja => "エクスポート先フォルダを選択",
        Lang::En => "Choose a folder to export to",
    };
    let Some(parent_dir) = pick_folder_dialog(title, None, owner_hwnd) else {
        return Ok(canceled());
    };
    run.clear_cancel();

    export_to(&parent_dir, db, &settings, &run, &missing, |event| {
        let _ = app.emit("shiori://export-progress", event);
    })
}

fn export_to(
    parent_dir: &Path,
    db: &ShioriDb,
    settings: &crate::types::Settings,
    run: &crate::system::tasks::ExclusiveTaskRun,
    // Only what the user agreed to leave out. Anything else that goes missing still fails.
    skip: &HashSet<i64>,
    progress: impl Fn(ProgressEvent),
) -> Result<ShareExportResult, String> {
    let dest_dir = create_unique_export_dir(parent_dir, now_ms())?;
    let images_dir = dest_dir.join("images");
    let frames_dir = dest_dir.join("frames");
    std::fs::create_dir_all(&images_dir).map_err(|e| e.to_string())?;
    std::fs::create_dir_all(&frames_dir).map_err(|e| e.to_string())?;

    let mut items = db.list_images_for_export()?;
    items.retain(|(item, _)| !skip.contains(&item.id.0));
    let allowed_bases = db.paths.allowed_media_bases(settings);
    let total = items.len();

    progress(ProgressEvent {
        current: 0,
        total: total as i32,
    });
    let mut throttle = ProgressThrottle::new(total);

    let mut lines: Vec<String> = Vec::new();
    let mut count: i32 = 0;

    for (i, (item, manual_tags)) in items.into_iter().enumerate() {
        if run.is_canceled() {
            break;
        }
        let src = db
            .resolve_media_path(item.id.0, "media", &allowed_bases)
            .ok_or_else(|| format!("Original unavailable (id {})", item.id.0))?;
        let base_name = src
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("file.png");
        let filename = unique_export_filename(&images_dir, base_name);
        let media_hash = copy_checked(&src, &images_dir.join(&filename), None)?;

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

        let (data, timesheet) = db.export_edits(item.id.0)?;
        let timesheet = checked_edits(data.as_deref(), timesheet.as_deref())?;
        let mut frame_table_file = None;
        if let Some(raw) = &data {
            if item.media_type != Some(MediaType::Video) {
                return Err("unexpected frame data".into());
            }
            let name = format!("{filename}.frames.json");
            publish_text(&frames_dir.join(&name), raw)?;
            frame_table_file = Some(name);
        }
        let entry = build_share_entry(
            &item,
            manual_tags,
            filename,
            thumb_filename,
            frame_table_file,
            timesheet,
        );
        let mut json = serde_json::to_value(entry).map_err(|e| e.to_string())?;
        json["media_sha256"] = Value::String(media_hash);
        if let Some(raw) = data {
            json["frames_sha256"] = Value::String(digest(raw.as_bytes()));
        }
        lines.push(serde_json::to_string(&json).map_err(|e| e.to_string())?);
        count += 1;

        if throttle.should_send(i + 1) {
            progress(ProgressEvent {
                current: (i + 1) as i32,
                total: total as i32,
            });
        }
    }

    // The manifest is the last file published. An interrupted export cannot
    // appear as a complete backup, even if the app exits during this write.
    let content = lines.join("\n");
    if content.len() > MAX_SHARE_METADATA_BYTES as usize {
        return Err("metadata.jsonl too large".into());
    }
    let canceled = run.is_canceled();
    if canceled {
        publish_text(&dest_dir.join("metadata.partial.jsonl"), &content)?;
    } else {
        publish_text(
            &dest_dir.join("metadata.sha256"),
            &digest(content.as_bytes()),
        )?;
        publish_text(&dest_dir.join("metadata.jsonl"), &content)?;
    }

    Ok(ShareExportResult {
        canceled,
        missing: None,
        exportable: None,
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

    import_from(
        &src_dir,
        db,
        &settings,
        ffmpeg_path,
        &run,
        mode,
        |event| {
            let _ = app.emit("shiori://share-import-progress", event);
        },
        |id| super::import_ocr::enqueue(app, id),
    )
}

#[allow(clippy::too_many_arguments)]
fn import_from(
    src_dir: &Path,
    db: &ShioriDb,
    settings: &crate::types::Settings,
    ffmpeg_path: &Path,
    run: &crate::system::tasks::ExclusiveTaskRun,
    mode: LibraryImportMode,
    progress: impl Fn(ProgressEvent),
    index_image: impl Fn(i64),
) -> ShareImportResult {
    let lang = settings.language;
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

    if let Err(err) = verify_metadata(src_dir, &content) {
        return ShareImportResult {
            canceled: false,
            count: Some(0),
            errors: Some(vec![err]),
        };
    }
    let lines: Vec<&str> = content
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let total = lines.len();

    progress(ProgressEvent {
        current: 0,
        total: total as i32,
    });
    let mut throttle = ProgressThrottle::new(total);

    let mut count: i32 = 0;
    let mut errors: Vec<String> = Vec::new();

    for (i, line) in lines.into_iter().enumerate() {
        if run.is_canceled() {
            break;
        }
        let parsed = match parse_share_entry(line, now_ms(), mode) {
            ShareEntryParse::Skip => {
                errors.push(format!("invalid entry at line {}", i + 1));
                if throttle.should_send(i + 1) {
                    progress(ProgressEvent {
                        current: (i + 1) as i32,
                        total: total as i32,
                    });
                }
                continue;
            }
            ShareEntryParse::Error(err) => {
                errors.push(err);
                if throttle.should_send(i + 1) {
                    progress(ProgressEvent {
                        current: (i + 1) as i32,
                        total: total as i32,
                    });
                }
                continue;
            }
            ShareEntryParse::Ok(entry) => entry,
        };

        let json: Value = serde_json::from_str(line).expect("already parsed by parse_share_entry");
        let (frame_data, timesheet) = match load_edits(src_dir, &parsed, &json) {
            Ok(edits) => edits,
            Err(err) => {
                errors.push(format!("{}: {err}", parsed.file));
                if throttle.should_send(i + 1) {
                    progress(ProgressEvent {
                        current: (i + 1) as i32,
                        total: total as i32,
                    });
                }
                continue;
            }
        };
        let src_file = src_dir.join("images").join(&parsed.file);
        let Ok(src_meta) = std::fs::metadata(&src_file) else {
            errors.push(format!("file not found: {}", parsed.file));
            if throttle.should_send(i + 1) {
                progress(ProgressEvent {
                    current: (i + 1) as i32,
                    total: total as i32,
                });
            }
            continue;
        };
        if src_meta.len() > MAX_MEDIA_FILE_BYTES {
            errors.push(format!("file too large: {}", parsed.file));
            if throttle.should_send(i + 1) {
                progress(ProgressEvent {
                    current: (i + 1) as i32,
                    total: total as i32,
                });
            }
            continue;
        }

        let ts = now_ms();
        let Ok(dir) = db
            .paths
            .ensure_capture_sub_dir(settings, parsed.captured_at)
        else {
            errors.push(format!("import failed: {}", parsed.file));
            if throttle.should_send(i + 1) {
                progress(ProgressEvent {
                    current: (i + 1) as i32,
                    total: total as i32,
                });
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

        if let Err(err) = copy_checked(
            &src_file,
            &dest_file,
            json.get("media_sha256").and_then(Value::as_str),
        ) {
            errors.push(format!("{}: {err}", parsed.file));
            if let Some(ref td) = thumb_dest {
                let _ = std::fs::remove_file(td);
            }
            if throttle.should_send(i + 1) {
                progress(ProgressEvent {
                    current: (i + 1) as i32,
                    total: total as i32,
                });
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
            if let Some(err) = bundle_duration_error(duration, &parsed.file, &json) {
                errors.push(err);
                let _ = std::fs::remove_file(&dest_file);
                if let Some(ref td) = thumb_dest {
                    let _ = std::fs::remove_file(td);
                }
                if throttle.should_send(i + 1) {
                    progress(ProgressEvent {
                        current: (i + 1) as i32,
                        total: total as i32,
                    });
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

        let tags: Vec<_> = parsed
            .tags
            .iter()
            .map(|name| ImageTag {
                name: name.clone(),
                source: ImageTagSource::Manual,
            })
            .collect();
        let new_id = match db.insert_media_with_edits(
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
            crate::db::MediaEdits {
                tags: &tags,
                frame_data: frame_data.as_deref(),
                ambiguous: parsed.ambiguous_frames,
                timesheet: timesheet.as_deref(),
            },
        ) {
            Ok(id) => id,
            Err(_) => {
                let _ = std::fs::remove_file(&dest_file);
                if let Some(ref td) = thumb_dest {
                    let _ = std::fs::remove_file(td);
                }
                errors.push(format!("insert failed: {}", parsed.file));
                if throttle.should_send(i + 1) {
                    progress(ProgressEvent {
                        current: (i + 1) as i32,
                        total: total as i32,
                    });
                }
                continue;
            }
        };

        if parsed.media_type == MediaType::Image {
            index_image(new_id);
        }

        count += 1;

        if throttle.should_send(i + 1) {
            progress(ProgressEvent {
                current: (i + 1) as i32,
                total: total as i32,
            });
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
    fn restore_is_atomic_per_clip_and_export_rejects_missing_originals() {
        let root = tempfile::tempdir().unwrap();
        let open = |name: &str| {
            let mut paths = crate::system::paths::AppPaths::resolve_from(
                &root.path().join(name),
                false,
                None,
                false,
            )
            .unwrap();
            paths.ensure_initialized().unwrap();
            std::fs::create_dir_all(&paths.captures_dir).unwrap();
            ShioriDb::open(paths).unwrap()
        };
        let src = open("src");
        let dst = open("dst");
        let file = src.paths.captures_dir.join("clip.webm");
        let ff = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../app/resources/ffmpeg.exe");
        if !ff.is_file() {
            return;
        }
        assert!(std::process::Command::new(&ff)
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=128x96:rate=24:duration=1",
                "-c:v",
                "libvpx",
                "-an"
            ])
            .arg(&file)
            .status()
            .unwrap()
            .success());
        let id = src
            .insert_video_clip(
                &file.to_string_lossy(),
                NOW,
                Some("テスト"),
                None,
                None,
                None,
                None,
                Some(1.),
                Some(24.),
                None,
            )
            .unwrap();
        src.update_image_memo(id, "メモ").unwrap();
        src.add_tag(id, "手動", ImageTagSource::Manual).unwrap();
        let table = decode_frames("[[0,0,1],[0.04,1,1]]").unwrap();
        src.restore_video_frames(id, &table, Some(0)).unwrap();
        src.save_timesheet(id, r#"[[1,"A"]]"#).unwrap();
        let settings = crate::types::Settings::default();
        let run = ExclusiveTask::default().try_begin(None).unwrap();
        let export = || export_to(root.path(), &src, &settings, &run, &HashSet::new(), |_| {});
        let bundle = PathBuf::from(export().unwrap().path.unwrap());
        let import = || {
            import_from(
                &bundle,
                &dst,
                &settings,
                &ff,
                &run,
                LibraryImportMode::Restore,
                |_| {},
                |_| {},
            )
        };
        let sql = rusqlite::Connection::open(&dst.paths.db_path).unwrap();
        sql.execute_batch("CREATE TRIGGER fail BEFORE INSERT ON timesheets BEGIN SELECT RAISE(ABORT, 'full'); END;").unwrap();
        let failed = import();
        assert_eq!(failed.count, Some(0));
        assert_eq!(failed.errors.unwrap().len(), 1);
        assert!(dst.list_image_paths().unwrap().is_empty());
        assert!(dst.list_all_tags(false).unwrap().is_empty());
        sql.execute_batch("DROP TRIGGER fail").unwrap();
        let restored = import();
        assert_eq!(restored.count, Some(1), "{:?}", restored.errors);
        let (new_id, path) = dst.list_image_paths().unwrap().pop().unwrap();
        assert_eq!(std::fs::read(path).unwrap(), std::fs::read(&file).unwrap());
        assert_eq!(
            dst.export_edits(new_id).unwrap(),
            src.export_edits(id).unwrap()
        );
        assert_eq!(dst.get_image_tags(new_id).unwrap()[0].name, "手動");
        assert_eq!(
            dst.get_image(new_id).unwrap().unwrap().memo.as_deref(),
            Some("メモ")
        );
        std::fs::remove_file(file).unwrap();
        assert!(export().is_err());
    }

    #[test]
    fn missing_originals_are_counted_first_and_only_agreed_ones_are_left_out() {
        let root = tempfile::tempdir().unwrap();
        let mut paths =
            crate::system::paths::AppPaths::resolve_from(&root.path().join("src"), false, None, false)
                .unwrap();
        paths.ensure_initialized().unwrap();
        std::fs::create_dir_all(&paths.captures_dir).unwrap();
        let db = ShioriDb::open(paths).unwrap();
        let settings = crate::types::Settings::default();
        let files: Vec<PathBuf> = (0..3)
            .map(|n| db.paths.captures_dir.join(format!("cap_{n}.png")))
            .collect();
        let ids: Vec<i64> = files
            .iter()
            .map(|file| {
                std::fs::write(file, b"image").unwrap();
                db.insert_image(&file.to_string_lossy(), NOW, None, None, None, None, None, "image", None)
                    .unwrap()
            })
            .collect();
        assert_eq!(find_missing_originals(&db, &settings).unwrap(), (HashSet::new(), 3));

        std::fs::remove_file(&files[1]).unwrap();
        let (missing, exportable) = find_missing_originals(&db, &settings).unwrap();
        assert_eq!((&missing, exportable), (&HashSet::from([ids[1]]), 2));

        let run = ExclusiveTask::default().try_begin(None).unwrap();
        let done = export_to(root.path(), &db, &settings, &run, &missing, |_| {}).unwrap();
        assert_eq!(done.count, Some(2));
        let dir = PathBuf::from(done.path.unwrap());
        let content = std::fs::read_to_string(dir.join("metadata.jsonl")).unwrap();
        assert_eq!(content.lines().count(), 2);
        assert!(verify_metadata(&dir, &content).is_ok());

        assert!(must_ask_about_missing(1, 2, 0));
        assert!(!must_ask_about_missing(1, 2, 1));

        // Lost after the user agreed: this one was never part of the question.
        std::fs::remove_file(&files[2]).unwrap();
        let (more, left) = find_missing_originals(&db, &settings).unwrap();
        assert!(must_ask_about_missing(more.len(), left, 1));
        assert!(!must_ask_about_missing(more.len(), left, 2));
        assert!(must_ask_about_missing(3, 0, 3));
        // Lost while the folder picker was open, after the last count: fail, never drop it.
        assert!(export_to(root.path(), &db, &settings, &run, &missing, |_| {}).is_err());
    }

    #[test]
    fn only_matching_legacy_captures_can_exceed_the_import_limit() {
        let json = serde_json::json!({"origin":"capture","duration":30.667});
        assert!(bundle_duration_error(Some(30.75), "a.webm", &json).is_none());
        assert!(bundle_duration_error(Some(33.), "a.webm", &json).is_some());
        assert!(bundle_duration_error(Some(30.75), "a.webm", &Value::Null).is_some());
        assert!(bundle_duration_error(None, "a.webm", &json).is_some());
    }

    #[test]
    fn rejects_missing_original_and_corrupt_media_frames_or_metadata() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let src = root.join("src");
        let out = root.join("out");
        assert!(copy_checked(&src, &out, None).is_err());
        std::fs::write(&src, b"abc").unwrap();
        let hash = copy_checked(&src, &out, None).unwrap();
        std::fs::write(&src, b"xyz").unwrap();
        let damaged = root.join("damaged");
        assert!(copy_checked(&src, &damaged, Some(&hash)).is_err());
        assert!(!damaged.exists());
        let frames = "[[0,0,1]]";
        let json = serde_json::json!({"file":"clip.webm","frame_table_file":"a.frames.json",
            "frames_sha256":digest(frames.as_bytes()),"timesheet":"[[0,\"A\"]]"});
        let line = json.to_string();
        let ShareEntryParse::Ok(parsed) = parse_share_entry(&line, NOW, LibraryImportMode::Restore)
        else {
            panic!()
        };
        assert!(load_edits(root, &parsed, &json).is_err());
        std::fs::create_dir(root.join("frames")).unwrap();
        let frame_path = root.join("frames/a.frames.json");
        publish_text(&frame_path, frames).unwrap();
        assert_eq!(
            load_edits(root, &parsed, &json).unwrap().1,
            parsed.timesheet_data
        );
        std::fs::write(frame_path, "[[0,1,1]]").unwrap();
        assert!(load_edits(root, &parsed, &json).is_err());
        assert!(checked_edits(Some(frames), Some("[[5]]")).is_err());
        publish_text(&root.join("metadata.sha256"), &digest(line.as_bytes())).unwrap();
        assert!(verify_metadata(root, &line).is_ok());
        assert!(verify_metadata(root, "").is_err());
    }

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

        let ShareEntryParse::Ok(recv) =
            parse_share_entry(&json_line, NOW, LibraryImportMode::Receive)
        else {
            panic!("expected Ok");
        };
        assert_eq!(recv.captured_at, NOW);
        assert_eq!(recv.original_captured_at, Some(1_500_000_000_000));
        assert_eq!(recv.source, ImageSource::Import);
        assert_eq!(recv.tags, vec!["tag_one"]);
        assert_eq!(
            recv.frame_table_file.as_deref(),
            Some("clip.webm.frames.json")
        );
        assert_eq!(recv.timesheet_data.as_deref(), Some(r#"[[0,"1"],[3]]"#));

        let ShareEntryParse::Ok(restored) =
            parse_share_entry(&json_line, NOW, LibraryImportMode::Restore)
        else {
            panic!("expected Ok");
        };
        assert_eq!(restored.captured_at, 1_600_000_000_000);
        assert_eq!(restored.original_captured_at, Some(1_500_000_000_000));
        assert_eq!(restored.source, ImageSource::Import);

        // No timesheet emitted when frame_table_file is absent
        let no_ft = build_share_entry(
            &item,
            vec![],
            "clip.webm".to_string(),
            None,
            None,
            Some("[[0]]".to_string()),
        );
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
