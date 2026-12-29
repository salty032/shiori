pub mod browser;
pub mod capture;
pub mod commands;
pub mod db;
pub mod media_server;
pub mod system;
pub mod types;
pub mod video;
pub mod win32;

use std::path::Path;
use std::time::Duration;

use chrono::{DateTime, Local};
#[cfg(any(debug_assertions, test))]
use specta_typescript::Typescript;
use tauri_specta::{collect_commands, Builder};

use crate::browser::bridge::ExtensionBridge;
use crate::browser::extension_updater::check_extension_update;
use crate::browser::ws_server::{WsHub, WS_PORTS};
use crate::capture::pipeline::CaptureCoordinator;
use crate::capture::sweep::sweep_orphan_thumbs_if_due;
use crate::capture::tagger::TaggerService;
use crate::capture::thumb::{backfill_missing_thumbnails, migrate_thumbnails_to_own_dir};
use crate::commands::AppState;
use crate::db::schema::{
    consume_restore_marker, list_recovery_backups, replace_damaged_database,
    write_restore_marker, DbInitError,
};
use crate::db::ShioriDb;
use crate::system::busy::{
    acquire_single_instance_lock, choose_library, show_confirm_dialog_default_no, show_error_dialog, BusyTasks, LibraryChoice,
};
use crate::system::diag_log::{backup_pre_v2_if_needed, init_diag_log, log_error, log_lifecycle};
use crate::system::hotkeys::HotkeyRegistry;
use crate::system::paths::{resolve_ffmpeg_path, AppPaths};
use crate::system::settings::SettingsStore;
use crate::system::shutdown::run_shutdown_teardown;
use crate::system::startup::{is_startup_launch, migrate_startup_args};
use crate::system::tasks::ExclusiveTask;
use crate::system::tray::create_tray;
use crate::system::updater::AutoUpdater;
use crate::system::version_notice::upgraded_to_version;
use crate::system::window::{
    create_main_window, emit_or_queue_notice, is_quitting, set_pending_updated_version,
    wait_for_renderer_ready_or_timeout,
};
use crate::types::Lang;
use crate::video::recorder::{recheck_marked_clips, VideoRecorder};
use crate::video::replay::ReplayManager;
use crate::video::trim::TrimCoordinator;

pub fn specta_builder() -> Builder<tauri::Wry> {
    Builder::<tauri::Wry>::new().commands(collect_commands![
        commands::boot_info,
        commands::electron_preferences,
        commands::list_images,
        commands::count_images,
        commands::list_all_images,
        commands::list_sites,
        commands::list_all_tags,
        commands::get_image,
        commands::update_image_title,
        commands::update_image_memo,
        commands::get_timesheet,
        commands::save_timesheet,
        commands::delete_images_bulk,
        commands::get_image_tags,
        commands::get_image_tags_bulk,
        commands::add_tag,
        commands::remove_tag,
        commands::add_tag_bulk,
        commands::remove_tag_bulk,
        commands::remove_tag_from_all,
        commands::get_settings,
        commands::set_settings,
        commands::set_capture_hotkey,
        commands::set_clip_hotkey,
        commands::set_replay_hotkey,
        commands::get_ws_port,
        commands::get_extension_path,
        commands::show_extension_folder,
        commands::repair_thumbs,
        commands::get_storage_info,
        commands::get_clip_frames,
        commands::show_in_folder,
        commands::open_url,
        commands::start_image_drag,
        commands::get_timeline_strip,
        commands::trim_video,
        commands::save_clip_still,
        commands::export_images,
        commands::images_export_cancel,
        commands::share_export,
        commands::share_export_cancel,
        commands::share_import,
        commands::share_import_cancel,
        commands::import_files,
        commands::clipboard_paste,
        commands::clipboard_copy_image,
        commands::choose_capture_root,
        commands::move_capture_root,
        commands::cancel_capture_move,
        commands::tagger_ensure,
        commands::tagger_cancel_download,
        commands::tagger_is_downloaded,
        commands::tagger_delete,
        commands::tagger_retag_all,
        commands::tagger_retag_cancel,
        commands::get_startup,
        commands::set_startup,
        commands::get_downloaded_update,
        commands::updater_quit_and_install,
    ])
}

const LOST_LIBRARY_MARK: &str = "missing:";
const LOST_LIBRARY_UP_TO_DATE_MARK: &str = "missing-latest:";

fn backup_date_label(path: &Path) -> String {
    format_backup_time(path, db::live_backup::backup_time(path))
}

fn format_backup_time(path: &Path, time: Option<std::time::SystemTime>) -> String {
    time
        .map(|mtime| {
            let dt: DateTime<Local> = mtime.into();
            dt.format("%Y/%m/%d %H:%M:%S").to_string()
        })
        .unwrap_or_else(|| path.to_string_lossy().to_string())
}

fn restored_date_label(path: &Path, with_recent_changes: bool) -> String {
    if with_recent_changes {
        backup_date_label(path)
    } else {
        format_backup_time(path, std::fs::metadata(path).and_then(|m| m.modified()).ok())
    }
}

fn check_readonly(path: &Path) -> rusqlite::Result<bool> {
    let conn = rusqlite::Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let result: String = conn.query_row("PRAGMA quick_check(1)", [], |row| row.get(0))?;
    Ok(result == "ok")
}

