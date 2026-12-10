use std::sync::{Arc, Mutex};

use tauri::{AppHandle, Manager};
use tauri_plugin_global_shortcut::{GlobalShortcutExt, ShortcutState};

use crate::browser::hotkey::to_tauri_shortcut;
use crate::commands::AppState;

#[derive(Clone, Default)]
pub struct HotkeyRegistry {
    capture_shortcut: Arc<Mutex<Option<String>>>,
    clip_shortcut: Arc<Mutex<Option<String>>>,
}

impl HotkeyRegistry {
    pub fn is_capture_registered(&self) -> bool {
        self.capture_shortcut
            .lock()
            .map(|g| g.is_some())
            .unwrap_or(false)
    }

    pub fn is_clip_registered(&self) -> bool {
        self.clip_shortcut
            .lock()
            .map(|g| g.is_some())
            .unwrap_or(false)
    }

    pub fn register_capture(&self, app: &AppHandle, normalized_hotkey: &str) -> Result<(), String> {
        let tauri_str = to_tauri_shortcut(normalized_hotkey);
        let gs = app.global_shortcut();

        let previous = self.capture_shortcut.lock().ok().and_then(|g| g.clone());
        if let Some(ref prev) = previous {
            let _ = gs.unregister(prev.as_str());
        }

        let app_clone = app.clone();
        gs.on_shortcut(tauri_str.as_str(), move |_app, _shortcut, event| {
            if event.state == ShortcutState::Pressed {
                if let Some(state) = app_clone.try_state::<AppState>() {
                    if state.recorder.is_in_progress() {
                        return;
                    }
                    state.capture.trigger_still_capture(
                        app_clone.clone(),
                        state.db.clone(),
                        state.settings.clone(),
                        state.bridge.clone(),
                    );
                }
            }
        })
        .map_err(|e| format!("ホットキー ({normalized_hotkey}) の登録に失敗しました: {e}"))?;

        if let Ok(mut g) = self.capture_shortcut.lock() {
            *g = Some(tauri_str);
        }
        Ok(())
    }

    pub fn change_capture(&self, app: &AppHandle, new_normalized: &str) -> Result<(), String> {
        let previous = self.capture_shortcut.lock().ok().and_then(|g| g.clone());
        match self.register_capture(app, new_normalized) {
            Ok(()) => Ok(()),
            Err(err) => {
                if let Some(prev) = previous {
                    let _ = self.register_capture(app, &prev);
                }
                Err(err)
            }
        }
    }

    pub fn register_clip(&self, app: &AppHandle, normalized_hotkey: &str) -> Result<(), String> {
        let tauri_str = to_tauri_shortcut(normalized_hotkey);
        let gs = app.global_shortcut();

        let previous = self.clip_shortcut.lock().ok().and_then(|g| g.clone());
        if let Some(ref prev) = previous {
            let _ = gs.unregister(prev.as_str());
        }

        let app_clone = app.clone();
        gs.on_shortcut(tauri_str.as_str(), move |_app, _shortcut, event| {
            if event.state == ShortcutState::Pressed {
                if let Some(state) = app_clone.try_state::<AppState>() {
                    if state.capture.is_capturing() {
                        return;
                    }
                    state.recorder.toggle_recording(
                        app_clone.clone(),
                        state.db.clone(),
                        state.settings.clone(),
                        state.bridge.clone(),
                        state.ffmpeg_path.clone(),
                    );
                }
            }
        })
        .map_err(|e| format!("録画ホットキー ({normalized_hotkey}) の登録に失敗しました: {e}"))?;

        if let Ok(mut g) = self.clip_shortcut.lock() {
            *g = Some(tauri_str);
        }
        Ok(())
    }

    pub fn change_clip(&self, app: &AppHandle, new_normalized: &str) -> Result<(), String> {
        let previous = self.clip_shortcut.lock().ok().and_then(|g| g.clone());
        match self.register_clip(app, new_normalized) {
            Ok(()) => Ok(()),
            Err(err) => {
                if let Some(prev) = previous {
                    let _ = self.register_clip(app, &prev);
                }
                Err(err)
            }
        }
    }
}
