use std::path::PathBuf;
use std::process::Command;

use tauri::State;

use crate::db::ShioriDb;
use crate::types::{
    BootInfo, ClipFrames, ImageListRequest, ImageQuery, ImageRow, ImageTag, ImageTagsEntry, JsInt,
    TagWithCount,
};

pub struct AppState {
    pub db: ShioriDb,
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
        settings: state.db.read_settings(),
    })
}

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

#[tauri::command]
pub fn get_image_tags(state: State<'_, AppState>, image_id: JsInt) -> Result<Vec<ImageTag>, String> {
    state.db.get_image_tags(image_id.0)
}

#[tauri::command]
pub fn get_image_tags_bulk(
    state: State<'_, AppState>,
    image_ids: Vec<JsInt>,
) -> Result<Vec<ImageTagsEntry>, String> {
    let ids: Vec<i64> = image_ids.into_iter().map(|v| v.0).collect();
    state.db.get_image_tags_bulk(&ids)
}

#[tauri::command]
pub fn get_timesheet(state: State<'_, AppState>, image_id: JsInt) -> Result<Option<String>, String> {
    state.db.get_timesheet(image_id.0)
}

#[tauri::command]
pub async fn get_clip_frames(
    state: State<'_, AppState>,
    image_id: JsInt,
) -> Result<ClipFrames, String> {
    let db = state.db.clone();
    let ffmpeg = state.ffmpeg_path.clone();
    tauri::async_runtime::spawn_blocking(move || db.get_clip_frames(image_id.0, &ffmpeg))
        .await
        .map_err(|e| format!("Failed to extract clip frames: {e}"))
}

#[tauri::command]
pub fn show_in_folder(state: State<'_, AppState>, image_id: JsInt) -> Result<(), String> {
    let Some(path) = state.db.resolve_media_path(image_id.0, "media") else {
        return Err("ファイルが見つかりません".to_string());
    };
    Command::new("explorer.exe")
        .arg(format!("/select,{}", path.to_string_lossy()))
        .spawn()
        .map_err(|e| format!("エクスプローラー起動失敗: {e}"))?;
    Ok(())
}

#[tauri::command]
pub fn open_url(url: String) -> Result<(), String> {
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        return Err("http/https URL のみ開けます".to_string());
    }
    Command::new("cmd")
        .args(["/C", "start", "", &url])
        .spawn()
        .map_err(|e| format!("URL を開けませんでした: {e}"))?;
    Ok(())
}
