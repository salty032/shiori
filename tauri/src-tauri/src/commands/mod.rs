use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::mpsc;

use tauri::{AppHandle, Emitter, Manager, State};

use crate::browser::bridge::ExtensionBridge;
use crate::browser::extension_updater::{check_extension_update, installed_extension_path};
use crate::browser::hotkey::normalize_capture_hotkey;
use crate::capture::export::run_export_images;
use crate::capture::import::{run_clipboard_copy_image, run_clipboard_paste, run_import_files};
use crate::capture::pipeline::CaptureCoordinator;
use crate::capture::share::{run_share_export, run_share_import};
use crate::capture::tagger::{run_retag_all, TaggerService};
use crate::capture::thumb::repair_all_thumbnails;
use crate::db::ShioriDb;
use crate::system::busy::{BusyTaskKind, BusyTasks};
use crate::system::hotkeys::HotkeyRegistry;
use crate::system::move_captures::{run_choose_capture_root, run_move_capture_root};
use crate::system::settings::SettingsStore;
use crate::system::shutdown::request_update_install;
use crate::system::startup::{is_open_at_login, set_open_at_login};
use crate::system::storage::collect_storage_info;
use crate::system::tasks::ExclusiveTask;
use crate::system::tray::rebuild_tray_menu;
use crate::system::updater::AutoUpdater;
use crate::system::window::{
    drain_pending_notices, emit_or_queue_notice, take_pending_open_settings,
    take_pending_updated_version,
};
use crate::types::{
    BootInfo, ChooseCaptureRootResult, ClipFrames, ClipboardPasteResult, DeleteImageOutcome,
    DragResult, ExportImagesResult, ImageListRequest, ImageQuery, ImageRow, ImageTag,
    ImageTagSource, ImageTagsEntry, ImportFilesResult, JsInt, Lang, LibraryImportMode,
    RepairThumbsResult, Settings, SettingsPatch, ShareExportResult, ShareImportResult,
    StorageInfo, TagWithCount, TaggerDeleteResult, TrimVideoResult,
};
use crate::video::recorder::VideoRecorder;
use crate::video::replay::ReplayManager;
use crate::video::trim::{build_timeline_strip_base64, TrimCoordinator};
use crate::win32::drag::{open_external_url, reveal_in_explorer, run_win32_file_drag, stage_drag_files};

const MAX_BULK_IDS: usize = 1000;

pub struct AppState {
    pub first_run: bool,
    pub db: ShioriDb,
    pub settings: SettingsStore,
    pub http_port: u16,
    pub ffmpeg_path: PathBuf,
    pub bridge: ExtensionBridge,
    pub capture: CaptureCoordinator,
    pub recorder: VideoRecorder,
    pub replay: ReplayManager,
    pub trim: TrimCoordinator,
    pub hotkeys: HotkeyRegistry,
    pub busy: BusyTasks,
    pub import_task: ExclusiveTask,
    pub export_task: ExclusiveTask,
    pub share_export_task: ExclusiveTask,
    pub share_import_task: ExclusiveTask,
    pub capture_move_task: ExclusiveTask,
    pub retag_task: ExclusiveTask,
    pub tagger: TaggerService,
    pub updater: AutoUpdater,
}

#[cfg(windows)]
fn main_window_hwnd(app: &AppHandle) -> Option<isize> {
    app.get_webview_window("main")
        .and_then(|w| w.hwnd().ok())
        .map(|h| h.0 as isize)
}

#[cfg(not(windows))]
fn main_window_hwnd(_app: &AppHandle) -> Option<isize> {
    None
}

#[tauri::command]
pub async fn electron_preferences(state: State<'_, AppState>) -> Result<Vec<(String, String)>, String> {
    let dir = state.db.paths.data_dir.clone();
    tauri::async_runtime::spawn_blocking(move || crate::system::electron_storage::read(&dir))
        .await.map_err(|_| "Electron preferences unavailable".to_string())?
}