fn confirmed_corruption(path: &Path) -> bool {
    match check_readonly(path) {
        Ok(ok) => !ok,
        Err(err) => db::schema::is_sqlite_corrupt_error(&err),
    }
}

fn valid_recovery_backup(path: &Path) -> bool {
    matches!(check_readonly(path), Ok(true)) &&
        rusqlite::Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .and_then(|db| db.prepare("SELECT id, filepath FROM images LIMIT 0").map(|_| ()))
            .is_ok()
}

fn newest_recovery_backup(db_path: &Path) -> Option<std::path::PathBuf> {
    list_recovery_backups(db_path).into_iter().find(|p| valid_recovery_backup(p))
}

/// Only a missing or emptied file. An unreadable one may be locked or on a slow disk.
fn library_is_lost(db_path: &Path) -> bool {
    match std::fs::metadata(db_path) {
        Ok(meta) => meta.is_file() && meta.len() == 0,
        Err(err) => err.kind() == std::io::ErrorKind::NotFound,
    }
}

fn backup_with_images(path: &Path) -> bool {
    valid_recovery_backup(path)
        && (db::live_backup::changes_contain_images(path)
            || rusqlite::Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
                .and_then(|db| db.query_row("SELECT EXISTS(SELECT 1 FROM images)", [], |r| r.get(0)))
                .unwrap_or(false))
}

/// Shiori.db is gone but its backups are not: ask before starting an empty library.
/// Exit and recovery errors must stop startup before creating a replacement DB.
fn offer_to_restore_lost_library(
    db_path: &Path,
    lang: Lang,
    ask: impl FnOnce(Lang, &str) -> LibraryChoice,
    mut show_error: impl FnMut(&str, &str),
) -> bool {
    if !library_is_lost(db_path) {
        return true;
    }
    let mut start_empty = |preserved: bool| {
        if preserved && db::schema::quarantine_orphan_journals(db_path).is_ok() {
            return true;
        }
        show_error("Shiori", match lang {
            Lang::Ja => "以前のデータを退避できなかったため、新しいライブラリを作成せずに終了します。保存先の空き容量とアクセス権を確認してください。",
            Lang::En => "Shiori could not preserve the previous library. No new library was created. Check disk space and permissions.",
        });
        false
    };
    let Some(newest) = list_recovery_backups(db_path).into_iter().find(|p| backup_with_images(p)) else {
        return start_empty(true);
    };
    let date = backup_date_label(&newest);
    let body = match lang {
        Lang::Ja => format!("画像や動画の管理データが見つかりません。\n{date} のバックアップから復元できます。\n\n新しいライブラリを作成しても、このバックアップは削除されません。"),
        Lang::En => format!("The library data for your images and videos is missing. You can restore it from the backup dated {date}.\n\nCreating a new library will keep this backup."),
    };
    match ask(lang, &body) {
        LibraryChoice::Exit => return false,
        LibraryChoice::Create => return start_empty(keep_backup_of_lost_database(db_path, &newest).is_some()),
        LibraryChoice::Restore => {}
    }
    match replace_damaged_database(db_path, &newest) {
        Ok(restored) => {
            let date_label = restored_date_label(&newest, restored.with_recent_changes);
            let mark = if restored.with_recent_changes { LOST_LIBRARY_UP_TO_DATE_MARK } else { LOST_LIBRARY_MARK };
            write_restore_marker(db_path, &format!("{mark}{date_label}"));
            log_lifecycle(&format!("[startup] Shiori.db was missing; restored {}", newest.display()));
            true
        }
        Err(detail) => {
            log_error(&format!("[startup] could not restore the missing Shiori.db: {detail}"));
            show_error("Shiori", &match lang {
                Lang::Ja => format!(
                    "データベースをバックアップから戻せませんでした。\n\n\
                     ディスクの空きとウイルス対策ソフトを確認してから、もう一度起動してください。\n\n\
                     {detail}"
                ),
                Lang::En => format!(
                    "Shiori could not restore the database from a backup.\n\n\
                     Check free disk space and your antivirus software, then start Shiori again.\n\n\
                     {detail}"
                ),
            });
            false
        }
    }
}

fn restored_notice(marker: &str, lang: Lang) -> String {
    if let Some(date) = marker.strip_prefix(LOST_LIBRARY_UP_TO_DATE_MARK) {
        return match lang {
            Lang::Ja => format!("{date} の状態に戻しました。"),
            Lang::En => format!("Shiori restored your library as of {date}."),
        };
    }
    match (marker.strip_prefix(LOST_LIBRARY_MARK), lang) {
        (Some(date), Lang::Ja) => format!(
            "{date} のバックアップから元に戻しました。それより後に追加したものは含まれていません。"
        ),
        (Some(date), Lang::En) => format!(
            "Shiori restored the backup from {date}. Anything added after that is not included."
        ),
        (None, Lang::Ja) => format!(
            "データベースが壊れていたため、{marker} のバックアップから復元しました。それより後に追加したタグ・メモ・タイムシートは含まれていません。"
        ),
        (None, Lang::En) => format!(
            "Your database was damaged, so Shiori restored the backup from {marker}. Anything added after that is not included."
        ),
    }
}

