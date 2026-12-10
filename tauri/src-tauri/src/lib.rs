pub mod commands;
pub mod db;
pub mod media_server;
pub mod system;
pub mod types;
pub mod win32;

use specta_typescript::Typescript;
use tauri_specta::{collect_commands, Builder};

use crate::commands::AppState;
use crate::db::ShioriDb;
use crate::system::paths::{resolve_ffmpeg_path, AppPaths};
use crate::system::settings::SettingsStore;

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

    let settings = SettingsStore::load(paths.settings_path.clone());
    let db = ShioriDb::open(paths).expect("Failed to open Shiori database");
    let http_port = media_server::spawn_local_media_server(db.clone(), settings.clone())
        .expect("Failed to start media server");
    let ffmpeg_path = resolve_ffmpeg_path();

    let state = AppState {
        db,
        settings,
        http_port,
        ffmpeg_path,
    };

    tauri::Builder::default()
        .manage(state)
        .invoke_handler(builder.invoke_handler())
        .setup(move |app| {
            builder.mount_events(app)?;
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("error while building Shiori")
        .run(|_app_handle, event| {
            if let tauri::RunEvent::Exit = event {
                win32::drag::cleanup_drag_temp_dir();
            }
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
