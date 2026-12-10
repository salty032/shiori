use std::sync::{Arc, Mutex};

use tauri::{AppHandle, Manager};
use tauri_plugin_global_shortcut::{GlobalShortcutExt, ShortcutState};

use crate::browser::hotkey::to_tauri_shortcut;
use crate::commands::AppState;
use crate::types::Lang;

#[derive(Clone, Default)]
pub struct HotkeyRegistry {
    /// Stores the normalized hotkey (e.g. `"Alt+S"`) ONLY while actively registered with the OS.
    capture_shortcut: Arc<Mutex<Option<String>>>,
    clip_shortcut: Arc<Mutex<Option<String>>>,
}

fn capture_register_err(lang: Lang, hotkey: &str) -> String {
    match lang {
        Lang::Ja => format!(
            "ホットキー {hotkey} を登録できませんでした。他のアプリで使われている可能性があります。"
        ),
        Lang::En => format!(
            "Could not register the {hotkey} hotkey. Another app may already be using it."
        ),
    }
}

fn clip_register_err(lang: Lang, hotkey: &str) -> String {
    match lang {
        Lang::Ja => format!(
            "録画ホットキー {hotkey} を登録できませんでした。他のアプリで使われている可能性があります。"
        ),
        Lang::En => format!(
            "Could not register the {hotkey} recording hotkey. Another app may already be using it."
        ),
    }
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

    pub fn register_capture(
        &self,
        app: &AppHandle,
        normalized_hotkey: &str,
        lang: Lang,
    ) -> Result<(), String> {
        let tauri_str = to_tauri_shortcut(normalized_hotkey);
        let gs = app.global_shortcut();

        // Clear slot as soon as previous OS registration is removed so failed registration
        // never leaves stale state claiming a shortcut is still active.
        let previous = self.capture_shortcut.lock().ok().and_then(|mut g| g.take());
        if let Some(ref prev) = previous {
            let prev_tauri = to_tauri_shortcut(prev);
            let _ = gs.unregister(prev_tauri.as_str());
        }

        let app_clone = app.clone();
        if let Err(err) = gs.on_shortcut(tauri_str.as_str(), move |_app, _shortcut, event| {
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
        }) {
            eprintln!("[hotkey] capture register failed ({normalized_hotkey}): {err}");
            return Err(capture_register_err(lang, normalized_hotkey));
        }

        if let Ok(mut g) = self.capture_shortcut.lock() {
            *g = Some(normalized_hotkey.to_string());
        }
        Ok(())
    }

    pub fn change_capture(
        &self,
        app: &AppHandle,
        new_normalized: &str,
        lang: Lang,
    ) -> Result<(), String> {
        let current = self.capture_shortcut.lock().ok().and_then(|g| g.clone());
        if current.as_deref() == Some(new_normalized) {
            return Ok(());
        }
        let other = self.clip_shortcut.lock().ok().and_then(|g| g.clone());
        if other
            .as_deref()
            .is_some_and(|o| o.eq_ignore_ascii_case(new_normalized))
        {
            return Err(capture_register_err(lang, new_normalized));
        }

        match self.register_capture(app, new_normalized, lang) {
            Ok(()) => Ok(()),
            Err(err) => {
                if let Some(prev) = current {
                    let _ = self.register_capture(app, &prev, lang);
                }
                Err(err)
            }
        }
    }

    pub fn register_clip(
        &self,
        app: &AppHandle,
        normalized_hotkey: &str,
        lang: Lang,
    ) -> Result<(), String> {
        let tauri_str = to_tauri_shortcut(normalized_hotkey);
        let gs = app.global_shortcut();

        let previous = self.clip_shortcut.lock().ok().and_then(|mut g| g.take());
        if let Some(ref prev) = previous {
            let prev_tauri = to_tauri_shortcut(prev);
            let _ = gs.unregister(prev_tauri.as_str());
        }

        let app_clone = app.clone();
        if let Err(err) = gs.on_shortcut(tauri_str.as_str(), move |_app, _shortcut, event| {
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
        }) {
            eprintln!("[hotkey] clip register failed ({normalized_hotkey}): {err}");
            return Err(clip_register_err(lang, normalized_hotkey));
        }

        if let Ok(mut g) = self.clip_shortcut.lock() {
            *g = Some(normalized_hotkey.to_string());
        }
        Ok(())
    }

    pub fn change_clip(
        &self,
        app: &AppHandle,
        new_normalized: &str,
        lang: Lang,
    ) -> Result<(), String> {
        let current = self.clip_shortcut.lock().ok().and_then(|g| g.clone());
        if current.as_deref() == Some(new_normalized) {
            return Ok(());
        }
        let other = self.capture_shortcut.lock().ok().and_then(|g| g.clone());
        if other
            .as_deref()
            .is_some_and(|o| o.eq_ignore_ascii_case(new_normalized))
        {
            return Err(clip_register_err(lang, new_normalized));
        }

        match self.register_clip(app, new_normalized, lang) {
            Ok(()) => Ok(()),
            Err(err) => {
                if let Some(prev) = current {
                    let _ = self.register_clip(app, &prev, lang);
                }
                Err(err)
            }
        }
    }
}