/// Without Shiori.db (or with an emptied one) SQLite starts a new library, and its daily copies
/// would rotate the real ones away within a week. Set the newest good copy aside first.
fn keep_backup_of_lost_database(db_path: &Path, newest: &Path) -> Option<std::path::PathBuf> {
    if !library_is_lost(db_path) {
        return None;
    }
    if ["pre-v2", "kept-"].iter().any(|kept| {
        newest.parent().and_then(Path::file_name).is_some_and(|n| n.to_string_lossy().starts_with(kept))
    }) {
        return newest.is_file().then(|| newest.to_path_buf()); // Nothing removes these.
    }
    match db::schema::set_backup_aside(db_path, newest) {
        Ok(kept) => {
            log_lifecycle(&format!("[startup] Shiori.db is missing; kept its last backup at {}", kept.display()));
            Some(kept)
        }
        Err(err) => {
            log_error(&format!("[startup] could not set the last backup aside: {err}"));
            None
        }
    }
}

fn recover_damaged_database(paths: &AppPaths, lang: Lang) -> Option<()> {
    let db_path_str = paths.db_path.to_string_lossy();
    let Some(newest) = newest_recovery_backup(&paths.db_path) else {
        let msg = match lang {
            Lang::Ja => format!(
                "データベースが壊れており、戻せるバックアップがありませんでした。\n\n\
                 画像と動画そのものは別のファイルなので消えていません。タグ・メモ・タイムシートは\n\
                 失われます。次のファイルを別の場所へ移してから、Shiori をもう一度起動してください。\n\n\
                 {db_path_str}"
            ),
            Lang::En => format!(
                "Your database is damaged and there is no backup to restore.\n\n\
                 Your images and videos are separate files and are still there. Tags, memos and timesheet\n\
                 entries will be lost. Move the file below somewhere safe, then start Shiori again.\n\n\
                 {db_path_str}"
            ),
        };
        show_error_dialog("Shiori", &msg);
        return None;
    };
    let date_label = backup_date_label(&newest);
    let (title, body) = match lang {
        Lang::Ja => (
            "データベースの復元",
            format!(
                "データベースが壊れています\n\n\
                 {date_label} のバックアップから復元できます。\n\n\
                 {date_label} より後に付けたタグ・メモ・タイムシートは失われます。壊れたファイルは消さずに\n\
                 backups フォルダへ残すので、後から中身を取り出すこともできます。\n\n\
                 画像と動画そのものは別のファイルなので、どちらを選んでも消えません。\n\n\
                 バックアップから復元しますか？"
            ),
        ),
        Lang::En => (
            "Restore the database",
            format!(
                "Your database is damaged\n\n\
                 Shiori can restore the backup taken on {date_label}.\n\n\
                 Tags, memos and timesheet entries added after that will be lost. The damaged file is kept\n\
                 in the backups folder, so it can still be examined later.\n\n\
                 Your images and videos are separate files and are not affected either way.\n\n\
                 Restore from backup?"
            ),
        ),
    };
    if !show_confirm_dialog_default_no(title, &body) {
        return None;
    }
    let restore_res = replace_damaged_database(&paths.db_path, &newest)
        .map(|restored| {
            write_restore_marker(&paths.db_path, &restored_date_label(&newest, restored.with_recent_changes));
            eprintln!(
                "[startup] restored database from {} (broken file kept at {})",
                newest.display(),
                restored.broken.display()
            );
        });
    if let Err(detail) = restore_res {
        let msg = match lang {
            Lang::Ja => format!(
                "データベースをバックアップから戻せませんでした。\n\n\
                 ディスクの空きとウイルス対策ソフトを確認してから、もう一度起動してください。\n\n\
                 {detail}"
            ),
            Lang::En => format!(
                "Shiori could not restore the database from a backup.\n\n\
                 Check free disk space and your antivirus software, then start Shiori again.\n\n\
                 {detail}"
            ),
        };
        show_error_dialog("Shiori", &msg);
        return None;
    }
    Some(())
}

