use tauri::image::Image;
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::AppHandle;

use crate::system::window::{mark_quitting, show_or_create_main_window};
use crate::types::Lang;

pub const TRAY_ID: &str = "shiori-tray";

fn menu_labels(lang: Lang) -> (&'static str, &'static str, &'static str) {
    match lang {
        Lang::Ja => ("Shiori を開く", "設定", "終了"),
        Lang::En => ("Open Shiori", "Settings", "Quit"),
    }
}

fn build_tray_menu(app: &AppHandle, lang: Lang) -> tauri::Result<Menu<tauri::Wry>> {
    let (open_lbl, settings_lbl, quit_lbl) = menu_labels(lang);
    let open = MenuItem::with_id(app, "tray-open", open_lbl, true, None::<&str>)?;
    let settings = MenuItem::with_id(app, "tray-settings", settings_lbl, true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "tray-quit", quit_lbl, true, None::<&str>)?;
    Menu::with_items(app, &[&open, &settings, &quit])
}

pub fn create_tray(app: &AppHandle, lang: Lang) -> Result<(), String> {
    let icon = Image::from_bytes(include_bytes!("../../icons/icon32.png"))
        .map_err(|e| format!("Failed to load tray icon: {e}"))?;
    let menu = build_tray_menu(app, lang).map_err(|e| format!("Failed to build tray menu: {e}"))?;

    TrayIconBuilder::with_id(TRAY_ID)
        .icon(icon)
        .tooltip("Shiori")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id.as_ref() {
            "tray-open" => show_or_create_main_window(app, false),
            "tray-settings" => show_or_create_main_window(app, true),
            "tray-quit" => {
                mark_quitting();
                app.exit(0);
            }
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                show_or_create_main_window(tray.app_handle(), false);
            }
        })
        .build(app)
        .map_err(|e| format!("Failed to create tray icon: {e}"))?;

    Ok(())
}

pub fn rebuild_tray_menu(app: &AppHandle, lang: Lang) {
    let Some(tray) = app.tray_by_id(TRAY_ID) else {
        return;
    };
    if let Ok(menu) = build_tray_menu(app, lang) {
        let _ = tray.set_menu(Some(menu));
    }
}
