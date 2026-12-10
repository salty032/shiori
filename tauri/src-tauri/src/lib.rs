pub mod browser;
pub mod capture;
pub mod commands;
pub mod db;
pub mod media_server;
pub mod system;
pub mod types;
pub mod video;
pub mod win32;

use specta_typescript::Typescript;
use tauri::Manager;
use tauri_specta::{collect_commands, Builder};

use crate::browser::bridge::ExtensionBridge;
use crate::browser::extension_updater::check_extension_update;
use crate::browser::ws_server::WsHub;
use crate::capture::pipeline::CaptureCoordinator;
use crate::capture::sweep::sweep_orphan_thumbs_if_due;
use crate::capture::thumb::backfill_missing_thumbnails;
use crate::commands::AppState;
use crate::db::ShioriDb;
use crate::system::hotkeys::HotkeyRegistry;
use crate::system::paths::{resolve_ffmpeg_path, AppPaths};
use crate::system::settings::SettingsStore;
use crate::system::tray::create_tray;
use crate::system::window::{attach_close_handler, emit_or_queue_notice, is_quitting};
use crate::types::Lang;
use crate::video::recorder::VideoRecorder;

pub fn specta_builder() -> Builder<tauri::Wry> {
    Builder::<tauri::Wry>::new().commands(collect_commands![
        commands::boot_info,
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
        commands::get_ws_port,
        commands::get_extension_path,
        commands::show_extension_folder,
        commands::repair_thumbs,
        commands::get_storage_info,
        commands::get_clip_frames,
        commands::show_in_folder,
        commands::open_url,
        commands::start_image_drag,
    ])
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let builder = specta_builder();

    #[cfg(debug_assertions)]
    builder
        .export(Typescript::default(), "../src/bindings.ts")
        .expect("Failed to export TypeScript bindings");

    let mut paths = AppPaths::resolve_default().expect("Failed to resolve Shiori paths");
    paths
        .ensure_initialized()
        .expect("Failed to initialize Shiori data directory");

    let ext_update = check_extension_update(&paths);
    let settings = SettingsStore::load(paths.settings_path.clone());
    let initial_settings = settings.get();
    let db = ShioriDb::open(paths).expect("Failed to open Shiori database");
    let http_port = media_server::spawn_local_media_server(db.clone(), settings.clone())
        .expect("Failed to start media server");
    let ffmpeg_path = resolve_ffmpeg_path();

    let hub = WsHub::new(&initial_settings);
    let bridge = ExtensionBridge::new(hub.clone(), ext_update.bundled_version);
    let ext_upgraded_from_to = ext_update.upgraded_from_to;
    let capture = CaptureCoordinator::default();
    let recorder = VideoRecorder::default();
    let hotkeys = HotkeyRegistry::default();

    let state = AppState {
        db: db.clone(),
        settings: settings.clone(),
        http_port,
        ffmpeg_path: ffmpeg_path.clone(),
        bridge: bridge.clone(),
        capture,
        recorder,
        hotkeys: hotkeys.clone(),
    };

    tauri::Builder::default()
        .plugin(tauri_plugin_global_shortcut::Builder::new().build())
        .manage(state)
        .invoke_handler(builder.invoke_handler())
        .setup(move |app| {
            builder.mount_events(app)?;

            // Start WebSocket server & extension bridge
            let app_ws = app.handle().clone();
            let ws_lang = initial_settings.language;
            hub.start(move || {
                let msg = match ws_lang {
                    Lang::Ja => "ブラウザ拡張との接続ポートを確保できませんでした。別の Shiori が起動していないか確認してください。",
                    Lang::En => "Could not bind any WebSocket port for the browser extension. Check if another Shiori instance is running.",
                };
                emit_or_queue_notice(&app_ws, "error", msg, true);
            });
            bridge.start_listener(app.handle().clone());

            // Create system tray & attach window close-to-tray / low-memory WebView teardown
            if let Err(err) = create_tray(app.handle(), initial_settings.language) {
                eprintln!("[tray] failed to create tray: {err}");
            }
            if let Some(win) = app.get_webview_window("main") {
                attach_close_handler(&win, app.handle().clone());
            }

            // Notify user when an existing browser extension was upgraded on disk
            if let Some((from_v, to_v)) = ext_upgraded_from_to {
                let msg = match initial_settings.language {
                    Lang::Ja => format!(
                        "ブラウザ拡張を {from_v} → {to_v} に更新しました。ブラウザの拡張機能ページで再読み込みするまで、更新前のバージョンが動作します。"
                    ),
                    Lang::En => format!(
                        "The browser extension was updated from {from_v} to {to_v}. It keeps running the old version until you reload it on your browser’s extensions page."
                    ),
                };
                emit_or_queue_notice(app.handle(), "info", &msg, true);
            }

            // Register global capture & clip hotkeys (e.g. Alt+S, Alt+D)
            if let Err(err) = hotkeys.register_capture(
                app.handle(),
                &initial_settings.capture_hotkey,
                initial_settings.language,
            ) {
                eprintln!("[hotkey] {err}");
                emit_or_queue_notice(app.handle(), "error", &err, true);
            }
            if let Err(err) = hotkeys.register_clip(
                app.handle(),
                &initial_settings.clip_hotkey,
                initial_settings.language,
            ) {
                eprintln!("[hotkey] {err}");
                emit_or_queue_notice(app.handle(), "error", &err, true);
            }

            // Background maintenance (delayed so initial library render stays snappy)
            let db_bg = db.clone();
            let settings_bg = settings.clone();
            let ffmpeg_bg = ffmpeg_path.clone();
            tauri::async_runtime::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_secs(5)).await;
                let _ = tauri::async_runtime::spawn_blocking(move || {
                    backfill_missing_thumbnails(&db_bg, &settings_bg.get(), &ffmpeg_bg);
                    sweep_orphan_thumbs_if_due(&db_bg);
                })
                .await;
            });

            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("error while building Shiori")
        .run(|_app_handle, event| match event {
            tauri::RunEvent::ExitRequested { api, .. } => {
                if !is_quitting() {
                    // Keep Rust backend resident in system tray even when WebView2 window is destroyed
                    api.prevent_exit();
                }
            }
            tauri::RunEvent::Exit => {
                win32::drag::cleanup_drag_temp_dir();
            }
            _ => {}
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn export_typescript_bindings() {
        let builder = specta_builder();
        builder
            .export(Typescript::default(), "../src/bindings.ts")
            .expect("Failed to export TypeScript bindings");
    }
}