#[tauri::command]
pub fn boot_info(state: State<'_, AppState>) -> Result<BootInfo, String> {
    let total_images = state.db.count_images(&ImageQuery::default()).unwrap_or(0);
    Ok(BootInfo {
        first_run: state.first_run,
        app_version: env!("CARGO_PKG_VERSION").to_string(),
        http_port: state.http_port,
        data_dir: state.db.paths.data_dir.to_string_lossy().to_string(),
        db_path: state.db.paths.db_path.to_string_lossy().to_string(),
        db_found: state.db.is_open(),
        is_dev_isolated: state.db.paths.is_dev_isolated,
        cloned_from_prod: state.db.paths.cloned_from_prod,
        total_images,
        settings: state.settings.get(),
        settings_load_problem: state.settings.consume_load_problem(),
        db_backup_failed: state.db.consume_backup_failed(),
        pending_notices: drain_pending_notices(),
        open_settings_on_boot: take_pending_open_settings(),
        updated_to_version: take_pending_updated_version(),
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
    let sheet = state.db.get_timesheet(image_id.0)?;
    if let Some(raw) = &sheet {
        crate::db::timesheet::validate_marks(raw)?;
    }
    Ok(sheet)
}

#[tauri::command]
pub fn save_timesheet(
    app: AppHandle,
    state: State<'_, AppState>,
    image_id: JsInt,
    data: String,
    row_key: String,
) -> Result<(), String> {
    if image_id.0 <= 0 {
        return Ok(());
    }
    let saved = crate::db::timesheet::validate_marks(&data)
        .and_then(|_| state.db.write_timesheet(image_id.0, &data, Some(&row_key)));
    if saved.is_err() {
        let msg = match state.settings.get().language {
            Lang::Ja => "タイムシートを保存できませんでした。画面を閉じる前に入力内容をコピーしてください。",
            Lang::En => "Could not save the timesheet. Copy your entries before closing the viewer.",
        };
        emit_or_queue_notice(&app, "error", msg, true);
    }
    saved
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
            if let Some(tp) = thumb_path.filter(|p| crate::capture::sweep::is_generated_thumbnail(Path::new(p))
                && !db.has_media_path(p).unwrap_or(true)) {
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
    if candidate.is_symlink() { return; }
    let Some(safe) = db.paths.resolve_safe_media_path(candidate, allowed_bases) else {
        return;
    };
    if db.paths.is_dev_isolated && !db.paths.is_owned_path(&safe) {
        return;
    }
    if let Err(err) = std::fs::remove_file(&safe) {
        if err.kind() != std::io::ErrorKind::NotFound {
            crate::system::diag_log::log_warn(&format!("[delete] failed to unlink {}: {err}", safe.display()));
        }
    }
}

fn sanitize_bulk_ids(ids: Vec<JsInt>) -> Vec<i64> {
    let mut seen = HashSet::new();
    ids.into_iter()
        .map(|v| v.0)
        .filter(|&id| id > 0 && seen.insert(id))
        .take(MAX_BULK_IDS)
        .collect()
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
    let ids = sanitize_bulk_ids(image_ids);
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
    let ids = sanitize_bulk_ids(image_ids);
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
    let ids = sanitize_bulk_ids(image_ids);
    state.db.remove_tag_bulk(&ids, &tag_name)
}

#[tauri::command]
pub fn remove_tag_from_all(state: State<'_, AppState>, tag_name: String) -> Result<i32, String> {
    state.db.remove_tag_from_all(&tag_name)
}

// ── Settings, Storage, Extension & Thumbnails ──

#[tauri::command]
pub fn get_settings(state: State<'_, AppState>) -> Result<Settings, String> {
    Ok(state.settings.get())
}

fn settings_persist_failed_msg(lang: Lang) -> &'static str {
    match lang {
        Lang::Ja => "設定をファイルに保存できませんでした。この変更は Shiori を終了すると失われます。ウイルス対策ソフトやディスクの空き容量を確認してください。",
        Lang::En => "Shiori could not write your settings to disk. This change will be lost when you quit. Check your antivirus software and free disk space.",
    }
}

#[tauri::command]
pub fn set_settings(
    app: AppHandle,
    state: State<'_, AppState>,
    patch: SettingsPatch,
) -> Result<Settings, String> {
    let prev_lang = state.settings.get().language;
    let (updated, persist_failed) = state.settings.apply_patch(patch)?;
    if persist_failed {
        emit_or_queue_notice(
            &app,
            "error",
            settings_persist_failed_msg(updated.language),
            true,
        );
    }
    if updated.language != prev_lang {
        rebuild_tray_menu(&app, updated.language);
    }
    state.hotkeys.sync_replay_enabled(&app, &updated);
    state.replay.notify_settings_changed();
    state.bridge.hub().update_settings(&updated);
    Ok(updated)
}

#[tauri::command]
pub fn set_capture_hotkey(
    app: AppHandle,
    state: State<'_, AppState>,
    hotkey: String,
) -> Result<bool, String> {
    let Some(normalized) = normalize_capture_hotkey(&hotkey) else {
        return Ok(false);
    };
    let lang = state.settings.get().language;
    if let Err(err) = state.hotkeys.change_capture(&app, &normalized, lang) {
        emit_or_queue_notice(&app, "error", &err, false);
        return Ok(false);
    }
    let (ok, persist_failed) = state.settings.set_capture_hotkey(&normalized)?;
    if persist_failed {
        emit_or_queue_notice(&app, "error", settings_persist_failed_msg(lang), true);
    }
    if ok {
        state.bridge.hub().update_settings(&state.settings.get());
    }
    Ok(ok)
}

#[tauri::command]
pub fn set_replay_hotkey(
    app: AppHandle,
    state: State<'_, AppState>,
    hotkey: String,
) -> Result<bool, String> {
    let Some(normalized) = normalize_capture_hotkey(&hotkey) else {
        return Ok(false);
    };
    let cur = state.settings.get();
    if let Err(err) = state
        .hotkeys
        .change_replay(&app, &normalized, cur.language, cur.replay_enabled)
    {
        emit_or_queue_notice(&app, "error", &err, false);
        return Ok(false);
    }
    let (ok, persist_failed) = state.settings.set_replay_hotkey(&normalized)?;
    if persist_failed {
        emit_or_queue_notice(
            &app,
            "error",
            settings_persist_failed_msg(cur.language),
            true,
        );
    }
    Ok(ok)
}

#[tauri::command]
pub fn set_clip_hotkey(
    app: AppHandle,
    state: State<'_, AppState>,
    hotkey: String,
) -> Result<bool, String> {
    let Some(normalized) = normalize_capture_hotkey(&hotkey) else {
        return Ok(false);
    };
    let lang = state.settings.get().language;
    if let Err(err) = state.hotkeys.change_clip(&app, &normalized, lang) {
        emit_or_queue_notice(&app, "error", &err, false);
        return Ok(false);
    }
    let (ok, persist_failed) = state.settings.set_clip_hotkey(&normalized)?;
    if persist_failed {
        emit_or_queue_notice(&app, "error", settings_persist_failed_msg(lang), true);
    }
    Ok(ok)
}

#[tauri::command]
pub fn get_ws_port(state: State<'_, AppState>) -> Option<u16> {
    state.bridge.hub().active_port()
}

#[tauri::command]
pub fn get_extension_path(state: State<'_, AppState>) -> String {
    installed_extension_path(&state.db.paths)
        .to_string_lossy()
        .to_string()
}

#[tauri::command]
pub async fn show_extension_folder(state: State<'_, AppState>) -> Result<(), String> {
    let paths = state.db.paths.clone();
    let bridge = state.bridge.clone();
    tauri::async_runtime::spawn_blocking(move || {
        if let Some(ver) = check_extension_update(&paths) {
            bridge.set_bundled_version(ver);
        }
        let ext_dir = installed_extension_path(&paths);
        let manifest = ext_dir.join("manifest.json");
        let target = if manifest.is_file() { manifest } else { ext_dir };
        reveal_in_explorer(&target)
    })
    .await
    .map_err(|e| format!("エクスプローラー起動失敗: {e}"))?
}

#[tauri::command]
pub async fn repair_thumbs(state: State<'_, AppState>) -> Result<RepairThumbsResult, String> {
    let _busy = state.busy.begin(BusyTaskKind::ThumbRepair).ok_or("Shiori is closing")?;
    let db = state.db.clone();
    let settings = state.settings.get();
    let ffmpeg = state.ffmpeg_path.clone();
    tauri::async_runtime::spawn_blocking(move || repair_all_thumbnails(&db, &settings, &ffmpeg))
        .await
        .map_err(|e| format!("Thumbnail repair task failed: {e}"))?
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
    app: AppHandle,
    state: State<'_, AppState>,
    image_id: JsInt,
) -> Result<ClipFrames, String> {
    let db = state.db.clone();
    db.wait_for_clip_verification(image_id.0).await;
    let ffmpeg = state.ffmpeg_path.clone();
    let bases = db.paths.allowed_media_bases(&state.settings.get());
    let (frames, verified_event) =
        tauri::async_runtime::spawn_blocking(move || db.get_clip_frames(image_id.0, &ffmpeg, &bases))
            .await
            .map_err(|e| format!("Failed to extract clip frames: {e}"))?;
    if let Some(ev) = verified_event {
        let _ = app.emit("shiori://frames-verified", ev);
    }
    Ok(frames)
}

#[tauri::command]
pub async fn show_in_folder(state: State<'_, AppState>, image_id: JsInt) -> Result<(), String> {
    if image_id.0 <= 0 {
        return Ok(());
    }
    let db = state.db.clone();
    let bases = db.paths.allowed_media_bases(&state.settings.get());
    tauri::async_runtime::spawn_blocking(move || {
        let Some(path) = db.resolve_media_path(image_id.0, "media", &bases) else {
            return Ok(());
        };
        reveal_in_explorer(&path)
    })
    .await
    .map_err(|e| format!("エクスプローラー起動失敗: {e}"))?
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
    drag_images_out(app, db, raw_ids, bases).await.inspect_err(|err| {
        crate::system::diag_log::log_error(&format!("[drag] could not start: {err}"));
    })
}

async fn drag_images_out(
    app: AppHandle,
    db: ShioriDb,
    raw_ids: Vec<i64>,
    bases: Vec<PathBuf>,
) -> Result<DragResult, String> {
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
    let preview = staged.preview_bitmap;
    let (tx, rx) = mpsc::channel::<Result<(), String>>();
    app.run_on_main_thread(move || {
        let _ = tx.send(run_win32_file_drag(&temp_dir, &files, preview.as_ref()));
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

// ── M4: Video Trim & Timeline Strip ──

#[tauri::command]
pub async fn get_timeline_strip(
    state: State<'_, AppState>,
    image_id: JsInt,
    count: i32,
) -> Result<Option<String>, String> {
    let db = state.db.clone();
    let settings = state.settings.clone();
    let ffmpeg = state.ffmpeg_path.clone();
    tauri::async_runtime::spawn_blocking(move || {
        build_timeline_strip_base64(&db, &settings, &ffmpeg, image_id.0, count)
    })
    .await
    .map_err(|e| format!("Timeline strip task failed: {e}"))
}

#[tauri::command]
pub async fn save_clip_still(
    app: AppHandle,
    state: State<'_, AppState>,
    image_id: JsInt,
    seconds: f64,
    row: Option<i32>,
) -> Result<bool, String> {
    let db = state.db.clone();
    let settings = state.settings.get();
    let ffmpeg = state.ffmpeg_path.clone();
    let tagger = state.tagger.clone();
    let guard = state.busy.begin(BusyTaskKind::ClipStill).ok_or("Shiori is closing")?;
    tauri::async_runtime::spawn_blocking(move || {
        let _guard = guard;
        crate::video::still::save(&app, &db, &settings, &tagger, &ffmpeg, image_id.0, seconds, row)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn trim_video(
    app: AppHandle,
    state: State<'_, AppState>,
    image_id: JsInt,
    in_sec: Option<f64>,
    out_sec: Option<f64>,
    remove_audio: bool,
    whole_clip: Option<bool>,
) -> Result<TrimVideoResult, String> {
    let trim = state.trim.clone();
    let db = state.db.clone();
    let settings = state.settings.clone();
    let ffmpeg = state.ffmpeg_path.clone();
    let busy = state.busy.clone();
    let tagger = state.tagger.clone();
    Ok(trim
        .trim_video(
            app,
            db,
            settings,
            ffmpeg,
            busy,
            tagger,
            image_id.0,
            in_sec.unwrap_or(f64::NAN),
            out_sec.unwrap_or(f64::NAN),
            remove_audio,
            whole_clip,
        )
        .await)
}

// ── M4: Selected Export ──

#[tauri::command]
pub async fn export_images(
    app: AppHandle,
    state: State<'_, AppState>,
    image_ids: Vec<JsInt>,
    agreed_missing: u32,
) -> Result<ExportImagesResult, String> {
    let db = state.db.clone();
    let settings = state.settings.clone();
    let ffmpeg = state.ffmpeg_path.clone();
    let busy = state.busy.clone();
    let task = state.export_task.clone();
    let hwnd = main_window_hwnd(&app);
    let ids: Vec<i64> = image_ids.into_iter().map(|v| v.0).collect();
    tauri::async_runtime::spawn_blocking(move || {
        run_export_images(&app, &db, &settings, &ffmpeg, &busy, &task, hwnd, ids, agreed_missing)
    })
    .await
    .map_err(|e| format!("Export task failed: {e}"))
}

#[tauri::command]
pub fn images_export_cancel(state: State<'_, AppState>) {
    state.export_task.cancel();
}

// ── M4: Library Share Export / Import ──

#[tauri::command]
pub async fn share_export(
    app: AppHandle,
    state: State<'_, AppState>,
    agreed_missing: u32,
) -> Result<ShareExportResult, String> {
    let db = state.db.clone();
    let settings = state.settings.clone();
    let busy = state.busy.clone();
    let task = state.share_export_task.clone();
    let hwnd = main_window_hwnd(&app);
    tauri::async_runtime::spawn_blocking(move || {
        run_share_export(&app, &db, &settings, &busy, &task, hwnd, agreed_missing)
    })
    .await
    .map_err(|e| format!("Share export task failed: {e}"))?
}

#[tauri::command]
pub fn share_export_cancel(state: State<'_, AppState>) {
    state.share_export_task.cancel();
}

#[tauri::command]
pub async fn share_import(
    app: AppHandle,
    state: State<'_, AppState>,
    mode: LibraryImportMode,
) -> Result<ShareImportResult, String> {
    let db = state.db.clone();
    let settings = state.settings.clone();
    let ffmpeg = state.ffmpeg_path.clone();
    let busy = state.busy.clone();
    let task = state.share_import_task.clone();
    let hwnd = main_window_hwnd(&app);
    tauri::async_runtime::spawn_blocking(move || {
        run_share_import(&app, &db, &settings, &ffmpeg, &busy, &task, hwnd, mode)
    })
    .await
    .map_err(|e| format!("Share import task failed: {e}"))
}

#[tauri::command]
pub fn share_import_cancel(state: State<'_, AppState>) {
    state.share_import_task.cancel();
}

// ── M4: Local File Import & Clipboard ──

#[tauri::command]
pub async fn import_files(
    app: AppHandle,
    state: State<'_, AppState>,
    paths: Vec<String>,
) -> Result<ImportFilesResult, String> {
    let db = state.db.clone();
    let settings = state.settings.clone();
    let ffmpeg = state.ffmpeg_path.clone();
    let busy = state.busy.clone();
    let task = state.import_task.clone();
    let tagger = state.tagger.clone();
    tauri::async_runtime::spawn_blocking(move || {
        run_import_files(&app, &db, &settings, &ffmpeg, &busy, &task, &tagger, paths)
    })
    .await
    .map_err(|e| format!("Import task failed: {e}"))
}

#[tauri::command]
pub async fn clipboard_paste(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<ClipboardPasteResult, String> {
    let db = state.db.clone();
    let settings = state.settings.clone();
    let tagger = state.tagger.clone();
    tauri::async_runtime::spawn_blocking(move || run_clipboard_paste(&app, &db, &settings, &tagger))
        .await
        .map_err(|e| format!("Clipboard paste failed: {e}"))
}

#[tauri::command]
pub async fn clipboard_copy_image(
    app: AppHandle,
    state: State<'_, AppState>,
    image_id: JsInt,
) -> Result<bool, String> {
    let db = state.db.clone();
    let settings = state.settings.clone();
    tauri::async_runtime::spawn_blocking(move || {
        run_clipboard_copy_image(&db, &settings, image_id.0, main_window_hwnd(&app))
    })
    .await
    .map_err(|e| format!("Clipboard copy failed: {e}"))
}

// ── M4: Capture Root Selection & Move ──

#[tauri::command]
pub async fn choose_capture_root(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<ChooseCaptureRootResult, String> {
    let db = state.db.clone();
    let settings = state.settings.clone();
    let task = state.capture_move_task.clone();
    let hwnd = main_window_hwnd(&app);
    let busy = state.busy.clone();
    tauri::async_runtime::spawn_blocking(move || {
        run_choose_capture_root(&busy, &db, &settings, &task, hwnd)
    })
    .await
    .map_err(|e| format!("Choose capture root failed: {e}"))
}

#[tauri::command]
pub async fn move_capture_root(
    app: AppHandle,
    state: State<'_, AppState>,
    path: String,
) -> Result<ChooseCaptureRootResult, String> {
    let db = state.db.clone();
    let settings = state.settings.clone();
    let busy = state.busy.clone();
    let task = state.capture_move_task.clone();
    tauri::async_runtime::spawn_blocking(move || {
        run_move_capture_root(&app, &db, &settings, &busy, &task, path)
    })
    .await
    .map_err(|e| format!("Move capture root failed: {e}"))
}

#[tauri::command]
pub fn cancel_capture_move(state: State<'_, AppState>) {
    state.capture_move_task.cancel();
}

// ── M5: AI Auto-Tagging (WD ViT Tagger v3) ──

#[tauri::command]
pub async fn tagger_ensure(app: AppHandle, state: State<'_, AppState>) -> Result<(), String> {
    let _busy = state.busy.begin(BusyTaskKind::ModelDownload).ok_or("Shiori is closing")?;
    state.tagger.ensure_model(Some(app)).await
}

#[tauri::command]
pub fn tagger_cancel_download(state: State<'_, AppState>) {
    state.tagger.cancel_model_download();
}

#[tauri::command]
pub fn tagger_is_downloaded(state: State<'_, AppState>) -> bool {
    state.tagger.is_model_downloaded()
}

#[tauri::command]
pub async fn tagger_delete(state: State<'_, AppState>) -> Result<TaggerDeleteResult, String> {
    state.retag_task.cancel();
    state.tagger.delete_model().await;
    let db = state.db.clone();
    let removed_tags = tauri::async_runtime::spawn_blocking(move || db.delete_all_ai_tags())
        .await
        .map_err(|e| format!("Delete AI tags task failed: {e}"))??;
    Ok(TaggerDeleteResult { removed_tags })
}

#[tauri::command]
pub async fn tagger_retag_all(app: AppHandle, state: State<'_, AppState>) -> Result<(), String> {
    run_retag_all(
        app,
        state.db.clone(),
        state.settings.clone(),
        state.tagger.clone(),
        state.busy.clone(),
        state.retag_task.clone(),
    )
    .await;
    Ok(())
}

#[tauri::command]
pub fn tagger_retag_cancel(state: State<'_, AppState>) {
    state.retag_task.cancel();
}

// ── M6: Login Startup & Auto-Updater ──

#[tauri::command]
pub fn get_startup() -> bool {
    is_open_at_login()
}

#[tauri::command]
pub fn set_startup(enabled: bool) -> Result<(), String> {
    set_open_at_login(enabled)
}

#[tauri::command]
pub fn get_downloaded_update(state: State<'_, AppState>) -> Option<String> {
    state.updater.downloaded_version()
}

#[tauri::command]
pub async fn updater_quit_and_install(app: AppHandle) -> Result<(), String> {
    let handle = app.clone();
    let result = tauri::async_runtime::spawn_blocking(move || request_update_install(&handle))
        .await
        .unwrap_or_else(|e| Err(e.to_string()));
    if let Err(e) = result {
        crate::system::diag_log::log_warn(&format!("[update] {e}"));
        let text = match app.state::<AppState>().settings.get().language {
            crate::types::Lang::Ja => "更新プログラムを起動できませんでした。Shioriは終了していません。",
            crate::types::Lang::En => "Could not start the installer. Shiori is still running.",
        };
        crate::system::busy::show_error_dialog("Shiori", text);
    }
    Ok(())
}
