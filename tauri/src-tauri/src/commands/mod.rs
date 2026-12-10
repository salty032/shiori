use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc;

use tauri::{AppHandle, State};

use crate::db::ShioriDb;
use crate::system::settings::SettingsStore;
use crate::system::storage::collect_storage_info;
use crate::types::{
    BootInfo, ClipFrames, DeleteImageOutcome, DragResult, ImageListRequest, ImageQuery, ImageRow,
    ImageTag, ImageTagSource, ImageTagsEntry, JsInt, Settings, SettingsPatch, StorageInfo,
    TagWithCount,
};
use crate::win32::drag::{open_external_url, run_win32_file_drag, stage_drag_files};

const MAX_BULK_IDS: usize = 1000;

pub struct AppState {
    pub db: ShioriDb,
    pub settings: SettingsStore,
    pub http_port: u16,
    pub ffmpeg_path: PathBuf,
}

#[tauri::command]
pub fn boot_info(state: State<'_, AppState>) -> Result<BootInfo, String> {
    let total_images = state.db.count_images(&ImageQuery::default()).unwrap_or(0);
    Ok(BootInfo {
        app_version: env!("CARGO_PKG_VERSION").to_string(),
        http_port: state.http_port,
        data_dir: state.db.paths.data_dir.to_string_lossy().to_string(),
        db_path: state.db.paths.db_path.to_string_lossy().to_string(),
        db_found: state.db.is_open(),
        is_dev_isolated: state.db.paths.is_dev_isolated,
        cloned_from_prod: state.db.paths.cloned_from_prod,
        total_images,
        settings: state.settings.get(),
        settings_load_problem: state.settings.load_problem(),
        db_backup_failed: state.db.backup_failed_on_init,
    })
}

// ── Library Read ──

#[tauri::command]
pub fn list_images(
    state: State<'_, AppState>,
    req: ImageListRequest,
) -> Result<Vec<ImageRow>, String> {
    state.db.list_images(&req)
}

#[tauri::command]
pub fn count_images(state: State<'_, AppState>, query: ImageQuery) -> Result<i32, String> {
    state.db.count_images(&query)
}

#[tauri::command]
pub fn list_all_images(
    state: State<'_, AppState>,
    query: ImageQuery,
) -> Result<Vec<ImageRow>, String> {
    state.db.list_all_images(&query)
}

#[tauri::command]
pub fn list_sites(state: State<'_, AppState>) -> Result<Vec<String>, String> {
    state.db.list_sites()
}

#[tauri::command]
pub fn list_all_tags(
    state: State<'_, AppState>,
    include_ai: bool,
) -> Result<Vec<TagWithCount>, String> {
    state.db.list_all_tags(include_ai)
}

#[tauri::command]
pub fn get_image(state: State<'_, AppState>, id: JsInt) -> Result<Option<ImageRow>, String> {
    state.db.get_image(id.0)
}

// ── Library Write (Title / Memo / Timesheet / Delete) ──

#[tauri::command]
pub fn update_image_title(
    state: State<'_, AppState>,
    id: JsInt,
    title: String,
) -> Result<(), String> {
    if id.0 <= 0 {
        return Ok(());
    }
    state.db.update_image_title(id.0, &title)
}

#[tauri::command]
pub fn update_image_memo(
    state: State<'_, AppState>,
    id: JsInt,
    memo: String,
) -> Result<(), String> {
    if id.0 <= 0 {
        return Ok(());
    }
    state.db.update_image_memo(id.0, &memo)
}

#[tauri::command]
pub fn get_timesheet(state: State<'_, AppState>, image_id: JsInt) -> Result<Option<String>, String> {
    if image_id.0 <= 0 {
        return Ok(None);
    }
    state.db.get_timesheet(image_id.0)
}

#[tauri::command]
pub fn save_timesheet(
    state: State<'_, AppState>,
    image_id: JsInt,
    data: String,
) -> Result<(), String> {
    if image_id.0 <= 0 {
        return Ok(());
    }
    state.db.save_timesheet(image_id.0, &data)
}

