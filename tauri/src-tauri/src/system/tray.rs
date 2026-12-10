use std::sync::atomic::{AtomicBool, Ordering};

use tauri::image::Image;
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager};

use crate::browser::ws_server::AppToExtensionMessage;
use crate::commands::AppState;
use crate::system::window::{mark_quitting, show_or_create_main_window};
use crate::types::Lang;

pub const TRAY_ID: &str = "shiori-tray";
static IS_RECORDING_ICON: AtomicBool = AtomicBool::new(false);

fn menu_labels(lang: Lang) -> (&'static str, &'static str, &'static str) {
    match lang {
        Lang::Ja => ("Shiori を開く", "設定", "終了"),
        Lang::En => ("Open Shiori", "Settings", "Quit"),
    }
}

fn recording_tooltip(lang: Lang) -> &'static str {
    match lang {
        Lang::Ja => "Shiori — 録画中",
        Lang::En => "Shiori — Recording",
    }
}

fn build_red_circle_icon(size: u32) -> Image<'static> {
    let mut rgba = vec![0u8; (size as usize) * (size as usize) * 4];
    let center = (size as f32 - 1.0) / 2.0;
    let radius = (size as f32) / 2.0 - 1.5;
    for y in 0..size {
        for x in 0..size {
            let dx = x as f32 - center;
            let dy = y as f32 - center;
            if dx.hypot(dy) < radius {
                let idx = ((y * size + x) * 4) as usize;
                rgba[idx] = 220;
                rgba[idx + 1] = 38;
                rgba[idx + 2] = 38;
                rgba[idx + 3] = 255;
            }
        }
    }
    Image::new_owned(rgba, size, size)
}

fn normal_icon() -> Result<Image<'static>, String> {
    let img = Image::from_bytes(include_bytes!("../../icons/icon32.png"))
        .map_err(|e| format!("Failed to load tray icon: {e}"))?;
    Ok(img.to_owned())
}

fn build_tray_menu(app: &AppHandle, lang: Lang) -> tauri::Result<Menu<tauri::Wry>> {
    let (open_lbl, settings_lbl, quit_lbl) = menu_labels(lang);
    let open = MenuItem::with_id(app, "tray-open", open_lbl, true, None::<&str>)?;
    let settings = MenuItem::with_id(app, "tray-settings", settings_lbl, true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "tray-quit", quit_lbl, true, None::<&str>)?;
    Menu::with_items(app, &[&open, &settings, &quit])
}

pub fn create_tray(app: &AppHandle, lang: Lang) -> Result<(), String> {
    let icon = normal_icon()?;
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
                if let Some(state) = app.try_state::<AppState>() {
                    if state.recorder.is_in_progress() {
                        state.recorder.stop_if_active();
                        state
                            .bridge
                            .hub()
                            .broadcast(&AppToExtensionMessage::PostCapture {
                                immediate: Some(true),
                            });
                    }
                }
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
    set_tray_recording(app, IS_RECORDING_ICON.load(Ordering::Relaxed), lang);
}

pub fn set_tray_recording(app: &AppHandle, recording: bool, lang: Lang) {
    IS_RECORDING_ICON.store(recording, Ordering::Relaxed);
    let Some(tray) = app.tray_by_id(TRAY_ID) else {
        return;
    };
    if recording {
        let _ = tray.set_icon(Some(build_red_circle_icon(16)));
        let _ = tray.set_tooltip(Some(recording_tooltip(lang)));
    } else {
        if let Ok(icon) = normal_icon() {
            let _ = tray.set_icon(Some(icon));
        }
        let _ = tray.set_tooltip(Some("Shiori"));
    }
}