/// Opens the database or guides the user through backup recovery matching `app/src/main/db/db-startup.ts`.
fn open_database_or_recover(paths: &AppPaths, lang: Lang) -> Option<ShioriDb> {
    match ShioriDb::open(paths.clone()) {
        Ok(db) => Some(db),
        Err(err) => {
            eprintln!("[startup] initDb failed: {err}");
            let db_path_str = paths.db_path.to_string_lossy();
            match err {
                DbInitError::VersionTooNew { stored, supported } => {
                    let msg = match lang {
                        Lang::Ja => format!(
                            "このデータベースは新しい Shiori で更新済みのため、このバージョンでは開けません。\n\n\
                             データを変更せず停止しました。Shiori を最新版へ戻してから起動してください。\n\n\
                             データベースの版: {stored} / このアプリの対応版: {supported}"
                        ),
                        Lang::En => format!(
                            "This database was updated by a newer version of Shiori and cannot be opened by this version.\n\n\
                             Shiori stopped without changing your data. Install the latest version, then try again.\n\n\
                             Database schema: {stored} / supported schema: {supported}"
                        ),
                    };
                    show_error_dialog("Shiori", &msg);
                    None
                }
                DbInitError::MigrationBackupFailed { .. } => {
                    let msg = match lang {
                        Lang::Ja => format!(
                            "更新前のデータベースをバックアップできなかったため、データを変更せず起動を中止しました。\n\n\
                             ディスクの空き容量とウイルス対策ソフトを確認してから、もう一度起動してください。\n\n\
                             {db_path_str}"
                        ),
                        Lang::En => format!(
                            "Shiori could not back up your database before updating its structure, so it stopped without changing your data.\n\n\
                             Check free disk space and your antivirus software, then try again.\n\n\
                             {db_path_str}"
                        ),
                    };
                    show_error_dialog("Shiori", &msg);
                    None
                }
                DbInitError::Other { .. } => {
                    let msg = match lang {
                        Lang::Ja => {
                            "データベースを開けなかったため起動できませんでした。\n\n\
                             他のプロセスがファイルをロックしていないか確認するか、PC を再起動してからもう一度お試しください。"
                        }
                        Lang::En => {
                            "Shiori could not start because its database could not be opened.\n\n\
                             Check that no other program is locking the file, or restart your PC and try again."
                        }
                    };
                    show_error_dialog("Shiori", msg);
                    None
                }
                DbInitError::Corrupt { .. } => {
                    recover_damaged_database(paths, lang)?;
                    match ShioriDb::open(paths.clone()) {
                        Ok(db) => Some(db),
                        Err(reopen_err) => {
                            let msg = match lang {
                                Lang::Ja => format!(
                                    "データベースをバックアップから戻せませんでした。\n\n\
                                     ディスクの空きとウイルス対策ソフトを確認してから、もう一度起動してください。\n\n\
                                     {reopen_err}"
                                ),
                                Lang::En => format!(
                                    "Shiori could not restore the database from a backup.\n\n\
                                     Check free disk space and your antivirus software, then start Shiori again.\n\n\
                                     {reopen_err}"
                                ),
                            };
                            show_error_dialog("Shiori", &msg);
                            None
                        }
                    }
                }
            }
        }
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let builder = specta_builder();

    #[cfg(debug_assertions)]
    builder
        .export(Typescript::default(), "../src/bindings.ts")
        .expect("Failed to export TypeScript bindings");

    let mut paths = match AppPaths::resolve_default() {
        Ok(p) => p,
        Err(err) => {
            show_error_dialog("Shiori", &format!("Shiori could not resolve its data paths.\n\n{err}"));
            return;
        }
    };

    // Single-instance guard (distinct mutex + named wakeup event for dev-isolated vs production)
    let Some(mut single_instance) = acquire_single_instance_lock(paths.is_dev_isolated) else {
        return;
    };

    if let Err(err) = paths.ensure_initialized() {
        show_error_dialog(
            "Shiori",
            &format!("Shiori could not initialize its data folder.\n\n{err}"),
        );
        return;
    }

    let current_version = env!("CARGO_PKG_VERSION").to_string();
    init_diag_log(&paths.data_dir, &current_version, is_startup_launch());

    // Read the language without loading/quarantining settings before the snapshot.
    let startup_lang = || std::fs::read(&paths.settings_path).ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .map(|json| system::settings::normalize_settings_value(&json).language)
        .unwrap_or(Lang::Ja);
    if !offer_to_restore_lost_library(
        &paths.db_path, startup_lang(), choose_library, show_error_dialog,
    ) {
        return;
    }

    let snapshot = || backup_pre_v2_if_needed(
        &paths.db_path, &paths.settings_path, &paths.backups_dir, &current_version,
    );
    let mut result = snapshot();
    if result.is_err() && confirmed_corruption(&paths.db_path) {
        if recover_damaged_database(&paths, startup_lang()).is_none() {
            return;
        }
        result = snapshot();
    }
    if let Err(err) = result {
        log_error(&format!("[upgrade-backup] {err}"));
        show_error_dialog("Shiori", &format!(
            "移行前のバックアップを作成できないため、更新処理を停止しました。空き容量とアクセス権を確認し、再起動してください。\n\nShiori stopped before migration. Check free space and permissions, then restart.\n\n{}\n{err}",
            paths.backups_dir.display()
        ));
        return;
    }
    let settings = SettingsStore::load(paths.settings_path.clone());
    let initial_settings = settings.get();
    // Capture this before opening SQLite or persisting the current version.
    // Electron users have no WebView2 localStorage, even with an empty library.
    let first_run = initial_settings.last_run_version.is_none() && !paths.db_path.exists();
    let bundled_ext_ver = check_extension_update(&paths);

    // Migrate legacy Windows Run entries (missing --hidden or Electron key) in release builds only
    migrate_startup_args();

    let Some(db) = open_database_or_recover(&paths, initial_settings.language) else {
        log_error("[startup] open_database_or_recover returned None; aborting launch");
        return;
    };
    // Before anything else writes to the library.
    let recorder = VideoRecorder::default();
    let replay = ReplayManager::default();
    match db.watch_changes() {
        Ok(()) => {
            let manual = recorder.clone();
            let buffer = replay.clone();
            db.follow_changes_in_background(move || manual.is_in_progress() || buffer.recording_or_saving());
        }
        Err(err) => log_error(&format!("[live-backup] not running: {err}")),
    }
    let restored_from_date = consume_restore_marker(&paths.db_path);
    let (recovered, pending) = capture::recovery::recover(&db, &initial_settings);

    let http_port = match media_server::spawn_local_media_server(db.clone(), settings.clone()) {
        Ok(port) => port,
        Err(err) => {
            log_error(&format!("[startup] local media server failed: {err}"));
            show_error_dialog(
                "Shiori",
                &format!("Shiori could not start its local media server.\n\n{err}"),
            );
            return;
        }
    };

    // Detect upgrade from a previous run version and persist current version AFTER DB & media
    // server init succeed (bootstrap.ts:376-386) without tripping `persist_failed_notified`.
    if initial_settings.last_run_version.as_deref() != Some(current_version.as_str()) {
        if let Some(updated_to) =
            upgraded_to_version(initial_settings.last_run_version.as_deref(), &current_version)
        {
            log_lifecycle(&format!(
                "[startup] upgraded {:?} -> {updated_to}",
                initial_settings.last_run_version
            ));
            set_pending_updated_version(updated_to);
        }
        settings.record_last_run_version(&current_version);
    }
    let ffmpeg_path = resolve_ffmpeg_path();

    let hub = WsHub::new(&initial_settings);
    let bridge = ExtensionBridge::new(hub.clone(), bundled_ext_ver);
    let capture = CaptureCoordinator::default();
    let hotkeys = HotkeyRegistry::default();
    let busy = BusyTasks::default();
    let updater = AutoUpdater::default();

    let state = AppState {
        first_run,
        db: db.clone(),
        settings: settings.clone(),
        http_port,
        ffmpeg_path: ffmpeg_path.clone(),
        bridge: bridge.clone(),
        capture,
        recorder: recorder.clone(),
        replay: replay.clone(),
        trim: TrimCoordinator::default(),
        hotkeys: hotkeys.clone(),
        busy,
        import_task: ExclusiveTask::default(),
        export_task: ExclusiveTask::default(),
        share_export_task: ExclusiveTask::default(),
        share_import_task: ExclusiveTask::default(),
        capture_move_task: ExclusiveTask::default(),
        retag_task: ExclusiveTask::default(),
        tagger: TaggerService::new(&paths.models_dir),
        updater: updater.clone(),
    };

    tauri::Builder::default()
        .plugin(tauri_plugin_global_shortcut::Builder::new().build())
        .manage(state)
        .invoke_handler(builder.invoke_handler())
        .setup(move |app| {
            builder.mount_events(app)?;
            if recovered + pending > 0 {
                let msg = match initial_settings.language {
                    Lang::Ja => format!("前回未登録の原本を{recovered}件復旧しました。再試行待ち {pending}件。"),
                    Lang::En => format!("Recovered {recovered} captures. Still pending: {pending}."),
                };
                emit_or_queue_notice(app.handle(), if pending > 0 { "warning" } else { "info" }, &msg, true);
            }

            if let Some(date) = restored_from_date {
                let msg = restored_notice(&date, initial_settings.language);
                emit_or_queue_notice(app.handle(), "warning", &msg, true);
            }

            // Start WebSocket server & extension bridge
            let app_ws = app.handle().clone();
            let ws_lang = initial_settings.language;
            hub.start(move || {
                let ports = WS_PORTS
                    .iter()
                    .map(|p| p.to_string())
                    .collect::<Vec<_>>()
                    .join(", ");
                let msg = match ws_lang {
                    Lang::Ja => format!(
                        "ブラウザ拡張と接続できません。ポート {ports} は、すべて他のアプリが使用しているか、Windows によって予約されています。PC を再起動すると解消することがあります。"
                    ),
                    Lang::En => format!(
                        "Shiori cannot connect to the browser extension. Ports {ports} are all taken by other apps or reserved by Windows. Restarting your PC often clears this."
                    ),
                };
                emit_or_queue_notice(&app_ws, "error", &msg, true);
            });
            bridge.start_listener(app.handle().clone());

            // Start second-instance wakeup listener so relaunching Shiori opens/recreates the window
            // even in low-memory tray mode or after --hidden login startup.
            single_instance.start_wakeup_listener(app.handle().clone());

            // Create system tray & initial main window (--hidden + low_memory_mode skips creating
            // WebView2 altogether so Shiori idles in Rust only; normal/non-low-memory creates main
            // via create_main_window so external navigation/new-window guards are always attached).
            if let Err(err) = create_tray(app.handle(), initial_settings.language) {
                eprintln!("[tray] failed to create tray: {err}");
            }
            let start_hidden = is_startup_launch();
            if !(start_hidden && initial_settings.low_memory_mode) {
                if let Err(err) = create_main_window(app.handle(), !start_hidden) {
                    eprintln!("[window] {err}");
                }
            }

            // Start background GitHub release auto-updater (release builds only)
            updater.start(app.handle().clone(), current_version);

            // Register global capture & clip hotkeys (deduped via NotifyUntilFixed on focus reclaim)
            hotkeys.register_capture_startup(
                app.handle(),
                &initial_settings.capture_hotkey,
                initial_settings.language,
            );
            hotkeys.register_clip_startup(
                app.handle(),
                &initial_settings.clip_hotkey,
                initial_settings.language,
            );
            if initial_settings.replay_enabled {
                hotkeys.register_replay_startup(
                    app.handle(),
                    &initial_settings.replay_hotkey,
                    initial_settings.language,
                );
            }
            replay.start_watcher(
                app.handle().clone(),
                settings.clone(),
                bridge.clone(),
                ffmpeg_path.clone(),
            );

            capture::import_ocr::start(app.handle());

            // Background thumbnail migration + missing thumbnail backfill (matches bootstrap.ts:150-152)
            let db_thumb = db.clone();
            let settings_thumb = settings.clone();
            let ffmpeg_thumb = ffmpeg_path.clone();
            tauri::async_runtime::spawn_blocking(move || {
                let st = settings_thumb.get();
                migrate_thumbnails_to_own_dir(&db_thumb);
                backfill_missing_thumbnails(&db_thumb, &st, &ffmpeg_thumb);
            });

            // Deferred follow-up maintenance after renderer ready (+5s grace, 30s safety timeout),
            // running in lightest-first order (matches bootstrap.ts:313-347):
            // 1. scan_frame_tables (counts and recheck candidates)
            // 2. recheck_marked_clips (yields while recording)
            // 3. sweep_orphan_thumbs_if_due (disk scan, weekly throttled)
            let app_bg = app.handle().clone();
            let db_bg = db.clone();
            let ffmpeg_bg = ffmpeg_path.clone();
            let recorder_bg = recorder.clone();
            tauri::async_runtime::spawn(async move {
                wait_for_renderer_ready_or_timeout(
                    Duration::from_secs(5),
                    Duration::from_secs(30),
                )
                .await;

                let db_counts = db_bg.clone();
                let ffmpeg_probe = ffmpeg_bg.clone();
                let _ = tauri::async_runtime::spawn_blocking(move || {
                    let _ = crate::video::ffmpeg::detect_recording_encoder(&ffmpeg_probe);
                })
                .await;

                let (fixed, targets) = tauri::async_runtime::spawn_blocking(move || {
                    db_counts.scan_frame_tables().unwrap_or_else(|err| {
                        crate::system::diag_log::log_warn(&format!("[frame-counts] scan failed: {err}"));
                        Default::default()
                    })
                })
                .await
                .unwrap_or_default();
                if fixed > 0 {
                    crate::system::diag_log::log_info(&format!(
                        "[frame-counts] recounted {fixed} clip(s) from the stored frame tables"
                    ));
                }

                recheck_marked_clips(app_bg, db_bg.clone(), ffmpeg_bg, recorder_bg.clone(), targets).await;

                let db_sweep = db_bg.clone();
                let _ = tauri::async_runtime::spawn_blocking(move || {
                    sweep_orphan_thumbs_if_due(&db_sweep);
                })
                .await;

                // 4. Quiet background offline OCR backfill so existing screenshots become
                //    searchable by subtitle/credit text with zero UI clutter.
                let db_ocr = db_bg.clone();
                let recorder_ocr = recorder_bg;
                let _ = tauri::async_runtime::spawn_blocking(move || {
                    backfill_ocr(&db_ocr, &recorder_ocr, crate::win32::ocr::recognize_image_file);
                })
                .await;
            });

            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("error while building Shiori")
        .run(|app_handle, event| match event {
            tauri::RunEvent::ExitRequested { api, .. } => {
                if !is_quitting() {
                    // Keep Rust backend resident in system tray even when WebView2 window is destroyed
                    api.prevent_exit();
                }
            }
            tauri::RunEvent::Exit => {
                log_lifecycle("[shutdown] app exiting");
                run_shutdown_teardown(app_handle);
                if let Some(state) = tauri::Manager::try_state::<AppState>(app_handle) {
                    state.db.checkpoint_for_exit();
                }
            }
            _ => {}
        });
}

fn backfill_ocr(
    db: &ShioriDb,
    recorder: &VideoRecorder,
    recognize: impl Fn(&Path) -> Result<String, String>,
) {
    let mut before = None;
    let mut total_done = 0usize;
    let mut with_text = 0usize;
    while !is_quitting() {
        let batch = match db.list_images_without_ocr(50, before) {
            Ok(list) if list.is_empty() => break,
            Ok(list) => list,
            Err(err) => {
                crate::system::diag_log::log_warn(&format!("[ocr] listing failed: {err}"));
                break;
            }
        };
        for (captured_at, id, filepath) in batch {
            while recorder.is_in_progress() && !is_quitting() {
                std::thread::sleep(Duration::from_secs(2));
            }
            if is_quitting() {
                return;
            }
            // Advance even on failure, but only persist successful recognition.
            before = Some((captured_at, id));
            let path = Path::new(&filepath);
            if !path.is_file() {
                continue;
            }
            match recognize(path) {
                Ok(text) => {
                    if let Err(err) = db.set_image_ocr(id, &text) {
                        crate::system::diag_log::log_warn(&format!("[ocr] save failed: {err}"));
                        return;
                    }
                    total_done += 1;
                    if !text.is_empty() {
                        with_text += 1;
                    }
                }
                Err(err) if err.starts_with("Windows OCR engine unavailable:") => {
                    crate::system::diag_log::log_warn(&format!("[ocr] backfill stopped: {err}"));
                    return;
                }
                Err(_) => {} // Retry unreadable files on the next launch.
            }
            std::thread::sleep(Duration::from_millis(80));
        }
    }
    if total_done > 0 {
        crate::system::diag_log::log_info(&format!(
            "[ocr] background backfill indexed {total_done} image(s) ({with_text} with text)"
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recovery_distinguishes_missing_corrupt_and_unrelated_databases() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.db");
        assert!(!confirmed_corruption(&path));
        assert!(!path.exists());
        std::fs::write(&path, b"broken database").unwrap();
        assert!(confirmed_corruption(&path));
        assert!(!valid_recovery_backup(&path));
        let backup = dir.path().join("backup.db");
        let conn = rusqlite::Connection::open(&backup).unwrap();
        assert!(!valid_recovery_backup(&backup));
        conn.execute_batch("CREATE TABLE images(id, filepath)").unwrap();
        drop(conn);
        assert!(valid_recovery_backup(&backup));
        let broken = replace_damaged_database(&path, &backup).unwrap().broken;
        assert_eq!(std::fs::read(broken).unwrap(), b"broken database");
        assert!(valid_recovery_backup(&path));
        assert!(backup_pre_v2_if_needed(&path, &dir.path().join("settings.json"),
            &dir.path().join("backups"), "2.0.0").unwrap().is_some());
    }

    #[test]
    fn recovery_offers_the_upgrade_snapshot_when_it_is_the_newest_good_copy() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("Shiori.db");
        let backups = dir.path().join("backups");
        let make = |path: &Path| {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            rusqlite::Connection::open(path).unwrap()
                .execute_batch("CREATE TABLE images(id, filepath)").unwrap();
        };
        let age = |path: &Path, hours: u64| {
            std::fs::OpenOptions::new().write(true).open(path).unwrap()
                .set_modified(std::time::SystemTime::now() - Duration::from_secs(hours * 3600)).unwrap();
        };
        let snapshot = backups.join("pre-v2").join("Shiori.db");
        make(&snapshot);
        age(&snapshot, 5);
        assert_eq!(newest_recovery_backup(&db), Some(snapshot.clone()));
        let older = backups.join("Shiori-20261201-000000.db");
        make(&older);
        age(&older, 20);
        assert_eq!(newest_recovery_backup(&db), Some(snapshot.clone()));
        let newer = backups.join("Shiori-20261202-000000.db");
        make(&newer);
        assert_eq!(newest_recovery_backup(&db), Some(newer.clone()));
        std::fs::write(&newer, b"damaged").unwrap();
        assert_eq!(newest_recovery_backup(&db), Some(snapshot.clone()));
        // Rotation must never count or remove the upgrade snapshot.
        db::schema::prune_backups(&db, 0);
        assert!(snapshot.is_file() && !older.exists());
    }

    #[test]
    fn a_lost_library_is_restored_only_when_the_user_agrees() {
        let rows = |path: &Path| -> i64 {
            rusqlite::Connection::open(path).unwrap()
                .query_row("SELECT COUNT(*) FROM images", [], |r| r.get(0)).unwrap()
        };
        let no_error = |_: &str, body: &str| panic!("{body}");
        for emptied in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let db = dir.path().join("Shiori.db");
            let backups = dir.path().join("backups");
            let wal = dir.path().join("Shiori.db-wal");
            let never = |_: Lang, _: &str| -> LibraryChoice { panic!("asked without a reason") };

            // A new user, and one whose only copy holds nothing.
            assert!(offer_to_restore_lost_library(&db, Lang::Ja, never, no_error));
            std::fs::create_dir_all(&backups).unwrap();
            let good = backups.join("Shiori-20261202-000000.db");
            let conn = rusqlite::Connection::open(&good).unwrap();
            conn.execute_batch("CREATE TABLE images(id INTEGER PRIMARY KEY, filepath)").unwrap();
            assert!(offer_to_restore_lost_library(&db, Lang::Ja, never, no_error));
            conn.execute_batch("INSERT INTO images(filepath) VALUES('a.png'),('b.png')").unwrap();
            drop(conn);

            if emptied {
                std::fs::write(&db, b"").unwrap();
            }
            // Left over from the lost file. It must not be applied to the restored one.
            std::fs::write(&wal, b"stale").unwrap();
            let original = std::fs::read(&good).unwrap();
            assert!(!offer_to_restore_lost_library(&db, Lang::Ja, |_, _| LibraryChoice::Exit, no_error));
            assert_eq!(db.exists(), emptied);
            if emptied { assert_eq!(std::fs::metadata(&db).unwrap().len(), 0); }
            assert_eq!(std::fs::read(&wal).unwrap(), b"stale");
            assert_eq!(std::fs::read(&good).unwrap(), original);
            assert!(offer_to_restore_lost_library(&db, Lang::Ja, |_, body| {
                assert!(body.contains(&backup_date_label(&good)));
                assert!(body.contains("このバックアップは削除されません"));
                LibraryChoice::Restore
            }, no_error));
            assert!(!wal.exists() && good.exists());
            assert_eq!(rows(&db), 2);
            let marker = consume_restore_marker(&db).unwrap();
            assert!(restored_notice(&marker, Lang::Ja).starts_with(&backup_date_label(&good)));
            // The library exists again, so the next launch does not ask.
            assert!(offer_to_restore_lost_library(&db, Lang::Ja, never, no_error));

            std::fs::remove_file(&db).unwrap();
            std::fs::write(&wal, b"leftover").unwrap();
            assert!(offer_to_restore_lost_library(&db, Lang::En, |_, _| LibraryChoice::Create, no_error));
            assert!(!db.exists() && !good.exists() && !wal.exists());
            assert!(std::fs::read_dir(&backups).unwrap().flatten()
                .any(|e| e.path().is_file() && std::fs::read(e.path()).unwrap() == b"leftover"));
            assert_eq!(rows(&newest_recovery_backup(&db).unwrap()), 2);
        }
    }

    #[test]
    fn a_failed_decline_does_not_start_an_empty_library() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("Shiori.db");
        let good = dir.path().join("backups/Shiori-20261202-000000.db");
        std::fs::create_dir_all(good.parent().unwrap()).unwrap();
        rusqlite::Connection::open(&good).unwrap()
            .execute_batch("CREATE TABLE images(id INTEGER PRIMARY KEY, filepath); INSERT INTO images VALUES(1,'a.png')").unwrap();
        let mut shown = false;
        assert!(!offer_to_restore_lost_library(&db, Lang::En, |_, _| {
            std::fs::rename(&good, dir.path().join("saved.db")).unwrap();
            LibraryChoice::Create
        }, |_, _| shown = true));
        assert!(shown && !db.exists());
    }

    #[test]
    fn a_failed_restore_stops_startup_without_creating_a_library() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("Shiori.db");
        let good = dir.path().join("backups").join("Shiori-20261202-000000.db");
        std::fs::create_dir_all(good.parent().unwrap()).unwrap();
        rusqlite::Connection::open(&good).unwrap()
            .execute_batch("CREATE TABLE images(id INTEGER PRIMARY KEY, filepath); INSERT INTO images VALUES(1,'a.png')").unwrap();
        let mut shown = false;
        assert!(!offer_to_restore_lost_library(&db, Lang::Ja, |_, _| {
            std::fs::remove_file(&good).unwrap();
            LibraryChoice::Restore
        }, |_, _| shown = true));
        assert!(shown && !db.exists());
    }

    #[test]
    fn losing_the_library_file_does_not_rotate_its_last_good_backup_away() {
        for emptied in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let db = dir.path().join("Shiori.db");
            let backups = dir.path().join("backups");
            std::fs::create_dir_all(&backups).unwrap();
            let make = |name: &str, rows: usize, hours: u64| {
                let path = backups.join(name);
                let conn = rusqlite::Connection::open(&path).unwrap();
                conn.execute_batch("CREATE TABLE images(id INTEGER PRIMARY KEY, filepath)").unwrap();
                for _ in 0..rows {
                    conn.execute("INSERT INTO images(filepath) VALUES('a.png')", []).unwrap();
                }
                drop(conn);
                std::fs::OpenOptions::new().write(true).open(&path).unwrap()
                    .set_modified(std::time::SystemTime::now() - Duration::from_secs(hours * 3600)).unwrap();
                path
            };
            make("Shiori-20261201-000000.db", 3, 60);
            let good = make("Shiori-20261202-000000.db", 5, 40);
            let empty = make("Shiori-20261203-000000.db", 0, 20);
            if emptied {
                std::fs::write(&db, b"").unwrap();
            }
            let kept = keep_backup_of_lost_database(&db, &good).expect("nothing was set aside");
            assert!(!good.exists() && empty.exists());
            // A week of copies of the new, nearly empty library.
            db::schema::prune_backups(&db, 0);
            assert!(kept.is_file());
            assert_eq!(newest_recovery_backup(&db), Some(kept.clone()));
            let rows: i64 = rusqlite::Connection::open(&kept).unwrap()
                .query_row("SELECT COUNT(*) FROM images", [], |r| r.get(0)).unwrap();
            assert_eq!(rows, 5);

            // An existing library is left alone, however its backups look.
            make("Shiori-20261204-000000.db", 5, 1);
            std::fs::write(&db, b"library").unwrap();
            assert_eq!(keep_backup_of_lost_database(&db, &kept), None);
        }
    }

    #[test]
    fn ocr_skips_an_offline_batch_and_retries_on_next_launch() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::resolve_from(dir.path(), true, None, false).unwrap();
        std::fs::create_dir_all(&paths.data_dir).unwrap();
        let db = ShioriDb::open(paths.clone()).unwrap();
        let recorder = VideoRecorder::default();
        let file = |i| dir.path().join(format!("{i}.png"));
        let mut ids = Vec::new();
        for i in 0..52 {
            // Same timestamp across the page boundary; newest IDs come first.
            let id = db.insert_image(
                &file(i).to_string_lossy(), 100, None, None, None, None, None, "image", None,
            ).unwrap();
            ids.push(id);
        }
        std::fs::write(file(0), "subtitle").unwrap();
        std::fs::write(file(1), "unreadable").unwrap();
        backfill_ocr(&db, &recorder, |path| {
            if path == file(1) {
                Err("file unavailable".into())
            } else {
                Ok("subtitle".into())
            }
        });
        let hits = db.list_all_images(&crate::types::ImageQuery {
            search: Some("subtitle".into()),
            ..Default::default()
        }).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].id.0, ids[0]);
        assert_eq!(db.get_image_ocr(ids[1]).unwrap(), None);
        assert_eq!(db.get_image_ocr(ids[51]).unwrap(), None);
        drop(db);

        std::fs::write(file(51), "online").unwrap();
        let db = ShioriDb::open(paths).unwrap();
        backfill_ocr(&db, &recorder, |path| {
            assert_ne!(path, file(0));
            Ok(String::new())
        });
        for i in [1, 51] {
            assert_eq!(db.get_image_ocr(ids[i]).unwrap().as_deref(), Some(""));
        }
        assert_eq!(db.list_images_without_ocr(100, None).unwrap().len(), 49);
    }

    #[test]
    fn export_typescript_bindings() {
        let builder = specta_builder();
        builder
            .export(Typescript::default(), "../src/bindings.ts")
            .expect("Failed to export TypeScript bindings");
    }
}