#[tauri::command]
pub async fn delete_images_bulk(
    state: State<'_, AppState>,
    ids: Vec<JsInt>,
) -> Result<Vec<DeleteImageOutcome>, String> {
    let mut seen = HashSet::new();
    let valid_ids: Vec<i64> = ids
        .into_iter()
        .map(|v| v.0)
        .filter(|&id| id > 0 && seen.insert(id))
        .take(MAX_BULK_IDS)
        .collect();
    if valid_ids.is_empty() {
        return Ok(Vec::new());
    }

    let db = state.db.clone();
    let settings = state.settings.get();
    tauri::async_runtime::spawn_blocking(move || {
        let deleted = db.delete_images_bulk(&valid_ids)?;
        let deleted_set: HashSet<i64> = deleted.iter().map(|(id, _, _)| *id).collect();
        let allowed_bases = db.paths.allowed_media_bases(&settings);

        let mut results: Vec<DeleteImageOutcome> = valid_ids
            .iter()
            .filter(|id| !deleted_set.contains(id))
            .map(|&id| DeleteImageOutcome {
                ok: false,
                id: JsInt(id),
                error: Some("not found".to_string()),
            })
            .collect();

        for (id, filepath, thumb_path) in deleted {
            remove_owned_media_file(&db, Path::new(&filepath), &allowed_bases);
            if let Some(tp) = thumb_path {
                remove_owned_media_file(&db, Path::new(&tp), &allowed_bases);
            }
            results.push(DeleteImageOutcome {
                ok: true,
                id: JsInt(id),
                error: None,
            });
        }

        Ok(results)
    })
    .await
    .map_err(|e| format!("Bulk delete task failed: {e}"))?
}

/// Removes a media file ONLY if it is inside an allowed base AND, in dev-isolated mode,
/// strictly owned by `%APPDATA%\Shiori-Dev` (never unlinking production files!).
fn remove_owned_media_file(db: &ShioriDb, candidate: &Path, allowed_bases: &[PathBuf]) {
    let Some(safe) = db.paths.resolve_safe_media_path(candidate, allowed_bases) else {
        return;
    };
    if db.paths.is_dev_isolated && !db.paths.is_owned_path(&safe) {
        return;
    }
    let _ = std::fs::remove_file(&safe);
}

// ── Tags ──

#[tauri::command]
pub fn get_image_tags(state: State<'_, AppState>, image_id: JsInt) -> Result<Vec<ImageTag>, String> {
    state.db.get_image_tags(image_id.0)
}

#[tauri::command]
pub fn get_image_tags_bulk(
    state: State<'_, AppState>,
    image_ids: Vec<JsInt>,
) -> Result<Vec<ImageTagsEntry>, String> {
    let ids: Vec<i64> = image_ids.into_iter().map(|v| v.0).take(MAX_BULK_IDS).collect();
    state.db.get_image_tags_bulk(&ids)
}

#[tauri::command]
pub fn add_tag(
    state: State<'_, AppState>,
    image_id: JsInt,
    tag_name: String,
    source: Option<ImageTagSource>,
) -> Result<(), String> {
    if image_id.0 <= 0 {
        return Ok(());
    }
    state
        .db
        .add_tag(image_id.0, &tag_name, source.unwrap_or(ImageTagSource::Manual))
}

#[tauri::command]
pub fn remove_tag(
    state: State<'_, AppState>,
    image_id: JsInt,
    tag_name: String,
) -> Result<(), String> {
    if image_id.0 <= 0 {
        return Ok(());
    }
    state.db.remove_tag(image_id.0, &tag_name)
}

#[tauri::command]
pub fn add_tag_bulk(
    state: State<'_, AppState>,
    image_ids: Vec<JsInt>,
    tag_name: String,
    source: Option<ImageTagSource>,
) -> Result<(), String> {
    let ids: Vec<i64> = image_ids.into_iter().map(|v| v.0).take(MAX_BULK_IDS).collect();
    state
        .db
        .add_tag_bulk(&ids, &tag_name, source.unwrap_or(ImageTagSource::Manual))
}

#[tauri::command]
pub fn remove_tag_bulk(
    state: State<'_, AppState>,
    image_ids: Vec<JsInt>,
    tag_name: String,
) -> Result<(), String> {
    let ids: Vec<i64> = image_ids.into_iter().map(|v| v.0).take(MAX_BULK_IDS).collect();
    state.db.remove_tag_bulk(&ids, &tag_name)
}

#[tauri::command]
pub fn remove_tag_from_all(state: State<'_, AppState>, tag_name: String) -> Result<i32, String> {
    state.db.remove_tag_from_all(&tag_name)
}

// ── Settings & Storage ──

#[tauri::command]
pub fn get_settings(state: State<'_, AppState>) -> Result<Settings, String> {
    Ok(state.settings.get())
}

#[tauri::command]
pub fn set_settings(
    state: State<'_, AppState>,
    patch: SettingsPatch,
) -> Result<Settings, String> {
    state.settings.apply_patch(patch)
}

#[tauri::command]
pub fn set_capture_hotkey(state: State<'_, AppState>, hotkey: String) -> Result<bool, String> {
    state.settings.set_capture_hotkey(&hotkey)
}

#[tauri::command]
pub fn set_clip_hotkey(state: State<'_, AppState>, hotkey: String) -> Result<bool, String> {
    state.settings.set_clip_hotkey(&hotkey)
}

#[tauri::command]
pub async fn get_storage_info(state: State<'_, AppState>) -> Result<StorageInfo, String> {
    let db = state.db.clone();
    let settings = state.settings.get();
    tauri::async_runtime::spawn_blocking(move || collect_storage_info(&db.paths, &settings, &db))
        .await
        .map_err(|e| format!("Storage calculation failed: {e}"))?
}

// ── Video Frames & OS Shell / Native Drag ──

#[tauri::command]
pub async fn get_clip_frames(
    state: State<'_, AppState>,
    image_id: JsInt,
) -> Result<ClipFrames, String> {
    let db = state.db.clone();
    let ffmpeg = state.ffmpeg_path.clone();
    let bases = db.paths.allowed_media_bases(&state.settings.get());
    tauri::async_runtime::spawn_blocking(move || db.get_clip_frames(image_id.0, &ffmpeg, &bases))
        .await
        .map_err(|e| format!("Failed to extract clip frames: {e}"))
}

#[tauri::command]
pub fn show_in_folder(state: State<'_, AppState>, image_id: JsInt) -> Result<(), String> {
    if image_id.0 <= 0 {
        return Ok(());
    }
    let bases = state.db.paths.allowed_media_bases(&state.settings.get());
    let Some(path) = state.db.resolve_media_path(image_id.0, "media", &bases) else {
        return Ok(());
    };
    Command::new("explorer.exe")
        .arg(format!("/select,{}", path.to_string_lossy()))
        .spawn()
        .map_err(|e| format!("エクスプローラー起動失敗: {e}"))?;
    Ok(())
}

#[tauri::command]
pub fn open_url(url: String) -> Result<(), String> {
    open_external_url(&url)
}

#[tauri::command]
pub async fn start_image_drag(
    app: AppHandle,
    state: State<'_, AppState>,
    ids: Vec<JsInt>,
) -> Result<DragResult, String> {
    let raw_ids: Vec<i64> = ids.into_iter().map(|v| v.0).collect();
    let db = state.db.clone();
    let bases = db.paths.allowed_media_bases(&state.settings.get());

    let staged = tauri::async_runtime::spawn_blocking(move || stage_drag_files(&db, &raw_ids, &bases))
        .await
        .map_err(|e| format!("Failed to stage drag files: {e}"))??;

    if staged.files.is_empty() {
        return Ok(DragResult {
            requested: staged.requested,
            copied: 0,
        });
    }

    let temp_dir = staged.temp_dir;
    let files = staged.files;
    let preview = staged.preview_image;
    let (tx, rx) = mpsc::channel::<Result<(), String>>();
    app.run_on_main_thread(move || {
        let _ = tx.send(run_win32_file_drag(&temp_dir, &files, preview.as_deref()));
    })
    .map_err(|e| format!("Failed to dispatch drag to main thread: {e}"))?;

    let drag_res = tauri::async_runtime::spawn_blocking(move || {
        rx.recv()
            .map_err(|e| format!("Drag thread interrupted: {e}"))?
    })
    .await
    .map_err(|e| format!("Drag join error: {e}"))?;

    drag_res?;

    Ok(DragResult {
        requested: staged.requested,
        copied: staged.copied,
    })
}
